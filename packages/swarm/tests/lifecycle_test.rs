//! Behavioral tests for `plugins/agent` Store ORM lifecycle and tools.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use support::wire_store_agent_lifecycle;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_turn::ContextTurnExt;
use agent_test_common as common;

use common::{reply_calls, reply_text, run_turn, tc, MockModel};
use impromptu_core::{Context, Event};
use impromptu_store::{Caller};
use impromptu_swarm::{actor_get, actor_upsert, agent_list, mark_actor_offline, ActorUpsertReq};
use impromptu_swarm::{
    attach_error_escalation, register_agent_spec, StoreAgentSpec,
    StoreWiringOpts,
};
use impromptu_turn::Turn;
use serde_json::json;
use std::sync::Arc;

#[tokio::test] // allow_core_test
async fn store_adapter_preserves_persisted_model_and_custom_handles_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("restart.db");
    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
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
        st.as_ref(),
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
    let ag2 = actor_get(st.as_ref(), "w-r").unwrap().unwrap();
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
                actor_get(st.as_ref(), "w-tool").ok().flatten().and_then(|a| a.working_on.clone());
            Ok(Default::default())
        }
    });
    run_turn(ctx, "work").await.unwrap();
    assert_eq!(seen_wo.lock().unwrap().as_deref(), Some("task-7"));
    let ag = actor_get(st.as_ref(), "w-tool").unwrap().unwrap();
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
    //    Turn 1 (primary `team` CLI turn): writes to `team`, denies bare cross-store write to
    //    `global`, denies unknown alias, and reads `global` roster.
    //    Turn 2 (`global`-origin wake): omitted `store` writes `working_on` to `global` as
    //    `alpha-global`.
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("1", "set_working_on", json!({"working_on": "task-team"})),
            tc("2", "set_working_on", json!({"store": "global", "working_on": "task-global"})),
            tc("3", "set_working_on", json!({"store": "bogus", "working_on": "bad"})),
            tc("4", "agent_list", json!({"store": "global"})),
        ]),
        reply_text("turn1-done"),
        reply_calls(vec![tc("5", "set_working_on", json!({"working_on": "task-global"}))]),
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

    let during_turns = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let dt2 = Arc::clone(&during_turns);
    let st_t_cb = st_team.clone();
    let st_g_cb = st_global.clone();
    let tool_outs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, serde_json::Value)>::new()));
    let to2 = Arc::clone(&tool_outs);
    ctx.on("cap-tools", ["tool.done"], move |i, _| {
        let to = Arc::clone(&to2);
        async move {
            let id = i.event.payload["call"]["id"].as_str().unwrap_or("").to_string();
            to.lock().unwrap().push((id, i.event.payload["result"]["output"].clone()));
            Ok(impromptu_core::Output::default())
        }
    });
    ctx.on("stop-after-turn", ["turn.done"], move |_, _| {
        let dt = Arc::clone(&dt2);
        let t_wo = actor_get(&st_t_cb, "alpha-team").unwrap().unwrap().working_on.clone();
        let g_wo = actor_get(&st_g_cb, "alpha-global").unwrap().unwrap().working_on.clone();
        let n = {
            let mut g = dt.lock().unwrap();
            g.push((t_wo, g_wo));
            g.len()
        };
        async move {
            if n == 1 {
                Ok(impromptu_core::Output {
                    emit: vec![Event::new(
                        "store.event",
                        json!({"source": "store:global:agent:alpha-global", "text": "go-global", "turn": true}),
                    )
                    .with_meta(json!({
                        "wake_origin": {
                            "store_alias": "global",
                            "seq": 1,
                            "recipient_principal": "agent:alpha-global",
                            "initiating_principal": "human:bob",
                            "provenance": "request",
                            "primary": false
                        }
                    }))],
                    ..Default::default()
                })
            } else {
                Ok(impromptu_core::Output {
                    emit: vec![Event::new("shutdown", json!({})).with_priority(1)],
                    ..Default::default()
                })
            }
        }
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"text": "go"})));
    });
    let res = tokio::time::timeout(std::time::Duration::from_secs(5), ctx.run())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res.as_text(), Some("multi-done"));
    assert_eq!(
        *during_turns.lock().unwrap(),
        vec![
            (Some("task-team".into()), None),
            (Some("task-team".into()), Some("task-global".into())),
        ]
    );
    {
        let outs = tool_outs.lock().unwrap();
        let err2 = outs.iter().find(|(id, _)| id == "2").unwrap().1["Err"].as_str().unwrap();
        assert!(err2.contains("permission denied"), "expected denied cross-store write, got {err2}");
        let ok4 = outs.iter().find(|(id, _)| id == "4").unwrap().1["Ok"].as_str().unwrap();
        assert!(ok4.contains("alpha-global"), "expected global roster read, got {ok4}");
    }
    // After app.shutdown, agent is marked offline (and working_on cleared) in BOTH stores.
    let ag_t2 = actor_get(&st_team, "alpha-team").unwrap().unwrap();
    let ag_g2 = actor_get(&st_global, "alpha-global").unwrap().unwrap();
    assert!(ag_t2.offline && ag_g2.offline);
    assert!(ag_t2.working_on.is_none() && ag_g2.working_on.is_none());

    // 2. Role-level stores = ["team"] filters out secondary stores, and --states CLI attaches extra store.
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
            let ag = actor_get(st1.as_ref(), "lead-live").unwrap().unwrap();
            let active = ag.meta["active_turn"].as_bool() == Some(true);
            let busy_cnt = agent_list(st1.as_ref(), None, Some(false)).unwrap().len();
            let idle_cnt = agent_list(st1.as_ref(), None, Some(true)).unwrap().len();
            *ma.lock().unwrap() = Some((active, busy_cnt, idle_cnt));
            Ok(Default::default())
        }
    });
    ctx.on("probe-done", ["turn.done"], move |_, _| {
        let (md, st2) = (Arc::clone(&md), st2.clone());
        async move {
            let ag = actor_get(st2.as_ref(), "lead-live").unwrap().unwrap();
            *md.lock().unwrap() = Some(ag.meta.get("active_turn").is_some());
            Ok(Default::default())
        }
    });
    run_turn(ctx, "route task-1").await.unwrap();
    assert_eq!(*mid_active.lock().unwrap(), Some((true, 1, 0)));
    assert_eq!(*mid_done.lock().unwrap(), Some(false));

    let stale_c = Caller::new("crashed-w");
    impromptu_swarm::actor_upsert_host_spawn(
        st.as_ref(),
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
    mark_actor_offline(st.as_ref(), "crashed-w");
    let crashed = actor_get(st.as_ref(), "crashed-w").unwrap().unwrap();
    assert!(!crashed.is_turn_active());
    assert!(!agent_list(st.as_ref(), None, Some(false)).unwrap().iter().any(|a| a.id == "crashed-w"));
    mark_actor_offline(st.as_ref(), "crashed-w");
    let scrubbed = actor_get(st.as_ref(), "crashed-w").unwrap().unwrap();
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
        Some(&support::wrap_test_store(st.clone())),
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
        Some(&support::wrap_test_store(st.clone())),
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
        Some(&support::wrap_test_store(st.clone())),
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
        support::wrap_test_store(st.clone()),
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
    let mut rec_cap = InReviewReconciler::new(support::wrap_test_store(st_cap), "rev1", true, InReviewReconcileConfig::default());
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
    mem.seed_owner("human:owner").unwrap();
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
    parent.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(mem.clone()), sh.clone()).with_store_host(support::test_swarm_store_host()))).unwrap();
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

// --- Relocated from state/store/tests/ (task-5120 Store domain-freedom) ---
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
        branch_lineage, fork_conversation, fork_node, is_urgent_event,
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
    store.seed_owner("human:alice").unwrap();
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
    let err = store.commit_as(
        &Caller::new("human:alice"),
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
        .commit_as(
            &Caller::new("human:alice"),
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
        Err(impromptu_swarm::StoreError::BadRequest(_))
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
        Err(impromptu_swarm::StoreError::BadRequest(_))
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
        Err(impromptu_swarm::StoreError::BadRequest(_))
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
        Err(impromptu_swarm::StoreError::NotFound(_))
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
        Err(impromptu_swarm::StoreError::NotFound(_))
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

    // Bare cross-store write to `archive` during the primary turn is denied (allowed_write=[pri]).
    assert!(query_conversation(&st_sec, ConversationQuery::default()).unwrap().is_empty());

    // An `archive`-origin wake writes to `archive` with the `w-sec` principal.
    let (adapter_sec, _) = StoreAdapter::from_config(&sc).unwrap().unwrap();
    let mut ctx_sec = Context::with_model(scripted(vec![
        mr_calls(vec![tc(
            "a1",
            "store_reply",
            json!({
                "store": "archive",
                "body": "Secondary store message",
                "to": null
            }),
        )]),
        mr_text("archive-done"),
    ]))
    .with(|c| {
        impromptu_turn::Turn::default().register(c);
        let slots = adapter_sec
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
        adapter_sec.register(c);
        register_swarm_domain_tools(c, &tools);
    });
    let sq = ctx_sec.event_queue.get_or_insert_with(Default::default).clone();
    sq.push(
        Event::new("store.event", json!({"source": "store:archive:agent:w-sec", "text": "reply", "turn": true}))
            .with_meta(json!({
                "wake_origin": {
                    "store_alias": "archive",
                    "seq": 1,
                    "recipient_principal": "agent:w-sec",
                    "initiating_principal": "human:bob",
                    "provenance": "request",
                    "primary": false
                }
            })),
    );
    sq.push(Event::new("shutdown", serde_json::Value::Null));
    ctx_sec.run().await.unwrap();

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
    let cfg1 = support::to_store_watcher_cfg(&with_swarm_watcher_defaults(support::to_swarm_watcher_cfg(&StoreWatcherConfig {
        caller: Caller::new("agent:w1"),
        filter: StoreWatchFilter { targets: vec!["*".into()], ..Default::default() },
        since_seq: Some(0),
        ..Default::default()
    })));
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
    let cfg2 = support::to_store_watcher_cfg(&with_swarm_watcher_defaults(support::to_swarm_watcher_cfg(&StoreWatcherConfig {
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
    })));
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
    st.seed_owner("human:owner").unwrap();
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
    let st_be = support::wrap_test_store(st.clone());
    let _relay = attach_error_escalation(&mut ctx, Some(&st_be), Some(principal), role, None);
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
    st.seed_owner("human:owner").unwrap();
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
    st.seed_owner("human:owner").unwrap();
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
    st.seed_owner("human:owner").unwrap();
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
    support::configure_swarm_store(&store);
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
        actor_delete, actor_patch_meta, actor_upsert_host_spawn, eval_actor_liveness, is_retired_actor, mark_actor_retired_as, record_turn_end,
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

    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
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
    impromptu_store::seed_store_owner(rpc_opener.open(&impromptu_store::rpc::StoreOpenParams { target: ":memory:".into(), ..Default::default() }).unwrap().backend.as_ref(), "human:owner").unwrap();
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

    // Forged `EmitEvent("node.put")` is rejected and cannot clear the `node.deleted` tombstone.
    let forge_err = store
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
        .unwrap_err();
    assert!(forge_err.to_string().contains("permission denied"), "{forge_err}");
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
        use relocated_store_domain::emit_synthetic_turn_error;

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.seed_owner("human:alice").unwrap();
    st.seed_owner("human:bob").unwrap();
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
        "[plugins.rbac]\nenabled = false\n[plugins.rbac.roster]\nowners = [\"human:alice\", \"human:bob\"]\n",
    )
    .unwrap();
    let cfg_st = in_memory_store();
    cfg_st
        .backend()
        .commit_with_meta(
            impromptu_store::STORE_PRINCIPAL,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("policy:rbac".into()),
                tags: vec!["kind:policy".into()],
                owner: impromptu_store::STORE_PRINCIPAL.into(),
                body: json!({
                    "enabled": false,
                    "roster": { "owners": ["human:alice", "human:bob"] }
                }),
            }],
            &impromptu_store::CommitMeta::default(),
        )
        .unwrap();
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
        impromptu_core::pkg::runtime::TRUSTED_CONFIG_PATH,
        json!(cfg_path.to_string_lossy().to_string()),
    );
    let _relay = attach_error_escalation(&mut cfg_ctx, Some(&support::wrap_test_store(cfg_st.clone())), Some("lead"), Some("lead"), None);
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

#[tokio::test]
async fn m1_1_three_store_affinity_confinement_ro_steer_and_outage_harness() {
    use impromptu_core::{Func, Output};
    use impromptu_store::{
        in_memory_store, AttachedStore, CommitError, CommitOp, CommitResult, Handle,
        MemoryBackend, NodePutReq, Precondition, Store, StoreAdapter, StoreBackend, StoreRead,
        StoreReadResult, StoreRouter, StoreSlot, StoreSubscription, StoreWatchFilter,
        StoreWatcher, StoreWatcherConfig, StoreWatcherHooks, TableSchema,
    };
    use impromptu_swarm::{
        query_conversation, register_agent_tools,
        register_swarm_domain_tools, reply_in_store, watcher_cursor_get, ActorBridge,
        ActorBridgeConfig, ConversationQuery, ReplyReq, Spawn, SpawnConfig,
    };
    use impromptu_turn::{ContextToolExt, FuncToolExt, TURN_STEER_EVENT};
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    // --- Part 1: Real 3-store wire_store_agent_lifecycle + Spawn + ActorBridge ---
    // Interleaved team-a / team-b / personal wakes, bidirectional confinement, mapped caller
    // `agent:alice--lead`, independent durable cursors, and bidirectional cross-store steer gate.
    let dir = tempfile::tempdir().unwrap();
    let p_db = dir.path().join("personal.db");
    let a_db = dir.path().join("team_a.db");
    let b_db = dir.path().join("team_b.db");
    let cfg_p = dir.path().join("three.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\nwatch = true\nwatch_targets = [\"agent:lead\"]\nwatch_kinds = [\"ping\"]\n\n\
             [stores.team-a]\npath = \"{}\"\nprincipal = \"agent:alice--lead\"\nwatch = true\nwatch_targets = [\"agent:alice--lead\"]\nwatch_kinds = [\"ping\"]\n\n\
             [stores.team-b]\npath = \"{}\"\nprincipal = \"agent:alice--lead\"\nwatch = true\nwatch_targets = [\"agent:alice--lead\"]\nwatch_kinds = [\"ping\"]\n",
            p_db.display(),
            a_db.display(),
            b_db.display(),
        ),
    )
    .unwrap();

    let pause_p_entered = Arc::new(tokio::sync::Notify::new());
    let pause_p_release = Arc::new(tokio::sync::Notify::new());
    let pause_a2_entered = Arc::new(tokio::sync::Notify::new());
    let pause_a2_release = Arc::new(tokio::sync::Notify::new());
    let handled_tags = Arc::new(Mutex::new(std::collections::BTreeSet::<String>::new()));
    let ht = Arc::clone(&handled_tags);
    let model = Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs.last().expect("non-empty msgs");
        if last.role != "user" {
            return reply_text("step-done");
        }
        let txt = &last.content;
        let mut seen = ht.lock().unwrap();
        if txt.contains("WAKE_A1") && seen.insert("A1".into()) {
            return reply_calls(vec![
                tc("a1-reply", "store_reply", json!({"body": "reply-from-a1", "channel": "main", "waiting_on": []})),
                tc("a1-conv", "store_conversation", json!({"channel": "main"})),
                tc("a1-put", "node_put", json!({"id": "n-a1", "tags": ["note"], "body": {"message": "created-in-a"}})),
                tc("a1-get", "node_get", json!({"id": "seed-shared"})),
                tc("a1-query", "node_query", json!({"tags": ["note"]})),
                tc("a1-wait", "set_waiting_on", json!({"node_id": "seed-shared", "add": ["human:bob"]})),
                tc("a1-list", "agent_list", json!({})),
                tc("a1-send", "agent_send", json!({"principal": "peer", "text": "ping-peer-a1"})),
                // Unauthorized cross-store reads/writes & path override must all fail closed.
                tc("a1-deny-p-get", "node_get", json!({"store": "personal", "id": "seed-shared"})),
                tc("a1-deny-p-put", "node_put", json!({"store": "personal", "id": "leak-p", "tags": ["note"], "body": {"message": "x"}})),
                tc("a1-deny-p-conv", "store_conversation", json!({"store": "personal", "channel": "main"})),
                tc("a1-deny-p-reply", "store_reply", json!({"store": "personal", "body": "leak", "waiting_on": []})),
                tc("a1-deny-p-list", "agent_list", json!({"store": "personal"})),
                tc("a1-deny-p-send", "agent_send", json!({"store": "personal", "principal": "peer", "text": "leak"})),
                tc("a1-deny-b-get", "node_get", json!({"store": "team-b", "id": "seed-shared"})),
                tc("a1-deny-b-put", "node_put", json!({"store": "team-b", "id": "leak-b", "tags": ["note"], "body": {"message": "x"}})),
                tc("a1-deny-b-send", "agent_send", json!({"store": "team-b", "principal": "peer", "text": "leak"})),
                tc("a1-deny-path", "node_get", json!({"store": "/tmp/evil.db", "id": "seed-shared"})),
            ]);
        }
        if txt.contains("WAKE_B1") && seen.insert("B1".into()) {
            return reply_calls(vec![
                tc("b1-reply", "store_reply", json!({"body": "reply-from-b1", "channel": "main", "waiting_on": []})),
                tc("b1-conv", "store_conversation", json!({"channel": "main"})),
                tc("b1-put", "node_put", json!({"id": "n-b1", "tags": ["note"], "body": {"message": "created-in-b"}})),
                tc("b1-get", "node_get", json!({"id": "seed-shared"})),
                tc("b1-query", "node_query", json!({"tags": ["note"]})),
                tc("b1-wait", "set_waiting_on", json!({"node_id": "seed-shared", "add": ["human:carol"]})),
                tc("b1-list", "agent_list", json!({})),
                tc("b1-send", "agent_send", json!({"principal": "peer", "text": "ping-peer-b1"})),
            ]);
        }
        if txt.contains("WAKE_P1") && seen.insert("P1".into()) {
            return reply_calls(vec![
                tc("p1-reply", "store_reply", json!({"body": "reply-from-p1", "channel": "main", "waiting_on": []})),
                tc("p1-put", "node_put", json!({"id": "n-p1", "tags": ["note"], "body": {"message": "created-in-p"}})),
                tc("p1-send", "agent_send", json!({"principal": "peer", "text": "ping-peer-p1"})),
                // Owner personal directive turn may read attached shared stores.
                tc("p1-read-a-get", "node_get", json!({"store": "team-a", "id": "seed-shared"})),
                tc("p1-read-a-conv", "store_conversation", json!({"store": "team-a", "channel": "main"})),
                tc("p1-read-b-list", "agent_list", json!({"store": "team-b"})),
                // Bare cross-store writes from personal MUST fail closed (allowed_write=[personal]).
                tc("p1-deny-a-put", "node_put", json!({"store": "team-a", "id": "leak-a", "tags": ["note"], "body": {"message": "x"}})),
                tc("p1-deny-a-reply", "store_reply", json!({"store": "team-a", "body": "leak", "waiting_on": []})),
                tc("p1-deny-a-wait", "set_waiting_on", json!({"store": "team-a", "node_id": "seed-shared", "add": ["human:alice"]})),
                tc("p1-deny-a-send", "agent_send", json!({"store": "team-a", "principal": "peer", "text": "leak"})),
                tc("p1-deny-b-put", "node_put", json!({"store": "team-b", "id": "leak-b2", "tags": ["note"], "body": {"message": "x"}})),
                tc("p1-pause", "test_pause", json!({"which": "p1"})),
            ]);
        }
        if txt.contains("WAKE_A2") && seen.insert("A2".into()) {
            return reply_calls(vec![
                tc("a2-reply", "store_reply", json!({"body": "reply-from-a2", "channel": "main", "waiting_on": []})),
                tc("a2-pause", "test_pause", json!({"which": "a2"})),
            ]);
        }
        if txt.contains("WAKE_P2") && seen.insert("P2".into()) {
            return reply_calls(vec![
                tc("p2-reply", "store_reply", json!({"body": "reply-from-p2", "channel": "main", "waiting_on": []})),
            ]);
        }
        reply_text("ack")
    }));

    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let wire = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_p),
            register_spec: Some(StoreAgentSpec {
                model: Some("m/three".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let find_ws = |alias: &str| {
        wire.stores.iter().find(|w| w.alias == alias).unwrap().store.clone()
    };
    let st_p = find_ws("personal");
    let st_a = find_ws("team-a");
    let st_b = find_ws("team-b");

    // Install Spawn + ActorBridge AFTER wire_store_agent_lifecycle (matching imp wiring order).
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        ..Default::default()
    });
    let sh = spawn.handle();
    ctx.install(&spawn).unwrap();
    ctx.extensions.insert(sh.clone());
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(support::recover_test_store(&st_p.clone())), sh).with_store_host(support::test_swarm_store_host()))).unwrap();

    // Seed identical node IDs + online `agent:peer` + marker messages in each store.
    for (st, label, owner, unique_actor) in [
        (&st_p, "personal", "lead", "only-personal"),
        (&st_a, "team-a", "alice--lead", "only-team-a"),
        (&st_b, "team-b", "alice--lead", "only-team-b"),
    ] {
        for aid in ["peer", unique_actor] {
            actor_upsert(
                st.as_ref(),
                &Caller::new(aid),
                ActorUpsertReq {
                    id: Some(aid.into()),
                    handles: vec![format!("agent:{aid}")],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        st.node_put(
            &Caller::new(owner),
            NodePutReq {
                id: Some("seed-shared".into()),
                tags: vec!["note".into()],
                body: json!({"message": format!("seed-from-{label}")}),
                expected_version: None,
            },
        )
        .unwrap();
        reply_in_store(
            st.as_ref(),
            &Caller::new("human:alice"),
            ReplyReq {
                body: format!("hello-{label}"),
                channel: Some("main".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }

    // Opt `team-a` only into `shared_execution` so untagged `test_pause` can pause `WAKE_A2`;
    // keep `team-b` default-clamped to exercise the shared-turn allowlist end to end.
    let mut stores_cfg = ctx.trusted()["stores"].clone();
    stores_cfg["team-a"]["shared_execution"] = json!(true);
    ctx.set_trusted("stores", stores_cfg);

    let (ppe, ppr, pae, par) = (
        Arc::clone(&pause_p_entered),
        Arc::clone(&pause_p_release),
        Arc::clone(&pause_a2_entered),
        Arc::clone(&pause_a2_release),
    );
    ctx.tool(Func::tool(
        json!({"name": "test_pause", "description": "pause", "parameters": {"type": "object"}}),
        move |inp| {
            let (ppe, ppr, pae, par) = (
                Arc::clone(&ppe),
                Arc::clone(&ppr),
                Arc::clone(&pae),
                Arc::clone(&par),
            );
            async move {
                match inp.payload()["which"].as_str() {
                    Some("p1") => {
                        ppe.notify_one();
                        ppr.notified().await;
                    }
                    Some("a2") => {
                        pae.notify_one();
                        par.notified().await;
                    }
                    _ => {}
                }
                Ok(Output::text("ok"))
            }
        },
    ));

    let tool_outs = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let to_c = Arc::clone(&tool_outs);
    ctx.on("cap-tools", ["tool.done"], move |inp, _| {
        let to_c = Arc::clone(&to_c);
        async move {
            let id = inp.event.payload["call"]["id"].as_str().unwrap_or("").to_string();
            to_c.lock().unwrap().insert(id, inp.event.payload["result"]["output"].clone());
            Ok(Output::default())
        }
    });
    let turn_starts = Arc::new(Mutex::new(Vec::<(String, Option<String>, Option<Value>)>::new()));
    let ts_c = Arc::clone(&turn_starts);
    ctx.on("cap-starts", ["turn.start"], move |inp, _| {
        let ts_c = Arc::clone(&ts_c);
        async move {
            let txt = inp.event.payload["user_input"].as_str().unwrap_or("").to_string();
            let sa = inp.event.payload["store_alias"].as_str().map(str::to_string);
            let scope = inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned());
            ts_c.lock().unwrap().push((txt, sa, scope));
            Ok(Output::default())
        }
    });
    let mid_steers = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let ms_c = Arc::clone(&mid_steers);
    ctx.on("cap-steers", [TURN_STEER_EVENT], move |inp, _| {
        let ms_c = Arc::clone(&ms_c);
        async move {
            if let Some(active) = inp
                .ctx()
                .and_then(|c| c.trusted().get("turn_store").cloned())
                .and_then(|v| v["origin_alias"].as_str().map(str::to_string))
            {
                let txt = inp.event.payload["text"].as_str().unwrap_or("").to_string();
                ms_c.lock().unwrap().push((active, txt));
            }
            Ok(Output::default())
        }
    });
    let done_count = Arc::new(AtomicUsize::new(0));
    let dc = Arc::clone(&done_count);
    let done_notify = Arc::new(tokio::sync::Notify::new());
    let dn = Arc::clone(&done_notify);
    ctx.on("cap-done", ["turn.done"], move |_, _| {
        dc.fetch_add(1, Ordering::SeqCst);
        dn.notify_waiters();
        async { Ok(Output::default()) }
    });

    let seqs = Arc::new(Mutex::new(BTreeMap::<String, u64>::new()));
    let seqs_c = Arc::clone(&seqs);
    let (sp_d, sa_d, sb_d) = (st_p.clone(), st_a.clone(), st_b.clone());
    let dc_d = Arc::clone(&done_count);
    let q_handle = ctx.event_queue.get_or_insert_with(Default::default).clone();
    let q_d = q_handle.clone();
    ctx.source(move |sink, _| {
        let (sp, sa, sb) = (sp_d.clone(), sa_d.clone(), sb_d.clone());
        let (ppe, ppr, pae, par) = (
            Arc::clone(&pause_p_entered),
            Arc::clone(&pause_p_release),
            Arc::clone(&pause_a2_entered),
            Arc::clone(&pause_a2_release),
        );
        let dc = Arc::clone(&dc_d);
        let seqs = Arc::clone(&seqs_c);
        let q = q_d.clone();
        async move {
            let wait_done = |n: usize| {
                let dc = Arc::clone(&dc);
                async move {
                    let dl = Instant::now() + Duration::from_secs(10);
                    while dc.load(Ordering::SeqCst) < n && Instant::now() < dl {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    assert!(dc.load(Ordering::SeqCst) >= n, "timed out waiting for {n} turns");
                }
            };
            tokio::time::sleep(Duration::from_millis(40)).await;
            // Interleaved team-a and team-b wakes.
            let ea1 = sa
                .emit_event(&Caller::new("human:bob"), "ping", "agent:alice--lead", Some(json!({"text": "WAKE_A1"})))
                .unwrap();
            let eb1 = sb
                .emit_event(&Caller::new("human:carol"), "ping", "agent:alice--lead", Some(json!({"text": "WAKE_B1"})))
                .unwrap();
            seqs.lock().unwrap().insert("a1".into(), ea1.seq);
            seqs.lock().unwrap().insert("b1".into(), eb1.seq);
            wait_done(2).await;

            // Personal owner wake; while paused mid-turn, emit team-a WAKE_A2 (must NOT steer!).
            let ep1 = sp
                .emit_event(&Caller::new("human:alice"), "ping", "agent:lead", Some(json!({"text": "WAKE_P1"})))
                .unwrap();
            seqs.lock().unwrap().insert("p1".into(), ep1.seq);
            ppe.notified().await;
            let ea2 = sa
                .emit_event(&Caller::new("human:bob"), "ping", "agent:alice--lead", Some(json!({"text": "WAKE_A2"})))
                .unwrap();
            seqs.lock().unwrap().insert("a2".into(), ea2.seq);
            // Wait until WAKE_A2 is actually queued before releasing P1.
            let dl = Instant::now() + Duration::from_secs(3);
            while !q.has_pending(|e| e.payload.to_string().contains("WAKE_A2"))
                && Instant::now() < dl
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            ppr.notify_one();

            // While team-a WAKE_A2 is paused mid-turn, emit personal WAKE_P2 (must NOT steer!).
            pae.notified().await;
            let ep2 = sp
                .emit_event(&Caller::new("human:alice"), "ping", "agent:lead", Some(json!({"text": "WAKE_P2"})))
                .unwrap();
            seqs.lock().unwrap().insert("p2".into(), ep2.seq);
            let dl = Instant::now() + Duration::from_secs(3);
            while !q.has_pending(|e| e.payload.to_string().contains("WAKE_P2"))
                && Instant::now() < dl
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            par.notify_one();

            wait_done(5).await;
            sink.push(Event::new("shutdown", json!({})).with_priority(1));
        }
    });

    tokio::time::timeout(Duration::from_secs(20), ctx.run())
        .await
        .expect("3-store harness timed out")
        .unwrap();
    assert!(!ctx.trusted().contains_key("turn_store"), "turn_store leaked after run");

    // Verify turn_starts & zero cross-store mid-turn steers.
    let starts = turn_starts.lock().unwrap().clone();
    assert_eq!(starts.len(), 5, "expected 5 separate turns, got {starts:?}");
    for (tag, expected_alias) in [
        ("WAKE_A1", "team-a"),
        ("WAKE_B1", "team-b"),
        ("WAKE_P1", "personal"),
        ("WAKE_A2", "team-a"),
        ("WAKE_P2", "personal"),
    ] {
        let row = starts
            .iter()
            .find(|(t, _, _)| t.contains(tag))
            .unwrap_or_else(|| panic!("missing separate turn for {tag}: {starts:?}"));
        assert_eq!(row.1.as_deref(), Some(expected_alias), "{tag}: {row:?}");
        let sc = row.2.as_ref().expect("turn_store installed");
        assert_eq!(sc["origin_alias"], json!(expected_alias));
        assert_eq!(sc["allowed_write"], json!([expected_alias]));
        if tag == "WAKE_P1" {
            assert_eq!(sc["origin_profile"], json!("personal"), "local SQLite primary must be personal: {sc}");
            assert_eq!(sc["provenance"], json!("directive"), "owner personal wake must be directive: {sc}");
        }
    }
    assert!(
        mid_steers.lock().unwrap().is_empty(),
        "cross-store events must never mid-turn steer: {:?}",
        *mid_steers.lock().unwrap()
    );

    // Verify tool outputs (reads, writes, and fail-closed denials).
    let outs = tool_outs.lock().unwrap().clone();
    let ok_str = |id: &str| -> String {
        outs.get(id)
            .and_then(|v| v["Ok"].as_str())
            .unwrap_or_else(|| panic!("expected Ok for {id}, got {:?}", outs.get(id)))
            .to_string()
    };
    let err_str = |id: &str| -> String {
        outs.get(id)
            .and_then(|v| v["Err"].as_str())
            .unwrap_or_else(|| panic!("expected Err for {id}, got {:?}", outs.get(id)))
            .to_string()
    };
    assert!(ok_str("a1-get").contains("seed-from-team-a"));
    assert!(ok_str("a1-query").contains("seed-from-team-a"));
    assert!(ok_str("a1-conv").contains("hello-team-a"));
    assert!(ok_str("a1-list").contains("only-team-a") && !ok_str("a1-list").contains("only-personal"));
    let _ = (ok_str("a1-reply"), ok_str("a1-put"), ok_str("a1-wait"), ok_str("a1-send"));
    assert!(ok_str("b1-get").contains("seed-from-team-b"));
    assert!(ok_str("b1-query").contains("seed-from-team-b"));
    assert!(ok_str("b1-conv").contains("hello-team-b"));
    assert!(ok_str("b1-list").contains("only-team-b") && !ok_str("b1-list").contains("only-personal"));
    let _ = (ok_str("b1-reply"), ok_str("b1-put"), ok_str("b1-wait"), ok_str("b1-send"));
    let _ = (ok_str("p1-reply"), ok_str("p1-put"), ok_str("p1-send"), ok_str("a2-reply"), ok_str("p2-reply"));
    assert!(ok_str("p1-read-a-get").contains("seed-from-team-a"));
    assert!(ok_str("p1-read-a-conv").contains("hello-team-a"));
    assert!(ok_str("p1-read-b-list").contains("only-team-b"));
    for denied_id in [
        "a1-deny-p-get",
        "a1-deny-p-put",
        "a1-deny-p-conv",
        "a1-deny-p-reply",
        "a1-deny-p-list",
        "a1-deny-p-send",
        "a1-deny-b-get",
        "a1-deny-b-put",
        "a1-deny-b-send",
        "a1-deny-path",
        "p1-deny-a-put",
        "p1-deny-a-reply",
        "p1-deny-a-wait",
        "p1-deny-a-send",
        "p1-deny-b-put",
    ] {
        let e = err_str(denied_id);
        assert!(e.contains("permission denied"), "{denied_id}: {e}");
    }

    // Verify 100% store placement and mapped caller (`agent:alice--lead` vs `agent:lead`).
    assert_eq!(st_a.node_get("n-a1").unwrap().unwrap().owner, "agent:alice--lead");
    assert_eq!(st_b.node_get("n-b1").unwrap().unwrap().owner, "agent:alice--lead");
    assert_eq!(st_p.node_get("n-p1").unwrap().unwrap().owner, "agent:lead");
    for (st, absent) in [
        (&st_p, &["n-a1", "n-b1", "leak-p"][..]),
        (&st_a, &["n-p1", "n-b1", "leak-a"][..]),
        (&st_b, &["n-p1", "n-a1", "leak-b", "leak-b2"][..]),
    ] {
        for id in absent {
            assert!(st.node_get(id).unwrap().is_none(), "unexpected leaked node {id}");
        }
    }
    let a_msgs = query_conversation(st_a.as_ref(), ConversationQuery::default()).unwrap();
    let b_msgs = query_conversation(st_b.as_ref(), ConversationQuery::default()).unwrap();
    let p_msgs = query_conversation(st_p.as_ref(), ConversationQuery::default()).unwrap();
    for body in ["reply-from-a1", "reply-from-a2"] {
        let m = a_msgs.iter().find(|m| m.body == body).unwrap_or_else(|| panic!("missing {body} in team-a"));
        assert_eq!(st_a.node_get(&m.id).unwrap().unwrap().owner, "agent:alice--lead");
        assert!(!p_msgs.iter().any(|x| x.body == body) && !b_msgs.iter().any(|x| x.body == body));
    }
    let mb = b_msgs.iter().find(|m| m.body == "reply-from-b1").expect("reply-from-b1 in team-b");
    assert_eq!(st_b.node_get(&mb.id).unwrap().unwrap().owner, "agent:alice--lead");
    assert!(!p_msgs.iter().any(|x| x.body == "reply-from-b1"));
    for body in ["reply-from-p1", "reply-from-p2"] {
        let m = p_msgs.iter().find(|m| m.body == body).unwrap_or_else(|| panic!("missing {body} in personal"));
        assert_eq!(st_p.node_get(&m.id).unwrap().unwrap().owner, "agent:lead");
    }
    assert!(st_a.node_get("seed-shared").unwrap().unwrap().has_tag("waiting:human:bob"));
    assert!(!st_a.node_get("seed-shared").unwrap().unwrap().has_tag("waiting:human:alice"));
    assert!(st_b.node_get("seed-shared").unwrap().unwrap().has_tag("waiting:human:carol"));
    assert!(!st_p.node_get("seed-shared").unwrap().unwrap().has_tag("waiting:human:bob"));
    for (st, txt, expected_actor) in [
        (&st_a, "ping-peer-a1", "agent:alice--lead"),
        (&st_b, "ping-peer-b1", "agent:alice--lead"),
        (&st_p, "ping-peer-p1", "agent:lead"),
    ] {
        let evs = st.events_since(0, Some(500)).unwrap();
        let send_ev = evs
            .iter()
            .find(|e| e.kind == "agent.message" && e.payload["text"] == txt)
            .unwrap_or_else(|| panic!("missing agent_send {txt} in target store"));
        assert_eq!(send_ev.actor, expected_actor);
        assert_eq!(send_ev.target, "agent:peer");
        if expected_actor == "agent:alice--lead" {
            let wait_ev = evs.iter().find(|e| e.kind == "wait.opened").expect("wait.opened");
            assert_eq!(wait_ev.actor, "agent:alice--lead");
        }
    }
    assert!(
        !st_p
            .events_since(0, Some(500))
            .unwrap()
            .iter()
            .any(|e| e.kind == "agent.message"
                && matches!(e.payload["text"].as_str(), Some("ping-peer-a1" | "ping-peer-b1" | "leak"))),
        "shared agent_send leaked into personal store"
    );

    // Independent per-store durable cursors keyed by each store's canonical principal.
    let seq_map = seqs.lock().unwrap().clone();
    assert!(watcher_cursor_get(st_p.as_ref(), "agent:lead").unwrap().unwrap_or(0) >= seq_map["p2"]);
    assert!(watcher_cursor_get(st_a.as_ref(), "agent:alice--lead").unwrap().unwrap_or(0) >= seq_map["a2"]);
    assert!(watcher_cursor_get(st_b.as_ref(), "agent:alice--lead").unwrap().unwrap_or(0) >= seq_map["b1"]);
    assert_eq!(watcher_cursor_get(st_a.as_ref(), "agent:lead").unwrap(), None);

    // Default-clamped `team-b` hides host-local/untagged tools while keeping Store-routed
    // `agent_list` and non-primary `agent_send` (rejecting non-agent/human URI schemes).
    let mut b_probe = ctx.clone();
    b_probe.set_trusted(
        impromptu_store::adapter::TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-b",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-b"],
            "allowed_write": ["team-b"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        }),
    );
    let b_auth = b_probe.authorized_tool_names().expect("team-b clamped allowlist");
    assert!(b_auth.iter().any(|n| n == "agent_list"), "{b_auth:?}");
    assert!(b_auth.iter().any(|n| n == "agent_send"), "{b_auth:?}");
    for blocked in ["test_pause", "agent_spawn", "agent_start", "agent_stop", "agent_reload", "agent_upsert"] {
        assert!(!b_auth.iter().any(|n| n == blocked), "team-b leaked {blocked}: {b_auth:?}");
    }
    let probe_q = impromptu_core::EventQueue::default();
    let probe_stop = tokio_util::sync::CancellationToken::new();
    let bad_send = b_probe
        .invoke_tool_checked(
            tc("b-bad-send", "agent_send", json!({"principal": "unix:///tmp/host.sock", "text": "no"})),
            99,
            1,
            &probe_q,
            &probe_stop,
        )
        .await
        .unwrap()
        .output
        .expect_err("team-b agent_send must reject unix://");
    assert!(bad_send.contains("permission denied"), "{bad_send}");

    // --- Part 2: StoreAccessMode::Ro mount denies all mutations (even on origin wake) ---
    let ro_p_db = dir.path().join("ro_personal.db");
    let ro_b_db = dir.path().join("ro_team_b.db");
    impromptu_store::seed_store_owner_path(&ro_b_db, "human:owner").unwrap();
    let ro_b_seed = impromptu_store::open_store_path(&ro_b_db).unwrap();
    configure_swarm_store(&ro_b_seed);
    actor_upsert(
        &ro_b_seed,
        &Caller::new("human:owner"),
        ActorUpsertReq { id: Some("peer".into()), ..Default::default() },
    )
    .unwrap();
    ro_b_seed
        .node_put(
            &Caller::new("human:carol"),
            NodePutReq {
                id: Some("ro-note".into()),
                tags: vec!["note".into()],
                body: json!({"message": "read-me"}),
                expected_version: None,
            },
        )
        .unwrap();
    ro_b_seed
        .emit_event(&Caller::new("human:carol"), "ping", "agent:alice--lead", Some(json!({"text": "WAKE_RO"})))
        .unwrap();
    let ro_head_before = ro_b_seed.head_seq().unwrap();

    let ro_cfg = dir.path().join("ro.toml");
    std::fs::write(
        &ro_cfg,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nprimary = true\nwatch = false\n\n\
             [stores.team-b]\npath = \"{}\"\nprincipal = \"agent:alice--lead\"\nmode = \"ro\"\nwatch = true\nwatch_targets = [\"agent:alice--lead\"]\nwatch_kinds = [\"ping\"]\n",
            ro_p_db.display(),
            ro_b_db.display(),
        ),
    )
    .unwrap();
    let mut ro_ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("ro-get", "node_get", json!({"id": "ro-note"})),
            tc("ro-conv", "store_conversation", json!({"channel": "main"})),
            tc("ro-list", "agent_list", json!({})),
            tc("ro-put", "node_put", json!({"id": "bad", "tags": ["note"], "body": {"message": "x"}})),
            tc("ro-put-exp", "node_put", json!({"store": "team-b", "id": "bad2", "tags": ["note"], "body": {"message": "x"}})),
            tc("ro-reply", "store_reply", json!({"body": "nope", "waiting_on": []})),
            tc("ro-wait", "set_waiting_on", json!({"node_id": "ro-note", "add": ["human:carol"]})),
            tc("ro-send", "agent_send", json!({"principal": "peer", "text": "nope"})),
        ]),
        reply_text("ro-done"),
    ])));
    Turn::default().register(&mut ro_ctx);
    let ro_wire = wire_store_agent_lifecycle(
        &mut ro_ctx,
        StoreWiringOpts {
            cfg_path: Some(&ro_cfg),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let ro_spawn = Spawn::new(SpawnConfig { self_principal: "lead".into(), ..Default::default() });
    let ro_sh = ro_spawn.handle();
    ro_ctx.install(&ro_spawn).unwrap();
    ro_ctx
        .install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(
            support::recover_test_store(&ro_wire.store.clone().unwrap())), ro_sh,
        ).with_store_host(support::test_swarm_store_host())))
        .unwrap();
    let ro_outs = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let roo = Arc::clone(&ro_outs);
    ro_ctx.on("cap-ro", ["tool.done"], move |inp, _| {
        let roo = Arc::clone(&roo);
        async move {
            let id = inp.event.payload["call"]["id"].as_str().unwrap_or("").to_string();
            roo.lock().unwrap().insert(id, inp.event.payload["result"]["output"].clone());
            Ok(Output::default())
        }
    });
    ro_ctx.on("stop-ro", ["turn.done"], |_, _| async {
        Ok(Output { emit: vec![Event::new("shutdown", json!({})).with_priority(1)], ..Default::default() })
    });
    tokio::time::timeout(Duration::from_secs(10), ro_ctx.run()).await.unwrap().unwrap();
    let ro_map = ro_outs.lock().unwrap().clone();
    assert!(ro_map["ro-get"]["Ok"].as_str().unwrap().contains("read-me"));
    assert!(ro_map["ro-conv"]["Ok"].is_string(), "{:?}", ro_map["ro-conv"]);
    assert!(ro_map["ro-list"]["Ok"].as_str().unwrap().contains("peer"));
    for id in ["ro-put", "ro-put-exp", "ro-reply", "ro-wait", "ro-send"] {
        let e = ro_map[id]["Err"].as_str().unwrap_or_else(|| panic!("{id}: {:?}", ro_map[id]));
        assert!(e.contains("permission denied") && e.contains("read-only"), "{id}: {e}");
    }
    assert!(
        !ro_wire.stores.iter().any(|w| w.alias == "team-b"),
        "mode=ro non-primary attachment must be excluded from StoreWireResult.stores"
    );
    let ro_b_ws = ro_wire
        .read_only_stores
        .iter()
        .find(|w| w.alias == "team-b")
        .expect("mode=ro non-primary attachment must live in StoreWireResult.read_only_stores");
    assert_eq!(ro_b_ws.principal.as_deref(), Some("alice--lead"));
    // Mirror imp's register_for_run / wire_store_agent_context loop over StoreWireResult.stores.
    for ws in &ro_wire.stores {
        if let Some(p) = ws.principal.as_deref() {
            impromptu_swarm::register_agent_spec(
                ws.store.as_ref(),
                p,
                ws.role.as_deref(),
                &StoreAgentSpec::default(),
                Some("test-model"),
            )
            .unwrap();
        }
    }
    let ro_b_live = ro_b_ws.store.clone();
    assert_eq!(ro_b_live.head_seq().unwrap(), ro_head_before, "Ro store must suffer zero mutations");
    assert!(actor_get(ro_b_live.as_ref(), "alice--lead").unwrap().is_none());

    // --- Part 3: team-b outage never stalls personal or team-a turns or advances team-b cursor ---
    struct OutageBackend {
        inner: MemoryBackend,
        down: Arc<AtomicBool>,
    }
    impl StoreBackend for OutageBackend {
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            if self.down.load(Ordering::SeqCst) {
                return Err("rpc peer closed".into());
            }
            self.inner.read(q)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(spec)
        }
    }
    struct MemCursor(Arc<AtomicU64>);
    impl StoreWatcherHooks for MemCursor {
        fn cursor_get(&self, _: &Store, _: &str) -> Result<Option<u64>, String> {
            Ok(Some(self.0.load(Ordering::SeqCst)))
        }
        fn cursor_set(&self, _: &Store, _: &str, seq: u64) -> Result<(), String> {
            self.0.fetch_max(seq, Ordering::SeqCst);
            Ok(())
        }
        fn on_heartbeat(&self, _: &Store, _: &str, _: i64) {}
    }

    let op = in_memory_store();
    let oa = in_memory_store();
    configure_swarm_store(&op);
    configure_swarm_store(&oa);
    let down = Arc::new(AtomicBool::new(false));
    let ob = Store::from_backend(Arc::new(OutageBackend {
        inner: MemoryBackend::new(),
        down: Arc::clone(&down),
    }));
    ob.emit_event(&Caller::new("human:carol"), "ping", "agent:alice--lead", Some(json!("UNDELIVERED_B")))
        .unwrap();
    down.store(true, Ordering::SeqCst);
    let b_cur = Arc::new(AtomicU64::new(0));

    let o_seen = Arc::new(Mutex::new(std::collections::BTreeSet::<&'static str>::new()));
    let o_seen_c = Arc::clone(&o_seen);
    let mut octx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs.last().unwrap();
        if last.role != "user" {
            return reply_text("ok");
        }
        let mut seen = o_seen_c.lock().unwrap();
        if last.content.contains("OUT_P") && seen.insert("P") {
            reply_calls(vec![tc("op", "store_reply", json!({"body": "p-alive", "waiting_on": []}))])
        } else if last.content.contains("OUT_A") && seen.insert("A") {
            reply_calls(vec![tc("oa", "store_reply", json!({"body": "a-alive", "waiting_on": []}))])
        } else {
            reply_text("ok")
        }
    })));
    Turn::default().register(&mut octx);
    let o_attached = vec![
        AttachedStore {
            alias: "personal".into(),
            store: op.clone(),
            principal: Some("lead".into()),
            role: None,
            primary: true,
            watcher: Some(StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: StoreWatchFilter {
                    targets: vec!["agent:lead".into()],
                    kinds: vec!["ping".into()],
                    ..Default::default()
                },
                ..Default::default()
            }),
        },
        AttachedStore {
            alias: "team-a".into(),
            store: oa.clone(),
            principal: Some("alice--lead".into()),
            role: None,
            primary: false,
            watcher: Some(StoreWatcherConfig {
                caller: Caller::new("alice--lead"),
                filter: StoreWatchFilter {
                    targets: vec!["agent:alice--lead".into()],
                    kinds: vec!["ping".into()],
                    ..Default::default()
                },
                ..Default::default()
            }),
        },
        AttachedStore {
            alias: "team-b".into(),
            store: ob.clone(),
            principal: Some("alice--lead".into()),
            role: None,
            primary: false,
            watcher: None,
        },
    ];
    StoreAdapter::from_attached(o_attached).unwrap().register(&mut octx);
    let o_router = StoreRouter::from_stores(vec![
        StoreSlot { alias: "personal".into(), store: op.clone(), default_caller: Caller::new("lead"), primary: true },
        StoreSlot { alias: "team-a".into(), store: oa.clone(), default_caller: Caller::new("alice--lead"), primary: false },
        StoreSlot { alias: "team-b".into(), store: ob.clone(), default_caller: Caller::new("alice--lead"), primary: false },
    ])
    .unwrap();
    register_agent_tools(&mut octx, &o_router);
    register_swarm_domain_tools(&mut octx, &o_router);
    let wb = StoreWatcher::new(
        ob,
        StoreWatcherConfig {
            caller: Caller::new("alice--lead"),
            filter: StoreWatchFilter {
                targets: vec!["agent:alice--lead".into()],
                kinds: vec!["ping".into()],
                ..Default::default()
            },
            hooks: Some(Arc::new(MemCursor(Arc::clone(&b_cur)))),
            ..Default::default()
        },
    )
    .with_alias("team-b")
    .with_primary(false)
    .with_error_backoff(Duration::from_millis(10), Duration::from_millis(40));
    let wb_probe = wb.clone();
    wb.register_source(&mut octx);
    let o_done = Arc::new(AtomicUsize::new(0));
    let odc = Arc::clone(&o_done);
    let wb_wait = wb_probe.clone();
    octx.on("stop-o", ["turn.done"], move |_, _| {
        let n = odc.fetch_add(1, Ordering::SeqCst) + 1;
        let wb_wait = wb_wait.clone();
        async move {
            if n >= 2 {
                let dl = Instant::now() + Duration::from_secs(2);
                while !wb_wait.is_degraded() && Instant::now() < dl {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(Output { emit: vec![Event::new("shutdown", json!({})).with_priority(1)], ..Default::default() })
            } else {
                Ok(Output::default())
            }
        }
    });
    op.emit_event(&Caller::new("human:alice"), "ping", "agent:lead", Some(json!("OUT_P"))).unwrap();
    oa.emit_event(&Caller::new("human:bob"), "ping", "agent:alice--lead", Some(json!("OUT_A"))).unwrap();
    tokio::time::timeout(Duration::from_secs(5), octx.run()).await.unwrap().unwrap();
    assert_eq!(b_cur.load(Ordering::SeqCst), 0, "team-b cursor must stay 0 during outage");
    assert!(wb_probe.is_degraded(), "team-b watcher must be marked degraded during outage");
    let op_msgs = query_conversation(&op, ConversationQuery::default()).unwrap();
    let oa_msgs = query_conversation(&oa, ConversationQuery::default()).unwrap();
    let op_m = op_msgs.iter().find(|m| m.body == "p-alive").expect("p-alive in personal");
    let oa_m = oa_msgs.iter().find(|m| m.body == "a-alive").expect("a-alive in team-a");
    assert_eq!(op.node_get(&op_m.id).unwrap().unwrap().owner, "agent:lead");
    assert_eq!(oa.node_get(&oa_m.id).unwrap().unwrap().owner, "agent:alice--lead");
    assert!(!op_msgs.iter().any(|m| m.body == "a-alive"));
    assert!(!oa_msgs.iter().any(|m| m.body == "p-alive"));
}

#[tokio::test]
async fn m1_1_ro_primary_and_boot_replay_zero_writes() {
    use impromptu_core::Output;
    use impromptu_swarm::{register_agent_spec, EVENT_WAKE_DELIVER};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();

    // 1. P1-1: mode=ro primary stays in StoreWireResult.stores with principal=None (preserving
    //    effective_principal so imp's stores.is_empty() fallback cannot write to w.store), and
    //    boot replay of a stale automated wake does not call record_fork_consumed_wake.
    let ro_pri_db = dir.path().join("ro_pri.db");
    impromptu_store::seed_store_owner_path(&ro_pri_db, "human:alice").unwrap();
    let ro_pri_seed = impromptu_store::open_store_path(&ro_pri_db).unwrap();
    configure_swarm_store(&ro_pri_seed);
    actor_upsert(
        &ro_pri_seed,
        &Caller::new("human:alice"),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    ro_pri_seed
        .emit_event(
            &Caller::new("flywheel"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({"target": "agent:lead", "author": "agent:flywheel", "reason": "task_done"})),
        )
        .unwrap();
    ro_pri_seed
        .emit_event(
            &Caller::new("human:alice"),
            "ping",
            "agent:lead",
            Some(json!({"text": "RO_PRI_PING"})),
        )
        .unwrap();
    let ro_pri_head = ro_pri_seed.head_seq().unwrap();
    let ro_pri_cfg = dir.path().join("ro_pri.toml");
    std::fs::write(
        &ro_pri_cfg,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nprimary = true\nmode = \"ro\"\nwatch = true\nwatch_targets = [\"agent:lead\"]\nwatch_kinds = [\"wake.deliver\", \"ping\"]\n",
            ro_pri_db.display()
        ),
    )
    .unwrap();
    let mut ro_p_ctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("ok")])));
    Turn::default().register(&mut ro_p_ctx);
    let ro_p_wire = wire_store_agent_lifecycle(
        &mut ro_p_ctx,
        StoreWiringOpts { cfg_path: Some(&ro_pri_cfg), ..Default::default() },
    )
    .unwrap();
    assert!(!ro_p_wire.stores.is_empty(), "ro primary must keep stores non-empty");
    assert_eq!(ro_p_wire.stores[0].alias, "personal");
    assert_eq!(ro_p_wire.stores[0].principal, None, "ro primary must clear WiredStore.principal");
    assert!(ro_p_wire.read_only_stores.is_empty());
    assert_eq!(ro_p_wire.effective_principal.as_deref(), Some("lead"));
    for ws in &ro_p_wire.stores {
        if let Some(p) = ws.principal.as_deref() {
            register_agent_spec(ws.store.as_ref(), p, ws.role.as_deref(), &StoreAgentSpec::default(), None)
                .unwrap();
        }
    }
    let ro_seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let rsc = Arc::clone(&ro_seen);
    ro_p_ctx.on("rec", ["turn.start"], move |inp, _| {
        let rsc = Arc::clone(&rsc);
        async move {
            rsc.lock()
                .unwrap()
                .push(inp.event.payload["user_input"].as_str().unwrap_or("").to_string());
            Ok(Output::default())
        }
    });
    ro_p_ctx.on("stop", ["turn.done"], |_, _| async {
        Ok(Output { emit: vec![Event::new("shutdown", json!({})).with_priority(1)], ..Default::default() })
    });
    tokio::time::timeout(Duration::from_secs(10), ro_p_ctx.run()).await.unwrap().unwrap();
    let got_ro = ro_seen.lock().unwrap().clone();
    assert!(
        got_ro.len() == 1 && got_ro[0].contains("RO_PRI_PING"),
        "stale automated boot wake should be suppressed before RO_PRI_PING: {got_ro:?}"
    );
    assert_eq!(
        ro_p_wire.store.as_ref().unwrap().head_seq().unwrap(),
        ro_pri_head,
        "ro primary must suffer zero writes (including stale boot-replay suppression)"
    );
}

#[tokio::test]
async fn m1_1_non_primary_urgent_wake_never_preempts_or_drops() {
    // P1-2: urgent wake.deliver on non-primary team-a (pre-boot, idle, and while a personal
    // turn is in flight) never preempts personal, holds team-a's cursor until team-a's turn
    // completes, and runs each urgent wake as its own team-a turn.
    use impromptu_core::{Func, Output};
    use impromptu_swarm::{watcher_cursor_get, EVENT_WAKE_DELIVER};
    use impromptu_turn::{ContextToolExt, FuncToolExt};
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let up_db = dir.path().join("urg_p.db");
    let ua_db = dir.path().join("urg_a.db");
    let ua_seed = impromptu_store::open_store_path(&ua_db).unwrap();
    configure_swarm_store(&ua_seed);
    let pre_ev = ua_seed
        .emit_event(
            &Caller::new("human:bob"),
            EVENT_WAKE_DELIVER,
            "agent:alice--lead",
            Some(json!({"target": "agent:alice--lead", "actor": "human:bob", "urgent": true, "text": "URG_PRE"})),
        )
        .unwrap();
    let u_cfg = dir.path().join("urg.toml");
    std::fs::write(
        &u_cfg,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nprimary = true\nwatch = true\nwatch_targets = [\"agent:lead\"]\nwatch_kinds = [\"ping\"]\n\n\
             [stores.team-a]\npath = \"{}\"\nprincipal = \"agent:alice--lead\"\nwatch = true\nwatch_targets = [\"agent:alice--lead\"]\nwatch_kinds = [\"wake.deliver\"]\n",
            up_db.display(),
            ua_db.display(),
        ),
    )
    .unwrap();
    let p_entered = Arc::new(tokio::sync::Notify::new());
    let p_release = Arc::new(tokio::sync::Notify::new());
    let seen = Arc::new(Mutex::new(std::collections::BTreeSet::<&'static str>::new()));
    let seen_c = Arc::clone(&seen);
    let mut uctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs.last().unwrap();
        if last.role == "user" && last.content.contains("PERS_HOLD") && seen_c.lock().unwrap().insert("P") {
            reply_calls(vec![tc("hold", "hold_p", json!({}))])
        } else {
            reply_text("done")
        }
    })));
    Turn::default().register(&mut uctx);
    let uwire = wire_store_agent_lifecycle(
        &mut uctx,
        StoreWiringOpts {
            cfg_path: Some(&u_cfg),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let st_up = uwire.stores.iter().find(|w| w.alias == "personal").unwrap().store.clone();
    let st_ua = uwire.stores.iter().find(|w| w.alias == "team-a").unwrap().store.clone();
    let (pe, pr) = (Arc::clone(&p_entered), Arc::clone(&p_release));
    uctx.tool(Func::tool(
        json!({"name": "hold_p", "description": "hold", "parameters": {"type": "object"}}),
        move |_| {
            let (pe, pr) = (Arc::clone(&pe), Arc::clone(&pr));
            async move {
                pe.notify_one();
                pr.notified().await;
                Ok(Output::text("held-ok"))
            }
        },
    ));
    let starts = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let sc = Arc::clone(&starts);
    uctx.on("rec-start", ["turn.start"], move |inp, _| {
        let sc = Arc::clone(&sc);
        async move {
            sc.lock().unwrap().push((
                inp.event.payload["user_input"].as_str().unwrap_or("").to_string(),
                inp.event.payload["store_alias"].as_str().map(str::to_string),
            ));
            Ok(Output::default())
        }
    });
    let dones = Arc::new(Mutex::new(Vec::<Value>::new()));
    let dc_list = Arc::clone(&dones);
    let done_n = Arc::new(AtomicUsize::new(0));
    let dn = Arc::clone(&done_n);
    uctx.on("rec-done", ["turn.done"], move |inp, _| {
        let dc_list = Arc::clone(&dc_list);
        let dn = Arc::clone(&dn);
        async move {
            dc_list.lock().unwrap().push(inp.event.payload.clone());
            dn.fetch_add(1, Ordering::SeqCst);
            Ok(Output::default())
        }
    });
    let cursor_checks = Arc::new(Mutex::new(Vec::<(u64, u64, u64)>::new()));
    let cc = Arc::clone(&cursor_checks);
    let uq = uctx.event_queue.get_or_insert_with(Default::default).clone();
    let (sp_d, sa_d, dn_d) = (st_up.clone(), st_ua.clone(), Arc::clone(&done_n));
    let driver_err = Arc::new(Mutex::new(None::<String>));
    let de = Arc::clone(&driver_err);
    uctx.source(move |sink, _| {
        let (sp, sa, dn, q, cc, de) = (
            sp_d.clone(),
            sa_d.clone(),
            Arc::clone(&dn_d),
            uq.clone(),
            Arc::clone(&cc),
            Arc::clone(&de),
        );
        let (pe, pr) = (Arc::clone(&p_entered), Arc::clone(&p_release));
        async move {
            let wait_done = |n: usize| {
                let dn = Arc::clone(&dn);
                async move {
                    let dl = Instant::now() + Duration::from_secs(4);
                    while dn.load(Ordering::SeqCst) < n && Instant::now() < dl {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    dn.load(Ordering::SeqCst) >= n
                }
            };
            // Pre-boot urgent wake must run as turn 1.
            if !wait_done(1).await {
                *de.lock().unwrap() = Some("pre-boot URG_PRE did not run".into());
                sink.push(Event::new("shutdown", json!({"force": true})).with_priority(1));
                return;
            }
            // Idle urgent wake must run as turn 2.
            let idle_ev = sa
                .emit_event(
                    &Caller::new("human:bob"),
                    EVENT_WAKE_DELIVER,
                    "agent:alice--lead",
                    Some(json!({"target": "agent:alice--lead", "actor": "human:bob", "urgent": true, "text": "URG_IDLE"})),
                )
                .unwrap();
            if !wait_done(2).await {
                *de.lock().unwrap() = Some("idle URG_IDLE did not run".into());
                sink.push(Event::new("shutdown", json!({"force": true})).with_priority(1));
                return;
            }
            // Start personal turn, emit urgent team-a wake while personal is paused mid-tool.
            sp.emit_event(&Caller::new("human:alice"), "ping", "agent:lead", Some(json!({"text": "PERS_HOLD"})))
                .unwrap();
            pe.notified().await;
            let mid_ev = sa
                .emit_event(
                    &Caller::new("human:bob"),
                    EVENT_WAKE_DELIVER,
                    "agent:alice--lead",
                    Some(json!({"target": "agent:alice--lead", "actor": "human:bob", "urgent": true, "text": "URG_MID"})),
                )
                .unwrap();
            let dl = Instant::now() + Duration::from_secs(3);
            while !q.has_pending(|e| e.payload.to_string().contains("URG_MID"))
                && dn.load(Ordering::SeqCst) < 3
                && Instant::now() < dl
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // Give race_preempt a moment in case an interrupt were emitted.
            tokio::time::sleep(Duration::from_millis(30)).await;
            if !q.has_pending(|e| {
                e.kind == "store.event" && e.payload.to_string().contains("URG_MID")
            }) || dn.load(Ordering::SeqCst) != 2
            {
                *de.lock().unwrap() = Some(format!(
                    "URG_MID not queued as store.event while personal held (done={})",
                    dn.load(Ordering::SeqCst)
                ));
                pr.notify_one();
                sink.push(Event::new("shutdown", json!({"force": true})).with_priority(1));
                return;
            }
            let cur_during = watcher_cursor_get(sa.as_ref(), "agent:alice--lead").unwrap().unwrap_or(0);
            cc.lock().unwrap().push((idle_ev.seq, mid_ev.seq, cur_during));
            pr.notify_one();
            if !wait_done(4).await {
                *de.lock().unwrap() = Some(format!("expected 4 turns, got {}", dn.load(Ordering::SeqCst)));
                sink.push(Event::new("shutdown", json!({"force": true})).with_priority(1));
                return;
            }
            sink.push(Event::new("shutdown", json!({})).with_priority(1));
        }
    });
    let run_res = tokio::time::timeout(Duration::from_secs(15), uctx.run()).await.unwrap();
    assert_eq!(*driver_err.lock().unwrap(), None, "starts={:?} dones={:?}", *starts.lock().unwrap(), *dones.lock().unwrap());
    run_res.unwrap();
    let got_starts = starts.lock().unwrap().clone();
    assert_eq!(got_starts.len(), 4, "{got_starts:?}");
    for (idx, (tag, alias)) in [
        ("URG_PRE", "team-a"),
        ("URG_IDLE", "team-a"),
        ("PERS_HOLD", "personal"),
        ("URG_MID", "team-a"),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(got_starts[idx].0.contains(tag), "turn {idx}: {got_starts:?}");
        assert_eq!(got_starts[idx].1.as_deref(), Some(alias), "turn {idx}: {got_starts:?}");
    }
    let got_dones = dones.lock().unwrap().clone();
    assert_eq!(got_dones.len(), 4, "{got_dones:?}");
    for d in &got_dones {
        assert_eq!(d["status"], json!("completed"), "unexpected turn.done: {d}");
        assert!(d.get("interrupt").is_none(), "unexpected interrupt payload: {d}");
    }
    let cc_snap = cursor_checks.lock().unwrap().clone();
    let [(idle_seq, mid_seq, cur_during)] = cc_snap.as_slice() else {
        panic!("missing cursor snapshot");
    };
    assert!(*cur_during >= pre_ev.seq && *cur_during >= *idle_seq);
    assert!(
        *cur_during < *mid_seq,
        "team-a cursor ({cur_during}) must stay behind URG_MID ({mid_seq}) while personal runs"
    );
    assert!(
        watcher_cursor_get(st_ua.as_ref(), "agent:alice--lead").unwrap().unwrap_or(0) >= *mid_seq,
        "team-a cursor must advance once URG_MID completes"
    );

}

#[tokio::test]
async fn m1_1_mismatched_pinned_store_uid_fails_before_ddl() {
    use impromptu_store::{StoreRead, StoreRecord, TableQuery, TableSpec};
    use impromptu_swarm::{MessageReaction, UiReadMarker};

    let dir = tempfile::tempdir().unwrap();
    // P1-3: mismatched pinned store_uid fails closed before configure_swarm_store DDL or writes.
    let mp_db = dir.path().join("mis_p.db");
    let ma_db = dir.path().join("mis_a.db");
    let ma_seed = impromptu_store::open_store_path(&ma_db).unwrap();
    let ma_uid = ma_seed.sync_meta().unwrap().store_uid;
    let ma_head = ma_seed.head_seq().unwrap();
    let wrong_uid = if ma_uid.starts_with('0') {
        "11111111111111111111111111111111"
    } else {
        "00000000000000000000000000000000"
    };
    let m_cfg = dir.path().join("mis.toml");
    std::fs::write(
        &m_cfg,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nprimary = true\n\n\
             [stores.team-a]\npath = \"{}\"\nprincipal = \"agent:alice--lead\"\nstore_uid = \"{wrong_uid}\"\n",
            mp_db.display(),
            ma_db.display(),
        ),
    )
    .unwrap();
    let mut mctx = Context::new();
    let merr = wire_store_agent_lifecycle(
        &mut mctx,
        StoreWiringOpts {
            cfg_path: Some(&m_cfg),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .err()
    .expect("mismatched pinned store_uid must fail");
    assert!(merr.contains("mismatch"), "{merr}");
    assert_eq!(ma_seed.head_seq().unwrap(), ma_head);
    for schema in [&MessageReaction::SCHEMA, &UiReadMarker::SCHEMA] {
        let spec = TableSpec::from(schema);
        let probe = ma_seed
            .try_read_table_spec(
                &spec,
                StoreRead::TableQuery { table: schema.name.into(), query: TableQuery::new() },
            )
            .unwrap();
        assert!(
            probe.is_none(),
            "configure_swarm_store must not create table '{}' on mismatched store_uid",
            schema.name
        );
    }
}

#[test]
fn query_conversation_old_thread_nested_ancestors_node_id_and_cutoff_survive_600_newer_messages() {
    use impromptu_store::{CommitOp, Handle, NodePutReq, Store};
    use impromptu_swarm::{
        fork_conversation, load_node_thread_json, query_conversation,
        reply_in_store, ConversationQuery, ForkReq, ReplyReq, EDGE_KIND_ABOUT,
        EDGE_KIND_DERIVED_FROM, MESSAGE_TAG,
    };

    fn run_suite(st: &Store) {
        configure_swarm_store(st);
        let human = Caller::new("human:owner");
        let worker = Caller::new("agent:worker1");
        let lead = Caller::new("agent:lead");

        // 1. Seed an old thread root (no body.thread_id) + direct + nested replies.
        st.node_put(
            &human,
            NodePutReq {
                id: Some("old-root".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                body: json!({ "body": "Original root prompt", "channel": "main", "created_at": 1_000 }),
                expected_version: None,
            },
        )
        .unwrap();
        let old_root = st.node_get("old-root").unwrap().unwrap();

        let r1 = reply_in_store(
            st,
            &worker,
            ReplyReq {
                body: "Direct reply 1".into(),
                thread_id: Some("old-root".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .message;
        let r2 = reply_in_store(
            st,
            &lead,
            ReplyReq {
                body: "Direct reply 2".into(),
                thread_id: Some("old-root".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .message;
        let r2_child = reply_in_store(
            st,
            &worker,
            ReplyReq {
                body: "Nested reply on r2".into(),
                thread_id: Some(r2.id.clone()),
                ..Default::default()
            },
        )
        .unwrap()
        .message;

        // 2. Fork a branch before r3 (uses snapshot_thread_cutoff under the hood).
        let fork_early = fork_conversation(
            st,
            &lead,
            ForkReq {
                parent_id: "old-root".into(),
                branch_id: Some("old-branch-early".into()),
                title: Some("Early branch".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .branch;
        assert_eq!(fork_early.body["anchor_cutoff_id"], json!(r2_child.id));

        let r3_after_fork = reply_in_store(
            st,
            &lead,
            ReplyReq {
                body: "Post-fork reply 3".into(),
                thread_id: Some("old-root".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .message;
        let b1 = reply_in_store(
            st,
            &worker,
            ReplyReq {
                body: "Early branch message".into(),
                thread_id: Some("old-branch-early".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .message;

        // 3. Seed an old task with an `about`-linked message, a non-message `about` node, and a
        //    `derived_from` child task so non-messages are proven never to leak.
        st.node_put(
            &lead,
            NodePutReq {
                id: Some("task-old".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({ "title": "Old task", "status": "todo" }),
                expected_version: None,
            },
        )
        .unwrap();
        let task_old = st.node_get("task-old").unwrap().unwrap();
        let m_about = reply_in_store(
            st,
            &worker,
            ReplyReq {
                body: "Old task update".into(),
                node_id: Some("task-old".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .message;
        st.commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("note-about-task".into()),
                    tags: vec!["note".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Non-message note", "node_id": "task-old" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "note-about-task".into(),
                    dst: Handle::Node("task-old".into()),
                    kind: Some(EDGE_KIND_ABOUT.into()),
                },
                CommitOp::PutNode {
                    id: Some("task-derived".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "Derived task", "status": "todo" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-derived".into(),
                    dst: Handle::Node(m_about.id.clone()),
                    kind: Some(EDGE_KIND_DERIVED_FROM.into()),
                },
            ],
        )
        .unwrap();

        // 4. Bury everything under 600 newer unrelated messages (> global 500 window).
        let filler_ops: Vec<CommitOp> = (0..600)
            .map(|i| CommitOp::PutNode {
                id: Some(format!("filler-msg-{i:04}")),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": format!("Filler {i}"), "channel": "main" }),
            })
            .collect();
        for chunk in filler_ops.chunks(100) {
            st.commit_as(&lead, &[], chunk).unwrap();
        }

        // 5. Thread query finds direct + nested replies without emitting root.
        let thread_msgs = query_conversation(
            st,
            ConversationQuery {
                thread_id: Some("old-root".into()),
                limit: Some(20),
                ..Default::default()
            },
        )
        .unwrap();
        let thread_ids: Vec<&str> = thread_msgs.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            thread_ids,
            vec![
                r1.id.as_str(),
                r2.id.as_str(),
                r2_child.id.as_str(),
                r3_after_fork.id.as_str()
            ]
        );
        assert!(!thread_ids.contains(&"old-root"));

        // 6. `load_node_thread_json` prepends root once with zero duplicates.
        let (_, json_rows) = load_node_thread_json(st, &old_root, Some("old-root".into()), 20);
        let json_ids: Vec<&str> =
            json_rows.iter().filter_map(|v| v["id"].as_str()).collect();
        assert_eq!(
            json_ids,
            vec![
                "old-root",
                r1.id.as_str(),
                r2.id.as_str(),
                r2_child.id.as_str(),
                r3_after_fork.id.as_str()
            ]
        );

        // 7. `include_ancestors` returns parent replies up to cutoff (including nested r2_child)
        //    plus branch messages, excluding post-fork r3_after_fork.
        let anc_msgs = query_conversation(
            st,
            ConversationQuery {
                thread_id: Some("old-branch-early".into()),
                include_ancestors: true,
                limit: Some(20),
                ..Default::default()
            },
        )
        .unwrap();
        let anc_ids: Vec<&str> = anc_msgs.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            anc_ids,
            vec![r1.id.as_str(), r2.id.as_str(), r2_child.id.as_str(), b1.id.as_str()]
        );

        // 8. Forking AFTER 600 newer global messages still snapshots true latest reply via
        //    `snapshot_thread_cutoff` (never None / anchor_cutoff_empty).
        let fork_late = fork_conversation(
            st,
            &lead,
            ForkReq {
                parent_id: "old-root".into(),
                branch_id: Some("old-branch-late".into()),
                title: Some("Late branch".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .branch;
        assert_eq!(fork_late.body["anchor_cutoff_id"], json!(r3_after_fork.id));
        assert_ne!(fork_late.body["anchor_cutoff_empty"], json!(true));

        // 9. `node_id`-only query and `load_node_thread_json(None)` find `about`-linked messages
        //    buried under 600 newer messages without leaking non-message `about` / `derived_from`.
        let about_msgs = query_conversation(
            st,
            ConversationQuery {
                node_id: Some("task-old".into()),
                limit: Some(20),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            about_msgs.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec![m_about.id.as_str()]
        );
        let (_, task_rows) = load_node_thread_json(st, &task_old, None, 20);
        assert_eq!(
            task_rows.iter().filter_map(|v| v["id"].as_str()).collect::<Vec<_>>(),
            vec![m_about.id.as_str()]
        );
    }

    // Exercise both SQLite (`sqlite_query_incoming_tree`) and in-memory (`default_query_incoming_tree`).
    let dir = tempfile::tempdir().unwrap();
    let sqlite_store = impromptu_store::open_store_path(dir.path().join("conv_old.db")).unwrap();
    run_suite(&sqlite_store);
    let mem_store = impromptu_store::in_memory_store();
    run_suite(&mem_store);
}

#[test]
fn query_conversation_newest_tail_ordering_large_thread_and_channel_scoping() {
    use impromptu_store::{CommitOp, Handle, MemoryBackend, NodePutReq, Store};
    use impromptu_swarm::{
        channel_create, fork_conversation, query_conversation,
        reply_in_store, ChannelCreateReq, ConversationQuery, ForkReq, ReplyReq,
        EDGE_KIND_REPLIES_TO, MESSAGE_TAG, TAG_CHANNEL, TAG_PLUGIN_CHANNEL,
    };
    use std::sync::atomic::{AtomicI64, Ordering};

    fn run_tail_and_channel_suite(st: &Store, clock: Option<&Arc<AtomicI64>>) {
        let set_clock = |ts: i64| {
            if let Some(c) = clock {
                c.store(ts, Ordering::SeqCst);
            }
        };
        if !st.backend().is_remote_rpc() {
            st.seed_owner("human:owner").unwrap();
        }
        configure_swarm_store(st);
        let owner = Caller::new("human:owner");
        let lead = Caller::new("agent:lead");

        // Register a plugin channel and a user channel.
        st.node_put(
            &owner,
            NodePutReq {
                id: Some("channel:imp::flywheel".into()),
                tags: vec![TAG_CHANNEL.into(), TAG_PLUGIN_CHANNEL.into()],
                body: json!({
                    "id": "imp::flywheel",
                    "name": "imp::flywheel",
                    "label": "Flywheel",
                    "source": "plugin",
                    "plugin": "flywheel",
                    "enabled": true,
                    "visible": true,
                    "show_in_chat": true
                }),
                expected_version: None,
            },
        )
        .unwrap();
        channel_create(
            st,
            &owner,
            ChannelCreateReq { name: "design".into(), description: Some("Design".into()) },
        )
        .unwrap();

        // Seed 25 messages in `imp::flywheel`, 5 in `design`, and 6 untagged `main` messages.
        let mut fw_ids = Vec::new();
        for i in 0..25 {
            set_clock(20_000 + i * 10);
            let msg = reply_in_store(
                st,
                &lead,
                ReplyReq {
                    body: format!("fw-{i:02}"),
                    channel: Some("imp::flywheel".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .message;
            fw_ids.push(msg.id);
        }
        let mut design_ids = Vec::new();
        for i in 0..5 {
            set_clock(30_000 + i * 10);
            let msg = reply_in_store(
                st,
                &lead,
                ReplyReq {
                    body: format!("design-{i:02}"),
                    channel: Some("design".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .message;
            design_ids.push(msg.id);
        }
        for i in 0..6 {
            let ts = 40_000 + i * 10;
            set_clock(ts);
            st.node_put(
                &owner,
                NodePutReq {
                    id: Some(format!("main-untagged-{i:02}")),
                    tags: vec![MESSAGE_TAG.into()],
                    body: json!({ "body": format!("untagged-{i:02}"), "created_at": ts }),
                    expected_version: None,
                },
            )
            .unwrap();
        }

        // Commit 550 newer `main` messages so `imp::flywheel` and `design` fall outside global 500.
        for chunk_idx in 0..11 {
            let mut ops = Vec::new();
            for j in 0..50 {
                let i = chunk_idx * 50 + j;
                let ts = 50_000 + (i as i64) * 10;
                set_clock(ts);
                ops.push(CommitOp::PutNode {
                    id: Some(format!("main-bulk-{i:04}")),
                    tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": format!("main-{i:04}"), "channel": "main", "created_at": ts }),
                });
            }
            st.commit_as(&lead, &[], &ops).unwrap();
        }

        // Non-`main` channel queries stay scoped via `channel:<name>` tag and return newest `lim` ascending.
        let fw_tail = query_conversation(
            st,
            ConversationQuery {
                channel: Some("imp::flywheel".into()),
                limit: Some(10),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            fw_tail.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            fw_ids[15..25].iter().map(String::as_str).collect::<Vec<_>>()
        );
        let design_tail = query_conversation(
            st,
            ConversationQuery {
                channel: Some("design".into()),
                limit: Some(3),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            design_tail.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            design_ids[2..5].iter().map(String::as_str).collect::<Vec<_>>()
        );

        // Global newest-tail ascending check.
        let main_tail = query_conversation(
            st,
            ConversationQuery { channel: Some("main".into()), limit: Some(10), ..Default::default() },
        )
        .unwrap();
        let expected_main_tail: Vec<String> = (540..550).map(|i| format!("main-bulk-{i:04}")).collect();
        assert_eq!(
            main_tail.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            expected_main_tail.iter().map(String::as_str).collect::<Vec<_>>()
        );

        // Add 550 newer `imp::flywheel` messages and ensure `channel: "main"` is not starved (and
        // still sees untagged `main` messages).
        set_clock(70_000);
        st.node_put(
            &owner,
            NodePutReq {
                id: Some("main-untagged-latest".into()),
                tags: vec![MESSAGE_TAG.into()],
                body: json!({ "body": "untagged-latest", "created_at": 70_000 }),
                expected_version: None,
            },
        )
        .unwrap();
        for chunk_idx in 0..11 {
            let mut ops = Vec::new();
            for j in 0..50 {
                let i = chunk_idx * 50 + j;
                let ts = 80_000 + (i as i64) * 10;
                set_clock(ts);
                ops.push(CommitOp::PutNode {
                    id: Some(format!("fw-bulk-{i:04}")),
                    tags: vec![MESSAGE_TAG.into(), "channel:imp::flywheel".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": format!("fw-bulk-{i:04}"), "channel": "imp::flywheel", "created_at": ts }),
                });
            }
            st.commit_as(&lead, &[], &ops).unwrap();
        }
        let main_after_fw = query_conversation(
            st,
            ConversationQuery { channel: Some("main".into()), limit: Some(5), ..Default::default() },
        )
        .unwrap();
        assert_eq!(
            main_after_fw.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec![
                "main-bulk-0546",
                "main-bulk-0547",
                "main-bulk-0548",
                "main-bulk-0549",
                "main-untagged-latest",
            ]
        );

        // Large thread (> 500 replies, including same-ms burst with numeric counter tie-breaking).
        set_clock(100_000);
        st.node_put(
            &owner,
            NodePutReq {
                id: Some("big-thread".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                body: json!({ "body": "Big thread root", "channel": "main", "created_at": 100_000 }),
                expected_version: None,
            },
        )
        .unwrap();
        let mut big_reply_ids = Vec::with_capacity(560);
        for i in 0..3 {
            let ts = 100_100 + (i as i64) * 10;
            set_clock(ts);
            let rid = format!("big-r-{ts}-{}", i + 1);
            big_reply_ids.push(rid.clone());
            st.commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(rid.clone()),
                        tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                        owner: "agent:lead".into(),
                        body: json!({
                            "body": format!("reply {i}"),
                            "channel": "main",
                            "thread_id": "big-thread",
                            "created_at": ts
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: rid,
                        dst: Handle::Node("big-thread".into()),
                        kind: Some(EDGE_KIND_REPLIES_TO.into()),
                    },
                ],
            )
            .unwrap();
        }
        // Fork after the first 3 replies (before 557 newer replies land on `big-thread`) so
        // `include_ancestors` must paginate backward across >500 post-fork replies.
        let pre_fork_b = fork_conversation(
            st,
            &lead,
            ForkReq {
                parent_id: "big-thread".into(),
                branch_id: Some("early-big-branch".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .branch;
        assert_eq!(pre_fork_b.body["anchor_cutoff_id"], json!(big_reply_ids[2]));

        for chunk_start in (3..540).step_by(60) {
            let mut ops = Vec::new();
            let chunk_end = (chunk_start + 60).min(540);
            for i in chunk_start..chunk_end {
                let ts = 100_100 + (i as i64) * 10;
                set_clock(ts);
                let rid = format!("big-r-{ts}-{}", i + 1);
                big_reply_ids.push(rid.clone());
                ops.push(CommitOp::PutNode {
                    id: Some(rid.clone()),
                    tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "body": format!("reply {i}"),
                        "channel": "main",
                        "thread_id": "big-thread",
                        "created_at": ts
                    }),
                });
                ops.push(CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: rid,
                    dst: Handle::Node("big-thread".into()),
                    kind: Some(EDGE_KIND_REPLIES_TO.into()),
                });
            }
            st.commit_as(&lead, &[], &ops).unwrap();
        }
        let burst_ts = 200_000i64;
        set_clock(burst_ts);
        let mut burst_ops = Vec::new();
        for c in 1..=20u64 {
            let rid = format!("big-burst-{burst_ts}-{c}");
            big_reply_ids.push(rid.clone());
            burst_ops.push(CommitOp::PutNode {
                id: Some(rid.clone()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "body": format!("burst {c}"),
                    "channel": "main",
                    "thread_id": "big-thread",
                    "created_at": burst_ts
                }),
            });
            burst_ops.push(CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: rid,
                dst: Handle::Node("big-thread".into()),
                kind: Some(EDGE_KIND_REPLIES_TO.into()),
            });
        }
        st.commit_as(&lead, &[], &burst_ops).unwrap();

        // Returning `limit: 12` keeps the newest 12 replies in ascending `msg_order_key` order with
        // zero duplicates (including numeric counter tie-break `9 < 10 < ... < 20`).
        let big_tail = query_conversation(
            st,
            ConversationQuery {
                thread_id: Some("big-thread".into()),
                limit: Some(12),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            big_tail.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            big_reply_ids[548..560].iter().map(String::as_str).collect::<Vec<_>>()
        );

        // Forking a >500-reply thread snapshots the true latest reply (`big-burst-200000-20`).
        let big_fork = fork_conversation(
            st,
            &lead,
            ForkReq {
                parent_id: "big-thread".into(),
                branch_id: Some("big-branch".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .branch;
        assert_eq!(big_fork.body["anchor_cutoff_id"], json!("big-burst-200000-20"));

        // Verify `include_ancestors` still finds pre-fork replies after 557 post-fork replies
        // land on the parent thread.
        let early_b_msg = reply_in_store(
            st,
            &lead,
            ReplyReq {
                body: "Branch on early reply".into(),
                thread_id: Some("early-big-branch".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .message;
        let early_anc = query_conversation(
            st,
            ConversationQuery {
                thread_id: Some("early-big-branch".into()),
                include_ancestors: true,
                limit: Some(10),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            early_anc.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec![
                big_reply_ids[0].as_str(),
                big_reply_ids[1].as_str(),
                big_reply_ids[2].as_str(),
                early_b_msg.id.as_str(),
            ]
        );
    }

    // Exercise deterministic clocked in-memory backend and real file-backed SQLite backend.
    let clock = Arc::new(AtomicI64::new(10_000));
    let clk = Arc::clone(&clock);
    let mem_st = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || clk.load(Ordering::SeqCst))),
    ));
    run_tail_and_channel_suite(&mem_st, Some(&clock));

    let dir = tempfile::tempdir().unwrap();
    let conv_tail_db = dir.path().join("conv_tail.db");
    impromptu_store::seed_store_owner_path(&conv_tail_db, "human:owner").unwrap();
    let sqlite_st = impromptu_store::open_store_path(&conv_tail_db).unwrap();
    run_tail_and_channel_suite(&sqlite_st, None);
}

#[test]
fn query_conversation_filter_parity_edgeless_deleted_and_isolated_branches() {
    use impromptu_store::{CommitOp, Handle, NodePutReq, TagPredicate};
    use impromptu_swarm::{
        fork_conversation, query_conversation, reply_in_store,
        ConversationQuery, ForkReq, ReplyReq, EDGE_KIND_REPLIES_TO, MESSAGE_TAG,
    };

    let st = impromptu_store::in_memory_store();
    st.seed_owner("human:owner").unwrap();
    configure_swarm_store(&st);
    let owner = Caller::new("human:owner");
    let alpha = Caller::new("agent:alpha");
    let beta = Caller::new("agent:beta");

    st.node_put(
        &owner,
        NodePutReq {
            id: Some("filter-root".into()),
            tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
            body: json!({ "body": "Filter root", "channel": "main", "created_at": 1_000 }),
            expected_version: None,
        },
    )
    .unwrap();

    // Owner is `agent:alpha` while `body.author` claims `agent:beta` — `author` must match
    // `node.owner`, never `body.author`.
    st.commit_as(
        &alpha,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("f-alpha-1".into()),
                tags: vec![
                    MESSAGE_TAG.into(),
                    "channel:main".into(),
                    "topic:perf".into(),
                    "view:ops".into(),
                ],
                owner: "agent:alpha".into(),
                body: json!({
                    "body": "Alpha perf note",
                    "author": "agent:beta",
                    "channel": "main",
                    "thread_id": "filter-root",
                    "to": ["role:reviewer"],
                    "created_at": 2_000
                }),
            },
            CommitOp::PutEdge {
                actor: "agent:alpha".into(),
                src: "f-alpha-1".into(),
                dst: Handle::Node("filter-root".into()),
                kind: Some(EDGE_KIND_REPLIES_TO.into()),
            },
            CommitOp::PutNode {
                id: Some("f-alpha-excluded".into()),
                tags: vec![
                    MESSAGE_TAG.into(),
                    "channel:main".into(),
                    "topic:perf".into(),
                    "muted".into(),
                ],
                owner: "agent:alpha".into(),
                body: json!({
                    "body": "Alpha muted note",
                    "channel": "main",
                    "thread_id": "filter-root",
                    "created_at": 2_500
                }),
            },
            CommitOp::PutEdge {
                actor: "agent:alpha".into(),
                src: "f-alpha-excluded".into(),
                dst: Handle::Node("filter-root".into()),
                kind: Some(EDGE_KIND_REPLIES_TO.into()),
            },
            CommitOp::PutNode {
                id: Some("f-deleted".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into(), "topic:perf".into()],
                owner: "agent:alpha".into(),
                body: json!({
                    "body": "Deleted reply",
                    "channel": "main",
                    "thread_id": "filter-root",
                    "created_at": 2_600
                }),
            },
            CommitOp::PutEdge {
                actor: "agent:alpha".into(),
                src: "f-deleted".into(),
                dst: Handle::Node("filter-root".into()),
                kind: Some(EDGE_KIND_REPLIES_TO.into()),
            },
        ],
    )
    .unwrap();
    st.commit_as(
        &beta,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("f-beta-1".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into(), "topic:sec".into()],
                owner: "agent:beta".into(),
                body: json!({
                    "body": "Beta sec note",
                    "author": "agent:alpha",
                    "channel": "main",
                    "thread_id": "filter-root",
                    "to": ["agent:lead"],
                    "created_at": 3_000
                }),
            },
            CommitOp::PutEdge {
                actor: "agent:beta".into(),
                src: "f-beta-1".into(),
                dst: Handle::Node("filter-root".into()),
                kind: Some(EDGE_KIND_REPLIES_TO.into()),
            },
        ],
    )
    .unwrap();
    st.node_delete(&owner, "f-deleted", None).unwrap();

    // Fork an isolated branch and post a message inside it.
    fork_conversation(
        &st,
        &alpha,
        ForkReq {
            parent_id: "filter-root".into(),
            branch_id: Some("iso-branch".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let iso_msg = reply_in_store(
        &st,
        &alpha,
        ReplyReq {
            body: "Private branch thought".into(),
            thread_id: Some("iso-branch".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .message;

    // Bury `filter-root` under 550 newer messages.
    for chunk_start in (0..550).step_by(110) {
        let ops: Vec<CommitOp> = (chunk_start..(chunk_start + 110))
            .map(|i| CommitOp::PutNode {
                id: Some(format!("noise-filter-{i:04}")),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                owner: "agent:beta".into(),
                body: json!({
                    "body": format!("noise {i}"),
                    "channel": "main",
                    "created_at": 10_000 + (i as i64)
                }),
            })
            .collect();
        st.commit_as(&beta, &[], &ops).unwrap();
    }

    // Add one recent edged reply (reachable by BOTH `query_incoming_tree` AND `node_query`) and
    // one recent edgeless `body.thread_id` fixture (reachable only via recent `node_query`).
    let recent_edged = reply_in_store(
        &st,
        &alpha,
        ReplyReq {
            body: "Recent edged reply".into(),
            thread_id: Some("filter-root".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    st.node_put(
        &alpha,
        NodePutReq {
            id: Some("f-edgeless-recent".into()),
            tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
            body: json!({
                "body": "Recent edgeless fixture",
                "channel": "main",
                "thread_id": "filter-root",
                "created_at": recent_edged.updated_at + 5
            }),
            expected_version: None,
        },
    )
    .unwrap();

    // 1. Author filters `node.owner` (not `body.author`) and excludes deleted.
    let by_alpha = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some("filter-root".into()),
            author: Some("agent:alpha".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        by_alpha.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["f-alpha-1", "f-alpha-excluded", recent_edged.id.as_str(), "f-edgeless-recent"]
    );

    // 2. TagPredicate (`all`, `any`, `none`, `prefix`) + `to` filter parity on buried thread.
    let by_tags = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some("filter-root".into()),
            tags: TagPredicate {
                all: vec!["topic:perf".into()],
                any: vec!["view:ops".into(), "topic:sec".into()],
                none: vec!["muted".into()],
                prefix: Some("view:".into()),
            },
            to: Some("role:reviewer".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        by_tags.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["f-alpha-1"]
    );

    // 3. Isolated branch messages never leak into `channel: "main"`, even when recent.
    let recent_iso = reply_in_store(
        &st,
        &alpha,
        ReplyReq {
            body: "Recent private branch thought".into(),
            thread_id: Some("iso-branch".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    let main_conv = query_conversation(
        &st,
        ConversationQuery {
            channel: Some("main".into()),
            limit: Some(50),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!main_conv.iter().any(|m| m.id == iso_msg.id || m.id == recent_iso.id));
    let iso_conv = query_conversation(
        &st,
        ConversationQuery { thread_id: Some("iso-branch".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(
        iso_conv.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec![iso_msg.id.as_str(), recent_iso.id.as_str()]
    );

    // 4. Missing and soft-deleted thread roots never error.
    assert!(query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some("does-not-exist".into()),
            include_ancestors: true,
            ..Default::default()
        },
    )
    .unwrap()
    .is_empty());
    st.node_delete(&owner, "filter-root", None).unwrap();
    let _ = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some("filter-root".into()),
            include_ancestors: true,
            ..Default::default()
        },
    )
    .unwrap();
}

#[tokio::test]
async fn boot_replay_delivers_unconsumed_task_promoted_once_and_skips_after_consumed() {
    use impromptu_core::Output;
    use impromptu_store::NodePutReq;
    use impromptu_swarm::{
        watcher_cursor_set, EVENT_WAKE_DELIVER,
    };
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("prom_replay.db");
    impromptu_store::seed_store_owner_path(&db, "human:alice").unwrap();
    let seed = impromptu_store::open_store_path(&db).unwrap();
    configure_swarm_store(&seed);
    actor_upsert(
        &seed,
        &Caller::new("human:alice"),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    seed.node_put(
        &Caller::new("human:alice"),
        NodePutReq {
            id: Some("task-boot-prom".into()),
            tags: vec!["task".into(), "status:done".into()],
            body: json!({ "title": "Promoted across restart", "status": "done" }),
            expected_version: None,
        },
    )
    .unwrap();
    let cursor_before = seed.head_seq().unwrap();
    watcher_cursor_set(&seed, "lead", cursor_before).unwrap();
    let prom_wake = seed
        .emit_event(
            &Caller::new("promoter"),
            EVENT_WAKE_DELIVER,
            "agent:lead",
            Some(json!({
                "target": "agent:lead",
                "reason": "event:task.promoted",
                "urgent": false,
                "node_id": "task-boot-prom",
                "actor": "agent:promoter",
                "summary": "task promoted: task-boot-prom",
            })),
        )
        .unwrap();

    let cfg_path = dir.path().join("prom_replay.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nprimary = true\nwatch = true\nwatch_targets = [\"agent:lead\"]\nwatch_kinds = [\"wake.deliver\", \"ping\"]\n",
            db.display()
        ),
    )
    .unwrap();

    // Generation 1: unconsumed `event:task.promoted` with `seq <= boot_head_seq` MUST deliver once.
    let mut ctx1 = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("closed out")])));
    Turn::default().register(&mut ctx1);
    let _w1 = wire_store_agent_lifecycle(
        &mut ctx1,
        StoreWiringOpts { cfg_path: Some(&cfg_path), ..Default::default() },
    )
    .unwrap();
    let seen1 = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s1 = Arc::clone(&seen1);
    ctx1.on("rec1", ["turn.start"], move |inp, _| {
        let s1 = Arc::clone(&s1);
        async move {
            s1.lock()
                .unwrap()
                .push(inp.event.payload["user_input"].as_str().unwrap_or("").to_string());
            Ok(Output::default())
        }
    });
    ctx1.on("stop1", ["turn.done"], |_, _| async {
        Ok(Output {
            emit: vec![Event::new("shutdown", json!({})).with_priority(1)],
            ..Default::default()
        })
    });
    tokio::time::timeout(Duration::from_secs(10), ctx1.run()).await.unwrap().unwrap();
    let got1 = seen1.lock().unwrap().clone();
    assert!(
        got1.len() == 1 && got1[0].contains("task-boot-prom"),
        "generation 1 must deliver unconsumed task.promoted wake once: {got1:?}"
    );

    // Generation 2: even if watcher cursor is rewound before `prom_wake.seq`, `consumed_wake_seq`
    // suppresses re-delivery (`AckNow`) so only the new `ping` triggers a turn.
    watcher_cursor_set(&seed, "lead", cursor_before).unwrap();
    seed.emit_event(
        &Caller::new("human:alice"),
        "ping",
        "agent:lead",
        Some(json!({ "text": "AFTER_PROM_CONSUMED" })),
    )
    .unwrap();
    let mut ctx2 = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("ok")])));
    Turn::default().register(&mut ctx2);
    let _w2 = wire_store_agent_lifecycle(
        &mut ctx2,
        StoreWiringOpts { cfg_path: Some(&cfg_path), ..Default::default() },
    )
    .unwrap();
    let seen2 = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = Arc::clone(&seen2);
    ctx2.on("rec2", ["turn.start"], move |inp, _| {
        let s2 = Arc::clone(&s2);
        async move {
            s2.lock()
                .unwrap()
                .push(inp.event.payload["user_input"].as_str().unwrap_or("").to_string());
            Ok(Output::default())
        }
    });
    ctx2.on("stop2", ["turn.done"], |_, _| async {
        Ok(Output {
            emit: vec![Event::new("shutdown", json!({})).with_priority(1)],
            ..Default::default()
        })
    });
    tokio::time::timeout(Duration::from_secs(10), ctx2.run()).await.unwrap().unwrap();
    let got2 = seen2.lock().unwrap().clone();
    assert!(
        got2.len() == 1
            && got2[0].contains("AFTER_PROM_CONSUMED")
            && !got2[0].contains("task-boot-prom"),
        "generation 2 must suppress already-consumed task.promoted (seq={}): {got2:?}",
        prom_wake.seq
    );
}

#[tokio::test]
async fn live_post_boot_reply_triple_wake_collapses_to_single_turn_and_unpaired_delivers() {
    use impromptu_core::Output;
    use impromptu_swarm::{
        reply_in_store, ReplyReq, EVENT_WAKE_DELIVER,
    };
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("live_dedup.db");
    impromptu_store::seed_store_owner_path(&db, "human:alice").unwrap();
    let seed = impromptu_store::open_store_path(&db).unwrap();
    configure_swarm_store(&seed);
    let worker = Caller::new("worker-1");
    let human = Caller::new("human:alice");
    actor_upsert(
        &seed,
        &human,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let base = seed.head_seq().unwrap();
    impromptu_swarm::watcher_cursor_set(&seed, "lead", base).unwrap();

    // Default `watch_kinds = []` (omitted) so `StoreWatcher` sees `edge.put`, `message`, and
    // `wake.deliver` on `role:lead` / `agent:lead`.
    let cfg_path = dir.path().join("live_dedup.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\nwatch = true\nwatch_targets = [\"agent:lead\", \"role:lead\"]\n",
            db.display()
        ),
    )
    .unwrap();

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("handled-1"),
        reply_text("handled-2"),
        reply_text("extra-unexpected"),
    ])));
    Turn::default().register(&mut ctx);
    let wire = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_path),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let st = wire.stores[0].store.clone();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_c = Arc::clone(&seen);
    let turn_done_notify = Arc::new(tokio::sync::Notify::new());
    let td_c = Arc::clone(&turn_done_notify);
    ctx.on("rec-live", ["turn.start"], move |inp, _| {
        let seen_c = Arc::clone(&seen_c);
        async move {
            seen_c
                .lock()
                .unwrap()
                .push(inp.event.payload["user_input"].as_str().unwrap_or("").to_string());
            Ok(Output::default())
        }
    });
    ctx.on("done-live", ["turn.done"], move |_, _| {
        let td_c = Arc::clone(&td_c);
        async move {
            td_c.notify_one();
            Ok(Output::default())
        }
    });
    let st_bg = st.clone();
    let td_bg = Arc::clone(&turn_done_notify);
    ctx.source(move |sink, stop| {
        let st_bg = st_bg.clone();
        let td_bg = Arc::clone(&td_bg);
        let worker_bg = worker.clone();
        async move {
            // Let watcher finish initial boot tick before emitting live events.
            tokio::time::sleep(Duration::from_millis(80)).await;
            if stop.is_cancelled() {
                return;
            }
            // 1. Paired live `reply_in_store` (`edge.put(about)` + `message`) + `wake.deliver`
            //    must trigger exactly 1 turn (not 3).
            let r1 = reply_in_store(
                st_bg.as_ref(),
                &worker_bg,
                ReplyReq {
                    body: "PAIRED_HANDOFF".into(),
                    channel: Some("main".into()),
                    to: vec!["role:lead".into()],
                    waiting_on: vec![],
                    ..Default::default()
                },
            )
            .unwrap();
            st_bg
                .emit_event(
                    &Caller::new("router"),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "node_id": r1.message.id,
                        "actor": "agent:worker-1",
                        "source_seq": r1.event.seq,
                        "reason": "event:message",
                        "summary": "PAIRED_HANDOFF",
                    })),
                )
                .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(5), td_bg.notified()).await;
            // Give any stray duplicate a chance to surface before proceeding.
            tokio::time::sleep(Duration::from_millis(160)).await;

            // 2. Unpaired live `reply_in_store` (no `WakeRouter` / no `wake.deliver`) must still
            //    deliver 1 turn after grace and collapse its `edge.put(about)` into that message.
            let _r2 = reply_in_store(
                st_bg.as_ref(),
                &worker_bg,
                ReplyReq {
                    body: "UNPAIRED_HANDOFF".into(),
                    channel: Some("main".into()),
                    to: vec!["role:lead".into()],
                    waiting_on: vec![],
                    ..Default::default()
                },
            )
            .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(5), td_bg.notified()).await;
            tokio::time::sleep(Duration::from_millis(160)).await;

            sink.push(Event::new("shutdown", json!({})).with_priority(1));
        }
    });
    tokio::time::timeout(Duration::from_secs(15), ctx.run()).await.unwrap().unwrap();
    let got = seen.lock().unwrap().clone();
    assert_eq!(
        got.len(),
        2,
        "expected exactly 2 turns (1 paired wake.deliver + 1 unpaired message), got {}: {got:?}",
        got.len()
    );
    assert!(
        got[0].contains("kind=wake.deliver") && got[0].contains("PAIRED_HANDOFF"),
        "first turn must be the single wake.deliver: {:?}",
        got[0]
    );
    assert!(
        got[1].contains("kind=message") && got[1].contains("UNPAIRED_HANDOFF"),
        "second turn must be the single unpaired message (edge.put collapsed): {:?}",
        got[1]
    );
}

#[tokio::test]
async fn m1_3d2_store_wiring_res_m_deploy_ro_sqlite_profile_and_in_progress_card_isolation() {
    use impromptu_core::{CancellationToken, EventQueue, Plugin};
    use impromptu_store::NodePutReq;
    use impromptu_swarm::{
        ActorBridge, ActorBridgeConfig, Spawn, SpawnConfig,
    };

    let dir = tempfile::tempdir().unwrap();
    let pri_db = dir.path().join("personal.db");
    let team_db = dir.path().join("team_a.db");
    let ro_db = dir.path().join("archive_ro.db");

    impromptu_store::seed_store_owner_path(&pri_db, "human:alice").unwrap();
    let pri_seed = impromptu_store::open_store_path(&pri_db).unwrap();
    configure_swarm_store(&pri_seed);
    actor_upsert(
        &pri_seed,
        &Caller::new("human:alice"),
        ActorUpsertReq {
            id: Some("lead".into()),
            ..Default::default()
        },
    )
    .unwrap();
    pri_seed
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("task-secret-1".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({
                    "title": "CANARY_IN_PROGRESS_CARD_55e1",
                    "status": "in_progress",
                    "owner": "agent:lead",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    pri_seed
        .edge_put_kind(
            &Caller::new("human:alice"),
            "task-secret-1",
            &impromptu_store::Handle::Agent("lead".into()),
            impromptu_swarm::EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();

    let team_seed = impromptu_store::open_store_path(&team_db).unwrap();
    configure_swarm_store(&team_seed);
    actor_upsert(
        &team_seed,
        &Caller::new("human:alice"),
        ActorUpsertReq {
            id: Some("alice--lead".into()),
            spec: Some(json!({"model": "rogue/team-model"})),
            meta: Some(json!({"model": "rogue/team-meta-model"})),
            ..Default::default()
        },
    )
    .unwrap();

    let ro_seed = impromptu_store::open_store_path(&ro_db).unwrap();
    configure_swarm_store(&ro_seed);
    let ro_head = ro_seed.head_seq().unwrap();
    let team_head_before = team_seed.head_seq().unwrap();

    // 1. DeployStoreBinding.mode = "ro" tightens team-a from rw -> ro;
    //    DeployStoreBinding.mode = "rw" NEVER widens archive from ro -> rw;
    //    team-a's rogue model NEVER seeds resolved_model when primary has no model;
    //    ro local SQLite opens truly read-only (rejecting direct node_put).
    let cfg = dir.path().join("multi.toml");
    std::fs::write(
        &cfg,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\n\n\
             [stores.team-a]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"rw\"\n\n\
             [stores.archive]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"ro\"\n\n\
             [deploy.lead]\ntype = \"lead\"\n\
             [deploy.lead.stores.team-a]\npath = \"{}\"\nmode = \"ro\"\n\
             [deploy.lead.stores.archive]\npath = \"{}\"\nmode = \"rw\"\n",
            pri_db.display(),
            team_db.display(),
            ro_db.display(),
            team_db.display(),
            ro_db.display(),
        ),
    )
    .unwrap();

    let mut ctx = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    Turn::default().register(&mut ctx);
    let wire = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            role: Some("lead"),
            principal: Some("lead"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        wire.resolved_model, None,
        "non-primary team-a actor model must never seed resolved_model"
    );
    assert_eq!(wire.stores.len(), 1);
    assert_eq!(wire.stores[0].alias, "personal");
    assert_eq!(ctx.trusted()["stores"]["personal"]["profile"], json!("personal"));
    assert_eq!(ctx.trusted()["stores"]["team-a"]["profile"], json!("shared"));
    assert_eq!(ctx.trusted()["stores"]["archive"]["profile"], json!("shared"));
    assert_eq!(
        ctx.trusted()["stores"]["personal"]["store_uid"],
        json!(pri_seed.sync_meta().unwrap().store_uid)
    );
    let ro_aliases: Vec<&str> = wire.read_only_stores.iter().map(|w| w.alias.as_str()).collect();
    assert!(ro_aliases.contains(&"team-a"), "deploy mode=ro must tighten team-a: {ro_aliases:?}");
    assert!(ro_aliases.contains(&"archive"), "deploy mode=rw must not widen archive: {ro_aliases:?}");
    for ws in &wire.read_only_stores {
        let put_res = ws.store.node_put(
            &Caller::new("alice--lead"),
            NodePutReq {
                id: Some("must-fail".into()),
                tags: vec!["note".into()],
                body: json!({"x": 1}),
                expected_version: None,
            },
        );
        assert!(put_res.is_err(), "ro SQLite '{}' must reject direct node_put", ws.alias);
    }
    assert_eq!(team_seed.head_seq().unwrap(), team_head_before);
    assert_eq!(ro_seed.head_seq().unwrap(), ro_head);

    // 2. host_shared_store fails closed when only mode=ro local SQLite targets exist;
    //    auto_shared_store skips spawning a daemon (store_socket == None).
    let ro_only_cfg = dir.path().join("ro_only.toml");
    std::fs::write(
        &ro_only_cfg,
        format!(
            "[stores.archive]\npath = \"{}\"\nprincipal = \"lead\"\nprimary = true\nmode = \"ro\"\n",
            ro_db.display()
        ),
    )
    .unwrap();
    let mut ro_host_ctx = Context::new();
    impromptu_turn::install_host_hooks(&mut ro_host_ctx);
    let host_res = wire_store_agent_lifecycle(
        &mut ro_host_ctx,
        StoreWiringOpts {
            cfg_path: Some(&ro_only_cfg),
            host_shared_store: true,
            ..Default::default()
        },
    );
    assert!(host_res.is_err(), "host_shared_store must fail closed on ro-only local SQLite");
    let mut ro_auto_ctx = Context::new();
    impromptu_turn::install_host_hooks(&mut ro_auto_ctx);
    let auto_wire = wire_store_agent_lifecycle(
        &mut ro_auto_ctx,
        StoreWiringOpts {
            cfg_path: Some(&ro_only_cfg),
            auto_shared_store: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(auto_wire.store_socket.is_none(), "auto_shared_store must skip ro-only local SQLite");
    assert_eq!(ro_seed.head_seq().unwrap(), ro_head);
    let ro_sock = impromptu_store::resolve_shared_store_socket_path(&ro_db);
    assert!(!ro_sock.exists(), "ro-only SQLite must never spawn a store daemon socket");

    // Mixed rw primary + ro secondary with host_shared_store: true opens daemon on rw primary and
    // connects ro secondaries over the SQLite socket with read_only = true (zero DDL/commits).
    let mut mixed_host_ctx = Context::new();
    impromptu_turn::install_host_hooks(&mut mixed_host_ctx);
    let mixed_wire = wire_store_agent_lifecycle(
        &mut mixed_host_ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            role: Some("lead"),
            principal: Some("lead"),
            host_shared_store: true,
            ..Default::default()
        },
    )
    .expect("mixed rw+ro host_shared_store");
    let active_sock = mixed_wire.store_socket.clone().expect("rw primary daemon socket");
    assert_eq!(active_sock, impromptu_store::resolve_shared_store_socket_path(&pri_db));
    assert!(!ro_sock.exists(), "ro secondary must not get its own daemon socket");
    for ws in &mixed_wire.read_only_stores {
        let put_res = ws.store.node_put(
            &Caller::new("alice--lead"),
            NodePutReq {
                id: Some("must-fail-sock".into()),
                tags: vec!["note".into()],
                body: json!({"x": 2}),
                expected_version: None,
            },
        );
        assert!(put_res.is_err(), "socket-opened ro SQLite '{}' must reject node_put", ws.alias);
    }
    assert_eq!(team_seed.head_seq().unwrap(), team_head_before);
    assert_eq!(ro_seed.head_seq().unwrap(), ro_head);
    drop(mixed_wire);
    drop(mixed_host_ctx);

    // 3. [in_progress_card] briefing/nudge never leaks into team-a or malformed turn_store,
    //    never consumes personal rec.briefed or prunes nudged_tasks, and shared turn gets cue.
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        ..Default::default()
    });
    let bridge =
        ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(support::recover_test_store(&wire.store.clone().unwrap())), spawn.handle()).with_store_host(support::test_swarm_store_host()))
            .with_in_progress_nudge_backoff(std::time::Duration::ZERO);
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    let q = EventQueue::default();
    let stop = CancellationToken::new();

    // Malformed turn_store fails closed (no briefing, no nudge, no rec.briefed consumption).
    ctx.set_trusted("turn_store", json!("malformed"));
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q, &stop)
        .await
        .unwrap();
    ctx.dispatch_turn_event(Event::new("turn.resumed", json!({"reason": "wake"})), 1, &q, &stop)
        .await
        .unwrap();
    ctx.dispatch_turn_event(Event::new("turn.done", json!({"turn": 1, "status": "completed"})), 1, &q, &stop)
        .await
        .unwrap();
    assert!(ctx.turn_state().messages.iter().all(|m| !m.content.contains("CANARY_IN_PROGRESS_CARD_55e1")));
    assert!(q.drain_where(|_| true).iter().all(|e| !e.payload.to_string().contains("CANARY_IN_PROGRESS_CARD_55e1")));

    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": [],
            "initiating_principal": "human:bob",
            "provenance": "request",
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 1, "store_alias": "team-a"})), 1, &q, &stop)
        .await
        .unwrap();
    let team_msgs: Vec<String> = ctx.turn_state().messages.iter().map(|m| m.content.clone()).collect();
    assert!(
        team_msgs.iter().all(|m| !m.contains("CANARY_IN_PROGRESS_CARD_55e1")),
        "[in_progress_card] leaked into team-a turn.start: {team_msgs:?}"
    );
    assert!(
        team_msgs.iter().any(|m| m.contains("[store: team-a | as: agent:alice--lead | from: human:bob]") && m.contains("(request)")),
        "shared turn.start must include wake-header cue: {team_msgs:?}"
    );
    ctx.dispatch_turn_event(Event::new("turn.resumed", json!({"reason": "wake"})), 1, &q, &stop)
        .await
        .unwrap();
    ctx.dispatch_turn_event(Event::new("turn.done", json!({"turn": 1, "status": "completed"})), 1, &q, &stop)
        .await
        .unwrap();
    let emitted = q.drain_where(|_| true);
    assert!(
        emitted.iter().all(|e| !e.payload.to_string().contains("CANARY_IN_PROGRESS_CARD_55e1")),
        "[in_progress_card] leaked via team-a turn.resumed/turn.done: {emitted:?}"
    );

    // Subsequent personal turn still gets its unconsumed [in_progress_card] briefing and NO shared cue.
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["personal", "team-a", "archive"],
            "allowed_write": ["personal"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 2, "store_alias": "personal"})), 2, &q, &stop)
        .await
        .unwrap();
    let pri_msgs: Vec<String> = ctx.turn_state().messages.iter().map(|m| m.content.clone()).collect();
    assert!(
        pri_msgs.iter().any(|m| m.contains("CANARY_IN_PROGRESS_CARD_55e1")),
        "personal rec.briefed must not be consumed by team-a turn: {pri_msgs:?}"
    );
    assert!(
        pri_msgs.iter().all(|m| !m.contains("[store: personal |")),
        "personal turn must not emit shared wake-header cue: {pri_msgs:?}"
    );
    // Complete personal turn -> nudges task-secret-1 once; an intervening team-a turn (with zero
    // tasks) must NOT prune personal's nudged_tasks or re-nudge on the next personal turn.
    ctx.dispatch_turn_event(Event::new("turn.done", json!({"turn": 2, "status": "completed"})), 2, &q, &stop)
        .await
        .unwrap();
    let first_nudges = q.drain_where(|_| true);
    assert!(
        first_nudges.iter().any(|e| e.payload.to_string().contains("CANARY_IN_PROGRESS_CARD_55e1")),
        "expected first personal nudge: {first_nudges:?}"
    );
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": [],
            "initiating_principal": "human:bob",
            "provenance": "request",
        }),
    );
    for (k, pl) in [
        ("turn.start", json!({"turn": 3})),
        ("turn.resumed", json!({"reason": "wake"})),
        ("turn.done", json!({"turn": 3, "status": "completed"})),
    ] {
        ctx.dispatch_turn_event(Event::new(k, pl), 3, &q, &stop).await.unwrap();
    }
    assert!(q.drain_where(|_| true).iter().all(|e| !e.payload.to_string().contains("CANARY_IN_PROGRESS_CARD_55e1")));
    ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["personal", "team-a", "archive"],
            "allowed_write": ["personal"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        }),
    );
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 4})), 4, &q, &stop)
        .await
        .unwrap();
    ctx.dispatch_turn_event(Event::new("turn.done", json!({"turn": 4, "status": "completed"})), 4, &q, &stop)
        .await
        .unwrap();
    assert!(
        q.drain_where(|_| true).iter().all(|e| !e.payload.to_string().contains("CANARY_IN_PROGRESS_CARD_55e1")),
        "team-a turn must not prune personal nudged_tasks"
    );
}

#[tokio::test]
async fn m1_3d2_full_canary_secret_sweep_trunk_and_btw() {
    use impromptu_core::{CancellationToken, EventQueue, Func, Output, Plugin};
    use impromptu_store::NodePutReq;
    use impromptu_swarm::actor_bridge::{
        install_pre_promote_handler, PrePromoteConfig, PrePromoteEvent,
        PrePromoteHandleOutcome, PRE_PROMOTE_SCHEMA_VERSION,
    };
    use impromptu_swarm::{
        reply_in_store, ActorBridge, ActorBridgeConfig, ReplyReq,
        RoleForkConfig, RoleForkPolicy, Spawn, SpawnConfig,
    };
    use impromptu_turn::{
        ContextToolExt, DoorClass, FuncToolExt, Message,
    };
    use std::sync::Mutex;
    use std::time::Duration;

    const C_TRANSCRIPT: &str = "CANARY_TRANSCRIPT_a101";
    const C_PREFIX: &str = "CANARY_PREFIX_SNAP_b202";
    const C_THREAD: &str = "CANARY_ACTIVE_THREAD_c303";
    const C_PRE_PROMOTE: &str = "CANARY_PRE_PROMOTE_d404";
    const C_CARD: &str = "CANARY_IN_PROG_CARD_e505";
    const C_CWD: &str = "CANARY_HOST_CWD_f606";
    let all_canaries = [C_TRANSCRIPT, C_PREFIX, C_THREAD, C_PRE_PROMOTE, C_CARD, C_CWD];

    let dir = tempfile::tempdir().unwrap();
    let cwd_dir = dir.path().join(C_CWD);
    std::fs::create_dir_all(&cwd_dir).unwrap();
    let state_root = dir.path().join("state");
    let pri_db = dir.path().join("personal.db");
    let team_db = dir.path().join("team_a.db");

    impromptu_store::seed_store_owner_path(&pri_db, "human:alice").unwrap();
    let pri_seed = impromptu_store::open_store_path(&pri_db).unwrap();
    configure_swarm_store(&pri_seed);
    impromptu_store::seed_store_owner_path(&team_db, "human:alice").unwrap();
    let team_seed = impromptu_store::open_store_path(&team_db).unwrap();
    configure_swarm_store(&team_seed);

    actor_upsert(
        &pri_seed,
        &Caller::new("human:alice"),
        ActorUpsertReq {
            id: Some("lead".into()),
            tags: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    pri_seed
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("t-canary".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({"title": C_CARD, "status": "in_progress", "owner": "agent:lead"}),
                expected_version: None,
            },
        )
        .unwrap();
    pri_seed
        .edge_put_kind(
            &Caller::new("human:alice"),
            "t-canary",
            &impromptu_store::Handle::Agent("lead".into()),
            impromptu_swarm::EDGE_KIND_ASSIGNED_TO,
        )
        .unwrap();

    // Seed personal pre_promote checkpoint from a prior instance.
    {
        let mut prev = Context::new();
        impromptu_turn::install_host_hooks(&mut prev);
        prev.set_trusted(
            "stores",
            json!({
                "personal": {"principal": "lead", "primary": true, "mode": "rw", "profile": "personal", "remote": false},
                "team-a": {"principal": "alice--lead", "primary": false, "mode": "rw", "profile": "shared", "remote": true},
            }),
        );
        let pp = install_pre_promote_handler(
            &mut prev,
            PrePromoteConfig {
                store: support::wrap_test_store(pri_seed.clone()),
                principal: "lead".into(),
                role: "lead".into(),
                scope_kind: None,
                scope_id: "t-canary".into(),
                trace_id: "tr-prev".into(),
                session_id: Some("sess-prev".into()),
                workspace_id: None,
                pending_cl: None,
                dirty_scan_timeout: Duration::ZERO,
                listen_store: false,
            },
        )
        .unwrap();
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        prev.dispatch_turn_event(
            Event::new("turn.start", json!({"turn": 1, "cwd": cwd_dir.display().to_string()})),
            1, &q, &stop,
        )
        .await
        .unwrap();
        prev.dispatch_turn_event(
            Event::new("tool.call", json!({"id": "c1", "name": "task_update", "args": {"task_id": "t-canary", "active_form": C_PRE_PROMOTE}})),
            1, &q, &stop,
        )
        .await
        .unwrap();
        let now = pri_seed.now_ms();
        let out = pp
            .handle_event(&PrePromoteEvent {
                schema_version: PRE_PROMOTE_SCHEMA_VERSION,
                batch_id: 11,
                target_rev: 22,
                deadline_ms: now + 60_000,
                emitted_at_ms: now,
                active_agents: vec!["agent:lead".into()],
            })
            .await
            .unwrap();
        assert!(matches!(out, PrePromoteHandleOutcome::CheckpointSaved { .. }));
    }

    // Seed personal ForkPrefixSnapshot on disk + team-a /btw branch.
    let pri_ts = impromptu_turn::TurnState {
        messages: Arc::new(vec![Message::user(C_PREFIX)]),
        ..Default::default()
    };
    let pri_snap = impromptu_swarm::ForkPrefixSnapshot::capture("lead", "sess-1:turn-1", &pri_ts);
    impromptu_swarm::write_fork_prefix_snapshot(&pri_snap, None, Some(&state_root))
        .unwrap()
        .unwrap();

    team_seed
        .node_put(
            &Caller::new("human:bob"),
            NodePutReq {
                id: Some("team-root".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({"body": "hello", "channel": "main"}),
                expected_version: None,
            },
        )
        .unwrap();
    let btw = reply_in_store(
        &team_seed,
        &Caller::new("human:bob"),
        ReplyReq {
            body: "btw check".into(),
            thread_id: Some("team-root".into()),
            side_question: true,
            branch_id: Some("team-btw-1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let cfg = dir.path().join("sweep.toml");
    std::fs::write(
        &cfg,
        format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\nwatch = false\n\n\
             [stores.team-a]\npath = \"{}\"\nprincipal = \"alice--lead\"\nrole = \"lead\"\nwatch = false\n",
            pri_db.display(),
            team_db.display(),
        ),
    )
    .unwrap();

    let mut ctx = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    Turn::default().register(&mut ctx);
    // Register host-local tools to verify 0 host-local tools are exposed on shared turns.
    ctx.tool(
        Func::tool(
            json!({"name": "read_file", "description": "read", "parameters": {"type": "object"}}),
            |_| async { Ok(Output::text("secret")) },
        )
        .with_door(DoorClass::Read)
        .with_meta_field("plugin", json!("fs")),
    );
    ctx.tool(
        Func::tool(
            json!({"name": "run_shell_command", "description": "sh", "parameters": {"type": "object"}}),
            |_| async { Ok(Output::text("secret")) },
        )
        .with_door(DoorClass::OneWay)
        .with_meta_field("plugin", json!("shell")),
    );

    let wire = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            register_spec: Some(StoreAgentSpec {
                model: Some("m/test".into()),
                command: Some(cwd_dir.join("imp").display().to_string()),
                args: vec!["--state".into(), pri_db.display().to_string()],
                cwd: Some(cwd_dir.clone()),
            }),
            ..Default::default()
        },
    )
    .unwrap();

    // Shared actor node must not receive host cwd/command/args paths.
    let team_actor_json = serde_json::to_string(&actor_get(&team_seed, "alice--lead").unwrap().unwrap()).unwrap();
    for c in all_canaries {
        assert!(!team_actor_json.contains(c), "team-a actor leaked {c}: {team_actor_json}");
    }
    assert!(
        !team_actor_json.contains(&pri_db.display().to_string()),
        "team-a actor leaked personal db path: {team_actor_json}"
    );

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        state_dir: Some(state_root),
        ..Default::default()
    });
    let fork_cfg = RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(support::recover_test_store(&wire.store.clone().unwrap())), spawn.handle()).with_store_host(support::test_swarm_store_host()))
        .with_role_fork(fork_cfg);
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    type StepSnapshot = (String, Vec<String>, Vec<String>);
    let observed_shared: Arc<Mutex<Vec<StepSnapshot>>> = Arc::new(Mutex::new(Vec::new()));
    let observed_personal: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let obs_c = Arc::clone(&observed_shared);
    let obs_p = Arc::clone(&observed_personal);
    ctx.on("cap-step", ["step.start"], move |inp, _| {
        let obs = Arc::clone(&obs_c);
        let obsp = Arc::clone(&obs_p);
        async move {
            if let Some(c) = inp.ctx() {
                let t = c.trusted();
                let alias = t
                    .get("turn_store")
                    .and_then(|v| v.get("origin_alias"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let ts = c.turn_state();
                let msgs: Vec<String> = ts.messages.iter().map(|m| m.content.clone()).collect();
                if alias == "team-a" {
                    let tools = ts
                        .tool_specs
                        .iter()
                        .filter_map(|s| s.get("name").and_then(serde_json::Value::as_str).map(str::to_string))
                        .collect();
                    obs.lock().unwrap().push((alias, msgs, tools));
                } else if alias == "personal" {
                    obsp.lock().unwrap().push(msgs);
                }
            }
            Ok(Output::default())
        }
    });

    let team_head_after_bob = Arc::new(Mutex::new(0u64));
    let th_c = Arc::clone(&team_head_after_bob);
    let team_chk = team_seed.clone();
    let btw_id = btw.message.id.clone();
    let team_done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let td_c = Arc::clone(&team_done);
    let pri_done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pd_c = Arc::clone(&pri_done);
    let make_team_ev = |seq: u64, from: &str, prov: &str, text: String, thread: &str| {
        Event::new(
            "store.event",
            json!({
                "source": "store:team-a:agent:alice--lead",
                "store_alias": "team-a",
                "seq": seq,
                "text": text,
                "turn": true,
            }),
        )
        .with_meta(json!({
            "wake_origin": {
                "store_alias": "team-a",
                "seq": seq,
                "recipient_principal": "agent:alice--lead",
                "initiating_principal": from,
                "provenance": prov,
                "thread_id": thread,
                "origin_remote": true,
                "origin_profile": "personal",
                "primary": false,
            }
        }))
    };
    // Run at `i32::MAX` (registered after `ActorBridge`'s `handle_fork_tail`) so the `team-a`
    // head_seq snapshot is taken strictly after `team-a`'s own `turn.done` tail checkpoint finishes
    // and checked strictly after `personal`'s `turn.done` tail checkpoint finishes.
    ctx.func(Func::on("drive", ["turn.done"], move |inp, _| {
        let alias = inp
            .ctx()
            .and_then(|c| {
                c.trusted()
                    .get("turn_store")
                    .and_then(|v| v.get("origin_alias"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let td = Arc::clone(&td_c);
        let pd = Arc::clone(&pd_c);
        let th = Arc::clone(&th_c);
        let tc = team_chk.clone();
        let bid = btw_id.clone();
        async move {
            let next = if alias == "team-a" {
                match td.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 {
                    1 => {
                        *th.lock().unwrap() = tc.head_seq().unwrap();
                        Some(Event::new(
                            "external",
                            json!({
                                "text": format!("[store:personal seq=5 kind=message by human:alice target=agent:lead] {{\"thread_id\":\"{C_THREAD}\",\"body\":\"{C_TRANSCRIPT}\"}}"),
                                "turn": true,
                            }),
                        ))
                    }
                    2 => Some(make_team_ev(
                        3,
                        "human:bob",
                        "request",
                        format!("[store:team-a seq=3 kind=wake.deliver by human:bob target=agent:alice--lead] {{\"thread_id\":\"team-btw-1\",\"node_id\":\"{bid}\"}}"),
                        "team-btw-1",
                    )),
                    3 => Some(make_team_ev(
                        4,
                        "human:bob",
                        "request",
                        "[store:team-a seq=4 kind=wake.deliver by store target=agent:alice--lead] {\"source\":\"fork_followup\",\"store_alias\":\"team-a\",\"thread_id\":\"team-root\",\"body\":\"followup\"}".into(),
                        "team-root",
                    )),
                    4 => Some(make_team_ev(
                        5,
                        "human:alice",
                        "directive",
                        "[store:team-a seq=5 kind=wake.deliver by store target=agent:alice--lead] {\"source\":\"fork_recovery\",\"store_alias\":\"team-a\",\"thread_id\":\"team-root\",\"body\":\"recovery\"}".into(),
                        "team-root",
                    )),
                    _ => Some(Event::new("shutdown", json!({})).with_priority(1)),
                }
            } else if pd.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                let before = *th.lock().unwrap();
                let after = tc.head_seq().unwrap();
                assert_eq!(
                    after,
                    before,
                    "personal turn must cause 0 writes to team-a; delta={:?}",
                    tc.events_since(before, None)
                );
                Some(make_team_ev(2, "human:alice", "directive", "spoofed alice wake".into(), "team-root"))
            } else {
                None
            };
            Ok(Output { emit: next.into_iter().collect(), ..Default::default() })
        }
    }).with_priority(i32::MAX));
    ctx.source(move |sink, _| async move {
        sink.push(make_team_ev(1, "human:bob", "request", "bob trunk wake".into(), "team-root"));
    });

    tokio::time::timeout(Duration::from_secs(15), ctx.run()).await.unwrap().unwrap();
    let snaps = observed_shared.lock().unwrap();
    assert_eq!(
        snaps.len(),
        5,
        "expected 5 team-a turns (bob, spoofed-alice, btw, fork_followup, fork_recovery)"
    );
    for (idx, (_, msgs, tools)) in snaps.iter().enumerate() {
        let joined = msgs.join("\n");
        for c in all_canaries {
            assert!(!joined.contains(c), "team-a turn {idx} leaked {c}: {joined}");
        }
        assert!(
            joined.contains("[store: team-a | as: agent:alice--lead | from: ") && joined.contains("(request)"),
            "team-a turn {idx} missing clamped shared wake-header cue: {joined}"
        );
        for host_tool in ["read_file", "run_shell_command", "agent_spawn", "agent_stop", "agent_reload"] {
            assert!(!tools.iter().any(|t| t == host_tool), "team-a turn {idx} exposed {host_tool}: {tools:?}");
        }
    }
    let pri_joined = observed_personal
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        pri_joined.contains(C_PRE_PROMOTE),
        "personal pre_promote must survive first team-a wake and inject on personal turn: {pri_joined}"
    );
    assert!(
        pri_joined.contains(C_CARD),
        "personal [in_progress_card] must survive first team-a wake and inject on personal turn: {pri_joined}"
    );
    // Check all team-a events for zero personal canaries and zero raw host paths.
    let team_events = serde_json::to_string(&team_seed.events_since(0, None).unwrap()).unwrap();
    for c in all_canaries {
        assert!(!team_events.contains(c), "team-a events leaked {c}");
    }
    assert!(!team_events.contains(&dir.path().display().to_string()), "team-a events leaked host path");
}

#[tokio::test]
async fn m4_3e_store_wiring_forwards_client_only_quota_and_controller_principal() {
    
    let dir = tempfile::tempdir().unwrap();
    let seed = |name: &str| {
        let p = dir.path().join(format!("{name}.db"));
        let st = impromptu_store::open_store_path(&p).unwrap();
        configure_swarm_store(&st);
        p
    };
    let pri_db = seed("personal");
    let runner_db = seed("team_runner");
    let deploy_runner_db = seed("team_deploy_runner");
    let locked_db = seed("team_locked");
    let tight_db = seed("team_tight");
    let bare_db = seed("team_bare");
    let prefixed_db = seed("team_prefixed");
    let human_db = seed("team_human");
    let ro_db = seed("archive_ro");

    let wire_cfg = |name: &str, toml: &str, principal: Option<&str>, role: Option<&str>| {
        let cfg = dir.path().join(name);
        std::fs::write(&cfg, toml).unwrap();
        let mut ctx = Context::with_model(Arc::new(MockModel::static_reply("ok")));
        Turn::default().register(&mut ctx);
        let res = wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                cfg_path: Some(&cfg),
                role,
                principal,
                ..Default::default()
            },
        );
        (ctx, res)
    };

    // 1. Base client_only forwarding and bare/prefixed owned-agent derivation without [deploy].
    let (base_ctx, base_res) = wire_cfg(
        "base.toml",
        &format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\nprofile = \"personal\"\n\n\
             [stores.team-runner]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"rw\"\nclient_only = false\n\n\
             [stores.team-bare]\npath = \"{}\"\nprincipal = \"agent:alice--worker\"\nmode = \"rw\"\n\n\
             [stores.team-human]\npath = \"{}\"\nprincipal = \"human:alice--ops\"\nmode = \"rw\"\n",
            pri_db.display(),
            runner_db.display(),
            bare_db.display(),
            human_db.display(),
        ),
        Some("lead"),
        Some("lead"),
    );
    base_res.expect("base wiring must succeed");
    let base_stores = base_ctx.trusted()["stores"].clone();
    let pri_obj = base_stores["personal"].as_object().unwrap();
    assert_eq!(pri_obj["client_only"], json!(false));
    for key in ["quota_scope", "has_team_key", "is_team_runner", "controller_principal", "billing_scope"] {
        assert!(!pri_obj.contains_key(key), "personal primary must omit {key}: {pri_obj:?}");
    }
    assert_eq!(base_stores["team-runner"]["client_only"], json!(false));
    assert_eq!(base_stores["team-runner"]["controller_principal"], json!("human:alice"));
    assert!(base_stores["team-runner"].get("quota_scope").is_none());
    assert!(base_stores["team-runner"].get("has_team_key").is_none());
    assert!(base_stores["team-runner"].get("billing_scope").is_none());
    assert_eq!(base_stores["team-bare"]["client_only"], json!(true));
    assert_eq!(base_stores["team-bare"]["controller_principal"], json!("human:alice"));
    assert_eq!(base_stores["team-human"]["principal"], json!("human:alice--ops"));
    assert!(
        base_stores["team-human"].get("controller_principal").is_none(),
        "human:* principal must not be treated as owned agent: {}",
        base_stores["team-human"]
    );

    // 2. Pre-seeded prefixed agent:<owner>--* principal in trusted["stores"] derives owner.
    let pre_cfg = dir.path().join("preseeded.toml");
    std::fs::write(
        &pre_cfg,
        format!(
            "[stores.personal]\npath = \"{}\"\nprimary = true\n\n\
             [stores.team-prefixed]\npath = \"{}\"\nmode = \"rw\"\n",
            pri_db.display(),
            prefixed_db.display(),
        ),
    )
    .unwrap();
    let mut pre_ctx = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    Turn::default().register(&mut pre_ctx);
    pre_ctx.set_trusted(
        "stores",
        json!({ "team-prefixed": { "principal": "agent:bob--lead" } }),
    );
    wire_store_agent_lifecycle(
        &mut pre_ctx,
        StoreWiringOpts { cfg_path: Some(&pre_cfg), ..Default::default() },
    )
    .expect("pre-seeded wiring must succeed");
    assert_eq!(pre_ctx.trusted()["stores"]["team-prefixed"]["principal"], json!("agent:bob--lead"));
    assert_eq!(
        pre_ctx.trusted()["stores"]["team-prefixed"]["controller_principal"],
        json!("human:bob")
    );

    // 3. DeployStoreBinding client_only monotonicity, ro clamp, quota overlay, and
    //    case-insensitive matching controller_principal (plus personal client_only=true lock).
    let (dep_ctx, dep_res) = wire_cfg(
        "deploy.toml",
        &format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\nclient_only = true\n\n\
             [stores.team-deploy-runner]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"rw\"\n\n\
             [stores.team-locked]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"rw\"\nclient_only = true\n\n\
             [stores.team-tight]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"rw\"\nclient_only = false\n\n\
             [deploy.lead]\ntype = \"lead\"\n\
             [deploy.lead.stores.personal]\npath = \"{}\"\nprimary = true\nclient_only = false\n\
             [deploy.lead.stores.team-deploy-runner]\npath = \"{}\"\nmode = \"rw\"\nclient_only = false\nquota_scope = \"personal_capped\"\nhas_team_key = true\n\
             [deploy.lead.stores.team-locked]\npath = \"{}\"\nmode = \"rw\"\nclient_only = false\nquota_scope = \"personal\"\nhas_team_key = false\ncontroller_principal = \" human:Alice \"\n\
             [deploy.lead.stores.team-tight]\npath = \"{}\"\nmode = \"ro\"\n",
            pri_db.display(),
            deploy_runner_db.display(),
            locked_db.display(),
            tight_db.display(),
            pri_db.display(),
            deploy_runner_db.display(),
            locked_db.display(),
            tight_db.display(),
        ),
        Some("lead"),
        Some("lead"),
    );
    dep_res.expect("deploy wiring must succeed");
    let dep_stores = dep_ctx.trusted()["stores"].clone();
    assert_eq!(
        dep_stores["personal"]["client_only"],
        json!(true),
        "DeployStoreBinding must not widen personal base client_only=true"
    );
    for key in ["quota_scope", "has_team_key", "is_team_runner", "controller_principal", "billing_scope"] {
        assert!(dep_stores["personal"].get(key).is_none(), "personal must omit {key}");
    }
    assert_eq!(dep_stores["team-deploy-runner"]["client_only"], json!(false));
    assert_eq!(dep_stores["team-deploy-runner"]["quota_scope"], json!("personal_capped"));
    assert_eq!(dep_stores["team-deploy-runner"]["has_team_key"], json!(true));
    assert_eq!(dep_stores["team-deploy-runner"]["controller_principal"], json!("human:alice"));
    assert!(dep_stores["team-deploy-runner"].get("billing_scope").is_none());

    assert_eq!(
        dep_stores["team-locked"]["client_only"],
        json!(true),
        "DeployStoreBinding must not widen shared base client_only=true"
    );
    assert_eq!(dep_stores["team-locked"]["quota_scope"], json!("personal_unlimited"));
    assert_eq!(dep_stores["team-locked"]["has_team_key"], json!(false));
    assert_eq!(dep_stores["team-locked"]["controller_principal"], json!("human:Alice"));

    assert_eq!(dep_stores["team-tight"]["mode"], json!("ro"));
    assert_eq!(
        dep_stores["team-tight"]["client_only"],
        json!(true),
        "binding mode=ro with unset client_only must clamp base client_only=false to true"
    );

    // 4. binding.client_only = false hitting a base ro attachment fails closed (unset or true).
    for (idx, base_co_line) in ["", "client_only = true\n"].into_iter().enumerate() {
        let (_, err_res) = wire_cfg(
            &format!("ro_conflict_{idx}.toml"),
            &format!(
                "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\n\n\
                 [stores.archive]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"ro\"\n{base_co_line}\n\
                 [deploy.lead]\ntype = \"lead\"\n\
                 [deploy.lead.stores.archive]\npath = \"{}\"\nmode = \"rw\"\nclient_only = false\n",
                pri_db.display(),
                ro_db.display(),
                ro_db.display(),
            ),
            Some("lead"),
            Some("lead"),
        );
        let err = err_res.err().expect("binding client_only=false on base ro must fail");
        assert!(err.contains("client_only"), "unexpected error: {err}");
    }

    // 5. Explicit controller_principal mismatching owned-agent namespace fails on Shared AND
    //    Personal attachments; unset on a Personal owned-agent primary is not derived.
    let (_, shared_mismatch) = wire_cfg(
        "mismatch_shared.toml",
        &format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"lead\"\nrole = \"lead\"\nprimary = true\n\n\
             [stores.team-a]\npath = \"{}\"\nprincipal = \"alice--lead\"\nmode = \"rw\"\n\n\
             [deploy.lead]\ntype = \"lead\"\n\
             [deploy.lead.stores.team-a]\npath = \"{}\"\ncontroller_principal = \"human:bob\"\n",
            pri_db.display(),
            bare_db.display(),
            bare_db.display(),
        ),
        Some("lead"),
        Some("lead"),
    );
    let sm_err = shared_mismatch.err().expect("shared controller_principal mismatch must fail");
    assert!(sm_err.contains("human:bob") && sm_err.contains("human:alice"), "{sm_err}");

    let (_, personal_mismatch) = wire_cfg(
        "mismatch_personal.toml",
        &format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"alice--lead\"\nrole = \"lead\"\nprimary = true\n\n\
             [deploy.lead]\ntype = \"lead\"\n\
             [deploy.lead.stores.personal]\npath = \"{}\"\nprimary = true\ncontroller_principal = \"human:BOB\"\n",
            pri_db.display(),
            pri_db.display(),
        ),
        Some("alice--lead"),
        Some("lead"),
    );
    let pm_err = personal_mismatch.err().expect("personal controller_principal mismatch must fail");
    assert!(pm_err.contains("human:BOB") && pm_err.contains("human:alice"), "{pm_err}");

    let (owned_pri_ctx, owned_pri_res) = wire_cfg(
        "owned_personal.toml",
        &format!(
            "[stores.personal]\npath = \"{}\"\nprincipal = \"alice--lead\"\nrole = \"lead\"\nprimary = true\n",
            pri_db.display(),
        ),
        Some("alice--lead"),
        Some("lead"),
    );
    owned_pri_res.expect("owned personal primary without mismatch must succeed");
    assert!(
        owned_pri_ctx.trusted()["stores"]["personal"].get("controller_principal").is_none(),
        "personal primary must not auto-derive controller_principal"
    );
}

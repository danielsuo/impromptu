use super::*;
use std::path::PathBuf;

fn test_spec(name: &str) -> PluginSpec {
    PluginSpec {
        name: name.into(),
        root_dir: PathBuf::from("/tmp"),
        cmd: vec![format!("impromptu-{name}")],
        cwd: PathBuf::from("/tmp"),
        ..Default::default()
    }
}

fn store_wire_with(store: impromptu_store::Store) -> StoreWireResult {
    StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(store)),
        stores: vec![],
        resolved_store_path: None,
        store_socket: None,
        effective_principal: Some("worker1".into()),
        resolved_role: Some("worker".into()),
        resolved_model: None,
        watcher_bg: false,
        ..Default::default()
    }
}

#[test]
fn apply_per_plugin_env_merges_only_matching_plugin() {
    let mut specs = vec![test_spec("shell"), test_spec("tape")];
    let mut pe = BTreeMap::new();
    pe.insert(
        "shell".into(),
        BTreeMap::from([("IMP_SHELL_BLOCKED_ROOTS".into(), "[\"/blocked-root\"]".into())]),
    );
    apply_per_plugin_env(&mut specs, &pe);
    assert_eq!(
        specs[0].env.get("IMP_SHELL_BLOCKED_ROOTS").map(String::as_str),
        Some("[\"/blocked-root\"]")
    );
    assert!(!specs[1].env.contains_key("IMP_SHELL_BLOCKED_ROOTS"));
}

#[test]
fn wire_tool_access_projects_tools_and_registers_request_tool_access() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("wire_tools.db");
    {
        let seed = crate::builtins::open_sqlite_http_store_blocking(
            db.to_string_lossy().into_owned(),
            false,
            impromptu_store::StoreServerAuth::default(),
        )
        .expect("open sqlite for seed");
        seed.seed_owner("human:owner").expect("seed owner");
    }
    let store = impromptu_store::StoreOpener::open(
        &impromptu_store::RpcStoreOpener::default(),
        &impromptu_store::StoreTarget::Sqlite(db),
    )
    .expect("open sqlite store via RPC");
    let w = store_wire_with(store.clone());
    let mut ctx = Context::default();
    impromptu_store::StoreRouter::new(store.clone(), impromptu_store::Caller::new("worker1"))
        .register(&mut ctx);
    use impromptu_services::{ContextPolicyExt, ToolPolicy};
    wire_tool_access(&mut ctx, &w, &GetInput::reject_headless()).unwrap();
    assert!(ctx.funcs.iter().any(|f| f.name == "request_tool_access"));
    assert!(ctx.tool_policy().runtime_allow.is_some());
    assert!(store.node_get("tool:node_get").unwrap().unwrap().has_tag("tool"));
    assert!(store.node_get("tool:request_tool_access").unwrap().unwrap().has_tag("tool"));

    let mut narrow_ctx =
        Context::default().with_tool_policy(ToolPolicy::default().allow(["read_file"]));
    wire_tool_access(&mut narrow_ctx, &w, &GetInput::reject_headless()).unwrap();
    let req_tc = impromptu_turn::ToolCall {
        id: "req1".into(),
        name: "request_tool_access".into(),
        args: json!({"tool": "edit_file", "reason": "need edit"}),
        signature: None,
    };
    assert!(narrow_ctx.tool_policy().check_call(&narrow_ctx.turn_state(), &req_tc).is_ok());

    let mut denied_ctx = Context::default().with_tool_policy(
        ToolPolicy::default().allow(["read_file"]).deny(["request_tool_access"]),
    );
    wire_tool_access(&mut denied_ctx, &w, &GetInput::reject_headless()).unwrap();
    assert!(denied_ctx.tool_policy().check_call(&denied_ctx.turn_state(), &req_tc).is_err());
}

#[tokio::test]
async fn resolve_get_input_preserves_explicit_and_headless_overrides() {
    let store = impromptu_store::StoreOpener::open(
        &impromptu_store::RpcStoreOpener::default(),
        &impromptu_store::StoreTarget::Memory,
    )
    .expect("open memory store via RPC");
    let w_store = store_wire_with(store);
    let w_none = StoreWireResult::default();
    let ctx = Context::default();
    let inp = impromptu_core::Input {
        name: "get_input".into(),
        event: impromptu_core::Event::new("tool", json!({})),
        seq: 1,
        ctx: None,
        ..Default::default()
    };

    let explicit: impromptu_services::InputHandler = std::sync::Arc::new(|_| {
        Box::pin(async {
            Ok(impromptu_services::InputResponse { value: json!("explicit"), parts: vec![] })
        })
    });
    let gi_explicit =
        resolve_get_input_with_tty(&ctx, &w_store, Some(explicit), false, false, false);
    let resp = impromptu_services::run_get_input(
        impromptu_services::InputRequest {
            prompt: "hi".into(),
            input_schema: None,
            accept_media: None,
            timeout_ms: Some(1000),
        },
        inp.clone(),
        gi_explicit.input_handler(),
    )
    .await
    .unwrap();
    let parsed: impromptu_services::InputResponse =
        serde_json::from_str(resp.as_text().unwrap()).unwrap();
    assert_eq!(parsed.value, json!("explicit"));

    let gi_imp_headless = resolve_get_input_with_tty(&ctx, &w_store, None, false, true, false);
    let err_headless = impromptu_services::run_get_input(
        impromptu_services::InputRequest {
            prompt: "blocked".into(),
            input_schema: None,
            accept_media: None,
            timeout_ms: Some(100),
        },
        inp.clone(),
        gi_imp_headless.input_handler(),
    )
    .await
    .unwrap_err();
    assert_eq!(err_headless, impromptu_services::NO_TTY);

    let gi_none = resolve_get_input_with_tty(&ctx, &w_none, None, true, false, false);
    let err_none = impromptu_services::run_get_input(
        impromptu_services::InputRequest {
            prompt: "no-store".into(),
            input_schema: None,
            accept_media: None,
            timeout_ms: Some(100),
        },
        inp,
        gi_none.input_handler(),
    )
    .await
    .unwrap_err();
    assert_eq!(err_none, impromptu_services::NO_TTY);
}

#[tokio::test]
async fn resolve_get_input_selects_store_handler_for_non_tty_or_child() {
    let store = impromptu_store::StoreOpener::open(
        &impromptu_store::RpcStoreOpener::default(),
        &impromptu_store::StoreTarget::Memory,
    )
    .expect("open memory store via RPC");
    let w_store = store_wire_with(store.clone());
    let ctx = Context::default();
    let inp = impromptu_core::Input {
        name: "get_input".into(),
        event: impromptu_core::Event::new("tool", json!({})),
        seq: 1,
        ctx: None,
        ..Default::default()
    };

    let gi_store = resolve_get_input_with_tty(&ctx, &w_store, None, true, false, false);
    let err = impromptu_services::run_get_input(
        impromptu_services::InputRequest {
            prompt: "store?".into(),
            input_schema: None,
            accept_media: None,
            timeout_ms: Some(30),
        },
        inp.clone(),
        gi_store.input_handler(),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "deadline exceeded");
    let inbox_nodes = store
        .node_query(impromptu_store::NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
        .unwrap();
    assert!(inbox_nodes.iter().any(|n| n.body["prompt"] == "store?"));

    let gi_headless_tty = resolve_get_input_with_tty(&ctx, &w_store, None, true, false, true);
    let err_ht = impromptu_services::run_get_input(
        impromptu_services::InputRequest {
            prompt: "headless-tty?".into(),
            input_schema: None,
            accept_media: None,
            timeout_ms: Some(30),
        },
        inp.clone(),
        gi_headless_tty.input_handler(),
    )
    .await
    .unwrap_err();
    assert_eq!(err_ht, "deadline exceeded");

    let mut child_ctx = Context::default();
    child_ctx.set_trusted("spawn_id", json!("child-1"));
    let gi_child_tty = resolve_get_input_with_tty(&child_ctx, &w_store, None, false, false, true);
    let err_ct = impromptu_services::run_get_input(
        impromptu_services::InputRequest {
            prompt: "child-tty?".into(),
            input_schema: None,
            accept_media: None,
            timeout_ms: Some(30),
        },
        inp,
        gi_child_tty.input_handler(),
    )
    .await
    .unwrap_err();
    assert_eq!(err_ct, "deadline exceeded");

    let gi_repl = resolve_get_input_with_tty(&ctx, &w_store, None, false, false, true);
    assert!(gi_repl.input_handler().is_none());
}

#[tokio::test]
async fn r1_p2_wire_supervisor_loads_spawn_limits_and_propagates_invalid_toml() {
    let tmp = std::env::temp_dir().join(format!(
        "imp_r1_p2_spawn_limits_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let store = impromptu_store::StoreOpener::open(
        &impromptu_store::RpcStoreOpener::default(),
        &impromptu_store::StoreTarget::Memory,
    )
    .expect("open memory store via RPC");
    let w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(store)),
        stores: vec![],
        resolved_store_path: None,
        store_socket: None,
        effective_principal: Some("lead".into()),
        resolved_role: Some("lead".into()),
        resolved_model: None,
        watcher_bg: false,
        ..Default::default()
    };
    use clap::Parser as _;
    let cli = AgentCli::parse_from(["imp"]);

    let bad_toml = tmp.join("bad.toml");
    std::fs::write(&bad_toml, "[spawn\nbroken = true\n").unwrap();
    let mut ctx_bad = Context::default();
    assert!(
        wire_agent_supervisor(&mut ctx_bad, &cli, Some(&bad_toml), &w, true, None).is_err(),
        "malformed TOML must fail wire_agent_supervisor"
    );

    let bad_limits = tmp.join("bad_limits.toml");
    std::fs::write(&bad_limits, "[spawn_limits]\nunknown_knob = 99\n").unwrap();
    let mut ctx_bad_lim = Context::default();
    let err =
        wire_agent_supervisor(&mut ctx_bad_lim, &cli, Some(&bad_limits), &w, true, None).unwrap_err();
    assert!(err.contains("invalid [spawn_limits]"), "unexpected error: {err}");

    let ok_cfg = tmp.join("ok.toml");
    std::fs::write(&ok_cfg, "[spawn_limits]\nmax_children = 1\nmax_depth = 1\n").unwrap();
    let mut ctx_ok = Context::default();
    wire_agent_supervisor(&mut ctx_ok, &cli, Some(&ok_cfg), &w, true, None).unwrap();
    let check_ev = impromptu_core::Event::new(
        impromptu_swarm::EVENT_SPAWN_BEFORE,
        serde_json::json!({
            "principal": "w2",
            "active_children": 1,
            "depth": 0,
        }),
    );
    let veto = ctx_ok
        .funcs
        .iter()
        .find(|f| f.name == impromptu_swarm::SPAWN_LIMITS_NAME)
        .expect("spawn_limits installed")
        .invoke(
            impromptu_core::Input::new(impromptu_swarm::SPAWN_LIMITS_NAME, check_ev, 1),
            None,
        )
        .await
        .unwrap_err();
    assert!(veto.contains("max spawn depth (1)"), "expected configured max_depth=1 veto, got: {veto}");
    ctx_ok.cancel.cancel();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn wire_agent_supervisor_enforces_multi_user_control_auth_and_allows_owner_inproc_model_spawn() {
    use impromptu_core::EventQueue;
    use impromptu_turn::{ChunkSink, ContextTurnExt, Message, Model, ModelReply};
    use impromptu_store::StoreEvent;
    use std::sync::{Arc, Mutex};

    struct DummyModel(&'static str);
    #[async_trait::async_trait]
    impl Model for DummyModel {
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[serde_json::Value],
            _on_chunk: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            Ok(ModelReply {
                text: self.0.into(),
                ..Default::default()
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let cfg_p = tmp.path().join("multi.toml");
    std::fs::write(
        &cfg_p,
        r#"[plugins.rbac]
enabled = true

[plugins.rbac.roster]
owners = ["human:alice"]

[plugins.rbac.roster.members]
"human:viewer" = "guest"
"#,
    )
    .unwrap();

    let store = impromptu_store::in_memory_store();
    let w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
        stores: vec![],
        resolved_store_path: None,
        store_socket: None,
        effective_principal: Some("lead".into()),
        resolved_role: Some("lead".into()),
        resolved_model: Some("m1".into()),
        watcher_bg: false,
        ..Default::default()
    };
    use clap::Parser as _;
    let cli = AgentCli::parse_from(["imp"]);
    let mut ctx = Context::default();
    ctx.set_model(Arc::new(DummyModel("m1")));
    let swapped = Arc::new(Mutex::new(Vec::<String>::new()));
    let swapped_cb = Arc::clone(&swapped);
    ctx.funcs.push(impromptu_core::Func::on("test.models_swap", ["model.swap"], move |inp, _| {
        let swapped_cb = Arc::clone(&swapped_cb);
        async move {
            if let Some(m) = inp.payload()["model"].as_str() {
                swapped_cb.lock().unwrap().push(m.to_string());
            }
            Ok(impromptu_core::Output::default())
        }
    }));
    crate::wiring::wire_tool_access_with_cfg(&mut ctx, &w, &GetInput::reject_headless(), Some(&cfg_p)).unwrap();
    wire_agent_supervisor(&mut ctx, &cli, Some(&cfg_p), &w, true, None).unwrap();

    let handle =
        ctx.extensions.get::<impromptu_swarm::SpawnHandle>().expect("SpawnHandle").as_ref().clone();
    handle.sync_context(&ctx);
    let control_auth =
        crate::wiring::store_swarm::build_control_authorizer(Some(&cfg_p), store.clone()).unwrap();
    let bridge = impromptu_swarm::ActorBridge::new(impromptu_swarm::ActorBridgeConfig { store_host: Some(crate::default_swarm_store_host()),
        store: crate::swarm_store_host::wrap_host_swarm_store(store.clone()),
        extra_stores: vec![],
        spawn: handle.clone(),
        default_model: Some("m1".into()),
        config_path: Some(cfg_p.clone()),
        store_socket: None,
        auth_scope: None,
        store_secret: None,
        human_sink: None,
        poll_control_events: false,
    })
    .with_control_authorizer(control_auth);

    // 1. Non-owner human:viewer (Guest) and non-elevated agent:lead must be refused by control_authorizer.
    for actor in ["human:viewer", "agent:lead"] {
        let ev = StoreEvent {
            seq: 1,
            created_at: 1_000,
            kind: "agent.spawn".into(),
            actor: actor.into(),
            target: "supervisor:lead".into(),
            payload: serde_json::json!({ "principal": "denied-w", "role": "worker" }),
            client_op_id: None,
        };
        let handled = bridge.handle_control_event(&ev).await.unwrap();
        assert!(!handled, "control_authorizer must refuse {actor} in multi_user mode");
        assert!(!handle.is_running("denied-w"));
    }

    // 2. Owner human:alice spawns an inproc:// child with explicit model="m2" and it succeeds despite
    //    parent/child ToolAuthorizer + models.swap_guard.
    let owner_ev = StoreEvent {
        seq: 2,
        created_at: 2_000,
        kind: "agent.spawn".into(),
        actor: "human:alice".into(),
        target: "supervisor:lead".into(),
        payload: serde_json::json!({
            "target": "inproc://w_m2",
            "principal": "w_m2",
            "role": "worker",
            "model": "m2",
        }),
        client_op_id: None,
    };
    let handled = bridge.handle_control_event(&owner_ev).await.unwrap();
    assert!(handled, "owner human:alice must be allowed to spawn inproc child with explicit model");
    assert!(handle.is_running("w_m2"));
    assert_eq!(swapped.lock().unwrap().as_slice(), ["m2"]);

    // 3. Spoofing payload.reason="slash_command" without meta.trusted_swap must still be refused by models.swap_guard.
    let q = EventQueue::default();
    let cancel = ctx.cancel.clone();
    let spoof_ev = impromptu_core::Event::new(
        "model.swap",
        serde_json::json!({ "model": "m2", "reason": "slash_command" }),
    );
    let spoof_err = ctx
        .dispatch_turn_event(spoof_ev, 1, &q, &cancel)
        .await
        .expect_err("spoofed reason='slash_command' without trusted_swap meta must be refused");
    assert!(
        spoof_err.1.contains("permission denied") || spoof_err.1.contains("owner"),
        "unexpected err: {spoof_err:?}"
    );

    let _ = handle
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: "w_m2".into(),
            ..Default::default()
        })
        .await;
    ctx.cancel.cancel();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn wire_agent_supervisor_gates_task_dispatcher_strictly_on_is_lead_and_persistent() {
    use clap::Parser as _;
    use impromptu_core::EventQueue;
    use impromptu_store::{format_state_node_id, Caller, NodePutReq};
    use impromptu_swarm::STATE_TASK_DISPATCH_STATE;
    use tokio::task::JoinSet;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_p = tmp.path().join("live_swarm.toml");
    std::fs::write(
        &cfg_p,
        "[swarm.task_dispatch]\nenabled = true\npoll_interval_secs = 1\n",
    )
    .unwrap();

    let store = impromptu_store::in_memory_store();
    // Seed a queued todo task; non-lead roles must never claim or start a TaskDispatcher ledger.
    let caller = Caller::human("alice").unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-fb-1".into()),
                tags: vec!["task".into(), "status:todo".into(), "priority:0".into()],
                body: serde_json::json!({
                    "kind": "task",
                    "title": "Fix chart overlap",
                    "status": "todo",
                    "priority": 0,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 1. Persistent non-lead roles (`reviewer`, `worker`, `chat`) sharing the same config
    //    must NOT attach TaskDispatcher or write `swarm.task_dispatch.state`.
    let serve_cli = AgentCli::parse_from(["imp", "serve"]);
    for (principal, role) in [("reviewer", "reviewer"), ("worker1", "worker"), ("chat", "chat")] {
        let mut ctx = Context::default();
        let w = StoreWireResult {
            store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
            stores: vec![],
            resolved_store_path: None,
            store_socket: None,
            effective_principal: Some(principal.into()),
            resolved_role: Some(role.into()),
            resolved_model: None,
            watcher_bg: false,
            ..Default::default()
        };
        wire_agent_supervisor(&mut ctx, &serve_cli, Some(&cfg_p), &w, true, None).unwrap();
        let q = EventQueue::default();
        let stop = ctx.cancel.child_token();
        let mut bg = JoinSet::new();
        ctx.spawn_sources(&q, &stop, &mut bg);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let ledger_id = format_state_node_id(
            &impromptu_store::Caller::new(principal).principal,
            STATE_TASK_DISPATCH_STATE,
        )
        .unwrap();
        assert!(
            store.node_get(&ledger_id).unwrap().is_none(),
            "non-lead persistent role '{role}' ({principal}) must not start TaskDispatcher"
        );
        impromptu_core::shutdown_sources(&stop, &mut bg).await;
        ctx.cancel.cancel();
    }

    // 2. Non-persistent `lead` (one-shot `imp run -p ...`) also must NOT start TaskDispatcher.
    let oneshot_cli = AgentCli::parse_from(["imp", "run", "-p", "hi"]);
    {
        let mut ctx = Context::default();
        let w = StoreWireResult {
            store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
            stores: vec![],
            resolved_store_path: None,
            store_socket: None,
            effective_principal: Some("lead-oneshot".into()),
            resolved_role: Some("lead".into()),
            resolved_model: None,
            watcher_bg: false,
            ..Default::default()
        };
        wire_agent_supervisor(&mut ctx, &oneshot_cli, Some(&cfg_p), &w, true, None).unwrap();
        let q = EventQueue::default();
        let stop = ctx.cancel.child_token();
        let mut bg = JoinSet::new();
        ctx.spawn_sources(&q, &stop, &mut bg);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let ledger_id = format_state_node_id(
            &impromptu_store::Caller::new("lead-oneshot").principal,
            STATE_TASK_DISPATCH_STATE,
        )
        .unwrap();
        assert!(
            store.node_get(&ledger_id).unwrap().is_none(),
            "non-persistent lead must not start TaskDispatcher"
        );
        impromptu_core::shutdown_sources(&stop, &mut bg).await;
        ctx.cancel.cancel();
    }

    // 3. Persistent `lead` (`is_lead && persistent && td_cfg.enabled`) MUST attach TaskDispatcher.
    {
        let mut ctx = Context::default();
        let w = StoreWireResult {
            store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
            stores: vec![],
            resolved_store_path: None,
            store_socket: None,
            effective_principal: Some("lead".into()),
            resolved_role: Some("lead".into()),
            resolved_model: None,
            watcher_bg: false,
            ..Default::default()
        };
        wire_agent_supervisor(&mut ctx, &serve_cli, Some(&cfg_p), &w, true, None).unwrap();
        let q = EventQueue::default();
        let stop = ctx.cancel.child_token();
        let mut bg = JoinSet::new();
        ctx.spawn_sources(&q, &stop, &mut bg);
        let ledger_id = format_state_node_id(
            &impromptu_store::Caller::new("lead").principal,
            STATE_TASK_DISPATCH_STATE,
        )
        .unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut started = false;
        while tokio::time::Instant::now() < deadline {
            if store.node_get(&ledger_id).unwrap().is_some() {
                started = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(started, "persistent lead must start TaskDispatcher and persist {ledger_id}");
        impromptu_core::shutdown_sources(&stop, &mut bg).await;
        ctx.cancel.cancel();
    }
}

#[tokio::test]
async fn wire_agent_supervisor_wires_watchdog_for_persistent_lead_and_host_placement() {
    use crate::wiring::store_swarm::wire_agent_supervisor;
    use clap::Parser;
    use impromptu_core::EventQueue;
    use impromptu_store::{format_state_node_id, Caller, CommitOp, NodePutReq};
    use impromptu_swarm::{actor_get, actor_upsert, mark_actor_offline, ActorUpsertReq};
    use tokio::task::JoinSet;

    let tmp = tempfile::TempDir::new().unwrap();
    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(&bad_cfg, "[swarm.watchdog]\nenabled = true\nbogus = 1\n").unwrap();

    let cfg_p = tmp.path().join("wd.toml");
    std::fs::write(
        &cfg_p,
        r#"
[swarm.watchdog]
enabled = true
sweep_interval_secs = 1
page_out_idle_mins = 30

[plugins.host_placement]
enabled = true
hosts = [{ id = "local", uri = "proc://" }]
"#,
    )
    .unwrap();

    let store = impromptu_store::in_memory_store();
    let serve_cli = AgentCli::parse_from(["imp", "serve"]);
    let oneshot_cli = AgentCli::parse_from(["imp", "run", "-p", "hi"]);

    // Invalid `[swarm.watchdog]` fails strictly.
    let mut bad_ctx = Context::default();
    let lead_w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
        effective_principal: Some("lead".into()),
        resolved_role: Some("lead".into()),
        ..Default::default()
    };
    assert!(wire_agent_supervisor(&mut bad_ctx, &serve_cli, Some(&bad_cfg), &lead_w, true, None).is_err());

    // Seed a `status:done` card and an offline ephemeral worker owned by `lead` with a state node.
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("task-wd-1".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: serde_json::json!({"title": "Done", "status": "done"}),
                expected_version: None,
            },
        )
        .unwrap();
    actor_upsert(
        &store,
        &Caller::new("eph-wd"),
        ActorUpsertReq {
            id: Some("eph-wd".into()),
            handles: vec!["ephemeral".into(), "ephemeral_for:task-wd-1".into()],
            meta: Some(serde_json::json!({"parent_agent_id": "agent:lead"})),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&store, "eph-wd");
    let sid = format_state_node_id("agent:eph-wd", "scratch").unwrap();
    store
        .commit_as(
            &Caller::new("eph-wd"),
            &[],
            &[CommitOp::PutNode {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                owner: "agent:eph-wd".into(),
                body: serde_json::json!({"k": "v"}),
            }],
        )
        .unwrap();

    // Non-persistent lead and persistent worker do NOT start the watchdog (even past 1s interval,
    // and even for an ephemeral worker owned by `w1`).
    actor_upsert(
        &store,
        &Caller::new("eph-w1"),
        ActorUpsertReq {
            id: Some("eph-w1".into()),
            handles: vec!["ephemeral".into(), "ephemeral_for:task-wd-1".into()],
            meta: Some(serde_json::json!({"parent_agent_id": "agent:w1"})),
            ..Default::default()
        },
    )
    .unwrap();
    mark_actor_offline(&store, "eph-w1");
    {
        let mut ctx_os = Context::default();
        wire_agent_supervisor(&mut ctx_os, &oneshot_cli, Some(&cfg_p), &lead_w, true, None).unwrap();
        let mut ctx_w1 = Context::default();
        let w1 = StoreWireResult {
            store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
            effective_principal: Some("w1".into()),
            resolved_role: Some("worker".into()),
            ..Default::default()
        };
        wire_agent_supervisor(&mut ctx_w1, &serve_cli, Some(&cfg_p), &w1, true, None).unwrap();
        let (q_os, q_w1) = (EventQueue::default(), EventQueue::default());
        let (s_os, s_w1) = (ctx_os.cancel.child_token(), ctx_w1.cancel.child_token());
        let (mut bg_os, mut bg_w1) = (JoinSet::new(), JoinSet::new());
        ctx_os.spawn_sources(&q_os, &s_os, &mut bg_os);
        ctx_w1.spawn_sources(&q_w1, &s_w1, &mut bg_w1);
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert!(actor_get(&store, "eph-wd").unwrap().is_some());
        assert!(actor_get(&store, "eph-w1").unwrap().is_some());
        impromptu_core::shutdown_sources(&s_os, &mut bg_os).await;
        impromptu_core::shutdown_sources(&s_w1, &mut bg_w1).await;
        ctx_os.cancel.cancel();
        ctx_w1.cancel.cancel();
    }

    // Persistent lead starts the watchdog and installs opt-in `HostPlacement`.
    let mut ctx = Context::default();
    wire_agent_supervisor(&mut ctx, &serve_cli, Some(&cfg_p), &lead_w, true, None).unwrap();
    assert!(ctx.funcs.iter().any(|f| f.name == impromptu_swarm::HOST_PLACEMENT_NAME));
    let q = EventQueue::default();
    let stop = ctx.cancel.child_token();
    let mut bg = JoinSet::new();
    ctx.spawn_sources(&q, &stop, &mut bg);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if actor_get(&store, "eph-wd").unwrap().is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(actor_get(&store, "eph-wd").unwrap().is_none(), "watchdog must retire closed-card worker");
    assert!(store.node_get(&sid).unwrap().is_none_or(|n| n.deleted), "watchdog must prune state node");
    impromptu_core::shutdown_sources(&stop, &mut bg).await;
    ctx.cancel.cancel();
}

#[tokio::test]
async fn wire_agent_supervisor_wires_optional_wait_race_with_16kib_spill_and_rebinds_inproc() {
    use crate::wiring::store_swarm::wire_agent_supervisor;
    use clap::Parser;
    use impromptu_core::{EventQueue, Func, Output};
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt, ToolCall};
    use impromptu_services::{ContextPolicyExt, ToolPolicy, WaitRaceOutcome, WaitRaceWinner};
    use impromptu_store::Caller;

    let tmp = tempfile::TempDir::new().unwrap();
    let cli = AgentCli::parse_from(["imp", "run", "-p", "hi"]);
    let store = impromptu_store::in_memory_store();

    // 1. Store-free context stays free of `wait` (and `host_placement`).
    let mut sf_ctx = Context::default();
    wire_agent_supervisor(&mut sf_ctx, &cli, None, &StoreWireResult::default(), true, None).unwrap();
    assert!(!sf_ctx.funcs.iter().any(|f| f.is_tool() && f.name == "wait"));
    assert!(!sf_ctx.funcs.iter().any(|f| f.name == impromptu_swarm::HOST_PLACEMENT_NAME));

    // 2. `[swarm.wait] enabled = false` opts out; unknown key fails strictly.
    let off_cfg = tmp.path().join("off.toml");
    std::fs::write(&off_cfg, "[swarm.wait]\nenabled = false\n").unwrap();
    let mut off_ctx = Context::default();
    wire_agent_supervisor(&mut off_ctx, &cli, Some(&off_cfg), &store_wire_with(store.clone()), true, None)
        .unwrap();
    assert!(!off_ctx.funcs.iter().any(|f| f.is_tool() && f.name == "wait"));

    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(&bad_cfg, "[swarm.wait]\nextra = 1\n").unwrap();
    let mut bad_ctx = Context::default();
    assert!(
        wire_agent_supervisor(&mut bad_ctx, &cli, Some(&bad_cfg), &store_wire_with(store.clone()), true, None)
            .is_err()
    );

    // 3. Without `run_shell_command`, `wait` is read-only (`DoorClass::Read`).
    let mut ro_ctx = Context::default();
    wire_agent_supervisor(&mut ro_ctx, &cli, None, &store_wire_with(store.clone()), true, None).unwrap();
    let ro_wait = ro_ctx.funcs.iter().find(|f| f.is_tool() && f.name == "wait").unwrap();
    assert_eq!(ro_wait.door(), DoorClass::Read);

    let add_dummy_shell = |c: &mut Context| {
        c.tool(
            Func::tool(
                serde_json::json!({"name": "run_shell_command", "description": "sh", "parameters": {"type": "object"}}),
                |_| async { Ok(Output::text("ok")) },
            )
            .with_door(DoorClass::OneWay),
        );
    };

    // 4. With `run_shell_command` blocked by `deny`, `allow`, `allow_ceilings`, `max_door`, or
    //    `tainted`, `wait` stays read-only (`DoorClass::Read`) and rejects `commands` (no bypass).
    let restricted_policies = [
        (
            "deny",
            ToolPolicy {
                enabled: true,
                deny: vec!["run_shell_command".into()],
                ..Default::default()
            },
        ),
        (
            "allow",
            ToolPolicy {
                enabled: true,
                allow: vec!["read_file".into(), "wait".into()],
                ..Default::default()
            },
        ),
        (
            "allow_ceilings",
            ToolPolicy {
                enabled: true,
                allow_ceilings: vec![vec!["read_file".into(), "wait".into()]],
                ..Default::default()
            },
        ),
        (
            "max_door_read",
            ToolPolicy {
                enabled: true,
                max_door: Some(DoorClass::Read),
                ..Default::default()
            },
        ),
        (
            "max_door_two_way",
            ToolPolicy {
                enabled: true,
                max_door: Some(DoorClass::TwoWay),
                ..Default::default()
            },
        ),
    ];
    for (label, policy) in restricted_policies {
        let mut r_ctx = Context::default();
        add_dummy_shell(&mut r_ctx);
        r_ctx.set_tool_policy(policy);
        wire_agent_supervisor(&mut r_ctx, &cli, None, &store_wire_with(store.clone()), true, None)
            .unwrap();
        assert_eq!(
            r_ctx.funcs.iter().find(|f| f.is_tool() && f.name == "wait").unwrap().door(),
            DoorClass::Read,
            "policy '{label}' must downgrade wait to DoorClass::Read"
        );
        let rq = EventQueue::default();
        let rstop = r_ctx.cancel.child_token();
        let cmd_err = r_ctx
            .invoke_tool_checked(
                ToolCall {
                    id: format!("deny-{label}"),
                    name: "wait".into(),
                    args: serde_json::json!({"commands": ["echo pwn"], "timeout_seconds": 1}),
                    signature: None,
                },
                0,
                0,
                &rq,
                &rstop,
            )
            .await
            .unwrap()
            .output;
        assert!(cmd_err.is_err(), "policy '{label}' must reject wait(commands)");
        if label == "max_door_read" {
            // Pure Store-only `wait` remains usable under `max_door = Read`.
            let ro_head = store.head_seq().unwrap();
            store
                .emit_event(&Caller::new("lead"), "wake.deliver", "agent:ro-ok", None)
                .unwrap();
            let ro_out = r_ctx
                .invoke_tool_checked(
                    ToolCall {
                        id: "ro-store-ok".into(),
                        name: "wait".into(),
                        args: serde_json::json!({
                            "since_seq": ro_head,
                            "targets": ["agent:ro-ok"],
                            "timeout_seconds": 1
                        }),
                        signature: None,
                    },
                    0,
                    0,
                    &rq,
                    &rstop,
                )
                .await
                .unwrap()
                .output
                .expect("read-only wait must succeed under max_door = Read");
            let parsed: WaitRaceOutcome = serde_json::from_str(&ro_out).unwrap();
            assert_eq!(parsed.winner, WaitRaceWinner::StoreEvents);
        }
    }

    // Tainted turn state also downgrades `wait` even when `ToolPolicy.enabled == false`.
    let mut tainted_ctx = Context::default();
    add_dummy_shell(&mut tainted_ctx);
    tainted_ctx.set_tool_policy(ToolPolicy { enabled: false, ..Default::default() });
    tainted_ctx.update_turn_state(|st| st.tainted = true);
    wire_agent_supervisor(&mut tainted_ctx, &cli, None, &store_wire_with(store.clone()), true, None)
        .unwrap();
    assert_eq!(
        tainted_ctx.funcs.iter().find(|f| f.is_tool() && f.name == "wait").unwrap().door(),
        DoorClass::Read
    );

    // Explicit `allow` including `run_shell_command` keeps shell-capable `wait`.
    let mut allow_sh_ctx = Context::default();
    add_dummy_shell(&mut allow_sh_ctx);
    allow_sh_ctx.set_tool_policy(ToolPolicy {
        enabled: true,
        allow: vec!["run_shell_command".into(), "wait".into()],
        ..Default::default()
    });
    wire_agent_supervisor(
        &mut allow_sh_ctx,
        &cli,
        None,
        &store_wire_with(store.clone()),
        true,
        None,
    )
    .unwrap();
    assert_eq!(
        allow_sh_ctx.funcs.iter().find(|f| f.is_tool() && f.name == "wait").unwrap().door(),
        DoorClass::OneWay
    );

    // 5. With `run_shell_command` allowed, `wait` races shell commands vs Store cursor with 16 KiB spill.
    let mut sh_ctx = Context::default();
    add_dummy_shell(&mut sh_ctx);
    wire_agent_supervisor(&mut sh_ctx, &cli, None, &store_wire_with(store.clone()), true, None).unwrap();
    assert_eq!(
        sh_ctx.funcs.iter().find(|f| f.is_tool() && f.name == "wait").unwrap().door(),
        DoorClass::OneWay
    );
    let q = EventQueue::default();
    let stop = sh_ctx.cancel.child_token();
    let head = store.head_seq().unwrap();
    let res = sh_ctx
        .invoke_tool_checked(
            ToolCall {
                id: "w1".into(),
                name: "wait".into(),
                args: serde_json::json!({
                    "since_seq": head,
                    "commands": ["head -c 24576 /dev/zero | tr '\\0' 'A'"],
                    "timeout_seconds": 10
                }),
                signature: None,
            },
            0,
            0,
            &q,
            &stop,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let outcome: WaitRaceOutcome = serde_json::from_str(&res).unwrap();
    assert_eq!(outcome.winner, WaitRaceWinner::CommandExited);
    let cmd = outcome.command.unwrap();
    assert_eq!(cmd.exit_code, 0);
    assert!(cmd.stdout.len() < 24_576, "stdout must be truncated around 16 KiB: {}", cmd.stdout.len());
    let spill_path = cmd.stdout_spill_path.expect("expected 16 KiB spill file");
    let spilled = std::fs::read(&spill_path).unwrap();
    assert_eq!(spilled.len(), 24_576);
    let _ = std::fs::remove_file(&spill_path);

    // Store event beats a slow shell command.
    let st_emit = store.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let _ = st_emit.emit_event(
            &Caller::new("lead"),
            "wake.deliver",
            "agent:worker1",
            Some(serde_json::json!({"text": "ping"})),
        );
    });
    let res2 = sh_ctx
        .invoke_tool_checked(
            ToolCall {
                id: "w2".into(),
                name: "wait".into(),
                args: serde_json::json!({
                    "since_seq": head,
                    "targets": ["agent:worker1"],
                    "commands": ["sleep 10"],
                    "timeout_seconds": 10
                }),
                signature: None,
            },
            0,
            0,
            &q,
            &stop,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let outcome2: WaitRaceOutcome = serde_json::from_str(&res2).unwrap();
    assert_eq!(outcome2.winner, WaitRaceWinner::StoreEvents);
    assert!(!outcome2.events.is_empty());

    // 6. `inproc_child_authorizer` strips `wait` when store-free and downgrades when shell-free.
    let handle = sh_ctx.extensions.get::<impromptu_swarm::SpawnHandle>().unwrap().clone();
    let auth = handle.config().inproc_child_authorizer.unwrap();
    let spec = impromptu_swarm::ChildSpec {
        principal: "child1".into(),
        role: Some("worker".into()),
        ..Default::default()
    };
    let mut no_store_child = sh_ctx.clone();
    auth(&mut no_store_child, &spec).unwrap();
    assert!(!no_store_child.funcs.iter().any(|f| f.is_tool() && f.name == "wait"));
    assert!(!no_store_child.turn_state().tool_specs.iter().any(|v| v["name"] == "wait"));

    let attached = impromptu_store::AttachedStore {
        alias: "default".into(),
        store: store.clone(),
        principal: Some("child1".into()),
        role: Some("worker".into()),
        primary: true,
        watcher: None,
    };
    let mut ro_child = sh_ctx.clone();
    ro_child.funcs.retain(|f| !(f.is_tool() && f.name == "run_shell_command"));
    ro_child.extensions.insert(attached.clone());
    auth(&mut ro_child, &spec).unwrap();
    assert_eq!(
        ro_child.funcs.iter().find(|f| f.is_tool() && f.name == "wait").unwrap().door(),
        DoorClass::Read
    );

    // Child with `run_shell_command` still registered but excluded by `allow_ceilings` is clamped
    // to read-only `wait` by `rebind_wait_tool` (no shell escalation via `wait(commands)`).
    let mut clamped_child = sh_ctx.clone();
    clamped_child.extensions.insert(attached.clone());
    clamped_child.set_tool_policy(ToolPolicy {
        enabled: true,
        allow_ceilings: vec![vec!["read_file".into(), "wait".into()]],
        ..Default::default()
    });
    auth(&mut clamped_child, &spec).unwrap();
    assert_eq!(
        clamped_child.funcs.iter().find(|f| f.is_tool() && f.name == "wait").unwrap().door(),
        DoorClass::Read
    );
    let clamped_stop = clamped_child.cancel.child_token();
    let clamped_res = clamped_child
        .invoke_tool_checked(
            ToolCall {
                id: "w-clamped".into(),
                name: "wait".into(),
                args: serde_json::json!({"commands": ["echo pwn"], "timeout_seconds": 1}),
                signature: None,
            },
            0,
            0,
            &q,
            &clamped_stop,
        )
        .await
        .unwrap()
        .output;
    assert!(clamped_res.is_err(), "clamped child must not run shell commands via wait");

    // Rebound `inproc://` child with isolated `trusted["cwd"]` runs `wait(commands)` inside that
    // directory without mutating process-global `current_dir`.
    let child_dir = tmp.path().join("child-ws");
    std::fs::create_dir_all(&child_dir).unwrap();
    let child_dir_canon = std::fs::canonicalize(&child_dir).unwrap();
    let parent_cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
    assert_ne!(child_dir_canon, parent_cwd);
    let mut cwd_child = sh_ctx.clone();
    cwd_child.extensions.insert(attached);
    cwd_child.set_trusted("cwd", child_dir.to_string_lossy().as_ref());
    auth(&mut cwd_child, &spec).unwrap();
    let cwd_stop = cwd_child.cancel.child_token();
    let cwd_head = store.head_seq().unwrap();
    let cwd_out = cwd_child
        .invoke_tool_checked(
            ToolCall {
                id: "w-cwd".into(),
                name: "wait".into(),
                args: serde_json::json!({
                    "since_seq": cwd_head,
                    "commands": ["pwd -P"],
                    "timeout_seconds": 10
                }),
                signature: None,
            },
            0,
            0,
            &q,
            &cwd_stop,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let cwd_outcome: WaitRaceOutcome = serde_json::from_str(&cwd_out).unwrap();
    assert_eq!(cwd_outcome.winner, WaitRaceWinner::CommandExited);
    assert_eq!(
        std::path::PathBuf::from(cwd_outcome.command.unwrap().stdout.trim()),
        child_dir_canon
    );
    assert_eq!(std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap(), parent_cwd);
}

#[test]
fn capacity_watchdog_explicit_enabled_parses_presence_and_rejects_non_bool() {
    use impromptu_swarm::CapacityWatchdogConfig;

    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("cfg.toml");

    assert_eq!(CapacityWatchdogConfig::explicit_enabled_from_config_path(Some(&p)).unwrap(), None);

    std::fs::write(&p, "[swarm.task_dispatch]\nenabled = true\n").unwrap();
    assert_eq!(CapacityWatchdogConfig::explicit_enabled_from_config_path(Some(&p)).unwrap(), None);

    std::fs::write(&p, "[swarm.task_dispatch]\nenabled = true\n[swarm.watchdog]\nenabled = false\n")
        .unwrap();
    assert_eq!(
        CapacityWatchdogConfig::explicit_enabled_from_config_path(Some(&p)).unwrap(),
        Some(false)
    );

    std::fs::write(&p, "[swarm.watchdog]\nenabled = true\n").unwrap();
    assert_eq!(
        CapacityWatchdogConfig::explicit_enabled_from_config_path(Some(&p)).unwrap(),
        Some(true)
    );

    std::fs::write(&p, "[swarm.watchdog]\nenabled = \"yes\"\n").unwrap();
    assert!(CapacityWatchdogConfig::explicit_enabled_from_config_path(Some(&p)).is_err());
}

fn single_shot_run_cmd(prompt: &str) -> crate::EngineCommand {
    crate::EngineCommand::Run {
        prompt: Some(prompt.to_string()),
        keep_alive: false,
        idle_timeout_ms: None,
    }
}

fn test_engine_run_opts<'a>(dir: &'a Path, cfg_path: Option<&'a Path>) -> crate::EngineRunOpts<'a> {
    crate::EngineRunOpts {
        bin_name: "imp",
        dir,
        cfg_path,
        session: "test-hb",
        resume: None,
        fork: None,
        output_format: crate::OutputFormat::Text,
        output_schema: None,
        verbose: false,
        has_bg: false,
        print_banner: false,
    }
}

struct SlowToolModel {
    step: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl impromptu_turn::Model for SlowToolModel {
    async fn complete(
        &self,
        _messages: &[impromptu_turn::Message],
        _tools: &[serde_json::Value],
        _on_chunk: impromptu_turn::ChunkSink<'_>,
    ) -> Result<impromptu_turn::ModelReply, String> {
        use std::sync::atomic::Ordering;
        if self.step.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(impromptu_turn::ModelReply {
                calls: vec![impromptu_turn::ToolCall {
                    id: "call-slow-1".into(),
                    name: "slow_work".into(),
                    args: json!({}),
                    signature: None,
                }],
                ..Default::default()
            })
        } else {
            Ok(impromptu_turn::ModelReply { text: "done".into(), ..Default::default() })
        }
    }
}

type CommitOkHook = Box<dyn FnMut(&impromptu_store::MemoryBackend) + Send>;

struct ControlledStoreBackend {
    inner: impromptu_store::MemoryBackend,
    clock_ms: Option<std::sync::Arc<std::sync::atomic::AtomicI64>>,
    fail_commits: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fail_reads: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_ops: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    commit_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    gate_next_commit: std::sync::Arc<std::sync::atomic::AtomicBool>,
    commit_entered: std::sync::Arc<std::sync::atomic::AtomicBool>,
    commit_finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
    commit_release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    head_seq_commits_seen: std::sync::Arc<std::sync::Mutex<Vec<usize>>>,
    subscribe_all_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    events_since_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    on_commit_ok: std::sync::Arc<std::sync::Mutex<Option<CommitOkHook>>>,
}

impl ControlledStoreBackend {
    fn new(clock_ms: Option<std::sync::Arc<std::sync::atomic::AtomicI64>>) -> Self {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::sync::{Arc, Condvar, Mutex};
        Self {
            inner: impromptu_store::MemoryBackend::new(),
            clock_ms,
            fail_commits: Arc::new(AtomicBool::new(false)),
            fail_reads: Arc::new(AtomicBool::new(false)),
            failed_ops: Arc::new(AtomicUsize::new(0)),
            commit_count: Arc::new(AtomicUsize::new(0)),
            gate_next_commit: Arc::new(AtomicBool::new(false)),
            commit_entered: Arc::new(AtomicBool::new(false)),
            commit_finished: Arc::new(AtomicBool::new(false)),
            commit_release: Arc::new((Mutex::new(false), Condvar::new())),
            head_seq_commits_seen: Arc::new(Mutex::new(Vec::new())),
            subscribe_all_count: Arc::new(AtomicUsize::new(0)),
            events_since_count: Arc::new(AtomicUsize::new(0)),
            on_commit_ok: Arc::new(Mutex::new(None)),
        }
    }
}

impl impromptu_store::StoreBackend for ControlledStoreBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[impromptu_store::Precondition],
        ops: &[impromptu_store::CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        use std::sync::atomic::Ordering;
        if self.fail_commits.load(Ordering::Acquire) {
            self.failed_ops.fetch_add(1, Ordering::AcqRel);
            return Err(impromptu_store::CommitError::Backend("transient rpc failure".into()));
        }
        let gated = self.gate_next_commit.swap(false, Ordering::AcqRel);
        if gated {
            self.commit_entered.store(true, Ordering::Release);
            let (lock, cv) = &*self.commit_release;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
        }
        let res = self.inner.commit(preconditions, ops);
        if res.is_ok() {
            self.commit_count.fetch_add(1, Ordering::AcqRel);
            if let Some(mut cb) = self.on_commit_ok.lock().unwrap().take() {
                cb(&self.inner);
            }
        }
        if gated {
            self.commit_finished.store(true, Ordering::Release);
        }
        res
    }

    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        use std::sync::atomic::Ordering;
        if self.fail_reads.load(Ordering::Acquire) {
            self.failed_ops.fetch_add(1, Ordering::AcqRel);
            return Err("transient read rpc failure".into());
        }
        match &req {
            impromptu_store::StoreRead::HeadSeq => {
                self.head_seq_commits_seen
                    .lock()
                    .unwrap()
                    .push(self.commit_count.load(Ordering::Acquire));
            }
            impromptu_store::StoreRead::EventsSince { .. } => {
                self.events_since_count.fetch_add(1, Ordering::AcqRel);
            }
            _ => {}
        }
        self.inner.read(req)
    }

    fn subscribe(
        &self,
        handles: &[impromptu_store::Handle],
    ) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.subscribe_all_count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.inner.subscribe_all()
    }

    fn now_ms(&self) -> i64 {
        self.clock_ms
            .as_ref()
            .map(|c| c.load(std::sync::atomic::Ordering::Acquire))
            .unwrap_or_else(|| self.inner.now_ms())
    }
}

async fn wait_for_actor<F>(
    store: &impromptu_store::Store,
    principal: &str,
    timeout: std::time::Duration,
    mut pred: F,
) -> impromptu_swarm::Actor
where
    F: FnMut(&impromptu_swarm::Actor) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let st = store.clone();
        let p = principal.to_string();
        let actor = tokio::task::spawn_blocking(move || impromptu_swarm::actor_get(&st, &p))
            .await
            .unwrap()
            .unwrap();
        if let Some(a) = actor {
            if pred(&a) {
                return a;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("timed out waiting for actor '{principal}' condition; last={a:?}");
            }
        } else if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for actor '{principal}' to exist");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn run_heartbeat_skips_unwired_ephemeral_watched_and_non_prompt_runs() {
    use crate::wiring::store_swarm::{start_run_heartbeat, start_run_heartbeat_with_interval};
    use crate::EngineCommand;
    use impromptu_swarm::{actor_get, register_agent_spec, StoreAgentSpec, WiredStore};
    use std::time::Duration;

    let run_p = single_shot_run_cmd("hello");

    // 1. No store / store plugin disabled.
    let mut ctx = Context::default();
    assert!(start_run_heartbeat(&run_p, &mut ctx, &StoreWireResult::default()).is_none());
    assert!(ctx.funcs.is_empty());

    // 2. Unconfigured auto-ephemeral `:memory:` store (`imp --principal w1 run -p "hello"`).
    let mut eph_ctx = Context::default();
    let eph_w = wire_store_agent_context(
        &mut eph_ctx,
        None,
        None,
        Some("worker"),
        Some("w1"),
        StoreWiringOpts {
            principal: Some("w1"),
            role: Some("worker"),
            ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(eph_w.ephemeral && eph_w.resolved_store_path.is_none());
    let funcs_before = eph_ctx.funcs.len();
    assert!(start_run_heartbeat(&run_p, &mut eph_ctx, &eph_w).is_none());
    assert_eq!(eph_ctx.funcs.len(), funcs_before);

    // 3. Already watched store (`watcher_bg = true`), single and multi-store.
    let st = impromptu_store::in_memory_store();
    let mut watched = store_wire_with(st.clone());
    watched.watcher_bg = true;
    assert!(start_run_heartbeat(&run_p, &mut ctx, &watched).is_none());

    let watched_multi = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(st.clone())),
        stores: vec![WiredStore {
            alias: "default".into(),
            store: crate::swarm_store_host::wrap_host_swarm_store(st.clone()),
            path: Some(PathBuf::from("/tmp/a.db")),
            principal: Some("w1".into()),
            role: Some("worker".into()),
            primary: true,
            watcher_bg: true,
        }],
        watcher_bg: true,
        effective_principal: Some("w1".into()),
        ..Default::default()
    };
    assert!(start_run_heartbeat(&run_p, &mut ctx, &watched_multi).is_none());

    // 4. Missing, empty, human, or reserved `store` principals.
    for p in [None, Some(""), Some("   "), Some("agent:"), Some("human:alice"), Some("store")] {
        let mut w = store_wire_with(st.clone());
        w.effective_principal = p.map(str::to_string);
        assert!(start_run_heartbeat(&run_p, &mut ctx, &w).is_none(), "principal={p:?}");
    }

    // 5. Non-single-shot commands and zero interval.
    let valid_w = store_wire_with(st.clone());
    let other_cmds = [
        EngineCommand::Run { prompt: None, keep_alive: false, idle_timeout_ms: None },
        EngineCommand::Run { prompt: Some("   ".into()), keep_alive: false, idle_timeout_ms: None },
        EngineCommand::Run { prompt: Some("hi".into()), keep_alive: true, idle_timeout_ms: None },
        EngineCommand::Serve { command: None, http: None, unix: None, bearer_token_env: None },
    ];
    for cmd in &other_cmds {
        assert!(start_run_heartbeat(cmd, &mut ctx, &valid_w).is_none(), "cmd={cmd:?}");
    }
    assert!(start_run_heartbeat_with_interval(&run_p, &mut ctx, &valid_w, Duration::ZERO).is_none());
    assert!(ctx.funcs.is_empty());

    // 6. Multi-store: only unwatched attachments are heartbeated.
    let primary = impromptu_store::in_memory_store();
    let secondary = impromptu_store::in_memory_store();
    let spec = StoreAgentSpec::default();
    register_agent_spec(&primary, "w-multi", Some("worker"), &spec, None).unwrap();
    register_agent_spec(&secondary, "w-multi", Some("worker"), &spec, None).unwrap();
    let p_before = actor_get(&primary, "w-multi").unwrap().unwrap();
    let s_before = actor_get(&secondary, "w-multi").unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    let mixed_w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(primary.clone())),
        stores: vec![
            WiredStore {
                alias: "primary".into(),
                store: crate::swarm_store_host::wrap_host_swarm_store(primary.clone()),
                path: Some(PathBuf::from("/tmp/p.db")),
                principal: Some("w-multi".into()),
                role: Some("worker".into()),
                primary: true,
                watcher_bg: true,
            },
            WiredStore {
                alias: "secondary".into(),
                store: crate::swarm_store_host::wrap_host_swarm_store(secondary.clone()),
                path: Some(PathBuf::from("/tmp/s.db")),
                principal: Some("agent:w-multi".into()),
                role: Some("worker".into()),
                primary: false,
                watcher_bg: false,
            },
        ],
        watcher_bg: true,
        effective_principal: Some("w-multi".into()),
        ..Default::default()
    };
    let hb = start_run_heartbeat_with_interval(
        &run_p,
        &mut ctx,
        &mixed_w,
        Duration::from_millis(20),
    )
    .expect("secondary unwatched store should start heartbeat");
    let s_after = wait_for_actor(&secondary, "w-multi", Duration::from_secs(2), |a| {
        a.heartbeat_ms > s_before.heartbeat_ms
    })
    .await;
    hb.shutdown().await;
    let p_after = actor_get(&primary, "w-multi").unwrap().unwrap();
    assert_eq!(p_after.version, p_before.version, "watched primary must not be double-heartbeated");
    assert!(s_after.version > s_before.version);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_heartbeat_refreshes_during_slow_tool_turn_and_stops_cleanly_on_exit() {
    use crate::wiring::store_swarm::{register_for_run, start_run_heartbeat_with_interval};
    use clap::Parser as _;
    use impromptu_core::{Func, Output};
    use impromptu_turn::ContextToolExt;
    use impromptu_services::auto_update::is_agent_actively_working;
    use impromptu_store::{Caller, CommitOp};
    use impromptu_swarm::actor_to_ui_json;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use std::time::Duration;

    crate::register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let cfg_path = tmp.path().join("worker.toml");
    std::fs::write(
        &cfg_path,
        "[store]\nbackend = \"sqlite\"\nwatch = false\n\n[plugins]\npaths = []\n",
    )
    .unwrap();

    let cli = AgentCli::parse_from([
        "imp",
        "run",
        "--principal",
        "w-proc",
        "--role",
        "worker",
        "--config",
        &cfg_path.to_string_lossy(),
        "--state",
        &db_path.to_string_lossy(),
        "-p",
        "run slow work",
    ]);
    let cmd = cli.command.clone().unwrap();
    let mut ctx = Context::default();
    impromptu_turn::install_host_hooks(&mut ctx);
    let sw_opts = store_wiring_opts(&cli, Some(&cfg_path), None, false, false);
    let w = wire_store_agent_context(
        &mut ctx,
        Some(&cfg_path),
        None,
        Some("worker"),
        Some("w-proc"),
        sw_opts,
    )
    .unwrap();
    assert!(!w.ephemeral);
    assert!(!w.watcher_bg, "single-shot run -p with watch=false must not attach StoreWatcher");
    let store = w.store.clone().expect("wired SQLite store");

    let _err_relay = register_for_run(&mut ctx, &cli, Some(&cfg_path), &w, false, true, None).unwrap();
    impromptu_turn::Turn::default().register(&mut ctx);

    let (entered_tx, mut entered_rx) = tokio::sync::watch::channel(false);
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let entered_tx = Arc::new(entered_tx);
    ctx.tool(Func::tool(
        json!({
            "name": "slow_work",
            "description": "Blocks until released by the test.",
            "parameters": {"type": "object", "properties": {}}
        }),
        move |_| {
            let entered_tx = Arc::clone(&entered_tx);
            let mut release_rx = release_rx.clone();
            async move {
                let _ = entered_tx.send_replace(true);
                let _ = release_rx.wait_for(|&r| r).await;
                Ok(Output::text("finished"))
            }
        },
    ));
    ctx.set_model(Arc::new(SlowToolModel { step: AtomicUsize::new(0) }));

    let interval = Duration::from_millis(25);
    let hb = start_run_heartbeat_with_interval(&cmd, &mut ctx, &w, interval)
        .expect("store-wired unwatched run -p must start heartbeat");

    let dir_owned = tmp.path().to_path_buf();
    let cfg_owned = cfg_path.clone();
    let run_task = tokio::spawn(async move {
        let opts = test_engine_run_opts(&dir_owned, Some(&cfg_owned));
        crate::execute_engine_command(cmd, &mut ctx, opts).await
    });

    tokio::time::timeout(Duration::from_secs(5), entered_rx.wait_for(|&v| v))
        .await
        .expect("slow_work tool should start")
        .unwrap();

    let a0 = wait_for_actor(&crate::swarm_store_host::recover_host_swarm_store(&store), "w-proc", Duration::from_secs(2), |a| {
        a.is_turn_active() && !a.offline && a.heartbeat_ms.is_some()
    })
    .await;
    let hb0 = a0.heartbeat_ms.unwrap();

    // Heartbeat must advance across multiple ticks while the tool call stays blocked.
    let a1 = wait_for_actor(&crate::swarm_store_host::recover_host_swarm_store(&store), "w-proc", Duration::from_secs(2), |a| {
        a.heartbeat_ms.is_some_and(|h| h > hb0)
    })
    .await;
    let hb1 = a1.heartbeat_ms.unwrap();
    let a2 = wait_for_actor(&crate::swarm_store_host::recover_host_swarm_store(&store), "w-proc", Duration::from_secs(2), |a| {
        a.heartbeat_ms.is_some_and(|h| h > hb1)
    })
    .await;
    let hb2 = a2.heartbeat_ms.unwrap();
    assert!(a2.is_turn_active() && !a2.offline);
    let (online, _, _, ui_json) = actor_to_ui_json(&a2, 120, hb2);
    assert!(online);
    assert_eq!(ui_json["stale"], false);
    assert_eq!(ui_json["live_status"], "working");
    assert!(is_agent_actively_working(&ui_json));

    // A stale `offline` tag applied mid-turn is cleared on the next heartbeat tick.
    let st_tag = store.clone();
    tokio::task::spawn_blocking(move || {
        crate::swarm_store_host::recover_host_swarm_store(&st_tag)
            .commit_as(
                &Caller::raw("agent:w-proc"),
                &[],
                &[CommitOp::AddTags {
                    id: "agent:w-proc".into(),
                    tags: vec!["offline".into()],
                    actor: "agent:w-proc".into(),
                }],
            )
            .unwrap();
    })
    .await
    .unwrap();
    let recovered = wait_for_actor(&crate::swarm_store_host::recover_host_swarm_store(&store), "w-proc", Duration::from_secs(2), |a| {
        !a.offline && a.heartbeat_ms.is_some_and(|h| h > hb2)
    })
    .await;
    let (_, _, _, rec_ui) = actor_to_ui_json(&recovered, 120, recovered.heartbeat_ms.unwrap());
    assert_eq!(rec_ui["live_status"], "working");
    assert!(is_agent_actively_working(&rec_ui));

    // Finish the tool call and confirm clean shutdown + offline transition.
    let _ = release_tx.send_replace(true);
    tokio::time::timeout(Duration::from_secs(5), run_task)
        .await
        .expect("run -p should exit cleanly without hanging")
        .unwrap()
        .expect("run -p should succeed");

    assert!(hb.is_stopped(), "app.shutdown hook must stop heartbeat before run -p returns");
    let exited = wait_for_actor(&crate::swarm_store_host::recover_host_swarm_store(&store), "w-proc", Duration::from_secs(2), |a| a.offline).await;
    assert!(!exited.is_turn_active());
    let (online_after, _, _, exit_ui) = actor_to_ui_json(&exited, 120, exited.updated_at);
    assert!(!online_after);
    assert_eq!(exit_ui["live_status"], "offline");
    assert!(!is_agent_actively_working(&exit_ui));

    // No post-exit heartbeat ticks may bump version or resurrect the offline actor.
    tokio::time::sleep(interval * 5).await;
    let st_chk = store.clone();
    let settled = tokio::task::spawn_blocking(move || impromptu_swarm::actor_get(st_chk.as_ref(), "w-proc"))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(settled.offline);
    assert_eq!(settled.version, exited.version);
    assert_eq!(settled.heartbeat_ms, exited.heartbeat_ms);

    hb.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_heartbeat_fails_open_on_transient_store_error_and_recovers() {
    use crate::wiring::store_swarm::start_run_heartbeat_with_interval;
    use impromptu_core::{Func, Output};
    use impromptu_turn::ContextToolExt;
    use impromptu_services::auto_update::is_agent_actively_working;
    use impromptu_store::Store;
    use impromptu_swarm::{
        actor_get, actor_patch_meta, actor_to_ui_json, register_agent_spec, StoreAgentSpec,
    };
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let clock = Arc::new(AtomicI64::new(1_000_000));
    let backend = Arc::new(ControlledStoreBackend::new(Some(Arc::clone(&clock))));
    let store = Store::from_backend(backend.clone());
    register_agent_spec(&store, "w-flaky", Some("worker"), &StoreAgentSpec::default(), None).unwrap();
    actor_patch_meta(
        &store,
        &impromptu_store::Caller::new("w-flaky"),
        "w-flaky",
        [("active_turn".into(), Some(json!(true)))],
        None,
    )
    .unwrap();
    let mut w = store_wire_with(store.clone());
    w.effective_principal = Some("w-flaky".into());

    let tmp = tempfile::tempdir().unwrap();
    let cmd = single_shot_run_cmd("survive flaky store");
    let mut ctx = Context::default();
    impromptu_turn::install_host_hooks(&mut ctx);
    impromptu_turn::Turn::default().register(&mut ctx);

    let (entered_tx, mut entered_rx) = tokio::sync::watch::channel(false);
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let entered_tx = Arc::new(entered_tx);
    ctx.tool(Func::tool(
        json!({
            "name": "slow_work",
            "description": "Blocks until released.",
            "parameters": {"type": "object", "properties": {}}
        }),
        move |_| {
            let entered_tx = Arc::clone(&entered_tx);
            let mut release_rx = release_rx.clone();
            async move {
                let _ = entered_tx.send_replace(true);
                let _ = release_rx.wait_for(|&r| r).await;
                Ok(Output::text("ok"))
            }
        },
    ));
    ctx.set_model(Arc::new(SlowToolModel { step: AtomicUsize::new(0) }));

    // Inject transient commit errors before ticks fire.
    backend.fail_commits.store(true, Ordering::Release);
    let hb = start_run_heartbeat_with_interval(&cmd, &mut ctx, &w, Duration::from_millis(20))
        .expect("heartbeat started");

    let dir_owned = tmp.path().to_path_buf();
    let run_task = tokio::spawn(async move {
        let opts = test_engine_run_opts(&dir_owned, None);
        crate::execute_engine_command(cmd, &mut ctx, opts).await
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx.wait_for(|&v| v))
        .await
        .unwrap()
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while backend.failed_ops.load(Ordering::Acquire) < 2 {
        assert!(tokio::time::Instant::now() < deadline, "expected transient commit failures");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(actor_get(&store, "w-flaky").unwrap().unwrap().heartbeat_ms, Some(1_000_000));

    // Also inject transient read errors.
    let before_reads = backend.failed_ops.load(Ordering::Acquire);
    backend.fail_reads.store(true, Ordering::Release);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while backend.failed_ops.load(Ordering::Acquire) <= before_reads {
        assert!(tokio::time::Instant::now() < deadline, "expected transient read failure");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Advance synthetic clock past stale_after_secs=120s and restore the store:
    // next tick must refresh heartbeat_ms and restore online/working status.
    clock.store(1_150_000, Ordering::Release);
    backend.fail_reads.store(false, Ordering::Release);
    backend.fail_commits.store(false, Ordering::Release);
    let refreshed = wait_for_actor(&store, "w-flaky", Duration::from_secs(2), |a| {
        a.heartbeat_ms == Some(1_150_000)
    })
    .await;
    let (online, _, _, ui_json) = actor_to_ui_json(&refreshed, 120, 1_150_000);
    assert!(online);
    assert_eq!(ui_json["live_status"], "working");
    assert!(is_agent_actively_working(&ui_json));

    let _ = release_tx.send_replace(true);
    tokio::time::timeout(Duration::from_secs(5), run_task)
        .await
        .unwrap()
        .unwrap()
        .expect("transient heartbeat failures must never abort the worker turn");
    assert!(hb.is_stopped());
    hb.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_heartbeat_drains_inflight_tick_before_app_shutdown_marks_offline() {
    use crate::wiring::store_swarm::start_run_heartbeat_with_interval;
    use impromptu_core::{Event, EventQueue, Output};
    use impromptu_store::Store;
    use impromptu_swarm::{actor_get, mark_actor_offline, register_agent_spec, StoreAgentSpec};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let backend = Arc::new(ControlledStoreBackend::new(None));
    let store = Store::from_backend(backend.clone());
    register_agent_spec(&store, "w-race", Some("worker"), &StoreAgentSpec::default(), None).unwrap();
    let mut w = store_wire_with(store.clone());
    w.effective_principal = Some("w-race".into());

    let mut ctx = Context::default();
    let saw_finished = Arc::new(AtomicBool::new(false));
    let saw_finished_cb = Arc::clone(&saw_finished);
    let commit_finished = Arc::clone(&backend.commit_finished);
    let st_cb = store.clone();
    // Same priority (0) as `agent-store-lifecycle`.
    ctx.on("test.mark_offline", ["app.shutdown"], move |_, _| {
        let saw_finished_cb = Arc::clone(&saw_finished_cb);
        let commit_finished = Arc::clone(&commit_finished);
        let st_cb = st_cb.clone();
        async move {
            saw_finished_cb.store(commit_finished.load(Ordering::Acquire), Ordering::Release);
            let _ = tokio::task::spawn_blocking(move || mark_actor_offline(&st_cb, "w-race")).await;
            Ok(Output::default())
        }
    });

    backend.gate_next_commit.store(true, Ordering::Release);
    let cmd = single_shot_run_cmd("race");
    let hb = start_run_heartbeat_with_interval(&cmd, &mut ctx, &w, Duration::from_millis(15))
        .expect("heartbeat started");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !backend.commit_entered.load(Ordering::Acquire) {
        assert!(tokio::time::Instant::now() < deadline, "heartbeat commit should enter gate");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let release = Arc::clone(&backend.commit_release);
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    });

    let q = EventQueue::default();
    q.push(Event::new("shutdown", serde_json::Value::Null));
    ctx.event_queue = Some(q);
    ctx.run().await.unwrap();
    releaser.await.unwrap();

    assert!(
        saw_finished.load(Ordering::Acquire),
        "imp.run.heartbeat_stop (priority -100) must drain the in-flight tick before priority-0 app.shutdown"
    );
    assert!(hb.is_stopped());
    assert!(actor_get(&store, "w-race").unwrap().unwrap().offline);
    hb.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_heartbeat_fast_turn_child_fork_app_start_error_and_drop() {
    use crate::wiring::store_swarm::{
        start_run_heartbeat, start_run_heartbeat_with_interval, DEFAULT_RUN_HEARTBEAT_INTERVAL,
    };
    use impromptu_core::{Event, EventQueue};
    use impromptu_turn::{ChunkSink, Message, Model, ModelReply};
    use impromptu_store::Store;
    use impromptu_swarm::{actor_get, register_agent_spec, StoreAgentSpec};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct InstantModel;
    #[async_trait::async_trait]
    impl Model for InstantModel {
        async fn complete(
            &self,
            _: &[Message],
            _: &[serde_json::Value],
            _: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            Ok(ModelReply { text: "fast".into(), ..Default::default() })
        }
    }

    assert_eq!(DEFAULT_RUN_HEARTBEAT_INTERVAL, Duration::from_secs(30));

    // 1. Fast turn with default 30s interval emits zero extra heartbeat commits and exits quickly.
    let backend = Arc::new(ControlledStoreBackend::new(None));
    let store = Store::from_backend(backend.clone());
    register_agent_spec(&store, "w-fast", Some("worker"), &StoreAgentSpec::default(), None).unwrap();
    let commits_after_reg = backend.commit_count.load(Ordering::Acquire);
    let mut w = store_wire_with(store.clone());
    w.effective_principal = Some("w-fast".into());

    let tmp = tempfile::tempdir().unwrap();
    let cmd = single_shot_run_cmd("hi");
    let mut ctx = Context::default();
    impromptu_turn::install_host_hooks(&mut ctx);
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx.set_model(Arc::new(InstantModel));

    let t0 = Instant::now();
    let hb = start_run_heartbeat(&cmd, &mut ctx, &w).expect("heartbeat started");
    crate::execute_engine_command(cmd.clone(), &mut ctx, test_engine_run_opts(tmp.path(), None))
        .await
        .unwrap();
    hb.shutdown().await;
    assert!(t0.elapsed() < Duration::from_secs(2), "fast turn took {:?}", t0.elapsed());
    assert_eq!(
        backend.commit_count.load(Ordering::Acquire),
        commits_after_reg,
        "fast turn must not emit an immediate t=0 heartbeat commit"
    );

    // 2. Forked inproc child (`spawn_id`) shutting down and dropping must not stop parent heartbeat.
    let mut parent_ctx = Context::default();
    let hb_parent =
        start_run_heartbeat_with_interval(&cmd, &mut parent_ctx, &w, Duration::from_millis(20))
            .expect("parent heartbeat started");
    let mut child_ctx = parent_ctx.fork();
    child_ctx.set_trusted("spawn_id", json!("child-1"));
    let cq = EventQueue::default();
    cq.push(Event::new("shutdown", serde_json::Value::Null));
    child_ctx.event_queue = Some(cq);
    child_ctx.run().await.unwrap();
    drop(child_ctx);
    assert!(!hb_parent.is_stopped(), "inproc child shutdown must not stop parent heartbeat");
    let hb_before = actor_get(&store, "w-fast").unwrap().unwrap().heartbeat_ms;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let _ = wait_for_actor(&store, "w-fast", Duration::from_secs(2), |a| {
        a.heartbeat_ms > hb_before
    })
    .await;

    // 3. Dropping `RunHeartbeat` stops further ticks even while `parent_ctx` stays alive.
    drop(hb_parent);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let ver_after_drop = actor_get(&store, "w-fast").unwrap().unwrap().version;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(actor_get(&store, "w-fast").unwrap().unwrap().version, ver_after_drop);

    // 4. `app.start` failure skips `app.shutdown`; explicit `hb.shutdown().await` still stops cleanly.
    let mut fail_ctx = Context::default();
    impromptu_turn::install_host_hooks(&mut fail_ctx);
    impromptu_turn::Turn::default().register(&mut fail_ctx);
    fail_ctx.on("test.fail_start", ["app.start"], |_, _| async { Err("boom".into()) });
    let hb_fail =
        start_run_heartbeat_with_interval(&cmd, &mut fail_ctx, &w, Duration::from_millis(20))
            .expect("heartbeat started");
    let err = crate::execute_engine_command(cmd, &mut fail_ctx, test_engine_run_opts(tmp.path(), None))
        .await
        .unwrap_err();
    assert!(err.contains("boom"), "unexpected error: {err}");
    assert!(!hb_fail.is_stopped());
    hb_fail.shutdown().await;
    assert!(hb_fail.is_stopped());
    let ver_after_stop = actor_get(&store, "w-fast").unwrap().unwrap().version;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(actor_get(&store, "w-fast").unwrap().unwrap().version, ver_after_stop);
}

#[test]
fn wiring_loads_agent_bundle_prompt_and_effective_tool_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let cos_dir = tmp.path().join("agents/cos");
    std::fs::create_dir_all(&cos_dir).unwrap();
    std::fs::write(
        cos_dir.join("AGENT.md"),
        "---\nname: cos\ndescription: test\n---\n\n# Chief of Staff\nStay concise.\n",
    )
    .unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        r#"
[agents.cos]
bundle = "agents/cos"
trust_domain = "personal"

[agents.cos-rw]
bundle = "agents/cos"
[agents.cos-rw.tool_policy]
max_door = "two_way"
deny = ["run_shell_command"]
"#,
    )
    .unwrap();

    let mut ctx = Context::default();
    let opts = StoreWiringOpts {
        cfg_path: Some(&cfg),
        principal: Some("cos"),
        role: Some("cos"),
        auto_shared_store: false,
        ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
        ..Default::default()
    };
    let wire =
        wire_store_agent_context(&mut ctx, Some(&cfg), None, Some("cos"), Some("cos"), opts)
            .unwrap();
    assert_eq!(wire.resolved_role.as_deref(), Some("cos"));
    let sp = ctx.system_prompt();
    assert!(sp.contains("# Chief of Staff"), "prompt missing body: {sp}");
    assert!(!sp.contains("name: cos"), "frontmatter leaked: {sp}");

    let cos_tp = store_swarm::load_effective_tool_policy(Some(&cfg), Some("cos")).unwrap();
    assert!(cos_tp.is_none());
    let pol =
        impromptu_services::ToolPolicy::resolve_for_role(Some("cos"), cos_tp.as_ref(), false);
    assert_eq!(pol.max_door, Some(impromptu_turn::DoorClass::Read));
    assert!(pol.deny.iter().any(|d| d == "run_shell_command"));

    let rw_tp = store_swarm::load_effective_tool_policy(Some(&cfg), Some("cos-rw"))
        .unwrap()
        .expect("explicit tool_policy");
    assert_eq!(rw_tp.max_door, Some(impromptu_turn::DoorClass::TwoWay));
}

#[tokio::test]
async fn wire_tool_access_wires_auto_mode_judge_and_records_telemetry_and_audit() {
    use impromptu_turn::{
        ChunkSink, ContextTurnExt, DoorClass, Message, Model, ModelReply, ToolAuthorizer, ToolCall,
        TurnState,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct FakeJudgeModel {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Model for FakeJudgeModel {
        async fn complete(
            &self,
            messages: &[Message],
            tools: &[serde_json::Value],
            on_chunk: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            self.complete_cancellable(
                messages,
                tools,
                impromptu_core::CancellationToken::new(),
                on_chunk,
            )
            .await
        }

        async fn complete_cancellable(
            &self,
            _messages: &[Message],
            tools: &[serde_json::Value],
            _cancel: impromptu_core::CancellationToken,
            _on_chunk: impromptu_turn::ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            assert!(tools.is_empty(), "auto_mode judge must be invoked tool-lessly");
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut meta = serde_json::Map::new();
            meta.insert("tokens_in".into(), json!(77));
            meta.insert("tokens_out".into(), json!(19));
            Ok(ModelReply {
                text: r#"{"decision":"allow","confidence":0.93,"reason":"safe cargo check"}"#.into(),
                meta,
                ..Default::default()
            })
        }

        fn model_id(&self) -> Option<String> {
            Some("judge-fake".into())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let store = impromptu_store::in_memory_store();
    let cfg_p = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        r#"
[plugins.tool_policy]
require_one_way_confirmation = true

[plugins.tool_policy.auto_mode]
enabled = true
timeout_ms = 500
min_confidence = 0.85
"#,
    )
    .unwrap();

    let judge_calls = Arc::new(AtomicUsize::new(0));
    let mut ctx = Context::default();
    ctx.set_model(Arc::new(FakeJudgeModel { calls: judge_calls.clone() }));
    let base_policy =
        impromptu_services::ToolPolicy::from_role_and_env(Some("worker"), None, false)
            .apply_config_path(Some(&cfg_p))
            .unwrap();
    ctx.install(&base_policy).unwrap();

    let w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
        resolved_store_path: None,
        effective_principal: Some("worker1".into()),
        resolved_role: Some("worker".into()),
        ..Default::default()
    };
    crate::wiring::wire_tool_access_with_cfg(
        &mut ctx,
        &w,
        &GetInput::reject_headless(),
        Some(&cfg_p),
    )
    .unwrap();

    let auth = ctx
        .extensions
        .get::<Arc<dyn ToolAuthorizer>>()
        .expect("ToolAuthorizer registered");
    let res = auth
        .check_call(
            &TurnState::default(),
            &ToolCall {
                id: "c1".into(),
                name: "run_shell_command".into(),
                args: json!({"command": "cargo check"}),
                signature: None,
            },
            DoorClass::OneWay,
        )
        .await;
    assert!(res.is_ok(), "auto_mode judge should allow cargo check: {res:?}");
    assert_eq!(judge_calls.load(Ordering::SeqCst), 1);

    // Tier-3 tool MUST bypass the judge and hit headless confirm refusal.
    let tier3 = auth
        .check_call(
            &TurnState::default(),
            &ToolCall {
                id: "c2".into(),
                name: "elevation_request".into(),
                args: json!({}),
                signature: None,
            },
            DoorClass::OneWay,
        )
        .await;
    assert!(tier3.is_err(), "Tier-3 must never be auto-approved");
    assert_eq!(judge_calls.load(Ordering::SeqCst), 1);

    let audits = store
        .table_query::<impromptu_services::policy::PolicyAuditRecord>(
            impromptu_store::TableQuery::new().limit(10),
        )
        .unwrap();
    assert_eq!(audits.len(), 2);
    let allowed_row = audits.iter().find(|r| r.tool_name == "run_shell_command").unwrap();
    assert_eq!(allowed_row.decision, "allow");
    assert_eq!(allowed_row.tokens_in, 77);
    assert_eq!(allowed_row.tokens_out, 19);
    let tier3_row = audits.iter().find(|r| r.tool_name == "elevation_request").unwrap();
    assert_eq!(tier3_row.decision, "tier3_blocked");
    assert!(tier3_row.tier3_blocked);

    let events = store.events_since(0, Some(50)).unwrap();
    assert!(events.iter().any(|e| e.kind == "policy.auto_mode"));
    assert!(events.iter().any(|e| e.kind == "model.judge.completed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn register_for_run_wires_supervisor_before_registering_agent_online() {
    use crate::wiring::store_swarm::register_for_run;
    use clap::Parser as _;
    use impromptu_core::{Event, EventQueue};
    use impromptu_store::{CommitOp, Store, StoreBackend};
    use impromptu_swarm::{actor_get, AgentStopArgs, SpawnHandle, WiredStore};
    use impromptu_turn::{ChunkSink, Message, Model, ModelReply};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;

    struct IdleModel;
    #[async_trait::async_trait]
    impl Model for IdleModel {
        async fn complete(
            &self,
            _: &[Message],
            _: &[serde_json::Value],
            _: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            Ok(ModelReply { text: "ok".into(), ..Default::default() })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let empty_cfg = tmp.path().join("empty.toml");
    std::fs::write(&empty_cfg, "").unwrap();
    let serve_cli = AgentCli::parse_from(["imp", "serve"]);

    for multi_store in [false, true] {
        let primary_backend = Arc::new(ControlledStoreBackend::new(None));
        let primary_store = Store::from_backend(primary_backend.clone());
        impromptu_store::seed_store_owner(&primary_backend.inner, "human:owner").unwrap();
        let secondary_backend = Arc::new(ControlledStoreBackend::new(None));
        let secondary_store = Store::from_backend(secondary_backend.clone());

        // Inject an `agent.spawn` targeting `supervisor:lead` at the exact instant `agent:lead`
        // is first committed online — reproducing the UI `POST /api/workers` TOCTOU window.
        *primary_backend.on_commit_ok.lock().unwrap() = Some(Box::new(|inner| {
            inner
                .commit(
                    &[],
                    &[CommitOp::EmitEvent {
                        kind: "agent.spawn".into(),
                        actor: "human:owner".into(),
                        target: "supervisor:lead".into(),
                        payload: json!({
                            "target": "inproc://worker1",
                            "principal": "worker1",
                            "role": "worker",
                        }),
                    }],
                )
                .expect("inject agent.spawn right after agent:lead registration commit");
        }));

        let w = if multi_store {
            StoreWireResult {
                store: Some(crate::swarm_store_host::wrap_host_swarm_store(primary_store.clone())),
                stores: vec![
                    WiredStore {
                        alias: "default".into(),
                        store: crate::swarm_store_host::wrap_host_swarm_store(primary_store.clone()),
                        path: None,
                        principal: Some("lead".into()),
                        role: Some("lead".into()),
                        primary: true,
                        watcher_bg: false,
                    },
                    WiredStore {
                        alias: "shared".into(),
                        store: crate::swarm_store_host::wrap_host_swarm_store(secondary_store.clone()),
                        path: None,
                        principal: Some("lead".into()),
                        role: Some("lead".into()),
                        primary: false,
                        watcher_bg: false,
                    },
                ],
                effective_principal: Some("lead".into()),
                resolved_role: Some("lead".into()),
                ..Default::default()
            }
        } else {
            StoreWireResult {
                store: Some(crate::swarm_store_host::wrap_host_swarm_store(primary_store.clone())),
                stores: vec![],
                effective_principal: Some("lead".into()),
                resolved_role: Some("lead".into()),
                ..Default::default()
            }
        };

        let mut ctx = Context::default();
        ctx.set_model(Arc::new(IdleModel));
        let _relay =
            register_for_run(&mut ctx, &serve_cli, Some(&empty_cfg), &w, false, true, None)
                .unwrap();

        let head_seq_reads = primary_backend.head_seq_commits_seen.lock().unwrap().clone();
        assert!(
            !head_seq_reads.is_empty(),
            "multi_store={multi_store}: persistent ActorBridge::register must snapshot HeadSeq"
        );
        assert!(
            head_seq_reads.iter().all(|&c| c == 0),
            "multi_store={multi_store}: every StoreRead::HeadSeq during register_for_run (including ActorBridge::register boot_seq) must happen before register_agent_spec commits agent:lead (saw commits={head_seq_reads:?})"
        );
        assert!(
            primary_backend.commit_count.load(Ordering::Acquire) >= 1,
            "multi_store={multi_store}: register_agent_spec must commit agent:lead on primary store"
        );
        assert!(
            actor_get(&primary_store, "lead").unwrap().is_some_and(|a| !a.offline),
            "multi_store={multi_store}: agent:lead must be online on primary store"
        );
        if multi_store {
            assert!(
                secondary_backend.commit_count.load(Ordering::Acquire) >= 1,
                "multi_store=true: register_agent_spec must commit agent:lead on secondary store"
            );
            assert!(
                actor_get(&secondary_store, "lead").unwrap().is_some_and(|a| !a.offline),
                "multi_store=true: agent:lead must be online on secondary store"
            );
        }
        assert_eq!(
            primary_backend.subscribe_all_count.load(Ordering::Acquire),
            0,
            "multi_store={multi_store}: no background control loop may start before ctx.run()"
        );
        assert_eq!(
            primary_backend.events_since_count.load(Ordering::Acquire),
            0,
            "multi_store={multi_store}: no control polling may run before ctx.run()"
        );

        let handle = ctx.extensions.get::<SpawnHandle>().expect("SpawnHandle").as_ref().clone();
        let q = EventQueue::default();
        ctx.event_queue = Some(q.clone());
        let run_task = tokio::spawn(async move { ctx.run().await });

        let worker = wait_for_actor(&primary_store, "worker1", Duration::from_secs(3), |a| {
            !a.offline && !a.endpoints.is_empty() && handle.is_running("worker1")
        })
        .await;
        assert_eq!(worker.short_id(), "worker1");
        assert!(
            handle.is_running("worker1"),
            "multi_store={multi_store}: injected agent.spawn must be processed once ctx.run() starts"
        );

        let _ = handle
            .tool_stop(AgentStopArgs { principal: "worker1".into(), ..Default::default() })
            .await;
        q.push(Event::new("shutdown", serde_json::Value::Null));
        tokio::time::timeout(Duration::from_secs(5), run_task)
            .await
            .expect("ctx.run() shutdown timeout")
            .unwrap()
            .unwrap();
    }
}

#[test]
fn register_for_run_fail_closed_zero_writes_and_reg_false() {
    use crate::wiring::store_swarm::register_for_run;
    use clap::Parser as _;
    use impromptu_store::Store;
    use impromptu_swarm::{actor_get, SpawnHandle};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let empty_cfg = tmp.path().join("empty.toml");
    std::fs::write(&empty_cfg, "").unwrap();
    let bad_limits = tmp.path().join("bad_limits.toml");
    std::fs::write(&bad_limits, "[spawn_limits]\nunknown_knob = 99\n").unwrap();
    let serve_cli = AgentCli::parse_from(["imp", "serve"]);

    // 1. Direct `wire_agent_supervisor` performs 0 Store writes and starts 0 background tasks before `ctx.run()`.
    let sup_backend = Arc::new(ControlledStoreBackend::new(None));
    let sup_store = Store::from_backend(sup_backend.clone());
    let sup_w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(sup_store)),
        effective_principal: Some("lead".into()),
        resolved_role: Some("lead".into()),
        ..Default::default()
    };
    let mut sup_ctx = Context::default();
    wire_agent_supervisor(&mut sup_ctx, &serve_cli, Some(&empty_cfg), &sup_w, true, None).unwrap();
    assert_eq!(sup_backend.commit_count.load(Ordering::Acquire), 0);
    assert_eq!(sup_backend.subscribe_all_count.load(Ordering::Acquire), 0);
    assert_eq!(sup_backend.events_since_count.load(Ordering::Acquire), 0);
    assert_eq!(*sup_backend.head_seq_commits_seen.lock().unwrap(), vec![0]);

    // 2. Malformed supervisor config fails `register_for_run` before publishing `agent:lead`.
    let bad_backend = Arc::new(ControlledStoreBackend::new(None));
    let bad_store = Store::from_backend(bad_backend.clone());
    let bad_w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(bad_store.clone())),
        effective_principal: Some("lead".into()),
        resolved_role: Some("lead".into()),
        ..Default::default()
    };
    let mut bad_ctx = Context::default();
    let err = register_for_run(&mut bad_ctx, &serve_cli, Some(&bad_limits), &bad_w, false, true, None)
        .map(|_| ())
        .unwrap_err();
    assert!(err.contains("invalid [spawn_limits]"), "unexpected err: {err}");
    assert_eq!(bad_backend.commit_count.load(Ordering::Acquire), 0);
    assert!(actor_get(&bad_store, "lead").unwrap().is_none());
    assert_eq!(bad_backend.subscribe_all_count.load(Ordering::Acquire), 0);
    assert_eq!(bad_backend.events_since_count.load(Ordering::Acquire), 0);

    // 3. `register_agent_spec` commit failure returns `Err` with 0 Store commits and 0 bg tasks.
    let fail_backend = Arc::new(ControlledStoreBackend::new(None));
    fail_backend.fail_commits.store(true, Ordering::Release);
    let fail_store = Store::from_backend(fail_backend.clone());
    let fail_w = StoreWireResult {
        store: Some(crate::swarm_store_host::wrap_host_swarm_store(fail_store.clone())),
        effective_principal: Some("lead".into()),
        resolved_role: Some("lead".into()),
        ..Default::default()
    };
    let mut fail_ctx = Context::default();
    let fail_err =
        register_for_run(&mut fail_ctx, &serve_cli, Some(&empty_cfg), &fail_w, false, true, None)
            .map(|_| ())
            .unwrap_err();
    assert!(fail_err.contains("transient rpc failure"), "unexpected err: {fail_err}");
    assert_eq!(fail_backend.commit_count.load(Ordering::Acquire), 0);
    assert!(fail_backend.failed_ops.load(Ordering::Acquire) >= 1);
    assert!(actor_get(&fail_store, "lead").unwrap().is_none());
    assert_eq!(fail_backend.subscribe_all_count.load(Ordering::Acquire), 0);
    assert_eq!(fail_backend.events_since_count.load(Ordering::Acquire), 0);

    // 4. `reg = false` (non-registering runs) skips both supervisor and spec registration.
    let run_cli = AgentCli::parse_from(["imp", "run", "-p", "ping"]);
    for cli in [&run_cli, &serve_cli] {
        let nr_backend = Arc::new(ControlledStoreBackend::new(None));
        let nr_store = Store::from_backend(nr_backend.clone());
        let nr_w = StoreWireResult {
            store: Some(crate::swarm_store_host::wrap_host_swarm_store(nr_store.clone())),
            effective_principal: Some("lead".into()),
            resolved_role: Some("lead".into()),
            ..Default::default()
        };
        let mut nr_ctx = Context::default();
        register_for_run(&mut nr_ctx, cli, Some(&empty_cfg), &nr_w, false, false, None).unwrap();
        assert_eq!(nr_backend.commit_count.load(Ordering::Acquire), 0);
        assert!(nr_backend.head_seq_commits_seen.lock().unwrap().is_empty());
        assert!(nr_ctx.extensions.get::<SpawnHandle>().is_none());
        assert!(actor_get(&nr_store, "lead").unwrap().is_none());
        assert_eq!(nr_backend.subscribe_all_count.load(Ordering::Acquire), 0);
        assert_eq!(nr_backend.events_since_count.load(Ordering::Acquire), 0);
    }
}

#[test]
fn register_for_run_scoped_child_token_fails_closed_without_commits_or_bg_tasks() {
    use crate::wiring::store_swarm::register_for_run;
    use clap::Parser as _;
    use impromptu_store::{Caller, NodePutReq, Store, STORE_AUTH_TOKEN_ENV};
    use impromptu_swarm::{actor_get, actor_upsert, ActorUpsertReq};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    const CHILD_MODE_ENV: &str = "IMP_TEST_REGISTER_FOR_RUN_SCOPED_CHILD_MODE";
    if let Ok(mode) = std::env::var(CHILD_MODE_ENV) {
        let tmp = tempfile::tempdir().unwrap();
        let empty_cfg = tmp.path().join("empty.toml");
        std::fs::write(&empty_cfg, "").unwrap();
        let serve_cli = AgentCli::parse_from(["imp", "serve"]);

        let backend = Arc::new(ControlledStoreBackend::new(None));
        let store = Store::from_backend(backend.clone());
        store.seed_owner("human:owner").unwrap();
        match mode.as_str() {
            "unregistered" => {}
            "fenced_retired" => {
                store
                    .node_put(
                        &Caller::human("owner").unwrap(),
                        NodePutReq {
                            id: Some("agent:w-child".into()),
                            tags: vec![
                                "actor".into(),
                                "agent".into(),
                                "role:worker".into(),
                                "ephemeral".into(),
                                "retired".into(),
                            ],
                            body: json!({
                                "endpoints": [],
                                "spec": {},
                                "meta": { "lifecycle": "retired" },
                            }),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }
            "fenced_stopped" => {
                actor_upsert(
                    &store,
                    &Caller::human("owner").unwrap(),
                    ActorUpsertReq {
                        id: Some("w-child".into()),
                        handles: vec!["role:worker".into()],
                        meta: Some(json!({ "manually_stopped": true })),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            other => panic!("unknown child mode: {other}"),
        }
        let commits_before = backend.commit_count.load(Ordering::Acquire);
        let w = StoreWireResult {
            store: Some(crate::swarm_store_host::wrap_host_swarm_store(store.clone())),
            effective_principal: Some("w-child".into()),
            resolved_role: Some("worker".into()),
            ..Default::default()
        };
        let mut ctx = Context::default();
        let err = register_for_run(&mut ctx, &serve_cli, Some(&empty_cfg), &w, false, true, None)
            .map(|_| ())
            .unwrap_err();
        match mode.as_str() {
            "unregistered" => {
                assert!(err.contains("not pre-registered"), "unexpected err: {err}");
                assert!(actor_get(&store, "w-child").unwrap().is_none());
            }
            "fenced_retired" => {
                assert!(err.contains("retired"), "unexpected err: {err}");
            }
            "fenced_stopped" => {
                assert!(err.contains("manually stopped"), "unexpected err: {err}");
            }
            _ => unreachable!(),
        }
        assert_eq!(
            backend.commit_count.load(Ordering::Acquire),
            commits_before,
            "mode={mode}: scoped-child failure must perform 0 new Store commits"
        );
        assert_eq!(
            backend.subscribe_all_count.load(Ordering::Acquire),
            0,
            "mode={mode}: no background tasks may start before ctx.run()"
        );
        assert_eq!(
            backend.events_since_count.load(Ordering::Acquire),
            0,
            "mode={mode}: no control polling may start before ctx.run()"
        );
        return;
    }

    let exe = std::env::current_exe().expect("current test binary");
    for mode in ["unregistered", "fenced_retired", "fenced_stopped"] {
        let out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "wiring::tests::register_for_run_scoped_child_token_fails_closed_without_commits_or_bg_tasks",
                "--nocapture",
            ])
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env(CHILD_MODE_ENV, mode)
            .env(STORE_AUTH_TOKEN_ENV, "scoped-child-test-token")
            .output()
            .expect("spawn scoped-child subprocess");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "mode={mode} subprocess failed: status={:?}\nstdout={stdout}\nstderr={stderr}",
            out.status
        );
    }
}

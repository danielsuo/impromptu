//! Store-backed behavioral tests for `impromptu_skills` (`feature = "store"`).

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
#[path = "../../../plugins/turn/tests/common/mod.rs"]
mod common;

use common::MockModel;
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{ModelReply, TurnState as State};
use impromptu_skills::{
    add_skill_path, attach_skill_paths, attach_skills, ensure_skill_tables, list_skill_paths,
    migrate_legacy_agent_skills, read_agent_skill_selection, read_agent_skills_state,
    read_dynamic_skill_paths, remove_skill_path, seed_skill_paths_from_config,
    set_agent_skill_override, set_skill_path_enabled, sync_skills_state_to_store,
    validate_and_discover_skill_path, AgentSkill, LegacyAgentSkills, SkillEntry, Skills,
    SkillsConfigState, SkillsState, SkillsSyncState, SKILLS_PLUGIN_TOML,
};
use impromptu_store::{Caller, NodePutReq, TableQuery};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

async fn attach_skills_oop(ctx: &mut Context, skills: Skills, cfg: Option<&Path>) {
    let cwd = std::env::current_dir().unwrap();
    let cfg_state = skills.to_config_state(
        cfg.map(Path::to_path_buf),
        ctx.trusted().get("role").and_then(Value::as_str).map(str::to_string),
        Some(cwd.clone()),
    );
    ctx.plugin_state_insert(SkillsConfigState::KEY, serde_json::to_value(cfg_state).unwrap());
    let _ = skills.populate_state_in(ctx);
    let mut env = BTreeMap::new();
    if let Some(p) = cfg {
        env.insert("IMP_CONFIG_PATH".into(), p.to_string_lossy().into_owned());
    }
    let (spec, _) = impromptu_core::plugin::parse_plugin_manifest_str(
        "skills",
        &cwd,
        SKILLS_PLUGIN_TOML,
        Some(&impromptu_core::plugin::PluginPolicyConfig {
            enabled: Some(true),
            allow: Some(vec!["events.blocking".into()]),
            allow_in_subagent: Some(true),
            env,
            ..Default::default()
        }),
    )
    .unwrap();
    let mut oop = impromptu_turn::plugin::ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();
    oop.register(ctx);
}

fn wsk(root: &Path, rel: &str, md: &str) -> PathBuf {
    let d = root.join(rel);
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("SKILL.md");
    std::fs::write(&p, md).unwrap();
    p
}
fn ok_t(t: &str) -> Result<ModelReply, String> {
    Ok(ModelReply { text: t.into(), ..Default::default() })
}
fn mctx(steps: Vec<Result<ModelReply, String>>, tools: &[&str]) -> Context {
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(steps)));
    impromptu_turn::Turn::default().register(&mut ctx);
    for n in tools {
        let sc = json!({"name": n, "description": n, "parameters": {"type": "OBJECT", "properties": {}}});
        ctx.tool(Func::tool(sc, |_| async { Ok(Output::text("ok")) }));
    }
    ctx
}
async fn run_ext(mut ctx: Context, text: &str) -> State {
    let ev = Event::new("external", json!({"source": "cli", "text": text}));
    ctx.source(move |s, _| {
        let ev = ev.clone();
        async move {
            s.push(ev);
            s.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();
    ctx.turn_state()
}

#[tokio::test] // allow_core_test
async fn dynamic_skill_paths_seed_toggle_remove_and_turn_discovery() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg_sk");
    let ui_dir = tmp.path().join("ui_sk");
    let bad_dir = tmp.path().join("empty_sk");
    std::fs::create_dir_all(&bad_dir).unwrap();
    wsk(&cfg_dir, "cfg-one", "---\nname: cfg-one\ndescription: Cfg One\n---\nCFG_ONE");
    wsk(&ui_dir, "ui-two", "---\nname: ui-two\ndescription: UI Two\n---\nUI_TWO");

    let cfg = tmp.path().join("c.toml");
    std::fs::write(&cfg, format!("[skills]\npaths = [\"{}\"]\n", cfg_dir.display())).unwrap();

    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    seed_skill_paths_from_config(&store, &caller, Some(&cfg)).unwrap();

    // Bad / empty skill directory fails validation cleanly.
    assert!(validate_and_discover_skill_path(bad_dir.to_str().unwrap(), Some(&cfg)).is_err());
    assert!(validate_and_discover_skill_path("/nonexistent/skills/path", Some(&cfg)).is_err());

    // Add valid dynamic skill path via Store.
    let (ui_canon, ui_skills) =
        validate_and_discover_skill_path(ui_dir.to_str().unwrap(), Some(&cfg)).unwrap();
    add_skill_path(&store, &caller, &ui_canon, &ui_skills, "ui").unwrap();
    assert_eq!(list_skill_paths(&store).unwrap().len(), 2);

    // Toggle config-seeded path off; re-seeding must NOT re-enable it.
    let cfg_canon = std::fs::canonicalize(&cfg_dir).unwrap();
    let cfg_id = cfg_canon.display().to_string();
    set_skill_path_enabled(&store, &caller, &cfg_id, Some(false)).unwrap();
    seed_skill_paths_from_config(&store, &caller, Some(&cfg)).unwrap();
    let after_seed = list_skill_paths(&store).unwrap();
    assert!(!after_seed.iter().find(|r| r.id == cfg_id).unwrap().enabled);

    // Run turn with attach_skill_paths: only `ui-two` is active; `cfg-one` is disabled.
    let mut ctx = mctx(vec![ok_t("ok")], &[]);
    ctx.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    let st_clone = store.clone();
    let init = read_dynamic_skill_paths(&store).ok().and_then(|d| serde_json::to_value(d).ok());
    attach_skill_paths(&mut ctx, init, move || {
        let s = st_clone.clone();
        async move { read_dynamic_skill_paths(&s).ok().and_then(|d| serde_json::to_value(d).ok()) }
    });
    attach_skills_oop(&mut ctx, Skills::default(), Some(&cfg)).await;
    let st = run_ext(ctx, "hello").await;
    let ss: SkillsState =
        serde_json::from_value(st.plugin_state[SkillsState::KEY].clone()).unwrap();
    let names: Vec<&str> = ss.available.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"ui-two"), "expected ui-two in {names:?}");
    assert!(!names.contains(&"cfg-one"), "cfg-one should be disabled in {names:?}");

    // Removing config path creates tombstone so re-seeding will not resurrect it.
    assert!(remove_skill_path(&store, &caller, &cfg_id).unwrap());
    seed_skill_paths_from_config(&store, &caller, Some(&cfg)).unwrap();
    assert_eq!(list_skill_paths(&store).unwrap().len(), 1);

    // Removing UI path deletes it cleanly.
    let ui_id = ui_canon.display().to_string();
    assert!(remove_skill_path(&store, &caller, &ui_id).unwrap());
    assert!(list_skill_paths(&store).unwrap().is_empty());
}

#[tokio::test] // allow_core_test
async fn prefix_stable_dynamic_skills_coalesce_toggles_and_read_file_on_demand() {
    let tmp = tempfile::tempdir().unwrap();
    let cat = tmp.path().join("cat");
    let big_body = format!("SECRET_TWELVE_KB_BODY\n{}", "detail line\n".repeat(1000));
    let alpha_path = wsk(
        &cat,
        "alpha",
        &format!(
            "---\nname: alpha\ndescription: \"Line one\\n  Line two\"\nallowed-tools: [read_file]\n---\n{big_body}"
        ),
    );
    let beta_path = wsk(
        &cat,
        "beta",
        "---\nname: beta\ndescription: Beta skill\nallowed-tools: [grep]\n---\nBETA_BODY",
    );
    let cfg = tmp.path().join("cfg.toml");
    std::fs::write(
        &cfg,
        format!("[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\n", cat.display()),
    )
    .unwrap();

    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    ensure_skill_tables(&store).unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("worker-prefix".into()),
                tags: Vec::new(),
                body: json!({"role": "worker"}),
                expected_version: None,
            },
        )
        .unwrap();

    let alpha_call = Ok(ModelReply {
        calls: vec![serde_json::from_value(json!({
            "id": "rf1",
            "name": "read_file",
            "args": { "file_path": alpha_path.display().to_string() }
        }))
        .unwrap()],
        ..Default::default()
    });
    let mock = Arc::new(MockModel::scripted(vec![
        alpha_call,
        ok_t("T1"),
        ok_t("T2"),
        ok_t("T3"),
        ok_t("T4"),
    ]));
    let mut ctx = Context::with_model(mock.clone());
    impromptu_turn::Turn::default().register(&mut ctx);
    ctx.set_system_prompt("BASE_SYSTEM");
    ctx.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    for t in impromptu_fs::Fs::in_dir(&cat).tools() {
        ctx.tool(t);
    }
    let policy = impromptu_services::ToolPolicy::default();
    let fp = policy.clone();
    ctx.tool(
        impromptu_core::Func::on("tool_policy.filter", ["turn.start"], move |inp, _app| {
            let p = fp.clone();
            async move {
                let cur = inp.turn_state();
            let Some(allow) = p.filter_tool_names(&cur) else {
                    return Ok(impromptu_core::Output::default());
                };
                let mut next = cur;
                next.apply_patch(impromptu_turn::StatePatch {
                    allow_tools: Some(allow),
                    ..Default::default()
                });
                Ok(impromptu_core::Output::default().with_next(next))
            }
        })
        .with_priority(10),
    );
    ctx.on("tool_policy", ["tool.call"], move |inp, _app| {
        let p = policy.clone();
        async move {
            let tc = inp.parse::<impromptu_turn::ToolCall>()?;
            p.check_call(&inp.turn_state(), &tc)?;
            Ok(impromptu_core::Output::default())
        }
    });
    attach_skills_oop(&mut ctx, Skills::default(), Some(&cfg)).await;

    // Seed catalog and disable `beta` before Turn 1 so Turn 1 starts with `alpha` only.
    let init_sk: SkillsState =
        serde_json::from_value(ctx.plugin_state_get(SkillsState::KEY).unwrap().clone()).unwrap();
    sync_skills_state_to_store(&store, &caller, "worker-prefix", Some("worker"), &init_sk).unwrap();
    set_agent_skill_override(&store, &caller, "worker-prefix", "beta", Some("disabled"), None)
        .unwrap();

    let init_sel = read_agent_skill_selection(&store, "worker-prefix", Some("worker"))
        .ok()
        .and_then(|s| serde_json::to_value(s).ok());
    let st_read = store.clone();
    let st_write = store.clone();
    attach_skills(
        &mut ctx,
        init_sel,
        move || {
            let s = st_read.clone();
            async move {
                read_agent_skill_selection(&s, "worker-prefix", Some("worker"))
                    .ok()
                    .and_then(|sel| serde_json::to_value(sel).ok())
            }
        },
        move |val| {
            let s = st_write.clone();
            async move {
                serde_json::from_value::<SkillsState>(val)
                    .ok()
                    .and_then(|sk| {
                        sync_skills_state_to_store(
                            &s,
                            &Caller::new("agent"),
                            "worker-prefix",
                            Some("worker"),
                            &sk,
                        )
                        .ok()
                    })
                    .is_some()
            }
        },
    );

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    ctx.on("td", ["turn.done"], move |inp, _| {
        let tx = tx.clone();
        async move {
            let _ = tx.send(inp.turn());
            Ok(Output::default())
        }
    });
    let st_src = store.clone();
    ctx.source(move |sink, _| {
        let rx = rx.clone();
        let st = st_src.clone();
        async move {
            // Turn 1: match `alpha`, read SKILL.md via read_file on demand.
            sink.push(Event::new("external", json!({"source": "cli", "text": "help with alpha"})));
            rx.lock().await.recv().await.unwrap();

            // 10 idle toggles that net out to the exact same state (`beta` still disabled).
            for i in 0..10 {
                let ov = if i % 2 == 0 { "enabled" } else { "disabled" };
                set_agent_skill_override(
                    &st,
                    &Caller::new("human:owner"),
                    "worker-prefix",
                    "beta",
                    Some(ov),
                    None,
                )
                .unwrap();
            }
            sink.push(Event::new("external", json!({"source": "cli", "text": "turn 2"})));
            rx.lock().await.recv().await.unwrap();

            // Rapid idle toggles ending in net change: `beta` enabled, `alpha` disabled.
            for ov in ["disabled", "enabled", "disabled", "enabled"] {
                set_agent_skill_override(
                    &st,
                    &Caller::new("human:owner"),
                    "worker-prefix",
                    "beta",
                    Some(ov),
                    None,
                )
                .unwrap();
            }
            set_agent_skill_override(
                &st,
                &Caller::new("human:owner"),
                "worker-prefix",
                "alpha",
                Some("disabled"),
                None,
            )
            .unwrap();
            sink.push(Event::new("external", json!({"source": "cli", "text": "turn 3"})));
            rx.lock().await.recv().await.unwrap();

            // Turn 4: no changes since Turn 3 -> zero new deltas.
            sink.push(Event::new("external", json!({"source": "cli", "text": "turn 4"})));
            rx.lock().await.recv().await.unwrap();
            sink.push(Event::new("shutdown", Value::Null));
        }
    });

    ctx.run().await.unwrap();

    let reqs = mock.requests.lock().unwrap();
    let schemas = mock.tool_schemas.lock().unwrap();
    assert_eq!(reqs.len(), 5);

    // 1. messages[0] & tools[] stay byte-for-byte frozen across all steps/turns.
    let sys0 = &reqs[0][0].content;
    assert!(sys0.contains("- alpha: Line one Line two (path:"), "sys0={sys0:?}");
    assert!(!sys0.contains("beta:"));
    assert!(!sys0.contains("SECRET_TWELVE_KB_BODY"));
    for i in 1..reqs.len() {
        assert_eq!(reqs[i][0].content, *sys0, "system prompt mutated on req {i}");
        assert_eq!(schemas[i], schemas[0], "tool schemas mutated on req {i}");
    }

    // 2. Turn 1 emitted compact pointer (no 12KB body) and read_file loaded SKILL.md on demand.
    assert!(reqs[0].iter().any(|m| {
        m.role == "user"
            && m.content.contains("<skill_hint name=\"alpha\" trigger=\"auto_name\" path=")
            && !m.content.contains("SECRET_TWELVE_KB_BODY")
    }));
    assert!(reqs[1]
        .iter()
        .flat_map(|m| m.results.iter())
        .any(|r| r.output.as_deref().is_ok_and(|o| o.contains("SECRET_TWELVE_KB_BODY"))));

    // 3. Turn 2 (10 no-op idle toggles) emitted 0 <skills_delta> messages.
    let delta_count = |req: &[impromptu_turn::Message]| -> usize {
        req.iter().filter(|m| m.role == "user" && m.content.contains("<skills_delta")).count()
    };
    assert_eq!(delta_count(&reqs[0]), 0);
    assert_eq!(delta_count(&reqs[2]), 0);

    // 4. Turn 3 (net change) emitted 1 coalesced <skills_delta>, and Turn 4 emitted 0 new deltas.
    assert_eq!(delta_count(&reqs[3]), 1);
    assert!(reqs[3].iter().any(|m| {
        m.role == "user"
            && m.content.contains(&format!("enabled=\"beta (path: {})\"", beta_path.display()))
            && m.content.contains("disabled=\"alpha\"")
            && m.content.contains("locked_tools=\"grep\"")
    }));
    assert_eq!(delta_count(&reqs[4]), 1);

    // 5. Digest persisted in plugin_state["skills.sync"].last_sent_selection_digest.
    let sync: SkillsSyncState =
        serde_json::from_value(ctx.plugin_state_get(SkillsSyncState::KEY).unwrap().clone()).unwrap();
    assert!(!sync.last_sent_selection_digest.is_empty());
    assert!(sync.last_sent_skills.contains_key("beta"));
    assert!(!sync.last_sent_skills.contains_key("alpha"));
    assert!(ctx.turn_state().messages.iter().skip(1).all(|m| m.role != "system"));
}

#[test]
fn skills_sync_and_legacy_migration_work_without_agents_table() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("worker-1");

    // 1. ensure_skill_tables and sync_skills_state_to_store succeed with zero `agents` table.
    ensure_skill_tables(&store).unwrap();
    assert!(store.raw_table_query("agents", TableQuery::new()).unwrap().is_empty());

    let state = SkillsState {
        loaded_count: 1,
        invocable: vec!["local-skill".into()],
        available: vec![SkillEntry {
            name: "local-skill".into(),
            description: "Local skill".into(),
            source: "inline".into(),
            path: None,
            enabled: true,
            model_invocable: true,
            user_invocable: false,
        }],
        ..Default::default()
    };
    sync_skills_state_to_store(&store, &caller, "worker-1", Some("worker"), &state).unwrap();
    let loaded = read_agent_skills_state(&store, "worker-1", Some("worker")).unwrap().unwrap();
    assert_eq!(loaded.invocable, vec!["local-skill"]);

    // 2. Explicit legacy callback migrates caller-provided records + legacy `skills:` nodes cleanly.
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("skills:legacy-w".into()),
                tags: Vec::new(),
                body: json!({"agent": "legacy-w", "disabled": ["migrated-skill"]}),
                expected_version: None,
            },
        )
        .unwrap();
    let mut cleared = Vec::new();
    migrate_legacy_agent_skills(
        &store,
        |_| {
            Ok(vec![LegacyAgentSkills {
                agent: "legacy-w".into(),
                state: SkillsState {
                    loaded_count: 1,
                    invocable: vec!["migrated-skill".into()],
                    available: vec![SkillEntry {
                        name: "migrated-skill".into(),
                        description: "Migrated".into(),
                        source: "inline".into(),
                        path: None,
                        enabled: true,
                        model_invocable: true,
                        user_invocable: false,
                    }],
                    ..Default::default()
                },
            }])
        },
        |_, agent| {
            cleared.push(agent.to_string());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(cleared, vec!["legacy-w"]);
    assert!(store.node_get("skills:legacy-w").unwrap().is_none());
    let migrated_row = store.table_get::<AgentSkill>("legacy-w/migrated-skill").unwrap().unwrap();
    assert_eq!(migrated_row.override_state.as_deref(), Some("disabled"));
    assert_eq!(
        read_agent_skill_selection(&store, "legacy-w", None).unwrap().disabled,
        vec!["migrated-skill"]
    );
}

#[tokio::test]
async fn oop_skills_does_not_read_store_decisions_and_enforces_plugin_state_guards() {
    use impromptu_core::plugin::{
        EventParams,
        HelloParams,
        HelloReply,
        HostContext,
        ShutdownParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_skills::{
        DynamicSkillPaths, SharedDecision, SharedDecisions, SkillsState,
    };
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    use tempfile::TempDir;
    use tokio::io::BufReader;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("store.db");
    let store = RpcStoreOpener::default()
        .open(&StoreTarget::Sqlite(db_path.clone()))
        .unwrap();

    // Even when a Store `decision` node exists, `plugins/knowledge` is the sole Store reader
    // and `plugins/skills` never mirrors Store `decision` nodes into `skills.decisions`.
    store
        .node_put(
            &Caller::new("owner"),
            NodePutReq {
                id: Some("dec-store-guard".into()),
                tags: vec!["decision".into()],
                body: json!({
                    "title": "Store Path Guard",
                    "description": "Owned by plugins/knowledge.",
                    "body": "Always run store tests before modifying plugins/store/.",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let cfg = dir.path().join("impromptu.toml");
    std::fs::write(&cfg, "[skills]\n").unwrap();

    let (client_read, plugin_write) = tokio::io::duplex(64 * 1024);
    let (plugin_read, client_write) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move {
        impromptu_skills::plugin::run_plugin_io(plugin_read, plugin_write).await
    });
    let peer = RpcPeer::spawn(BufReader::new(client_read), client_write, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "store-decision-worker".into(),
                runtime_id: 1,
                host: HostContext {
                    config_path: Some(cfg),
                    store_target: Some(db_path.display().to_string()),
                    principal: Some("worker".into()),
                    role: Some("worker".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let start_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                payload: json!({}),
                state: Some(json!({})),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let mut plugin_state = serde_json::Map::new();
    for (k, v) in start_res.patch.unwrap().plugin_state_patch {
        plugin_state.insert(k, v);
    }
    assert!(plugin_state.contains_key(DynamicSkillPaths::KEY));
    assert!(!plugin_state.contains_key(SharedDecisions::KEY));

    // Explicit `plugin_state["skills.decisions"]` still drives multi-axis guards.
    plugin_state.insert(
        SharedDecisions::KEY.into(),
        serde_json::to_value(SharedDecisions {
            decisions: vec![SharedDecision {
                id: "store-guard".into(),
                title: "Store Path Guard".into(),
                description: "Restrict dangerous commands on store changes.".into(),
                body: "Always run store tests before modifying plugins/store/.".into(),
                roles: vec!["worker".into()],
                paths: vec!["plugins/store/**".into()],
                tasks: vec!["task-4658".into()],
                deny_tools: vec!["danger_store_tool".into()],
                deny_arg_patterns: vec!["DROP TABLE".into()],
                verifiers: vec!["cargo test -p impromptu_store".into()],
                require_verifiers_for: vec!["publish_release".into()],
                ..Default::default()
            }],
        })
        .unwrap(),
    );

    // Without task-4658, task-scoped decision must NOT fire.
    let t0: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "check plugins/store/src/lib.rs"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!t0
        .patch
        .as_ref()
        .unwrap()
        .append_messages
        .iter()
        .any(|m| m.content.contains("decision-store-guard")));

    // With role=worker, path=plugins/store/src/lib.rs, and task-4658, all 3 gates match.
    let t1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "check plugins/store/src/lib.rs", "task_id": "task-4658"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let p1 = t1.patch.unwrap();
    assert!(p1
        .append_messages
        .iter()
        .any(|m| m.content.contains("decision-store-guard")));
    for (k, v) in p1.plugin_state_patch {
        plugin_state.insert(k, v);
    }
    let st: SkillsState = serde_json::from_value(plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(st
        .turn_usage
        .iter()
        .any(|u| u.name == "decision-store-guard" && u.origin == "decision"));

    let blocked = peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "tool.call".into(),
                turn: 1,
                payload: json!({"id": "c1", "name": "run_shell_command", "args": {"command": "sqlite3 db 'DROP TABLE nodes'"}}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await;
    assert!(blocked.is_err());

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[cfg(unix)]
mod stalled_store_regression_tests {
    use super::*;
    use impromptu_core::plugin::{
        EventParams,
        HelloParams,
        HelloReply,
        HostContext,
        ShutdownParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_skills::plugin::run_plugin_io_with_store_timeout;
    use impromptu_skills::{
        DynamicSkillPaths, EVENT_APP_START, EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_TURN_START,
    };
    use impromptu_store::{
        build_store_registry, resolve_shared_store_socket_path, CommitError, CommitOp,
        CommitResult, Handle, MemoryBackend, OpenedStore, Precondition, StoreBackend,
        StoreOpenParams, StoreRead, StoreReadResult, StoreServerOpener, StoreSubscription,
        TableSchema, TableSpec,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};
    use tokio::io::BufReader;
    use tokio::net::UnixListener;
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    struct ReadStallGate {
        stalling: AtomicBool,
        entered: AtomicBool,
        entered_notify: Notify,
        released: (Mutex<bool>, Condvar),
    }

    impl ReadStallGate {
        fn new() -> Self {
            Self {
                stalling: AtomicBool::new(false),
                entered: AtomicBool::new(false),
                entered_notify: Notify::new(),
                released: (Mutex::new(false), Condvar::new()),
            }
        }

        fn arm(&self) {
            *self.released.0.lock().unwrap() = false;
            self.entered.store(false, Ordering::Release);
            self.stalling.store(true, Ordering::Release);
        }

        fn release(&self) {
            self.stalling.store(false, Ordering::Release);
            let mut g = self.released.0.lock().unwrap();
            *g = true;
            self.released.1.notify_all();
        }

        async fn wait_entered(&self) {
            while !self.entered.load(Ordering::Acquire) {
                self.entered_notify.notified().await;
            }
        }

        fn maybe_stall(&self) {
            if !self.stalling.load(Ordering::Acquire) {
                return;
            }
            self.entered.store(true, Ordering::Release);
            self.entered_notify.notify_waiters();
            let mut g = self.released.0.lock().unwrap();
            while !*g {
                let (next, res) = self
                    .released
                    .1
                    .wait_timeout(g, Duration::from_secs(3))
                    .unwrap();
                g = next;
                if res.timed_out() {
                    break;
                }
            }
        }
    }

    struct DelayedReadBackend {
        inner: Arc<MemoryBackend>,
        gate: Arc<ReadStallGate>,
    }

    impl StoreBackend for DelayedReadBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }
        fn commit_as_caller(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.inner
                .commit_as_caller(caller, preconditions, ops, delegated_tags)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if !matches!(req, StoreRead::HeadSeq | StoreRead::AfterCursor) {
                self.gate.maybe_stall();
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.gate.maybe_stall();
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    struct DelayedStoreOpener {
        backend: Arc<DelayedReadBackend>,
    }

    impl StoreServerOpener for DelayedStoreOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            let raw = params.target.trim();
            if raw.is_empty() {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "store target must not be empty",
                ));
            }
            Ok(OpenedStore {
                backend: self.backend.clone(),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
        }
    }

    #[tokio::test] // allow_core_test
    async fn stalled_store_read_during_turn_start_never_blocks_tool_call_and_enforces_allowed_tools(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let sk_root = dir.path().join("skills");
        wsk(
            &sk_root,
            "alpha",
            "---\nname: alpha\ndescription: Alpha reader\nallowed-tools: [read_file]\n---\nALPHA_BODY\n",
        );
        let cfg = dir.path().join("impromptu.toml");
        std::fs::write(
            &cfg,
            format!(
                "[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\nno_global_skills = true\n",
                sk_root.display()
            ),
        )
        .unwrap();

        let db_path = dir.path().join("store.db");
        let sock = resolve_shared_store_socket_path(&db_path);
        let listener = UnixListener::bind(&sock).unwrap();
        let gate = Arc::new(ReadStallGate::new());
        let opener = Arc::new(DelayedStoreOpener {
            backend: Arc::new(DelayedReadBackend {
                inner: Arc::new(MemoryBackend::new()),
                gate: Arc::clone(&gate),
            }),
        });
        let store_stop = CancellationToken::new();
        struct TestCleanup {
            gate: Arc<ReadStallGate>,
            stop: CancellationToken,
        }
        impl Drop for TestCleanup {
            fn drop(&mut self) {
                self.gate.release();
                self.stop.cancel();
            }
        }
        let _cleanup = TestCleanup {
            gate: Arc::clone(&gate),
            stop: store_stop.clone(),
        };
        let store_stop_srv = store_stop.clone();
        let store_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = store_stop_srv.cancelled() => break,
                    acc = listener.accept() => {
                        let Ok((stream, _)) = acc else { break; };
                        let op = Arc::clone(&opener);
                        let conn_stop = store_stop_srv.child_token();
                        tokio::spawn(async move {
                            let Ok(reg) = build_store_registry("store", None, op, conn_stop.clone()) else { return; };
                            let (r, w) = tokio::io::split(stream);
                            let _ = RpcPeer::serve(BufReader::new(r), w, reg, Some(conn_stop)).await;
                        });
                    }
                }
            }
        });

        let (client_read, plugin_write) = tokio::io::duplex(64 * 1024);
        let (plugin_read, client_write) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(async move {
            run_plugin_io_with_store_timeout(plugin_read, plugin_write, Duration::from_millis(800))
                .await
        });
        let peer = RpcPeer::spawn(BufReader::new(client_read), client_write, RpcRegistry::new());
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "stalled-store-worker".into(),
                    runtime_id: 1,
                    host: HostContext {
                        config_path: Some(cfg),
                        store_target: Some(db_path.display().to_string()),
                        principal: Some("worker".into()),
                        role: Some("worker".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap();

        let start_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_APP_START.into(),
                    payload: json!({}),
                    state: Some(json!({})),
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap();
        let mut plugin_state = serde_json::Map::new();
        for (k, v) in start_res.patch.unwrap().plugin_state_patch {
            plugin_state.insert(k, v);
        }
        assert!(plugin_state.contains_key(DynamicSkillPaths::KEY));

        // Healthy turn.start populates `skills` (`enforce_allowed = true`, `allowed_patterns = ["read_file"]`).
        let t0: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_TURN_START.into(),
                    turn: 1,
                    payload: json!({"user_input": "please use alpha"}),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap();
        for (k, v) in t0.patch.unwrap().plugin_state_patch {
            plugin_state.insert(k, v);
        }
        let ss0: SkillsState =
            serde_json::from_value(plugin_state[SkillsState::KEY].clone()).unwrap();
        assert!(ss0.enforce_allowed);
        assert!(ss0.allowed_patterns.iter().any(|p| p == "read_file"));

        // Arm Store read stall, start turn.start, and wait until Store read is actively blocked.
        gate.arm();
        let peer_t1 = peer.clone();
        let ps_t1 = plugin_state.clone();
        let stalled_turn = tokio::spawn(async move {
            let started = Instant::now();
            let res = peer_t1
                .call_typed::<_, EventHandleResult>(
                    METHOD_EVENT_HANDLE,
                    &EventParams {
                        kind: EVENT_TURN_START.into(),
                        turn: 2,
                        payload: json!({"user_input": "please use alpha"}),
                        state: Some(json!({ "plugin_state": ps_t1 })),
                        ..Default::default()
                    },
                    Some(Duration::from_secs(2)),
                    None,
                )
                .await;
            (started.elapsed(), res)
        });
        tokio::time::timeout(Duration::from_secs(2), gate.wait_entered())
            .await
            .expect("Store read must enter stall gate");

        // Concurrent `tool.call` (allowed & disallowed) and `tool.done` must finish in < 50ms!
        let tc_ok_start = Instant::now();
        let tc_ok: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_TOOL_CALL.into(),
                    turn: 2,
                    payload: json!({"id": "c1", "name": "read_file", "args": {}}),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                Some(Duration::from_secs(1)),
                None,
            )
            .await
            .expect("allowed read_file must succeed during Store stall");
        assert!(tc_ok.patch.is_some());
        let tc_ok_elapsed = tc_ok_start.elapsed();
        assert!(
            tc_ok_elapsed < Duration::from_millis(50),
            "EVENT_TOOL_CALL (allowed) blocked by Store stall: {tc_ok_elapsed:?}"
        );

        let tc_deny_start = Instant::now();
        let tc_deny = peer
            .call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_TOOL_CALL.into(),
                    turn: 2,
                    payload: json!({"id": "c2", "name": "bash", "args": {"command": "ls"}}),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                Some(Duration::from_secs(1)),
                None,
            )
            .await;
        assert!(
            tc_deny.is_err(),
            "enforce_allowed_tools must still block bash during Store stall"
        );
        let tc_deny_elapsed = tc_deny_start.elapsed();
        assert!(
            tc_deny_elapsed < Duration::from_millis(50),
            "EVENT_TOOL_CALL (denied) blocked by Store stall: {tc_deny_elapsed:?}"
        );

        let td_start = Instant::now();
        let td_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_TOOL_DONE.into(),
                    turn: 2,
                    payload: json!({"ok": true, "call": {"id": "c1", "name": "read_file", "args": {}}}),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                Some(Duration::from_secs(1)),
                None,
            )
            .await
            .expect("EVENT_TOOL_DONE must succeed during Store stall");
        assert!(td_res.patch.is_some());
        assert!(
            td_start.elapsed() < Duration::from_millis(50),
            "EVENT_TOOL_DONE blocked by Store stall"
        );

        // A second turn.start while the first Store read is still wedged fails open immediately.
        let t2_start = Instant::now();
        let t2_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_TURN_START.into(),
                    turn: 3,
                    payload: json!({"user_input": "please use alpha"}),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                Some(Duration::from_secs(1)),
                None,
            )
            .await
            .expect("second turn.start must fail open when read_sem is busy");
        assert!(
            t2_start.elapsed() < Duration::from_millis(100),
            "second turn.start waited on stalled Store read: {:?}",
            t2_start.elapsed()
        );
        assert!(t2_res.patch.is_some());

        // The stalled turn.start #1 must also fail open within bounded store_timeout (~800ms).
        let (t1_elapsed, t1_res) = stalled_turn.await.unwrap();
        let t1 = t1_res.expect("stalled turn.start must fail open without -32003");
        assert!(
            t1_elapsed < Duration::from_millis(1_500),
            "stalled turn.start exceeded bounded store timeout: {t1_elapsed:?}"
        );
        assert!(t1.patch.is_some());

        gate.release();
        let _ = peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams {
                    reason: "stalled_store_read test done".into(),
                })
                .unwrap(),
            )
            .await;
        peer.close();
        store_stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), store_task).await;
    }

    #[tokio::test] // allow_core_test
    async fn stalled_mock_store_socket_at_open_fails_open_without_wedging_events() {
        let dir = tempfile::tempdir().unwrap();
        let sk_root = dir.path().join("skills");
        wsk(
            &sk_root,
            "alpha",
            "---\nname: alpha\ndescription: Alpha reader\nallowed-tools: [read_file]\n---\nALPHA_BODY\n",
        );
        let cfg = dir.path().join("impromptu.toml");
        std::fs::write(
            &cfg,
            format!(
                "[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\nno_global_skills = true\n",
                sk_root.display()
            ),
        )
        .unwrap();

        let db_path = dir.path().join("stalled_open.db");
        let sock = resolve_shared_store_socket_path(&db_path);
        let listener = UnixListener::bind(&sock).unwrap();
        let stop = CancellationToken::new();
        let stop_acc = stop.clone();
        // Mock Unix socket accepts connections and never sends any bytes.
        let blackhole = tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                tokio::select! {
                    _ = stop_acc.cancelled() => break,
                    acc = listener.accept() => {
                        if let Ok((stream, _)) = acc {
                            held.push(stream);
                        } else {
                            break;
                        }
                    }
                }
            }
        });

        let (client_read, plugin_write) = tokio::io::duplex(64 * 1024);
        let (plugin_read, client_write) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(async move {
            run_plugin_io_with_store_timeout(plugin_read, plugin_write, Duration::from_millis(300))
                .await
        });
        let peer = RpcPeer::spawn(BufReader::new(client_read), client_write, RpcRegistry::new());

        let hello_start = Instant::now();
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "stalled-open-worker".into(),
                    runtime_id: 1,
                    host: HostContext {
                        config_path: Some(cfg),
                        store_target: Some(db_path.display().to_string()),
                        principal: Some("worker".into()),
                        role: Some("worker".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap();
        assert!(
            hello_start.elapsed() < Duration::from_millis(200),
            "plugin/hello blocked on stalled Store socket: {:?}",
            hello_start.elapsed()
        );

        let app_start = Instant::now();
        let start_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_APP_START.into(),
                    payload: json!({}),
                    state: Some(json!({})),
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .expect("app.start must fail open when Store open stalls");
        assert!(
            app_start.elapsed() < Duration::from_millis(750),
            "app.start exceeded bounded Store timeout: {:?}",
            app_start.elapsed()
        );

        let mut plugin_state = serde_json::Map::new();
        for (k, v) in start_res.patch.unwrap().plugin_state_patch {
            plugin_state.insert(k, v);
        }

        let turn_start = Instant::now();
        let t_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_TURN_START.into(),
                    turn: 1,
                    payload: json!({"user_input": "please use alpha"}),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                Some(Duration::from_secs(1)),
                None,
            )
            .await
            .expect("turn.start must fail open while Store open is stalled");
        assert!(
            turn_start.elapsed() < Duration::from_millis(500),
            "subsequent turn.start wedged on stalled Store open: {:?}",
            turn_start.elapsed()
        );
        for (k, v) in t_res.patch.unwrap().plugin_state_patch {
            plugin_state.insert(k, v);
        }
        let ss: SkillsState =
            serde_json::from_value(plugin_state[SkillsState::KEY].clone()).unwrap();
        assert!(ss.enforce_allowed);
        assert!(ss.allowed_patterns.iter().any(|p| p == "read_file"));

        let tc_start = Instant::now();
        let tc_deny = peer
            .call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: EVENT_TOOL_CALL.into(),
                    turn: 1,
                    payload: json!({"id": "c1", "name": "bash", "args": {"command": "ls"}}),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                Some(Duration::from_secs(1)),
                None,
            )
            .await;
        assert!(tc_deny.is_err());
        assert!(tc_start.elapsed() < Duration::from_millis(150));

        let _ = peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams {
                    reason: "stalled_open test done".into(),
                })
                .unwrap(),
            )
            .await;
        peer.close();
        stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), blackhole).await;
    }
}

#[test]
fn sync_skills_reuses_cached_content_until_metadata_change_or_reload_and_reads_batches() {
    use impromptu_skills::read_role_skill_bindings;
    let dir = tempfile::TempDir::new().unwrap();
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    ensure_skill_tables(&store).unwrap();

    // 8 skills exceeds the parallel-read threshold (4) to exercise bounded parallel reads.
    let mut paths = Vec::new();
    let mut entries = Vec::new();
    for i in 0..8 {
        let p = dir.path().join(format!("skill-{i:02}.md"));
        std::fs::write(&p, format!("body-v1-{i}")).unwrap();
        let ps = p.display().to_string();
        paths.push(p);
        entries.push(SkillEntry {
            name: format!("skill-{i:02}"),
            description: format!("desc-v1-{i}"),
            source: ps.clone(),
            path: Some(ps),
            enabled: true,
            model_invocable: true,
            user_invocable: true,
        });
    }
    let mut state = SkillsState {
        loaded_count: entries.len(),
        available: entries,
        reload_generation: 1,
        ..Default::default()
    };
    sync_skills_state_to_store(&store, &caller, "lead", Some("lead"), &state).unwrap();
    let bodies = |st: &impromptu_store::Store| -> BTreeMap<String, Option<String>> {
        read_role_skill_bindings(st, Some("lead"))
            .unwrap()
            .store_skills
            .into_iter()
            .map(|s| (s.name, s.body))
            .collect()
    };
    let b1 = bodies(&store);
    assert_eq!(b1.len(), 8);
    for i in 0..8 {
        assert_eq!(b1[&format!("skill-{i:02}")].as_deref(), Some(format!("body-v1-{i}").as_str()));
    }

    // Warm sync with unchanged metadata and reload_generation == 1 reuses cached content (no re-read).
    std::fs::write(&paths[0], "body-v2-0").unwrap();
    sync_skills_state_to_store(&store, &caller, "lead", Some("lead"), &state).unwrap();
    assert_eq!(bodies(&store)["skill-00"].as_deref(), Some("body-v1-0"));

    // Metadata change refreshes only the changed skill.
    std::fs::write(&paths[1], "body-v2-1").unwrap();
    state.available[1].description = "desc-v2-1".into();
    sync_skills_state_to_store(&store, &caller, "lead", Some("lead"), &state).unwrap();
    let b2 = bodies(&store);
    assert_eq!(b2["skill-00"].as_deref(), Some("body-v1-0"));
    assert_eq!(b2["skill-01"].as_deref(), Some("body-v2-1"));

    // Explicit reload (reload_generation > 1) re-reads and updates unchanged-metadata bodies.
    state.reload_generation = 2;
    sync_skills_state_to_store(&store, &caller, "lead", Some("lead"), &state).unwrap();
    assert_eq!(bodies(&store)["skill-00"].as_deref(), Some("body-v2-0"));
}

#[test]
fn read_role_skill_bindings_batches_across_in_chunks_in_sorted_order() {
    use impromptu_skills::{read_role_skill_bindings, set_role_skill_enabled};
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    ensure_skill_tables(&store).unwrap();

    // 260 skills spans >1 ROLE_SKILL_IN_CHUNK (250).
    let entries: Vec<SkillEntry> = (0..260)
        .rev()
        .map(|i| SkillEntry {
            name: format!("sk-{i:03}"),
            description: format!("d-{i:03}"),
            source: "inline".into(),
            path: None,
            enabled: true,
            model_invocable: true,
            user_invocable: false,
        })
        .collect();
    let state = SkillsState {
        loaded_count: entries.len(),
        available: entries,
        reload_generation: 1,
        ..Default::default()
    };
    sync_skills_state_to_store(&store, &caller, "lead", Some("lead"), &state).unwrap();
    set_role_skill_enabled(&store, &caller, "lead", "sk-005", false).unwrap();
    set_role_skill_enabled(&store, &caller, "lead", "sk-255", false).unwrap();

    let bindings = read_role_skill_bindings(&store, Some("lead")).unwrap();
    assert_eq!(bindings.disabled_skills, vec!["sk-005", "sk-255"]);
    assert_eq!(bindings.enabled_skills.len(), 258);
    let expected: Vec<String> = (0..260)
        .filter(|&i| i != 5 && i != 255)
        .map(|i| format!("sk-{i:03}"))
        .collect();
    assert_eq!(bindings.enabled_skills, expected);
    let got_names: Vec<String> = bindings.store_skills.iter().map(|s| s.name.clone()).collect();
    assert_eq!(got_names, expected);
}

#[test]
fn read_and_sync_helpers_skip_repeated_legacy_migration() {
    use impromptu_skills::read_role_skill_bindings;
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    ensure_skill_tables(&store).unwrap();

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("skills:late-legacy".into()),
                tags: Vec::new(),
                body: json!({"agent": "late-legacy", "disabled": ["alpha"]}),
                expected_version: None,
            },
        )
        .unwrap();

    let _ = read_dynamic_skill_paths(&store).unwrap();
    let _ = read_agent_skill_selection(&store, "lead", Some("lead")).unwrap();
    let _ = read_role_skill_bindings(&store, Some("lead")).unwrap();
    sync_skills_state_to_store(&store, &caller, "lead", Some("lead"), &SkillsState::default())
        .unwrap();
    assert!(
        store.node_get("skills:late-legacy").unwrap().is_some(),
        "hot read/sync helpers must use ensure_skill_tables_only rather than re-scanning legacy nodes"
    );

    ensure_skill_tables(&store).unwrap();
    assert!(
        store.node_get("skills:late-legacy").unwrap().is_none(),
        "explicit ensure_skill_tables must still migrate legacy skills:* nodes"
    );
}

#[test]
fn sync_skills_state_to_store_composes_mode_append_overlay_content() {
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    let ov_dir = tmp.path().join("org");
    std::fs::create_dir_all(base_dir.join("flywheel")).unwrap();
    std::fs::create_dir_all(ov_dir.join("flywheel")).unwrap();
    let base_md = base_dir.join("flywheel/SKILL.md");
    let ov_md = ov_dir.join("flywheel/SKILL.md");
    std::fs::write(
        &base_md,
        "---\nname: flywheel\ndescription: Base flywheel\n---\nBASE_STORE_BODY\n",
    )
    .unwrap();
    std::fs::write(
        &ov_md,
        "---\nname: flywheel\nmode: append\n---\nORG_STORE_DELTA\n",
    )
    .unwrap();

    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    ensure_skill_tables(&store).unwrap();

    let mut overlay_paths = std::collections::BTreeMap::new();
    overlay_paths.insert("flywheel".to_string(), vec![ov_md.display().to_string()]);
    let st = SkillsState {
        loaded_count: 1,
        invocable: vec!["flywheel".into()],
        available: vec![SkillEntry {
            name: "flywheel".into(),
            description: "Base flywheel".into(),
            source: base_dir.display().to_string(),
            path: Some(base_md.display().to_string()),
            enabled: true,
            model_invocable: true,
            user_invocable: true,
        }],
        overlay_paths,
        reload_generation: 1,
        ..Default::default()
    };
    sync_skills_state_to_store(&store, &caller, "worker1", Some("worker"), &st).unwrap();
    let row = store
        .table_get::<impromptu_skills::store::Skill>("flywheel")
        .unwrap()
        .expect("synced skill row");
    let content = row.content.expect("composed content");
    assert!(content.contains("BASE_STORE_BODY"), "content={content}");
    assert!(content.contains("ORG_STORE_DELTA"), "content={content}");
    assert!(
        content.find("BASE_STORE_BODY").unwrap() < content.find("ORG_STORE_DELTA").unwrap(),
        "content={content}"
    );
}

#[test]
fn legacy_skills_migration_preserves_non_legacy_nodes_with_bare_skills_tag() {
    let store = impromptu_store::in_memory_store();
    let owner = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker-skills");

    let put = |caller: &Caller, id: &str, tags: &[&str], body: Value| {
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
            .unwrap()
    };

    // Entity nodes, arbitrary user nodes, and non-conforming `skills:*` nodes must all survive
    // migration completely untouched (and never produce spurious `agent_skills` rows).
    put(
        &lead,
        "task-44",
        &["task", "skills", "status:todo"],
        json!({"title": "Initial", "status": "todo"}),
    );
    let task_v2 = put(
        &lead,
        "task-44",
        &["task", "skills", "status:in_progress", "priority:1"],
        json!({
            "title": "Update skills docs",
            "status": "in_progress",
            "agent": "w-task-decoy",
            "disabled": ["alpha"],
        }),
    );
    assert_eq!(task_v2.version, 2);

    let preserved = vec![
        task_v2,
        put(
            &lead,
            "goal-1",
            &["goal", "skills", "status:active"],
            json!({"title": "Skills reliability", "status": "active"}),
        ),
        put(
            &owner,
            "msg-1",
            &["message", "skills", "channel:main"],
            json!({"body": "Discussing skills", "channel": "main"}),
        ),
        put(
            &lead,
            "kn-000001",
            &["knowledge", "artifact", "skills"],
            json!({"title": "Skills runbook", "body": "Keep topic tags safe."}),
        ),
        put(
            &owner,
            "fb-1",
            &["feedback", "skills"],
            json!({"title": "Skills UI note", "status": "open"}),
        ),
        put(
            &lead,
            "rev-1",
            &["review", "skills"],
            json!({"task_id": "task-44", "verdict": "approve"}),
        ),
        put(
            &worker,
            "agent:worker-skills",
            &["actor", "agent", "skills"],
            json!({"role": "worker"}),
        ),
        put(
            &owner,
            "note-skills-only",
            &["skills"],
            json!({"agent": "w-note-decoy", "disabled": ["alpha"]}),
        ),
        put(
            &owner,
            "skills:tagged-task",
            &["skills", "task"],
            json!({"agent": "w-tagged-decoy", "disabled": ["alpha"]}),
        ),
        put(
            &owner,
            "skills:extra-tag",
            &["custom"],
            json!({"disabled": ["alpha"]}),
        ),
        put(
            &owner,
            "skills:extra-field",
            &["skills"],
            json!({"agent": "w-extra-decoy", "disabled": ["alpha"], "title": "not legacy"}),
        ),
        put(&owner, "skills:empty-body", &["skills"], json!({})),
        put(&owner, "skills:agent-only", &[], json!({"agent": "w-only-decoy"})),
        put(
            &owner,
            "skills:malformed-enabled",
            &["skills"],
            json!({"enabled": "alpha"}),
        ),
        put(
            &owner,
            "skills:malformed-disabled",
            &["skills"],
            json!({"disabled": null}),
        ),
        put(
            &owner,
            "skills:malformed-agent",
            &["skills"],
            json!({"agent": 42, "disabled": ["alpha"]}),
        ),
        put(
            &owner,
            "skills:",
            &["skills"],
            json!({"agent": "w-empty-id", "disabled": ["alpha"]}),
        ),
        put(&owner, "skills:array-body", &["skills"], json!(["alpha"])),
    ];

    // Genuine legacy `skills:<agent>` selection nodes (tagged `["skills"]` or untagged `[]`).
    put(
        &owner,
        "skills:legacy-tagged",
        &["skills"],
        json!({"agent": "legacy-tagged", "enabled": null, "disabled": ["beta"]}),
    );
    put(
        &owner,
        "skills:legacy-untagged",
        &[],
        json!({"enabled": ["alpha"], "disabled": []}),
    );
    put(
        &owner,
        "skills:legacy-empty-sel",
        &["skills"],
        json!({"disabled": []}),
    );
    put(
        &owner,
        "skills:legacy-allowlist",
        &[],
        json!({"agent": "legacy-allowlist", "enabled": ["alpha"]}),
    );

    migrate_legacy_agent_skills(
        &store,
        |_| {
            Ok(vec![LegacyAgentSkills {
                agent: "legacy-allowlist".into(),
                state: SkillsState {
                    loaded_count: 2,
                    invocable: vec!["alpha".into(), "beta".into()],
                    available: ["alpha", "beta"]
                        .into_iter()
                        .map(|name| SkillEntry {
                            name: name.into(),
                            description: format!("{name} desc"),
                            source: "inline".into(),
                            path: None,
                            enabled: true,
                            model_invocable: true,
                            user_invocable: false,
                        })
                        .collect(),
                    ..Default::default()
                },
            }])
        },
        |_, _| Ok(()),
    )
    .unwrap();

    // Every non-legacy node must survive with identical version, tags, body, and owner.
    for before in &preserved {
        let after = store
            .node_get(&before.id)
            .unwrap()
            .unwrap_or_else(|| panic!("node '{}' was unexpectedly deleted", before.id));
        assert_eq!(after.version, before.version, "version changed for {}", before.id);
        assert_eq!(after.tags, before.tags, "tags changed for {}", before.id);
        assert_eq!(after.body, before.body, "body changed for {}", before.id);
        assert_eq!(after.owner, before.owner, "owner changed for {}", before.id);
    }

    // Genuine legacy nodes migrated and deleted.
    for id in [
        "skills:legacy-tagged",
        "skills:legacy-untagged",
        "skills:legacy-empty-sel",
        "skills:legacy-allowlist",
    ] {
        assert!(store.node_get(id).unwrap().is_none(), "legacy node {id} should be deleted");
    }
    assert_eq!(
        store.table_get::<AgentSkill>("legacy-tagged/beta").unwrap().unwrap().override_state.as_deref(),
        Some("disabled")
    );
    assert_eq!(
        store.table_get::<AgentSkill>("legacy-untagged/alpha").unwrap().unwrap().override_state.as_deref(),
        Some("enabled")
    );
    assert_eq!(
        store.table_get::<AgentSkill>("legacy-allowlist/alpha").unwrap().unwrap().override_state.as_deref(),
        Some("enabled")
    );
    assert_eq!(
        store.table_get::<AgentSkill>("legacy-allowlist/beta").unwrap().unwrap().override_state.as_deref(),
        Some("disabled")
    );

    // No decoy or malformed node leaked into `agent_skills`.
    let mut migrated_ids: Vec<String> =
        store.table_list::<AgentSkill>().unwrap().into_iter().map(|r| r.id).collect();
    migrated_ids.sort();
    assert_eq!(
        migrated_ids,
        vec![
            "legacy-allowlist/alpha",
            "legacy-allowlist/beta",
            "legacy-tagged/beta",
            "legacy-untagged/alpha",
        ]
    );

    // Re-running startup `ensure_skill_tables` is a strict no-op (idempotent).
    let seq_after_first = store.events_since(0, Some(1000)).unwrap().last().map_or(0, |e| e.seq);
    ensure_skill_tables(&store).unwrap();
    assert!(
        store.events_since(seq_after_first, Some(100)).unwrap().is_empty(),
        "second migration pass must not emit writes or deletions"
    );
}

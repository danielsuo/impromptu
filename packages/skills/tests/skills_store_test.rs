//! Store-backed behavioral tests for `impromptu_skills` (`feature = "store"`).

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
#[path = "../../../packages/turn/tests/common/mod.rs"]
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
use impromptu_core::state::{Caller, NodePutReq, TableQuery};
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

#[derive(Clone, Default)]
struct SkillToolPolicy;

impl SkillToolPolicy {
    fn active_patterns(app: &State) -> Option<Vec<String>> {
        let sk: SkillsState = app
            .plugin_state
            .get(SkillsState::KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())?;
        (sk.enforce_allowed && !sk.allowed_patterns.is_empty()).then_some(sk.allowed_patterns)
    }

    fn filter_tool_names(&self, app: &State) -> Option<Vec<String>> {
        let pats = Self::active_patterns(app)?;
        Some(
            app.tool_specs
                .iter()
                .filter_map(|t| t["name"].as_str())
                .filter(|n| {
                    *n == "return_output" || impromptu_core::tool::allows_tool_patterns(&pats, n)
                })
                .map(str::to_string)
                .collect(),
        )
    }

    fn check_call(&self, app: &State, tc: &impromptu_turn::ToolCall) -> Result<(), String> {
        if tc.name == "return_output" {
            return Ok(());
        }
        if let Some(pats) = Self::active_patterns(app) {
            if !impromptu_core::tool::allows_tool_patterns(&pats, &tc.name) {
                return Err(format!("tool '{}' blocked by {pats:?}", tc.name));
            }
        }
        Ok(())
    }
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
    store.seed_owner("human:owner").unwrap();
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
    let cat_root = cat.clone();
    let read_file_tool = <Func as impromptu_core::tool::FuncToolExt>::tool(
        json!({
            "name": "read_file",
            "description": "Read a file inside the test skill root",
            "parameters": {
                "type": "object",
                "properties": { "file_path": { "type": "string" } },
                "required": ["file_path"]
            }
        }),
        move |inp| {
            let root = cat_root.clone();
            async move {
                use impromptu_core::tool::{LexicalPathGuard, PathGuard};
                let raw = inp.event.payload["file_path"]
                    .as_str()
                    .ok_or_else(|| "missing file_path".to_string())?
                    .to_string();
                let canon_root = std::fs::canonicalize(&root).map_err(|e| e.to_string())?;
                let cand = if Path::new(&raw).is_absolute() {
                    PathBuf::from(&raw)
                } else {
                    canon_root.join(&raw)
                };
                let canon = std::fs::canonicalize(&cand).map_err(|e| e.to_string())?;
                LexicalPathGuard.check_jailed_credential_path(&raw, &canon, Some(&canon_root))?;
                let body = std::fs::read_to_string(&canon).map_err(|e| e.to_string())?;
                Ok(Output::text(body))
            }
        },
    );
    ctx.tool(impromptu_core::tool::FuncToolExt::with_door(
        read_file_tool,
        impromptu_core::tool::DoorClass::Read,
    ));
    let grep_stub = <Func as impromptu_core::tool::FuncToolExt>::tool(
        json!({
            "name": "grep",
            "description": "Stub grep tool for skill allowlist filtering",
            "parameters": { "type": "object", "properties": {} }
        }),
        |_| async move { Ok(Output::text("")) },
    );
    ctx.tool(impromptu_core::tool::FuncToolExt::with_door(
        grep_stub,
        impromptu_core::tool::DoorClass::Read,
    ));
    let policy = SkillToolPolicy;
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

    // Even when a Store `decision` node exists, `packages/knowledge` is the sole Store reader
    // and `packages/skills` never mirrors Store `decision` nodes into `skills.decisions`.
    store
        .node_put(
            &Caller::new("owner"),
            NodePutReq {
                id: Some("dec-store-guard".into()),
                tags: vec!["decision".into()],
                body: json!({
                    "title": "Store Path Guard",
                    "description": "Owned by packages/knowledge.",
                    "body": "Always run store tests before modifying state/store/.",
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
        impromptu_skills::plugin::run_plugin_io_with_host(
            plugin_read,
            plugin_write,
            Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
        )
        .await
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
                body: "Always run store tests before modifying state/store/.".into(),
                roles: vec!["worker".into()],
                paths: vec!["state/store/**".into()],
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
                payload: json!({"user_input": "check state/store/src/lib.rs"}),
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

    // With role=worker, path=state/store/src/lib.rs, and task-4658, all 3 gates match.
    let t1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "check state/store/src/lib.rs", "task_id": "task-4658"}),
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
    use impromptu_skills::plugin::run_plugin_io_with_store_timeout_and_host;
    use impromptu_skills::{
        DynamicSkillPaths, EVENT_APP_START, EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_TURN_START,
    };
    use impromptu_core::state::{
        CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    };
    use impromptu_store::{
        build_store_registry, resolve_shared_store_socket_path, MemoryBackend, OpenedStore,
        StoreOpenParams, StoreServerOpener,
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
        let inner_mem = Arc::new(MemoryBackend::new());
        impromptu_store::seed_store_owner(inner_mem.as_ref(), "human:owner").unwrap();
        let opener = Arc::new(DelayedStoreOpener {
            backend: Arc::new(DelayedReadBackend {
                inner: inner_mem,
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
            run_plugin_io_with_store_timeout_and_host(
                plugin_read,
                plugin_write,
                Duration::from_millis(800),
                Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
            )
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
            run_plugin_io_with_store_timeout_and_host(
                plugin_read,
                plugin_write,
                Duration::from_millis(300),
                Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
            )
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
    store.seed_owner("human:owner").unwrap();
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

fn skill_versions(store: &impromptu_store::Store) -> BTreeMap<String, u64> {
    store
        .table_query_versioned::<impromptu_skills::store::Skill>(TableQuery::new())
        .unwrap()
        .into_iter()
        .map(|row| (row.name.clone(), row.version))
        .collect()
}

fn head_event_seq(store: &impromptu_store::Store) -> u64 {
    store
        .events_since(0, Some(10_000))
        .unwrap()
        .last()
        .map_or(0, |e| e.seq)
}

#[test]
fn interleaved_agent_sync_and_sync_plugin_skills_converge_without_version_churn() {
    use impromptu_skills::{
        sync_plugin_skills, PluginSkillBundle, Skill as ParsedSkill,
    };

    let tmp = tempfile::tempdir().unwrap();
    let plug_root = tmp.path().join("plug_alpha/skills");
    let long_desc = "Plugin skill with a long multi-word description that exceeds the one hundred and sixty character prompt compaction limit so raw frontmatter text differs from compacted SkillEntry descriptions across sync passes.";
    assert!(long_desc.chars().count() > 160);
    let long_md = wsk(
        &plug_root,
        "bridge",
        &format!("---\nname: bridge\ndescription: >-\n  {long_desc}\n---\nBRIDGE_BASE_BODY\n"),
    );

    let ov_root = tmp.path().join("org_overlay/skills");
    let ov_md = wsk(
        &ov_root,
        "overlaid",
        "---\nname: overlaid\nmode: append\ndescription-append: Plus org policy.\n---\nOVERLAY_EXTRA_BODY\n",
    );
    let overlaid_base_md = wsk(
        &plug_root,
        "overlaid",
        "---\nname: overlaid\ndescription: Base overlaid skill\n---\nOVERLAID_BASE_BODY\n",
    );

    #[cfg(unix)]
    let alias_root = {
        let link = tmp.path().join("plug_alpha_link");
        std::os::unix::fs::symlink(&plug_root, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let alias_root = plug_root.clone();

    let bundles = vec![PluginSkillBundle {
        plugin_name: "alpha".into(),
        skill_paths: vec![alias_root.clone()],
        inline_skills: vec![ParsedSkill {
            name: "alpha-inline".into(),
            description: long_desc.into(),
            body: Some("  INLINE_PLUGIN_BODY  \n".into()),
            ..Default::default()
        }],
    }];

    // Build an agent SkillsState matching `handlers.rs` output: compacted descriptions,
    // directory `source` (`via`), symlink/real paths, overlay_paths, and inline `source = "inline"`.
    let make_agent_state = |reload_gen: u64| -> SkillsState {
        let mut overlay_paths = BTreeMap::new();
        overlay_paths.insert("overlaid".into(), vec![ov_md.display().to_string()]);
        let compacted_long = format!("{}...", long_desc[..157].trim_end());
        SkillsState {
            loaded_count: 3,
            invocable: vec!["alpha-inline".into(), "bridge".into(), "overlaid".into()],
            available: vec![
                SkillEntry {
                    name: "bridge".into(),
                    description: compacted_long.clone(),
                    source: plug_root.display().to_string(),
                    path: Some(long_md.display().to_string()),
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                },
                SkillEntry {
                    name: "overlaid".into(),
                    description: "Base overlaid skill Plus org policy.".into(),
                    source: "plugin:alpha".into(),
                    path: Some(overlaid_base_md.display().to_string()),
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                },
                SkillEntry {
                    name: "alpha-inline".into(),
                    description: compacted_long,
                    source: "inline".into(),
                    path: None,
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                },
            ],
            overlay_paths,
            reload_generation: reload_gen,
            ..Default::default()
        }
    };

    // Order A: sync_plugin_skills -> agent-sync -> repeated interleaved rounds.
    let store_a = impromptu_store::in_memory_store();
    store_a.seed_owner("human:owner").unwrap();
    let human = Caller::new("human:owner");
    let worker = Caller::new("agent:worker-1");
    ensure_skill_tables(&store_a).unwrap();

    sync_plugin_skills(&store_a, &human, &bundles).unwrap();
    sync_skills_state_to_store(&store_a, &worker, "worker-1", Some("worker"), &make_agent_state(1))
        .unwrap();
    let v_converged_a = skill_versions(&store_a);
    let seq_converged_a = head_event_seq(&store_a);

    for round in 0..4 {
        sync_plugin_skills(&store_a, &human, &bundles).unwrap();
        sync_skills_state_to_store(
            &store_a,
            &worker,
            "worker-1",
            Some("worker"),
            &make_agent_state(if round % 2 == 0 { 1 } else { 2 }),
        )
        .unwrap();
        assert_eq!(
            skill_versions(&store_a),
            v_converged_a,
            "Order A round {round}: Skill row versions must stop advancing after convergence"
        );
        assert!(
            store_a.events_since(seq_converged_a, Some(100)).unwrap().is_empty(),
            "Order A round {round}: zero non-silent events may be emitted after convergence"
        );
    }

    // Overlay content and inline plugin ownership must survive convergence intact.
    let ov_row = store_a
        .table_get::<impromptu_skills::store::Skill>("overlaid")
        .unwrap()
        .unwrap();
    let ov_content = ov_row.content.expect("overlaid content");
    assert!(ov_content.contains("OVERLAID_BASE_BODY"));
    assert!(ov_content.contains("OVERLAY_EXTRA_BODY"));
    let inline_row = store_a
        .table_get::<impromptu_skills::store::Skill>("alpha-inline")
        .unwrap()
        .unwrap();
    assert_eq!(inline_row.source, "plugin:alpha");
    assert_eq!(inline_row.content.as_deref(), Some("INLINE_PLUGIN_BODY"));

    // Order B: agent-sync -> sync_plugin_skills -> repeated interleaved rounds.
    let store_b = impromptu_store::in_memory_store();
    store_b.seed_owner("human:owner").unwrap();
    ensure_skill_tables(&store_b).unwrap();

    sync_skills_state_to_store(&store_b, &worker, "worker-1", Some("worker"), &make_agent_state(1))
        .unwrap();
    sync_plugin_skills(&store_b, &human, &bundles).unwrap();
    let v_converged_b = skill_versions(&store_b);
    let seq_converged_b = head_event_seq(&store_b);

    for round in 0..4 {
        sync_skills_state_to_store(
            &store_b,
            &worker,
            "worker-1",
            Some("worker"),
            &make_agent_state(2),
        )
        .unwrap();
        sync_plugin_skills(&store_b, &human, &bundles).unwrap();
        assert_eq!(
            skill_versions(&store_b),
            v_converged_b,
            "Order B round {round}: Skill row versions must stop advancing after convergence"
        );
        assert!(
            store_b.events_since(seq_converged_b, Some(100)).unwrap().is_empty(),
            "Order B round {round}: zero non-silent events may be emitted after convergence"
        );
    }
    let inline_b = store_b
        .table_get::<impromptu_skills::store::Skill>("alpha-inline")
        .unwrap()
        .unwrap();
    assert_eq!(inline_b.source, "plugin:alpha");
    assert_eq!(inline_b.content.as_deref(), Some("INLINE_PLUGIN_BODY"));
}

#[test]
fn multi_workspace_duplicate_names_and_content_size_boundaries_do_not_flip_flop() {
    use impromptu_skills::{
        sync_plugin_skills, PluginSkillBundle, Skill as ParsedSkill,
    };

    let tmp = tempfile::tempdir().unwrap();
    let store = impromptu_store::in_memory_store();
    let human = Caller::new("human:owner");
    let worker_a = Caller::new("agent:worker-a");
    let worker_b = Caller::new("agent:worker-b");
    ensure_skill_tables(&store).unwrap();

    // 1. Two agents in different workspaces with the same skill name must not flip-flop path/content.
    let ws_a = tmp.path().join("ws_a/skills");
    let ws_b = tmp.path().join("ws_b/skills");
    let ws_a_md = wsk(
        &ws_a,
        "shared-ws",
        "---\nname: shared-ws\ndescription: Shared workspace skill\n---\nWS_A_BODY\n",
    );
    let ws_b_md = wsk(
        &ws_b,
        "shared-ws",
        "---\nname: shared-ws\ndescription: Shared workspace skill\n---\nWS_B_BODY\n",
    );
    let state_for = |root: &Path, md: &Path, gen: u64| SkillsState {
        loaded_count: 1,
        invocable: vec!["shared-ws".into()],
        available: vec![SkillEntry {
            name: "shared-ws".into(),
            description: "Shared workspace skill".into(),
            source: root.display().to_string(),
            path: Some(md.display().to_string()),
            enabled: true,
            model_invocable: true,
            user_invocable: true,
        }],
        reload_generation: gen,
        ..Default::default()
    };

    sync_skills_state_to_store(&store, &worker_a, "worker-a", Some("worker"), &state_for(&ws_a, &ws_a_md, 1))
        .unwrap();
    let v_ws = skill_versions(&store)["shared-ws"];
    for round in 0..4 {
        sync_skills_state_to_store(
            &store,
            &worker_b,
            "worker-b",
            Some("worker"),
            &state_for(&ws_b, &ws_b_md, 2),
        )
        .unwrap();
        sync_skills_state_to_store(
            &store,
            &worker_a,
            "worker-a",
            Some("worker"),
            &state_for(&ws_a, &ws_a_md, 2),
        )
        .unwrap();
        assert_eq!(
            skill_versions(&store)["shared-ws"],
            v_ws,
            "multi-workspace round {round} must not flip-flop shared-ws version"
        );
    }
    assert!(store.table_get::<AgentSkill>("worker-a/shared-ws").unwrap().is_some());
    assert!(store.table_get::<AgentSkill>("worker-b/shared-ws").unwrap().is_some());

    // Once workspace A is cleaned up, workspace B heals the dead path once and stops.
    std::fs::remove_dir_all(tmp.path().join("ws_a")).unwrap();
    sync_skills_state_to_store(&store, &worker_b, "worker-b", Some("worker"), &state_for(&ws_b, &ws_b_md, 2))
        .unwrap();
    let healed = store
        .table_get_versioned::<impromptu_skills::store::Skill>("shared-ws")
        .unwrap()
        .unwrap();
    assert_eq!(healed.version, v_ws + 1);
    assert_eq!(
        healed.record.path,
        std::fs::canonicalize(&ws_b_md).unwrap().display().to_string()
    );
    sync_skills_state_to_store(&store, &worker_b, "worker-b", Some("worker"), &state_for(&ws_b, &ws_b_md, 2))
        .unwrap();
    assert_eq!(skill_versions(&store)["shared-ws"], healed.version);

    // 2. Duplicate skill name across two active plugins + 64 KiB UTF-8 & whitespace boundaries.
    let dup_a = tmp.path().join("plug_dup_a/skills");
    let dup_b = tmp.path().join("plug_dup_b/skills");
    wsk(&dup_a, "dup-name", "---\nname: dup-name\ndescription: Dup A\n---\nDUP_A\n");
    wsk(&dup_b, "dup-name", "---\nname: dup-name\ndescription: Dup B\n---\nDUP_B\n");

    let boundary_root = tmp.path().join("plug_bounds/skills");
    // Leading/trailing whitespace skill.
    let ws_pad_md = wsk(
        &boundary_root,
        "ws-padded",
        "\n\n---\nname: ws-padded\ndescription: \"  Padded   desc  \"\n---\n  BODY_WITH_SPACES  \n\n",
    );
    // File initially small, then grown > 64 KiB with multi-byte UTF-8 around the 64 KiB mark.
    let big_md = wsk(
        &boundary_root,
        "huge-utf8",
        "---\nname: huge-utf8\ndescription: Huge UTF-8 skill\n---\nSMALL_V1\n",
    );
    // Base ~65,500 bytes + 4-byte emoji overlay crossing MAX_STORED_SKILL_CONTENT_BYTES (65,536).
    let near_limit_header = "---\nname: near-limit\ndescription: Near limit skill\n---\n";
    let pad_len = (64 * 1024 - 12) - near_limit_header.len();
    let near_limit_md = wsk(
        &boundary_root,
        "near-limit",
        &format!("{near_limit_header}{}  \n", "a".repeat(pad_len)),
    );
    let near_ov_dir = tmp.path().join("near_ov/skills");
    let near_ov_md = wsk(
        &near_ov_dir,
        "near-limit",
        "---\nname: near-limit\nmode: append\n---\n🦀🦀🦀🦀🦀🦀\n",
    );

    let huge_inline_body = format!("{}{}", "b".repeat(64 * 1024 - 2), "🦀🦀");
    let bundles = vec![
        PluginSkillBundle {
            plugin_name: "dup_a".into(),
            skill_paths: vec![dup_a.clone()],
            inline_skills: vec![],
        },
        PluginSkillBundle {
            plugin_name: "dup_b".into(),
            skill_paths: vec![dup_b.clone()],
            inline_skills: vec![],
        },
        PluginSkillBundle {
            plugin_name: "bounds".into(),
            skill_paths: vec![boundary_root.clone()],
            inline_skills: vec![ParsedSkill {
                name: "huge-inline".into(),
                description: "Huge inline UTF-8".into(),
                body: Some(format!("  {huge_inline_body}  ")),
                ..Default::default()
            }],
        },
    ];

    let make_bounds_agent_state = || {
        let mut overlay_paths = BTreeMap::new();
        overlay_paths.insert("near-limit".into(), vec![near_ov_md.display().to_string()]);
        SkillsState {
            loaded_count: 4,
            available: vec![
                SkillEntry {
                    name: "ws-padded".into(),
                    description: "Padded desc".into(),
                    source: boundary_root.display().to_string(),
                    path: Some(ws_pad_md.display().to_string()),
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                },
                SkillEntry {
                    name: "huge-utf8".into(),
                    description: "Huge UTF-8 skill".into(),
                    source: boundary_root.display().to_string(),
                    path: Some(big_md.display().to_string()),
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                },
                SkillEntry {
                    name: "near-limit".into(),
                    description: "Near limit skill".into(),
                    source: boundary_root.display().to_string(),
                    path: Some(near_limit_md.display().to_string()),
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                },
                SkillEntry {
                    name: "huge-inline".into(),
                    description: "Huge inline UTF-8".into(),
                    source: "inline".into(),
                    path: None,
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                },
            ],
            overlay_paths,
            reload_generation: 2,
            ..Default::default()
        }
    };

    store.seed_owner("human:owner").unwrap();
    sync_plugin_skills(&store, &human, &bundles).unwrap();
    sync_skills_state_to_store(&store, &worker_a, "worker-a", Some("worker"), &make_bounds_agent_state())
        .unwrap();

    // Grow `huge-utf8` past 64 KiB (with multi-byte UTF-8) and verify both writers converge on None.
    std::fs::write(
        &big_md,
        format!(
            "---\nname: huge-utf8\ndescription: Huge UTF-8 skill\n---\n{}{}\n",
            "x".repeat(64 * 1024 - 10),
            "🦀".repeat(20)
        ),
    )
    .unwrap();
    sync_skills_state_to_store(&store, &worker_a, "worker-a", Some("worker"), &make_bounds_agent_state())
        .unwrap();
    sync_plugin_skills(&store, &human, &bundles).unwrap();

    let huge_row = store
        .table_get::<impromptu_skills::store::Skill>("huge-utf8")
        .unwrap()
        .unwrap();
    assert!(
        huge_row.content.is_none(),
        "oversized file must clear stale cached content rather than flip-flopping"
    );
    let inline_huge_row = store
        .table_get::<impromptu_skills::store::Skill>("huge-inline")
        .unwrap()
        .unwrap();
    let inline_len = inline_huge_row.content.as_deref().unwrap().len();
    assert!(inline_len <= 64 * 1024, "inline content must respect 64 KiB cap: {inline_len}");

    let v_after = skill_versions(&store);
    let seq_after = head_event_seq(&store);
    for round in 0..4 {
        sync_plugin_skills(&store, &human, &bundles).unwrap();
        sync_skills_state_to_store(
            &store,
            &worker_a,
            "worker-a",
            Some("worker"),
            &make_bounds_agent_state(),
        )
        .unwrap();
        assert_eq!(
            skill_versions(&store),
            v_after,
            "boundary round {round}: versions must remain constant"
        );
        assert!(
            store.events_since(seq_after, Some(100)).unwrap().is_empty(),
            "boundary round {round}: read-only catalog rebuild must emit 0 events"
        );
    }
}

#[test]
fn real_edits_plugin_disable_prune_and_ui_config_ownership_preserved() {
    use impromptu_skills::{
        sync_plugin_skills, PluginSkillBundle, RoleSkill, Skill as ParsedSkill,
    };

    let tmp = tempfile::tempdir().unwrap();
    let store = impromptu_store::in_memory_store();
    let human = Caller::new("human:owner");
    let worker = Caller::new("agent:worker-1");
    ensure_skill_tables(&store).unwrap();

    // Seed a config skill path and a UI skill path, including a UI skill colliding by name with a plugin skill.
    let cfg_dir = tmp.path().join("cfg_skills");
    let ui_dir = tmp.path().join("ui_skills");
    let plug_dir = tmp.path().join("plug_skills");
    wsk(&cfg_dir, "cfg-owned", "---\nname: cfg-owned\ndescription: Config owned\n---\nCFG_BODY\n");
    wsk(&ui_dir, "ui-owned", "---\nname: ui-owned\ndescription: UI owned\n---\nUI_BODY\n");
    wsk(&plug_dir, "ui-owned", "---\nname: ui-owned\ndescription: Plugin colliding\n---\nPLUG_COLLIDE\n");
    let plug_md = wsk(
        &plug_dir,
        "plug-live",
        "---\nname: plug-live\ndescription: Plugin v1\n---\nPLUG_V1\n",
    );

    let cfg_file = tmp.path().join("cfg.toml");
    std::fs::write(&cfg_file, format!("[skills]\npaths = [\"{}\"]\n", cfg_dir.display())).unwrap();
    store.seed_owner("human:owner").unwrap();
    seed_skill_paths_from_config(&store, &human, Some(&cfg_file)).unwrap();
    let (ui_canon, ui_loaded) =
        validate_and_discover_skill_path(ui_dir.to_str().unwrap(), Some(&cfg_file)).unwrap();
    add_skill_path(&store, &human, &ui_canon, &ui_loaded, "ui").unwrap();

    let mut bundles = vec![PluginSkillBundle {
        plugin_name: "p1".into(),
        skill_paths: vec![plug_dir.clone()],
        inline_skills: vec![ParsedSkill {
            name: "p1-inline".into(),
            description: "Inline v1".into(),
            body: Some("INLINE_V1".into()),
            ..Default::default()
        }],
    }];

    sync_plugin_skills(&store, &human, &bundles).unwrap();

    // UI-owned and config-owned skills must NOT be hijacked by the colliding plugin skill.
    let ui_row = store
        .table_get::<impromptu_skills::store::Skill>("ui-owned")
        .unwrap()
        .unwrap();
    assert_eq!(ui_row.description, "UI owned");
    assert!(ui_row.content.as_deref().unwrap().contains("UI_BODY"));

    // Interleave agent-sync so role_skills & agent_skills attach cleanly.
    let agent_state = |desc: &str, mi: bool, ui_flag: bool, inline_desc: &str| SkillsState {
        loaded_count: 2,
        available: vec![
            SkillEntry {
                name: "plug-live".into(),
                description: desc.into(),
                source: plug_dir.display().to_string(),
                path: Some(plug_md.display().to_string()),
                enabled: true,
                model_invocable: mi,
                user_invocable: ui_flag,
            },
            SkillEntry {
                name: "p1-inline".into(),
                description: inline_desc.into(),
                source: "inline".into(),
                path: None,
                enabled: true,
                model_invocable: true,
                user_invocable: true,
            },
        ],
        reload_generation: 2,
        ..Default::default()
    };
    sync_skills_state_to_store(
        &store,
        &worker,
        "worker-1",
        Some("worker"),
        &agent_state("Plugin v1", true, true, "Inline v1"),
    )
    .unwrap();
    assert!(store.table_get::<RoleSkill>("worker/plug-live").unwrap().is_some());
    assert!(store.table_get::<AgentSkill>("worker-1/plug-live").unwrap().is_some());

    // Genuine edit to SKILL.md content, description, and invocable flags commits ONCE and stops.
    let v_before_edit = skill_versions(&store)["plug-live"];
    std::fs::write(
        &plug_md,
        "---\nname: plug-live\ndescription: Plugin v2\ndisable-model-invocation: true\nuser-invoked: true\n---\nPLUG_V2\n",
    )
    .unwrap();
    sync_plugin_skills(&store, &human, &bundles).unwrap();
    let v_after_edit = skill_versions(&store)["plug-live"];
    assert_eq!(v_after_edit, v_before_edit + 1);
    let edited = store
        .table_get::<impromptu_skills::store::Skill>("plug-live")
        .unwrap()
        .unwrap();
    assert_eq!(edited.description, "Plugin v2");
    assert!(!edited.model_invocable);
    assert!(edited.user_invocable);
    assert!(edited.content.as_deref().unwrap().contains("PLUG_V2"));

    sync_skills_state_to_store(
        &store,
        &worker,
        "worker-1",
        Some("worker"),
        &agent_state("Plugin v2", false, true, "Inline v1"),
    )
    .unwrap();
    sync_plugin_skills(&store, &human, &bundles).unwrap();
    assert_eq!(skill_versions(&store)["plug-live"], v_after_edit);

    // Genuine edit to inline plugin skill commits ONCE and stops.
    let v_inline_before = skill_versions(&store)["p1-inline"];
    bundles[0].inline_skills[0].description = "Inline v2".into();
    bundles[0].inline_skills[0].body = Some("INLINE_V2".into());
    sync_plugin_skills(&store, &human, &bundles).unwrap();
    let v_inline_after = skill_versions(&store)["p1-inline"];
    assert_eq!(v_inline_after, v_inline_before + 1);
    sync_skills_state_to_store(
        &store,
        &worker,
        "worker-1",
        Some("worker"),
        &agent_state("Plugin v2", false, true, "Inline v2"),
    )
    .unwrap();
    sync_plugin_skills(&store, &human, &bundles).unwrap();
    assert_eq!(skill_versions(&store)["p1-inline"], v_inline_after);

    // Disabling the plugin prunes both path-discovered and inline plugin skills, leaving ui/config intact.
    sync_plugin_skills(&store, &human, &[]).unwrap();
    assert!(store.table_get::<impromptu_skills::store::Skill>("plug-live").unwrap().is_none());
    assert!(store.table_get::<impromptu_skills::store::Skill>("p1-inline").unwrap().is_none());
    assert!(store.table_get::<impromptu_skills::store::Skill>("ui-owned").unwrap().is_some());
    assert!(store.table_get::<impromptu_skills::store::Skill>("cfg-owned").unwrap().is_some());
    let remaining_paths = list_skill_paths(&store).unwrap();
    assert!(remaining_paths.iter().any(|p| p.source == "ui"));
    assert!(remaining_paths.iter().any(|p| p.source == "config"));
    assert!(!remaining_paths.iter().any(|p| p.source == "plugin:p1"));
}

mod m1_3j_store_isolation {
    use super::*;
    use impromptu_skills::{
        read_role_skill_bindings, set_role_skill_enabled, DynamicSkillPaths, RoleSkill,
        RoleSkillBindings, SkillPath, SkillSelection, SKILLS_TABLE_NAMES,
    };
    use impromptu_core::state::{
        ColSpec, ColType, CommitError, CommitOp, CommitResult, Handle, Precondition, SqlVal,
        StoreBackend, StoreRead, StoreReadResult, StoreRecord, StoreSubscription, TableSchema,
        TableSpec, DEFAULT_HUMAN_PRINCIPAL, STORE_PRINCIPAL,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{MemoryBackend, Store};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn store_members_spec() -> TableSpec {
        TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        }
    }

    fn seed_member(store: &Store, principal: &str, role: &str, status: &str) {
        store.ensure_table_spec(&store_members_spec()).unwrap();
        let values = [("principal", principal), ("role", role), ("status", status)]
            .into_iter()
            .map(|(k, v)| (k.into(), SqlVal::Text(v.into())))
            .collect();
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values,
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn op_actor(op: &CommitOp) -> &str {
        match op {
            CommitOp::PutNode { owner, .. } => owner,
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => actor,
        }
    }

    #[derive(Default)]
    struct SpyStats {
        ensures: AtomicUsize,
        commits: AtomicUsize,
        meta_reads: AtomicUsize,
        member_reads: AtomicUsize,
        skill_reads: AtomicUsize,
        actors: Mutex<Vec<String>>,
        meta_err: Mutex<Option<String>>,
        member_err: Mutex<Option<String>>,
    }

    impl SpyStats {
        fn reset(&self) {
            self.ensures.store(0, Ordering::SeqCst);
            self.commits.store(0, Ordering::SeqCst);
            self.meta_reads.store(0, Ordering::SeqCst);
            self.member_reads.store(0, Ordering::SeqCst);
            self.skill_reads.store(0, Ordering::SeqCst);
            self.actors.lock().unwrap().clear();
        }
    }

    struct SpyBackend {
        inner: Arc<MemoryBackend>,
        stats: Arc<SpyStats>,
        remote_rpc: bool,
    }

    impl SpyBackend {
        fn record_ops(&self, caller: Option<&str>, ops: &[CommitOp]) {
            self.stats.commits.fetch_add(1, Ordering::SeqCst);
            let mut g = self.stats.actors.lock().unwrap();
            if let Some(c) = caller {
                g.push(c.to_string());
            }
            for op in ops {
                g.push(op_actor(op).to_string());
            }
        }

        fn note_read(&self, req: &StoreRead) {
            match req {
                StoreRead::Node { id } if id == STORE_META_NODE_ID => {
                    self.stats.meta_reads.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::Node { id } if id.starts_with("channel:") => {
                    self.stats.skill_reads.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::TableQuery { table, .. } | StoreRead::TableGet { table, .. } => {
                    if table == "store_members" {
                        self.stats.member_reads.fetch_add(1, Ordering::SeqCst);
                    } else if SKILLS_TABLE_NAMES.contains(&table.as_str()) {
                        self.stats.skill_reads.fetch_add(1, Ordering::SeqCst);
                    }
                }
                _ => {}
            }
        }
    }

    impl StoreBackend for SpyBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.stats.ensures.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.stats.ensures.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.record_ops(None, ops);
            self.inner.commit(pre, ops)
        }
        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.record_ops(Some(caller), ops);
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }
        fn is_remote_rpc(&self) -> bool {
            self.remote_rpc
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(&req, StoreRead::Node { id } if id == STORE_META_NODE_ID) {
                if let Some(err) = self.stats.meta_err.lock().unwrap().clone() {
                    return Err(err);
                }
            }
            self.note_read(&req);
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == "store_members" {
                if let Some(err) = self.stats.member_err.lock().unwrap().clone() {
                    return Err(err);
                }
            }
            self.note_read(&req);
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn make_spy(remote_rpc: bool) -> (Store, Store, Arc<SpyStats>) {
        let inner = Arc::new(MemoryBackend::new());
        let stats = Arc::new(SpyStats::default());
        let raw = Store::from_backend_unhooked(Arc::clone(&inner) as _);
        let spy = Store::from_backend(Arc::new(SpyBackend {
            inner,
            stats: Arc::clone(&stats),
            remote_rpc,
        }));
        (spy, raw, stats)
    }

    fn sample_legacy_row() -> LegacyAgentSkills {
        LegacyAgentSkills {
            agent: "legacy-w".into(),
            state: SkillsState {
                loaded_count: 1,
                invocable: vec!["mig-sk".into()],
                available: vec![SkillEntry {
                    name: "mig-sk".into(),
                    description: "Migrated skill".into(),
                    source: "inline".into(),
                    path: None,
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                }],
                ..Default::default()
            },
        }
    }

    fn seed_legacy_node(raw: &Store) {
        raw.node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("skills:legacy-w".into()),
                tags: vec!["skills".into()],
                body: json!({"agent": "legacy-w", "disabled": ["mig-sk"]}),
                expected_version: None,
            },
        )
        .unwrap();
    }

    fn assert_no_skill_tables(store: &Store, label: &str) {
        for schema in [
            &impromptu_skills::store::Skill::SCHEMA,
            &RoleSkill::SCHEMA,
            &AgentSkill::SCHEMA,
            &SkillPath::SCHEMA,
        ] {
            let spec = TableSpec::from(schema);
            let res = store
                .try_read_table_spec(
                    &spec,
                    StoreRead::TableQuery {
                        table: schema.name.into(),
                        query: TableQuery::new().limit(1),
                    },
                )
                .unwrap();
            assert!(res.is_none(), "{label} unexpectedly created table '{}'", schema.name);
        }
    }

    #[test]
    fn m1_3j_ddl_free_reads_and_multi_user_legacy_migration() {
        // 1. DDL-free reads on absent tables, then populated tables.
        let (spy, raw, stats) = make_spy(false);
        assert_eq!(read_dynamic_skill_paths(&spy).unwrap(), DynamicSkillPaths::default());
        assert_eq!(
            read_agent_skill_selection(&spy, "w1", Some("program-manager")).unwrap(),
            SkillSelection::default()
        );
        assert_eq!(
            read_role_skill_bindings(&spy, Some("program-manager")).unwrap(),
            RoleSkillBindings::default()
        );
        assert_eq!(read_role_skill_bindings(&spy, None).unwrap(), RoleSkillBindings::default());
        assert_eq!(stats.ensures.load(Ordering::SeqCst), 0, "reads must run 0 DDL");
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0, "reads must run 0 commits");
        assert_no_skill_tables(&raw, "absent-read");

        let owner = Caller::new(DEFAULT_HUMAN_PRINCIPAL);
        ensure_skill_tables(&raw).unwrap();
        raw.table_put(
            &owner,
            &SkillPath {
                id: "/tmp/sk-on".into(),
                path: "/tmp/sk-on".into(),
                enabled: true,
                removed: false,
                source: "ui".into(),
                skills_count: 1,
                manifest_error: None,
            },
            None,
            true,
        )
        .unwrap();
        raw.table_put(
            &owner,
            &impromptu_skills::store::Skill {
                name: "pm-sk".into(),
                description: "PM skill".into(),
                source: "inline".into(),
                path: String::new(),
                content: Some("PM_BODY".into()),
                model_invocable: true,
                user_invocable: true,
            },
            None,
            true,
        )
        .unwrap();
        set_role_skill_enabled(&raw, &owner, "program_manager", "pm-sk", true).unwrap();
        set_agent_skill_override(&raw, &owner, "w1", "pm-sk", Some("disabled"), None).unwrap();
        stats.reset();
        assert_eq!(read_dynamic_skill_paths(&spy).unwrap().paths, vec!["/tmp/sk-on"]);
        assert_eq!(
            read_agent_skill_selection(&spy, "w1", Some("program_manager")).unwrap().disabled,
            vec!["pm-sk"]
        );
        let rb = read_role_skill_bindings(&spy, Some("Program-Manager")).unwrap();
        assert_eq!(rb.enabled_skills, vec!["pm-sk"]);
        assert_eq!(rb.store_skills.len(), 1);
        assert_eq!(stats.ensures.load(Ordering::SeqCst), 0, "populated reads must run 0 DDL");
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);

        // 2. Empty migration fast-path performs 0 store:meta / store_members probes.
        stats.reset();
        let mut cleared = Vec::new();
        migrate_legacy_agent_skills(
            &spy,
            |_| Ok(Vec::new()),
            |_, a| {
                cleared.push(a.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert!(cleared.is_empty());
        assert_eq!(stats.meta_reads.load(Ordering::SeqCst), 0);
        assert_eq!(stats.member_reads.load(Ordering::SeqCst), 0);
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);

        // 3. SingleUser parity (absent and empty store_members) preserves human_caller().
        for empty_members in [false, true] {
            let (spy, raw, stats) = make_spy(false);
            if empty_members {
                raw.ensure_table_spec(&store_members_spec()).unwrap();
            }
            seed_legacy_node(&raw);
            stats.reset();
            let mut cleared = Vec::new();
            migrate_legacy_agent_skills(
                &spy,
                |_| Ok(vec![sample_legacy_row()]),
                |_, a| {
                    cleared.push(a.to_string());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(cleared, vec!["legacy-w"]);
            assert!(raw.node_get("skills:legacy-w").unwrap().is_none());
            let actors = stats.actors.lock().unwrap().clone();
            assert!(!actors.is_empty());
            assert!(
                actors.iter().all(|a| a == STORE_PRINCIPAL),
                "empty_members={empty_members}: {actors:?}"
            );
        }

        // 4. MultiUser local authoritative (!is_remote_rpc()) uses Caller::store() / STORE_PRINCIPAL.
        for use_meta in [true, false] {
            let (spy, raw, stats) = make_spy(false);
            if !use_meta {
                seed_member(&raw, "human:alice", "owner", "active");
                seed_member(&raw, "human:bob", "member", "active");
            }
            seed_legacy_node(&raw);
            let head = raw.head_seq().unwrap();
            stats.reset();
            let mut cleared = Vec::new();
            migrate_legacy_agent_skills(
                &spy,
                |_| Ok(vec![sample_legacy_row()]),
                |_, a| {
                    cleared.push(a.to_string());
                    Ok(())
                },
            )
            .unwrap_or_else(|e| panic!("local MultiUser (use_meta={use_meta}) failed: {e}"));
            assert_eq!(cleared, vec!["legacy-w"]);
            assert!(raw.node_get("skills:legacy-w").unwrap().is_none());
            assert_eq!(
                raw.try_table_get::<AgentSkill>("legacy-w/mig-sk")
                    .unwrap()
                    .unwrap()
                    .override_state
                    .as_deref(),
                Some("disabled")
            );
            let actors = stats.actors.lock().unwrap().clone();
            assert!(!actors.is_empty());
            assert!(
                actors.iter().all(|a| a == STORE_PRINCIPAL),
                "use_meta={use_meta} expected only store actor, got {actors:?}"
            );
            let ev_actors: Vec<String> = raw
                .events_since(head, Some(100))
                .unwrap()
                .into_iter()
                .map(|e| e.actor)
                .collect();
            assert!(!ev_actors.is_empty());
            assert!(ev_actors.iter().all(|a| a == STORE_PRINCIPAL), "{ev_actors:?}");
        }

        // 5. MultiUser principal-bound SessionScopedBackend skips with Ok(()), 0 commits, no clear.
        {
            let (spy, raw, stats) = make_spy(false);
            seed_legacy_node(&raw);
            let auth = impromptu_store::StoreServerAuth::unarmed();
            let sess = impromptu_store::StoreSessionAuth::for_principal(auth, "agent:w1").unwrap();
            let scoped = sess.scoped_store(spy);
            assert!(!scoped.backend().is_remote_rpc());
            stats.reset();
            let mut cleared = Vec::new();
            migrate_legacy_agent_skills(
                &scoped,
                |_| Ok(vec![sample_legacy_row()]),
                |_, a| {
                    cleared.push(a.to_string());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
            assert!(cleared.is_empty());
            assert!(raw.node_get("skills:legacy-w").unwrap().is_some());
        }

        // 6. MultiUser remote RPC (is_remote_rpc()) skips with Ok(()), 0 commits, no clear_agent.
        for use_meta in [true, false] {
            let (spy, raw, stats) = make_spy(true);
            if !use_meta {
                seed_member(&raw, "human:alice", "owner", "active");
                seed_member(&raw, "human:bob", "member", "active");
            }
            seed_legacy_node(&raw);
            stats.reset();
            let mut cleared = Vec::new();
            migrate_legacy_agent_skills(
                &spy,
                |_| Ok(vec![sample_legacy_row()]),
                |_, a| {
                    cleared.push(a.to_string());
                    Ok(())
                },
            )
            .unwrap_or_else(|e| panic!("remote MultiUser (use_meta={use_meta}) must skip: {e}"));
            assert_eq!(stats.commits.load(Ordering::SeqCst), 0, "use_meta={use_meta}");
            assert!(cleared.is_empty(), "use_meta={use_meta} must not call clear_agent");
            assert!(raw.node_get("skills:legacy-w").unwrap().is_some());
        }

        // 7. Probe errors fail closed with redacted error and 0 commits (no human_caller fallback).
        let secret = "mig_secret_pw_12";
        {
            let fail_meta = false;
            let (spy, raw, stats) = make_spy(false);
            seed_legacy_node(&raw);
            let msg = format!("probe failed at postgres://u:{secret}@db.example.com/s");
            if fail_meta {
                *stats.meta_err.lock().unwrap() = Some(msg);
            } else {
                *stats.member_err.lock().unwrap() = Some(msg);
            }
            stats.reset();
            let mut cleared = Vec::new();
            let err = migrate_legacy_agent_skills(
                &spy,
                |_| Ok(vec![sample_legacy_row()]),
                |_, a| {
                    cleared.push(a.to_string());
                    Ok(())
                },
            )
            .expect_err("probe error must fail closed");
            assert!(!err.contains(secret), "leaked secret: {err}");
            assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
            assert!(cleared.is_empty());
            assert!(raw.node_get("skills:legacy-w").unwrap().is_some());
        }
    }

    #[cfg(unix)]
    mod oop_bridge {
        use super::*;
        use impromptu_core::plugin::{
            EventEnvelope, EventParams, HelloParams, HelloReply, HostContext, ShutdownParams,
            CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
            METHOD_PLUGIN_SHUTDOWN,
        };
        use impromptu_core::rpc::{RpcError, RpcPeer, RpcRegistry};
        use impromptu_core::state::TurnStoreResolver;
        use impromptu_core::{Input, Plugin};
        use impromptu_skills::plugin::run_plugin_io_with_env_and_host;
        use impromptu_skills::{
            handle_capability_event_for_input, ChannelPromptFiles, SkillsReloadParams,
            SkillsReloadResult, SkillsTurnState, EVENT_APP_START, EVENT_COMPACTION_DONE,
            EVENT_TURN_DONE, EVENT_TURN_START, METHOD_SKILLS_RELOAD,
        };
        use impromptu_store::tools::{DefaultPluginStoreHost, StoreRouter, StoreSlot};
        use impromptu_store::{
            build_store_registry, OpenedStore, RpcStoreOpener, StoreOpenParams, StoreOpener,
            StoreServerOpener, StoreTarget, STORE_SOCKET_ENV,
        };
        use impromptu_turn::plugin::EventHandleResult;
        use impromptu_turn::{current_tool_auth_context, scope_tool_auth_context, StatePatch};
        use std::time::Duration;
        use tokio::io::BufReader;
        use tokio::net::UnixListener;
        use tokio::task::JoinHandle;
        use tokio_util::sync::CancellationToken;

        struct SpawnOpts<'a> {
            home: &'a Path,
            ws: &'a Path,
            target: &'a str,
            cfg_path: Option<&'a Path>,
            plugin_cfg: Value,
            sock: Option<&'a Path>,
        }

        async fn spawn_skills(opts: SpawnOpts<'_>) -> (RpcPeer, JoinHandle<Result<(), String>>) {
            let mut env = BTreeMap::from([("HOME".into(), opts.home.to_string_lossy().into_owned())]);
            if let Some(s) = opts.sock {
                env.insert(STORE_SOCKET_ENV.into(), s.to_string_lossy().into_owned());
            }
            let (host_io, plug_io) = tokio::io::duplex(64 * 1024);
            let (host_r, host_w) = tokio::io::split(host_io);
            let (plug_r, plug_w) = tokio::io::split(plug_io);
            let task = tokio::spawn(async move {
                run_plugin_io_with_env_and_host(
                    BufReader::new(plug_r),
                    plug_w,
                    env,
                    Arc::new(DefaultPluginStoreHost),
                )
                .await
            });
            let peer = RpcPeer::spawn(BufReader::new(host_r), host_w, RpcRegistry::new());
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: CORE_PLUGIN_RPC_VERSION,
                        agent_id: "worker-1".into(),
                        config: opts.plugin_cfg,
                        host: HostContext {
                            cwd: Some(opts.ws.to_path_buf()),
                            config_path: opts.cfg_path.map(Path::to_path_buf),
                            store_target: Some(opts.target.to_string()),
                            principal: Some("worker-1".into()),
                            role: Some("worker".into()),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            (peer, task)
        }

        async fn send_ev(
            peer: &RpcPeer,
            kind: &str,
            turn: u64,
            payload: Value,
            state: Value,
            trusted: BTreeMap<String, Value>,
        ) -> Result<EventHandleResult, RpcError> {
            let env = EventEnvelope::from_parts(
                &EventParams {
                    kind: kind.into(),
                    turn,
                    payload,
                    state: Some(state),
                    state_meta: None,
                },
                trusted,
            );
            peer.call_typed(METHOD_EVENT_HANDLE, &env, Some(Duration::from_secs(5)), None)
                .await
        }

        async fn shutdown(peer: RpcPeer, task: JoinHandle<Result<(), String>>) {
            let _ = peer
                .notify(
                    METHOD_PLUGIN_SHUTDOWN,
                    serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
                )
                .await;
            peer.close();
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        }

        struct FixedOpener {
            backend: Arc<SpyBackend>,
            seen_ro: Arc<Mutex<Vec<bool>>>,
        }

        impl StoreServerOpener for FixedOpener {
            fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
                self.seen_ro.lock().unwrap().push(params.read_only);
                Ok(OpenedStore {
                    backend: self.backend.clone(),
                    backend_name: "memory".into(),
                    path: None,
                    shared_hooks: None,
                })
            }
        }

        fn spawn_spy_socket(
            sock: &Path,
        ) -> (Store, Arc<SpyStats>, Arc<Mutex<Vec<bool>>>, CancellationToken) {
            let inner = Arc::new(MemoryBackend::new());
            let stats = Arc::new(SpyStats::default());
            let raw = Store::from_backend_unhooked(Arc::clone(&inner) as _);
            let seen_ro = Arc::new(Mutex::new(Vec::new()));
            let opener = Arc::new(FixedOpener {
                backend: Arc::new(SpyBackend {
                    inner,
                    stats: Arc::clone(&stats),
                    remote_rpc: false,
                }),
                seen_ro: Arc::clone(&seen_ro),
            });
            let listener = UnixListener::bind(sock).unwrap();
            let stop = CancellationToken::new();
            let stop_srv = stop.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stop_srv.cancelled() => break,
                        acc = listener.accept() => {
                            let Ok((stream, _)) = acc else { break; };
                            let op = Arc::clone(&opener);
                            let cs = stop_srv.child_token();
                            tokio::spawn(async move {
                                let Ok(reg) = build_store_registry("store", None, op, cs.clone()) else { return; };
                                let (r, w) = tokio::io::split(stream);
                                let _ = RpcPeer::serve(BufReader::new(r), w, reg, Some(cs)).await;
                            });
                        }
                    }
                }
            });
            (raw, stats, seen_ro, stop)
        }

        #[tokio::test]
        async fn m1_3j_no_sibling_fanout_and_local_sqlite_parity() {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let ws = tmp.path().join("ws");
            let sk = tmp.path().join("sk");
            let extra_sk = tmp.path().join("extra_sk");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&ws).unwrap();
            std::fs::write(ws.join("AGENTS.md"), "SQLITE_AGENTS_CANARY\n").unwrap();
            wsk(
                &sk,
                "host-secret",
                "---\nname: host-secret\ndescription: Host secret skill\n---\nSECRET_SKILL_BODY\n",
            );
            wsk(
                &extra_sk,
                "ro-extra",
                "---\nname: ro-extra\ndescription: Extra\n---\nRO_EXTRA_BODY\n",
            );

            let opener = RpcStoreOpener::default();
            let open_db = |p: &Path| opener.open(&StoreTarget::Sqlite(p.to_path_buf())).unwrap();

            // 1. personal (primary, renamed alias) + team-a (rw) + archive (ro): 0 sibling fan-out.
            let p_db = tmp.path().join("personal.db");
            let t_db = tmp.path().join("team-a.db");
            let a_db = tmp.path().join("archive.db");
            impromptu_store::seed_store_owner_path(&p_db, "human:owner").unwrap();
            let p_st = open_db(&p_db);
            let t_st = open_db(&t_db);
            let a_st = open_db(&a_db);
            let t_head = t_st.head_seq().unwrap();
            let a_head = a_st.head_seq().unwrap();

            let cfg = tmp.path().join("multi.toml");
            std::fs::write(
                &cfg,
                format!(
                    "[[stores]]\nalias = \"personal\"\npath = \"{}\"\nprimary = true\nmode = \"rw\"\n\n\
                     [[stores]]\nalias = \"team-a\"\npath = \"{}\"\nmode = \"rw\"\n\n\
                     [[stores]]\nalias = \"archive\"\npath = \"{}\"\nmode = \"ro\"\n\n\
                     [skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                    p_db.display(),
                    t_db.display(),
                    a_db.display(),
                    sk.display(),
                ),
            )
            .unwrap();

            let p_trusted = BTreeMap::from([(
                "turn_store".to_string(),
                json!({
                    "origin_alias": "personal",
                    "origin_profile": "personal",
                    "allowed_read": ["personal", "team-a", "archive"],
                    "allowed_write": ["personal"]
                }),
            )]);
            let (peer, child) = spawn_skills(SpawnOpts {
                home: &home,
                ws: &ws,
                target: &p_db.display().to_string(),
                cfg_path: Some(&cfg),
                plugin_cfg: json!({}),
                sock: None,
            })
            .await;
            let app = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
                .await
                .unwrap()
                .patch
                .unwrap();
            assert!(app.append_system.as_deref().unwrap_or("").contains("SQLITE_AGENTS_CANARY"));
            let mut ps = app.plugin_state_patch;
            let ts = send_ev(
                &peer,
                EVENT_TURN_START,
                1,
                json!({"user_input": "use host-secret"}),
                json!({"plugin_state": ps}),
                p_trusted.clone(),
            )
            .await
            .unwrap()
            .patch
            .unwrap();
            assert!(ts.append_system.as_deref().unwrap_or("").contains("host-secret"));
            ps.extend(ts.plugin_state_patch);
            let _ = send_ev(&peer, EVENT_TURN_DONE, 1, json!({}), json!({"plugin_state": ps}), p_trusted)
                .await
                .unwrap();
            shutdown(peer, child).await;

            assert_eq!(p_st.try_table_query::<SkillPath>(TableQuery::new()).unwrap().len(), 1);
            let synced = p_st
                .try_table_get::<impromptu_skills::store::Skill>("host-secret")
                .unwrap()
                .expect("primary must sync host-secret");
            assert!(synced.content.as_deref().unwrap_or("").contains("SECRET_SKILL_BODY"));
            assert_eq!(t_st.head_seq().unwrap(), t_head, "team-a head_seq changed");
            assert_eq!(a_st.head_seq().unwrap(), a_head, "archive head_seq changed");
            assert_no_skill_tables(&t_st, "team-a");
            assert_no_skill_tables(&a_st, "archive");

            // 2. Local SQLite primary with cfg_path = None keeps sync & AGENTS.md parity.
            let nocfg_db = tmp.path().join("nocfg.db");
            let nocfg_st = open_db(&nocfg_db);
            let (peer, child) = spawn_skills(SpawnOpts {
                home: &home,
                ws: &ws,
                target: &nocfg_db.display().to_string(),
                cfg_path: None,
                plugin_cfg: json!({"paths": [sk.to_string_lossy()], "no_global_skills": true}),
                sock: None,
            })
            .await;
            let app = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
                .await
                .unwrap()
                .patch
                .unwrap();
            assert!(app.append_system.as_deref().unwrap_or("").contains("SQLITE_AGENTS_CANARY"));
            shutdown(peer, child).await;
            assert!(nocfg_st
                .try_table_get::<impromptu_skills::store::Skill>("host-secret")
                .unwrap()
                .is_some());

            // 3. Personal mode = "ro" local SQLite primary (absent tables and pre-populated).
            let ro_empty_db = tmp.path().join("ro_empty.db");
            let ro_empty_st = open_db(&ro_empty_db);
            let ro_empty_head = ro_empty_st.head_seq().unwrap();
            let ro_empty_cfg = tmp.path().join("ro_empty.toml");
            std::fs::write(
                &ro_empty_cfg,
                format!(
                    "[[stores]]\nalias = \"personal\"\npath = \"{}\"\nprimary = true\nmode = \"ro\"\n\
                     [skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                    ro_empty_db.display(),
                    sk.display(),
                ),
            )
            .unwrap();
            let (peer, child) = spawn_skills(SpawnOpts {
                home: &home,
                ws: &ws,
                target: &ro_empty_db.display().to_string(),
                cfg_path: Some(&ro_empty_cfg),
                plugin_cfg: json!({}),
                sock: None,
            })
            .await;
            let app = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
                .await
                .unwrap()
                .patch
                .unwrap();
            let mut ps = app.plugin_state_patch;
            assert_eq!(
                serde_json::from_value::<DynamicSkillPaths>(ps[DynamicSkillPaths::KEY].clone()).unwrap(),
                DynamicSkillPaths::default()
            );
            let ts = send_ev(&peer, EVENT_TURN_START, 1, json!({"user_input": "hi"}), json!({"plugin_state": ps}), BTreeMap::new())
                .await
                .unwrap()
                .patch
                .unwrap();
            ps.extend(ts.plugin_state_patch);
            let _ = send_ev(&peer, EVENT_TURN_DONE, 1, json!({}), json!({"plugin_state": ps}), BTreeMap::new())
                .await
                .unwrap();
            shutdown(peer, child).await;
            assert_eq!(ro_empty_st.head_seq().unwrap(), ro_empty_head);
            assert_no_skill_tables(&ro_empty_st, "ro-empty");

            let ro_pop_db = tmp.path().join("ro_pop.db");
            impromptu_store::seed_store_owner_path(&ro_pop_db, DEFAULT_HUMAN_PRINCIPAL).unwrap();
            let ro_pop_st = open_db(&ro_pop_db);
            let owner = Caller::new(DEFAULT_HUMAN_PRINCIPAL);
            ensure_skill_tables(&ro_pop_st).unwrap();
            ro_pop_st
                .table_put(
                    &owner,
                    &SkillPath {
                        id: extra_sk.display().to_string(),
                        path: extra_sk.display().to_string(),
                        enabled: true,
                        removed: false,
                        source: "ui".into(),
                        skills_count: 1,
                        manifest_error: None,
                    },
                    None,
                    false,
                )
                .unwrap();
            set_role_skill_enabled(&ro_pop_st, &owner, "worker", "ro-extra", true).unwrap();
            set_agent_skill_override(&ro_pop_st, &owner, "worker-1", "host-secret", Some("disabled"), None)
                .unwrap();
            let ro_pop_head = ro_pop_st.head_seq().unwrap();
            let ro_pop_cfg = tmp.path().join("ro_pop.toml");
            std::fs::write(
                &ro_pop_cfg,
                format!(
                    "[[stores]]\nalias = \"personal\"\npath = \"{}\"\nprimary = true\nmode = \"ro\"\n\
                     [skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                    ro_pop_db.display(),
                    sk.display(),
                ),
            )
            .unwrap();
            let (peer, child) = spawn_skills(SpawnOpts {
                home: &home,
                ws: &ws,
                target: &ro_pop_db.display().to_string(),
                cfg_path: Some(&ro_pop_cfg),
                plugin_cfg: json!({}),
                sock: None,
            })
            .await;
            let app = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
                .await
                .unwrap()
                .patch
                .unwrap();
            let ps = app.plugin_state_patch;
            let dp: DynamicSkillPaths =
                serde_json::from_value(ps[DynamicSkillPaths::KEY].clone()).unwrap();
            let sel: SkillSelection =
                serde_json::from_value(ps[SkillSelection::KEY].clone()).unwrap();
            let rb: RoleSkillBindings =
                serde_json::from_value(ps[RoleSkillBindings::KEY].clone()).unwrap();
            assert_eq!(dp.paths, vec![extra_sk.display().to_string()]);
            assert_eq!(sel.disabled, vec!["host-secret"]);
            assert_eq!(rb.enabled_skills, vec!["ro-extra"]);
            let _ = send_ev(&peer, EVENT_TURN_DONE, 1, json!({}), json!({"plugin_state": ps}), BTreeMap::new())
                .await
                .unwrap();
            shutdown(peer, child).await;
            assert_eq!(ro_pop_st.head_seq().unwrap(), ro_pop_head);
            assert_eq!(ro_pop_st.try_table_query::<SkillPath>(TableQuery::new()).unwrap().len(), 1);
            assert!(ro_pop_st
                .try_table_get::<impromptu_skills::store::Skill>("host-secret")
                .unwrap()
                .is_none());
        }

        #[tokio::test]
        async fn m1_3j_shared_primary_suppression_dirty_recheck_and_ro_turn_gating() {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let ws = tmp.path().join("ws");
            let sk = tmp.path().join("sk");
            let untrusted = tmp.path().join("untrusted");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&ws).unwrap();
            std::fs::write(ws.join("untrusted.md"), "UNTRUSTED_CHAN_CANARY\n").unwrap();
            wsk(&sk, "alpha", "---\nname: alpha\ndescription: Alpha\n---\nALPHA\n");
            wsk(&untrusted, "evil-sk", "---\nname: evil-sk\ndescription: Evil\n---\nEVIL\n");

            // 1. Shared-primary suppression: profile=shared, non-primary [[stores]],
            //    store:meta multi_user=true, populated store_members without store:meta.
            for case in ["cfg_shared", "non_primary", "meta_mu", "members_mu"] {
                let sock = tmp.path().join(format!("{case}.sock"));
                let (raw, stats, _ro, stop) = spawn_spy_socket(&sock);
                let sc = Caller::store();
                raw.ensure_record_table::<SkillPath>().unwrap();
                raw.ensure_record_table::<RoleSkill>().unwrap();
                raw.table_put(
                    &sc,
                    &SkillPath {
                        id: untrusted.display().to_string(),
                        path: untrusted.display().to_string(),
                        enabled: true,
                        removed: false,
                        source: "ui".into(),
                        skills_count: 1,
                        manifest_error: None,
                    },
                    None,
                    true,
                )
                .unwrap();
                raw.table_put(
                    &sc,
                    &RoleSkill {
                        id: "worker/role-bound-evil".into(),
                        role: "worker".into(),
                        skill: "role-bound-evil".into(),
                        enabled: true,
                    },
                    None,
                    true,
                )
                .unwrap();
                raw.node_put(
                    &sc,
                    NodePutReq {
                        id: Some("channel:ops".into()),
                        tags: Vec::new(),
                        body: json!({"prompt_files": ["untrusted.md"]}),
                        expected_version: None,
                    },
                )
                .unwrap();
                let p_path = tmp.path().join(format!("{case}_p.db"));
                let t_path = tmp.path().join(format!("{case}_t.db"));
                let (target, store_toml) = match case {
                    "cfg_shared" => (p_path.display().to_string(), "[store]\nprofile = \"shared\"\n".to_string()),
                    "non_primary" => (
                        t_path.display().to_string(),
                        format!(
                            "[[stores]]\nalias = \"personal\"\npath = \"{}\"\nprimary = true\n\
                             [[stores]]\nalias = \"team-a\"\npath = \"{}\"\nmode = \"rw\"\n",
                            p_path.display(),
                            t_path.display()
                        ),
                    ),
                    "meta_mu" => {
                        seed_member(&raw, "human:alice", "owner", "active");
                        seed_member(&raw, "human:bob", "owner", "active");
                        (p_path.display().to_string(), String::new())
                    }
                    "members_mu" => {
                        seed_member(&raw, "human:alice", "owner", "active");
                        seed_member(&raw, "human:bob", "member", "active");
                        (p_path.display().to_string(), String::new())
                    }
                    _ => unreachable!(),
                };
                let cfg = tmp.path().join(format!("{case}.toml"));
                std::fs::write(
                    &cfg,
                    format!(
                        "{store_toml}[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                        sk.display()
                    ),
                )
                .unwrap();
                stats.reset();
                let (peer, child) = spawn_skills(SpawnOpts {
                    home: &home,
                    ws: &ws,
                    target: &target,
                    cfg_path: Some(&cfg),
                    plugin_cfg: json!({}),
                    sock: Some(&sock),
                })
                .await;
                let app = send_ev(&peer, EVENT_APP_START, 0, json!({"channel": "ops"}), json!({}), BTreeMap::new())
                    .await
                    .unwrap()
                    .patch
                    .unwrap_or_default();
                let ts = send_ev(&peer, EVENT_TURN_START, 1, json!({"user_input": "hi"}), json!({}), BTreeMap::new())
                    .await
                    .unwrap()
                    .patch
                    .unwrap_or_default();
                let _ = send_ev(
                    &peer,
                    EVENT_TURN_DONE,
                    1,
                    json!({}),
                    json!({"plugin_state": {SkillsState::KEY: sample_legacy_row().state}}),
                    BTreeMap::new(),
                )
                .await
                .unwrap();
                shutdown(peer, child).await;
                stop.cancel();

                assert_eq!(stats.ensures.load(Ordering::SeqCst), 0, "{case} ran DDL");
                assert_eq!(stats.commits.load(Ordering::SeqCst), 0, "{case} committed");
                assert_eq!(stats.skill_reads.load(Ordering::SeqCst), 0, "{case} read skill/channel data");
                assert!(
                    !stats.actors.lock().unwrap().iter().any(|a| a == DEFAULT_HUMAN_PRINCIPAL),
                    "{case} used human:owner"
                );
                for p in [&app, &ts] {
                    assert!(!p.plugin_state_patch.contains_key(DynamicSkillPaths::KEY), "{case}");
                    assert!(!p.plugin_state_patch.contains_key(ChannelPromptFiles::KEY), "{case}");
                    assert!(!p.plugin_state_patch.contains_key(RoleSkillBindings::KEY), "{case}");
                    let s = serde_json::to_string(p).unwrap();
                    for bad in ["evil-sk", "UNTRUSTED_CHAN_CANARY", "role-bound-evil"] {
                        assert!(!s.contains(bad), "{case} leaked {bad}: {s}");
                    }
                }
            }

            // 2. mode = "ro" SQLite primary over explicit socket passes read_only = true on wire.
            {
                let sock = tmp.path().join("ro_sock.sock");
                let (_raw, stats, seen_ro, stop) = spawn_spy_socket(&sock);
                let db = tmp.path().join("ro_sock.db");
                let cfg = tmp.path().join("ro_sock.toml");
                std::fs::write(
                    &cfg,
                    format!(
                        "[[stores]]\nalias = \"personal\"\npath = \"{}\"\nprimary = true\nmode = \"ro\"\n\
                         [skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                        db.display(),
                        sk.display()
                    ),
                )
                .unwrap();
                let (peer, child) = spawn_skills(SpawnOpts {
                    home: &home,
                    ws: &ws,
                    target: &db.display().to_string(),
                    cfg_path: Some(&cfg),
                    plugin_cfg: json!({}),
                    sock: Some(&sock),
                })
                .await;
                let _ = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
                    .await
                    .unwrap();
                shutdown(peer, child).await;
                stop.cancel();
                assert_eq!(*seen_ro.lock().unwrap(), vec![true]);
                assert_eq!(stats.ensures.load(Ordering::SeqCst), 0);
                assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
            }

            // 3. Shared/non-primary turns do 0 primary store_slot reads/writes; ro personal turns
            //    skip sync_from_val; dirty sync_from_val re-checks StoreProfile (clean does not).
            {
                let sock = tmp.path().join("live.sock");
                let (raw, stats, _ro, stop) = spawn_spy_socket(&sock);
                let p_db = tmp.path().join("live_p.db");
                let t_db = tmp.path().join("live_t.db");
                let cfg = tmp.path().join("live.toml");
                std::fs::write(
                    &cfg,
                    format!(
                        "[[stores]]\nalias = \"personal\"\npath = \"{}\"\nprimary = true\nmode = \"rw\"\n\
                         [[stores]]\nalias = \"team-a\"\npath = \"{}\"\nmode = \"rw\"\n\
                         [skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                        p_db.display(),
                        t_db.display(),
                        sk.display()
                    ),
                )
                .unwrap();
                let (peer, child) = spawn_skills(SpawnOpts {
                    home: &home,
                    ws: &ws,
                    target: &p_db.display().to_string(),
                    cfg_path: Some(&cfg),
                    plugin_cfg: json!({}),
                    sock: Some(&sock),
                })
                .await;
                let p_rw = BTreeMap::from([(
                    "turn_store".to_string(),
                    json!({
                        "origin_alias": "personal",
                        "origin_profile": "personal",
                        "allowed_read": ["personal", "team-a"],
                        "allowed_write": ["personal"]
                    }),
                )]);
                let app = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
                    .await
                    .unwrap()
                    .patch
                    .unwrap();
                let mut ps = app.plugin_state_patch;
                let t1 = send_ev(&peer, EVENT_TURN_START, 1, json!({"user_input": "hi"}), json!({"plugin_state": ps}), p_rw.clone())
                    .await
                    .unwrap()
                    .patch
                    .unwrap();
                ps.extend(t1.plugin_state_patch);
                assert!(raw.try_table_get::<impromptu_skills::store::Skill>("alpha").unwrap().is_some());

                // Add beta and arm bust_cache; shared & spoofed non-primary turns touch 0 store ops.
                wsk(&sk, "beta", "---\nname: beta\ndescription: Beta\n---\nBETA\n");
                let armed: SkillsReloadResult = peer
                    .call_typed(
                        METHOD_SKILLS_RELOAD,
                        &SkillsReloadParams { bust_cache: true },
                        Some(Duration::from_secs(5)),
                        None,
                    )
                    .await
                    .unwrap();
                assert!(armed.pending_bust_cache);
                stats.reset();
                for scope in [
                    json!({"origin_alias": "team-a", "origin_profile": "shared", "allowed_read": ["team-a"], "allowed_write": ["team-a"]}),
                    json!({"origin_alias": "team-a", "origin_profile": "personal", "allowed_read": ["team-a"], "allowed_write": ["team-a"]}),
                ] {
                    let tr = BTreeMap::from([("turn_store".to_string(), scope)]);
                    for (kind, pl) in [
                        (EVENT_TURN_START, json!({"user_input": "use alpha beta"})),
                        (EVENT_COMPACTION_DONE, json!({"compaction_count": 1})),
                        (EVENT_TURN_DONE, json!({})),
                    ] {
                        let res = send_ev(&peer, kind, 2, pl, json!({"plugin_state": ps}), tr.clone())
                            .await
                            .unwrap();
                        assert_eq!(res.patch.unwrap_or_default(), StatePatch::default());
                    }
                }
                assert_eq!(stats.skill_reads.load(Ordering::SeqCst), 0);
                assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
                assert_eq!(stats.ensures.load(Ordering::SeqCst), 0);
                assert_eq!(stats.meta_reads.load(Ordering::SeqCst), 0);
                assert_eq!(stats.member_reads.load(Ordering::SeqCst), 0);

                // Personal turn with allowed_write = [] consumes bust_cache but skips sync_from_val.
                let p_no_write = BTreeMap::from([(
                    "turn_store".to_string(),
                    json!({
                        "origin_alias": "personal",
                        "origin_profile": "personal",
                        "allowed_read": ["personal"],
                        "allowed_write": []
                    }),
                )]);
                let t_ro = send_ev(&peer, EVENT_TURN_START, 3, json!({"user_input": "hi"}), json!({"plugin_state": ps}), p_no_write.clone())
                    .await
                    .unwrap()
                    .patch
                    .unwrap();
                assert!(t_ro.append_system.as_deref().unwrap_or("").contains("beta"));
                ps.extend(t_ro.plugin_state_patch);
                let _ = send_ev(&peer, EVENT_TURN_DONE, 3, json!({}), json!({"plugin_state": ps}), p_no_write)
                    .await
                    .unwrap();
                let p_mode_ro = BTreeMap::from([
                    (
                        "stores".to_string(),
                        json!({"personal": {"primary": true, "profile": "personal", "mode": "ro"}}),
                    ),
                    (
                        "turn_store".to_string(),
                        json!({
                            "origin_alias": "personal",
                            "origin_profile": "personal",
                            "allowed_read": ["personal"],
                            "allowed_write": ["personal"]
                        }),
                    ),
                ]);
                let _ = send_ev(&peer, EVENT_TURN_DONE, 4, json!({}), json!({"plugin_state": ps}), p_mode_ro)
                    .await
                    .unwrap();
                assert_eq!(stats.commits.load(Ordering::SeqCst), 0, "ro personal turns must skip sync");
                assert!(raw.try_table_get::<impromptu_skills::store::Skill>("beta").unwrap().is_none());

                // Personal rw turn syncs beta; subsequent clean turn skips profile re-check.
                let _ = send_ev(&peer, EVENT_TURN_DONE, 5, json!({}), json!({"plugin_state": ps}), p_rw.clone())
                    .await
                    .unwrap();
                assert!(raw.try_table_get::<impromptu_skills::store::Skill>("beta").unwrap().is_some());
                stats.reset();
                let _ = send_ev(&peer, EVENT_TURN_START, 6, json!({"user_input": "hi"}), json!({"plugin_state": ps}), p_rw.clone())
                    .await
                    .unwrap();
                let _ = send_ev(&peer, EVENT_TURN_DONE, 6, json!({}), json!({"plugin_state": ps}), p_rw.clone())
                    .await
                    .unwrap();
                assert_eq!(stats.meta_reads.load(Ordering::SeqCst), 0);
                assert_eq!(stats.member_reads.load(Ordering::SeqCst), 0);
                assert_eq!(stats.commits.load(Ordering::SeqCst), 0);

                // Flip primary to shared (S = 2); dirty sync_from_val re-checks profile and skips write.
                raw.seed_owner("human:alice").unwrap();
                raw.seed_owner("human:bob").unwrap();
                stats.reset();
                let mut dirty = sample_legacy_row().state;
                dirty.available[0].name = "gamma".into();
                dirty.reload_generation = 9;
                let _ = send_ev(
                    &peer,
                    EVENT_TURN_DONE,
                    7,
                    json!({}),
                    json!({"plugin_state": {SkillsState::KEY: dirty}}),
                    p_rw,
                )
                .await
                .unwrap();
                assert_eq!(stats.meta_reads.load(Ordering::SeqCst), 0, "ADR 0001: store:meta not read");
                assert_eq!(stats.commits.load(Ordering::SeqCst), 0, "must not sync after MultiUser flip");
                assert!(raw.try_table_get::<impromptu_skills::store::Skill>("gamma").unwrap().is_none());
                shutdown(peer, child).await;
                stop.cancel();
            }

            // 4. In-proc skills.capability honors StoreRouter primary alias & scoped auth context.
            let router = StoreRouter::from_stores(vec![
                StoreSlot {
                    alias: "personal".into(),
                    store: impromptu_store::in_memory_store(),
                    default_caller: Caller::new("agent:lead"),
                    primary: true,
                },
                StoreSlot {
                    alias: "team-a".into(),
                    store: impromptu_store::in_memory_store(),
                    default_caller: Caller::new("agent:alice--lead"),
                    primary: false,
                },
            ])
            .unwrap();
            let invoke = |alias: &str, use_register: bool| {
                let router = router.clone();
                let sk = sk.clone();
                let ws = ws.clone();
                let alias = alias.to_string();
                async move {
                    let mut ctx = Context::new();
                    if use_register {
                        router.register(&mut ctx);
                    } else {
                        let resolver: Arc<dyn TurnStoreResolver> = Arc::new(router);
                        ctx.extensions.insert(resolver);
                    }
                    let skills = Skills {
                        paths: vec![sk.to_string_lossy().into_owned()],
                        cwd: Some(ws),
                        no_global_skills: true,
                        ..Default::default()
                    };
                    Plugin::register(&skills, &mut ctx).unwrap();
                    ctx.set_trusted(
                        "turn_store",
                        json!({
                            "origin_alias": alias,
                            "origin_profile": "personal",
                            "allowed_read": [alias],
                            "allowed_write": [alias]
                        }),
                    );
                    let base: SkillsTurnState =
                        serde_json::from_value(serde_json::to_value(ctx.turn_state()).unwrap())
                            .unwrap();
                    let inp = Input::new(
                        "skills.capability",
                        Event::new(EVENT_TURN_START, json!({"user_input": "use alpha"})),
                        1,
                    )
                    .with_ctx(Arc::new(ctx));
                    let patch = handle_capability_event_for_input(&inp, None, &base, &None)
                        .await
                        .unwrap();
                    serde_json::from_value::<StatePatch>(serde_json::to_value(patch).unwrap())
                        .unwrap()
                }
            };
            for use_register in [false, true] {
                assert!(
                    invoke("personal", use_register)
                        .await
                        .append_system
                        .as_deref()
                        .unwrap_or("")
                        .contains("alpha"),
                    "use_register={use_register}"
                );
                assert_eq!(
                    invoke("team-a", use_register).await,
                    StatePatch::default(),
                    "use_register={use_register}"
                );
            }

            let mut bare_ctx = Context::new();
            Plugin::register(
                &Skills {
                    paths: vec![sk.to_string_lossy().into_owned()],
                    cwd: Some(ws),
                    no_global_skills: true,
                    ..Default::default()
                },
                &mut bare_ctx,
            )
            .unwrap();
            let bare_base: SkillsTurnState =
                serde_json::from_value(serde_json::to_value(bare_ctx.turn_state()).unwrap())
                    .unwrap();
            let mut auth_ctx = Context::new();
            auth_ctx.set_trusted(
                "turn_store",
                json!({"origin_alias": "team-a", "origin_profile": "shared"}),
            );
            let inp = Input::new(
                "skills.capability",
                Event::new(EVENT_TURN_START, json!({"user_input": "use alpha"})),
                1,
            )
            .with_ctx(Arc::new(bare_ctx));
            let patch = scope_tool_auth_context(Arc::new(auth_ctx), async {
                let active = current_tool_auth_context();
                handle_capability_event_for_input(&inp, active.as_deref(), &bare_base, &None)
                    .await
                    .unwrap()
            })
            .await;
            let patch: StatePatch =
                serde_json::from_value(serde_json::to_value(patch).unwrap()).unwrap();
            assert_eq!(patch, StatePatch::default());
        }
    }
}

use impromptu_turn::ContextTurnExt;
use super::common::{
    agent_cmd, attach_skills_oop_for_test, ext_ev, oss_plugins_toml, send_spawn,
    write_exec_model_config, write_file, write_skill, MockModel,
};
use impromptu::{wire_store_agent_context, StoreAgentSpec, StoreWiringOpts};
use impromptu_core::Context;
use impromptu_skills::{discover_agents_md_sections_from, SkillsState};
use serde_json::Value;
use std::{fs, os::unix::fs::symlink, path::Path, sync::Arc};

fn setup_user_md(home: &Path, swarm: &str, imp: &str, instr: &str) {
    write_file(&home.join(".config/swarm/agents.md"), swarm);
    (!imp.is_empty()).then(|| write_file(&home.join(".config/impromptu/agents.md"), imp));
    write_file(&home.join(".config/impromptu/instructions.md"), instr);
}

fn dump_sys(h: &Path, cwd: &Path, cfg: &Path, dump: &Path, envs: &[(&str, &str)]) -> String {
    let mut cmd = agent_cmd(h, &cfg.with_file_name("st"));
    cmd.current_dir(cwd).env_remove("IMP_NO_AGENTS_MD").env_remove("IMP_NO_USER_AGENTS_MD");
    envs.iter().for_each(|(k, v)| {
        cmd.env(k, v);
    });
    let out = cmd
        .args(["--config", cfg.to_str().unwrap(), "--output-format", "json", "spawn", "-p", "hi"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str::<Value>(&fs::read_to_string(dump).unwrap()).unwrap()["messages"][0]
        ["content"]
        .as_str()
        .unwrap_or("")
        .into()
}

#[tokio::test] // allow_core_test
async fn roles_inherit_global_config_and_isolate_role_skills_prompts_and_model() {
    let tmp = tempfile::tempdir().unwrap();
    for (sub, n) in [("sg", "global-skill"), ("sw", "worker-skill"), ("sl", "lead-skill")] {
        write_skill(&tmp.path().join(sub), n, "");
    }
    let cfg_p = write_file(&tmp.path().join("swarm.toml"), &format!(
        "system_prompt = \"GLOBAL_BASE\"\n[swarm]\nmodel = \"swarm/m\"\ncount = 2\n[skills]\npaths = [\"{}\"]\n[roles.worker]\nmodel = \"worker/m\"\nsystem_prompt = \"WORKER_ROLE\"\nskills = [\"sw\"]\n[roles.lead]\ncount = 1\nsystem_prompt = \"LEAD_ROLE\"\n[roles.lead.skills]\npaths = [\"sl\"]\n",
        tmp.path().join("sg").display(),
    ));
    for (r, w) in [(Some("worker"), "worker/m"), (Some("lead"), "swarm/m"), (None, "swarm/m")] {
        let mut rctx = Context::default();
        rctx.set_trusted("config_path", cfg_p.to_string_lossy().as_ref());
        let res = wire_store_agent_context(
            &mut rctx,
            Some(&cfg_p),
            None,
            r,
            None,
            StoreWiringOpts { cfg_path: Some(&cfg_p), role: r, ..Default::default() },
        )
        .unwrap();
        assert_eq!(res.resolved_model.as_deref(), Some(w));
        if rctx.model().is_none() { rctx.set_model(Arc::new(MockModel::static_reply("ok"))); }
        assert!(rctx.model().is_some());
    }
    let mut ctx = Context::with_model(Arc::new(MockModel::static_reply("done")));
    ctx.set_trusted("config_path", cfg_p.to_string_lossy().as_ref());
    wire_store_agent_context(
        &mut ctx,
        Some(&cfg_p),
        None,
        Some("worker"),
        Some("worker1"),
        StoreWiringOpts {
            cfg_path: Some(&cfg_p),
            principal: Some("worker1"),
            role: Some("worker"),
            ..Default::default()
        },
    )
    .unwrap();
    attach_skills_oop_for_test(&mut ctx, Some(&cfg_p)).await;
    let st = send_spawn(ctx, ext_ev("check"), true).await;
    assert!(["GLOBAL_BASE", "WORKER_ROLE", "global-skill", "worker-skill"]
        .iter()
        .all(|s| st.system_prompt.contains(s)));
    assert!(!st.system_prompt.contains("LEAD_ROLE") && !st.system_prompt.contains("lead-skill"));
    assert_eq!(
        serde_json::from_value::<SkillsState>(st.plugin_state[SkillsState::KEY].clone())
            .unwrap()
            .invocable,
        ["global-skill", "worker-skill"]
    );
}

#[test] // allow_core_test
fn wire_store_skills_prompt_model_fallbacks_validation_and_role_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let cfg_fb = dir.path().join("fb.toml");
    fs::write(
        &cfg_fb,
        format!(
            "system_prompt=\"top-prompt\"\n[store]\npath=\"{}\"\n[swarm]\nmodel=\"swarm-m\"\n[roles.Worker]\nsystem_prompt=\"role-prompt\"\nwatch_targets=[\"role:lead\"]\n",
            db.display()
        ),
    )
    .unwrap();
    let mut c2 = Context::default();
    c2.set_system_prompt("preexisting");
    let r2 = wire_store_agent_context(
        &mut c2,
        Some(&cfg_fb),
        None,
        Some(" worker "),
        Some("w2"),
        StoreWiringOpts {
            cfg_path: Some(&cfg_fb),
            principal: Some("w2"),
            role: Some(" worker "),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r2.resolved_model.as_deref(), Some("swarm-m"));
    assert!(r2.watcher_bg);
    assert!(
        c2.system_prompt().contains("preexisting")
            && c2.system_prompt().contains("top-prompt")
            && c2.system_prompt().contains("role-prompt")
    );

    let cfg_mdef = dir.path().join("mdef.toml");
    fs::write(
        &cfg_mdef,
        format!("[store]\npath=\"{}\"\n[models]\ndefault=\"m-def\"\n", db.display()),
    )
    .unwrap();
    let r3 = wire_store_agent_context(
        &mut Context::default(),
        Some(&cfg_mdef),
        None,
        None,
        Some("w3"),
        StoreWiringOpts { cfg_path: Some(&cfg_mdef), principal: Some("w3"), ..Default::default() },
    )
    .unwrap();
    assert_eq!(r3.resolved_model.as_deref(), Some("m-def"));

    let cfg_bad_m = dir.path().join("bad_m.toml");
    fs::write(&cfg_bad_m, "[roles.lead]\nmodel=\"   \"\n").unwrap();
    assert!(wire_store_agent_context(
        &mut Context::default(),
        Some(&cfg_bad_m),
        None,
        None,
        None,
        StoreWiringOpts { cfg_path: Some(&cfg_bad_m), ..Default::default() },
    )
    .err()
    .unwrap()
    .contains("roles.lead"));

    let cfg_bad_p = dir.path().join("bad_p.toml");
    fs::write(&cfg_bad_p, "[roles.lead]\nsystem_prompt_path=\"/nonexistent/missing_prompt.md\"\n")
        .unwrap();
    assert!(wire_store_agent_context(
        &mut Context::default(),
        Some(&cfg_bad_p),
        None,
        None,
        None,
        StoreWiringOpts { cfg_path: Some(&cfg_bad_p), ..Default::default() },
    )
    .is_err());

    let tp = dir.path().join("roles.toml");
    fs::write(
        &tp,
        "[roles.Lead]\nsystem_prompt = \"UPPER_PROMPT\"\n[roles.lead]\nsystem_prompt = \"LOWER_PROMPT\"\n",
    )
    .unwrap();
    let mut ctx = Context::default();
    wire_store_agent_context(
        &mut ctx,
        Some(&tp),
        None,
        Some("lead"),
        Some("p1"),
        StoreWiringOpts {
            cfg_path: Some(&tp),
            principal: Some("p1"),
            role: Some("lead"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        ctx.system_prompt().starts_with("LOWER_PROMPT")
            && !ctx.system_prompt().contains("UPPER_PROMPT")
            && ctx.system_prompt().matches("LOWER_PROMPT").count() == 1
    );

    let tp2 = dir.path().join("roles_empty_exact.toml");
    fs::write(&tp2, "[roles.Lead]\nsystem_prompt = \"UPPER_PROMPT\"\n[roles.lead]\n").unwrap();
    let mut ctx2 = Context::default();
    wire_store_agent_context(
        &mut ctx2,
        Some(&tp2),
        None,
        Some("lead"),
        Some("p2"),
        StoreWiringOpts {
            cfg_path: Some(&tp2),
            principal: Some("p2"),
            role: Some("lead"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !ctx2.system_prompt().contains("UPPER_PROMPT")
            && !ctx2.system_prompt().contains("LOWER_PROMPT")
    );

    // Persisted store model wins over pre-populated model_hint when spec.model is None.
    let db_r = dir.path().join("restart_w.db");
    let tp_r = dir.path().join("restart_w.toml");
    fs::write(&tp_r, format!("[store]\npath=\"{}\"\nrole=\"worker\"\n", db_r.display())).unwrap();
    impromptu_store::seed_store_owner_path(&db_r, "human:owner").unwrap();
    let st = impromptu_store::open_store_path(&db_r).unwrap();
    impromptu_swarm::actor_upsert(
        &st,
        &impromptu_store::human_caller(),
        impromptu::ActorUpsertReq {
            id: Some("w1".into()),
            handles: vec!["role:worker".into()],
            spec: Some(serde_json::json!({"model": "persisted/model"})),
            ..Default::default()
        },
    )
    .unwrap();
    let mut rctx = Context::default();
    rctx.set_trusted("config_path", tp_r.to_string_lossy().as_ref());
    rctx.plugin_state_insert("model_hint", serde_json::json!({"model": "cfg/fb"}));
    let rres = wire_store_agent_context(
        &mut rctx,
        Some(&tp_r),
        None,
        Some("worker"),
        Some("w1"),
        StoreWiringOpts {
            cfg_path: Some(&tp_r),
            principal: Some("w1"),
            role: Some("worker"),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rres.resolved_model.as_deref(), Some("persisted/model"));
    assert_eq!(rctx.plugin_state_get("model_hint").unwrap()["model"].as_str(), Some("persisted/model"));
}

#[test] // allow_core_test
fn agents_md_discovery_and_env_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let (h, ws, sub) = (tmp.path().join("home"), tmp.path().join("ws"), tmp.path().join("ws/a/b"));
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::create_dir_all(&sub).unwrap();
    setup_user_md(&h, "SWARM_ONLY\n", "", "USER_INSTR\n");
    let ws_a = write_file(&ws.join("AGENTS.md"), "WS_RULES\n");
    let sec = |d: &Path, p: &str| discover_agents_md_sections_from(Some(&h), d, p);
    let initial = sec(&sub, "").join("\n");
    assert!(
        ["USER_INSTR", "WS_RULES"].iter().all(|s| initial.contains(s))
            && !initial.contains("SWARM_ONLY")
    );

    let imp_a = write_file(&h.join(".config/impromptu/agents.md"), "IMP_PRIMARY\n");
    let pref = sec(&ws, "").join("\n");
    assert!(
        ["IMP_PRIMARY", "USER_INSTR", "WS_RULES"].iter().all(|s| pref.contains(s))
            && !pref.contains("SWARM_ONLY")
    );
    let link_ws = tmp.path().join("linked_ws");
    fs::create_dir_all(&link_ws).unwrap();
    symlink(&imp_a, link_ws.join("AGENTS.md")).unwrap();
    assert_eq!(sec(&link_ws, "").iter().filter(|s| s.contains("IMP_PRIMARY")).count(), 1);
    write_file(&ws_a, "IMP_PRIMARY\n");
    assert_eq!(sec(&ws, "").iter().filter(|s| s.contains("IMP_PRIMARY")).count(), 1);
    assert!(sec(&ws, "IMP_PRIMARY\nUSER_INSTR").is_empty());
    write_file(&ws_a, "WS_ONLY\n");
    let ws_only = discover_agents_md_sections_from(None, &sub, "");
    assert!(
        ws_only.len() == 1 && ws_only[0].contains("WS_ONLY") && !ws_only[0].contains("IMP_PRIMARY")
    );

    let (h2, ws2) = (tmp.path().join("h2"), tmp.path().join("hg_ws"));
    let sub2 = ws2.join("prototypes/impromptu");
    fs::create_dir_all(ws2.join(".hg")).unwrap();
    fs::create_dir_all(&sub2).unwrap();
    let (u, instr, ws_tok, sw) = ("IMP_USER_TOK", "IMP_INSTR_TOK", "HG_AGENTS_TOK", "SWARM_TOK");
    setup_user_md(&h2, sw, u, instr);
    write_file(&ws2.join("AGENTS.md"), ws_tok);
    let dump = tmp.path().join("model_req.json");
    let base = write_exec_model_config(
        tmp.path(),
        &format!("cat > \"{}\"\nprintf '{{\"text\":\"ok\"}}\\n'\n", dump.display()),
    );
    let cfg = write_file(
        &base,
        &format!(
            "{}\n[skills]\npaths = []\n\n{}\n",
            fs::read_to_string(&base).unwrap(),
            oss_plugins_toml(&["skills"])
        ),
    );
    for (envs, present, absent) in [
        (vec![], &[u, instr, ws_tok][..], &[sw][..]),
        (vec![("IMP_NO_AGENTS_MD", "1")], &[], &[u, instr, ws_tok]),
        (vec![("IMP_NO_USER_AGENTS_MD", "1")], &[ws_tok], &[u, sw, instr]),
        (vec![("IMP_NO_USER_AGENTS_MD", "true")], &[ws_tok], &[u, sw, instr]),
        (vec![("IMP_NO_USER_AGENTS_MD", "yes")], &[ws_tok], &[u, sw, instr]),
        (vec![("IMP_NO_AGENTS_MD", "1"), ("IMP_NO_USER_AGENTS_MD", "1")], &[], &[u, instr, ws_tok]),
    ] {
        let sys = dump_sys(&h2, &sub2, &cfg, &dump, &envs);
        assert!(
            present.iter().all(|t| sys.contains(t)) && absent.iter().all(|t| !sys.contains(t)),
            "{envs:?}"
        );
    }
}

#[tokio::test]
async fn zero_setup_ephemeral_store_and_warm_inproc_fork_edits_without_rereading() {
    use agent_test_common::MockModel;
    use impromptu::{
        run_single_turn_prompt, wire_store_agent_lifecycle, InprocForkMode, InprocOptions, Spawn,
        SpawnConfig, StoreWiringOpts, Turn,
    };
    use impromptu_core::{Context, Func, Output};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, ModelReply, ToolCall};
    use impromptu_swarm::AgentSpawnArgs;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    type EditLog = Vec<(String, Result<String, String>)>;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let target_file = repo.join("hello.txt");
    fs::write(&target_file, "base\n").unwrap();

    // 1. Zero-setup unconfigured `wire_store_agent_lifecycle` opens an isolated `:memory:`
    // `EphemeralStore` with zero files created on disk and zero cross-run collisions.
    let mut ctx_a = Context::default();
    let mut ctx_b = Context::default();
    let wired_a = wire_store_agent_lifecycle(
        &mut ctx_a,
        StoreWiringOpts {
            store_host: Some(impromptu::default_swarm_store_host()),
            ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
            principal: Some("lead"),
            role: Some("lead"),
            ..Default::default()
        },
    )
    .unwrap();
    let wired_b = wire_store_agent_lifecycle(
        &mut ctx_b,
        StoreWiringOpts {
            store_host: Some(impromptu::default_swarm_store_host()),
            ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
            principal: Some("lead"),
            role: Some("lead"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(wired_a.ephemeral && wired_a.resolved_store_path.is_none());
    assert!(wired_b.ephemeral && wired_b.resolved_store_path.is_none());
    let st_a = impromptu::recover_host_swarm_store(wired_a.store.as_ref().unwrap());
    let st_b = impromptu::recover_host_swarm_store(wired_b.store.as_ref().unwrap());
    st_a.commit_as(
        &impromptu_store::Caller::new("lead"),
        &[],
        &[impromptu_store::CommitOp::PutNode {
            id: Some("only-in-a".into()),
            tags: vec!["note".into()],
            body: json!({"v": 1}),
            owner: "agent:lead".into(),
        }],
    )
    .unwrap();
    assert!(st_a.node_get("only-in-a").unwrap().is_some());
    assert!(st_b.node_get("only-in-a").unwrap().is_none(), "parallel :memory: stores must isolate");

    // 2. Warm `inproc://` child inherits parent's `fs.read_set` + prior turn tape and edits
    // `hello.txt` WITHOUT re-reading it, while cold `inproc://` child fails read-before-edit.
    let edit_outcomes: Arc<Mutex<EditLog>> = Arc::new(Mutex::new(Vec::new()));
    let eo = Arc::clone(&edit_outcomes);
    let file_for_model = target_file.clone();
    let script_model = MockModel::dynamic(move |msgs| {
        fn strip_now(s: &str) -> &str {
            s.rsplit_once('\n')
                .filter(|(_, tail)| tail.starts_with("now: ") && tail.ends_with(')'))
                .map_or(s, |(head, _)| head)
        }
        let last = msgs.last().unwrap();
        if !last.results.is_empty() {
            let tag = msgs
                .iter()
                .rev()
                .find(|m| m.role == "user" && m.results.is_empty() && !m.content.is_empty())
                .map(|m| strip_now(&m.content).to_string())
                .unwrap_or_default();
            eo.lock().unwrap().push((tag, last.results[0].output.clone()));
            return Ok(ModelReply { text: "done".into(), ..Default::default() });
        }
        let call = match strip_now(&last.content) {
            "parent read" => ToolCall {
                id: "c-read".into(),
                name: "read_file".into(),
                args: json!({"file_path": file_for_model.to_string_lossy()}),
                signature: None,
            },
            "warm edit" => ToolCall {
                id: "c-warm".into(),
                name: "edit_file".into(),
                args: json!({"file_path": file_for_model.to_string_lossy(), "content": "warm\n"}),
                signature: None,
            },
            "cold edit" => ToolCall {
                id: "c-cold".into(),
                name: "edit_file".into(),
                args: json!({"file_path": file_for_model.to_string_lossy(), "content": "cold\n"}),
                signature: None,
            },
            other => return Ok(ModelReply { text: other.into(), ..Default::default() }),
        };
        Ok(ModelReply { calls: vec![call], ..Default::default() })
    });

    ctx_a.set_model(Arc::new(script_model));
    ctx_a.install(&Turn::default()).unwrap();
    ctx_a.tool(Func::tool(
        json!({"name": "read_file", "description": "r", "parameters": {"type": "object"}}),
        |inp| async move {
            let p = inp.event.payload["file_path"].as_str().unwrap().to_string();
            let text = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
            let mut out = Output::text(text);
            out.state_patch.insert("fs.read_set".into(), Some(json!([p])));
            Ok(out)
        },
    ));
    ctx_a.tool(Func::tool(
        json!({"name": "edit_file", "description": "e", "parameters": {"type": "object"}}),
        |inp| async move {
            let p = inp.event.payload["file_path"].as_str().unwrap().to_string();
            let content = inp.event.payload["content"].as_str().unwrap().to_string();
            let rs = match inp.ctx.as_ref().and_then(|c| c.state_fn()) {
                Some(reader) => reader("fs.read_set".into()).await?.unwrap_or(json!([])),
                None => json!([]),
            };
            let already_read = rs
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(p.as_str())));
            if !already_read {
                return Err(format!("read_before_edit: must read_file '{p}' first"));
            }
            std::fs::write(&p, content).map_err(|e| e.to_string())?;
            Ok(Output::text("edited"))
        },
    ));
    // Parent reads `hello.txt` once; persists `fs.read_set` in `agent:lead` scoped Store state.
    run_single_turn_prompt(&mut ctx_a, "parent read").await.unwrap();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        cwd: repo.clone(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    ctx_a.install(&spawn).unwrap();
    ctx_a
        .install(&impromptu::ActorBridge::new(impromptu::ActorBridgeConfig::new(
            st_a.clone(),
            sh.clone(),
        )))
        .unwrap();
    sh.sync_context(&ctx_a);

    // Warm child edits `hello.txt` immediately without re-reading!
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://warm_editor".into()),
            role: Some("worker".into()),
            prompt: Some("warm edit".into()),
            keep_alive: Some(false),
            ..Default::default()
        },
        Some(&ctx_a),
    )
    .await
    .unwrap();
    // Cold child lacks inherited `fs.read_set` and is rejected by `read_before_edit`!
    sh.tool_spawn_with_ctx(
        AgentSpawnArgs {
            target: Some("inproc://cold_editor".into()),
            role: Some("worker".into()),
            prompt: Some("cold edit".into()),
            keep_alive: Some(false),
            inproc: Some(InprocOptions {
                fork_mode: InprocForkMode::Cold,
                ..Default::default()
            }),
            ..Default::default()
        },
        Some(&ctx_a),
    )
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if edit_outcomes.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    sh.clear_base_context();
    let outcomes = edit_outcomes.lock().unwrap().clone();
    assert_eq!(
        outcomes.iter().find(|(t, _)| t == "warm edit").map(|(_, r)| r.as_deref()),
        Some(Ok("edited")),
        "warm fork must inherit parent fs.read_set without re-reading: {outcomes:?}"
    );
    assert!(
        outcomes
            .iter()
            .find(|(t, _)| t == "cold edit")
            .is_some_and(|(_, r)| r.as_ref().is_err_and(|e| e.contains("read_before_edit"))),
        "cold fork must NOT inherit parent fs.read_set: {outcomes:?}"
    );
    assert_eq!(fs::read_to_string(&target_file).unwrap(), "warm\n");
    drop(wired_a);
    drop(wired_b);
}

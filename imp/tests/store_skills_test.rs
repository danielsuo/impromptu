//! Integration tests for `Store` <-> `Skills` ORM persistence (`skills`, `role_skills`,
//! `agent_skills`) across turns, restarts, role inheritance, migration, and the `agent` CLI.

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
use agent_test_common as common;

use clap::Parser;
use common::{
    attach_skills_oop_for_test, ext_ev, oss_plugins_toml, reply_calls,
    reply_text, run_cfg_ok, send_spawn, tc, write_exec_model_config, write_file, write_skill,
    MockModel,
};
use impromptu_swarm::{actor_cursor_set, actor_get, actor_merge_meta};
use impromptu::{
    attach_error_escalation, register_agent_spec, wire_store_agent_context, Agent, AgentCli,
    StoreAgentSpec, StoreWiringOpts,
};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_skills::{
    ensure_skill_tables, read_agent_skill_selection, read_agent_skills_state,
    reset_agent_skill_overrides, set_agent_skill_override, set_agent_skill_selection,
    set_role_skill_enabled, store::Skill, AgentSkill, RoleSkill, SkillSelection, SkillsState,
};
use impromptu_store::{Filter, NodePutReq, Store, TableQuery};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn assert_skills(store: &Store, id: &str, seq: Option<i64>, avail: &[(&str, bool)]) -> SkillsState {
    let ag = actor_get(store, id).unwrap().unwrap();
    seq.into_iter().for_each(|s| assert_eq!(ag.meta["last_seq"], json!(s)));
    assert!(ag.meta.get("skills").is_none(), "unexpected agents.meta.skills duplication");
    assert!(store.node_get(&format!("skills:{id}")).unwrap().is_none(), "unexpected legacy node");
    let st = read_agent_skills_state(store, id, ag.primary_role().as_deref())
        .unwrap()
        .expect("agent skills in ORM");
    let inv: Vec<_> = avail.iter().filter(|(_, en)| *en).map(|(n, _)| *n).collect();
    let ga: Vec<_> = st.available.iter().map(|e| (e.name.as_str(), e.enabled)).collect();
    assert!(
        st.loaded_count == inv.len() && st.invocable == inv && ga == avail,
        "id={id} loaded_count={} invocable={:?} available={ga:?} expected_inv={inv:?} expected_avail={avail:?}",
        st.loaded_count,
        st.invocable,
    );
    st
}

fn put_node(store: &Store, id: &str, body: Value) {
    let req = NodePutReq { id: Some(id.into()), tags: Vec::new(), body, expected_version: None };
    store.node_put(&impromptu_store::human_caller(), req).unwrap();
}

fn assert_turn(model: &MockModel, idx: usize, beta: bool, tools: &[&str]) {
    let (reqs, schemas) = (model.requests.lock().unwrap(), model.tool_schemas.lock().unwrap());
    let sys = &reqs[idx].iter().find(|m| m.role == "system").unwrap().content;
    let got: Vec<_> = schemas[idx].iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(sys.contains("alpha-skill") && sys.contains("beta-skill") == beta && got == tools);
}

async fn wire_role(ctx: &mut Context, cfg_p: &Path, p: &str, role: &str, model: Option<&str>) {
    ctx.set_trusted(
        impromptu_core::pkg::runtime::TRUSTED_CONFIG_PATH,
        cfg_p.to_string_lossy().as_ref(),
    );
    if let Some(m) = model {
        ctx.plugin_state_insert("model_hint", json!({"model": m}));
    }
    let w = wire_store_agent_context(
        ctx,
        Some(cfg_p),
        model,
        Some(role),
        Some(p),
        StoreWiringOpts {
            cfg_path: Some(cfg_p),
            principal: Some(p),
            role: Some(role),
            ..Default::default()
        },
    )
    .unwrap();
    attach_skills_oop_for_test(ctx, Some(cfg_p)).await;
    if let (Some(st_be), Some(m)) = (w.store.as_ref(), model) {
        let st_owned = impromptu::recover_host_swarm_store(st_be);
        let st = &st_owned;
        let spec = StoreAgentSpec { model: Some(m.into()), ..Default::default() };
        register_agent_spec(st_be.as_ref(), p, Some(role), &spec, Some(m)).unwrap();
        ensure_skill_tables(st).unwrap();
        let sel = impromptu_skills::read_agent_skill_selection(st, p, Some(role)).unwrap();
        ctx.plugin_state_insert(
            impromptu_skills::SkillSelection::KEY, serde_json::to_value(&sel).unwrap(),
        );
        ctx.plugin_state_insert(
            impromptu_skills::SkillsConfigState::KEY, json!({
                "config_path": cfg_p.to_string_lossy(),
                "role": role,
            }),
        );
        let sk_state = serde_json::from_value(serde_json::to_value(ctx.turn_state()).unwrap()).unwrap();
        let patch = impromptu_skills::handle_app_start(&sk_state, &json!({})).unwrap();
        let turn_patch = serde_json::from_value(serde_json::to_value(patch).unwrap()).unwrap();
        ctx.update_turn_state(|s| s.apply_patch(turn_patch));
        let skills_state: SkillsState = ctx
            .turn_state().plugin_state
            .get(SkillsState::KEY)
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let caller = impromptu_store::Caller::new(p);
        impromptu_skills::sync_skills_state_to_store(&impromptu::recover_host_swarm_store(st_be), &caller, p, Some(role), &skills_state)
            .unwrap();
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
}

fn write_skills_cfg(dir: &Path, name: &str, db: &Path, paths: &str) -> PathBuf {
    let sh = write_exec_model_config(dir, "printf '{\"text\":\"ok\"}\\n'\n");
    let head = fs::read_to_string(sh).unwrap();
    write_file(
        &dir.join(name),
        &format!(
            "{head}\n[store]\npath = \"{}\"\n[skills]\npaths = [{paths}]\n\n{}\n[plugins.flywheel]\nenabled = false\n",
            db.display(),
            oss_plugins_toml(&["skills", "tape"]),
        ),
    )
}

#[tokio::test] // allow_core_test
async fn store_skills_bridge_catalog_toggles_and_persists() {
    let tmp = tempfile::tempdir().unwrap();
    let (db_path, sk_dir) = (tmp.path().join("store.db"), tmp.path().join("skills"));
    for (s, t) in [("alpha-skill", "alpha_tool"), ("beta-skill", "beta_tool")] {
        write_skill(&sk_dir, s, &format!("allowed-tools: [{t}]\n"));
    }
    let cfg_body = format!(
        "[store]\npath = \"{}\"\nrole = \"worker\"\n[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\n",
        db_path.display(), sk_dir.display()
    );
    let cfg_p = write_file(&tmp.path().join("agent.toml"), &cfg_body);
    let build_ctx = |model: Arc<MockModel>| {
        let cfg_p = cfg_p.clone();
        async move {
            let mut ctx = Context::with_model(model);
            ctx.set_system_prompt("BASE");
            ctx.set_trusted("config_path", cfg_p.to_string_lossy().as_ref());
            for t in ["alpha_tool", "beta_tool"] {
                ctx.tool(Func::tool(json!({"name": t, "description": t}), |_| async {
                    Ok(Output::text("ok"))
                }));
            }
            wire_role(&mut ctx, &cfg_p, "worker-skills-1", "worker", Some("mock/test")).await;
            ctx
        }
    };

    let (w, m1) = ("worker-skills-1", Arc::new(MockModel::static_reply("ok")));
    let mut ctx1 = build_ctx(Arc::clone(&m1)).await;
    let store = impromptu_store::open_store_path(&db_path).unwrap();
    assert!(actor_cursor_set(&store, w, 7).unwrap());
    let beta_off = [("alpha-skill", true), ("beta-skill", false)];
    assert_skills(&store, w, Some(7), &[("alpha-skill", true), ("beta-skill", true)]);
    assert_eq!(
        ctx1.turn_state().plugin_state[SkillsState::KEY]["allowed_patterns"],
        json!(["alpha_tool", "beta_tool"])
    );

    let st_cb = store.clone();
    ctx1.on("td", ["turn.done"], move |inp, _| {
        let st = st_cb.clone();
        async move {
            let ev = if inp.turn() == 1 {
                set_agent_skill_override(
                    &st,
                    &impromptu_store::human_caller(),
                    w,
                    "beta-skill",
                    Some("disabled"),
                    None,
                )
                .unwrap();
                Event::new("external", json!({"source": "cli", "text": "turn 2"}))
            } else {
                Event::new("shutdown", Value::Null)
            };
            Ok(Output { emit: vec![ev], ..Default::default() })
        }
    });
    send_spawn(ctx1, ext_ev("turn 1"), false).await;
    assert_turn(&m1, 0, true, &["alpha_tool", "beta_tool"]);
    {
        let (reqs, schemas) = (m1.requests.lock().unwrap(), m1.tool_schemas.lock().unwrap());
        // Session prefix (messages[0]) and tool schemas (tools[]) remain frozen across turns.
        assert_eq!(reqs[1][0].content, reqs[0][0].content);
        assert_eq!(schemas[1], schemas[0]);
        assert!(reqs[1].iter().any(|m| {
            m.role == "user" && m.content.contains("<skills_delta disabled=\"beta-skill\"/>")
        }));
    }
    assert_eq!(assert_skills(&store, w, Some(7), &beta_off).selection.disabled, ["beta-skill"]);

    let m2 = Arc::new(MockModel::static_reply("restarted-ok"));
    let ctx2 = build_ctx(Arc::clone(&m2)).await;
    assert_skills(&store, w, Some(7), &beta_off);
    send_spawn(ctx2, ext_ev("after restart"), true).await;
    assert_turn(&m2, 0, false, &["alpha_tool"]);
}

#[test] // allow_core_test
fn agent_cli_populates_store_skills_orm_and_honors_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let (db, sk) = (tmp.path().join("cli.db"), tmp.path().join("sk"));
    ["one-skill", "two-skill"].iter().for_each(|s| write_skill(&sk, s, ""));
    let cfg = write_skills_cfg(tmp.path(), "config.toml", &db, &format!("\"{}\"", sk.display()));
    let store = impromptu_store::open_store_path(&db).unwrap();
    set_agent_skill_selection(
        &store,
        &impromptu_store::human_caller(),
        "cli-w",
        None,
        &SkillSelection { enabled: None, disabled: vec!["two-skill".into()] },
    )
    .unwrap();
    run_cfg_ok(
        tmp.path(),
        tmp.path(),
        &cfg,
        "jsonl",
        &["run", "--principal", "cli-w", "-p", "hi"],
    );
    assert_skills(&store, "cli-w", None, &[("one-skill", true), ("two-skill", false)]);
    assert!(store.table_get::<Skill>("one-skill").unwrap().is_some());
}

#[test] // allow_core_test
fn role_skills_inheritance_and_legacy_swarm_db_migration() {
    let tmp = tempfile::tempdir().unwrap();
    let (db, sk) = (tmp.path().join("legacy.db"), tmp.path().join("sk"));
    write_skill(&sk, "keep-skill", "desc");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    register_agent_spec(&store, "w-legacy", Some("worker"), &StoreAgentSpec::default(), None)
        .unwrap();
    actor_merge_meta(
        &store,
        &human,
        "skills",
        json!({
            "loaded_count": 1,
            "invocable": ["keep-skill"],
            "available": [{
                "name": "keep-skill",
                "description": "legacy",
                "source": sk.join("keep-skill/SKILL.md").display().to_string(),
                "enabled": true,
                "model_invocable": true,
                "user_invocable": false
            }]
        }),
    )
    .unwrap();
    // Seed a legacy pre-table `skills:<agent>` untagged node via explicit `schema_mode = "warn"`.
    let warn_cfg = write_file(&tmp.path().join("warn.toml"), "[store]\nschema_mode = \"warn\"\n");
    {
        use impromptu_store::StoreOpener;
        let legacy = impromptu_store::RpcStoreOpener::from_config_path(Some(&warn_cfg))
            .unwrap()
            .open(&impromptu_store::StoreTarget::Sqlite(db.clone()))
            .unwrap();
        put_node(&legacy, "skills:w-legacy", json!({"agent": "w-legacy", "disabled": ["keep-skill"]}));
    }

    // Migration runs on authoritative local (non-RPC) stores, is idempotent, and cleans up
    // both legacy nodes and agents.meta.skills.
    {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = rt.block_on(impromptu::supervise::open_sqlite_store_at(&db, false)).unwrap();
        ensure_skill_tables(&local).unwrap();
        ensure_skill_tables(&local).unwrap();
    }
    let ag = actor_get(&store, "w-legacy").unwrap().unwrap();
    assert!(ag.meta.get("skills").is_none());
    assert!(store.node_get("skills:w-legacy").unwrap().is_none());
    let migrated = store
        .table_get::<AgentSkill>("w-legacy/keep-skill")
        .unwrap()
        .expect("migrated agent_skills row");
    assert_eq!(migrated.override_state.as_deref(), Some("disabled"));

    // Role defaults + per-agent overrides + reset.
    set_role_skill_enabled(&store, &human, "worker", "keep-skill", false).unwrap();
    let sel_inherited = read_agent_skill_selection(&store, "w-fresh", Some("worker")).unwrap();
    assert_eq!(sel_inherited.disabled, ["keep-skill"]);
    set_agent_skill_override(&store, &human, "w-fresh", "keep-skill", Some("enabled"), None)
        .unwrap();
    assert!(read_agent_skill_selection(&store, "w-fresh", Some("worker"))
        .unwrap()
        .disabled
        .is_empty());
    reset_agent_skill_overrides(&store, &human, "w-fresh").unwrap();
    assert_eq!(
        read_agent_skill_selection(&store, "w-fresh", Some("worker")).unwrap().disabled,
        ["keep-skill"]
    );
    let rrows = store
        .table_query::<RoleSkill>(TableQuery::new().filter(Filter::eq("role", "worker")))
        .unwrap();
    assert_eq!(rrows.len(), 1);
}

#[tokio::test] // allow_core_test
async fn agent_builder_skill_fallback_paths_populates_catalog_and_respects_overrides() {
    let t = tempfile::tempdir().unwrap();
    let (db, fb, cd, ld) =
        (t.path().join("fb.db"), t.path().join("fb"), t.path().join("cs"), t.path().join("ls"));
    for (d, n) in [(&fb, "fallback-skill"), (&cd, "cfg-skill"), (&ld, "cli-skill")] {
        write_skill(d, n, "");
    }
    let e = write_skills_cfg(t.path(), "e.toml", &db, "");
    let x = write_skills_cfg(t.path(), "x.toml", &db, &format!("\"{}\"", cd.display()));
    let store = impromptu_store::open_store_path(&db).unwrap();
    let ls = format!(" --skills {}", ld.display());
    let fb_json = serde_json::json!([fb.display().to_string()]).to_string();
    for (cfg, p, sk, exp) in [
        (&e, "fb-w", "", "fallback-skill"),
        (&x, "cfg-w", "", "cfg-skill"),
        (&x, "cli-w", ls.as_str(), "cli-skill"),
    ] {
        let d = cfg.display();
        let s = format!("agent --config {d} --output-format jsonl run --principal {p}{sk} -p hi");
        let cli = AgentCli::try_parse_from(s.split_whitespace()).unwrap();
        Agent::new()
            .with_cli(cli)
            .with_plugin_env("skills", "IMP_SKILL_FALLBACK_PATHS", &fb_json)
            .run()
            .await
            .unwrap();
        assert_skills(&store, p, None, &[(exp, true)]);
    }
}

#[tokio::test] // allow_core_test
async fn wire_store_and_role_exposes_store_tools_without_legacy_task_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("store.db");
    let cfg_p =
        write_file(&tmp.path().join("c.toml"), &format!("[store]\npath = \"{}\"\n", db.display()));
    let store = impromptu_store::open_store_path(&db).unwrap();
    store
        .node_put(
            &impromptu_store::human_caller(),
            NodePutReq {
                id: Some("thread-1".into()),
                tags: vec!["message".into()],
                body: json!({"title": "Q", "body": "Hello"}),
                expected_version: None,
            },
        )
        .unwrap();
    let calls = vec![
        tc("tr1", "edge_delete", json!({"src": "thread-1", "dst": "agent:chat-1"})),
        tc("tr2", "tags_apply", json!({"node_id": "thread-1", "add": ["Rust", "Tag Wiring"]})),
    ];
    let model = Arc::new(MockModel::scripted(vec![reply_calls(calls), reply_text("ok")]));
    let mut ctx = Context::with_model(model.clone());
    ctx.set_trusted("config_path", cfg_p.to_string_lossy().as_ref());
    wire_role(&mut ctx, &cfg_p, "chat-1", "chat", None).await;
    let sys = ctx.system_prompt();
    assert!(
        sys.contains("Shared Store:") && !sys.contains("tags_apply") && !sys.contains("TaskTools")
    );
    send_spawn(ctx, ext_ev("resolve thread-1"), true).await;
    let schemas = model.tool_schemas.lock().unwrap();
    for expected_tag_tool in ["tags_apply", "tags_query", "tags_merge", "tags_similar", "node_merge"]
    {
        assert!(
            schemas[0].iter().any(|t| t["name"] == expected_tag_tool),
            "missing wired tag tool {expected_tag_tool}"
        );
    }
    assert!(store.edge_list(Some("thread-1"), None).unwrap().is_empty());
    assert!(
        store
            .events_since(0, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == "tags.applied" && e.target == "node:thread-1"),
        "wired tags_apply must persist tags.applied on node:thread-1"
    );
}

#[tokio::test] // allow_core_test
async fn agent_error_escalation_emits_worker_error_and_fatal_exit() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("err.db");
    let tp = dir.path().join("err.toml");
    fs::write(&tp, format!("[store]\npath = \"{}\"\n", db.display())).unwrap();
    let st = impromptu_store::open_store_path(&db).unwrap();
    let mut ectx = Context::with_model(Arc::new(MockModel::scripted(vec![Err("model exploded".into())])));
    let wr = wire_store_agent_context(
        &mut ectx,
        Some(&tp),
        None,
        Some("worker"),
        Some("w_err"),
        StoreWiringOpts {
            cfg_path: Some(&tp),
            principal: Some("w_err"),
            role: Some("worker"),
            ..Default::default()
        },
    )
    .unwrap();
    let relay = attach_error_escalation(
        &mut ectx,
        wr.store.as_ref(),
        wr.effective_principal.as_deref(),
        wr.resolved_role.as_deref(),
        Some("lead"),
    )
    .unwrap();
    common::run_turn(ectx, "boom").await.ok();
    assert!(st
        .events_since(0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == "worker.error" && e.target == "lead"));
    relay.notify_fatal_exit("fatal");
    assert!(st.events_since(0, None).unwrap().iter().any(|e| e.payload["status"] == "fatal_exit"));
}

#[tokio::test] // allow_core_test
async fn wire_store_skills_and_tape_trajectory_persist_skill_usage_in_traces_db() {
    let tmp = tempfile::tempdir().unwrap();
    let (db, sk_dir) = (tmp.path().join("store.db"), tmp.path().join("sk"));
    write_skill(&sk_dir, "audit-skill", "");
    let cfg = write_skills_cfg(tmp.path(), "c.toml", &db, &format!("\"{}\"", sk_dir.display()));

    let cli = AgentCli::try_parse_from([
        "agent",
        "--config",
        cfg.to_str().unwrap(),
        "run",
        "--principal",
        "w-telemetry",
        "--output-format",
        "jsonl",
        "-p",
        "please run /audit-skill now",
    ])
    .unwrap();
    Agent::new()
        .with_cli(cli)
        .hook(common::hook_model("ok", |_: &mut Context| {}))
        .run()
        .await
        .unwrap();

    let mut tape_spec = impromptu::runtime::plugin_fs::load_plugins_from_roots(&[
        common::find_plugin_manifest("tape").parent().unwrap().to_path_buf(),
    ])
    .unwrap()
    .into_iter()
    .find(|s| s.name == "tape")
    .unwrap();
    tape_spec.callbacks.clear();
    tape_spec.env.insert("IMP_STORE_PATH".into(), db.display().to_string());
    let mut exec = impromptu_turn::plugin::ExecPlugins::from_specs(vec![tape_spec]);
    exec.prepare().await.unwrap();
    let proxy = exec.plugin_proxy("tape").unwrap();
    let to = std::time::Duration::from_secs(5);
    let su = proxy
        .call_rpc(
            impromptu_tape::rpc::METHOD_TAPE_SKILL_USAGE,
            json!({"store_path": db.display().to_string(), "agent_id": "w-telemetry", "limit": 20}),
            Some(to),
        )
        .await
        .unwrap();
    let usage = su["usage"].as_array().unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["skill_name"], json!("audit-skill"));
    assert_eq!(usage[0]["origin"], json!("config"));
    assert_eq!(usage[0]["trigger"], json!("user_slash"));
    assert_eq!(usage[0]["mode"], json!("hinted"));
    let traces = proxy
        .call_rpc(
            impromptu_tape::rpc::METHOD_TAPE_SINCE_SEQ,
            json!({"store_path": db.display().to_string(), "since_seq": 0, "agent_id": "w-telemetry", "limit": 20}),
            Some(to),
        )
        .await
        .unwrap();
    let trace_ev = traces["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == json!("skills.usage"))
        .expect("skills.usage event in traces.db");
    assert_eq!(trace_ev["payload"]["skills"][0]["name"], json!("audit-skill"));
    let filtered = proxy
        .call_rpc(
            impromptu_tape::rpc::METHOD_TAPE_SKILL_USAGE,
            json!({"store_path": db.display().to_string(), "agent_id": "w-telemetry", "skill_name": "audit-skill", "limit": 20}),
            Some(to),
        )
        .await
        .unwrap();
    assert_eq!(filtered["usage"].as_array().unwrap().len(), 1);
    let summary = filtered["summary"].as_array().unwrap();
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0]["skill_name"], json!("audit-skill"));
    exec.shutdown().await;
}

#[tokio::test]
async fn oop_agent_store_end_to_end() {
    let tmp = tempfile::TempDir::new().unwrap();
    let db = tmp.path().join("oop.db");
    let pdir = tmp.path().join("plugs/ops");
    write_file(&pdir.join("widget.js"), "window.TMUX_WIDGETS['ops'] = () => {};\n");
    write_file(&pdir.join("layouts/ops.tmux"), "split-window -v\n");
    write_skill(&pdir.join("skills"), "ops-check", "");
    write_file(
        &pdir.join("ops.sh"),
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      note=$(printf '%s' "$line" | sed -n 's/.*"note":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":101,"method":"store/table_put","params":{"table":"ops_notes","pk":"n1","row":{"id":"n1","body":"%s"}}}\n' "$note"
      IFS= read -r sr
      case "$sr" in
        *'"result"'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"text":"saved-to-sqlite","parts":[]}}\n' "$id"
          ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"store failed"}}\n' "$id"
          ;;
      esac
      ;;
    *'"method":"plugin/shutdown"'*)
      break
      ;;
  esac
done
"#,
    );
    write_file(
        &pdir.join("plugin.toml"),
        r#"
name = "ops"
rpc_version = 1
cmd = ["/bin/sh", "ops.sh"]
handshake = false

[[tools]]
name = "ops_save_note"
description = "Save note to SQLite store"
parameters = { type = "object", properties = { note = { type = "string" } } }

[[widgets]]
kind = "ops-card"
title = "Ops Card"
entry = "widget.js"

[[tables]]
name = "ops_notes"
primary_key = "id"
[[tables.columns]]
name = "id"
type = "text"
[[tables.columns]]
name = "body"
type = "text"
[[tables.indexes]]
name = "idx_ops_notes_body"
columns = ["body"]
"#,
    );
    let cfg = tmp.path().join("agent.toml");
    let skills_manifest = common::find_plugin_manifest("skills");
    write_file(
        &cfg,
        &format!(
            "[store]\npath = \"{}\"\nprincipal = \"oop-agent\"\n\n[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.ops]\nallow = [\"tools\", \"skills\", \"widgets\", \"layouts\", \"tables\"]\n\n[plugins.skills]\nallow = [\"events.blocking\", \"events.observe\"]\nallow_in_subagent = true\n",
            db.display(),
            pdir.display(),
            skills_manifest.display(),
        ),
    );

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "ops_save_note", json!({"note": "hello-sqlite"}))]),
        reply_text("all-saved"),
    ]));
    let cli = AgentCli::try_parse_from([
        "imp",
        "--config",
        cfg.to_str().unwrap(),
        "--output-format",
        "jsonl",
        "run",
        "-p",
        "run /ops-check",
    ])
    .unwrap();
    impromptu_store::seed_store_owner_path(&db, "human:owner").unwrap();
    let m = model.clone();
    Agent::default()
        .with_cli(cli)
        .hook(move |ctx| { ctx.set_model(m); })
        .run()
        .await
        .unwrap();

    let store = impromptu_store::open_store_path(&db).unwrap();
    let row = store.raw_table_get("ops_notes", "n1").unwrap().expect("ops_notes row");
    assert_eq!(row.columns["body"], "hello-sqlite".into());
    assert!(store.raw_table_get("oop_widgets", "ops:ops-card").unwrap().is_some());
    assert!(store.raw_table_get("oop_layouts", "ops:ops").unwrap().is_some());
    let sk = read_agent_skills_state(&store, "oop-agent", None).unwrap().unwrap();
    assert!(sk.available.iter().any(|e| e.name == "ops-check"));

    // Reserved Store tables (e.g. `nodes`, `oop_widgets`) must be rejected by ensure_tables.
    let bad_dir = tmp.path().join("plugs/bad_tbl");
    write_file(
        &bad_dir.join("plugin.toml"),
        r#"
name = "bad_tbl"
[[tables]]
name = "nodes"
primary_key = "id"
[[tables.columns]]
name = "id"
type = "text"
"#,
    );
    let bad_cfg = tmp.path().join("bad_tbl.toml");
    write_file(
        &bad_cfg,
        &format!(
            "[store]\npath = \"{}\"\nprincipal = \"oop-agent\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.bad_tbl]\nallow = [\"tables\"]\n",
            db.display(),
            bad_dir.display()
        ),
    );
    let bad_cli = AgentCli::try_parse_from([
        "imp",
        "--config",
        bad_cfg.to_str().unwrap(),
        "--output-format",
        "jsonl",
        "run",
        "-p",
        "hi",
    ])
    .unwrap();
    let err = Agent::default()
        .with_cli(bad_cli)
        .hook(move |ctx| { ctx.set_model(model); })
        .run()
        .await
        .unwrap_err();
    assert!(err.contains("reserved Store table"), "unexpected err: {err}");
}

#[tokio::test]
async fn agent_conversation_boundary_separates_tape_thoughts_from_store_replies() {
    use common::{reply_calls, MockStep};
    use impromptu::REPLY_BOUNDARY_PROMPT;
    use impromptu_turn::{ModelReply, StreamChunk};
    use impromptu_swarm::{query_conversation, ConversationQuery};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("store.db");
    let cfg = tmp.path().join("agent.toml");
    write_file(
        &cfg,
        &format!(
            "[store]\npath = \"{}\"\nprincipal = \"w-conv\"\n\n{}\n",
            db.display(),
            oss_plugins_toml(&["tape"])
        ),
    );

    let model = Arc::new(MockModel::streamed(vec![
        MockStep {
            chunks: vec![
                (StreamChunk::Thought("private chain of thought".into()), Duration::ZERO),
                (StreamChunk::Text("internal streaming scratch".into()), Duration::ZERO),
            ],
            result: Some(reply_calls(vec![tc(
                "1",
                "store_reply",
                json!({
                    "body": "Explicit user-facing answer",
                    "to": ["human:owner"]
                }),
            )])),
            ..Default::default()
        },
        MockStep {
            result: Some(Ok(ModelReply { text: "turn complete".into(), ..Default::default() })),
            ..Default::default()
        },
    ]));

    let cli = AgentCli::try_parse_from([
        "agent",
        "--config",
        cfg.to_str().unwrap(),
        "--output-format",
        "jsonl",
        "run",
        "-p",
        "explain status",
    ])
    .unwrap();

    let m = model.clone();
    Agent::default()
        .with_cli(cli)
        .hook(move |ctx| { ctx.set_model(m); })
        .run()
        .await
        .unwrap();

    // Check system prompt & tool declarations registered by StoreAdapter + lifecycle.
    {
        let schemas = model.tool_schemas.lock().unwrap();
        assert!(schemas[0].iter().any(|t| t["name"] == "store_reply"), "missing store_reply tool");
        assert!(
            schemas[0].iter().any(|t| t["name"] == "store_conversation"),
            "missing store_conversation tool"
        );
    }
    let reqs = model.reqs();
    let sys_msg = reqs[0].iter().find(|m| m.role == "system").expect("system message");
    assert!(sys_msg.content.contains(REPLY_BOUNDARY_PROMPT));

    // Conversation messages contain ONLY the explicit `store_reply` message, zero internal
    // thoughts/chunks/tools.
    let store = impromptu_store::open_store_path(&db).unwrap();
    let msgs = query_conversation(&store, ConversationQuery::default()).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].author, "w-conv");
    assert_eq!(msgs[0].body, "Explicit user-facing answer");
    assert_eq!(msgs[0].to, vec!["human:owner"]);

    // TraceDb separately preserves internal `model.thought`, `model.chunk`, `tool.call`, and
    // `tool.done`.
    let mut tape_spec = impromptu::runtime::plugin_fs::load_plugins_from_roots(&[
        common::find_plugin_manifest("tape").parent().unwrap().to_path_buf(),
    ])
    .unwrap()
    .into_iter()
    .find(|s| s.name == "tape")
    .unwrap();
    tape_spec.callbacks.clear();
    tape_spec.env.insert("IMP_STORE_PATH".into(), db.display().to_string());
    let mut exec = impromptu_turn::plugin::ExecPlugins::from_specs(vec![tape_spec]);
    exec.prepare().await.unwrap();
    let proxy = exec.plugin_proxy("tape").unwrap();
    let traces_val = proxy
        .call_rpc(
            impromptu_tape::rpc::METHOD_TAPE_SINCE_SEQ,
            json!({"store_path": db.display().to_string(), "since_seq": 0, "agent_id": "w-conv", "limit": 50}),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    exec.shutdown().await;
    let trace_kinds: Vec<&str> = traces_val["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["kind"].as_str())
        .collect();
    assert!(trace_kinds.contains(&"model.thought"), "missing model.thought in {trace_kinds:?}");
    assert!(trace_kinds.contains(&"tool.call"), "missing tool.call in {trace_kinds:?}");
    assert!(trace_kinds.contains(&"tool.done"), "missing tool.done in {trace_kinds:?}");
    assert!(
        !msgs.iter().any(|m| m.body.contains("private chain of thought")
            || m.body.contains("internal streaming scratch")),
        "internal tape chatter leaked into user-facing conversation messages"
    );
}

#[tokio::test]
async fn cli_plugin_schema_command_parses_and_runs() {
    use impromptu::{
        execute_engine_command, EngineCommand, EngineRunOpts, OutputFormat, PkgCommand,
    };

    assert!(
        AgentCli::try_parse_from(["imp", "plugin", "schema"]).is_err(),
        "removed `imp plugin schema` alias must be rejected"
    );
    let cli = AgentCli::try_parse_from(["imp", "pkg", "schema"]).unwrap();
    assert!(matches!(cli.command, Some(EngineCommand::Pkg { command: PkgCommand::Schema })));
    Agent::default().with_cli(cli).run().await.unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = Context::default();
    let opts = EngineRunOpts {
        bin_name: "imp",
        dir: tmp.path(),
        cfg_path: None,
        session: "test",
        resume: None,
        fork: None,
        output_format: OutputFormat::Text,
        output_schema: None,
        verbose: false,
        has_bg: false,
        print_banner: false,
    };
    execute_engine_command(
        EngineCommand::Pkg { command: PkgCommand::Schema },
        &mut ctx,
        opts,
    )
    .await
    .unwrap();
}

#[tokio::test] // allow_core_test
async fn plugins_oop_skills_env_override_without_allow_keeps_callbacks_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let sk = tmp.path().join("sk");
    write_skill(&sk, "alpha-skill", "allowed-tools: [alpha_tool]\n");
    let cfg = tmp.path().join("cfg.toml");
    let skills_manifest = common::find_plugin_manifest("skills");
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.skills]\nallow = [\"events.blocking\", \"events.observe\"]\nallow_in_subagent = true\nenv = {{ IMP_TEST_SKILLS_ENV = \"1\" }}\n\n[skills]\npaths = [\"{}\"]\n",
            skills_manifest.display(),
            sk.display()
        ),
    )
    .unwrap();

    let model = Arc::new(MockModel::static_reply("ok"));
    let captured_sys = Arc::new(std::sync::Mutex::new(String::new()));
    let cap_sys2 = Arc::clone(&captured_sys);
    let m2 = Arc::clone(&model);
    let cli = AgentCli::try_parse_from([
        "agent",
        "--config",
        cfg.to_str().unwrap(),
        "--output-format",
        "json",
        "run",
        "-p",
        "use alpha-skill",
    ])
    .unwrap();
    Agent::new()
        .with_cli(cli)
        .hook(move |ctx| {
            ctx.set_model(m2);
            ctx.on("cap_sys", ["turn.done"], move |inp, _app| {
                *cap_sys2.lock().unwrap() = inp.turn_state().system_prompt;
                async { Ok(Output::default()) }
            });
        })
        .run()
        .await
        .unwrap();
    assert!(captured_sys.lock().unwrap().contains("alpha-skill"));
    let reqs = model.requests.lock().unwrap();
    assert!(reqs[0][0].content.contains("alpha-skill"));
}

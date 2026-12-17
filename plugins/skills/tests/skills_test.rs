//! Behavioral tests for `Skills`, `SkillsState`, `SkillSelection`, and loaders.

use impromptu_host::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
#[path = "../../../host/tests/common/mod.rs"]
mod common;

use common::MockModel;
use impromptu_host::plugin::{
    EventHandleResult, EventParams, HelloParams, HelloReply, HostContext, ShutdownParams,
    CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_host::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_host::{JsonSchema, ModelReply, TurnState as State};
use impromptu_skills::plugin::run_plugin_io;
use impromptu_skills::{
    attach_skills, load_skills_with_roots, match_turn_skills, parse_skill_markdown,
    render_skills_prompt, BundledSkills, SharedDecision, SharedDecisions, Skill, SkillSelection,
    SkillTurnUsage, Skills, SkillsConfigState, SkillsState, SKILLS_PLUGIN_TOML,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::BufReader;

async fn attach_skills_oop(ctx: &mut Context, skills: Skills, cfg: Option<&Path>) {
    let cwd = std::env::current_dir().unwrap();
    let cfg_state = skills.to_config_state(
        cfg.map(Path::to_path_buf),
        ctx.trusted()
            .get("role")
            .and_then(Value::as_str)
            .map(str::to_string),
        Some(cwd.clone()),
    );
    ctx.plugin_state_insert(
        SkillsConfigState::KEY, serde_json::to_value(cfg_state).unwrap(),
    );
    let _ = skills.populate_state_in(ctx);
    let mut env = BTreeMap::new();
    if let Some(p) = cfg {
        env.insert("IMP_CONFIG_PATH".into(), p.to_string_lossy().into_owned());
    }
    let (spec, _) = impromptu_host::plugin::parse_plugin_manifest_str(
        "skills",
        &cwd,
        SKILLS_PLUGIN_TOML,
        Some(&impromptu_host::plugin::PluginPolicyConfig {
            enabled: Some(true),
            allow: Some(vec!["events.blocking".into()]),
            allow_in_subagent: Some(true),
            env,
            ..Default::default()
        }),
    )
    .unwrap();
    let mut oop = impromptu_host::plugin::ExecPlugins::from_specs(vec![spec]);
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
    Ok(ModelReply {
        text: t.into(),
        ..Default::default()
    })
}
fn ok_c(n: &str) -> Result<ModelReply, String> {
    let calls = vec![serde_json::from_value(json!({"id":"1","name":n,"args":{}})).unwrap()];
    Ok(ModelReply {
        calls,
        ..Default::default()
    })
}
fn sv(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| (*s).to_owned()).collect()
}
fn sel(en: Option<&[&str]>, dis: &[&str]) -> SkillSelection {
    SkillSelection {
        enabled: en.map(sv),
        disabled: sv(dis),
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
struct VerdictOut {
    passed: bool,
    score: u32,
}

#[tokio::test] // allow_core_test
async fn skills_config_manifest_tools_reload_and_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let (cat, ws, gdir) = (
        tmp.path().join("cat"),
        tmp.path().join("ws"),
        tmp.path().join("g"),
    );
    let sf = wsk(&cat, "safe", "---\nname: safe-reader\ndescription: Read-only\nallowed-tools: read_file\ntags: [\"rust\"]\n---\nUse read_file.");
    wsk(
        &cat,
        "excluded",
        "---\nname: excluded\ndescription: Filtered\n---\nExcluded",
    );
    wsk(&cat, "manual", "---\nname: manual-only\ndescription: User\nuser-invoked: true\nallowed-tools: grep\n---\nManual body.");
    wsk(&gdir, "c", "---\nname: c\ndescription: C\n---\nC body.");
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\n",
            cat.display()
        ),
    )
    .unwrap();

    let mut ctx = mctx(
        vec![ok_c("run_shell_command"), ok_t("Blocked")],
        &["read_file", "run_shell_command"],
    );
    ctx.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    attach_skills_oop(&mut ctx, Skills::default(), Some(&cfg)).await;
    let policy = impromptu_services::ToolPolicy::default();
    let fp = policy.clone();
    ctx.tool(
        impromptu_core::Func::on("tool_policy.filter", ["turn.start"], move |inp, _app| {
            let p = fp.clone();
            async move {
                let cur = inp.turn_state();
            let Some(allow) = p.filter_tool_names(&cur) else {
                    return Ok(Output::default());
                };
                let mut next = cur;
                next.apply_patch(impromptu_host::StatePatch {
                    allow_tools: Some(allow),
                    ..Default::default()
                });
                Ok(Output::default().with_next(next))
            }
        })
        .with_priority(10),
    );
    ctx.func(
        impromptu_core::Func::on("tool_policy", ["tool.call"], move |inp, _app| {
            let p = policy.clone();
            async move {
                let tc = inp.parse::<impromptu_host::ToolCall>()?;
                p.check_call(&inp.turn_state(), &tc)?;
                Ok(Output::default())
            }
        })
        .with_priority(-100),
    );
    let st = run_ext(ctx, "try shell").await;
    assert!(st.system_prompt.contains("safe-reader: Read-only"));
    assert!(st
        .messages
        .iter()
        .find(|m| !m.results.is_empty())
        .unwrap()
        .results[0]
        .output
        .as_deref()
        .unwrap_err()
        .contains("blocked by"));
    assert_eq!(
        serde_json::from_value::<SkillsState>(st.plugin_state[SkillsState::KEY].clone())
            .unwrap()
            .loaded_count,
        3
    );
    std::fs::remove_file(&sf).unwrap();
    let mut ctx_reload = mctx(vec![ok_t("Reloaded")], &["read_file", "run_shell_command"]);
    ctx_reload.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    attach_skills_oop(&mut ctx_reload, Skills::default(), Some(&cfg)).await;
    let st_reload = run_ext(ctx_reload, "check reload").await;
    assert_eq!(
        serde_json::from_value::<SkillsState>(st_reload.plugin_state[SkillsState::KEY].clone())
            .unwrap()
            .loaded_count,
        2
    );

    let reply = Ok(ModelReply {
        calls: vec![serde_json::from_value(
            json!({"id":"r1","name":"return_output","args":{"passed":true,"score":100}}),
        )
        .unwrap()],
        ..Default::default()
    });
    let mut sctx = mctx(vec![reply], &["read_file"]);
    sctx.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    attach_skills_oop(&mut sctx, Skills::default(), Some(&cfg)).await;
    let policy = impromptu_services::ToolPolicy::default();
    let fp = policy.clone();
    sctx.tool(
        impromptu_core::Func::on("tool_policy.filter", ["turn.start"], move |inp, _app| {
            let p = fp.clone();
            async move {
                let cur = inp.turn_state();
            let Some(allow) = p.filter_tool_names(&cur) else {
                    return Ok(Output::default());
                };
                let mut next = cur;
                next.apply_patch(impromptu_host::StatePatch {
                    allow_tools: Some(allow),
                    ..Default::default()
                });
                Ok(Output::default().with_next(next))
            }
        })
        .with_priority(10),
    );
    sctx.on("tool_policy", ["tool.call"], move |inp, _app| {
        let p = policy.clone();
        async move {
            let tc = inp.parse::<impromptu_host::ToolCall>()?;
            p.check_call(&inp.turn_state(), &tc)?;
            Ok(Output::default())
        }
    });
    let got_verdict = Arc::new(Mutex::new(None::<VerdictOut>));
    let gv2 = Arc::clone(&got_verdict);
    sctx.tool(Func::tool_typed::<VerdictOut, _, _>("return_output", "Return verdict", move |v: VerdictOut, _| {
        let gv2 = Arc::clone(&gv2);
        async move {
            *gv2.lock().unwrap() = Some(v);
            Ok(Output::text("ok"))
        }
    }));
    let _ = run_ext(sctx, "check").await;
    assert_eq!(
        got_verdict.lock().unwrap().take(),
        Some(VerdictOut {
            passed: true,
            score: 100
        })
    );
    let many: Vec<Skill> = (0..90)
        .map(|i| Skill {
            name: format!("s-{i:03}"),
            path: format!("/tmp/s{i}/SKILL.md").into(),
            description: "long ".repeat(50),
            ..Default::default()
        })
        .collect();
    assert!(render_skills_prompt(&many).lines().all(|l| l.len() < 260));

    let af = wsk(&cat, "alpha", "---\nname: alpha\ndescription: Static\nallowed-tools: a_tool\ntags: [\"rust\"]\n---\nStatic body");
    wsk(&ws, ".agents/skills/alpha", "---\nname: alpha\ndescription: WS alpha\nallowed-tools: b_tool\ntags: [\"rust\"]\n---\nWS body");
    let manifest = tmp.path().join("skills.jsonc");
    std::fs::write(&manifest, r#"{ // JSON5
        skills: [{ path: "//cat/", include_only: ["alpha", "manual-only", "excluded"], exclude: ["excluded"] }] }"#).unwrap();
    let roots = vec![("//cat/", cat.as_path())];
    let loaded = load_skills_with_roots(&manifest, &roots);
    assert_eq!(
        loaded.iter().map(|s| &*s.name).collect::<Vec<_>>(),
        ["alpha", "manual-only"]
    );
    assert!(parse_skill_markdown(ws.join("bad.md"), "no frontmatter").is_err());
    assert_eq!(
        match_turn_skills(&loaded, "check rust and /manual-only").len(),
        2
    );
    assert!(match_turn_skills(&loaded, "rustacean manual-only").is_empty());
    let sk = Skills {
        paths: vec![manifest.to_string_lossy().into()],
        roots: vec![("//cat/".into(), cat.clone())],
        workspace: Some(ws.clone()),
        ..Default::default()
    };
    let mut ctx2 = mctx(vec![ok_t("Done")], &[]);
    attach_skills_oop(&mut ctx2, sk, None).await;
    let st2 = run_ext(ctx2, "fix rust with /manual-only").await;
    assert!(
        st2.system_prompt.contains("WS alpha")
            && !st2.system_prompt.contains("Manual body")
            && !st2.system_prompt.contains("Static")
    );
    assert!(st2.messages.iter().any(|m| {
        m.role == "user"
            && m.content
                .contains("<skill_hint name=\"alpha\" trigger=\"auto_tag\"")
            && m.content
                .contains("<skill_hint name=\"manual-only\" trigger=\"user_slash\" path=")
            && !m.content.contains("Manual body")
    }));
    std::fs::write(&af, "---\nname: alpha\ndescription: V2\n---\nV2").unwrap();
    assert_eq!(
        load_skills_with_roots(&manifest, &roots)[0].description,
        "V2"
    );

    assert!(
        sel(None, &["b"]).is_enabled("a")
            && !sel(None, &["b"]).is_enabled("b")
            && !sel(Some(&["a", "b"]), &["b"]).is_enabled("b")
    );
    let shared = Arc::new(Mutex::new(sel(None, &["manual-only"])));
    let sh2 = Arc::clone(&shared);
    let mock = Arc::new(MockModel::scripted(vec![
        ok_c("a_tool"),
        ok_t("T1"),
        ok_t("T2"),
    ]));
    let rsk = Skills {
        paths: vec![cat.to_string_lossy().into()],
        workspace: Some(ws),
        enforce_allowed_tools: Some(true),
        ..Default::default()
    };
    let mut rctx = Context::with_model(mock.clone());
    impromptu_turn::Turn::default().register(&mut rctx);
    rctx.set_system_prompt("BASE");
    for n in ["a_tool", "b_tool"] {
        rctx.tool(Func::tool(json!({"name": n, "description": n, "parameters": {"type": "OBJECT", "properties": {}}}), |_| async { Ok(Output::text("ok")) }));
    }
    rctx.tool(
        Func::on(SkillSelection::KEY, ["turn.start"], move |_, _| {
            let s = sh2.lock().unwrap().clone();
            async move { Ok(Output::default().with_plugin_state(SkillSelection::KEY, &s)) }
        })
        .with_priority(-10),
    );
    rctx.plugin_state_insert(BundledSkills::KEY, json!({"paths": [&gdir]}));
    attach_skills_oop(&mut rctx, rsk.clone(), None).await;
    assert!(rsk.discover(&rctx).unwrap().iter().any(|s| s.name == "c"));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    rctx.on("td", ["turn.done"], move |_, _| {
        let tx = tx.clone();
        async move {
            let _ = tx.send(());
            Ok(Output::default())
        }
    });
    rctx.source(move |sink, _| {
        let (rx, shared) = (rx.clone(), shared.clone());
        async move {
            for next in [sel(Some(&["c"]), &[]), sel(Some(&["c"]), &[])] {
                sink.push(Event::new(
                    "external",
                    json!({"source":"cli","text":"rust"}),
                ));
                rx.lock().await.recv().await.unwrap();
                *shared.lock().unwrap() = next;
            }
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    rctx.run().await.unwrap();
    {
        let reqs = mock.requests.lock().unwrap();
        let schemas = mock.tool_schemas.lock().unwrap();
        let sys = |i: usize| {
            reqs[i]
                .iter()
                .filter(|m| m.role == "system")
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(sys(0).contains("c: C") && !sys(0).contains("manual-only"));
        assert_eq!(sys(2), sys(0));
        assert_eq!(schemas[2], schemas[0]);
        assert!(reqs[2].iter().any(|m| {
            m.role == "user"
                && m.content.contains("<skills_delta disabled=")
                && m.content.contains("alpha")
        }));
    }

    let bad = tmp.path().join("bad.toml");
    std::fs::write(&bad, "[skills]\npaths = 123\n").unwrap();
    let mut bctx = mctx(vec![], &[]);
    bctx.set_trusted("config_path", bad.to_string_lossy().into_owned());
    attach_skills_oop(&mut bctx, Skills::default(), Some(&bad)).await;
    bctx.source(|s, _| async move {
        s.push(Event::new(
            "external",
            json!({"source": "cli", "text": "hi"}),
        ));
        s.push(Event::new("shutdown", Value::Null));
    });
    let err = bctx.run().await.unwrap_err();
    assert!(
        err.contains("turn denied:")
            && err.contains("invalid [skills]")
            && bctx
                .turn_state()
                .messages
                .last()
                .unwrap()
                .content
                .contains("invalid [skills]")
    );

    let mut lazy_ctx = mctx(vec![ok_t("ok")], &[]);
    if lazy_ctx.plugin_state_get(SkillSelection::KEY).is_none() {
        lazy_ctx.plugin_state_insert(SkillSelection::KEY, json!({"enabled": "malformed"}));
    }
    attach_skills_oop(
        &mut lazy_ctx,
        Skills {
            paths: vec![cat.to_string_lossy().into()],
            ..Default::default()
        },
        None,
    )
    .await;
    assert_eq!(
        run_ext(lazy_ctx, "hi")
            .await
            .messages
            .last()
            .unwrap()
            .content,
        "ok"
    );

    let published = Arc::new(Mutex::new(Vec::new()));
    let pub_c = Arc::clone(&published);
    let mut actx = mctx(vec![ok_t("done")], &[]);
    let sel_v = serde_json::to_value(sel(Some(&["c"]), &[])).unwrap();
    let sel_v2 = sel_v.clone();
    attach_skills(
        &mut actx,
        Some(sel_v),
        move || {
            let v = sel_v2.clone();
            async move { Some(v) }
        },
        move |v| {
            pub_c.lock().unwrap().push(v);
            async { true }
        },
    );
    attach_skills_oop(
        &mut actx,
        Skills {
            paths: vec![cat.to_string_lossy().into()],
            ..Default::default()
        },
        None,
    )
    .await;
    let _ = run_ext(actx, "hi").await;
    assert_eq!(published.lock().unwrap().len(), 1);

    let r_dir = tmp.path().join("role_sk");
    wsk(
        &r_dir,
        "r-only",
        "---\nname: r-only\ndescription: Role skill\n---\nRBODY",
    );
    let r_cfg = tmp.path().join("role_sk.toml");
    std::fs::write(&r_cfg, "[roles.worker]\nskills = [\"role_sk\"]\n").unwrap();
    let mut r_ctx = Context::default();
    impromptu_turn::Turn::default().register(&mut r_ctx);
    r_ctx.set_trusted("config_path", r_cfg.to_string_lossy().into_owned());
    r_ctx.set_trusted("role", "worker");
    let disc = Skills::default().discover(&r_ctx).unwrap();
    assert!(disc.iter().any(|s| s.name == "r-only"));
}

#[tokio::test] // allow_core_test
async fn skill_provenance_turn_triggers_and_attach_dedup() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg_dir, fb_dir, role_dir, ws_dir, ov_dir) = (
        tmp.path().join("cfg_sk"),
        tmp.path().join("fb_sk"),
        tmp.path().join("role_sk"),
        tmp.path().join("ws"),
        tmp.path().join("ov_sk"),
    );
    wsk(
        &cfg_dir,
        "from-cfg",
        "---\nname: from-cfg\ndescription: Cfg\n---\nCFG_BODY",
    );
    wsk(
        &cfg_dir,
        "overridden",
        "---\nname: overridden\ndescription: Old\n---\nOLD_BODY",
    );
    wsk(
        &ws_dir.join("skills"),
        "overridden",
        "---\nname: overridden\ndescription: New\ntags: [ws_tag]\n---\nWS_BODY",
    );
    wsk(
        &role_dir,
        "role-sk",
        "---\nname: role-sk\ndescription: Role\nuser_invocable: true\n---\nROLE_BODY",
    );
    wsk(
        &fb_dir,
        "fb-sk",
        "---\nname: fb-sk\ndescription: FB\n---\nFB_BODY",
    );
    wsk(
        &ov_dir,
        "ov-sk",
        "---\nname: ov-sk\ndescription: OV\n---\nOV_BODY",
    );
    let manifest = tmp.path().join("skills.json");
    std::fs::write(
        &manifest,
        json!({"skills": [ov_dir.display().to_string()]}).to_string(),
    )
    .unwrap();

    let cfg = tmp.path().join("c.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\npaths = [\"{}\"]\n[roles.worker]\nskills = [\"{}\"]\n",
            cfg_dir.display(),
            role_dir.display()
        ),
    )
    .unwrap();

    // 1. Verify config + role + workspace origins & trigger modes (auto_name, user_slash, auto_tag),
    // and verify Turn 2 with different turn_usage does NOT re-trigger attach_skills catalog sync.
    let mut c1 = mctx(vec![ok_t("t1"), ok_t("t2")], &[]);
    c1.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    c1.set_trusted("role", "worker");
    let meta_calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mc2 = Arc::clone(&meta_calls);
    attach_skills(
        &mut c1,
        None,
        || async { None },
        move |v| {
            mc2.lock().unwrap().push(v);
            async { true }
        },
    );
    let turns = Arc::new(Mutex::new(Vec::<SkillsState>::new()));
    let t_cap = Arc::clone(&turns);
    c1.on("cap", ["turn.done"], move |inp, _app| {
        if let Ok(st) =
            serde_json::from_value::<SkillsState>(inp.turn_state().plugin_state[SkillsState::KEY].clone())
        {
            t_cap.lock().unwrap().push(st);
        }
        async { Ok(Output::default()) }
    });
    attach_skills_oop(
        &mut c1,
        Skills {
            workspace: Some(ws_dir.clone()),
            ..Default::default()
        },
        Some(&cfg),
    )
    .await;
    c1.source(|s, _| async move {
        s.push(Event::new(
            "external",
            json!({"source": "cli", "text": "use from-cfg and /role-sk and ws_tag"}),
        ));
        s.push(Event::new(
            "external",
            json!({"source": "cli", "text": "just hi"}),
        ));
        s.push(Event::new("shutdown", Value::Null));
    });
    c1.run().await.unwrap();
    let captured = turns.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    let st1 = &captured[0];
    assert_eq!(st1.origin_counts.get("config").copied(), Some(1));
    assert_eq!(st1.origin_counts.get("workspace").copied(), Some(1));
    assert_eq!(st1.origin_counts.get("role").copied(), Some(1));
    let by_name = |n: &str| -> SkillTurnUsage {
        st1.turn_usage.iter().find(|u| u.name == n).unwrap().clone()
    };
    assert_eq!(
        (
            by_name("from-cfg").origin.as_str(),
            by_name("from-cfg").trigger.as_str()
        ),
        ("config", "auto_name")
    );
    assert_eq!(
        (
            by_name("role-sk").origin.as_str(),
            by_name("role-sk").trigger.as_str()
        ),
        ("role", "user_slash")
    );
    assert_eq!(
        (
            by_name("overridden").origin.as_str(),
            by_name("overridden").trigger.as_str()
        ),
        ("workspace", "auto_tag")
    );
    assert_eq!(by_name("overridden").mode, "hinted");
    assert!(captured[1].turn_usage.is_empty());
    assert_eq!(meta_calls.lock().unwrap().len(), 1);

    // 2. Verify override manifest provenance (`via` = manifest path) and fallback provenance + user_dollar.
    let mut ov_ctx = mctx(vec![ok_t("ok")], &[]);
    attach_skills_oop(
        &mut ov_ctx,
        Skills {
            paths: vec![manifest.to_string_lossy().into()],
            fallback_paths: vec![fb_dir.clone()],
            ..Default::default()
        },
        None,
    )
    .await;
    let ov_st_raw = run_ext(ov_ctx, "please run $ov-sk").await;
    let ov_st: SkillsState =
        serde_json::from_value(ov_st_raw.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(ov_st.turn_usage.len(), 1);
    assert_eq!(ov_st.turn_usage[0].origin, "override");
    assert_eq!(ov_st.turn_usage[0].trigger, "user_dollar");
    assert_eq!(
        ov_st.turn_usage[0].via.as_deref(),
        Some(manifest.to_string_lossy().as_ref())
    );

    let mut fb_ctx = mctx(vec![ok_t("ok")], &[]);
    attach_skills_oop(
        &mut fb_ctx,
        Skills {
            fallback_paths: vec![fb_dir],
            ..Default::default()
        },
        None,
    )
    .await;
    let fb_st_raw = run_ext(fb_ctx, "run fb-sk").await;
    let fb_st: SkillsState =
        serde_json::from_value(fb_st_raw.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(fb_st.turn_usage[0].origin, "fallback");
}

#[tokio::test] // allow_core_test
async fn dynamic_skill_paths_closure_seam_works_without_store() {
    use impromptu_skills::{
        attach_skill_paths, validate_and_discover_skill_path, DynamicSkillPaths,
    };

    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg_sk");
    let dyn_dir = tmp.path().join("dyn_sk");
    let bad_dir = tmp.path().join("empty_sk");
    std::fs::create_dir_all(&bad_dir).unwrap();
    wsk(
        &cfg_dir,
        "cfg-one",
        "---\nname: cfg-one\ndescription: Cfg One\n---\nCFG_ONE",
    );
    wsk(
        &dyn_dir,
        "dyn-two",
        "---\nname: dyn-two\ndescription: Dyn Two\n---\nDYN_TWO",
    );

    let cfg = tmp.path().join("c.toml");
    std::fs::write(
        &cfg,
        format!("[skills]\npaths = [\"{}\"]\n", cfg_dir.display()),
    )
    .unwrap();

    assert!(validate_and_discover_skill_path(bad_dir.to_str().unwrap(), Some(&cfg)).is_err());
    assert!(validate_and_discover_skill_path("/nonexistent/skills/path", Some(&cfg)).is_err());
    let (dyn_canon, dyn_skills) =
        validate_and_discover_skill_path(dyn_dir.to_str().unwrap(), Some(&cfg)).unwrap();
    assert_eq!(
        dyn_skills
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["dyn-two"]
    );

    let cfg_canon = std::fs::canonicalize(&cfg_dir).unwrap();
    let dyn_paths = DynamicSkillPaths {
        paths: vec![dyn_canon.display().to_string()],
        disabled_paths: vec![cfg_canon.display().to_string()],
    };
    let init = serde_json::to_value(&dyn_paths).unwrap();
    let init_r = init.clone();

    let mut ctx = mctx(vec![ok_t("ok")], &[]);
    ctx.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    attach_skill_paths(&mut ctx, Some(init), move || {
        let v = init_r.clone();
        async move { Some(v) }
    });
    attach_skills_oop(&mut ctx, Skills::default(), Some(&cfg)).await;
    let st = run_ext(ctx, "hello").await;
    let ss: SkillsState =
        serde_json::from_value(st.plugin_state[SkillsState::KEY].clone()).unwrap();
    let names: Vec<&str> = ss.available.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["dyn-two"]);
}

#[tokio::test] // allow_core_test
async fn locked_tools_respects_glob_patterns_and_empty_frozen_allowlist() {
    async fn run_case(turn1_skill: (&str, &str), turn2_skill: (&str, &str)) {
        let tmp = tempfile::tempdir().unwrap();
        let cat = tmp.path().join("cat");
        wsk(&cat, turn1_skill.0, turn1_skill.1);
        wsk(&cat, turn2_skill.0, turn2_skill.1);
        let cfg = tmp.path().join("cfg.toml");
        std::fs::write(
            &cfg,
            format!(
                "[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\n",
                cat.display()
            ),
        )
        .unwrap();

        let mock = Arc::new(MockModel::scripted(vec![ok_t("T1"), ok_t("T2")]));
        let mut ctx = Context::with_model(mock.clone());
        impromptu_turn::Turn::default().register(&mut ctx);
        ctx.set_trusted("config_path", cfg.to_string_lossy().into_owned());
        let enable_second = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&enable_second);
        let first_name = turn1_skill.0.to_string();
        ctx.tool(
            Func::on(SkillSelection::KEY, ["turn.start"], move |_, _| {
                let sel_v = if flag.load(std::sync::atomic::Ordering::SeqCst) {
                    sel(None, &[])
                } else {
                    sel(Some(&[first_name.as_str()]), &[])
                };
                async move { Ok(Output::default().with_plugin_state(SkillSelection::KEY, &sel_v)) }
            })
            .with_priority(-10),
        );
        attach_skills_oop(&mut ctx, Skills::default(), Some(&cfg)).await;

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        ctx.on("td", ["turn.done"], move |_, _| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(());
                Ok(Output::default())
            }
        });
        let flag_src = Arc::clone(&enable_second);
        let second_name = turn2_skill.0.to_string();
        ctx.source(move |sink, _| {
            let (rx, flag_src, second_name) =
                (Arc::clone(&rx), Arc::clone(&flag_src), second_name.clone());
            async move {
                sink.push(Event::new(
                    "external",
                    json!({"source": "cli", "text": "hello"}),
                ));
                rx.lock().await.recv().await.unwrap();
                flag_src.store(true, std::sync::atomic::Ordering::SeqCst);
                sink.push(Event::new(
                    "external",
                    json!({"source": "cli", "text": format!("use /{second_name}")}),
                ));
                rx.lock().await.recv().await.unwrap();
                sink.push(Event::new("shutdown", Value::Null));
            }
        });
        ctx.run().await.unwrap();

        let reqs = mock.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let notes: String = reqs[1]
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            notes.contains("<skills_delta"),
            "expected delta note in {notes:?}"
        );
        assert!(
            notes.contains("<skill_hint"),
            "expected skill hint in {notes:?}"
        );
        assert!(
            !notes.contains("locked_tools"),
            "unexpected locked_tools in {notes:?}"
        );
        assert!(
            !notes.contains("stay locked"),
            "unexpected lock note in {notes:?}"
        );
    }

    // Case 1: glob `read_*` covers `read_file` on newly enabled/matched skill.
    run_case(
        (
            "reader",
            "---\nname: reader\ndescription: Read\nallowed-tools: [read_*]\n---\nBODY",
        ),
        (
            "opener",
            "---\nname: opener\ndescription: Open\nallowed-tools: [read_file]\n---\nBODY",
        ),
    )
    .await;

    // Case 2: empty frozen allowlist (`plain` has no allowed-tools) enforces nothing.
    run_case(
        ("plain", "---\nname: plain\ndescription: Plain\n---\nBODY"),
        (
            "runner",
            "---\nname: runner\ndescription: Run\nallowed-tools: [run_shell_command]\n---\nBODY",
        ),
    )
    .await;
}

#[test] // allow_core_test
fn skills_manifest_inherits_entries_toml_and_follows_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let extra = tmp.path().join("extra");
    let agents_store = tmp.path().join("agents_store");
    wsk(
        &root,
        "alpha",
        "---\nname: alpha\ndescription: Alpha\n---\nA",
    );
    wsk(&root, "beta", "---\nname: beta\ndescription: Beta\n---\nB");
    wsk(
        &extra,
        "gamma",
        "---\nname: gamma\ndescription: Gamma\n---\nG",
    );
    wsk(
        &extra,
        "delta",
        "---\nname: delta\ndescription: Delta\n---\nD",
    );
    let linked_file = wsk(
        &agents_store,
        "linked-file",
        "---\nname: linked-file-skill\ndescription: Linked file\n---\nLF",
    );
    let linked_dir = agents_store.join("linked-dir");
    std::fs::create_dir_all(&linked_dir).unwrap();
    std::fs::write(
        linked_dir.join("SKILL.md"),
        "---\nname: linked-dir-skill\ndescription: Linked dir\n---\nLD",
    )
    .unwrap();

    #[cfg(unix)]
    {
        std::fs::create_dir_all(root.join("linked_file")).unwrap();
        std::os::unix::fs::symlink(&linked_file, root.join("linked_file/SKILL.md")).unwrap();
        std::os::unix::fs::symlink(&linked_dir, root.join("linked_dir")).unwrap();
    }

    let base_toml = tmp.path().join("base.toml");
    std::fs::write(
        &base_toml,
        format!("entries = [\"{}\"]\nexclude = [\"beta\"]\n", root.display()),
    )
    .unwrap();
    let main_json = tmp.path().join("main.jsonc");
    std::fs::write(
        &main_json,
        format!(
            "{{ inherits: [\"base.toml\"], skills: [{{ path: \"{}\", include_only: [\"gamma\"] }}] }}",
            extra.display()
        ),
    )
    .unwrap();

    let names: Vec<String> = impromptu_skills::load_skills(&main_json)
        .into_iter()
        .map(|s| s.name)
        .collect();
    #[cfg(unix)]
    assert_eq!(
        names,
        vec!["alpha", "linked-dir-skill", "linked-file-skill", "gamma"]
    );
    #[cfg(not(unix))]
    assert_eq!(names, vec!["alpha", "gamma"]);
}

#[tokio::test] // allow_core_test
async fn skills_ndjson_protocol_handshake_app_start_and_turn_start() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    wsk(
        &ws,
        "skills/proto-skill",
        "---\nname: proto-skill\ndescription: Proto\ntags: [proto]\n---\nPROTO_BODY",
    );
    std::fs::write(ws.join("AGENTS.md"), "# Repo Rules\nAlways test proto.\n").unwrap();

    let (agent_read, plugin_write) = tokio::io::duplex(8192);
    let (plugin_read, agent_write) = tokio::io::duplex(8192);
    let srv = tokio::spawn(async move { run_plugin_io(plugin_read, plugin_write).await });
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, RpcRegistry::new());

    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.name.as_deref(), Some("skills"));

    let mut st = State::default();
    let cfg_state = SkillsConfigState {
        workspace: Some(ws.clone()),
        cwd: Some(ws.clone()),
        ..Default::default()
    };
    st.plugin_state.insert(
        SkillsConfigState::KEY.into(),
        serde_json::to_value(cfg_state).unwrap(),
    );

    let app_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({}),
                state: Some(serde_json::to_value(&st).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let app_patch = app_res.patch.expect("expected app.start patch");
    assert!(app_patch
        .append_system
        .as_deref()
        .unwrap_or("")
        .contains("Always test proto."));
    st.apply_patch(app_patch);

    let turn_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "use proto", "cwd": ws.display().to_string()}),
                state: Some(serde_json::to_value(&st).unwrap()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let turn_patch = turn_res.patch.expect("expected turn.start patch");
    assert!(turn_patch
        .append_system
        .as_deref()
        .unwrap_or("")
        .contains("proto-skill: Proto"));
    assert!(turn_patch
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skill_hint name=\"proto-skill\"")));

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

#[test] // allow_core_test
fn skills_widget_has_search_agent_selector_and_clean_plurals() {
    let js = include_str!("../assets/dist/widget.js");
    assert!(js.contains("data-skills-filter"));
    assert!(js.contains("data-skills-agent-select"));
    assert!(js.contains("imp-skills-widget-css"));
    assert!(js.contains("min-height: 180px"));
    assert!(js.contains("data-skills-paths-details"));
    assert!(js.contains("skills-open-settings"));
    assert!(!js.contains("skill(s)"));
    assert!(!js.contains("path(s)"));
}

#[test] // allow_core_test
fn skills_widget_modal_layout_height_and_collapsed_paths_cdp() {
    if !std::path::Path::new("/usr/bin/google-chrome").exists() {
        return;
    }
    let widget_js = include_str!("../assets/dist/widget.js");
    let dir = tempfile::tempdir().unwrap();
    let js_path = dir.path().join("widget.js");
    std::fs::write(&js_path, widget_js).unwrap();
    let html_path = dir.path().join("harness.html");
    std::fs::write(
        &html_path,
        r#"<!doctype html><html><head><meta charset="utf-8"><style>
        .pane-body { width: 680px; height: 420px; display: flex; flex-direction: column; overflow: auto; }
        </style></head><body><div class="pane-body" id="host"></div>
        <script>
        window.IMP = {
          state: () => ({
            agents: [{ id: 'lead', status: 'idle' }],
            skills: [
              { name: 'verify', description: 'Verify stages', source: 'builtin' },
              { name: 'review', description: 'Review diff', source: 'builtin' },
              { name: 'develop', description: 'Develop feature', source: 'builtin' },
            ],
            agent_skills: ['verify','review','develop'].map((s) => ({ id: 'lead:'+s, agent: 'lead', skill: s, enabled: true, override_state: 'enabled', version: 1 })),
            skill_paths: [{ path: '/tmp/skills', source: 'ui', skills_count: 3, enabled: true }],
          }),
          fmtNumber: (n) => String(n),
          agentRole: (a) => (a && a.role) || 'worker',
          el: (tag, attrs = {}, ...children) => {
            const e = document.createElement(tag);
            for (const [k, v] of Object.entries(attrs || {})) {
              if (k === 'class') e.className = String(v);
              else if (v !== undefined && v !== null && v !== false) e.setAttribute(k, String(v));
            }
            for (const c of children) e.append(c);
            return e;
          },
          ui: () => ({
            createBadge: (t) => window.IMP.el('span', {}, t),
            createChip: ({ label }) => window.IMP.el('button', {}, label),
            createToolbar: (left = [], right = []) => window.IMP.el('div', {}, ...left, ...right),
            createItemRow: ({ leading, tags = [], trailing, subtitle }) => window.IMP.el('div', {}, leading || '', ...tags, trailing || '', subtitle || ''),
            createStateCard: ({ title }) => window.IMP.el('div', {}, title || ''),
          }),
        };
        </script>
        <script src="widget.js"></script>
        <script>
        window.TMUX_WIDGETS.skills(document.getElementById('host'), { id: 'p1', kind: 'skills', spec: {} });
        </script></body></html>"#,
    )
    .unwrap();

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory() as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=900,700", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=4_000_000) as ws:
                await ws.send(json.dumps({"id": 1, "method": "Runtime.enable"}))
                await ws.recv()
                await asyncio.sleep(0.2)
                await ws.send(json.dumps({
                    "id": 2,
                    "method": "Runtime.evaluate",
                    "params": {
                        "expression": """(() => {
                            const list = document.querySelector('[data-skills-list="1"]');
                            const details = document.querySelector('[data-skills-paths-details="1"]');
                            return {
                                listH: list ? Math.round(list.getBoundingClientRect().height) : -1,
                                detailsOpen: details ? details.open : null,
                                settingsBtn: Boolean(document.querySelector('[data-action="skills-open-settings"]')),
                            };
                        })()""",
                        "returnByValue": True,
                    },
                }))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get("id") == 2:
                        res = msg["result"]["result"]["value"]
                        assert res["listH"] >= 180 and res["detailsOpen"] is False and res["settingsBtn"], res
                        return

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("file://{}", html_path.display());
    let out = std::process::Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(&url)
        .output()
        .unwrap();
    if out.status.code() == Some(77) {
        return;
    }
    assert!(
        out.status.success(),
        "Chrome Skills layout test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn load_skills_prunes_non_skill_subdirs_and_keeps_nested_skills() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("outer");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("SKILL.md"),
        "---\nname: outer-skill\ndescription: Outer\n---\nBody.",
    )
    .unwrap();
    wsk(
        &root,
        "_nested",
        "---\nname: inner-skill\ndescription: Inner\n---\nBody.",
    );
    for skip in [
        "evals/case1",
        "testdata/fixture",
        "references/docs",
        "assets/img",
        "scripts/bin",
        ".git/hooks",
        "target/debug",
        "node_modules/pkg",
        "__pycache__/mod",
    ] {
        wsk(
            &root,
            skip,
            &format!(
                "---\nname: skip-{}\ndescription: Skip\n---\nBody.",
                skip.replace('/', "-")
            ),
        );
    }
    let mut names: Vec<String> = impromptu_skills::load_skills(&root)
        .into_iter()
        .map(|s| s.name)
        .collect();
    names.sort();
    assert_eq!(names, vec!["inner-skill", "outer-skill"]);
}

#[tokio::test] // allow_core_test
async fn skills_plugin_toml_app_start_timeout_fails_open_and_does_not_wedge_downstream_startup() {
    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join("plugs/skills_slow");
    let sh = pdir.join("slow.sh");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(
        &sh,
        r#"#!/bin/sh
while IFS= read -r line; do
  req_id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"skills"}}\n' "$req_id"
      ;;
    *'"method":"event/handle"'*)
      sleep 1
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$req_id"
      ;;
    *'"method":"plugin/shutdown"'*)
      break
      ;;
  esac
done
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let (mut spec, _) = impromptu_host::plugin::parse_plugin_manifest_str(
        "skills",
        &pdir,
        SKILLS_PLUGIN_TOML,
        Some(&impromptu_host::plugin::PluginPolicyConfig {
            enabled: Some(true),
            allow: Some(vec!["events.blocking".into()]),
            ..Default::default()
        }),
    )
    .unwrap();
    let app_cb = spec
        .callbacks
        .iter_mut()
        .find(|c| c.pattern == "app.start")
        .expect("skills plugin.toml must declare app.start callback");
    let orig_timeout_ms = app_cb.timeout_ms;
    let orig_on_timeout = app_cb.on_timeout;
    // Use a fast 100ms timeout in test while preserving the parsed `on_timeout` behavior.
    app_cb.timeout_ms = Some(100);
    spec.cmd = vec!["/bin/sh".into(), sh.to_string_lossy().into_owned()];

    let mut oop = impromptu_host::plugin::ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();

    let mut ctx = mctx(vec![ok_t("ok")], &[]);
    oop.register(&mut ctx);
    let downstream_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dr = downstream_ran.clone();
    ctx.on("downstream.bridge", ["app.start"], move |_, _| {
        dr.store(true, std::sync::atomic::Ordering::SeqCst);
        async {
            Ok(Output { emit: vec![Event::new("bridge.ready", json!(true))], ..Default::default() })
        }
    });
    let ready_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rs = ready_seen.clone();
    ctx.on("bridge.ready_handler", ["bridge.ready"], move |_, _| {
        rs.store(true, std::sync::atomic::Ordering::SeqCst);
        async {
            Ok(Output { emit: vec![Event::new("shutdown", Value::Null)], ..Default::default() })
        }
    });
    // Keep source open (simulating fs/shell/net/supervisor sources) so if downstream.bridge
    // fails to run, ctx.run() would wedge forever unless timed out.
    ctx.source(|s, stop| async move {
        let _keep_alive = s;
        stop.cancelled().await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), ctx.run())
        .await
        .expect("agent event loop wedged without running downstream app.start handler")
        .unwrap();
    assert!(downstream_ran.load(std::sync::atomic::Ordering::SeqCst));
    assert!(ready_seen.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        orig_timeout_ms.is_some_and(|ms| ms >= 15_000),
        "skills app.start callback must declare an explicit timeout >= 15s, got {orig_timeout_ms:?}"
    );
    assert_eq!(
        orig_on_timeout,
        impromptu_host::plugin::OnTimeout::FailOpen,
        "skills app.start callback must fail_open on timeout"
    );
}

#[test]
fn skills_plugin_toml_declares_core_store_tables_access() {
    let dir = tempfile::tempdir().unwrap();
    let (spec, _) = impromptu_host::plugin::parse_plugin_manifest_str(
        "skills",
        dir.path(),
        SKILLS_PLUGIN_TOML,
        Some(&impromptu_host::plugin::PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("skills plugin.toml must parse cleanly");
    assert!(
        spec.allowed
            .allows(impromptu_host::plugin::Capability::Tables),
        "skills plugin.toml must allow 'tables' capability"
    );
    for table in ["skills", "role_skills", "agent_skills", "skill_paths"] {
        spec.check_table_access(table, false)
            .unwrap_or_else(|e| panic!("expected read access to {table}: {e}"));
        spec.check_table_access(table, true)
            .unwrap_or_else(|e| panic!("expected write access to {table}: {e}"));
    }
    let report = impromptu_services::check_plugin_contracts_with_producers(
        std::slice::from_ref(&spec),
        &[
            "app.start".into(),
            "turn.start".into(),
            "turn.done".into(),
            "compaction.done".into(),
            "tool.call".into(),
            "tool.done".into(),
        ],
    )
    .expect("contract check should succeed");
    assert!(report.errors.is_empty(), "errors={:?}", report.errors);
    assert!(report.warnings.is_empty(), "warnings={:?}", report.warnings);
    let tool_call_cb = spec
        .callbacks
        .iter()
        .find(|c| c.pattern == "tool.call")
        .expect("tool.call callback declared");
    assert_eq!(
        tool_call_cb.on_timeout,
        impromptu_host::plugin::OnTimeout::FailClosed
    );
}

#[test]
fn skills_watch_hot_reloads_valid_changes_and_rolls_back_on_broken_skill_md() {
    use impromptu_skills::watch::{validate_skill_markdown, SkillCatalogWatch, MAX_SKILL_MD_BYTES};

    let tmp = tempfile::tempdir().unwrap();
    let sk_root = tmp.path().join("skills");
    let sk_dir = sk_root.join("alpha");
    std::fs::create_dir_all(&sk_dir).unwrap();
    let sk_md = sk_dir.join("SKILL.md");

    // Validation rejects oversized files and traversal skill names.
    let too_big = format!(
        "---\nname: big\ndescription: x\n---\n{}",
        "a".repeat(MAX_SKILL_MD_BYTES + 1)
    );
    assert!(validate_skill_markdown(&sk_md, &too_big)
        .unwrap_err()
        .contains("byte limit"));
    assert!(
        validate_skill_markdown(&sk_md, "---\nname: ../escape\ndescription: x\n---\n").is_err()
    );
    assert!(validate_skill_markdown(&sk_md, "---\nname: bad/name\ndescription: x\n---\n").is_err());

    std::fs::write(
        &sk_md,
        "---\nname: alpha\ndescription: Version one\n---\nBody v1\n",
    )
    .unwrap();
    let watch = SkillCatalogWatch::new(vec![sk_root.clone()], None, std::time::Duration::ZERO);

    let snap1 = watch.poll();
    assert_eq!(snap1.generation, 1);
    assert_eq!(snap1.skills.len(), 1);
    assert_eq!(snap1.skills[0].skill.description, "Version one");
    assert!(!watch.rolled_back());
    assert!(watch.last_error().is_none());

    // Unchanged stat key returns cached snapshot without bumping generation.
    let snap1_cached = watch.poll();
    assert_eq!(snap1_cached.generation, 1);

    // Corrupt SKILL.md -> rolled_back=true, last_error set, last-known-good v1 retained.
    std::fs::write(&sk_md, "---\nname: [unclosed yaml\n").unwrap();
    let snap_err = watch.poll();
    assert!(watch.rolled_back());
    assert!(watch.last_error().is_some());
    assert_eq!(snap_err.generation, 1);
    assert_eq!(snap_err.skills[0].skill.description, "Version one");

    // Fix SKILL.md -> generation=2, Version two hot-reloaded, rolled_back cleared.
    std::fs::write(
        &sk_md,
        "---\nname: alpha\ndescription: Version two\n---\nBody v2\n",
    )
    .unwrap();
    let snap2 = watch.refresh_now();
    assert_eq!(snap2.generation, 2);
    assert_eq!(snap2.skills[0].skill.description, "Version two");
    assert!(!watch.rolled_back());
    assert!(watch.last_error().is_none());
}

#[test]
fn skills_keep_alive_turn_start_hot_reloads_and_rolls_back_atomically() {
    let tmp = tempfile::tempdir().unwrap();
    let sk_root = tmp.path().join("skills");
    let sk_dir = sk_root.join("alpha");
    std::fs::create_dir_all(&sk_dir).unwrap();
    let sk_md = sk_dir.join("SKILL.md");
    std::fs::write(
        &sk_md,
        "---\nname: alpha\ndescription: Initial v1\n---\nBody v1\n",
    )
    .unwrap();

    let cfg = tmp.path().join("cfg.toml");
    std::fs::write(
        &cfg,
        format!("[skills]\npaths = [\"{}\"]\n", sk_root.display()),
    )
    .unwrap();

    let mut state = impromptu_host::TurnState::default();
    state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg),
            ..Default::default()
        })
        .unwrap(),
    );

    let p0 = impromptu_skills::handle_app_start(&state, &json!({})).unwrap();
    for (k, v) in p0.plugin_state_patch {
        state.plugin_state.insert(k, v);
    }

    // Turn 1: lock session with v1.
    let p1 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    for (k, v) in p1.plugin_state_patch {
        state.plugin_state.insert(k, v);
    }
    let st1: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st1.reload_generation, 1);
    assert!(!st1.rolled_back);
    assert_eq!(st1.available[0].description, "Initial v1");

    // Corrupt SKILL.md mid-lifetime -> Turn 2 rolls back to v1 and emits <skills_reload_error> once.
    std::fs::write(&sk_md, "not valid frontmatter at all\n").unwrap();
    let p2 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    for (k, v) in &p2.plugin_state_patch {
        state.plugin_state.insert(k.clone(), v.clone());
    }
    let st2: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(st2.rolled_back);
    assert!(st2.reload_error.is_some());
    assert_eq!(st2.loaded_count, 1);
    assert_eq!(st2.available[0].description, "Initial v1");
    assert!(
        p2.append_messages.iter().any(|m| m
            .content
            .contains("<skills_reload_error rolled_back=\"true\"")),
        "expected rollback diagnostic, got {:?}",
        p2.append_messages
    );

    // Turn 3 with same error does not spam duplicate <skills_reload_error>.
    let p3 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    assert!(
        !p3.append_messages
            .iter()
            .any(|m| m.content.contains("<skills_reload_error")),
        "unexpected duplicate rollback diagnostic: {:?}",
        p3.append_messages
    );

    // Fix SKILL.md -> Turn 4 hot-reloads v2 cleanly and emits <skills_delta reloaded=.../>.
    std::fs::write(
        &sk_md,
        "---\nname: alpha\ndescription: Reloaded v2\n---\nBody v2\n",
    )
    .unwrap();
    let p4 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    for (k, v) in &p4.plugin_state_patch {
        state.plugin_state.insert(k.clone(), v.clone());
    }
    let st4: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(!st4.rolled_back);
    assert!(st4.reload_error.is_none());
    assert_eq!(st4.reload_generation, 2);
    assert_eq!(st4.available[0].description, "Reloaded v2");
    assert!(
        p4.append_messages
            .iter()
            .any(|m| m.content.contains("<skills_delta reloaded=\"alpha")),
        "expected reload delta, got {:?}",
        p4.append_messages
    );

    // Body-only edit (same name & description below `---`) + simultaneous new skill beta:
    // both `enabled="beta ..."` and `reloaded="alpha ..."` are emitted!
    std::fs::write(
        &sk_md,
        "---\nname: alpha\ndescription: Reloaded v2\n---\nBody v3 body-only change\n",
    )
    .unwrap();
    let beta_dir = sk_root.join("beta");
    std::fs::create_dir_all(&beta_dir).unwrap();
    std::fs::write(
        beta_dir.join("SKILL.md"),
        "---\nname: beta\ndescription: Beta skill\n---\nBeta body\n",
    )
    .unwrap();
    let p5 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    for (k, v) in &p5.plugin_state_patch {
        state.plugin_state.insert(k.clone(), v.clone());
    }
    let st5: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st5.reload_generation, 3);
    assert_eq!(st5.loaded_count, 2);
    assert!(
        p5.append_messages.iter().any(|m| {
            m.content.contains("<skills_delta ")
                && m.content.contains("enabled=\"beta")
                && m.content.contains("reloaded=\"alpha")
        }),
        "expected combined enabled + reloaded delta, got {:?}",
        p5.append_messages
    );
}

#[test]
fn skills_empty_turn1_rolls_back_and_upgraded_sync_seeds_last_good() {
    let tmp = tempfile::tempdir().unwrap();
    let sk_root = tmp.path().join("skills");
    std::fs::create_dir_all(&sk_root).unwrap();
    let cfg = tmp.path().join("cfg.toml");
    std::fs::write(
        &cfg,
        format!("[skills]\npaths = [\"{}\"]\n", sk_root.display()),
    )
    .unwrap();

    let mut state = impromptu_host::TurnState::default();
    state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg.clone()),
            ..Default::default()
        })
        .unwrap(),
    );

    // Turn 1 starts with 0 skills (empty directory).
    let p1 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hi"})).unwrap();
    for (k, v) in p1.plugin_state_patch {
        state.plugin_state.insert(k, v);
    }

    // Turn 2 introduces a broken SKILL.md -> rolls back to 0 skills with <skills_reload_error>.
    let bad_dir = sk_root.join("bad");
    std::fs::create_dir_all(&bad_dir).unwrap();
    std::fs::write(bad_dir.join("SKILL.md"), "not frontmatter\n").unwrap();
    let p2 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hi"})).unwrap();
    let st2: SkillsState =
        serde_json::from_value(p2.plugin_state_patch[SkillsState::KEY].clone()).unwrap();
    assert!(st2.rolled_back);
    assert_eq!(st2.loaded_count, 0);
    assert!(p2
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skills_reload_error")));

    // Upgraded SkillsSyncState without last_good_catalog persists seeded last_good_catalog.
    std::fs::write(
        bad_dir.join("SKILL.md"),
        "---\nname: good\ndescription: Seeded\n---\nBody\n",
    )
    .unwrap();
    let mut upgraded_state = impromptu_host::TurnState::default();
    upgraded_state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg),
            ..Default::default()
        })
        .unwrap(),
    );
    let mut map = BTreeMap::new();
    map.insert(
        "good".to_string(),
        Some(bad_dir.join("SKILL.md").display().to_string()),
    );
    let seeded_sync = impromptu_skills::sync::SkillsSyncState {
        last_sent_skills: map,
        last_sent_selection_digest: String::new(),
        ..Default::default()
    };
    // Match Turn 1 selection digest so selection_dirty == false, forcing needs_seed path.
    let p_init =
        impromptu_skills::handle_turn_start(&upgraded_state, &json!({"user_input": "hi"})).unwrap();
    let mut legacy_sync: impromptu_skills::sync::SkillsSyncState = serde_json::from_value(
        p_init.plugin_state_patch[impromptu_skills::sync::SkillsSyncState::KEY].clone(),
    )
    .unwrap();
    legacy_sync.last_good_catalog.clear();
    legacy_sync.catalog_digest.clear();
    let _ = seeded_sync;
    upgraded_state.plugin_state.insert(
        impromptu_skills::sync::SkillsSyncState::KEY.into(),
        serde_json::to_value(legacy_sync).unwrap(),
    );
    let p_seed =
        impromptu_skills::handle_turn_start(&upgraded_state, &json!({"user_input": "hi"})).unwrap();
    let persisted_sync: impromptu_skills::sync::SkillsSyncState = serde_json::from_value(
        p_seed
            .plugin_state_patch
            .get(impromptu_skills::sync::SkillsSyncState::KEY)
            .expect("needs_seed must persist SkillsSyncState even when selection is unchanged")
            .clone(),
    )
    .unwrap();
    assert_eq!(persisted_sync.last_good_catalog.len(), 1);
}

#[tokio::test]
async fn skills_ndjson_keep_alive_hot_reload_and_rollback() {
    use impromptu_host::plugin::{
        EventHandleResult, EventParams, HelloParams, HelloReply, ShutdownParams,
        CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_host::rpc::{RpcPeer, RpcRegistry};
    use tokio::io::BufReader;

    let tmp = tempfile::tempdir().unwrap();
    let sk_root = tmp.path().join("skills");
    let sk_dir = sk_root.join("ops");
    std::fs::create_dir_all(&sk_dir).unwrap();
    let sk_md = sk_dir.join("SKILL.md");
    std::fs::write(
        &sk_md,
        "---\nname: ops\ndescription: Ops v1\n---\nUse ops v1\n",
    )
    .unwrap();
    let cfg = tmp.path().join("cfg.toml");
    std::fs::write(
        &cfg,
        format!("[skills]\npaths = [\"{}\"]\n", sk_root.display()),
    )
    .unwrap();

    let (agent_w, plugin_r) = tokio::io::duplex(16 * 1024);
    let (plugin_w, agent_r) = tokio::io::duplex(16 * 1024);
    let srv =
        tokio::spawn(
            async move { impromptu_skills::plugin::run_plugin_io(plugin_r, plugin_w).await },
        );
    let peer = RpcPeer::spawn(BufReader::new(agent_r), agent_w, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "keep-alive-actor".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let mut plugin_state = serde_json::Map::new();
    plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg),
            ..Default::default()
        })
        .unwrap(),
    );

    let r1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "hi"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    for (k, v) in r1.patch.unwrap().plugin_state_patch {
        plugin_state.insert(k, v);
    }

    // Corrupt SKILL.md mid-session -> actor stays alive with Ops v1.
    std::fs::write(&sk_md, "---\nname: ../bad\ndescription: bad\n---\n").unwrap();
    let r2: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 2,
                payload: json!({"user_input": "hi"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let p2 = r2.patch.unwrap();
    assert!(p2
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skills_reload_error")));
    for (k, v) in p2.plugin_state_patch {
        plugin_state.insert(k, v);
    }
    let st2: SkillsState = serde_json::from_value(plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(st2.rolled_back);
    assert_eq!(st2.available[0].description, "Ops v1");

    // Recover SKILL.md -> hot-reloads Ops v2 on turn 3 without actor restart.
    std::fs::write(
        &sk_md,
        "---\nname: ops\ndescription: Ops v2\n---\nUse ops v2\n",
    )
    .unwrap();
    let r3: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 3,
                payload: json!({"user_input": "hi"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let p3 = r3.patch.unwrap();
    assert!(p3
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skills_delta reloaded=\"ops")));
    for (k, v) in p3.plugin_state_patch {
        plugin_state.insert(k, v);
    }
    let st3: SkillsState = serde_json::from_value(plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(!st3.rolled_back);
    assert_eq!(st3.available[0].description, "Ops v2");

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

#[tokio::test]
async fn shared_decisions_match_by_role_path_tag_task_and_preserve_session_prefix() {
    let dir = TempDir::new().unwrap();
    let sk_dir = dir.path().join("skills/base");
    std::fs::create_dir_all(&sk_dir).unwrap();
    std::fs::write(
        sk_dir.join("SKILL.md"),
        "---\nname: base\ndescription: Base skill\nallowed-tools: [read_file]\n---\nBase instructions\n",
    )
    .unwrap();

    let cfg = dir.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\n",
            dir.path().join("skills").display()
        ),
    )
    .unwrap();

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
                agent_id: "skills-decision-test".into(),
                runtime_id: 1,
                host: HostContext {
                    config_path: Some(cfg.clone()),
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

    let mut decisions = SharedDecisions {
        decisions: vec![
            SharedDecision {
                id: "worker-rule".into(),
                title: "Worker Rule".into(),
                body: "Always run unit tests before review.".into(),
                roles: vec!["worker".into()],
                ..Default::default()
            },
            SharedDecision {
                id: "reviewer-only".into(),
                title: "Reviewer Rule".into(),
                body: "Reviewer-only checklist.".into(),
                roles: vec!["reviewer".into()],
                ..Default::default()
            },
        ],
    };

    let mut plugin_state = serde_json::Map::new();
    plugin_state.insert(
        SharedDecisions::KEY.into(),
        serde_json::to_value(&decisions).unwrap(),
    );

    // Turn 1: role="worker" matches decision-worker-rule; frozen_index contains only `base`.
    let r1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "hello"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let p1 = r1.patch.unwrap();
    let frozen_1 = p1.append_system.clone().unwrap_or_default();
    assert!(frozen_1.contains("- base:"), "frozen_1={frozen_1}");
    assert!(
        !frozen_1.contains("worker-rule"),
        "dynamic decisions must NOT pollute frozen_index: {frozen_1}"
    );
    assert!(p1
        .append_messages
        .iter()
        .any(|m| m.content.contains("decision-worker-rule") && m.content.contains("auto_role")));
    assert!(!p1
        .append_messages
        .iter()
        .any(|m| m.content.contains("reviewer-only")));
    for (k, v) in p1.plugin_state_patch {
        plugin_state.insert(k, v);
    }

    // Add path + task + tag decisions mid-session before Turn 2.
    decisions.decisions.push(SharedDecision {
        id: "net-guard".into(),
        title: "Net Guard".into(),
        body: "Keep net bounded.".into(),
        paths: vec!["plugins/net/**".into()],
        ..Default::default()
    });
    decisions.decisions.push(SharedDecision {
        id: "task-rule".into(),
        title: "Task 4658 Rule".into(),
        body: "Verify skills guards.".into(),
        tasks: vec!["task-4658".into()],
        ..Default::default()
    });
    decisions.decisions.push(SharedDecision {
        id: "tag-rule".into(),
        title: "Migration Rule".into(),
        body: "Delete legacy APIs after migrating callers.".into(),
        tags: vec!["migration".into()],
        ..Default::default()
    });
    plugin_state.insert(
        SharedDecisions::KEY.into(),
        serde_json::to_value(&decisions).unwrap(),
    );

    let r2: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 2,
                payload: json!({
                    "user_input": "work on plugins/net/src/lib.rs for task-4658 migration",
                }),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let p2 = r2.patch.unwrap();
    assert_eq!(
        p2.append_system.as_deref(),
        Some(frozen_1.as_str()),
        "messages[0] system prefix must stay byte-identical across turns"
    );
    let tail_joined = p2
        .append_messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(tail_joined.contains("decision-worker-rule"));
    assert!(tail_joined.contains("decision-net-guard"));
    assert!(tail_joined.contains("decision-task-rule"));
    assert!(tail_joined.contains("decision-tag-rule"));

    let st2: SkillsState =
        serde_json::from_value(p2.plugin_state_patch[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st2.allowed_patterns, vec!["read_file"]);
    assert!(st2
        .turn_usage
        .iter()
        .any(|u| u.name == "decision-net-guard" && u.origin == "decision" && u.trigger == "auto_path"));
    assert!(st2
        .turn_usage
        .iter()
        .any(|u| u.name == "decision-task-rule" && u.origin == "decision" && u.trigger == "auto_task"));
    assert!(st2
        .turn_usage
        .iter()
        .any(|u| u.name == "decision-tag-rule" && u.origin == "decision" && u.trigger == "auto_tag"));

    // Negative multi-axis scoping: roles=["reviewer"], paths=["core/**"] must NOT match
    // (worker, core/lib.rs), (reviewer, ui/app.ts), or unrelated role/task mention by name/tag.
    decisions.decisions.push(SharedDecision {
        id: "rev-core-only".into(),
        title: "Reviewer Core Rule".into(),
        body: "Audit core/ carefully.".into(),
        roles: vec!["reviewer".into()],
        paths: vec!["core/**".into()],
        tags: vec!["audit".into()],
        ..Default::default()
    });
    plugin_state.insert(
        SharedDecisions::KEY.into(),
        serde_json::to_value(&decisions).unwrap(),
    );
    let r_neg: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 3,
                payload: json!({
                    "user_input": "audit core/src/lib.rs and decision-rev-core-only",
                }),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        !r_neg
            .patch
            .as_ref()
            .unwrap()
            .append_messages
            .iter()
            .any(|m| m.content.contains("rev-core-only")),
        "worker touching core/src/lib.rs must NOT trigger reviewer-scoped decision"
    );

    // Direct context matcher tests for reviewer+ui vs reviewer+core.
    let rev_core_skill = impromptu_skills::decision_to_loaded_skill(
        decisions.decisions.last().unwrap(),
    );
    assert!(impromptu_skills::match_skill_for_context(
        &rev_core_skill.skill,
        "decision",
        &impromptu_skills::TurnMatchContext {
            role: Some("reviewer".into()),
            paths: vec!["ui/app.ts".into()],
            ..Default::default()
        },
    )
    .is_none());
    assert!(impromptu_skills::match_skill_for_context(
        &rev_core_skill.skill,
        "decision",
        &impromptu_skills::TurnMatchContext {
            role: Some("reviewer".into()),
            paths: vec!["core/src/lib.rs".into()],
            ..Default::default()
        },
    )
    .is_some());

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

#[tokio::test]
async fn skill_guards_enforce_deny_tools_arg_patterns_and_verifiers_end_to_end() {
    let dir = TempDir::new().unwrap();
    let sk_dir = dir.path().join("skills/safe");
    std::fs::create_dir_all(&sk_dir).unwrap();
    std::fs::write(
        sk_dir.join("SKILL.md"),
        "---\nname: safe\ndescription: Safe coding\nroles: [worker]\nallowed-tools: [read_file, run_shell_command, publish_release]\ndeny-tools: [danger_tool]\ndeny-arg-patterns: [--no-verify, glob:/etc/*]\nverifiers: [cargo test]\nrequire-verifiers-for: [publish_release]\n---\nFollow safety rules.\n",
    )
    .unwrap();
    let cfg = dir.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!("[skills]\npaths = [\"{}\"]\n", dir.path().join("skills").display()),
    )
    .unwrap();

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
                agent_id: "skills-guard-test".into(),
                runtime_id: 1,
                host: HostContext {
                    config_path: Some(cfg),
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

    let decisions = SharedDecisions {
        decisions: vec![SharedDecision {
            id: "no-force".into(),
            title: "No force".into(),
            roles: vec!["worker".into()],
            allowed_tools: vec!["read_file".into(), "run_shell_command".into(), "publish_release".into()],
            deny_tools: vec!["edit_file".into()],
            ..Default::default()
        }],
    };
    let mut plugin_state = serde_json::Map::new();
    plugin_state.insert(
        SharedDecisions::KEY.into(),
        serde_json::to_value(&decisions).unwrap(),
    );

    let r1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "ready"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    for (k, v) in r1.patch.unwrap().plugin_state_patch {
        plugin_state.insert(k, v);
    }

    let call_tool = |name: &str, args: Value, ps: &serde_json::Map<String, Value>| {
        let p = &peer;
        let name = name.to_string();
        let ps = ps.clone();
        async move {
            p.call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.call".into(),
                    turn: 1,
                    payload: json!({"id": "c1", "name": name, "args": args}),
                    state: Some(json!({ "plugin_state": ps })),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
        }
    };

    assert!(call_tool("danger_tool", json!({}), &plugin_state).await.is_err());
    assert!(call_tool("edit_file", json!({}), &plugin_state).await.is_err());
    assert!(call_tool(
        "run_shell_command",
        json!({"command": "git commit --no-verify"}),
        &plugin_state
    )
    .await
    .is_err());
    assert!(call_tool("read_file", json!({"file_path": "/etc/passwd"}), &plugin_state)
        .await
        .is_err());
    assert!(call_tool("read_file", json!({"file_path": "src/lib.rs"}), &plugin_state)
        .await
        .is_ok());

    // Non-command tools (grep/read_file) mentioning "cargo test" in args must NOT bypass verifier.
    for (bad_tool, bad_args) in [
        ("grep", json!({"pattern": "cargo test"})),
        ("read_file", json!({"file_path": "cargo test"})),
    ] {
        let bypass_done: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 1,
                    payload: json!({
                        "ok": true,
                        "call": {"id": "cb", "name": bad_tool, "args": bad_args},
                        "result": "ok"
                    }),
                    state: Some(json!({ "plugin_state": plugin_state })),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        if let Some(p) = bypass_done.patch {
            for (k, v) in p.plugin_state_patch {
                plugin_state.insert(k, v);
            }
        }
    }
    let err_submit = call_tool("publish_release", json!({}), &plugin_state).await.unwrap_err();
    assert!(err_submit.to_string().contains("cargo test"), "{err_submit}");

    // Malformed guard state fails closed (must reject tool.call, not silently allow all).
    let mut corrupt_state = plugin_state.clone();
    corrupt_state.insert(
        impromptu_skills::SkillGuardState::KEY.into(),
        json!("corrupt-not-an-object"),
    );
    assert!(call_tool("read_file", json!({"file_path": "src/lib.rs"}), &corrupt_state)
        .await
        .is_err());

    let done_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "tool.done".into(),
                turn: 1,
                payload: json!({
                    "ok": true,
                    "call": {"id": "c2", "name": "run_shell_command", "args": {"command": "cargo test --quiet"}},
                    "result": "ok"
                }),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    for (k, v) in done_res.patch.unwrap().plugin_state_patch {
        plugin_state.insert(k, v);
    }

    assert!(call_tool("publish_release", json!({}), &plugin_state).await.is_ok());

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

#[tokio::test]
async fn skills_glob_matches_zero_segment_globstar_and_brace_alternation() {
    use impromptu_skills::{match_skill_for_context, Skill, TurnMatchContext};

    // 1. `Skill.paths`: `src/**/*.rs` must match `src/lib.rs` (zero directory segments) as well as nested paths.
    let skill = Skill {
        name: "rust-paths".into(),
        description: "Scoped rust guard".into(),
        paths: vec!["src/**/*.rs".into()],
        deny_tools: vec!["*.{pem,key}".into()],
        deny_arg_patterns: vec!["glob:/etc/**/*.conf".into(), "glob:*.{pem,key}".into()],
        ..Default::default()
    };
    assert!(
        match_skill_for_context(
            &skill,
            "workspace",
            &TurnMatchContext {
                user_input: "check rust-paths".into(),
                paths: vec!["src/lib.rs".into()],
                ..Default::default()
            }
        )
        .is_some(),
        "src/**/*.rs must match src/lib.rs (zero-segment **/)"
    );
    assert!(
        match_skill_for_context(
            &skill,
            "workspace",
            &TurnMatchContext {
                user_input: "check rust-paths".into(),
                paths: vec!["src/a/b/lib.rs".into()],
                ..Default::default()
            }
        )
        .is_some()
    );
    assert!(
        match_skill_for_context(
            &skill,
            "workspace",
            &TurnMatchContext {
                user_input: "check rust-paths".into(),
                paths: vec!["src/lib.py".into()],
                ..Default::default()
            }
        )
        .is_none()
    );

    // 2. End-to-end `Skills` plugin `tool.call` guard: `glob:/etc/**/*.conf` -> `/etc/app.conf`,
    //    `glob:*.{pem,key}` -> `id.key`, and `deny-tools: ["*.{pem,key}"]` -> `secret.key`.
    let dir = TempDir::new().unwrap();
    let sk_dir = dir.path().join("skills/rust-paths");
    std::fs::create_dir_all(&sk_dir).unwrap();
    std::fs::write(
        sk_dir.join("SKILL.md"),
        "---\nname: rust-paths\ndescription: Scoped rust guard\npaths: [src/**/*.rs]\ndeny-tools: [\"*.{pem,key}\"]\ndeny-arg-patterns: [\"glob:/etc/**/*.conf\", \"glob:*.{pem,key}\"]\n---\nFollow rust-paths.\n",
    )
    .unwrap();
    let cfg = dir.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!("[skills]\npaths = [\"{}\"]\n", dir.path().join("skills").display()),
    )
    .unwrap();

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
                agent_id: "skills-glob-test".into(),
                runtime_id: 1,
                host: HostContext {
                    config_path: Some(cfg),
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

    let r1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({"user_input": "check rust-paths src/lib.rs"}),
                state: Some(json!({ "plugin_state": {} })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let mut plugin_state = serde_json::Map::new();
    for (k, v) in r1.patch.unwrap().plugin_state_patch {
        plugin_state.insert(k, v);
    }

    let call_tool = |name: &str, args: Value| {
        let p = &peer;
        let name = name.to_string();
        let ps = plugin_state.clone();
        async move {
            p.call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.call".into(),
                    turn: 1,
                    payload: json!({"id": "c1", "name": name, "args": args}),
                    state: Some(json!({ "plugin_state": ps })),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
        }
    };

    assert!(call_tool("read_file", json!({ "path": "/etc/app.conf" })).await.is_err());
    assert!(call_tool("read_file", json!({ "path": "id.key" })).await.is_err());
    assert!(call_tool("secret.key", json!({})).await.is_err());
    assert!(call_tool("read_file", json!({ "path": "src/lib.rs" })).await.is_ok());

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}


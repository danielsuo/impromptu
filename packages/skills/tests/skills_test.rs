//! Behavioral tests for `Skills`, `SkillsState`, `SkillSelection`, and loaders.

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
#[path = "../../../packages/turn/tests/common/mod.rs"]
mod common;

use common::MockModel;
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
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{JsonSchema, ModelReply, TurnState as State};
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
    Ok(ModelReply {
        text: t.into(),
        ..Default::default()
    })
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
    let policy = SkillToolPolicy;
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
                next.apply_patch(impromptu_turn::StatePatch {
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
                let tc = inp.parse::<impromptu_turn::ToolCall>()?;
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
    let policy = SkillToolPolicy;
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
                next.apply_patch(impromptu_turn::StatePatch {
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
            let tc = inp.parse::<impromptu_turn::ToolCall>()?;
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

    let (mut spec, _) = impromptu_core::plugin::parse_plugin_manifest_str(
        "skills",
        &pdir,
        SKILLS_PLUGIN_TOML,
        Some(&impromptu_core::plugin::PluginPolicyConfig {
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

    let mut oop = impromptu_turn::plugin::ExecPlugins::from_specs(vec![spec]);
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
        impromptu_core::plugin::OnTimeout::FailOpen,
        "skills app.start callback must fail_open on timeout"
    );
}

#[test]
fn skills_plugin_toml_declares_core_store_tables_access() {
    let dir = tempfile::tempdir().unwrap();
    let (spec, _) = impromptu_core::plugin::parse_plugin_manifest_str(
        "skills",
        dir.path(),
        SKILLS_PLUGIN_TOML,
        Some(&impromptu_core::plugin::PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("skills plugin.toml must parse cleanly");
    assert!(
        spec.allowed
            .allows(impromptu_core::plugin::Capability::Tables),
        "skills plugin.toml must allow 'tables' capability"
    );
    for table in ["skills", "role_skills", "agent_skills", "skill_paths"] {
        spec.check_table_access(table, false)
            .unwrap_or_else(|e| panic!("expected read access to {table}: {e}"));
        spec.check_table_access(table, true)
            .unwrap_or_else(|e| panic!("expected write access to {table}: {e}"));
    }
    let known_producers = [
        "app.start",
        "turn.start",
        "turn.done",
        "compaction.done",
        "tool.call",
        "tool.done",
    ];
    for pat in &spec.consumes {
        assert!(
            known_producers
                .iter()
                .any(|ev| impromptu_core::matches_event_pattern(pat, ev)),
            "consumed pattern '{pat}' has no known producer"
        );
    }
    for cb in &spec.callbacks {
        assert!(
            spec.consumes.contains(&cb.pattern),
            "callback '{}' missing from declared consumes",
            cb.pattern
        );
    }
    for (ev, schema) in &spec.event_schemas {
        impromptu_core::rpc::validate_schema_definition(schema)
            .unwrap_or_else(|e| panic!("invalid event schema for '{ev}': {e}"));
    }
    let tool_call_cb = spec
        .callbacks
        .iter()
        .find(|c| c.pattern == "tool.call")
        .expect("tool.call callback declared");
    assert_eq!(
        tool_call_cb.on_timeout,
        impromptu_core::plugin::OnTimeout::FailClosed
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

    let mut state = impromptu_skills::SkillsTurnState::default();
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

    let mut state = impromptu_skills::SkillsTurnState::default();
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
    let mut upgraded_state = impromptu_skills::SkillsTurnState::default();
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
    use impromptu_core::plugin::{
        EventParams,
        HelloParams,
        HelloReply,
        ShutdownParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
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
        paths: vec!["packages/net/**".into()],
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
                    "user_input": "work on packages/net/src/lib.rs for task-4658 migration",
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
    assert!(
        !tail_joined.contains("decision-worker-rule"),
        "already-injected decision skill must not repeat in Turn 2 append_messages: {tail_joined}"
    );
    assert!(tail_joined.contains("decision-net-guard"));
    assert!(tail_joined.contains("decision-task-rule"));
    assert!(tail_joined.contains("decision-tag-rule"));

    let st2: SkillsState =
        serde_json::from_value(p2.plugin_state_patch[SkillsState::KEY].clone()).unwrap();
    assert!(st2.injected_skills.contains(&"decision-worker-rule".to_string()));
    assert!(st2
        .turn_usage
        .iter()
        .any(|u| u.name == "decision-worker-rule" && u.mode == "deduped"));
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

#[test]
fn skills_hot_reload_enriches_delta_preserves_prefix_and_emits_zero_delta_when_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let sk_root = ws.join("skills");
    let alpha_dir = sk_root.join("alpha");
    let pin_dir = sk_root.join("pin");
    std::fs::create_dir_all(&alpha_dir).unwrap();
    std::fs::create_dir_all(&pin_dir).unwrap();
    let alpha_md = alpha_dir.join("SKILL.md");
    let pin_md = pin_dir.join("SKILL.md");
    std::fs::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Initial v1\nallowed-tools: [read_file]\n---\nBody v1\n",
    )
    .unwrap();
    std::fs::write(
        &pin_md,
        "---\nname: pin\ndescription: Pinned rule\n---\nPIN_V1_BODY\n",
    )
    .unwrap();
    let cfg = tmp.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\nworkspace = {:?}\npaths = [{:?}]\nenforce_allowed_tools = true\nno_global_skills = true\npinned_skills = [{{ path = \"skills/pin/SKILL.md\" }}]\n",
            ws.to_string_lossy(),
            sk_root.to_string_lossy(),
        ),
    )
    .unwrap();

    let mut state = impromptu_skills::SkillsTurnState::default();
    state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg),
            cwd: Some(ws),
            no_global_skills: true,
            ..Default::default()
        })
        .unwrap(),
    );

    // Turn 1: freezes turn-1 <available_skills> prefix, pinned block, and allowed_patterns.
    let p1 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    let prefix_1 = p1.append_system.clone().expect("turn 1 system prefix");
    assert!(prefix_1.contains("- alpha: Initial v1"));
    assert!(prefix_1.contains("PIN_V1_BODY"));
    assert!(p1.append_messages.is_empty());
    state.apply_patch(p1);
    let st1: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st1.reload_generation, 1);
    assert_eq!(st1.allowed_patterns, vec!["read_file"]);

    // Turn 2 (unchanged): byte-identical prefix and zero <skills_delta>.
    let p2 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    assert_eq!(p2.append_system.as_deref(), Some(prefix_1.as_str()));
    assert!(
        !p2.append_messages
            .iter()
            .any(|m| m.content.contains("<skills_delta")),
        "unchanged turn must emit zero <skills_delta>: {:?}",
        p2.append_messages
    );
    state.apply_patch(p2);

    // Turn 3: edit alpha description + body + allowed-tools AND edit pinned body on disk.
    // Default hot-reload preserves turn-1 prefix & allowed_patterns byte-for-byte, and appends
    // enriched <skills_delta reloaded="alpha (path: ...; description: Reloaded v2)"> + re-read cue.
    std::fs::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Reloaded v2\nallowed-tools: [read_file, edit_file]\n---\nBody v2\n",
    )
    .unwrap();
    std::fs::write(
        &pin_md,
        "---\nname: pin\ndescription: Pinned rule\n---\nPIN_V2_BODY\n",
    )
    .unwrap();
    let p3 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    assert_eq!(
        p3.append_system.as_deref(),
        Some(prefix_1.as_str()),
        "default hot-reload must keep turn-1 pinned prefix byte-for-byte intact"
    );
    let delta3 = p3
        .append_messages
        .iter()
        .find(|m| m.content.contains("<skills_delta "))
        .map(|m| m.content.as_str())
        .expect("expected enriched <skills_delta> on turn 3");
    let expected_alpha_entry = format!(
        "alpha (path: {}; description: Reloaded v2)",
        alpha_md.display()
    );
    assert!(
        delta3.contains(&expected_alpha_entry),
        "expected path + updated description in reloaded attr, got: {delta3}"
    );
    assert!(
        delta3.contains(impromptu_skills::RELOADED_SKILLS_REREAD_CUE),
        "expected re-read cue in <skills_delta>, got: {delta3}"
    );
    assert!(
        delta3.contains("locked_tools=\"edit_file\""),
        "expected locked_tools notice for new allowed-tools under frozen prefix, got: {delta3}"
    );
    state.apply_patch(p3);
    let st3: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st3.reload_generation, 2);
    assert_eq!(st3.allowed_patterns, vec!["read_file"]);

    // Turn 4: body-only edit (description unchanged) -> includes path + re-read cue, omits `; description:`.
    std::fs::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Reloaded v2\nallowed-tools: [read_file, edit_file]\n---\nBody v3 body-only\n",
    )
    .unwrap();
    let p4 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    assert_eq!(p4.append_system.as_deref(), Some(prefix_1.as_str()));
    let delta4 = p4
        .append_messages
        .iter()
        .find(|m| m.content.contains("<skills_delta "))
        .map(|m| m.content.as_str())
        .expect("expected body-only <skills_delta> on turn 4");
    let expected_body_only = format!("reloaded=\"alpha (path: {})\"", alpha_md.display());
    assert!(
        delta4.contains(&expected_body_only),
        "expected path without redundant description on body-only edit, got: {delta4}"
    );
    assert!(
        !delta4.contains("; description:"),
        "body-only edit must not repeat unchanged description: {delta4}"
    );
    assert!(delta4.contains(impromptu_skills::RELOADED_SKILLS_REREAD_CUE));
    state.apply_patch(p4);

    // Turn 5 (unchanged): emits zero <skills_delta>.
    let p5 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "hello"})).unwrap();
    assert_eq!(p5.append_system.as_deref(), Some(prefix_1.as_str()));
    assert!(
        !p5.append_messages
            .iter()
            .any(|m| m.content.contains("<skills_delta")),
        "unchanged turn 5 must emit zero <skills_delta>: {:?}",
        p5.append_messages
    );
}

#[test]
fn skills_bust_cache_refreshes_pinned_catalog_allowed_patterns_and_handles_rollback() {
    assert!(impromptu_skills::parse_skills_reload_bust_cache(
        "/skills reload --bust-cache"
    ));
    assert!(impromptu_skills::parse_skills_reload_bust_cache(
        "  /SKILLS   RELOAD   --bust-cache  now apply"
    ));
    assert!(!impromptu_skills::parse_skills_reload_bust_cache(
        "/skills reload"
    ));
    assert!(!impromptu_skills::parse_skills_reload_bust_cache(
        "please do not run /skills reload --bust-cache"
    ));
    assert!(!impromptu_skills::parse_skills_reload_bust_cache(
        "/skills reload explain --bust-cache"
    ));

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let sk_root = ws.join("skills");
    let alpha_dir = sk_root.join("alpha");
    let pin_dir = sk_root.join("pin");
    std::fs::create_dir_all(&alpha_dir).unwrap();
    std::fs::create_dir_all(&pin_dir).unwrap();
    let alpha_md = alpha_dir.join("SKILL.md");
    let pin_md = pin_dir.join("SKILL.md");
    std::fs::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Initial v1\nallowed-tools: [read_file]\n---\nBody v1\n",
    )
    .unwrap();
    std::fs::write(
        &pin_md,
        "---\nname: pin\ndescription: Pinned rule\n---\nPIN_V1_BODY\n",
    )
    .unwrap();
    let cfg = tmp.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\nworkspace = {:?}\npaths = [{:?}]\nenforce_allowed_tools = true\nno_global_skills = true\npinned_skills = [{{ path = \"skills/pin/SKILL.md\" }}]\n",
            ws.to_string_lossy(),
            sk_root.to_string_lossy(),
        ),
    )
    .unwrap();

    let mut state = impromptu_skills::SkillsTurnState::default();
    state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg),
            cwd: Some(ws),
            no_global_skills: true,
            ..Default::default()
        })
        .unwrap(),
    );

    // Turn 1: freeze Initial v1 + PIN_V1_BODY + [read_file].
    let p1 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t1"})).unwrap();
    let prefix_1 = p1.append_system.clone().unwrap();
    state.apply_patch(p1);

    // handle_skills_reload(false) is a no-op; handle_skills_reload(true) arms pending_bust_cache.
    assert!(impromptu_skills::handle_skills_reload(&state, false)
        .unwrap()
        .plugin_state_patch
        .is_empty());
    let arm_patch = impromptu_skills::handle_skills_reload(&state, true).unwrap();
    state.apply_patch(arm_patch);

    // Corrupt SKILL.md while bust_cache is armed -> rolls back cleanly to last-known-good without
    // corrupting frozen prefix or allowed_patterns, and preserves pending_bust_cache for recovery.
    std::fs::write(&alpha_md, "invalid frontmatter\n").unwrap();
    let p2 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t2"})).unwrap();
    assert_eq!(p2.append_system.as_deref(), Some(prefix_1.as_str()));
    assert!(p2
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skills_reload_error rolled_back=\"true\"")));
    state.apply_patch(p2);
    let st2: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(st2.rolled_back);
    assert_eq!(st2.allowed_patterns, vec!["read_file"]);
    let sync2: impromptu_skills::SkillsSyncState =
        serde_json::from_value(state.plugin_state[impromptu_skills::SkillsSyncState::KEY].clone())
            .unwrap();
    assert!(sync2.pending_bust_cache);

    // Fix alpha + add beta + update pin -> next turn consumes pending_bust_cache and refreshes
    // frozen <available_skills>, frozen_pinned, and allowed_patterns in place.
    std::fs::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Busted v2\nallowed-tools: [read_file, edit_file]\n---\nBody v2\n",
    )
    .unwrap();
    std::fs::write(
        &pin_md,
        "---\nname: pin\ndescription: Pinned rule\n---\nPIN_V2_BODY\n",
    )
    .unwrap();
    let beta_dir = sk_root.join("beta");
    std::fs::create_dir_all(&beta_dir).unwrap();
    std::fs::write(
        beta_dir.join("SKILL.md"),
        "---\nname: beta\ndescription: Beta v1\nallowed-tools: [shell]\n---\nBeta body\n",
    )
    .unwrap();

    let p3 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t3"})).unwrap();
    let prefix_3 = p3.append_system.clone().expect("refreshed system prefix");
    assert!(prefix_3.contains("- alpha: Busted v2"), "prefix_3={prefix_3}");
    assert!(prefix_3.contains("- beta: Beta v1"), "prefix_3={prefix_3}");
    assert!(prefix_3.contains("PIN_V2_BODY"), "prefix_3={prefix_3}");
    assert!(!prefix_3.contains("Initial v1"), "stale v1 must be replaced");
    assert!(!prefix_3.contains("PIN_V1_BODY"), "stale pin must be replaced");
    state.apply_patch(p3);
    let st3: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(!st3.rolled_back);
    assert!(st3.reload_error.is_none());
    assert_eq!(st3.reload_generation, 2);
    assert!(st3.allowed_patterns.contains(&"read_file".to_string()));
    assert!(st3.allowed_patterns.contains(&"edit_file".to_string()));
    assert!(st3.allowed_patterns.contains(&"shell".to_string()));
    let sync3: impromptu_skills::SkillsSyncState =
        serde_json::from_value(state.plugin_state[impromptu_skills::SkillsSyncState::KEY].clone())
            .unwrap();
    assert!(!sync3.pending_bust_cache);
    assert_eq!(sync3.pinned_refresh_generation, 2);

    // Edit alpha again: prose mentioning `/skills reload --bust-cache` does NOT bust cache.
    std::fs::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Slash v3\nallowed-tools: [read_file, grep]\n---\nBody v3\n",
    )
    .unwrap();
    let p4 = impromptu_skills::handle_turn_start(
        &state,
        &json!({"user_input": "explain /skills reload --bust-cache"}),
    )
    .unwrap();
    assert_eq!(p4.append_system.as_deref(), Some(prefix_3.as_str()));
    state.apply_patch(p4);
    let st4: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st4.reload_generation, 3);
    assert!(!st4.allowed_patterns.contains(&"grep".to_string()));

    // Leading `/skills reload --bust-cache` slash command refreshes prefix + allowed_patterns!
    let p5 = impromptu_skills::handle_turn_start(
        &state,
        &json!({"user_input": "/skills reload --bust-cache"}),
    )
    .unwrap();
    let prefix_5 = p5.append_system.clone().expect("slash refreshed prefix");
    assert!(prefix_5.contains("- alpha: Slash v3"), "prefix_5={prefix_5}");
    assert!(!prefix_5.contains("Busted v2"));
    state.apply_patch(p5);
    let st5: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st5.reload_generation, 4);
    assert!(st5.allowed_patterns.contains(&"grep".to_string()));
    assert!(!st5.allowed_patterns.contains(&"edit_file".to_string()));

    // Subsequent unchanged turn emits zero <skills_delta> and keeps prefix_5 byte-for-byte.
    let p6 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t6"})).unwrap();
    assert_eq!(p6.append_system.as_deref(), Some(prefix_5.as_str()));
    assert!(!p6
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skills_delta")));
}

#[tokio::test]
async fn skills_reload_rpc_bust_cache_refreshes_live_oop_session_and_respects_disabled_group() {
    use impromptu_core::plugin::{
        ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, METHOD_CONFIG_RELOAD,
    };
    use impromptu_skills::{SkillsReloadParams, SkillsReloadResult, METHOD_SKILLS_RELOAD};

    let dir = TempDir::new().unwrap();
    let sk_dir = dir.path().join("skills/ops");
    std::fs::create_dir_all(&sk_dir).unwrap();
    let sk_md = sk_dir.join("SKILL.md");
    std::fs::write(
        &sk_md,
        "---\nname: ops\ndescription: Ops v1\nallowed-tools: [read_file]\n---\nUse ops v1\n",
    )
    .unwrap();

    let cfg = dir.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\npaths = [\"{}\"]\nenforce_allowed_tools = true\nno_global_skills = true\n",
            dir.path().join("skills").display()
        ),
    )
    .unwrap();

    let (client_read, plugin_write) = tokio::io::duplex(64 * 1024);
    let (plugin_read, client_write) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move {
        impromptu_skills::plugin::run_plugin_io_with_env(plugin_read, plugin_write, BTreeMap::new())
            .await
    });

    let peer = RpcPeer::spawn(BufReader::new(client_read), client_write, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "skills-reload-rpc-test".into(),
                runtime_id: 1,
                host: HostContext {
                    config_path: Some(cfg),
                    cwd: Some(dir.path().to_path_buf()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let mut plugin_state = serde_json::Map::new();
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
    let p1 = r1.patch.unwrap();
    let prefix_1 = p1.append_system.clone().expect("turn 1 prefix");
    assert!(prefix_1.contains("- ops: Ops v1"));
    for (k, v) in p1.plugin_state_patch {
        plugin_state.insert(k, v);
    }

    // Default skills/reload (bust_cache: false) does NOT arm a cache bust.
    let res_no_bust: SkillsReloadResult = peer
        .call_typed(
            METHOD_SKILLS_RELOAD,
            &SkillsReloadParams { bust_cache: false },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(res_no_bust.ok);
    assert!(!res_no_bust.bust_cache);
    assert!(!res_no_bust.pending_bust_cache);

    // Edit SKILL.md on disk -> Turn 2 keeps prefix_1 byte-for-byte and appends enriched delta.
    std::fs::write(
        &sk_md,
        "---\nname: ops\ndescription: Ops v2\nallowed-tools: [read_file, bash]\n---\nUse ops v2\n",
    )
    .unwrap();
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
    assert_eq!(p2.append_system.as_deref(), Some(prefix_1.as_str()));
    assert!(p2.append_messages.iter().any(|m| {
        m.content.contains(&format!("ops (path: {}; description: Ops v2)", sk_md.display()))
            && m.content.contains(impromptu_skills::RELOADED_SKILLS_REREAD_CUE)
            && m.content.contains("locked_tools=\"bash\"")
    }));
    for (k, v) in p2.plugin_state_patch {
        plugin_state.insert(k, v);
    }
    let st2: SkillsState = serde_json::from_value(plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st2.reload_generation, 2);
    assert_eq!(st2.allowed_patterns, vec!["read_file"]);

    // Explicit skills/reload with bust_cache: true arms force-refresh for next turn.
    let res_bust: SkillsReloadResult = peer
        .call_typed(
            METHOD_SKILLS_RELOAD,
            &SkillsReloadParams { bust_cache: true },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(res_bust.ok);
    assert!(res_bust.bust_cache);
    assert!(res_bust.pending_bust_cache);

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
    let prefix_3 = p3.append_system.clone().expect("turn 3 refreshed prefix");
    assert!(prefix_3.contains("- ops: Ops v2"), "prefix_3={prefix_3}");
    assert!(!prefix_3.contains("Ops v1"));
    for (k, v) in p3.plugin_state_patch {
        plugin_state.insert(k, v);
    }
    let st3: SkillsState = serde_json::from_value(plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st3.reload_generation, 3);
    assert_eq!(st3.allowed_patterns, vec!["read_file", "bash"]);

    // Turn 4 (unchanged): emits zero <skills_delta> and keeps prefix_3 byte-for-byte.
    let r4: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 4,
                payload: json!({"user_input": "hi"}),
                state: Some(json!({ "plugin_state": plugin_state })),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let p4 = r4.patch.unwrap();
    assert_eq!(p4.append_system.as_deref(), Some(prefix_3.as_str()));
    assert!(!p4
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skills_delta")));

    // Disabled `skills` group: skills/reload returns ok=false without arming bust_cache.
    let rr: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: BTreeMap::from([(
                    impromptu_skills::PLUGIN_NAME.into(),
                    GroupConfigEntry {
                        enabled: false,
                        config: json!({}),
                    },
                )]),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rr.ok);
    let res_disabled: SkillsReloadResult = peer
        .call_typed(
            METHOD_SKILLS_RELOAD,
            &SkillsReloadParams { bust_cache: true },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!res_disabled.ok);
    assert!(!res_disabled.pending_bust_cache);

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

#[test]
fn skill_overlay_append_single_layer_composes_metadata_body_and_index_paths() {
    use impromptu_skills::{read_composed_skill_body, SkillOverlayMode};

    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    let ov_dir = tmp.path().join("org");
    let base_md = wsk(
        &base_dir,
        "flywheel",
        "---\nname: flywheel\ndescription: Generic autonomous loop\nversion: 1.0.0\nauthor: oss\nallowed-tools: [read_file]\ntags: [flywheel, dev]\nverifiers: [verify.sh]\n---\nBASE_BODY_LINE\n",
    );
    let ov_md = wsk(
        &ov_dir,
        "flywheel",
        "---\nname: flywheel\nmode: append\nallowed-tools: [read_file, edit_file]\ntags: [dev, org_delta]\nverifiers: [org_doctor.sh]\ndeny-arg-patterns: [FORBIDDEN_FLAG]\n---\nORG_DELTA_BODY\n",
    );

    // 1. Direct parse verifies strict typed enum.
    let parsed_base =
        parse_skill_markdown(&base_md, &std::fs::read_to_string(&base_md).unwrap()).unwrap();
    assert_eq!(parsed_base.mode, SkillOverlayMode::Replace);
    let parsed_ov =
        parse_skill_markdown(&ov_md, &std::fs::read_to_string(&ov_md).unwrap()).unwrap();
    assert_eq!(parsed_ov.mode, SkillOverlayMode::Append);

    // 2. Compose across `[base_dir, ov_dir]` via Skills::discover & handle_turn_start.
    let cfg = tmp.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\npaths = [{:?}, {:?}]\nno_global_skills = true\n",
            base_dir.to_string_lossy(),
            ov_dir.to_string_lossy(),
        ),
    )
    .unwrap();
    let mut ctx = Context::default();
    ctx.set_trusted("config_path", cfg.to_string_lossy().into_owned());
    let sk = Skills {
        no_global_skills: true,
        ..Default::default()
    };
    let discovered = sk.discover(&ctx).unwrap();
    assert_eq!(discovered.len(), 1);
    let fw = &discovered[0];
    assert_eq!(fw.name, "flywheel");
    assert_eq!(fw.path, base_md);
    assert_eq!(fw.description, "Generic autonomous loop");
    assert_eq!(fw.version.as_deref(), Some("1.0.0"));
    assert_eq!(fw.author.as_deref(), Some("oss"));
    assert_eq!(fw.mode, SkillOverlayMode::Replace);
    assert_eq!(fw.allowed_tools, vec!["read_file", "edit_file"]);
    assert_eq!(fw.tags, vec!["flywheel", "dev", "org_delta"]);
    assert_eq!(fw.verifiers, vec!["verify.sh", "org_doctor.sh"]);
    assert_eq!(fw.deny_arg_patterns, vec!["FORBIDDEN_FLAG"]);
    assert_eq!(fw.overlay_paths, vec![ov_md.clone()]);

    let body = read_composed_skill_body(fw).unwrap();
    assert_eq!(body, "BASE_BODY_LINE\n\nORG_DELTA_BODY");

    let index = render_skills_prompt(&discovered);
    let expected_line = format!(
        "- flywheel: Generic autonomous loop (path: {}; overlays: [{}])",
        base_md.display(),
        ov_md.display()
    );
    assert!(index.contains(&expected_line), "index={index}");

    // 3. Turn matching surfaces both base path and overlays attribute in `<skill_hint>`,
    //    and canonical-path dedup prevents double-appending when workspace overlaps `ov_dir`.
    let ws = tmp.path().join("ws_overlap");
    let ws_ov_md = wsk(
        &ws.join("skills"),
        "flywheel",
        "---\nname: flywheel\nmode: append\ntags: [org_delta]\n---\nWS_OVERLAP_DELTA\n",
    );
    let cfg_overlap = tmp.path().join("overlap.toml");
    std::fs::write(
        &cfg_overlap,
        format!(
            "[skills]\nworkspace = {:?}\npaths = [{:?}, {:?}]\nno_global_skills = true\n",
            ws.to_string_lossy(),
            base_dir.to_string_lossy(),
            ws.join("skills").to_string_lossy(),
        ),
    )
    .unwrap();
    let mut state = impromptu_skills::SkillsTurnState::default();
    state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg_overlap),
            cwd: Some(ws),
            no_global_skills: true,
            ..Default::default()
        })
        .unwrap(),
    );
    let patch = impromptu_skills::handle_turn_start(
        &state,
        &json!({"user_input": "please apply org_delta rules"}),
    )
    .unwrap();
    let st: SkillsState =
        serde_json::from_value(patch.plugin_state_patch[SkillsState::KEY].clone()).unwrap();
    assert_eq!(
        st.overlay_paths.get("flywheel"),
        Some(&vec![ws_ov_md.display().to_string()]),
        "duplicate canonical root must not attach overlay twice"
    );
    assert!(
        patch.append_messages.iter().any(|m| {
            m.content.contains("<skill_hint name=\"flywheel\"")
                && m.content.contains(&format!("path=\"{}\"", base_md.display()))
                && m.content.contains(&format!("overlays=\"{}\"", ws_ov_md.display()))
        }),
        "expected overlay path in <skill_hint>, got {:?}",
        patch.append_messages
    );
}

#[test]
fn skill_overlay_three_layer_base_middle_top_deterministic_ordering() {
    use impromptu_skills::{
        read_composed_skill_body, render_pinned_skills_block, PinnedSkillConfig,
    };

    let tmp = tempfile::tempdir().unwrap();
    let base_root = tmp.path().join("layer_base");
    let mid_root = tmp.path().join("layer_mid");
    let top_root = tmp.path().join("layer_top");

    let base_md = wsk(
        &base_root.join("skills"),
        "workflow",
        "---\nname: workflow\ndescription: Base workflow\nallowed-tools: [read_file]\ntags: [base_tag]\n---\nLAYER_1_BASE\n",
    );
    let mid_md = wsk(
        &mid_root.join("skills"),
        "workflow",
        "---\nname: workflow\nmode: append\ndescription_append: with org policy\nallowed-tools: [grep]\ntags: [mid_tag]\n---\nLAYER_2_MIDDLE\n",
    );
    let top_md = wsk(
        &top_root.join("skills"),
        "workflow",
        "---\nname: workflow\nmode: append\ndescription-append: and user prefs\nallowed-tools: [edit_file, read_file]\ntags: [top_tag, base_tag]\n---\nLAYER_3_TOP\n",
    );

    // Test via manifest (`inherits` + `skills`) AND via `BundledSkills` paths!
    let manifest = tmp.path().join("stack.jsonc");
    std::fs::write(
        &manifest,
        json!({
            "skills": [
                base_root.join("skills").display().to_string(),
                mid_root.join("skills").display().to_string(),
                top_root.join("skills").display().to_string(),
            ]
        })
        .to_string(),
    )
    .unwrap();
    let from_manifest = impromptu_skills::load_skills(&manifest);
    assert_eq!(from_manifest.len(), 1);
    let wf = &from_manifest[0];
    assert_eq!(wf.path, base_md);
    assert_eq!(wf.overlay_paths, vec![mid_md.clone(), top_md.clone()]);
    assert_eq!(wf.description, "Base workflow with org policy and user prefs");
    assert_eq!(wf.allowed_tools, vec!["read_file", "grep", "edit_file"]);
    assert_eq!(wf.tags, vec!["base_tag", "mid_tag", "top_tag"]);
    assert_eq!(
        read_composed_skill_body(wf).unwrap(),
        "LAYER_1_BASE\n\nLAYER_2_MIDDLE\n\nLAYER_3_TOP"
    );

    // Also verify plugin-bundled 3-layer composition (`BundledSkills.paths`).
    let mut ctx = Context::default();
    ctx.plugin_state_insert(
        BundledSkills::KEY,
        json!({
            "paths": [
                base_root.join("skills"),
                mid_root.join("skills"),
                top_root.join("skills"),
            ]
        }),
    );
    let bundled = Skills {
        no_global_skills: true,
        ..Default::default()
    }
    .discover(&ctx)
    .unwrap();
    assert_eq!(bundled.len(), 1);
    assert_eq!(bundled[0].overlay_paths, vec![mid_md.clone(), top_md.clone()]);
    assert_eq!(
        read_composed_skill_body(&bundled[0]).unwrap(),
        "LAYER_1_BASE\n\nLAYER_2_MIDDLE\n\nLAYER_3_TOP"
    );

    // Multi-root `render_pinned_skills_block` renders base + middle + top seamlessly in order.
    let pinned = render_pinned_skills_block(
        &[PinnedSkillConfig {
            path: "skills/workflow/SKILL.md".into(),
            roles: vec![],
        }],
        Some("worker"),
        &[base_root, mid_root, top_root],
    )
    .unwrap()
    .expect("rendered pinned block");
    assert_eq!(pinned.names, vec!["workflow"]);
    let pos_base = pinned.block.find("LAYER_1_BASE").expect("base body");
    let pos_mid = pinned.block.find("LAYER_2_MIDDLE").expect("middle body");
    let pos_top = pinned.block.find("LAYER_3_TOP").expect("top body");
    assert!(pos_base < pos_mid && pos_mid < pos_top, "block={}", pinned.block);
    assert!(
        pinned.block.contains("overlays=\""),
        "expected overlays attr on <pinned_skill>: {}",
        pinned.block
    );
}

#[test]
fn skill_overlay_replace_default_and_explicit_still_shadows_base_cleanly() {
    use impromptu_skills::read_composed_skill_body;

    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    let append_dir = tmp.path().join("append");
    let replace_default_dir = tmp.path().join("replace_default");
    let replace_explicit_dir = tmp.path().join("replace_explicit");

    wsk(
        &base_dir,
        "alpha",
        "---\nname: alpha\ndescription: Base desc\nallowed-tools: [read_file]\n---\nBASE_ONLY\n",
    );
    wsk(
        &append_dir,
        "alpha",
        "---\nname: alpha\nmode: append\nallowed-tools: [grep]\n---\nAPPEND_ONLY\n",
    );
    let rep_default_md = wsk(
        &replace_default_dir,
        "alpha",
        "---\nname: alpha\ndescription: Default replace desc\nallowed-tools: [edit_file]\n---\nDEFAULT_REPLACE_BODY\n",
    );
    let rep_explicit_md = wsk(
        &replace_explicit_dir,
        "alpha",
        "---\nname: alpha\nmode: replace\ndescription: Explicit replace desc\nallowed-tools: [shell]\n---\nEXPLICIT_REPLACE_BODY\n",
    );

    // Omitted `mode:` shadows base + prior append cleanly.
    let cfg_def = tmp.path().join("def.toml");
    std::fs::write(
        &cfg_def,
        format!(
            "[skills]\npaths = [{:?}, {:?}, {:?}]\nno_global_skills = true\n",
            base_dir.to_string_lossy(),
            append_dir.to_string_lossy(),
            replace_default_dir.to_string_lossy(),
        ),
    )
    .unwrap();
    let mut ctx_def = Context::default();
    ctx_def.set_trusted("config_path", cfg_def.to_string_lossy().into_owned());
    let sk = Skills {
        no_global_skills: true,
        ..Default::default()
    };
    let got_def = sk.discover(&ctx_def).unwrap();
    assert_eq!(got_def.len(), 1);
    assert_eq!(got_def[0].path, rep_default_md);
    assert_eq!(got_def[0].description, "Default replace desc");
    assert_eq!(got_def[0].allowed_tools, vec!["edit_file"]);
    assert!(got_def[0].overlay_paths.is_empty());
    assert_eq!(read_composed_skill_body(&got_def[0]).unwrap(), "DEFAULT_REPLACE_BODY");

    // Explicit `mode: replace` shadows default replace cleanly.
    let cfg_exp = tmp.path().join("exp.toml");
    std::fs::write(
        &cfg_exp,
        format!(
            "[skills]\npaths = [{:?}, {:?}, {:?}, {:?}]\nno_global_skills = true\n",
            base_dir.to_string_lossy(),
            append_dir.to_string_lossy(),
            replace_default_dir.to_string_lossy(),
            replace_explicit_dir.to_string_lossy(),
        ),
    )
    .unwrap();
    let mut ctx_exp = Context::default();
    ctx_exp.set_trusted("config_path", cfg_exp.to_string_lossy().into_owned());
    let got_exp = sk.discover(&ctx_exp).unwrap();
    assert_eq!(got_exp.len(), 1);
    assert_eq!(got_exp[0].path, rep_explicit_md);
    assert_eq!(got_exp[0].description, "Explicit replace desc");
    assert_eq!(got_exp[0].allowed_tools, vec!["shell"]);
    assert!(got_exp[0].overlay_paths.is_empty());
    assert_eq!(read_composed_skill_body(&got_exp[0]).unwrap(), "EXPLICIT_REPLACE_BODY");
}

#[test]
fn skill_overlay_rejects_orphan_append_and_unknown_mode_cleanly() {
    use impromptu_skills::watch::{load_skills_checked, validate_skill_markdown, SkillCatalogWatch};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("skills");
    let bad_md = wsk(
        &root,
        "bad-mode",
        "---\nname: bad-mode\nmode: foo\ndescription: Invalid mode\n---\nBad\n",
    );
    let orphan_md = wsk(
        &root,
        "orphan",
        "---\nname: orphan\nmode: append\n---\nOrphan delta\n",
    );
    let valid_md = wsk(
        &root,
        "good",
        "---\nname: good\ndescription: Healthy skill\n---\nGood body\n",
    );

    // 1. Strict parser/validator rejects unknown string mode, empty mode, and non-string YAML mode.
    let err_foo =
        validate_skill_markdown(&bad_md, &std::fs::read_to_string(&bad_md).unwrap()).unwrap_err();
    assert!(
        err_foo.contains("invalid skill mode 'foo'"),
        "unexpected err: {err_foo}"
    );
    assert!(
        validate_skill_markdown(&bad_md, "---\nname: x\nmode: \"\"\n---\n")
            .unwrap_err()
            .contains("invalid skill mode")
    );
    assert!(
        validate_skill_markdown(&bad_md, "---\nname: x\nmode: [append]\n---\n")
            .unwrap_err()
            .contains("invalid skill mode")
    );

    // 2. Non-strict discovery skips both unknown mode and orphan append without crashing and keeps valid siblings.
    let discovered = impromptu_skills::load_skills(&root);
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].name, "good");
    assert_eq!(discovered[0].path, valid_md);

    // 3. Strict checked loader rejects unknown mode and orphan append cleanly.
    let checked_errs = load_skills_checked(&root, &[], "test").unwrap_err();
    assert!(
        checked_errs.iter().any(|e| e.contains("invalid skill mode 'foo'")),
        "errs={checked_errs:?}"
    );
    std::fs::remove_file(&bad_md).unwrap();
    let orphan_errs = load_skills_checked(&root, &[], "test").unwrap_err();
    assert!(
        orphan_errs
            .iter()
            .any(|e| e.contains("mode: append") && e.contains("no base skill 'orphan'")),
        "errs={orphan_errs:?}"
    );

    // 4. SkillCatalogWatch rolls back cleanly when an overlay becomes orphaned or invalid.
    std::fs::remove_file(&orphan_md).unwrap();
    let ov_root = tmp.path().join("overlays");
    let ov_good = wsk(
        &ov_root,
        "good",
        "---\nname: good\nmode: append\n---\nOVERLAY_V1\n",
    );
    let watch = SkillCatalogWatch::new(
        vec![root.clone(), ov_root.clone()],
        None,
        std::time::Duration::ZERO,
    );
    let snap1 = watch.poll();
    assert_eq!(snap1.generation, 1);
    assert_eq!(snap1.skills.len(), 1);
    assert_eq!(snap1.skills[0].skill.overlay_paths, vec![ov_good.clone()]);

    // Introduce invalid `mode: nope` in overlay -> rolls back to last-known-good snap1.
    std::fs::write(&ov_good, "---\nname: good\nmode: nope\n---\nBROKEN\n").unwrap();
    let snap_bad = watch.refresh_now();
    assert!(watch.rolled_back());
    assert!(watch
        .last_error()
        .as_deref()
        .is_some_and(|e| e.contains("invalid skill mode 'nope'")));
    assert_eq!(snap_bad.generation, 1);
    assert_eq!(snap_bad.skills[0].skill.overlay_paths, vec![ov_good.clone()]);

    // Target nonexistent base skill from overlay -> rolls back cleanly to snap1.
    std::fs::write(
        &ov_good,
        "---\nname: nonexistent-base\nmode: append\n---\nORPHAN\n",
    )
    .unwrap();
    let snap_orphan = watch.refresh_now();
    assert!(watch.rolled_back());
    assert!(watch
        .last_error()
        .as_deref()
        .is_some_and(|e| e.contains("no base skill 'nonexistent-base'")));
    assert_eq!(snap_orphan.generation, 1);
}

#[test]
fn skill_overlay_hot_reload_delta_rollback_and_bust_cache_pinned_refresh() {
    use impromptu_skills::watch::SkillCatalogWatch;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let base_dir = ws.join("skills");
    let ov_dir = tmp.path().join("org_overlay");

    let base_md = wsk(
        &base_dir,
        "flywheel",
        "---\nname: flywheel\ndescription: Base flywheel\nallowed-tools: [read_file]\ntags: [flywheel]\n---\nBASE_PIN_BODY\n",
    );
    let ov_md = wsk(
        &ov_dir,
        "flywheel",
        "---\nname: flywheel\nmode: append\ndescription_append: with org v1\nallowed-tools: [grep]\n---\nORG_OVERLAY_V1\n",
    );

    let cfg = tmp.path().join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\nworkspace = {:?}\npaths = [{:?}, {:?}]\nenforce_allowed_tools = true\nno_global_skills = true\npinned_skills = [{{ path = \"skills/flywheel/SKILL.md\" }}]\n",
            ws.to_string_lossy(),
            base_dir.to_string_lossy(),
            ov_dir.to_string_lossy(),
        ),
    )
    .unwrap();

    // SkillCatalogWatch tracks overlay root edits and bumps generation live.
    let watch = SkillCatalogWatch::new(
        vec![base_dir.clone(), ov_dir.clone()],
        Some(cfg.clone()),
        std::time::Duration::ZERO,
    );
    let w1 = watch.poll();
    assert_eq!(w1.generation, 1);
    assert_eq!(w1.skills[0].skill.overlay_paths, vec![ov_md.clone()]);

    let mut state = impromptu_skills::SkillsTurnState::default();
    state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg),
            cwd: Some(ws),
            no_global_skills: true,
            ..Default::default()
        })
        .unwrap(),
    );

    // Turn 1: freezes index (with base + overlay path), pinned block (base + overlay v1), and unioned allowed_patterns.
    let p1 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t1"})).unwrap();
    let prefix_1 = p1.append_system.clone().expect("turn 1 prefix");
    assert!(
        prefix_1.contains(&format!(
            "- flywheel: Base flywheel with org v1 (path: {}; overlays: [{}])",
            base_md.display(),
            ov_md.display()
        )),
        "prefix_1={prefix_1}"
    );
    assert!(prefix_1.contains("BASE_PIN_BODY"), "prefix_1={prefix_1}");
    assert!(prefix_1.contains("ORG_OVERLAY_V1"), "prefix_1={prefix_1}");
    state.apply_patch(p1);
    let st1: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st1.allowed_patterns, vec!["read_file", "grep"]);
    assert_eq!(st1.reload_generation, 1);

    // Turn 2: edit ONLY the overlay file (body + description_append + new allowed-tool `edit_file`).
    // Default hot-reload keeps turn-1 prefix byte-identical and emits `<skills_delta reloaded=...>`
    // naming BOTH base path and overlay path + re-read cue + locked_tools="edit_file".
    std::fs::write(
        &ov_md,
        "---\nname: flywheel\nmode: append\ndescription_append: with org v2\nallowed-tools: [grep, edit_file]\n---\nORG_OVERLAY_V2\n",
    )
    .unwrap();
    let w2 = watch.refresh_now();
    assert_eq!(w2.generation, 2);

    let p2 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t2"})).unwrap();
    assert_eq!(
        p2.append_system.as_deref(),
        Some(prefix_1.as_str()),
        "overlay hot-reload must preserve turn-1 prefix byte-for-byte"
    );
    let delta2 = p2
        .append_messages
        .iter()
        .find(|m| m.content.contains("<skills_delta "))
        .map(|m| m.content.as_str())
        .expect("expected <skills_delta> after overlay edit");
    let expected_reloaded = format!(
        "flywheel (path: {}; overlays: [{}]; description: Base flywheel with org v2)",
        base_md.display(),
        ov_md.display()
    );
    assert!(
        delta2.contains(&expected_reloaded),
        "expected overlay path + updated description in reloaded attr, got: {delta2}"
    );
    assert!(delta2.contains(impromptu_skills::RELOADED_SKILLS_REREAD_CUE));
    assert!(delta2.contains("locked_tools=\"edit_file\""));
    state.apply_patch(p2);
    let st2: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st2.reload_generation, 2);
    assert_eq!(st2.allowed_patterns, vec!["read_file", "grep"]);

    // Turn 3: corrupt overlay with unknown mode -> atomic rollback to last-known-good without corrupting prefix.
    std::fs::write(&ov_md, "---\nname: flywheel\nmode: bogus\n---\nBROKEN\n").unwrap();
    let p3 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t3"})).unwrap();
    assert_eq!(p3.append_system.as_deref(), Some(prefix_1.as_str()));
    assert!(p3
        .append_messages
        .iter()
        .any(|m| m.content.contains("<skills_reload_error rolled_back=\"true\"")));
    state.apply_patch(p3);
    let st3: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(st3.rolled_back);

    // Turn 4: restore valid overlay v2 and run `/skills reload --bust-cache` -> refreshes
    // frozen index, pinned block (BASE_PIN_BODY + ORG_OVERLAY_V2), and unioned allowed-tools!
    std::fs::write(
        &ov_md,
        "---\nname: flywheel\nmode: append\ndescription_append: with org v2\nallowed-tools: [grep, edit_file]\n---\nORG_OVERLAY_V2\n",
    )
    .unwrap();
    let p4 = impromptu_skills::handle_turn_start(
        &state,
        &json!({"user_input": "/skills reload --bust-cache"}),
    )
    .unwrap();
    let prefix_4 = p4.append_system.clone().expect("busted prefix");
    assert!(
        prefix_4.contains("Base flywheel with org v2"),
        "prefix_4={prefix_4}"
    );
    assert!(prefix_4.contains("BASE_PIN_BODY"), "prefix_4={prefix_4}");
    assert!(prefix_4.contains("ORG_OVERLAY_V2"), "prefix_4={prefix_4}");
    assert!(!prefix_4.contains("ORG_OVERLAY_V1"), "stale overlay v1 must be replaced");
    state.apply_patch(p4);
    let st4: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert!(!st4.rolled_back);
    assert_eq!(st4.allowed_patterns, vec!["read_file", "grep", "edit_file"]);

    // Turn 5: remove overlay file -> emits `<skills_delta reloaded>` on base path, and subsequent
    // `handle_skills_reload(..., true)` + turn refreshes pinned block and index back to base-only.
    std::fs::remove_file(&ov_md).unwrap();
    let p5 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t5"})).unwrap();
    assert_eq!(p5.append_system.as_deref(), Some(prefix_4.as_str()));
    assert!(
        p5.append_messages.iter().any(|m| {
            m.content.contains("<skills_delta ")
                && m.content.contains(&format!(
                    "reloaded=\"flywheel (path: {}; description: Base flywheel)\"",
                    base_md.display()
                ))
                && !m.content.contains("overlays: [")
                && m.content.contains(impromptu_skills::RELOADED_SKILLS_REREAD_CUE)
        }),
        "expected reload delta after overlay removal, got {:?}",
        p5.append_messages
    );
    state.apply_patch(p5);

    let arm = impromptu_skills::handle_skills_reload(&state, true).unwrap();
    state.apply_patch(arm);
    let p6 = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "t6"})).unwrap();
    let prefix_6 = p6.append_system.clone().expect("post-removal prefix");
    assert!(prefix_6.contains("BASE_PIN_BODY"));
    assert!(!prefix_6.contains("ORG_OVERLAY_V2"));
    assert!(!prefix_6.contains("overlays: ["));
    state.apply_patch(p6);
    let st6: SkillsState =
        serde_json::from_value(state.plugin_state[SkillsState::KEY].clone()).unwrap();
    assert_eq!(st6.allowed_patterns, vec!["read_file"]);
    assert!(st6.overlay_paths.is_empty());
}

#[test]
fn pinned_skill_with_workspace_append_overlay_resolves_base_and_preserves_three_layer_order() {
    use impromptu_skills::{render_pinned_skills_block, PinnedSkillConfig};

    let tmp = tempfile::tempdir().unwrap();
    let base_root = tmp.path().join("base_root");
    let org_dir = tmp.path().join("org_skills");
    let ws_root = tmp.path().join("ws_root");

    let base_md = wsk(
        &base_root.join("skills"),
        "flywheel",
        "---\nname: flywheel\ndescription: Base flywheel\n---\nPIN_LAYER_1_BASE\n",
    );
    let org_md = wsk(
        &org_dir,
        "flywheel",
        "---\nname: flywheel\nmode: append\n---\nPIN_LAYER_2_ORG\n",
    );
    let ws_md = wsk(
        &ws_root.join("skills"),
        "flywheel",
        "---\nname: flywheel\nmode: append\n---\nPIN_LAYER_3_WORKSPACE\n",
    );

    // 1. Direct `render_pinned_skills_block` with `roots = [ws_root, base_root]` (matching
    //    `confined_roots` order where workspace precedes base): picks `base_root` as base
    //    instead of erroring on `ws_root`'s `mode: append`, and appends `ws_root` overlay.
    let direct = render_pinned_skills_block(
        &[PinnedSkillConfig {
            path: "skills/flywheel/SKILL.md".into(),
            roles: vec![],
        }],
        Some("worker"),
        &[ws_root.clone(), base_root.clone()],
    )
    .unwrap()
    .expect("rendered pinned block");
    let d_base = direct.block.find("PIN_LAYER_1_BASE").expect("base body");
    let d_ws = direct
        .block
        .find("PIN_LAYER_3_WORKSPACE")
        .expect("workspace overlay body");
    assert!(d_base < d_ws, "block={}", direct.block);

    // 2. Orphan `mode: append` with ZERO `Replace` matches across all roots still errors cleanly.
    let orphan_err = render_pinned_skills_block(
        &[PinnedSkillConfig {
            path: "skills/flywheel/SKILL.md".into(),
            roles: vec![],
        }],
        Some("worker"),
        std::slice::from_ref(&ws_root),
    )
    .unwrap_err();
    assert!(
        orphan_err.contains("uses mode: append without a base skill"),
        "unexpected err: {orphan_err}"
    );

    // 3. End-to-end `handle_turn_start` where `confined_roots` orders `[ws_root, base_root]`
    //    (cfg lives in `base_root`) and `paths = [base_root/skills, org_dir]`:
    //    catalog composes `base -> org -> workspace` and pinned block MUST render in exact
    //    `base -> org -> workspace` order (not `base -> workspace -> org`).
    let cfg = base_root.join("impromptu.toml");
    std::fs::write(
        &cfg,
        format!(
            "[skills]\nworkspace = {:?}\npaths = [{:?}, {:?}]\nno_global_skills = true\npinned_skills = [{{ path = \"skills/flywheel/SKILL.md\" }}]\n",
            ws_root.to_string_lossy(),
            base_root.join("skills").to_string_lossy(),
            org_dir.to_string_lossy(),
        ),
    )
    .unwrap();
    let mut state = impromptu_skills::SkillsTurnState::default();
    state.plugin_state.insert(
        impromptu_skills::SkillsConfigState::KEY.into(),
        serde_json::to_value(impromptu_skills::SkillsConfigState {
            config_path: Some(cfg),
            cwd: Some(ws_root),
            no_global_skills: true,
            ..Default::default()
        })
        .unwrap(),
    );
    let patch = impromptu_skills::handle_turn_start(&state, &json!({"user_input": "go"})).unwrap();
    let prefix = patch.append_system.expect("pinned + index prefix");
    let pos_base = prefix.find("PIN_LAYER_1_BASE").expect("base in pinned");
    let pos_org = prefix.find("PIN_LAYER_2_ORG").expect("org in pinned");
    let pos_ws = prefix
        .find("PIN_LAYER_3_WORKSPACE")
        .expect("workspace in pinned");
    assert!(
        pos_base < pos_org && pos_org < pos_ws,
        "expected base -> org -> workspace order, got:\n{prefix}"
    );
    let expected_overlays_attr = format!("overlays=\"{}, {}\"", org_md.display(), ws_md.display());
    assert!(
        prefix.contains(&expected_overlays_attr),
        "expected {expected_overlays_attr} in:\n{prefix}"
    );
    assert!(
        prefix.contains(&format!(
            "(path: {}; overlays: [{}, {}])",
            base_md.display(),
            org_md.display(),
            ws_md.display()
        )),
        "expected index overlays in order:\n{prefix}"
    );
}

#[test]
fn per_session_skill_dedup_covers_inline_injections_path_hints_user_invocations_and_compaction_reset() {
    use impromptu_skills::{
        handle_compaction_done, handle_turn_start, SharedDecision, SharedDecisions,
        SkillsConfigState, SkillsState, SkillsSyncState,
    };
    use impromptu_skills::SkillsTurnState as State;

    let tmp = tempfile::tempdir().unwrap();
    let sk_dir = tmp.path().join("skills");
    wsk(
        &sk_dir,
        "path-hint-skill",
        "---\nname: path-hint-skill\ndescription: Path hinted skill\ntags: [kvcache]\n---\nHINTED_BODY",
    );
    let mut state = State::default();
    state.plugin_state.insert(
        SkillsConfigState::KEY.into(),
        serde_json::to_value(SkillsConfigState {
            paths: vec![sk_dir.to_string_lossy().into_owned()],
            no_global_skills: true,
            role: Some("worker".into()),
            ..Default::default()
        })
        .unwrap(),
    );
    state.plugin_state.insert(
        SharedDecisions::KEY.into(),
        serde_json::to_value(SharedDecisions {
            decisions: vec![SharedDecision {
                id: "create-layout".into(),
                title: "Create Layout".into(),
                body: "INLINE_DECISION_BODY_REPEATED".into(),
                roles: vec!["worker".into()],
                enabled: true,
                ..Default::default()
            }],
        })
        .unwrap(),
    );

    // Turn 1: both inline decision (`decision-create-layout`) and path hint (`path-hint-skill`) emit once.
    let p1 = handle_turn_start(&state, &json!({"user_input": "work on kvcache"})).unwrap();
    let m1: String = p1.append_messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(m1.contains("INLINE_DECISION_BODY_REPEATED"), "turn 1 must inject inline body: {m1}");
    assert!(m1.contains("<skill_hint name=\"path-hint-skill\""), "turn 1 must hint path skill: {m1}");
    state.apply_patch(p1);

    // Turn 2 with matching auto triggers: BOTH inline injection and path hint are deduplicated!
    let p2 = handle_turn_start(&state, &json!({"user_input": "more kvcache work"})).unwrap();
    assert!(
        p2.append_messages.is_empty(),
        "turn 2 repeat auto matches must emit 0 <skill_hint> messages, got: {:?}",
        p2.append_messages
    );
    let st2: SkillsState =
        serde_json::from_value(p2.plugin_state_patch[SkillsState::KEY].clone()).unwrap();
    assert!(st2.turn_usage.iter().any(|u| u.name == "decision-create-layout" && u.mode == "deduped"));
    assert!(st2.turn_usage.iter().any(|u| u.name == "path-hint-skill" && u.mode == "deduped"));
    state.apply_patch(p2);

    // Turn 3 with explicit `/path-hint-skill` (`user_slash`): still surfaces explicit command, while
    // `decision-create-layout` (`auto_role`) remains deduplicated.
    let p3 = handle_turn_start(&state, &json!({"user_input": "please run /path-hint-skill"})).unwrap();
    let m3: String = p3.append_messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(m3.contains("<skill_hint name=\"path-hint-skill\" trigger=\"user_slash\""), "got: {m3}");
    assert!(!m3.contains("INLINE_DECISION_BODY_REPEATED"));
    state.apply_patch(p3);

    // `compaction.done` clears `sent_turn_hints` so Turn 4 after compaction can re-surface cleanly once.
    let pc = handle_compaction_done(&state, &json!({"compaction_count": 1})).unwrap();
    state.apply_patch(pc);
    let sync_after_c: SkillsSyncState =
        serde_json::from_value(state.plugin_state[SkillsSyncState::KEY].clone()).unwrap();
    assert!(sync_after_c.sent_turn_hints.is_empty());

    let p4 = handle_turn_start(&state, &json!({"user_input": "post-compaction kvcache"})).unwrap();
    let m4: String = p4.append_messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(m4.contains("INLINE_DECISION_BODY_REPEATED"));
    assert!(m4.contains("<skill_hint name=\"path-hint-skill\""));
    state.apply_patch(p4);

    // Even when a skill catalog reload fails & rolls back (clearing/reusing last-good catalog),
    // `sent_turn_hints` must stay persisted so Turn 6 does not re-inject already-sent hints.
    let pc2 = handle_compaction_done(&state, &json!({"compaction_count": 2})).unwrap();
    state.apply_patch(pc2);
    wsk(&sk_dir, "broken-skill", "---\nname: [unterminated\n---\nBAD");
    let p5 = handle_turn_start(&state, &json!({"user_input": "kvcache rollback turn"})).unwrap();
    let m5: String = p5.append_messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(m5.contains("INLINE_DECISION_BODY_REPEATED"));
    assert!(m5.contains("skills_reload_error"));
    state.apply_patch(p5);

    let p6 = handle_turn_start(&state, &json!({"user_input": "kvcache after rollback"})).unwrap();
    let m6: String = p6.append_messages.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(!m6.contains("INLINE_DECISION_BODY_REPEATED"), "rollback branch must persist sent_turn_hints: {m6}");
    assert!(!m6.contains("<skill_hint name=\"path-hint-skill\""), "rollback branch must dedup path hints: {m6}");
}

#[test]
fn skill_to_skill_meta_reexports_and_validates_in_blaze() {
    let raw = "---\nname: race\ndescription: Run blinded races.\ntags: [race, eval]\nargument-hint: <scope_id>\n---\nBody\n";
    let skill = parse_skill_markdown("skill/race/SKILL.md", raw).unwrap();
    let meta: impromptu_skills::SkillMeta = skill.to_skill_meta();
    meta.validate().unwrap();
    assert_eq!(meta.name, "race");
    assert_eq!(meta.description, "Run blinded races.");
    assert_eq!(meta.path, "skill/race/SKILL.md");
    assert_eq!(meta.tags, vec!["race", "eval"]);
    assert_eq!(meta.argument_hint.as_deref(), Some("<scope_id>"));
}


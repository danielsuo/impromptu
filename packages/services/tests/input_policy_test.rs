//! Core tests for [`GetInput`] and native [`ToolPolicy`] dispatch gating.

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, OutputTurnExt};
#[path = "../../../packages/turn/tests/common/mod.rs"]
mod common;

use common::{reply_calls, reply_text, run_turn, tc, with_test_turn_driver, MockModel};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{allows_tool_patterns, glob_match, ModelReply, Part, ToolCall};
use impromptu_services::{
    parse_terminal_input_line, ContextPolicyExt, GetInput, InputHandler, InputRequest,
    InputResponse, ToolPolicy,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn with_gi(mut c: Context, gi: GetInput) -> Context {
    gi.register(&mut c);
    c
}

#[tokio::test] // allow_core_test
async fn core_get_input_tool_handles_schemas_media_validation_spawn_and_guards() {
    let seen = Arc::new(Mutex::new(0usize));
    let audio =
        Part::InlineData { mime_type: "audio/wav".into(), data_base64: "UklGRmRlbW8=".into() };
    let (scb, acb) = (seen.clone(), audio.clone());
    let (es, bs) = (json!({"type":"STRING","enum":["dev","prod"]}), json!({"type":"BOOLEAN"}));
    let os = json!({"type":"OBJECT","properties":{"n":{"type":"INTEGER"}},"required":["n"]});
    let gs = |p: &str, s: Value| json!({"prompt": p, "input_schema": s});
    let specs = [
        json!({"prompt":"T?"}),
        gs("E", es.clone()),
        gs("G?", bs.clone()),
        gs("C", os),
        json!({"prompt":"audio","accept_media":["audio/*"]}),
        gs("rej-e", es.clone()),
        json!({"prompt":"rej-p"}),
        json!({"prompt":"rej-b64"}),
        json!({"prompt":"   "}),
        gs("x", json!("bad")),
        json!({"prompt":"x","accept_media":["bad","a/b/c"," / "]}),
        json!({"prompt":"x","timeout_ms":0}),
    ];
    let calls: Vec<_> =
        specs.into_iter().enumerate().map(|(i, a)| tc(&format!("g{i}"), "get_input", a)).collect();
    let child_call = reply_calls(vec![tc("cg1", "get_input", gs("Child?", bs.clone()))]);
    let m = Arc::new(MockModel::scripted(vec![
        reply_calls(calls),
        reply_text("done"),
        child_call,
        reply_text("child ok"),
    ]));
    let h: InputHandler = Arc::new(move |req: InputRequest| {
        let (scb, acb) = (scb.clone(), acb.clone());
        Box::pin(async move {
            *scb.lock().unwrap() += 1;
            let (v, p) = match req.prompt.as_str() {
                "T?" => (json!("canary"), vec![]),
                "E" => (json!("prod"), vec![]),
                "G?" | "Child?" => (json!(true), vec![]),
                "C" => (json!({"n":3}), vec![]),
                "audio" => (json!("attached"), vec![acb]),
                "rej-e" => (json!("staging"), vec![]),
                "rej-p" => (
                    json!("ok"),
                    vec![Part::InlineData {
                        mime_type: "bad-mime".into(),
                        data_base64: "AAAA".into(),
                    }],
                ),
                "rej-b64" => (
                    json!("ok"),
                    vec![Part::InlineData {
                        mime_type: "image/png".into(),
                        data_base64: "not!base64".into(),
                    }],
                ),
                o => return Err(o.into()),
            };
            Ok(InputResponse { value: v, parts: p })
        })
    });
    let ctx = with_gi(Context::with_model(m), GetInput::new(h));
    let cloned = ctx.clone();
    let st = run_turn(ctx, "go").await.unwrap();
    let st_child = run_turn(cloned, "c").await.unwrap();
    let n = *seen.lock().unwrap();
    assert_eq!((st.turns, st.messages.last().unwrap().content.as_str(), n), (1, "done", 9));
    assert_eq!(st_child.messages.last().unwrap().content.as_str(), "child ok");
    let res = &st.messages.iter().find(|m| !m.results.is_empty()).unwrap().results.clone();
    for (i, w) in ["canary", "prod", "true", "3", "attached"].iter().enumerate() {
        assert!(res[i].output.as_ref().unwrap().contains(w));
    }
    let r4: InputResponse = serde_json::from_str(res[4].output.as_ref().unwrap()).unwrap();
    assert_eq!(r4.parts, [audio]);
    for (i, k) in
        ["enum", "MIME", "base64", "invalid", "invalid", "invalid", "invalid"].iter().enumerate()
    {
        assert!(res[5 + i].output.as_ref().unwrap_err().contains(k));
    }

    let no_h = reply_calls(vec![tc("n", "get_input", json!({"prompt":"hi"}))]);
    let ni = Arc::new(MockModel::scripted(vec![no_h, reply_text("ok")]));
    let st_ni =
        run_turn(with_gi(Context::with_model(ni), GetInput::reject_headless()), "go").await.unwrap();
    let ni_r = &st_ni.messages.iter().flat_map(|m| &m.results).next().unwrap().output;
    assert!(ni_r.as_ref().unwrap_err().contains("InputHandler"));

    let sm = Arc::new(MockModel::dynamic(|msgs| {
        let l = msgs.last().unwrap();
        if !l.results.is_empty() {
            return reply_text(&format!("h:{}", l.results[0].output.as_ref().unwrap_err()));
        }
        let p = if l.content == "to" {
            json!({"prompt":"w","timeout_ms":50})
        } else {
            json!({"prompt":"w"})
        };
        reply_calls(vec![tc("g", "get_input", p)])
    }));
    let slow = || {
        GetInput::handler(|_| async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(Default::default())
        })
    };
    let t0 = Instant::now();
    let r_to = run_turn(with_gi(Context::with_model(sm.clone()), slow()), "to").await.unwrap();
    assert!(
        r_to.messages.last().unwrap().content.contains("deadline exceeded")
            && t0.elapsed() < Duration::from_secs(2)
    );
    let (cancel, tc0) = (CancellationToken::new(), Instant::now());
    let tr = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        tr.cancel();
    });
    let mut cc = with_test_turn_driver(Context::with_model(sm));
    cc.cancel = cancel;
    let c_err = run_turn(with_gi(cc, slow()), "c").await;
    assert!(c_err.unwrap_err() == "cancelled" && tc0.elapsed() < Duration::from_secs(2));

    let obj = json!({"type":"OBJECT","properties":{"env":{"type":"STRING"}},"required":["env"]});
    let pt = parse_terminal_input_line;
    assert_eq!((pt("yes\n", Some(&bs)), pt("n\n", Some(&bs))), (Ok(json!(true)), Ok(json!(false))));
    assert!(pt("maybe\n", Some(&bs)).is_err() && pt("staging\n", Some(&es)).is_err());
    assert_eq!(pt("42\n", Some(&json!({"type":"INTEGER"}))), Ok(json!(42)));
    assert_eq!(pt("1\n", Some(&json!({"enum":[1,2]}))), Ok(json!(1)));
    assert!(pt("3\n", Some(&json!({"enum":[1,2]}))).is_err());
    assert_eq!(pt("{\"env\":\"prod\"}\n", Some(&obj)), Ok(json!({"env":"prod"})));
    assert_eq!(pt("hello\n", None), Ok(json!("hello")));

    let nh: InputHandler = Arc::new(|_| {
        Box::pin(async { Ok(InputResponse { value: json!("new-ok"), parts: vec![] }) })
    });
    let nm = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("x", "get_input", json!({"prompt":"p"}))]),
        reply_text("ok"),
    ]));
    let nst = run_turn(with_gi(Context::with_model(nm), GetInput::new(nh)), "go").await.unwrap();
    assert!(nst
        .messages
        .iter()
        .flat_map(|m| &m.results)
        .next()
        .unwrap()
        .output
        .as_ref()
        .unwrap()
        .contains("new-ok"));
}

#[tokio::test] // allow_core_test
async fn core_tool_policy_enforces_allow_deny_check_and_skill_patterns() {
    assert!(allows_tool_patterns(&[], "anything"));
    assert!(allows_tool_patterns(&["\"a_*\"".into(), "read_?".into()], "a_tool"));
    assert!(allows_tool_patterns(&["read_?".into()], "read_x"));
    assert!(!allows_tool_patterns(&["read_?".into()], "read_xy"));
    assert!(glob_match("tool_[0-9]", "tool_5") && !glob_match("tool_[0-9]", "tool_a"));
    assert!(glob_match("tool_[!0-9]", "tool_a") && !glob_match("tool_[!0-9]", "tool_5"));

    let mut policy = ToolPolicy::default().allow(["read_*", "bash"]).deny(["bash"]);
    policy.check = Some(Arc::new(|tc| {
        if tc.name == "read_secret" {
            Err("destructive or restricted read_secret blocked".into())
        } else {
            Ok(())
        }
    }));
    let model = Arc::new(MockModel::scripted(vec![
        Ok(ModelReply {
            calls: vec![
                ToolCall { id: "1".into(), name: "bash".into(), args: json!({}), signature: None },
                ToolCall {
                    id: "2".into(),
                    name: "read_secret".into(),
                    args: json!({}),
                    signature: None,
                },
                ToolCall {
                    id: "3".into(),
                    name: "write_file".into(),
                    args: json!({}),
                    signature: None,
                },
                ToolCall {
                    id: "4".into(),
                    name: "read_ok".into(),
                    args: json!({}),
                    signature: None,
                },
                ToolCall {
                    id: "5".into(),
                    name: "return_output".into(),
                    args: json!({}),
                    signature: None,
                },
            ],
            ..Default::default()
        }),
        Ok(ModelReply { text: "policy-done".into(), ..Default::default() }),
    ]));
    let mut ctx = with_test_turn_driver(Context::with_model(model.clone()).with_tool_policy(policy));
    for name in ["bash", "read_secret", "write_file", "read_ok", "return_output"] {
        ctx.tool(Func::tool(
            json!({"name": name, "description": name, "parameters": {"type": "object"}}),
            move |_| async move { Ok(Output::text("ran")) },
        ));
    }
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "test policy"})));
    });
    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("policy-done"));
    let shown: Vec<_> = model.tool_schemas.lock().unwrap()[0]
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(shown, vec!["read_ok", "read_secret", "return_output"]);
    let res = ctx.turn_state().messages.iter().find(|m| !m.results.is_empty()).unwrap().results.clone();
    assert!(res[0].output.as_deref().unwrap_err().contains("deny list"));
    assert!(res[1].output.as_deref().unwrap_err().contains("restricted read_secret"));
    assert!(res[2].output.as_deref().unwrap_err().contains("blocked by"));
    assert_eq!(res[3].output.as_deref(), Ok("ran"));
    assert_eq!(res[4].output.as_deref(), Ok("ran"));
}

#[tokio::test] // allow_core_test
async fn core_door_class_enforces_max_door_and_one_way_confirmation() {
    use impromptu_turn::DoorClass;

    // 1. `max_door = Read` hides TwoWay and OneWay from model schemas and blocks calls.
    let policy_ro = ToolPolicy::default().with_max_door(DoorClass::Read);
    let model = Arc::new(MockModel::scripted(vec![
        Ok(ModelReply {
            calls: vec![
                ToolCall { id: "1".into(), name: "inspect".into(), args: json!({}), signature: None },
                ToolCall { id: "2".into(), name: "edit".into(), args: json!({}), signature: None },
                ToolCall { id: "3".into(), name: "deploy".into(), args: json!({}), signature: None },
            ],
            ..Default::default()
        }),
        Ok(ModelReply { text: "ro-done".into(), ..Default::default() }),
    ]));
    let mut ctx = with_test_turn_driver(Context::with_model(model.clone()).with_tool_policy(policy_ro));
    ctx.tool(
        Func::tool(
            json!({"name": "inspect", "description": "r", "parameters": {"type": "object"}}),
            |_| async { Ok(Output::text("read-ok")) },
        )
        .with_door(DoorClass::Read),
    );
    ctx.tool(
        Func::tool(
            json!({"name": "edit", "description": "w", "parameters": {"type": "object"}}),
            |_| async { Ok(Output::text("edit-ok")) },
        )
        .with_door(DoorClass::TwoWay),
    );
    ctx.tool(
        Func::tool(
            json!({"name": "deploy", "description": "d", "parameters": {"type": "object"}}),
            |_| async { Ok(Output::text("deploy-ok")) },
        )
        .with_door(DoorClass::OneWay),
    );
    assert_eq!(ctx.tool_doors().get("inspect"), Some(&DoorClass::Read));
    assert_eq!(ctx.tool_doors().get("edit"), Some(&DoorClass::TwoWay));
    assert_eq!(ctx.tool_doors().get("deploy"), Some(&DoorClass::OneWay));
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "check ro"})));
    });
    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("ro-done"));
    let shown: Vec<_> = model.tool_schemas.lock().unwrap()[0]
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(shown, vec!["inspect"]);
    let res = ctx.turn_state().messages.iter().find(|m| !m.results.is_empty()).unwrap().results.clone();
    assert_eq!(res[0].output.as_deref(), Ok("read-ok"));
    assert!(res[1].output.as_deref().unwrap_err().contains("max_door"));
    assert!(res[2].output.as_deref().unwrap_err().contains("max_door"));

    // 2. `GetInput::into_door_confirm()` gates OneWay actions via human prompt.
    let prompts = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let pr = prompts.clone();
    let gi = GetInput::new(Arc::new(move |req| {
        pr.lock().unwrap().push(req.prompt.clone());
        Box::pin(async move {
            let allow = req.prompt.contains("safe_push");
            Ok(InputResponse { value: json!(allow), parts: vec![] })
        })
    }));
    let policy_confirm = ToolPolicy::default().with_door_confirm(gi.into_door_confirm());
    let m2 = Arc::new(MockModel::scripted(vec![
        Ok(ModelReply {
            calls: vec![
                ToolCall { id: "a".into(), name: "safe_push".into(), args: json!({}), signature: None },
                ToolCall { id: "b".into(), name: "nuke_all".into(), args: json!({}), signature: None },
            ],
            ..Default::default()
        }),
        Ok(ModelReply { text: "confirm-done".into(), ..Default::default() }),
    ]));
    let mut ctx2 = with_test_turn_driver(Context::with_model(m2).with_tool_policy(policy_confirm));
    for name in ["safe_push", "nuke_all"] {
        ctx2.tool(
            Func::tool(
                json!({"name": name, "description": name, "parameters": {"type": "object"}}),
                move |_| async move { Ok(Output::text("executed")) },
            )
            .with_door(DoorClass::OneWay),
        );
    }
    ctx2.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    });
    let out2 = ctx2.run().await.unwrap();
    assert_eq!(out2.as_text(), Some("confirm-done"));
    assert_eq!(prompts.lock().unwrap().len(), 2);
    let res2 = ctx2.turn_state().messages.iter().find(|m| !m.results.is_empty()).unwrap().results.clone();
    assert_eq!(res2[0].output.as_deref(), Ok("executed"));
    assert!(res2[1].output.as_deref().unwrap_err().contains("declined"));

    // 3. Unknown non-empty IMP_TOOL_POLICY_MAX_DOOR must fail closed to DoorClass::Read.
    assert_eq!(ToolPolicy::parse_max_door_value(""), None);
    assert_eq!(ToolPolicy::parse_max_door_value("two_way"), Some(DoorClass::TwoWay));
    assert_eq!(ToolPolicy::parse_max_door_value("one_way"), Some(DoorClass::OneWay));
    assert_eq!(ToolPolicy::parse_max_door_value("read-only"), Some(DoorClass::Read));
    assert_eq!(ToolPolicy::parse_max_door_value("typo"), Some(DoorClass::Read));
}

#[tokio::test]
async fn resource_scoping_blocks_path_shell_net_bypasses_and_emits_anti_circumvention() {
    use impromptu_turn::{DoorClass, TurnState as State};
    use impromptu_services::{ResourceScopeRule, RoleToolPolicyConfig};

    let cfg: RoleToolPolicyConfig = serde_json::from_value(json!({
        "max_door": "OneWay",
        "allow_resources": ["write_file:src/**", "command:cargo test", "net:*.github.com"],
        "deny_resources": ["write_file:src/secrets/**"]
    }))
    .unwrap();
    let policy = ToolPolicy::from_role_config(&cfg);
    let st = State::default();

    // Path scoping + lexical traversal guard + deny_resources precedence.
    let ok_write = ToolCall {
        id: "1".into(),
        name: "edit_file".into(),
        args: json!({"path": "src/lib.rs"}),
        signature: None,
    };
    assert!(policy.check_call_with_door(&st, &ok_write, DoorClass::TwoWay).await.is_ok());

    for bad_path in ["src/../Cargo.toml", "../../etc/passwd", "src/secrets/key.pem", "Cargo.toml"] {
        let tc = ToolCall {
            id: "2".into(),
            name: "edit_file".into(),
            args: json!({"path": bad_path}),
            signature: None,
        };
        let err = policy.check_call_with_door(&st, &tc, DoorClass::TwoWay).await.unwrap_err();
        assert!(err.contains("do NOT attempt to circumvent"), "{bad_path}: {err}");
    }

    // Unscoped Read remains permitted when allow_resources only scopes Write/Exec/Net.
    let ok_read = ToolCall {
        id: "3".into(),
        name: "read_file".into(),
        args: json!({"path": "Cargo.toml"}),
        signature: None,
    };
    assert!(policy.check_call_with_door(&st, &ok_read, DoorClass::Read).await.is_ok());

    // Shell command prefix scoping + compound clause/subshell/redirection guards.
    let ok_cmd = ToolCall {
        id: "4".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "cargo test --lib"}),
        signature: None,
    };
    assert!(policy.check_call_with_door(&st, &ok_cmd, DoorClass::OneWay).await.is_ok());

    for bad_cmd in [
        "cargo test && rm -rf /",
        "cargo test; whoami",
        "cargo test $(cat /etc/passwd)",
        "cargo test > src/overwrite.rs",
        "cargo test_evil",
    ] {
        let tc = ToolCall {
            id: "5".into(),
            name: "run_shell_command".into(),
            args: json!({"command": bad_cmd}),
            signature: None,
        };
        let err = policy.check_call_with_door(&st, &tc, DoorClass::OneWay).await.unwrap_err();
        assert!(err.contains("do NOT attempt to circumvent"), "{bad_cmd}: {err}");
    }

    // Domain scoping.
    let ok_net = ToolCall {
        id: "6".into(),
        name: "fetch".into(),
        args: json!({"url": "https://api.github.com/repos/foo"}),
        signature: None,
    };
    assert!(policy.check_call_with_door(&st, &ok_net, DoorClass::Read).await.is_ok());
    let bad_net = ToolCall {
        id: "7".into(),
        name: "fetch".into(),
        args: json!({"url": "https://evil-github.com/leak"}),
        signature: None,
    };
    assert!(policy
        .check_call_with_door(&st, &bad_net, DoorClass::Read)
        .await
        .unwrap_err()
        .contains("do NOT attempt to circumvent"));

    // Invalid shorthand fails closed during deserialization.
    assert!(serde_json::from_value::<ResourceScopeRule>(json!("bogus:target")).is_err());
    assert!(serde_json::from_value::<ResourceScopeRule>(json!("write_file:")).is_err());

    // P0 #1: deny_resources fails closed on root-escaping `..` paths even without allow_resources.
    let deny_only = ToolPolicy::default().with_deny_resources([
        ResourceScopeRule::parse("read_file:**/.env").unwrap(),
        ResourceScopeRule::parse("command:rm -rf").unwrap(),
        ResourceScopeRule::parse("command:git push").unwrap(),
    ]);
    let escaped_read = ToolCall {
        id: "p0_1".into(),
        name: "read_file".into(),
        args: json!({"path": "../.env"}),
        signature: None,
    };
    assert!(deny_only.check_call_with_door(&st, &escaped_read, DoorClass::Read).await.is_err());

    // P0 #2: deny_resources blocks quote, env-assignment, and path-prefix bypasses.
    for bypass in ["r'm' -rf /", "git \"push\"", "FOO=1 git push", "/bin/rm -rf /"] {
        let tc = ToolCall {
            id: "p0_2".into(),
            name: "run_shell_command".into(),
            args: json!({"command": bypass}),
            signature: None,
        };
        assert!(
            deny_only.check_call_with_door(&st, &tc, DoorClass::OneWay).await.is_err(),
            "expected deny_resources to block bypass '{bypass}'"
        );
    }
}

#[tokio::test]
async fn tainted_state_clamps_to_read_monotonically_and_runtime_allow_respects_hard_blocks() {
    use impromptu_turn::{DoorClass, TurnState as State, StatePatch};
    use impromptu_services::ResourceScopeRule;

    // Runtime grant can escalate soft max_door / allow_resources blocks, never deny or taint.
    let policy = ToolPolicy::default()
        .with_max_door(DoorClass::Read)
        .deny(["rm_rf"])
        .with_deny_resources([ResourceScopeRule::parse("write_file:.env*").unwrap()])
        .with_allow_resources([ResourceScopeRule::parse("write_file:src/**").unwrap()])
        .with_runtime_allow(Arc::new(|q| {
            q.call.name == "edit_file"
                || q.call.name == "rm_rf"
                || q.call.name == "deploy"
        }));

    let clean = State::default();
    let edit_src = ToolCall {
        id: "1".into(),
        name: "edit_file".into(),
        args: json!({"path": "src/main.rs"}),
        signature: None,
    };
    let edit_cargo = ToolCall {
        id: "2".into(),
        name: "edit_file".into(),
        args: json!({"path": "Cargo.toml"}),
        signature: None,
    };
    let edit_env = ToolCall {
        id: "3".into(),
        name: "edit_file".into(),
        args: json!({"path": ".env.local"}),
        signature: None,
    };
    let rm_rf = ToolCall { id: "4".into(), name: "rm_rf".into(), args: json!({}), signature: None };

    // Escalated by runtime_allow when untainted and not in deny/deny_resources.
    assert!(policy.check_call_with_door(&clean, &edit_src, DoorClass::TwoWay).await.is_ok());
    assert!(policy.check_call_with_door(&clean, &edit_cargo, DoorClass::TwoWay).await.is_ok());
    // Hard blocks cannot be escalated by runtime_allow.
    assert!(policy.check_call_with_door(&clean, &edit_env, DoorClass::TwoWay).await.is_err());
    assert!(policy.check_call_with_door(&clean, &rm_rf, DoorClass::OneWay).await.is_err());

    // Mid-turn taint is monotonic and clamps all non-Read tools immediately.
    let model = Arc::new(MockModel::scripted(vec![
        Ok(ModelReply {
            calls: vec![ToolCall {
                id: "t1".into(),
                name: "web_read".into(),
                args: json!({}),
                signature: None,
            }],
            ..Default::default()
        }),
        Ok(ModelReply {
            calls: vec![
                ToolCall {
                    id: "t2".into(),
                    name: "edit_file".into(),
                    args: json!({"path": "src/main.rs"}),
                    signature: None,
                },
                ToolCall {
                    id: "t3".into(),
                    name: "untaint_attempt".into(),
                    args: json!({}),
                    signature: None,
                },
            ],
            ..Default::default()
        }),
        Ok(ModelReply { text: "taint-done".into(), ..Default::default() }),
    ]));
    let mut ctx = with_test_turn_driver(Context::with_model(model.clone()).with_tool_policy(policy));
    ctx.tool(
        Func::tool(
            json!({"name": "web_read", "description": "r", "parameters": {"type": "object"}}),
            |_| async {
                let mut out = Output::text("untrusted");
                out = out.with_patch(StatePatch { tainted: Some(true), ..Default::default() });
                Ok(out)
            },
        )
        .with_door(DoorClass::Read),
    );
    ctx.tool(
        Func::tool(
            json!({"name": "untaint_attempt", "description": "u", "parameters": {"type": "object"}}),
            |_| async {
                let mut out = Output::text("ok");
                out = out.with_patch(StatePatch { tainted: Some(false), ..Default::default() });
                Ok(out)
            },
        )
        .with_door(DoorClass::Read),
    );
    ctx.tool(
        Func::tool(
            json!({"name": "edit_file", "description": "w", "parameters": {"type": "object"}}),
            |_| async { Ok(Output::text("edited")) },
        )
        .with_door(DoorClass::TwoWay),
    );
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    });
    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("taint-done"));
    assert!(ctx.turn_state().tainted, "State::tainted must remain monotonic even if patch sets false");

    // On step 2 (after web_read set tainted=true), edit_file was stripped from tool_specs.
    let schemas = model.tool_schemas.lock().unwrap();
    let step2_names: Vec<_> =
        schemas[1].iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect();
    assert!(!step2_names.contains(&"edit_file".to_string()), "step2: {step2_names:?}");

    // And the direct edit_file call in step 2 was blocked by taint clamp.
    let step2_res =
        ctx.turn_state().messages.iter().filter(|m| !m.results.is_empty()).nth(1).unwrap().results.clone();
    let err = step2_res[0].output.as_deref().unwrap_err();
    assert!(err.contains("tainted") && err.contains("do NOT attempt to circumvent"), "{err}");
}

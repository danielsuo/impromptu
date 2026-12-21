//! Live NDJSON binary & `MethodSpec` contract parity tests for `plugins/skills/`.

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    CallbackMode,
    EventParams,
    HelloParams,
    HelloReply,
    PluginPolicyConfig,
    ShutdownParams,
    StateView,
    ToolsListParams,
    ToolsListResult,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{validate_hello_methods, EventHandleResult};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_turn::schema_for;
use impromptu_skills::{
    config_schema, find_skills_bin, methods, plugin::plugin_builder, skills_host_methods,
    skills_plugin_methods, skills_rpc_methods, SkillsAppStartPayload, SkillsPluginConfig,
    SkillsReloadParams, SkillsReloadResult, SkillsToolCallPayload, SkillsToolDonePayload,
    SkillsTurnDonePayload, SkillsTurnStartPayload, EVENT_APP_START, EVENT_TOOL_CALL,
    EVENT_TOOL_DONE, EVENT_TURN_DONE, EVENT_TURN_START, METHOD_SKILLS_RELOAD, PLUGIN_NAME,
    PLUGIN_VERSION, RPC_VERSION, SKILLS_CALLBACK_SPECS, SKILLS_CAPABILITIES,
    SKILLS_CONSUMED_EVENTS, SKILLS_PLUGIN_TOML, SKILLS_TABLE_NAMES,
};
#[cfg(feature = "store")]
use impromptu_skills::{AgentSkill, RoleSkill, SkillPath};
#[cfg(feature = "store")]
use impromptu_store::StoreRecord;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;

fn by_method(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn sort_specs(mut specs: Vec<MethodSpec>) -> Vec<MethodSpec> {
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

fn parse_toml_string_array(toml_src: &str, key: &str) -> Vec<String> {
    let prefix = format!("{key} = [");
    let line = toml_src
        .lines()
        .find(|l| l.trim_start().starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing `{prefix}...` in plugin.toml"));
    let inner = line
        .split_once('[')
        .and_then(|(_, rest)| rest.rsplit_once(']'))
        .map(|(inside, _)| inside)
        .unwrap_or_else(|| panic!("malformed array on line `{line}`"));
    inner
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[test]
fn skills_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = skills_plugin_methods();
    let host_methods = skills_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(host_methods.is_empty());
    assert_eq!(sort_specs(all_methods.clone()), sort_specs(plugin_methods.clone()));
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, false, true, false, false, &plugin_methods)
        .unwrap();

    // Full MethodSpec equality (method, kind, schemas, description) against PluginBuilder.
    let builder_methods = plugin_builder().method_specs().unwrap();
    assert_eq!(by_method(builder_methods), by_method(plugin_methods));
    assert!(skills_rpc_methods()
        .iter()
        .any(|m| m.method == METHOD_SKILLS_RELOAD));

    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        SKILLS_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert_eq!(manifest.name, PLUGIN_NAME);
    assert_eq!(manifest.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(manifest.rpc_version, RPC_VERSION);
    assert_eq!(
        parse_toml_string_array(SKILLS_PLUGIN_TOML, "consumes"),
        SKILLS_CONSUMED_EVENTS
    );

    assert_eq!(manifest.callbacks.len(), SKILLS_CALLBACK_SPECS.len());
    for (cb, expected) in manifest.callbacks.iter().zip(SKILLS_CALLBACK_SPECS.iter()) {
        assert_eq!(cb.pattern, expected.pattern);
        assert_eq!(cb.mode, CallbackMode::Blocking);
        assert_eq!(cb.state, StateView::Own);
        assert_eq!(cb.timeout_ms, Some(expected.timeout_ms));
        assert_eq!(cb.on_timeout, expected.on_timeout);
    }

    let expected_tables: BTreeSet<&str> = SKILLS_TABLE_NAMES.iter().copied().collect();
    for tname in SKILLS_TABLE_NAMES {
        assert!(
            SKILLS_PLUGIN_TOML.contains(&format!("name = \"{tname}\"")),
            "plugin.toml missing [[tables]] entry for {tname}"
        );
    }
    let read_tables: BTreeSet<String> =
        parse_toml_string_array(SKILLS_PLUGIN_TOML, "read_tables")
            .into_iter()
            .collect();
    let write_tables: BTreeSet<String> =
        parse_toml_string_array(SKILLS_PLUGIN_TOML, "write_tables")
            .into_iter()
            .collect();
    let expected_tables_owned: BTreeSet<String> =
        expected_tables.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(read_tables, expected_tables_owned);
    assert_eq!(write_tables, expected_tables_owned);

    assert_eq!(
        parse_toml_string_array(SKILLS_PLUGIN_TOML, "allow"),
        SKILLS_CAPABILITIES
    );
    assert!(SKILLS_PLUGIN_TOML.contains("allow_in_subagent = true"));

    #[cfg(feature = "store")]
    {
        assert_eq!(
            BTreeSet::from([
                impromptu_skills::store::Skill::SCHEMA.name,
                RoleSkill::SCHEMA.name,
                AgentSkill::SCHEMA.name,
                SkillPath::SCHEMA.name,
            ]),
            expected_tables
        );
    }
}

#[test]
fn skills_config_and_payload_schemas_and_null_defaulting() {
    assert_eq!(
        SkillsPluginConfig::from_plugin_value(&Value::Null).unwrap(),
        SkillsPluginConfig::default()
    );
    assert_eq!(
        SkillsPluginConfig::from_plugin_value(&json!({})).unwrap(),
        SkillsPluginConfig::default()
    );
    assert_eq!(
        SkillsPluginConfig::from_plugin_value(&json!({
            "paths": null,
            "workspace": null,
            "enforce_allowed_tools": null,
            "no_global_skills": null,
            "skills_cli": null
        }))
        .unwrap(),
        SkillsPluginConfig::default()
    );

    let valid = SkillsPluginConfig::from_plugin_value(&json!({
        "paths": ["/tmp/skills"],
        "workspace": "/tmp/ws",
        "enforce_allowed_tools": true,
        "no_global_skills": true,
        "skills_cli": "/tmp/cli-skills"
    }))
    .unwrap();
    assert_eq!(valid.paths, vec!["/tmp/skills"]);
    assert_eq!(valid.workspace.as_deref(), Some("/tmp/ws"));
    assert!(valid.enforce_allowed_tools);
    assert!(valid.no_global_skills);
    assert_eq!(valid.skills_cli.as_deref(), Some("/tmp/cli-skills"));

    for bad in [
        json!("not-an-object"),
        json!(123),
        json!([]),
        json!({"unknown_key": true}),
        json!({"paths": ["   "]}),
        json!({"paths": ["bad\0path"]}),
        json!({"workspace": ""}),
        json!({"skills_cli": "   "}),
    ] {
        let err = SkillsPluginConfig::from_plugin_value(&bad)
            .expect_err(&format!("expected -32602 for {bad}"));
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
    }

    let cfg_schema = config_schema();
    assert_eq!(cfg_schema, SkillsPluginConfig::json_schema());
    assert_eq!(cfg_schema["additionalProperties"], json!(false));
    assert_eq!(cfg_schema["properties"]["workspace"]["minLength"], json!(1));
    assert_eq!(cfg_schema["properties"]["skills_cli"]["minLength"], json!(1));

    let ui_schema = SkillsPluginConfig::ui_config_schema();
    assert_eq!(ui_schema["section"], json!(PLUGIN_NAME));
    assert!(ui_schema["fields"].is_array());

    // `tool.call` payload keeps `"name"` required + minLength=1.
    let tc_schema = schema_for::<SkillsToolCallPayload>();
    let required = tc_schema["required"]
        .as_array()
        .expect("tool.call schema must declare required");
    assert!(required.iter().any(|v| v == "name"), "{tc_schema}");
    assert_eq!(tc_schema["properties"]["name"]["minLength"], json!(1));

    for bad_tc in [
        Value::Null,
        json!("bad"),
        json!({}),
        json!({"name": null}),
        json!({"name": ""}),
        json!({"name": "   "}),
        json!({"name": "bad\0tool"}),
    ] {
        let err = SkillsToolCallPayload::from_event_payload(&bad_tc)
            .expect_err(&format!("expected -32602 for tool.call {bad_tc}"));
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
    }

    // `turn.start` null defaulting + bound enforcement.
    let ts = SkillsTurnStartPayload::from_event_payload(&json!({
        "user_input": null,
        "cwd": null,
        "task_id": null,
        "path": null,
        "paths": null,
        "changed_files": null,
        "files": null,
        "bust_cache": null
    }))
    .unwrap();
    assert_eq!(ts, SkillsTurnStartPayload::default());
    assert!(
        SkillsTurnStartPayload::from_event_payload(&json!({"bust_cache": true}))
            .unwrap()
            .bust_cache
    );
    assert_eq!(
        SkillsTurnStartPayload::from_event_payload(&json!({"bust_cache": "yes"}))
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidParams.code()
    );
    let reload_schema = schema_for::<SkillsReloadParams>();
    assert_eq!(reload_schema["additionalProperties"], json!(false));
    assert_eq!(
        serde_json::from_value::<SkillsReloadParams>(json!({})).unwrap(),
        SkillsReloadParams { bust_cache: false }
    );
    assert_eq!(
        serde_json::from_value::<SkillsReloadParams>(json!({"bust_cache": null})).unwrap(),
        SkillsReloadParams { bust_cache: false }
    );
    assert!(serde_json::from_value::<SkillsReloadParams>(json!({"unknown": 1})).is_err());
    assert_eq!(
        SkillsTurnStartPayload::from_event_payload(&Value::Null).unwrap(),
        SkillsTurnStartPayload::default()
    );
    for bad_ts in [
        json!("bad"),
        json!({"cwd": "  "}),
        json!({"task_id": ""}),
        json!({"path": ""}),
        json!({"paths": [""]}),
        json!({"paths": "not-an-array"}),
    ] {
        let err = SkillsTurnStartPayload::from_event_payload(&bad_ts)
            .expect_err(&format!("expected -32602 for turn.start {bad_ts}"));
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
    }

    assert_eq!(
        SkillsAppStartPayload::from_event_payload(&Value::Null).unwrap(),
        SkillsAppStartPayload::default()
    );
    assert_eq!(
        SkillsAppStartPayload::from_event_payload(&json!({"cwd": "  "}))
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidParams.code()
    );
    assert_eq!(
        SkillsTurnDonePayload::from_event_payload(&json!(["bad"]))
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidParams.code()
    );
    assert_eq!(
        SkillsToolDonePayload::from_event_payload(&json!({"ok": true, "call": {"name": ""}}))
            .unwrap_err()
            .code,
        RpcErrorCode::InvalidParams.code()
    );
}

#[tokio::test]
async fn live_ndjson_skills_binary_matches_contract_and_validates_params() {
    let bin = find_skills_bin().expect("impromptu-skills binary must be discoverable");

    // 1. Invalid `plugin/hello` config fails closed with -32602 (InvalidParams).
    for bad_cfg in [
        json!("not-an-object"),
        json!({ "unknown_key": 1 }),
        json!({ "paths": ["  "] }),
        json!({ "skills_cli": "" }),
    ] {
        let mut child = Command::new(&bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn impromptu-skills");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());
        let err = peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    config: bad_cfg.clone(),
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("invalid config must fail closed");
        assert_eq!(
            err.code,
            RpcErrorCode::InvalidParams.code(),
            "expected -32602 for {bad_cfg}: {err:?}"
        );
        peer.close();
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    // 2. Valid `plugin/hello` -> `rpc/methods` -> `tools/list` -> `event/handle` -> `plugin/shutdown`.
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let mut child = Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-skills");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = Arc::new(RpcPeer::spawn(stdout, stdin, RpcRegistry::new()));

    let hello_raw = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                config: Value::Null,
                host: impromptu_core::plugin::HostContext {
                    cwd: Some(ws.clone()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello(null)");
    let hello: HelloReply = serde_json::from_value(hello_raw).unwrap();
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, RPC_VERSION);
    assert_eq!(
        hello.config_schema,
        Some(SkillsPluginConfig::ui_config_schema())
    );
    assert_eq!(hello.events.len(), SKILLS_CALLBACK_SPECS.len());
    for (cb, expected) in hello.events.iter().zip(SKILLS_CALLBACK_SPECS.iter()) {
        assert_eq!(cb.pattern, expected.pattern);
        assert_eq!(cb.timeout_ms, Some(expected.timeout_ms));
        assert_eq!(cb.on_timeout, expected.on_timeout);
    }

    let rpc_methods_raw = peer
        .call(
            RPC_METHODS_METHOD,
            Value::Null,
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("rpc/methods");
    let rpc_methods: Vec<MethodSpec> = serde_json::from_value(rpc_methods_raw).unwrap();
    assert_eq!(
        sort_specs(hello.methods.clone()),
        sort_specs(rpc_methods),
        "plugin/hello.methods drifted from rpc/methods"
    );
    assert_eq!(
        sort_specs(hello.methods),
        sort_specs(skills_plugin_methods()),
        "live plugin/hello.methods drifted from skills_plugin_methods()"
    );

    let tools_list: ToolsListResult = peer
        .call_typed(
            METHOD_TOOLS_LIST,
            &ToolsListParams::default(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("tools/list");
    assert!(tools_list.tools.is_empty());

    // `skills/reload` RPC validates params strictly and supports default vs opt-in bust_cache.
    let bad_reload = peer
        .call(
            METHOD_SKILLS_RELOAD,
            json!({"unknown_key": true}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("skills/reload must reject unknown keys");
    assert_eq!(bad_reload.code, RpcErrorCode::InvalidParams.code());
    let reload_default: SkillsReloadResult = peer
        .call_typed(
            METHOD_SKILLS_RELOAD,
            &SkillsReloadParams::default(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("skills/reload default");
    assert_eq!(
        reload_default,
        SkillsReloadResult {
            ok: true,
            bust_cache: false,
            pending_bust_cache: false,
        }
    );

    // Invalid `event/handle` payloads fail closed with -32602.
    for (kind, payload) in [
        (EVENT_APP_START, json!(["not-an-object"])),
        (EVENT_TURN_START, json!({"cwd": "  "})),
        (EVENT_TURN_DONE, json!("not-an-object")),
        (EVENT_TOOL_CALL, json!({})),
        (EVENT_TOOL_CALL, json!({"name": "  "})),
        (EVENT_TOOL_DONE, json!({"ok": true, "call": {"name": ""}})),
    ] {
        let err = peer
            .call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: kind.into(),
                    turn: 1,
                    payload: payload.clone(),
                    state: Some(json!({})),
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err(&format!("expected -32602 for {kind} {payload}"));
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
    }

    // Valid lifecycle sequence succeeds end-to-end.
    for (kind, payload) in [
        (EVENT_APP_START, json!({})),
        (EVENT_TURN_START, json!({"user_input": "hello"})),
        (EVENT_TOOL_CALL, json!({"id": "c1", "name": "read_file", "args": {}})),
        (
            EVENT_TOOL_DONE,
            json!({"ok": true, "call": {"id": "c1", "name": "read_file", "args": {}}}),
        ),
        (EVENT_TURN_DONE, json!({})),
    ] {
        let res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: kind.into(),
                    turn: 1,
                    payload,
                    state: Some(json!({})),
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("valid {kind} failed: {e:?}"));
        assert!(res.patch.is_some());
    }

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "rpc_contract_test done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("impromptu-skills shutdown timeout")
        .unwrap();
    assert!(status.success(), "impromptu-skills exited with {status}");

    // 3. Valid non-null `plugin/hello` config (`paths`, `no_global_skills`, `enforce_allowed_tools`)
    // is accepted and applied cleanly in `on_event_handle`.
    let skill_dir = tmp.path().join("custom-skills");
    std::fs::create_dir_all(skill_dir.join("hello-skill")).unwrap();
    std::fs::write(
        skill_dir.join("hello-skill/SKILL.md"),
        "---\nname: hello-skill\ndescription: Custom contract skill\n---\nUse hello-skill.\n",
    )
    .unwrap();

    let mut child = Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-skills");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());
    peer.call(
        METHOD_PLUGIN_HELLO,
        serde_json::to_value(HelloParams {
            rpc_version: RPC_VERSION,
            config: json!({
                "paths": [skill_dir.display().to_string()],
                "no_global_skills": true,
                "enforce_allowed_tools": true }),
            host: impromptu_core::plugin::HostContext {
                cwd: Some(ws),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap(),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .expect("plugin/hello(valid non-null)");

    let turn_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 1,
                payload: json!({"user_input": "please use hello-skill"}),
                state: Some(json!({})),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("turn.start with configured skill path");
    let patch = turn_res.patch.unwrap();
    assert!(
        patch
            .append_system
            .as_deref()
            .unwrap_or("")
            .contains("hello-skill"),
        "expected configured SkillsPluginConfig.paths to load hello-skill: {patch:?}"
    );
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "rpc_contract_test valid cfg done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("impromptu-skills shutdown timeout")
        .unwrap();
    assert!(status.success(), "impromptu-skills exited with {status}");
}

#[tokio::test]
async fn skills_and_skill_guards_inproc_and_oop_disable_matrix() {
    use impromptu_core::{Context, Plugin};
    use impromptu_core::plugin::{
        ConfigReloadParams,
        ConfigReloadResult,
        GroupConfigEntry,
        METHOD_CONFIG_RELOAD,
    };
    use impromptu_turn::TurnState;
    use impromptu_skills::{
        handle_tool_call_with_policy, handle_turn_start_capability_only, SkillGuards, Skills,
        SKILL_GUARDS_NAME, STATE_SKILLS_GUARD, STATE_SKILLS_LOADED,
    };
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let skill_dir = tmp.path().join("skills").join("guarded-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: guarded-skill\ndescription: Guarded skill\nallowed-tools:\n  - read_file\n---\n# Guarded\nUse read_file only.\n",
    )
    .unwrap();

    // 1. Contract metadata check for `Skills` ("skills") and `SkillGuards` ("skill_guards").
    let mut ctx = Context::new();
    let skills = Skills {
        paths: vec![tmp.path().join("skills").to_string_lossy().into_owned()],
        no_global_skills: true,
        enforce_allowed_tools: Some(true),
        ..Default::default()
    };
    assert_eq!(Plugin::name(&skills), "skills");
    Plugin::register(&skills, &mut ctx).unwrap();
    let guards = SkillGuards::default();
    assert_eq!(Plugin::name(&guards), SKILL_GUARDS_NAME);
    Plugin::register(&guards, &mut ctx).unwrap();
    let gf = ctx
        .funcs
        .iter()
        .find(|f| f.name == "skill_guards.policy")
        .expect("skill_guards.policy registered");
    assert_eq!(gf.meta["scope"], json!("agent"));
    assert_eq!(gf.meta["requires"], json!(["skills", "turn"]));
    assert_eq!(
        gf.meta["state_keys"]["reads"],
        json!([STATE_SKILLS_LOADED, STATE_SKILLS_GUARD])
    );
    assert_eq!(gf.meta["state_keys"]["writes"], json!([STATE_SKILLS_GUARD]));

    // 2. In-proc matrix: `Skills` loads & writes `skills.loaded`; `SkillGuards` enabled blocks
    //    `bash` outside `allowed-tools` while allowing `read_file`; `SkillGuards` disabled keeps
    //    the skill loaded and allows `bash`.
    let mut st = TurnState::default();
    st.plugin_state.insert(
        "skills.config".into(),
        serde_json::to_value(skills.to_config_state(None, None, Some(tmp.path().to_path_buf())))
            .unwrap(),
    );
    let cap_patch = handle_turn_start_capability_only(
        &st,
        &json!({"user_input": "please apply guarded-skill"}),
    )
    .unwrap();
    assert!(cap_patch.plugin_state_patch.contains_key(STATE_SKILLS_LOADED));
    assert!(!cap_patch.plugin_state_patch.contains_key(STATE_SKILLS_GUARD));
    for (k, v) in cap_patch.plugin_state_patch {
        st.plugin_state.insert(k, v);
    }
    assert!(handle_tool_call_with_policy(&st, &json!({"name": "read_file"}), &guards).is_ok());
    assert!(handle_tool_call_with_policy(&st, &json!({"name": "bash"}), &guards).is_err());
    let disabled_guards = SkillGuards {
        enabled: false,
        ..Default::default()
    };
    assert!(
        handle_tool_call_with_policy(&st, &json!({"name": "bash"}), &disabled_guards).is_ok()
    );

    // 3. OOP `impromptu-skills`: default blocks `bash`; live `config/reload` disabling
    //    `skill_guards` keeps skill discovery active while letting `bash` pass!
    let bin = find_skills_bin().expect("impromptu-skills binary built");
    let mut child = Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-skills");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let hreply: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker-sg".into(),
                config: json!({
                    "paths": [tmp.path().join("skills").to_string_lossy()],
                    "no_global_skills": true,
                    "enforce_allowed_tools": true }),
                host: impromptu_core::plugin::HostContext {
                    cwd: Some(tmp.path().to_path_buf()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(hreply.events.iter().any(|c| c.pattern == EVENT_TOOL_CALL));

    let ts: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 1,
                payload: json!({"user_input": "please apply guarded-skill"}),
                state: Some(json!({})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let patch_map = ts.patch.unwrap().plugin_state_patch;
    assert!(patch_map.contains_key(STATE_SKILLS_LOADED));
    let state_json = json!({"plugin_state": patch_map});

    // Blocked while `skill_guards` is enabled:
    let blocked = peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TOOL_CALL.into(),
                turn: 1,
                payload: json!({"name": "bash", "args": {"command": "echo hi"}}),
                state: Some(state_json.clone()),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    assert!(blocked.is_err(), "bash should be blocked when skill_guards is enabled");

    // Live reload disables `skill_guards` while keeping `skills` enabled:
    let rr: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: BTreeMap::from([(
                    SKILL_GUARDS_NAME.into(),
                    GroupConfigEntry {
                        enabled: false,
                        config: json!({}),
                    },
                )]),
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(rr.ok);
    assert_eq!(rr.active_groups, vec!["skills".to_string()]);

    let allowed = peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TOOL_CALL.into(),
                turn: 1,
                payload: json!({"name": "bash", "args": {"command": "echo hi"}}),
                state: Some(state_json),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    assert!(allowed.is_ok(), "bash must pass once skill_guards is disabled: {allowed:?}");

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "skill_guards matrix done".into(),
            })
            .unwrap(),
        )
        .await;
    peer.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

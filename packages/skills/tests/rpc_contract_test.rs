//! Live NDJSON binary & `MethodSpec` contract parity tests for `packages/skills/`.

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
use impromptu_core::rpc::{
    schema_for, MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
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
use impromptu_core::state::StoreRecord;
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
    let mut expected_read_tables = expected_tables_owned.clone();
    expected_read_tables.insert("store_members".to_string());
    assert_eq!(read_tables, expected_read_tables);
    assert_eq!(write_tables, expected_tables_owned);
    assert!(!write_tables.contains("store_members"));
    assert!(
        !SKILLS_PLUGIN_TOML.contains("name = \"store_members\""),
        "skills must not claim [[tables]] ownership of store_members"
    );

    assert_eq!(
        parse_toml_string_array(SKILLS_PLUGIN_TOML, "allow"),
        SKILLS_CAPABILITIES
    );
    assert!(!SKILLS_CAPABILITIES.contains(&"graph.write"));
    assert!(!SKILLS_CAPABILITIES.contains(&"events.emit"));
    assert!(SKILLS_PLUGIN_TOML.contains("allow_in_subagent = true"));
    let parsed_spec = impromptu_core::plugin::plugin_spec_from_manifest_toml(
        PLUGIN_NAME,
        SKILLS_PLUGIN_TOML,
        std::path::PathBuf::from("."),
        &impromptu_core::plugin::PluginPolicyConfig {
            enabled: Some(true),
            grant_manifest: true,
            ..Default::default()
        },
    )
    .expect("plugin.toml must parse and validate cleanly");
    assert_eq!(parsed_spec.name, PLUGIN_NAME);
    assert!(parsed_spec
        .allowed
        .allows(impromptu_core::plugin::Capability::Tables));
    assert!(parsed_spec
        .allowed
        .allows(impromptu_core::plugin::Capability::GraphRead));
    assert!(!parsed_spec
        .allowed
        .allows(impromptu_core::plugin::Capability::GraphWrite));
    assert!(!parsed_spec
        .allowed
        .allows(impromptu_core::plugin::Capability::EventsEmit));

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
    use impromptu_skills::SkillsTurnState as TurnState;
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

#[tokio::test]
async fn m1_3j_oop_and_inproc_turn_store_gating_preserves_bust_cache_and_guards() {
    use impromptu_core::plugin::{EventEnvelope, HostContext};
    use impromptu_core::{Context, Event, Input, Plugin};
    use impromptu_skills::{
        handle_capability_event_for_input, PinnedSkillConfig, Skills, SkillsTurnState,
        EVENT_COMPACTION_DONE, STATE_SKILLS_LOADED,
    };
    use impromptu_turn::{ContextTurnExt, StatePatch};

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let sk_root = tmp.path().join("skills");
    let alpha_dir = sk_root.join("alpha-host");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&alpha_dir).unwrap();
    std::fs::write(ws.join("AGENTS.md"), "INPROC_AGENTS_CANARY\n").unwrap();
    let alpha_md = alpha_dir.join("SKILL.md");
    std::fs::write(
        &alpha_md,
        "---\nname: alpha-host\ndescription: Alpha host skill\nallowed-tools:\n  - read_file\n---\nALPHA_BODY_V1\n",
    )
    .unwrap();
    let pinned_md = ws.join("pinned").join("SKILL.md");
    std::fs::create_dir_all(pinned_md.parent().unwrap()).unwrap();
    std::fs::write(
        &pinned_md,
        "---\nname: pinned-host\ndescription: Pinned host skill\n---\nPINNED_V1\n",
    )
    .unwrap();

    // 1. OOP `impromptu-skills` gating, bust_cache preservation, malformed scopes, and SkillGuards.
    let bin = find_skills_bin().expect("impromptu-skills binary built");
    let mut child = Command::new(&bin)
        .env("HOME", tmp.path().join("empty-home"))
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_STORE_SOCKET")
        .env_remove("IMP_STORE_SOCKET_BACKEND")
        .env_remove("IMP_STORE_AUTH_TOKEN")
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_NO_AGENTS_MD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-skills");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker-gate".into(),
                config: json!({
                    "paths": [sk_root.to_string_lossy()],
                    "workspace": ws.to_string_lossy(),
                    "no_global_skills": true,
                    "enforce_allowed_tools": true,
                    "pinned_skills": [{"path": "pinned/SKILL.md"}]
                }),
                host: HostContext {
                    cwd: Some(ws.clone()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    let call_ev = |kind: &str,
                   turn: u64,
                   payload: Value,
                   state: Value,
                   trusted: BTreeMap<String, Value>| {
        let peer = peer.clone();
        let params = EventParams {
            kind: kind.into(),
            turn,
            payload,
            state: Some(state),
            state_meta: None,
        };
        let env = EventEnvelope::from_parts(&params, trusted);
        async move {
            peer.call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &env,
                Some(Duration::from_secs(5)),
                None,
            )
            .await
        }
    };

    let personal_trusted = BTreeMap::from([(
        "turn_store".to_string(),
        json!({
            "origin_alias": "default",
            "origin_profile": "personal",
            "allowed_read": ["default", "team-a"],
            "allowed_write": ["default"]
        }),
    )]);
    let shared_trusted = BTreeMap::from([(
        "turn_store".to_string(),
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"]
        }),
    )]);

    let t1 = call_ev(
        EVENT_TURN_START,
        1,
        json!({"user_input": "please use alpha-host"}),
        json!({}),
        personal_trusted.clone(),
    )
    .await
    .unwrap();
    let t1_patch = t1.patch.unwrap();
    let t1_sys = t1_patch.append_system.as_deref().unwrap_or("");
    assert!(t1_sys.contains("alpha-host"), "personal turn 1 missing alpha-host: {t1_sys}");
    assert!(t1_patch.plugin_state_patch.contains_key(STATE_SKILLS_LOADED));
    let personal_state = json!({"plugin_state": t1_patch.plugin_state_patch});

    // Add beta-host, mutate pinned skill, and arm bust_cache before a shared turn.
    let beta_dir = sk_root.join("beta-host");
    std::fs::create_dir_all(&beta_dir).unwrap();
    std::fs::write(
        beta_dir.join("SKILL.md"),
        "---\nname: beta-host\ndescription: Beta host skill\n---\nBETA_BODY_V1\n",
    )
    .unwrap();
    std::fs::write(
        &pinned_md,
        "---\nname: pinned-host\ndescription: Pinned host skill\n---\nPINNED_V2\n",
    )
    .unwrap();
    let armed: SkillsReloadResult = peer
        .call_typed(
            METHOD_SKILLS_RELOAD,
            &SkillsReloadParams { bust_cache: true },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(armed.ok && armed.pending_bust_cache);

    let tmp_str = tmp.path().to_string_lossy().into_owned();
    for (kind, payload, state) in [
        (
            EVENT_TURN_START,
            json!({"user_input": "use alpha-host and beta-host"}),
            json!({}),
        ),
        (
            EVENT_TURN_START,
            json!({"user_input": "use alpha-host and beta-host"}),
            personal_state.clone(),
        ),
        (
            EVENT_COMPACTION_DONE,
            json!({"compaction_count": 1}),
            personal_state.clone(),
        ),
        (EVENT_TURN_DONE, json!({}), personal_state.clone()),
    ] {
        let res = call_ev(kind, 2, payload, state, shared_trusted.clone())
            .await
            .unwrap_or_else(|e| panic!("shared {kind} failed: {e:?}"));
        let patch = res.patch.unwrap_or_default();
        assert_eq!(patch, StatePatch::default(), "shared {kind} must return empty patch");
        let raw = serde_json::to_string(&patch).unwrap();
        for needle in [
            "alpha-host",
            "beta-host",
            "PINNED_V",
            "Available Skills",
            "<skill_hint",
            "<skills_delta",
            tmp_str.as_str(),
        ] {
            assert!(!raw.contains(needle), "shared {kind} leaked {needle}: {raw}");
        }
    }

    // Malformed turn_store fails closed on turn.start/compaction.done and returns Ok(default) on
    // turn.done without leaking URI passwords or consuming bust_cache.
    let secret = "s3cr3t_pw_99";
    for bad in [
        json!("not-an-object"),
        json!({}),
        json!({"origin_alias": "default"}),
        json!({"origin_alias": format!("postgres://u:{secret}@db.example.com/x"), "origin_profile": "personal"}),
        json!({"origin_alias": "default", "origin_profile": "bogus"}),
        json!({"origin_alias": "default", "origin_profile": "personal", "acl_hash": "../escape"}),
        json!({"origin_alias": "default", "origin_profile": "personal", "allowed_write": "nope"}),
    ] {
        let bad_t = BTreeMap::from([("turn_store".to_string(), bad.clone())]);
        let ts_err = match call_ev(
            EVENT_TURN_START,
            3,
            json!({"user_input": "hi"}),
            json!({}),
            bad_t.clone(),
        )
        .await
        {
            Err(e) => e,
            Ok(ok) => panic!("malformed turn_store must error on turn.start ({bad}): {ok:?}"),
        };
        assert!(!ts_err.message.contains(secret), "leaked secret: {}", ts_err.message);
        let cd_err = match call_ev(
            EVENT_COMPACTION_DONE,
            3,
            json!({"compaction_count": 2}),
            personal_state.clone(),
            bad_t.clone(),
        )
        .await
        {
            Err(e) => e,
            Ok(ok) => panic!("malformed turn_store must error on compaction.done ({bad}): {ok:?}"),
        };
        assert!(!cd_err.message.contains(secret), "leaked secret: {}", cd_err.message);
        let td_ok = call_ev(EVENT_TURN_DONE, 3, json!({}), personal_state.clone(), bad_t)
            .await
            .unwrap_or_else(|e| panic!("malformed turn_store must not abort turn.done: {e:?}"));
        assert_eq!(td_ok.patch.unwrap_or_default(), StatePatch::default());
    }

    let still_armed: SkillsReloadResult = peer
        .call_typed(
            METHOD_SKILLS_RELOAD,
            &SkillsReloadParams { bust_cache: false },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(still_armed.pending_bust_cache, "shared/malformed turns must preserve bust_cache_slot");

    // SkillGuards remain intact on tool.call / tool.done even on shared envelopes.
    let denied = call_ev(
        EVENT_TOOL_CALL,
        2,
        json!({"name": "bash", "args": {"command": "echo hi"}}),
        personal_state.clone(),
        shared_trusted.clone(),
    )
    .await;
    assert!(denied.is_err(), "SkillGuards must still block bash on tool.call");
    let allowed = call_ev(
        EVENT_TOOL_CALL,
        2,
        json!({"name": "read_file", "args": {}}),
        personal_state.clone(),
        shared_trusted.clone(),
    )
    .await;
    assert!(allowed.is_ok(), "SkillGuards must allow read_file: {allowed:?}");
    let tdone = call_ev(
        EVENT_TOOL_DONE,
        2,
        json!({"ok": true, "call": {"id": "c1", "name": "read_file", "args": {}}}),
        personal_state.clone(),
        shared_trusted.clone(),
    )
    .await;
    assert!(tdone.is_ok(), "tool.done must remain intact: {tdone:?}");

    // Next personal turn consumes bust_cache_slot and refreshes the frozen index with beta-host.
    let t2 = call_ev(
        EVENT_TURN_START,
        4,
        json!({"user_input": "hello"}),
        personal_state,
        personal_trusted,
    )
    .await
    .unwrap();
    let t2_sys = t2.patch.unwrap().append_system.unwrap_or_default();
    assert!(
        t2_sys.contains("beta-host"),
        "next personal turn must fire preserved bust_cache and include beta-host: {t2_sys}"
    );
    let cleared: SkillsReloadResult = peer
        .call_typed(
            METHOD_SKILLS_RELOAD,
            &SkillsReloadParams { bust_cache: false },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(!cleared.pending_bust_cache, "personal turn must consume bust_cache_slot");

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    peer.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;

    // 2. In-proc `skills.capability` gating (app.start, turn.start, compaction.done).
    let run_inproc = |kind: &str,
                      payload: Value,
                      trusted: BTreeMap<String, Value>,
                      seed_ps: BTreeMap<String, Value>| {
        let sk_root = sk_root.clone();
        let ws = ws.clone();
        let kind = kind.to_string();
        async move {
            let mut ctx = Context::new();
            let skills = Skills {
                paths: vec![sk_root.to_string_lossy().into_owned()],
                workspace: Some(ws.clone()),
                cwd: Some(ws),
                no_global_skills: true,
                pinned_skills: vec![PinnedSkillConfig {
                    path: "pinned/SKILL.md".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            Plugin::register(&skills, &mut ctx).unwrap();
            for (k, v) in seed_ps {
                ctx.plugin_state_insert(k, v);
            }
            ctx.set_trusted_map(Arc::new(trusted));
            let base: SkillsTurnState =
                serde_json::from_value(serde_json::to_value(ctx.turn_state()).unwrap()).unwrap();
            let inp = Input::new("skills.capability", Event::new(kind, payload), 1)
                .with_ctx(Arc::new(ctx));
            handle_capability_event_for_input(&inp, None, &base, &None)
                .await
                .map(|p| {
                    serde_json::from_value::<StatePatch>(serde_json::to_value(p).unwrap()).unwrap()
                })
        }
    };

    let shared_stores = json!({"only": {"primary": true, "profile": "shared", "mode": "rw"}});
    let multi_stores = json!({
        "personal": {"primary": true, "profile": "personal", "mode": "rw", "remote": false},
        "team-a": {"primary": false, "mode": "rw", "remote": true}
    });
    assert_eq!(
        run_inproc(
            EVENT_APP_START,
            json!({}),
            BTreeMap::from([("stores".into(), shared_stores)]),
            BTreeMap::new(),
        )
        .await
        .unwrap(),
        StatePatch::default(),
        "in-proc app.start must skip on shared primary"
    );
    assert_eq!(
        run_inproc(
            EVENT_APP_START,
            json!({}),
            BTreeMap::from([("stores".into(), json!("malformed"))]),
            BTreeMap::new(),
        )
        .await
        .unwrap(),
        StatePatch::default(),
        "in-proc app.start must skip on malformed stores"
    );
    let p_app = run_inproc(
        EVENT_APP_START,
        json!({}),
        BTreeMap::from([("stores".into(), multi_stores.clone())]),
        BTreeMap::new(),
    )
    .await
    .unwrap();
    assert!(
        p_app
            .append_system
            .as_deref()
            .unwrap_or("")
            .contains("INPROC_AGENTS_CANARY"),
        "in-proc app.start must keep personal AGENTS.md: {p_app:?}"
    );

    let p_ts = run_inproc(
        EVENT_TURN_START,
        json!({"user_input": "use alpha-host"}),
        BTreeMap::from([
            ("stores".into(), multi_stores.clone()),
            (
                "turn_store".into(),
                json!({
                    "origin_alias": "personal",
                    "origin_profile": "personal",
                    "allowed_read": ["personal"],
                    "allowed_write": ["personal"]
                }),
            ),
        ]),
        BTreeMap::new(),
    )
    .await
    .unwrap();
    assert!(p_ts.append_system.as_deref().unwrap_or("").contains("alpha-host"));

    std::fs::write(
        &pinned_md,
        "---\nname: pinned-host\ndescription: Pinned host skill\n---\nPINNED_V3\n",
    )
    .unwrap();
    for scope in [
        json!({"origin_alias": "team-a", "origin_profile": "shared", "allowed_read": ["team-a"], "allowed_write": ["team-a"]}),
        json!({"origin_alias": "team-a", "origin_profile": "personal", "allowed_read": ["team-a"], "allowed_write": ["team-a"]}),
    ] {
        let tr = BTreeMap::from([
            ("stores".into(), multi_stores.clone()),
            ("turn_store".into(), scope.clone()),
        ]);
        assert_eq!(
            run_inproc(
                EVENT_TURN_START,
                json!({"user_input": "use alpha-host"}),
                tr.clone(),
                p_ts.plugin_state_patch.clone(),
            )
            .await
            .unwrap(),
            StatePatch::default(),
            "in-proc turn.start must skip for {scope}"
        );
        assert_eq!(
            run_inproc(
                EVENT_COMPACTION_DONE,
                json!({"compaction_count": 5}),
                tr,
                p_ts.plugin_state_patch.clone(),
            )
            .await
            .unwrap(),
            StatePatch::default(),
            "in-proc compaction.done must skip for {scope}"
        );
    }

    let inproc_err = run_inproc(
        EVENT_TURN_START,
        json!({"user_input": "hi"}),
        BTreeMap::from([(
            "turn_store".into(),
            json!({"origin_alias": format!("postgres://u:{secret}@h/db"), "origin_profile": "personal"}),
        )]),
        BTreeMap::new(),
    )
    .await
    .expect_err("in-proc malformed turn_store must error on turn.start");
    assert!(!inproc_err.contains(secret), "leaked secret: {inproc_err}");
}

#[cfg(all(feature = "store", unix))]
#[tokio::test]
async fn m1_3j_oop_loopback_pg_parity_scoped_auth_remote_shared_and_uid_redaction() {
    use impromptu_core::plugin::{EventEnvelope, HostContext};
    use impromptu_core::rpc::RpcError;
    use impromptu_skills::{
        ChannelPromptFiles, DynamicSkillPaths, RoleSkillBindings, SkillEntry, SkillsState,
    };
    use impromptu_core::state::{
        Caller, CommitError, CommitOp, CommitResult, Handle, NodePutReq,
        Precondition, StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableQuery,
        TableSchema, TableSpec,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        mint_store_auth_token, run_io_store_server_with_env, MemoryBackend, OpenedStore, Store,
        StoreOpenParams, StoreServerOpener, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_SCOPE_ENV,
        STORE_AUTH_TOKEN_ENV,
        STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    };
    use impromptu_turn::StatePatch;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Counts {
        ensures: AtomicUsize,
        commits: AtomicUsize,
        meta_reads: AtomicUsize,
        member_reads: AtomicUsize,
        skill_reads: AtomicUsize,
        sync_meta_err: Mutex<Option<String>>,
    }

    impl Counts {
        fn reset(&self) {
            self.ensures.store(0, Ordering::SeqCst);
            self.commits.store(0, Ordering::SeqCst);
            self.meta_reads.store(0, Ordering::SeqCst);
            self.member_reads.store(0, Ordering::SeqCst);
            self.skill_reads.store(0, Ordering::SeqCst);
        }
    }

    struct SpyBackend {
        inner: Arc<MemoryBackend>,
        counts: Arc<Counts>,
    }

    impl SpyBackend {
        fn note_read(&self, req: &StoreRead) {
            match req {
                StoreRead::Node { id } if id == STORE_META_NODE_ID => {
                    self.counts.meta_reads.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::Node { id } if id.starts_with("channel:") => {
                    self.counts.skill_reads.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::TableQuery { table, .. } | StoreRead::TableGet { table, .. } => {
                    if table == "store_members" {
                        self.counts.member_reads.fetch_add(1, Ordering::SeqCst);
                    } else if SKILLS_TABLE_NAMES.contains(&table.as_str()) {
                        self.counts.skill_reads.fetch_add(1, Ordering::SeqCst);
                    }
                }
                _ => {}
            }
        }
    }

    impl StoreBackend for SpyBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.counts.ensures.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.counts.ensures.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.counts.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit(pre, ops)
        }
        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.counts.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(req, StoreRead::SyncMeta) {
                if let Some(err) = self.counts.sync_meta_err.lock().unwrap().clone() {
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

    struct SpyOpener {
        backend: Arc<SpyBackend>,
        seen_ro: Arc<Mutex<Vec<bool>>>,
        reject_ro: bool,
    }

    impl StoreServerOpener for SpyOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            self.seen_ro.lock().unwrap().push(params.read_only);
            if self.reject_ro && params.read_only {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "postgres store rejects read_only store/open",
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

    fn spawn_server(
        sock: &Path,
        secret: [u8; 32],
        anchor: &str,
        backend: Arc<SpyBackend>,
        reject_ro: bool,
    ) -> (Arc<Mutex<Vec<bool>>>, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let seen_ro = Arc::new(Mutex::new(Vec::new()));
        let hex_secret: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let env = BTreeMap::from([
            (STORE_ADMIN_TOKEN_ENV.to_string(), hex_secret),
            ("IMP_STORE_TARGET".to_string(), anchor.to_string()),
            ("IMP_STORE_PATH".to_string(), String::new()),
            ("IMP_CONFIG_PATH".to_string(), String::new()),
            ("IMP_STORE_PLUGIN_ROOTS".to_string(), String::new()),
            (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
        ]);
        let opener: Arc<dyn StoreServerOpener> = Arc::new(SpyOpener {
            backend,
            seen_ro: Arc::clone(&seen_ro),
            reject_ro,
        });
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let op = Arc::clone(&opener);
                let e = env.clone();
                tokio::spawn(async move {
                    let (r, w) = tokio::io::split(stream);
                    let _ = run_io_store_server_with_env("store", None, op, &e, r, w).await;
                });
            }
        });
        (seen_ro, task)
    }

    struct TestAuthSocketHost {
        sock: std::path::PathBuf,
        sock_backend: Option<String>,
        auth_token: Option<String>,
    }

    impl impromptu_core::state::PluginStoreHost for TestAuthSocketHost {
        fn in_memory_backend(&self) -> Arc<dyn StoreBackend> {
            impromptu_store::tools::DefaultPluginStoreHost.in_memory_backend()
        }

        fn open_from_config(
            &self,
            target: &impromptu_core::state::StoreTarget,
            cfg_path: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            self.open_from_config_with_socket(target, cfg_path, Some(&self.sock))
        }

        fn open_from_config_with_socket(
            &self,
            target: &impromptu_core::state::StoreTarget,
            _cfg_path: Option<&Path>,
            store_socket: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            self.connect(target, store_socket.unwrap_or(&self.sock), false)
        }

        fn open_primary_read_only(
            &self,
            _alias: &str,
            target: &impromptu_core::state::StoreTarget,
            opts: &impromptu_core::state::TurnRouteRequest<'_>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            let wire_ro = matches!(target, impromptu_core::state::StoreTarget::Memory)
                || matches!(target, impromptu_core::state::StoreTarget::Sqlite(_));
            self.connect(target, opts.primary_socket.unwrap_or(&self.sock), wire_ro)
        }

        fn load_primary_store_config(
            &self,
            cfg_path: Option<&Path>,
            primary_target: Option<&impromptu_core::state::StoreTarget>,
        ) -> Result<impromptu_core::state::PrimaryStoreConfigMeta, String> {
            impromptu_store::tools::DefaultPluginStoreHost
                .load_primary_store_config(cfg_path, primary_target)
        }

        fn load_store_attachment_modes(
            &self,
            cfg_path: Option<&Path>,
            primary_target: Option<&impromptu_core::state::StoreTarget>,
        ) -> Result<impromptu_core::state::StoreAttachmentModes, String> {
            impromptu_store::tools::DefaultPluginStoreHost
                .load_store_attachment_modes(cfg_path, primary_target)
        }

        fn has_scoped_router(&self, ctx: &impromptu_core::Context) -> bool {
            impromptu_store::tools::DefaultPluginStoreHost.has_scoped_router(ctx)
        }

        fn resolve_turn_store(
            &self,
            requested_store: Option<&str>,
            inp: Option<&impromptu_core::Input>,
            access: impromptu_core::state::StoreAccessKind,
            opts: &impromptu_core::state::TurnRouteRequest<'_>,
        ) -> Result<impromptu_core::state::ResolvedTurnChoice, String> {
            impromptu_store::tools::DefaultPluginStoreHost
                .resolve_turn_store(requested_store, inp, access, opts)
        }
    }

    impl TestAuthSocketHost {
        fn connect(
            &self,
            target: &impromptu_core::state::StoreTarget,
            sock: &Path,
            read_only: bool,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            use impromptu_core::state::{
                redact_uri_passwords_in_text, socket_backend_matches, StoreBackendKind,
                StoreTarget as CoreTarget,
            };
            let (raw, kind) = match target {
                CoreTarget::Memory => ("memory".to_string(), StoreBackendKind::Sqlite),
                CoreTarget::Sqlite(p) => (p.to_string_lossy().into_owned(), StoreBackendKind::Sqlite),
                CoreTarget::Uri(u) => {
                    let scheme = u.split_once("://").map_or("sqlite", |(s, _)| s);
                    let k = StoreBackendKind::parse(scheme)?;
                    (u.clone(), k)
                }
            };
            if !socket_backend_matches(&kind, self.sock_backend.as_deref()) {
                return Err("store socket backend mismatch".into());
            }
            let be = impromptu_store::RpcStoreBackend::connect_unix_with_token(
                sock,
                self.auth_token.clone(),
                StoreOpenParams {
                    target: raw,
                    read_only,
                    ..Default::default()
                },
            )
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
            Ok(impromptu_store::Store::from_backend(Arc::new(be)).as_hooked_backend())
        }
    }

    struct Launch<'a> {
        bin: &'a Path,
        home: &'a Path,
        ws: &'a Path,
        sock: &'a Path,
        sock_backend: Option<&'a str>,
        auth_tok: Option<&'a str>,
        admin_tok: Option<&'a str>,
        target: &'a str,
        cfg_path: &'a Path,
    }

    async fn launch_skills(l: Launch<'_>) -> (RpcPeer, tokio::task::JoinHandle<Result<(), String>>) {
        let _ = l.bin;
        let mut env = BTreeMap::from([
            ("HOME".to_string(), l.home.to_string_lossy().into_owned()),
            (
                STORE_SOCKET_ENV.to_string(),
                l.sock.to_string_lossy().into_owned(),
            ),
        ]);
        if let Some(b) = l.sock_backend {
            env.insert(STORE_SOCKET_BACKEND_ENV.to_string(), b.to_string());
        }
        if let Some(t) = l.auth_tok {
            env.insert(STORE_AUTH_TOKEN_ENV.to_string(), t.to_string());
        }
        if let Some(t) = l.admin_tok {
            env.insert(STORE_ADMIN_TOKEN_ENV.to_string(), t.to_string());
        }
        let host: Arc<dyn impromptu_core::state::PluginStoreHost> = Arc::new(TestAuthSocketHost {
            sock: l.sock.to_path_buf(),
            sock_backend: l.sock_backend.map(str::to_string),
            auth_token: l.auth_tok.or(l.admin_tok).map(str::to_string),
        });
        let (host_io, plug_io) = tokio::io::duplex(64 * 1024);
        let (host_r, host_w) = tokio::io::split(host_io);
        let (plug_r, plug_w) = tokio::io::split(plug_io);
        let task = tokio::spawn(async move {
            impromptu_skills::plugin::run_plugin_io_with_env_and_host(
                BufReader::new(plug_r),
                plug_w,
                env,
                host,
            )
            .await
        });
        let peer = RpcPeer::spawn(BufReader::new(host_r), host_w, RpcRegistry::new());
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "agent:lead".into(),
                    host: HostContext {
                        cwd: Some(l.ws.to_path_buf()),
                        config_path: Some(l.cfg_path.to_path_buf()),
                        store_target: Some(l.target.to_string()),
                        principal: Some("agent:lead".into()),
                        role: Some("lead".into()),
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

    async fn stop_child(peer: RpcPeer, task: tokio::task::JoinHandle<Result<(), String>>) -> String {
        let _ = peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
            )
            .await;
        peer.close();
        let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
        String::new()
    }

    let bin = find_skills_bin().expect("impromptu-skills binary built");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let ws = tmp.path().join("ws");
    let sk_dir = tmp.path().join("sk");
    let untrusted_dir = tmp.path().join("untrusted");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(sk_dir.join("alpha-pg")).unwrap();
    std::fs::create_dir_all(untrusted_dir.join("evil-sk")).unwrap();
    std::fs::write(ws.join("AGENTS.md"), "PG_AGENTS_CANARY\n").unwrap();
    std::fs::write(ws.join("untrusted.md"), "UNTRUSTED_CHAN_CANARY\n").unwrap();
    std::fs::write(
        sk_dir.join("alpha-pg/SKILL.md"),
        "---\nname: alpha-pg\ndescription: Alpha PG\n---\nALPHA_PG_BODY\n",
    )
    .unwrap();
    std::fs::write(
        untrusted_dir.join("evil-sk/SKILL.md"),
        "---\nname: evil-sk\ndescription: Evil\n---\nEVIL_BODY\n",
    )
    .unwrap();

    let sec = [0x42u8; 32];
    let admin_hex: String = sec.iter().map(|b| format!("{b:02x}")).collect();
    let lead_tok = mint_store_auth_token(&sec, None, "agent:lead").unwrap();
    let pg_local = "postgres://app:pg_pw_1@127.0.0.1:5432/main";

    // 1a. SingleUser loopback PG with scoped child token (permission denied suppressed on seed,
    //     sync succeeds as agent:lead, 0 extra store:meta/store_members reads on clean turns).
    {
        let counts = Arc::new(Counts::default());
        let be = Arc::new(SpyBackend { inner: Arc::new(MemoryBackend::new()), counts: Arc::clone(&counts) });
        let st = Store::from_backend_unhooked(Arc::clone(&be.inner) as _);
        let sock = tmp.path().join("pg1.sock");
        let (_ro, srv) = spawn_server(&sock, sec, pg_local, be, true);
        let cfg = tmp.path().join("pg1.toml");
        std::fs::write(
            &cfg,
            format!(
                "[store]\nbackend = \"postgres\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
        let (peer, child) = launch_skills(Launch {
            bin: &bin, home: &home, ws: &ws, sock: &sock, sock_backend: Some("postgres"),
            auth_tok: Some(&lead_tok), admin_tok: None, target: pg_local, cfg_path: &cfg,
        })
        .await;
        let app = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap()
            .patch
            .unwrap();
        assert!(app.append_system.as_deref().unwrap_or("").contains("PG_AGENTS_CANARY"));
        assert!(app.plugin_state_patch.contains_key(DynamicSkillPaths::KEY));
        assert!(st.try_table_get::<impromptu_skills::store::Skill>("alpha-pg").unwrap().is_some());
        let mut ps = app.plugin_state_patch;
        counts.reset();
        let t1 = send_ev(&peer, EVENT_TURN_START, 1, json!({"user_input": "hi"}), json!({"plugin_state": ps}), BTreeMap::new())
            .await
            .unwrap()
            .patch
            .unwrap();
        ps.extend(t1.plugin_state_patch);
        let _ = send_ev(&peer, EVENT_TURN_DONE, 1, json!({}), json!({"plugin_state": ps}), BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(counts.meta_reads.load(Ordering::SeqCst), 0, "clean turn must not re-read store:meta");
        assert_eq!(counts.member_reads.load(Ordering::SeqCst), 0, "clean turn must not re-read store_members");
        let stderr = stop_child(peer, child).await;
        assert!(!stderr.contains("pg_pw_1"), "stderr leaked password: {stderr}");
        srv.abort();
    }

    // 1b. SingleUser loopback PG (empty store_members) & non-loopback PG with explicit
    //     profile = "personal" both keep seeding + syncing parity.
    for (idx, target, extra) in [
        (0, pg_local, ""),
        (1, "postgres://app:pg_pw_2@db.example.com:5432/personal", "profile = \"personal\"\n"),
    ] {
        let counts = Arc::new(Counts::default());
        let be = Arc::new(SpyBackend { inner: Arc::new(MemoryBackend::new()), counts });
        let st = Store::from_backend_unhooked(Arc::clone(&be.inner) as _);
        st.seed_owner("human:owner").unwrap();
        let sock = tmp.path().join(format!("pg_ok_{idx}.sock"));
        let (_ro, srv) = spawn_server(&sock, sec, target, be, true);
        let cfg = tmp.path().join(format!("pg_ok_{idx}.toml"));
        std::fs::write(
            &cfg,
            format!(
                "[store]\nbackend = \"postgres\"\n{extra}[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
        let (peer, child) = launch_skills(Launch {
            bin: &bin, home: &home, ws: &ws, sock: &sock, sock_backend: Some("postgres"),
            auth_tok: None, admin_tok: Some(&admin_hex), target, cfg_path: &cfg,
        })
        .await;
        let _ = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(st.try_table_query::<SkillPath>(TableQuery::new()).unwrap().len(), 1, "case {idx}");
        assert!(st.try_table_get::<impromptu_skills::store::Skill>("alpha-pg").unwrap().is_some(), "case {idx}");
        let _ = stop_child(peer, child).await;
        srv.abort();
    }

    // 2. Non-loopback remote PG without profile="personal" is Shared: 0 DDL/writes/skill reads.
    {
        let remote = "postgres://app:remote_pw_77@db.example.com:5432/team";
        let counts = Arc::new(Counts::default());
        let be = Arc::new(SpyBackend { inner: Arc::new(MemoryBackend::new()), counts: Arc::clone(&counts) });
        let st = Store::from_backend_unhooked(Arc::clone(&be.inner) as _);
        let owner = Caller::store();
        st.ensure_record_table::<SkillPath>().unwrap();
        st.table_put(
            &owner,
            &SkillPath {
                id: untrusted_dir.display().to_string(),
                path: untrusted_dir.display().to_string(),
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
        st.node_put(
            &owner,
            NodePutReq {
                id: Some("channel:ops".into()),
                tags: Vec::new(),
                body: json!({"prompt_files": ["untrusted.md"]}),
                expected_version: None,
            },
        )
        .unwrap();
        counts.reset();
        let sock = tmp.path().join("pg_remote.sock");
        let (_ro, srv) = spawn_server(&sock, sec, remote, be, true);
        let cfg = tmp.path().join("pg_remote.toml");
        std::fs::write(
            &cfg,
            format!(
                "[store]\nbackend = \"postgres\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
        let (peer, child) = launch_skills(Launch {
            bin: &bin, home: &home, ws: &ws, sock: &sock, sock_backend: Some("postgres"),
            auth_tok: None, admin_tok: Some(&admin_hex), target: remote, cfg_path: &cfg,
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
        let fake_st = SkillsState {
            loaded_count: 1,
            available: vec![SkillEntry {
                name: "alpha-pg".into(),
                description: "d".into(),
                source: "inline".into(),
                path: None,
                enabled: true,
                model_invocable: true,
                user_invocable: true,
            }],
            ..Default::default()
        };
        let _ = send_ev(
            &peer,
            EVENT_TURN_DONE,
            1,
            json!({}),
            json!({"plugin_state": {SkillsState::KEY: fake_st}}),
            BTreeMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(counts.ensures.load(Ordering::SeqCst), 0);
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0);
        assert_eq!(counts.skill_reads.load(Ordering::SeqCst), 0);
        for p in [&app, &ts] {
            assert!(!p.plugin_state_patch.contains_key(DynamicSkillPaths::KEY));
            assert!(!p.plugin_state_patch.contains_key(ChannelPromptFiles::KEY));
            assert!(!p.plugin_state_patch.contains_key(RoleSkillBindings::KEY));
            let s = serde_json::to_string(p).unwrap();
            assert!(!s.contains("evil-sk") && !s.contains("UNTRUSTED_CHAN_CANARY"));
        }
        let stderr = stop_child(peer, child).await;
        assert!(!stderr.contains("remote_pw_77"), "stderr leaked password: {stderr}");
        srv.abort();
    }

    // 3. Pinned store_uid mismatch & sync_meta error fail closed with URI passwords redacted.
    let uid_secret = "uid_secret_pw_55";
    let uid_target = format!("postgres://app:{uid_secret}@127.0.0.1:5432/main");
    for (idx, sync_err) in [
        (0, None),
        (1, Some(format!("sync failed on postgres://app:{uid_secret}@127.0.0.1:5432/main"))),
    ] {
        let counts = Arc::new(Counts::default());
        *counts.sync_meta_err.lock().unwrap() = sync_err;
        let be = Arc::new(SpyBackend { inner: Arc::new(MemoryBackend::new()), counts: Arc::clone(&counts) });
        let sock = tmp.path().join(format!("pg_uid_{idx}.sock"));
        let (_ro, srv) = spawn_server(&sock, sec, &uid_target, be, true);
        let cfg = tmp.path().join(format!("pg_uid_{idx}.toml"));
        std::fs::write(
            &cfg,
            format!(
                "[store]\nbackend = \"postgres\"\n[[stores]]\nalias = \"personal\"\npath = \"{uid_target}\"\nprimary = true\nstore_uid = \"ffffffffffffffffffffffffffffffff\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
        let (peer, child) = launch_skills(Launch {
            bin: &bin, home: &home, ws: &ws, sock: &sock, sock_backend: Some("postgres"),
            auth_tok: None, admin_tok: Some(&admin_hex), target: &uid_target, cfg_path: &cfg,
        })
        .await;
        let err = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .expect_err("pinned store_uid failure must fail closed");
        assert!(err.message.contains("store_uid"), "unexpected error: {}", err.message);
        assert!(!err.message.contains(uid_secret), "error leaked password: {}", err.message);
        let ts_err = send_ev(&peer, EVENT_TURN_START, 1, json!({"user_input": "hi"}), json!({}), BTreeMap::new())
            .await
            .expect_err("pinned store_uid failure must stay fail-closed on turn.start");
        assert!(ts_err.message.contains("store_uid"), "unexpected error: {}", ts_err.message);
        assert!(!ts_err.message.contains(uid_secret), "error leaked password: {}", ts_err.message);
        let td = send_ev(
            &peer,
            EVENT_TURN_DONE,
            1,
            json!({}),
            json!({"plugin_state": {SkillsState::KEY: SkillsState::default()}}),
            BTreeMap::new(),
        )
        .await
        .expect("turn.done must not abort cleanup hooks on rejected store_uid");
        assert_eq!(td.patch.unwrap_or_default(), StatePatch::default());
        assert_eq!(counts.ensures.load(Ordering::SeqCst), 0);
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0);
        assert_eq!(counts.skill_reads.load(Ordering::SeqCst), 0);
        let stderr = stop_child(peer, child).await;
        assert!(!stderr.contains(uid_secret), "stderr leaked password: {stderr}");
        srv.abort();
    }

    // 4. mode = "ro" loopback PG (read_only=false on wire, 0 DDL/writes) and mode = "ro" memory
    //    (read_only=true on wire, 0 DDL/writes).
    for (idx, target, sock_backend, reject_ro, expect_wire_ro, header) in [
        (0, pg_local, Some("postgres"), true, false, "[store]\nbackend = \"postgres\"\n"),
        (1, "memory", None, false, true, ""),
    ] {
        let counts = Arc::new(Counts::default());
        let be = Arc::new(SpyBackend { inner: Arc::new(MemoryBackend::new()), counts: Arc::clone(&counts) });
        let st = Store::from_backend_unhooked(Arc::clone(&be.inner) as _);
        st.ensure_record_table::<SkillPath>().unwrap();
        st.table_put(
            &Caller::store(),
            &SkillPath {
                id: sk_dir.display().to_string(),
                path: sk_dir.display().to_string(),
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
        counts.reset();
        let sock = tmp.path().join(format!("ro_{idx}.sock"));
        let (seen_ro, srv) = spawn_server(&sock, sec, target, be, reject_ro);
        let cfg = tmp.path().join(format!("ro_{idx}.toml"));
        std::fs::write(
            &cfg,
            format!(
                "{header}[[stores]]\nalias = \"personal\"\npath = \"{target}\"\nprimary = true\nmode = \"ro\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                untrusted_dir.display()
            ),
        )
        .unwrap();
        let (peer, child) = launch_skills(Launch {
            bin: &bin, home: &home, ws: &ws, sock: &sock, sock_backend,
            auth_tok: None, admin_tok: Some(&admin_hex), target, cfg_path: &cfg,
        })
        .await;
        let app = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap()
            .patch
            .unwrap();
        let dyn_p: DynamicSkillPaths =
            serde_json::from_value(app.plugin_state_patch[DynamicSkillPaths::KEY].clone()).unwrap();
        assert_eq!(dyn_p.paths, vec![sk_dir.display().to_string()]);
        assert_eq!(*seen_ro.lock().unwrap(), vec![expect_wire_ro], "case {idx}");
        assert_eq!(counts.ensures.load(Ordering::SeqCst), 0, "case {idx}");
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0, "case {idx}");
        let _ = stop_child(peer, child).await;
        srv.abort();
    }

    // 5. Malformed config.toml never defaults to Personal rw (0 DDL/writes/reads, redacted stderr).
    let cfg_secret = "cfg_secret_pw_88";
    for (idx, body) in [
        (0, format!("[store]\nprofile = \"bogus\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n", sk_dir.display())),
        (1, format!("[[stores]]\nalias = \"personal\"\npath = \"memory\"\nstore_uid = \"postgres://u:{cfg_secret}@h/db\"\n[skills]\npaths = [\"{}\"]\n", sk_dir.display())),
        (2, format!("[store]\nbackend = [\n# postgres://u:{cfg_secret}@h/db\n")),
    ] {
        let counts = Arc::new(Counts::default());
        let be = Arc::new(SpyBackend { inner: Arc::new(MemoryBackend::new()), counts: Arc::clone(&counts) });
        let sock = tmp.path().join(format!("badcfg_{idx}.sock"));
        let (_ro, srv) = spawn_server(&sock, sec, "memory", be, false);
        let cfg = tmp.path().join(format!("badcfg_{idx}.toml"));
        std::fs::write(&cfg, body).unwrap();
        let (peer, child) = launch_skills(Launch {
            bin: &bin, home: &home, ws: &ws, sock: &sock, sock_backend: None,
            auth_tok: None, admin_tok: Some(&admin_hex), target: "memory", cfg_path: &cfg,
        })
        .await;
        let _ = send_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new()).await;
        let _ = send_ev(&peer, EVENT_TURN_START, 1, json!({"user_input": "hi"}), json!({}), BTreeMap::new()).await;
        let _ = send_ev(
            &peer,
            EVENT_TURN_DONE,
            1,
            json!({}),
            json!({"plugin_state": {SkillsState::KEY: SkillsState::default()}}),
            BTreeMap::new(),
        )
        .await;
        assert_eq!(counts.ensures.load(Ordering::SeqCst), 0, "badcfg {idx} ran DDL");
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0, "badcfg {idx} committed");
        assert_eq!(counts.skill_reads.load(Ordering::SeqCst), 0, "badcfg {idx} read skills");
        let stderr = stop_child(peer, child).await;
        assert!(!stderr.contains(cfg_secret), "badcfg {idx} leaked password: {stderr}");
        srv.abort();
    }
}

#[cfg(all(feature = "store", unix))]
#[tokio::test]
async fn standalone_oop_skills_binary_bridges_over_store_reverse_rpc_and_fails_closed() {
    use impromptu_core::plugin::{
        plugin_spec_from_manifest_toml, EmitInbox, EventEnvelope, EventParams, HelloParams,
        HelloReply, HostBridges, HostContext, PluginChildHandle, PluginPolicyConfig,
        PluginStoreBridge, ShutdownParams, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_core::state::{
        Caller, ColSpec, ColType, CommitError, CommitMeta, CommitOp, CommitResult, Handle,
        NodePutReq, Precondition, SqlVal, StoreBackend, StoreRead, StoreReadResult,
        StoreSubscription, StoreSyncMeta, TableSchema, TableSpec, BRIDGE_METHOD_STORE_COMMIT,
        BRIDGE_METHOD_STORE_ENSURE_TABLE, BRIDGE_STORE_METHODS, STORE_ADMIN_TOKEN_ENV,
        STORE_AUTH_TOKEN_ENV, STORE_MEMBERS_TABLE, STORE_META_NODE_ID, STORE_SOCKET_BACKEND_ENV,
        STORE_SOCKET_ENV,
    };
    use impromptu_skills::{
        set_agent_skill_override, set_role_skill_enabled, ChannelPromptFiles, DynamicSkillPaths,
        RoleSkillBindings, SkillEntry, SkillSelection, SkillsState, SkillsStatePatch as StatePatch,
        CAPABILITY_EVENTS_BLOCKING, CAPABILITY_GRAPH_READ, CAPABILITY_TABLES, EVENT_APP_START,
        EVENT_TURN_DONE, EVENT_TURN_START,
    };
    use impromptu_store::{exec_store_bridge_rpc, MemoryBackend, Store};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncReadExt;

    #[derive(Default)]
    struct BridgeStats {
        total_rpcs: AtomicUsize,
        ensures: AtomicUsize,
        commits: AtomicUsize,
        skill_reads: AtomicUsize,
        meta_reads: AtomicUsize,
        member_reads: AtomicUsize,
        commit_callers: Mutex<Vec<String>>,
        sync_meta_err: Mutex<Option<String>>,
        store_uid: Mutex<Option<String>>,
    }

    impl BridgeStats {
        fn reset(&self) {
            self.total_rpcs.store(0, Ordering::SeqCst);
            self.ensures.store(0, Ordering::SeqCst);
            self.commits.store(0, Ordering::SeqCst);
            self.skill_reads.store(0, Ordering::SeqCst);
            self.meta_reads.store(0, Ordering::SeqCst);
            self.member_reads.store(0, Ordering::SeqCst);
            self.commit_callers.lock().unwrap().clear();
        }
    }

    struct BridgeSpyBackend {
        inner: Arc<MemoryBackend>,
        stats: Arc<BridgeStats>,
    }

    impl BridgeSpyBackend {
        fn track_read(&self, req: &StoreRead) {
            match req {
                StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
                    if table == STORE_MEMBERS_TABLE {
                        self.stats.member_reads.fetch_add(1, Ordering::SeqCst);
                    } else if SKILLS_TABLE_NAMES.contains(&table.as_str()) {
                        self.stats.skill_reads.fetch_add(1, Ordering::SeqCst);
                    }
                }
                StoreRead::Node { id } if id == STORE_META_NODE_ID => {
                    self.stats.meta_reads.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::Node { id } if id.starts_with("channel:") => {
                    self.stats.skill_reads.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::Snapshot { reads } => {
                    for r in reads {
                        self.track_read(r);
                    }
                }
                _ => {}
            }
        }
    }

    impl StoreBackend for BridgeSpyBackend {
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
            self.stats.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit(pre, ops)
        }
        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.stats.commits.fetch_add(1, Ordering::SeqCst);
            self.stats
                .commit_callers
                .lock()
                .unwrap()
                .push(caller.to_string());
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.stats.commits.fetch_add(1, Ordering::SeqCst);
            self.stats
                .commit_callers
                .lock()
                .unwrap()
                .push(caller.to_string());
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.track_read(&req);
            if matches!(req, StoreRead::SyncMeta) {
                if let Some(ref e) = *self.stats.sync_meta_err.lock().unwrap() {
                    return Err(e.clone());
                }
                if let Some(ref uid) = *self.stats.store_uid.lock().unwrap() {
                    return Ok(StoreReadResult::SyncMeta(StoreSyncMeta {
                        schema_version: 1,
                        store_uid: uid.clone(),
                        head_seq: 0,
                        events_floor_seq: 0,
                    }));
                }
            }
            self.inner.read(req)
        }
        fn try_read_table(
            &self,
            schema: &TableSchema,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.track_read(&req);
            self.inner.try_read_table(schema, req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.track_read(&req);
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    struct ExecBridge {
        store: Store,
        stats: Arc<BridgeStats>,
    }

    impl PluginStoreBridge for ExecBridge {
        fn ensure_tables(
            &self,
            _plugin: &str,
            _tables: &[impromptu_core::plugin::TableDecl],
        ) -> Result<(), String> {
            Ok(())
        }
        fn call_rpc(&self, plugin: &str, method: &str, params: Value) -> Result<Value, RpcError> {
            self.stats.total_rpcs.fetch_add(1, Ordering::SeqCst);
            exec_store_bridge_rpc(&self.store, plugin, None, method, params)
        }
        fn publish_descriptors(
            &self,
            _plugin: &str,
            _widgets: &[impromptu_core::plugin::WidgetDescriptor],
            _layouts: &[impromptu_core::plugin::LayoutDescriptor],
        ) -> Result<(), String> {
            Ok(())
        }
    }

    fn new_spy_store() -> (Store, Store, Arc<BridgeStats>) {
        let inner = Arc::new(MemoryBackend::new());
        let stats = Arc::new(BridgeStats::default());
        let raw = Store::from_backend_unhooked(Arc::clone(&inner) as _);
        let spy = Store::from_backend(Arc::new(BridgeSpyBackend {
            inner,
            stats: Arc::clone(&stats),
        }));
        (spy, raw, stats)
    }

    fn make_bridge_registry(store: Store, stats: Arc<BridgeStats>) -> RpcRegistry {
        let mut reg = RpcRegistry::new();
        for method in BRIDGE_STORE_METHODS {
            let st = store.clone();
            let stats_c = Arc::clone(&stats);
            reg.register_rpc(method, move |params: Value| {
                let st = st.clone();
                let stats_c = Arc::clone(&stats_c);
                async move {
                    stats_c.total_rpcs.fetch_add(1, Ordering::SeqCst);
                    if method == BRIDGE_METHOD_STORE_COMMIT {
                        if let Some(ops) = params.get("ops").and_then(Value::as_array) {
                            for op in ops {
                                let parsed: CommitOp =
                                    serde_json::from_value(op.clone()).expect("valid CommitOp");
                                assert!(
                                    matches!(
                                        parsed,
                                        CommitOp::TablePut { .. } | CommitOp::TableDelete { .. }
                                    ),
                                    "standalone skills must issue only table mutations, got {parsed:?}"
                                );
                            }
                        }
                    }
                    if method == BRIDGE_METHOD_STORE_ENSURE_TABLE {
                        let tname = params["spec"]["name"].as_str().unwrap_or("");
                        assert!(
                            SKILLS_TABLE_NAMES.contains(&tname),
                            "standalone skills must ensure only its 4 tables, got {tname}"
                        );
                    }
                    tokio::task::spawn_blocking(move || {
                        exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                    })
                    .await
                    .map_err(|e| {
                        RpcError::new(RpcErrorCode::InternalError, format!("bridge join: {e}"))
                    })?
                }
            })
            .unwrap();
        }
        reg
    }

    fn spawn_standalone(
        bin: &Path,
        home: &Path,
        store: Store,
        stats: Arc<BridgeStats>,
    ) -> (RpcPeer, tokio::process::Child) {
        let mut child = Command::new(bin)
            .env("HOME", home)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_POSTGRES_URL")
            .env_remove("IMP_NO_AGENTS_MD")
            .env_remove(STORE_SOCKET_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove(STORE_AUTH_TOKEN_ENV)
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn standalone impromptu-skills");
        let reg = make_bridge_registry(store, stats);
        let peer = RpcPeer::spawn(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            reg,
        );
        (peer, child)
    }

    async fn send_hello(
        peer: &RpcPeer,
        ws: &Path,
        cfg_path: Option<&Path>,
        target: &str,
        granted: &[&str],
    ) {
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "agent:lead".into(),
                    granted: granted.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        cwd: Some(ws.to_path_buf()),
                        config_path: cfg_path.map(Path::to_path_buf),
                        store_target: Some(target.to_string()),
                        principal: Some("agent:lead".into()),
                        role: Some("lead".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
    }

    async fn call_ev(
        peer: &RpcPeer,
        kind: &str,
        turn: u64,
        payload: Value,
        state: Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<StatePatch, RpcError> {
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
        let res: impromptu_turn::plugin::EventHandleResult = peer
            .call_typed(METHOD_EVENT_HANDLE, &env, Some(Duration::from_secs(5)), None)
            .await?;
        let raw = serde_json::to_value(res.patch.unwrap_or_default()).unwrap();
        Ok(serde_json::from_value(raw).unwrap())
    }

    async fn close_child(peer: RpcPeer, mut child: tokio::process::Child) -> String {
        let _ = peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams {
                    reason: "done".into(),
                })
                .unwrap(),
            )
            .await;
        peer.close();
        let mut stderr = String::new();
        if let Some(mut se) = child.stderr.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), se.read_to_string(&mut stderr))
                .await;
        }
        let status = tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .expect("shutdown timeout")
            .expect("wait child");
        assert!(status.success(), "impromptu-skills exited with {status}");
        stderr
    }

    let bin = find_skills_bin().expect("impromptu-skills binary built");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let ws = tmp.path().join("ws");
    let sk_dir = tmp.path().join("sk");
    let dyn_dir = tmp.path().join("dyn_sk");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(sk_dir.join("alpha-br")).unwrap();
    std::fs::create_dir_all(sk_dir.join("muted-br")).unwrap();
    std::fs::create_dir_all(dyn_dir.join("dyn-br")).unwrap();
    std::fs::write(ws.join("AGENTS.md"), "BRIDGE_AGENTS_CANARY\n").unwrap();
    std::fs::write(ws.join("ops_guide.md"), "BRIDGE_CHAN_PROMPT_CANARY\n").unwrap();
    std::fs::write(
        sk_dir.join("alpha-br/SKILL.md"),
        "---\nname: alpha-br\ndescription: Alpha bridge skill\n---\nALPHA_BRIDGE_BODY\n",
    )
    .unwrap();
    std::fs::write(
        sk_dir.join("muted-br/SKILL.md"),
        "---\nname: muted-br\ndescription: Muted bridge skill\n---\nMUTED_BODY\n",
    )
    .unwrap();
    std::fs::write(
        dyn_dir.join("dyn-br/SKILL.md"),
        "---\nname: dyn-br\ndescription: Dynamic bridge skill\n---\nDYN_BODY\n",
    )
    .unwrap();
    let full_grants = &[
        CAPABILITY_EVENTS_BLOCKING,
        CAPABILITY_TABLES,
        CAPABILITY_GRAPH_READ,
    ];

    // 1. Full supervisor-enforced `PluginChildHandle::spawn` over real `SKILLS_PLUGIN_TOML`:
    //    proves least-privilege manifest (`events.blocking` + `tables` + `graph.read`,
    //    `read_tables` incl. `store_members`, 0 `graph.write`, 0 `events.emit`) succeeds
    //    end-to-end, commits strictly as `agent:plugin.skills`, leaves legacy `skills:*` graph
    //    nodes untouched, reads `channel:ops` prompt_files + role/agent bindings + dynamic paths,
    //    and skips `store:meta`/`store_members` re-reads on clean turns.
    {
        let (spy, raw, stats) = new_spy_store();
        let owner = Caller::human("owner").unwrap();
        raw.ensure_record_table::<SkillPath>().unwrap();
        raw.table_put(
            &owner,
            &SkillPath {
                id: dyn_dir.display().to_string(),
                path: dyn_dir.display().to_string(),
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
        set_role_skill_enabled(raw.as_hooked_backend().as_ref(), &owner, "lead", "alpha-br", true)
            .unwrap();
        set_agent_skill_override(
            raw.as_hooked_backend().as_ref(),
            &owner,
            "agent:lead",
            "muted-br",
            Some("disabled"),
            None,
        )
        .unwrap();
        raw.node_put(
            &owner,
            NodePutReq {
                id: Some("channel:ops".into()),
                tags: vec!["channel".into()],
                body: json!({ "prompt_files": ["ops_guide.md"] }),
                expected_version: None,
            },
        )
        .unwrap();
        raw.node_put(
            &owner,
            NodePutReq {
                id: Some("skills:legacy-agent".into()),
                tags: vec!["skills".into()],
                body: json!({ "disabled": ["alpha-br"] }),
                expected_version: None,
            },
        )
        .unwrap();
        stats.reset();

        let cfg = tmp.path().join("sup.toml");
        std::fs::write(
            &cfg,
            format!(
                "[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
        let mut spec = plugin_spec_from_manifest_toml(
            PLUGIN_NAME,
            SKILLS_PLUGIN_TOML,
            tmp.path().to_path_buf(),
            &PluginPolicyConfig {
                enabled: Some(true),
                grant_manifest: true,
                ..Default::default()
            },
        )
        .unwrap();
        spec.cmd = vec![bin.display().to_string()];
        spec.env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
        spec.host = HostContext {
            cwd: Some(ws.clone()),
            config_path: Some(cfg.clone()),
            store_target: Some(tmp.path().join("virtual.db").display().to_string()),
            principal: Some("agent:lead".into()),
            role: Some("lead".into()),
            ..Default::default()
        };
        let bridges = HostBridges {
            store: Some(Arc::new(ExecBridge {
                store: spy.clone(),
                stats: Arc::clone(&stats),
            })),
            ..Default::default()
        };
        let (handle, _reply) =
            PluginChildHandle::spawn(&spec, "agent:lead", EmitInbox::default(), bridges)
                .await
                .expect("spawn standalone impromptu-skills under PluginChildHandle");
        assert_eq!(
            stats.total_rpcs.load(Ordering::SeqCst),
            0,
            "plugin/hello must not issue store/* reverse-RPCs"
        );

        let app_env = serde_json::to_value(EventEnvelope::from_parts(
            &EventParams {
                kind: EVENT_APP_START.into(),
                turn: 0,
                payload: json!({ "channel": "ops" }),
                state: Some(json!({})),
                state_meta: None,
            },
            BTreeMap::new(),
        ))
        .unwrap();
        let app_raw: Value = handle
            .request(METHOD_EVENT_HANDLE, &app_env, Duration::from_secs(5), None)
            .await
            .expect("app.start over supervisor store bridge");
        let app: StatePatch = serde_json::from_value(app_raw["patch"].clone()).unwrap();
        let sys = app.append_system.as_deref().unwrap_or("");
        assert!(sys.contains("BRIDGE_AGENTS_CANARY"), "sys={sys}");
        assert!(sys.contains("BRIDGE_CHAN_PROMPT_CANARY"), "sys={sys}");
        let dyn_p: DynamicSkillPaths =
            serde_json::from_value(app.plugin_state_patch[DynamicSkillPaths::KEY].clone()).unwrap();
        assert_eq!(dyn_p.paths, vec![dyn_dir.display().to_string()]);
        let sel: SkillSelection =
            serde_json::from_value(app.plugin_state_patch[SkillSelection::KEY].clone()).unwrap();
        assert_eq!(sel.disabled, vec!["muted-br".to_string()]);
        let rb: RoleSkillBindings =
            serde_json::from_value(app.plugin_state_patch[RoleSkillBindings::KEY].clone()).unwrap();
        assert_eq!(rb.enabled_skills, vec!["alpha-br".to_string()]);
        let cp: ChannelPromptFiles =
            serde_json::from_value(app.plugin_state_patch[ChannelPromptFiles::KEY].clone())
                .unwrap();
        assert_eq!(cp.prompt_files, vec!["ops_guide.md".to_string()]);

        for name in ["alpha-br", "dyn-br"] {
            assert!(
                raw.try_table_get::<impromptu_skills::store::Skill>(name)
                    .unwrap()
                    .is_some(),
                "expected synced skill {name}"
            );
        }
        assert!(
            raw.node_get("skills:legacy-agent")
                .unwrap()
                .is_some_and(|n| !n.deleted),
            "bridged skills without graph.write must not mutate legacy graph nodes"
        );
        let callers = stats.commit_callers.lock().unwrap().clone();
        assert!(!callers.is_empty(), "expected bridged commits on app.start");
        assert!(
            callers.iter().all(|c| c == "agent:plugin.skills"),
            "all standalone bridged commits must run as agent:plugin.skills, got {callers:?}"
        );

        // Clean turn & skipped shared partition emit zero profile probes and zero commits.
        let mut ps = app.plugin_state_patch;
        stats.reset();
        let shared_env = serde_json::to_value(EventEnvelope::from_parts(
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 1,
                payload: json!({ "user_input": "use alpha-br" }),
                state: Some(json!({ "plugin_state": ps })),
                state_meta: None,
            },
            BTreeMap::from([(
                "turn_store".into(),
                json!({ "origin_alias": "team", "origin_profile": "shared" }),
            )]),
        ))
        .unwrap();
        let shared_raw: Value = handle
            .request(METHOD_EVENT_HANDLE, &shared_env, Duration::from_secs(5), None)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_value::<StatePatch>(shared_raw["patch"].clone()).unwrap(),
            StatePatch::default()
        );
        assert_eq!(stats.total_rpcs.load(Ordering::SeqCst), 0);

        let ts_env = serde_json::to_value(EventEnvelope::from_parts(
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 2,
                payload: json!({ "user_input": "use alpha-br" }),
                state: Some(json!({ "plugin_state": ps })),
                state_meta: None,
            },
            BTreeMap::new(),
        ))
        .unwrap();
        let ts_raw: Value = handle
            .request(METHOD_EVENT_HANDLE, &ts_env, Duration::from_secs(5), None)
            .await
            .unwrap();
        let ts: StatePatch = serde_json::from_value(ts_raw["patch"].clone()).unwrap();
        ps.extend(ts.plugin_state_patch);
        let td_env = serde_json::to_value(EventEnvelope::from_parts(
            &EventParams {
                kind: EVENT_TURN_DONE.into(),
                turn: 2,
                payload: json!({}),
                state: Some(json!({ "plugin_state": ps })),
                state_meta: None,
            },
            BTreeMap::new(),
        ))
        .unwrap();
        let td_raw: Value = handle
            .request(METHOD_EVENT_HANDLE, &td_env, Duration::from_secs(5), None)
            .await
            .unwrap();
        let td: StatePatch = serde_json::from_value(td_raw["patch"].clone()).unwrap();
        ps.extend(td.plugin_state_patch);
        assert!(stats
            .commit_callers
            .lock()
            .unwrap()
            .iter()
            .all(|c| c == "agent:plugin.skills"));

        // Clean follow-up turn (turn.start + turn.done with unchanged generation) emits 0 RPCs.
        stats.reset();
        let ts3_env = serde_json::to_value(EventEnvelope::from_parts(
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 3,
                payload: json!({ "user_input": "follow up" }),
                state: Some(json!({ "plugin_state": ps })),
                state_meta: None,
            },
            BTreeMap::new(),
        ))
        .unwrap();
        let ts3_raw: Value = handle
            .request(METHOD_EVENT_HANDLE, &ts3_env, Duration::from_secs(5), None)
            .await
            .unwrap();
        let ts3: StatePatch = serde_json::from_value(ts3_raw["patch"].clone()).unwrap();
        assert_eq!(stats.ensures.load(Ordering::SeqCst), 0);
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
        ps.extend(ts3.plugin_state_patch);
        stats.reset();
        let td3_env = serde_json::to_value(EventEnvelope::from_parts(
            &EventParams {
                kind: EVENT_TURN_DONE.into(),
                turn: 3,
                payload: json!({}),
                state: Some(json!({ "plugin_state": ps })),
                state_meta: None,
            },
            BTreeMap::new(),
        ))
        .unwrap();
        let _: Value = handle
            .request(METHOD_EVENT_HANDLE, &td3_env, Duration::from_secs(5), None)
            .await
            .unwrap();
        assert_eq!(stats.total_rpcs.load(Ordering::SeqCst), 0);
        handle.shutdown().await;
    }

    // 2. `noop` target and withheld `tables` or `graph.read` capabilities emit 0 `store/*` RPCs.
    let base_cfg = tmp.path().join("base.toml");
    std::fs::write(
        &base_cfg,
        format!(
            "[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
            sk_dir.display()
        ),
    )
    .unwrap();
    for (label, target, grants) in [
        ("noop", "noop", full_grants.as_slice()),
        ("noop-uri", "noop://", full_grants.as_slice()),
        ("no-caps", "memory", &[CAPABILITY_EVENTS_BLOCKING][..]),
        (
            "no-tables",
            "memory",
            &[CAPABILITY_EVENTS_BLOCKING, CAPABILITY_GRAPH_READ][..],
        ),
        (
            "no-graph-read",
            "memory",
            &[CAPABILITY_EVENTS_BLOCKING, CAPABILITY_TABLES][..],
        ),
    ] {
        let (spy, _raw, stats) = new_spy_store();
        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&base_cfg), target, grants).await;
        let app = call_ev(
            &peer,
            EVENT_APP_START,
            0,
            json!({ "channel": "ops" }),
            json!({}),
            BTreeMap::new(),
        )
        .await
        .unwrap();
        assert!(
            app.append_system
                .as_deref()
                .unwrap_or("")
                .contains("BRIDGE_AGENTS_CANARY"),
            "case {label}"
        );
        assert!(
            !app.plugin_state_patch.contains_key(DynamicSkillPaths::KEY),
            "case {label}"
        );
        let ts = call_ev(
            &peer,
            EVENT_TURN_START,
            1,
            json!({ "user_input": "use alpha-br" }),
            json!({ "plugin_state": app.plugin_state_patch }),
            BTreeMap::new(),
        )
        .await
        .unwrap();
        assert!(
            ts.append_system
                .as_deref()
                .unwrap_or("")
                .contains("alpha-br"),
            "case {label}"
        );
        assert_eq!(
            stats.total_rpcs.load(Ordering::SeqCst),
            0,
            "case {label} must emit 0 store/* reverse-RPCs"
        );
        let _ = close_child(peer, child).await;
    }

    // 3. Remote-origin bridged targets default fail-closed to Shared unless explicitly configured
    //    `profile = "personal"` (which still enforces live `store:meta`, `store_members`, and
    //    dynamic single->multi-user flips).
    let rem_pw = "bridge_remote_pw_99";
    for target in [
        format!("postgres://app:{rem_pw}@127.0.0.1:5432/main"),
        format!("postgres://app:{rem_pw}@db.example.com:5432/team"),
    ] {
        let (spy, _raw, stats) = new_spy_store();
        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&base_cfg), &target, full_grants).await;
        let app = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        assert!(!app.plugin_state_patch.contains_key(DynamicSkillPaths::KEY));
        assert_eq!(stats.total_rpcs.load(Ordering::SeqCst), 0);
        let stderr = close_child(peer, child).await;
        assert!(!stderr.contains(rem_pw), "stderr leaked pw: {stderr}");
    }

    // Explicit `profile = "personal"` succeeds when single-user, stops on mid-session MultiUser
    // flip, and suppresses when `store_members` is already populated.
    let personal_cfg = tmp.path().join("personal_remote.toml");
    std::fs::write(
        &personal_cfg,
        format!(
            "[store]\nbackend = \"postgres\"\nprofile = \"personal\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
            sk_dir.display()
        ),
    )
    .unwrap();
    let rem_personal = format!("postgres://app:{rem_pw}@db.example.com:5432/personal");
    {
        let (spy, raw, stats) = new_spy_store();
        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&personal_cfg), &rem_personal, full_grants).await;
        let _ = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        assert!(raw
            .try_table_get::<impromptu_skills::store::Skill>("alpha-br")
            .unwrap()
            .is_some());

        // Mid-session S = 1 -> 2 shared-roster flip suppresses dirty sync.
        raw.seed_owner("human:alice").unwrap();
        raw.seed_owner("human:bob").unwrap();
        stats.reset();
        let dirty = SkillsState {
            loaded_count: 1,
            reload_generation: 7,
            available: vec![SkillEntry {
                name: "post-flip".into(),
                description: "d".into(),
                source: "inline".into(),
                path: None,
                enabled: true,
                model_invocable: true,
                user_invocable: true,
            }],
            ..Default::default()
        };
        let _ = call_ev(
            &peer,
            EVENT_TURN_DONE,
            3,
            json!({}),
            json!({ "plugin_state": { SkillsState::KEY: dirty } }),
            BTreeMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(stats.meta_reads.load(Ordering::SeqCst), 0);
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
        assert!(raw
            .try_table_get::<impromptu_skills::store::Skill>("post-flip")
            .unwrap()
            .is_none());
        let stderr = close_child(peer, child).await;
        assert!(!stderr.contains(rem_pw), "stderr leaked pw: {stderr}");
    }
    {
        let (spy, raw, stats) = new_spy_store();
        let members_spec = TableSpec {
            name: STORE_MEMBERS_TABLE.into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        };
        raw.ensure_table_spec(&members_spec).unwrap();
        raw.commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: "human:alice".into(),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: "store".into(),
                    silent: true,
                },
                CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: "human:bob".into(),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:bob".into())),
                        ("role".into(), SqlVal::Text("member".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: "store".into(),
                    silent: true,
                },
            ],
        )
        .unwrap();
        stats.reset();
        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&personal_cfg), &rem_personal, full_grants).await;
        let app = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        assert!(!app.plugin_state_patch.contains_key(DynamicSkillPaths::KEY));
        assert_eq!(stats.ensures.load(Ordering::SeqCst), 0);
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
        assert_eq!(stats.skill_reads.load(Ordering::SeqCst), 0);
        let _ = close_child(peer, child).await;
    }

    // 4. Pinned `store_uid` mismatch & sync_meta error fail closed (including with `tables` only)
    //    and redact embedded URI passwords; matching `store_uid` succeeds.
    let uid_pw = "bridge_uid_pw_44";
    let uid_target = format!("postgres://app:{uid_pw}@127.0.0.1:5432/main");
    let expected_uid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let uid_cfg = tmp.path().join("uid.toml");
    std::fs::write(
        &uid_cfg,
        format!(
            "[store]\nbackend = \"postgres\"\n[[stores]]\nalias = \"personal\"\npath = \"{uid_target}\"\nprimary = true\nprofile = \"personal\"\nstore_uid = \"{expected_uid}\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
            sk_dir.display()
        ),
    )
    .unwrap();
    for (grants, sync_err) in [
        (full_grants.as_slice(), None),
        (
            &[CAPABILITY_EVENTS_BLOCKING, CAPABILITY_TABLES][..],
            Some(format!("boom postgres://app:{uid_pw}@127.0.0.1:5432/main")),
        ),
        (
            &[CAPABILITY_EVENTS_BLOCKING, CAPABILITY_GRAPH_READ][..],
            None,
        ),
    ] {
        let (spy, _raw, stats) = new_spy_store();
        *stats.sync_meta_err.lock().unwrap() = sync_err;
        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&uid_cfg), &uid_target, grants).await;
        let err = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .expect_err("pinned store_uid failure must fail closed");
        assert!(err.message.contains("store_uid"), "err={}", err.message);
        assert!(!err.message.contains(uid_pw), "leaked pw: {}", err.message);
        assert_eq!(stats.ensures.load(Ordering::SeqCst), 0);
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
        let stderr = close_child(peer, child).await;
        assert!(!stderr.contains(uid_pw), "stderr leaked pw: {stderr}");
    }
    {
        let (spy, raw, stats) = new_spy_store();
        *stats.store_uid.lock().unwrap() = Some(expected_uid.into());
        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&uid_cfg), &uid_target, full_grants).await;
        let _ = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        assert!(raw
            .try_table_get::<impromptu_skills::store::Skill>("alpha-br")
            .unwrap()
            .is_some());
        let _ = close_child(peer, child).await;
    }

    // 5. `[stores.<alias>]` `mode = "ro"` + live `re-hello` (ro -> rw -> noop) + malformed config
    //    password redaction on real standalone child stderr.
    {
        let ro_cfg = tmp.path().join("map_ro.toml");
        std::fs::write(
            &ro_cfg,
            format!(
                "[stores.personal]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
        let (spy, raw, stats) = new_spy_store();
        raw.ensure_record_table::<SkillPath>().unwrap();
        raw.table_put(
            &Caller::human("owner").unwrap(),
            &SkillPath {
                id: dyn_dir.display().to_string(),
                path: dyn_dir.display().to_string(),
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
        stats.reset();

        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&ro_cfg), "memory", full_grants).await;
        let app_ro = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        let dp: DynamicSkillPaths =
            serde_json::from_value(app_ro.plugin_state_patch[DynamicSkillPaths::KEY].clone())
                .unwrap();
        assert_eq!(dp.paths, vec![dyn_dir.display().to_string()]);
        assert_eq!(stats.ensures.load(Ordering::SeqCst), 0);
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);

        // Re-hello to rw config enables seeding & sync; re-hello to noop suppresses bridge RPCs.
        send_hello(&peer, &ws, Some(&base_cfg), "memory", full_grants).await;
        let _ = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        assert!(raw
            .try_table_get::<impromptu_skills::store::Skill>("alpha-br")
            .unwrap()
            .is_some());

        // Live `config/reload` flipping on-disk config to `mode = "ro"` suppresses dirty writes;
        // re-hello to noop suppresses all bridge RPCs.
        std::fs::write(
            &base_cfg,
            format!(
                "[stores.personal]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
        let _: Value = peer
            .call(
                impromptu_core::plugin::METHOD_CONFIG_RELOAD,
                json!({ "config": null }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        stats.reset();
        let dirty_ro = SkillsState {
            loaded_count: 1,
            reload_generation: 99,
            available: vec![SkillEntry {
                name: "after-ro-reload".into(),
                description: "d".into(),
                source: "inline".into(),
                path: None,
                enabled: true,
                model_invocable: true,
                user_invocable: true,
            }],
            ..Default::default()
        };
        let _ = call_ev(
            &peer,
            EVENT_TURN_DONE,
            4,
            json!({}),
            json!({ "plugin_state": { SkillsState::KEY: dirty_ro } }),
            BTreeMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(stats.commits.load(Ordering::SeqCst), 0);
        assert!(raw
            .try_table_get::<impromptu_skills::store::Skill>("after-ro-reload")
            .unwrap()
            .is_none());

        stats.reset();
        send_hello(&peer, &ws, Some(&base_cfg), "noop", full_grants).await;
        let _ = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(stats.total_rpcs.load(Ordering::SeqCst), 0);
        let _ = close_child(peer, child).await;
        std::fs::write(
            &base_cfg,
            format!(
                "[skills]\npaths = [\"{}\"]\nno_global_skills = true\n",
                sk_dir.display()
            ),
        )
        .unwrap();
    }

    let bad_pw = "bridge_badcfg_pw_33";
    for (idx, body) in [
        (
            0,
            format!(
                "[[stores]]\nalias = \"personal\"\npath = \"memory\"\nstore_uid = \"postgres://u:{bad_pw}@h/db\"\n"
            ),
        ),
        (
            1,
            format!(
                "[stores.alpha]\nalias = \"beta\"\npath = \"postgres://u:{bad_pw}@127.0.0.1/db\"\n"
            ),
        ),
        (
            2,
            format!("[store]\nbackend = \"postgres://u:{bad_pw}@h/db\"\n"),
        ),
        (
            3,
            format!("[store]\nbackend = [\n# postgres://u:{bad_pw}@h/db\n"),
        ),
    ] {
        let bad_cfg = tmp.path().join(format!("oop_bad_{idx}.toml"));
        std::fs::write(&bad_cfg, body).unwrap();
        let (spy, _raw, stats) = new_spy_store();
        let (peer, child) = spawn_standalone(&bin, &home, spy, Arc::clone(&stats));
        send_hello(&peer, &ws, Some(&bad_cfg), "memory", full_grants).await;
        let _ = call_ev(&peer, EVENT_APP_START, 0, json!({}), json!({}), BTreeMap::new()).await;
        let _ = call_ev(
            &peer,
            EVENT_TURN_START,
            1,
            json!({ "user_input": "hi" }),
            json!({}),
            BTreeMap::new(),
        )
        .await;
        assert_eq!(
            stats.total_rpcs.load(Ordering::SeqCst),
            0,
            "malformed cfg {idx} must emit 0 store/* reverse-RPCs"
        );
        let stderr = close_child(peer, child).await;
        assert!(
            !stderr.contains(bad_pw),
            "malformed cfg {idx} leaked password in stderr: {stderr}"
        );
    }
}

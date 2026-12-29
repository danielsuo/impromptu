//! Live NDJSON `core::rpc` contract & manifest parity tests for `impromptu-compaction` (`task-4741`).

use impromptu_compaction::{
    contract, plugin_builder, CompactionRuntime, ContextBreakdown, ContextParams,
    COMPACTION_STATE_KEY,
};
use impromptu_core::plugin::{
    EventParams,
    HelloParams,
    HelloReply,
    HostContext,
    ShutdownParams,
    StateMeta,
};
use impromptu_compaction::CompactionEventResult as EventHandleResult;
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::BufReader;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_compaction_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-compaction")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return absolutize(pb);
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(5) {
            for cand in [
                anc.join("impromptu-compaction"),
                anc.join("packages/compaction/impromptu-compaction"),
                anc.join("debug/impromptu-compaction"),
            ] {
                if cand.is_file() {
                    return absolutize(cand);
                }
            }
        }
    }
    PathBuf::from("impromptu-compaction")
}

#[test]
fn compaction_manifest_matches_contract_constants() {
    let doc: toml::Value =
        toml::from_str(include_str!("../plugin.toml")).expect("valid plugin.toml");

    assert_eq!(doc["name"].as_str(), Some(contract::PLUGIN_NAME));
    assert_eq!(doc["version"].as_str(), Some(contract::PLUGIN_VERSION));
    assert_eq!(doc["rpc_version"].as_integer(), Some(contract::RPC_VERSION as i64));

    let manifest_props = doc["config_schema"]["properties"]
        .as_table()
        .expect("plugin.toml [config_schema.properties]");
    let rust_schema = contract::config_schema();
    let rust_props = rust_schema["properties"]
        .as_object()
        .expect("CompactionConfig schema properties");
    let manifest_keys: std::collections::BTreeSet<&str> =
        manifest_props.keys().map(String::as_str).collect();
    let rust_keys: std::collections::BTreeSet<&str> =
        rust_props.keys().map(String::as_str).collect();
    assert_eq!(
        manifest_keys, rust_keys,
        "plugin.toml [config_schema.properties] must match CompactionConfig fields"
    );
    let bg = &manifest_props["background_threshold_ratio"];
    assert_eq!(
        (bg["default"].as_float(), bg["minimum"].as_float(), bg["maximum"].as_float()),
        (Some(0.70), Some(0.10), Some(0.95))
    );
    let blk = &manifest_props["blocking_threshold_ratio"];
    assert_eq!(
        (blk["default"].as_float(), blk["minimum"].as_float(), blk["maximum"].as_float()),
        (Some(0.88), Some(0.11), Some(1.0))
    );

    fn str_list(v: &toml::Value) -> Vec<&str> {
        v.as_array()
            .expect("expected TOML array")
            .iter()
            .map(|x| x.as_str().expect("expected string item"))
            .collect()
    }
    assert_eq!(str_list(&doc["consumes"]), contract::COMPACTION_CONSUMED_EVENTS);
    assert_eq!(str_list(&doc["emits"]), contract::COMPACTION_EMITTED_EVENTS);
    assert_eq!(
        str_list(&doc["capabilities"]["emit_allow"]),
        contract::COMPACTION_EMITTED_EVENTS
    );

    let cb_patterns: Vec<&str> = doc["callbacks"]
        .as_array()
        .expect("callbacks array")
        .iter()
        .map(|cb| cb["pattern"].as_str().expect("callback pattern"))
        .collect();
    assert_eq!(cb_patterns, contract::COMPACTION_CONSUMED_EVENTS);
}

#[tokio::test]
async fn live_ndjson_rpc_methods_hello_config_and_typed_state_parity() {
    let bin = find_compaction_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", bin.display()));
    let child_stdin = child.stdin.take().expect("child stdin");
    let child_stdout = child.stdout.take().expect("child stdout");
    let peer = RpcPeer::spawn(BufReader::new(child_stdout), child_stdin, RpcRegistry::new());
    let rpc_timeout = Some(Duration::from_secs(5));

    // 1. Live `plugin/hello` with `config: Value::Null` must succeed and advertise `CompactionConfig` schema + callbacks.
    let hello: HelloReply = serde_json::from_value(
        peer.call(
            contract::METHOD_PLUGIN_HELLO,
            json!(HelloParams {
                rpc_version: contract::RPC_VERSION,
                agent_id: "parity-test".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                ],
                host: HostContext::default(),
                config: Value::Null,
                auth_token: None,
                ..Default::default()
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live plugin/hello with null config"),
    )
    .expect("deserialize HelloReply");
    assert_eq!(hello.name.as_deref(), Some(contract::PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), Some(contract::PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, contract::RPC_VERSION);
    let hello_patterns: Vec<&str> = hello.events.iter().map(|c| c.pattern.as_str()).collect();
    assert_eq!(hello_patterns, contract::COMPACTION_CONSUMED_EVENTS);
    assert_eq!(
        hello.config_schema,
        Some(contract::config_schema()),
        "live plugin/hello config_schema must match CompactionConfig JsonSchema"
    );
    let cfg_schema = hello.config_schema.as_ref().expect("config_schema");
    for field in ["threshold_tokens", "compaction_limit"] {
        let min_val = cfg_schema.pointer(&format!("/properties/{field}/minimum"));
        assert_eq!(
            min_val,
            Some(&json!(1)),
            "config_schema field '{field}' must enforce minimum: 1, got schema: {cfg_schema}"
        );
    }

    // 2. 3-way parity: `contract::methods()` == `plugin_builder(...).method_specs()` == live NDJSON `rpc/methods`!
    let live_methods_val: Value = peer
        .call(contract::RPC_METHODS_METHOD, Value::Null, rpc_timeout, None)
        .await
        .expect("live rpc/methods");
    let mut live_specs: Vec<MethodSpec> = serde_json::from_value(
        live_methods_val.get("methods").cloned().unwrap_or(live_methods_val),
    )
    .expect("deserialize live MethodSpec list");
    live_specs.retain(|m| {
        m.method != contract::RPC_METHODS_METHOD && m.method != contract::RPC_CANCEL_METHOD
    });
    live_specs.sort_by(|a, b| a.method.cmp(&b.method));

    let mut builder_specs = plugin_builder(CompactionRuntime::default())
        .method_specs()
        .expect("plugin_builder.method_specs()");
    builder_specs.retain(|m| {
        m.method != contract::RPC_METHODS_METHOD && m.method != contract::RPC_CANCEL_METHOD
    });
    builder_specs.sort_by(|a, b| a.method.cmp(&b.method));

    let contract_specs = contract::methods();
    assert_eq!(
        builder_specs, contract_specs,
        "plugin_builder.method_specs() drifted from contract::methods()"
    );
    assert_eq!(
        live_specs, contract_specs,
        "live impromptu-compaction NDJSON rpc/methods drifted from contract::methods()"
    );
    let ctx_spec = contract_specs
        .iter()
        .find(|m| m.method == contract::METHOD_COMPACTION_CONTEXT)
        .expect("compaction/context MethodSpec present");
    assert_eq!(
        ctx_spec.input_schema.get("type").and_then(Value::as_str),
        Some("object"),
        "compaction/context input_schema must be strongly typed ContextParams object, got: {}",
        ctx_spec.input_schema
    );
    assert_eq!(
        ctx_spec.output_schema.as_ref().and_then(|s| s.get("type")).and_then(Value::as_str),
        Some("object"),
        "compaction/context output_schema must be strongly typed ContextBreakdown object, got: {:?}",
        ctx_spec.output_schema
    );

    // 3. Fail-closed config validation on `plugin/hello` + live config override + Value::Null reset!
    for bad_cfg in [
        json!({ "threshold_tokens": "bad" }),
        json!({ "threshold_tokns": 50000 }),
        json!({ "threshold_tokens": 0 }),
        json!({ "compaction_limit": 0 }),
        json!("not-an-object"),
    ] {
        let err = peer
            .call(
                contract::METHOD_PLUGIN_HELLO,
                json!(HelloParams {
                    rpc_version: contract::RPC_VERSION,
                    agent_id: "parity-test".into(),
                    runtime_id: 1,
                    granted: vec!["events.blocking".into(), "events.emit".into()],
                    host: HostContext::default(),
                    config: bad_cfg.clone(),
                    auth_token: None,
                    ..Default::default()
                }),
                rpc_timeout,
                None,
            )
            .await
            .expect_err("malformed plugin/hello config must fail closed");
        assert_eq!(
            err.code,
            RpcErrorCode::InvalidParams.code(),
            "expected -32602 InvalidParams for {bad_cfg}, got: {err:?}"
        );
    }

    // Unknown field on typed `compaction/context` must also fail closed with -32602 (`deny_unknown_fields`).
    let bad_ctx_err = peer
        .call(
            contract::METHOD_COMPACTION_CONTEXT,
            json!({ "unknown_field": true }),
            rpc_timeout,
            None,
        )
        .await
        .expect_err("unknown field in ContextParams must fail closed");
    assert_eq!(
        bad_ctx_err.code,
        RpcErrorCode::InvalidParams.code(),
        "expected -32602 InvalidParams for unknown ContextParams key, got: {bad_ctx_err:?}"
    );

    let _: HelloReply = serde_json::from_value(
        peer.call(
            contract::METHOD_PLUGIN_HELLO,
            json!(HelloParams {
                rpc_version: contract::RPC_VERSION,
                agent_id: "parity-test".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into(), "events.emit".into()],
                host: HostContext::default(),
                config: json!({ "threshold_tokens": 12800 }),
                auth_token: None,
                ..Default::default()
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live plugin/hello with valid threshold_tokens override"),
    )
    .expect("deserialize HelloReply after override");

    let bd: ContextBreakdown = serde_json::from_value(
        peer.call(
            contract::METHOD_COMPACTION_CONTEXT,
            json!(ContextParams::default()),
            rpc_timeout,
            None,
        )
        .await
        .expect("live compaction/context"),
    )
    .expect("deserialize ContextBreakdown");
    assert_eq!(
        bd.threshold_tokens, 12800,
        "plugin/hello config override must apply to live compaction/context"
    );

    // 4. Live `event/handle` (`step.start`) patch deserializes strictly into `CompactionPluginState` (`deny_unknown_fields`).
    let step_res: EventHandleResult = serde_json::from_value(
        peer.call(
            contract::METHOD_EVENT_HANDLE,
            json!(EventParams {
                kind: contract::EVENT_STEP_START.into(),
                payload: json!({}),
                state: Some(json!({})),
                state_meta: Some(StateMeta {
                    message_count: 1,
                    est_tokens: 100,
                    ..Default::default()
                }),
                turn: 1,
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live event/handle step.start"),
    )
    .expect("deserialize EventHandleResult");
    let patch = step_res.patch.as_ref().expect("expected step.start state patch");
    let comp_val = patch
        .plugin_state_patch
        .get(COMPACTION_STATE_KEY)
        .expect("expected plugin_state[\"compaction\"] entry");
    let comp_state: contract::CompactionPluginState = serde_json::from_value(comp_val.clone())
        .expect("plugin_state[\"compaction\"] must match contract::CompactionPluginState (deny_unknown_fields)");
    assert_eq!(comp_state.last_thresh, 12800);
    assert_eq!(comp_state.compaction_count, 0);
    assert!(!comp_state.limit_reached);

    // 4b. Re-invoking `plugin/hello` with `config: Value::Null` resets override back to base config!
    let _: HelloReply = serde_json::from_value(
        peer.call(
            contract::METHOD_PLUGIN_HELLO,
            json!(HelloParams {
                rpc_version: contract::RPC_VERSION,
                agent_id: "parity-test".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into(), "events.emit".into()],
                host: HostContext::default(),
                config: Value::Null,
                auth_token: None,
                ..Default::default()
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("re-hello with Value::Null"),
    )
    .expect("deserialize HelloReply after null reset");
    let bd_reset: ContextBreakdown = serde_json::from_value(
        peer.call(
            contract::METHOD_COMPACTION_CONTEXT,
            json!(ContextParams::default()),
            rpc_timeout,
            None,
        )
        .await
        .expect("live compaction/context after null reset"),
    )
    .expect("deserialize ContextBreakdown after null reset");
    assert_ne!(
        bd_reset.threshold_tokens, 12800,
        "plugin/hello(config=null) must clear prior override"
    );

    // 5. Clean `plugin/shutdown` notification + EOF exit.
    peer.notify(
        contract::METHOD_PLUGIN_SHUTDOWN,
        json!(ShutdownParams { reason: "parity_done".into() }),
    )
    .await
    .expect("live plugin/shutdown");
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(3), child.wait())
        .await
        .expect("impromptu-compaction should exit promptly after plugin/shutdown")
        .expect("wait child");
    assert!(status.success(), "impromptu-compaction exited with {status}");
}

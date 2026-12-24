//! Contract tests for provider-neutral L1 `plugins/models/` (`impromptu-models`):
//! `plugin.toml` parity (`models` + decoupled `quota_guard` groups, zero bundled `gemini` or
//! `net.http`), live NDJSON `plugin/hello` / `rpc/methods` / `plugin/shutdown`, fail-closed
//! `-32602` config validation, and independent group disables.

use agent_test_common::find_runfile;
use impromptu_core::config::parse_toml_str;
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::plugin::{
    load_plugins_from_config, parse_plugin_manifest_str, EventParams, GroupConfigEntry,
    HelloParams, HelloReply, PluginManifest, PluginPolicyConfig, ShutdownParams,
    CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_core::{Context, Event, EventQueue};
use impromptu_models::wire::{CATALOG_DELTA_EVENT, MODELS_REFRESH_EVENT};
use impromptu_turn::plugin::{validate_hello_methods, EventHandleResult, ExecPlugins};
use impromptu_turn::{ContextTurnExt, Message, Model, StepDecision};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::BufReader;

const MODELS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

fn find_models_bin() -> PathBuf {
    let raw = option_env!("CARGO_BIN_EXE_impromptu-models")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(|| find_runfile("impromptu-models"));
    if raw.is_absolute() {
        raw
    } else {
        std::env::current_dir().unwrap().join(raw)
    }
}

fn specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|spec| (spec.method.clone(), spec)).collect()
}

#[test]
fn provider_neutral_models_manifest_parity_and_zero_http_transport() {
    let raw: PluginManifest = parse_toml_str(MODELS_PLUGIN_TOML).unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        "models",
        &std::env::temp_dir(),
        MODELS_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert_eq!(manifest.name, "models");
    assert_eq!(raw.rpc_version, Some(CORE_PLUGIN_RPC_VERSION));
    assert_eq!(manifest.cmd, vec!["impromptu-models".to_string()]);
    assert!(raw.capabilities.allow_in_subagent);
    assert!(
        !raw.capabilities.allow.iter().any(|c| c == "net.http"),
        "L1 models substrate must not request net.http"
    );

    let groups: BTreeMap<&str, Option<PluginGroupKind>> =
        manifest.groups.iter().map(|g| (g.name.as_str(), g.kind)).collect();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups.get("models").copied().flatten(), Some(PluginGroupKind::Capability));
    assert_eq!(groups.get("quota_guard").copied().flatten(), Some(PluginGroupKind::Policy));

    assert_eq!(raw.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["models"]);
    assert!(!manifest.tools.iter().any(|t| t.name == "gemini_discover"));
    let emits: BTreeSet<&str> = raw.emits.iter().map(String::as_str).collect();
    assert!(!emits.contains("gemini.discovered") && !emits.contains("gemini.usage"));

    let cargo_toml = include_str!("../Cargo.toml");
    let normal_deps = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|s| s.split("[dev-dependencies]").next())
        .expect("[dependencies] section");
    assert!(!normal_deps.contains("reqwest"), "plugins/models must stay reqwest-free");
    assert!(
        !normal_deps.contains("impromptu_telemetry"),
        "plugins/models must have zero runtime dependency on impromptu_telemetry"
    );
    assert!(
        !normal_deps.contains("impromptu_gemini"),
        "plugins/models must have zero dependency on peer impromptu_gemini"
    );
}

#[tokio::test]
async fn live_models_binary_ndjson_contract_and_independent_group_disables() {
    let bin = find_models_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", bin.display()));
    let stdout = child.stdout.take().unwrap();
    let stdin = child.stdin.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());

    // 1) Fail-closed `-32602` on malformed `group_configs.quota_guard`.
    let mut bad_gc = BTreeMap::new();
    bad_gc.insert(
        "quota_guard".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"default_cooldown_ms": 60_000, "max_cooldown_ms": 1_000}),
        },
    );
    let err = peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                group_configs: bad_gc,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect_err("malformed group_configs.quota_guard must fail closed");
    assert_eq!(err.code, RpcErrorCode::InvalidParams.code());

    // 2) Clean `plugin/hello` + `rpc/methods` 1:1 parity + `event/handle` + `plugin/shutdown`.
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                granted: vec!["events.emit".into()],
                config: Value::Null,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("models"));
    assert_eq!(hello.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["models"]);
    validate_hello_methods("models", &hello.methods).unwrap();

    let live_methods: Vec<MethodSpec> =
        peer.call_typed(RPC_METHODS_METHOD, &Value::Null, None, None).await.unwrap();
    assert_eq!(specs_by_name(live_methods), specs_by_name(hello.methods));

    let ev_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: MODELS_REFRESH_EVENT.into(),
                payload: json!({"target": "other-provider"}),
                state: None,
                state_meta: None,
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(ev_res.emit.is_empty());

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "contract_test".into() }).unwrap(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.unwrap().unwrap();
    assert!(status.success());

    // 3) `ExecPlugins` group disables: `models` (`echo`) + `quota_guard` park, then `quota_guard`
    //    disabled (no park), then `models` disabled cleanly.
    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join("models_plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let manifest_raw = MODELS_PLUGIN_TOML
        .replace("cmd = [\"impromptu-models\"]", &format!("cmd = [{:?}]", bin.display()));
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let base = format!(
        "[plugins]\npaths = [{:?}]\n\n[plugins.models]\ngrant_manifest = true\n",
        pdir.display()
    );

    let cfg_default = dir.path().join("default.toml");
    std::fs::write(&cfg_default, &base).unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_default)).unwrap());
    oop.prepare().await.unwrap();
    let echo_pm = impromptu_models::exec_model_for(&oop, "echo/test").expect("models active");
    let mut noop = |_| {};
    assert_eq!(
        echo_pm.for_model("echo").complete(&[Message::user("hi")], &[], &mut noop).await.unwrap().text,
        "echo: hi"
    );
    let mut ctx = Context::default();
    oop.register(&mut ctx);
    let q = EventQueue::default();
    let cancel = ctx.cancel.clone();
    let err_out = ctx
        .dispatch_turn_event(
            Event::new(
                "model.error",
                json!({"model": "echo", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 30_000}),
            ),
            1,
            &q,
            &cancel,
        )
        .await
        .unwrap();
    assert!(matches!(err_out.decision, Some(StepDecision::Park(_))));
    let blocked = ctx
        .dispatch_turn_event(Event::new("model.call", json!({"model": "echo"})), 2, &q, &cancel)
        .await
        .unwrap();
    assert!(matches!(blocked.decision, Some(StepDecision::Park(_))));
    drop(ctx);

    let cfg_no_qg = dir.path().join("no_qg.toml");
    std::fs::write(&cfg_no_qg, format!("{base}\n[plugins.quota_guard]\nenabled = false\n"))
        .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_no_qg)).unwrap());
    oop.prepare().await.unwrap();
    let mut ctx = Context::default();
    oop.register(&mut ctx);
    let q2 = EventQueue::default();
    let no_qg = ctx
        .dispatch_turn_event(
            Event::new(
                "model.error",
                json!({"model": "echo", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 30_000}),
            ),
            1,
            &q2,
            &ctx.cancel.clone(),
        )
        .await
        .unwrap();
    assert!(no_qg.decision.is_none());
    drop(ctx);

    let cfg_no_models = dir.path().join("no_models.toml");
    std::fs::write(
        &cfg_no_models,
        format!("{base}enabled = false\n\n[plugins.quota_guard]\nenabled = true\n"),
    )
    .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_no_models)).unwrap());
    oop.prepare().await.unwrap();
    assert!(impromptu_models::exec_model_for(&oop, "echo/test").is_none());
    let mut ctx = Context::default();
    oop.register(&mut ctx);
    assert!(!ctx.funcs.iter().any(|f| f.name == "advisor"));
    let q3 = EventQueue::default();
    ctx.dispatch_turn_event(
        Event::new(CATALOG_DELTA_EVENT, json!({"provider": "gemini"})),
        1,
        &q3,
        &ctx.cancel.clone(),
    )
    .await
    .unwrap();
}

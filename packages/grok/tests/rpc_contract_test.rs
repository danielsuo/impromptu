//! Contract tests for peer `packages/grok/` (`impromptu-grok`, `[contracts] model_provider = 1`).

use agent_test_common::find_runfile;
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::pkg::runtime::parse_config_str;
use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_hello_surface_methods, HelloParams, HelloReply,
    PluginManifest, PluginPolicyConfig, SetupValidateKind, ShutdownParams,
    CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_grok::contract::{
    grok_config_schema, grok_host_methods, grok_plugin_methods, methods, GrokGroupConfig,
    GROK_CAPABILITIES_ALLOW, GROK_EMITTED_EVENTS, GROK_OBSERVED_EVENTS, GROK_PLUGIN_TOML,
    GROK_PLUGIN_VERSION, GROK_SCHEMES, MODEL_NAME_GROK, RPC_VERSION, TOOL_GROK_DISCOVER,
};
use impromptu_grok::{grok_discover_tool_decl, grok_model_decl, is_grok_model_spec, is_grok_refresh_trigger};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::BufReader;
use tokio::process::Command;

fn grok_bin() -> PathBuf {
    option_env!("CARGO_BIN_EXE_impromptu-grok")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(|| find_runfile("impromptu-grok"))
}

#[test]
fn grok_method_specs_and_manifest_parity() {
    let plugin_methods = grok_plugin_methods();
    let host_methods = grok_host_methods();
    let all_methods = methods();
    assert!(!plugin_methods.is_empty());
    assert!(!host_methods.is_empty());
    assert!(all_methods.len() >= plugin_methods.len());
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_hello_surface_methods("grok", true, false, true, true, &plugin_methods).unwrap();

    let raw_val = parse_config_str(Some("toml"), GROK_PLUGIN_TOML).unwrap();
    let raw_manifest: PluginManifest = serde_json::from_value(raw_val).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        "grok",
        tmp.path(),
        GROK_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .unwrap();

    assert_eq!(manifest.name, "grok");
    assert_eq!(manifest.version.as_deref(), Some(GROK_PLUGIN_VERSION));
    assert_eq!(raw_manifest.rpc_version, Some(RPC_VERSION));
    assert_eq!(manifest.default_enabled, Some(false));
    assert_eq!(manifest.cmd, vec!["impromptu-grok".to_string()]);
    assert!(raw_manifest.capabilities.allow_in_subagent);
    assert_eq!(manifest.contracts.get("model_provider").copied(), Some(1));
    assert_eq!(manifest.groups.len(), 1);
    assert_eq!(manifest.groups[0].name, "grok");
    assert_eq!(manifest.groups[0].kind, Some(PluginGroupKind::Capability));
    assert_eq!(manifest.groups[0].default_enabled, Some(false));

    let cap_allow: BTreeSet<&str> =
        raw_manifest.capabilities.allow.iter().map(String::as_str).collect();
    assert_eq!(cap_allow, GROK_CAPABILITIES_ALLOW.iter().copied().collect());

    let decl = raw_manifest.models.iter().find(|m| m.name == MODEL_NAME_GROK).unwrap();
    assert_eq!(decl.schemes, GROK_SCHEMES.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
    assert_eq!(decl, &grok_model_decl());

    let callbacks: BTreeSet<&str> = manifest.callbacks.iter().map(|c| c.pattern.as_str()).collect();
    assert_eq!(callbacks, GROK_OBSERVED_EVENTS.iter().copied().collect());
    let emits: BTreeSet<&str> = raw_manifest.emits.iter().map(String::as_str).collect();
    assert_eq!(emits, GROK_EMITTED_EVENTS.iter().copied().collect());

    let setup = manifest.setup.as_ref().expect("setup");
    assert!(setup.auth.is_none(), "grok must be API-key-only with no CLI auth track");
    assert!(setup.requires_binaries.is_empty(), "grok must not require a CLI binary");
    assert_eq!(setup.secrets.len(), 1);
    let sec = &setup.secrets[0];
    assert_eq!(sec.key, "XAI_API_KEY");
    assert_eq!(sec.env_var.as_deref(), Some("XAI_API_KEY"));
    assert!(!sec.optional);
    assert_eq!(sec.key_prefix.as_deref(), Some("xai-"));
    assert_eq!(sec.placeholder.as_deref(), Some("xai-..."));
    let v = sec.validate.as_ref().expect("validate");
    assert_eq!(v.kind, SetupValidateKind::HttpGet);
    assert_eq!(v.url.as_deref(), Some("https://api.x.ai/v1/models"));
    assert_eq!(v.header.as_deref(), Some("Authorization: Bearer"));

    assert_eq!(grok_discover_tool_decl().name, TOOL_GROK_DISCOVER);
    assert!(grok_config_schema()["properties"].is_object());
    assert!(GrokGroupConfig::from_group_value(&Value::Null).is_ok());
    assert!(GrokGroupConfig::from_group_value(&json!({ "unknown_field": 1 })).is_err());
    assert!(GrokGroupConfig::from_group_value(&json!({ "timeout_secs": 0 })).is_err());
    assert!(GrokGroupConfig::from_group_value(&json!({ "temperature": 2.5 })).is_err());

    assert!(is_grok_model_spec("grok"));
    assert!(is_grok_model_spec("grok/grok-4.7"));
    assert!(is_grok_model_spec("GROK:grok-4.6"));
    assert!(!is_grok_model_spec("gemini/gemini-2.5-pro"));
    assert!(is_grok_refresh_trigger("models.refresh", &json!({ "target": "grok" })));
    assert!(is_grok_refresh_trigger("models.refresh", &json!({ "target": "*" })));
    assert!(!is_grok_refresh_trigger("models.refresh", &json!({ "target": "gemini" })));
    assert!(!is_grok_refresh_trigger("models.refresh", &json!({ "provider": "grok", "payload": {} })));
}

#[tokio::test]
async fn oop_binary_handshake_and_shutdown() {
    let mut child = Command::new(grok_bin())
        .env_remove("XAI_API_KEY")
        .env_remove("IMP_CONFIG_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-grok");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());
    let reply: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "contract-test".into(),
                runtime_id: 1,
                granted: vec!["models".into(), "tools".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("hello");
    assert_eq!(reply.name.as_deref(), Some("grok"));
    assert_eq!(reply.models, vec![grok_model_decl()]);
    assert_eq!(reply.tools.len(), 1);
    assert_eq!(reply.tools[0].name, TOOL_GROK_DISCOVER);
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "contract_test".into() }).unwrap(),
    )
    .await
    .expect("shutdown");
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
        .await
        .expect("plugin exit timeout")
        .expect("wait");
    assert!(status.success(), "exit={status}");
}

//! Contract tests for `plugins/mcp/` (`MethodSpec` catalog, `plugin.toml` parity,
//! `Value::Null` defaulting, schema bounds, and live `impromptu-mcp` NDJSON wire checks).

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    HelloParams,
    HelloReply,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolsListParams,
    ToolsListResult,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{validate_hello_methods, ToolCallResult};
use impromptu_core::rpc::{MethodSpec, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_mcp::{
    build_mcp_plugin, mcp_host_methods, mcp_plugin_methods, methods, notification_event_kind,
    McpConfig, McpManager, EVENT_MCP_NOTIFICATION, EVENT_MCP_PROMPTS_CHANGED,
    EVENT_MCP_RESOURCES_CHANGED, EVENT_MCP_RESOURCE_UPDATED, EVENT_MCP_TOOLS_CHANGED,
    MCP_EMITTED_EVENTS, MCP_PLUGIN_TOML, MCP_TOOL_NAMES, RPC_VERSION, TOOL_MCP_REFRESH,
    TOOL_MCP_SERVERS,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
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

fn walk_find(root: &Path, file: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|s| s.to_str()) == Some(file) {
                return Some(absolutize(p));
            }
        }
    }
    None
}

fn find_mcp_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-mcp")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return absolutize(pb);
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-mcp");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&srcdir), "impromptu-mcp") {
            return found;
        }
    }
    panic!("could not locate compiled `impromptu-mcp` binary");
}

#[test]
fn method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = mcp_plugin_methods();
    let host_methods = mcp_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(!host_methods.is_empty());
    assert!(all_methods.len() >= plugin_methods.len());
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods("mcp", &plugin_methods).unwrap();
    validate_hello_surface_methods("mcp", true, false, false, false, &plugin_methods).unwrap();

    let mgr = McpManager::new().unwrap();
    let builder_methods = build_mcp_plugin(mgr).method_specs().unwrap();
    let expected: BTreeSet<String> = plugin_methods.iter().map(|m| m.method.clone()).collect();
    let actual: BTreeSet<String> = builder_methods.iter().map(|m| m.method.clone()).collect();
    assert_eq!(actual, expected);

    // Check `plugin.toml` consumes, emits, emit_allow, and tool catalog parity.
    let dir = std::env::temp_dir();
    let (manifest, _) = parse_plugin_manifest_str(
        "mcp",
        &dir,
        MCP_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert!(
        manifest.callbacks.is_empty(),
        "plugin.toml callbacks/consumes must be empty"
    );
    let expected_events: BTreeSet<&str> = MCP_EMITTED_EVENTS.iter().copied().collect();
    let toml_emit_allow: BTreeSet<&str> =
        manifest.emit_allow.iter().map(String::as_str).collect();
    assert_eq!(toml_emit_allow, expected_events);
    assert_eq!(
        notification_event_kind("notifications/tools/list_changed"),
        EVENT_MCP_TOOLS_CHANGED
    );
    assert_eq!(
        notification_event_kind("notifications/resources/list_changed"),
        EVENT_MCP_RESOURCES_CHANGED
    );
    assert_eq!(
        notification_event_kind("notifications/prompts/list_changed"),
        EVENT_MCP_PROMPTS_CHANGED
    );
    assert_eq!(
        notification_event_kind("notifications/resources/updated"),
        EVENT_MCP_RESOURCE_UPDATED
    );
    assert_eq!(notification_event_kind("notifications/custom"), EVENT_MCP_NOTIFICATION);

    let toml_names: BTreeSet<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    let const_names: BTreeSet<&str> = MCP_TOOL_NAMES.iter().copied().collect();
    assert_eq!(toml_names, const_names);

    // Verify `McpConfig` schema exposes bounded limits and defaults Value::Null safely.
    let null_cfg = McpConfig::from_plugin_value(&Value::Null).unwrap();
    assert!(null_cfg.servers.is_empty());
}

#[tokio::test]
async fn live_binary_ndjson_hello_rpc_methods_tools_and_null_defaulting() {
    let bin = find_mcp_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-mcp binary");

    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());

    // 1. `plugin/hello` with `config: Value::Null` must default cleanly.
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: Value::Null,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("mcp"));
    assert_eq!(hello.rpc_version, RPC_VERSION);
    assert!(hello.events.is_empty());
    validate_hello_methods("mcp", &hello.methods).unwrap();

    // 2. `rpc/methods` over the live wire must match `HelloReply.methods` and `mcp_plugin_methods()`.
    let rpc_methods: Vec<MethodSpec> = peer
        .call_typed(RPC_METHODS_METHOD, &Value::Null, None, None)
        .await
        .unwrap();
    let hello_names: BTreeSet<String> = hello.methods.iter().map(|m| m.method.clone()).collect();
    let rpc_names: BTreeSet<String> = rpc_methods.iter().map(|m| m.method.clone()).collect();
    let contract_names: BTreeSet<String> = mcp_plugin_methods()
        .into_iter()
        .map(|m| m.method)
        .collect();
    assert_eq!(hello_names, contract_names);
    assert_eq!(rpc_names, contract_names);

    // 3. `tools/list` must match `plugin.toml` tool catalog, doors, and minLength bounds.
    let listed: ToolsListResult = peer
        .call_typed(METHOD_TOOLS_LIST, &ToolsListParams::default(), None, None)
        .await
        .unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        "mcp",
        &std::env::temp_dir(),
        MCP_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(listed.tools.len(), manifest.tools.len());
    for t in &manifest.tools {
        let decl = listed
            .tools
            .iter()
            .find(|d| d.name == t.name)
            .unwrap_or_else(|| panic!("missing tool {} from live tools/list", t.name));
        assert_eq!(decl.door, t.door, "door mismatch for {}", t.name);
        if let Some(req) = t.parameters.get("required").and_then(Value::as_array) {
            for r in req {
                let field = r.as_str().unwrap();
                let min_len = decl.parameters["properties"][field]["minLength"]
                    .as_u64()
                    .unwrap_or(0);
                assert!(
                    min_len >= 1,
                    "expected minLength >= 1 for {}.{}, schema={}",
                    t.name,
                    field,
                    decl.parameters
                );
            }
        }
    }

    // 4. `tools/call` with `Value::Null` args on `mcp_servers` and `mcp_refresh` must succeed.
    let srv_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_MCP_SERVERS.into(),
                args: Value::Null,
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(srv_res.text.as_deref(), Some("[]"));

    let ref_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_MCP_REFRESH.into(),
                args: Value::Null,
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(ref_res.text.as_deref(), Some("[]"));

    // 5. Boundary validation: empty/unknown server fails closed without panicking.
    let bad = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_read_resource".into(),
                args: json!({"server": "", "uri": "mem://x"}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(!bad.message.is_empty());

    // 6. Clean `plugin/shutdown` exits 0.
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "rpc_contract_test".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "impromptu-mcp exited with {status}");
}

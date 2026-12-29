//! Contract tests for `packages/mcp/` (`MethodSpec` catalog, `plugin.toml` parity,
//! `Value::Null` defaulting, schema bounds, and live `impromptu-mcp` NDJSON wire checks).

use impromptu_core::agent::Part;
use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_core_hello_methods,
    validate_hello_surface_methods,
    HelloParams,
    HelloReply,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolCallResult,
    ToolsListParams,
    ToolsListResult,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    schema_for, validate_json_schema, MethodSpec, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use impromptu_mcp::{
    build_mcp_plugin, mcp_host_methods, mcp_plugin_methods, methods, notification_event_kind,
    McpConfig, McpManager, McpReconnectConfig, EVENT_MCP_NOTIFICATION, EVENT_MCP_PROMPTS_CHANGED,
    EVENT_MCP_RESOURCES_CHANGED, EVENT_MCP_RESOURCE_UPDATED, EVENT_MCP_TOOLS_CHANGED,
    MCP_EMITTED_EVENTS, MCP_PLUGIN_TOML, MCP_TOOL_NAMES, RPC_VERSION, TOOL_MCP_READ_RESOURCE,
    TOOL_MCP_REFRESH, TOOL_MCP_SERVERS,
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

    validate_core_hello_methods("mcp", &plugin_methods).unwrap();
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

    // Verify `McpConfig` and `McpReconnectConfig` match `plugin.toml` `[config_schema]` 1:1
    // (keys, defaults, types, and min/max bounds) and default `Value::Null` safely.
    let null_cfg = McpConfig::from_plugin_value(&Value::Null).unwrap();
    assert!(null_cfg.servers.is_empty());
    let cfg_schema = manifest
        .config_schema
        .as_ref()
        .expect("plugin.toml must declare [config_schema]");
    let toml_props = cfg_schema["properties"].as_object().unwrap();
    let rust_cfg_schema = schema_for::<McpConfig>();
    let rust_props = rust_cfg_schema["properties"].as_object().unwrap();
    let default_val = serde_json::to_value(&null_cfg).unwrap();
    let default_obj = default_val.as_object().unwrap();

    let toml_keys: BTreeSet<&str> = toml_props.keys().map(String::as_str).collect();
    let rust_keys: BTreeSet<&str> = rust_props
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "reconnect")
        .collect();
    assert_eq!(toml_keys, rust_keys, "McpConfig vs plugin.toml key drift");
    for key in &toml_keys {
        let tp = &toml_props[*key];
        let rp = &rust_props[*key];
        assert_eq!(tp.get("type"), rp.get("type"), "type drift for {key}");
        assert_eq!(tp.get("minimum"), rp.get("minimum"), "minimum drift for {key}");
        assert_eq!(tp.get("maximum"), rp.get("maximum"), "maximum drift for {key}");
        assert_eq!(
            tp.get("default"),
            default_obj.get(*key),
            "default drift for {key}"
        );
        validate_json_schema(tp, &default_obj[*key])
            .unwrap_or_else(|e| panic!("default for {key} failed schema validation: {e}"));
    }

    let reconnect_section = cfg_schema["x-sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["x-section"] == "plugins.mcp.reconnect")
        .expect("missing plugins.mcp.reconnect x-section");
    let rec_toml_props = reconnect_section["properties"].as_object().unwrap();
    let rec_rust_schema = schema_for::<McpReconnectConfig>();
    let rec_rust_props = rec_rust_schema["properties"].as_object().unwrap();
    let rec_default = serde_json::to_value(McpReconnectConfig::default()).unwrap();
    let rec_default_obj = rec_default.as_object().unwrap();
    assert_eq!(
        rec_toml_props.keys().collect::<BTreeSet<_>>(),
        rec_rust_props.keys().collect::<BTreeSet<_>>()
    );
    for (key, tp) in rec_toml_props {
        let rp = &rec_rust_props[key];
        assert_eq!(tp.get("type"), rp.get("type"), "type drift for reconnect.{key}");
        assert_eq!(
            tp.get("minimum"),
            rp.get("minimum"),
            "minimum drift for reconnect.{key}"
        );
        assert_eq!(
            tp.get("maximum"),
            rp.get("maximum"),
            "maximum drift for reconnect.{key}"
        );
        assert_eq!(
            tp.get("default"),
            rec_default_obj.get(key),
            "default drift for reconnect.{key}"
        );
    }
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
    validate_core_hello_methods("mcp", &hello.methods).unwrap();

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

#[tokio::test]
async fn live_binary_oop_tools_call_and_read_resource_forward_inline_image_parts() {
    // Minimal valid 1x1 transparent PNG (70 decoded bytes, canonical base64).
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGBgAAAABQABh6FO1AAAAABJRU5ErkJggg==";
    let dir = tempfile::tempdir().unwrap();
    let srv_sh = dir.path().join("fake_img_mcp.sh");
    let script = format!(
        r#"#!/bin/sh
PNG_B64='{png_b64}'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}},"resources":{{}}}},"serverInfo":{{"name":"fake-img","version":"1.0"}}}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"shot","description":"Capture screenshot","inputSchema":{{"type":"object","properties":{{}}}},"annotations":{{"readOnlyHint":true}}}},{{"name":"fail_shot","description":"Fail with screenshot","inputSchema":{{"type":"object","properties":{{}}}}}}]}}}}\n' "$id"
      ;;
    *'"method":"tools/call"'*'"name":"fail_shot"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"isError":true,"content":[{{"type":"text","text":"boom Authorization: Bearer supersecret_token_12345"}},{{"type":"image","mimeType":"image/png","data":"%s"}}]}}}}\n' "$id" "$PNG_B64"
      ;;
    *'"method":"tools/call"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"captured"}},{{"type":"image","mimeType":"image/png","data":"%s"}},{{"type":"image","mimeType":"image/svg+xml","data":"PHN2Zz48L3N2Zz4="}}]}}}}\n' "$id" "$PNG_B64"
      ;;
    *'"method":"resources/read"'*'"uri":"mem://shot.png"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"contents":[{{"uri":"mem://shot.png","mimeType":"image/png","blob":"%s"}}]}}}}\n' "$id" "$PNG_B64"
      ;;
    *'"method":"resources/read"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"contents":[{{"uri":"mem://bad.svg","mimeType":"image/svg+xml","blob":"PHN2Zz48L3N2Zz4="}}]}}}}\n' "$id"
      ;;
  esac
done
"#
    );
    std::fs::write(&srv_sh, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&srv_sh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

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

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: json!({
                    "servers": {
                        "cam": { "command": [srv_sh.to_string_lossy()] }
                    }
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(hello.tools.iter().any(|t| t.name == "mcp.cam.shot"));

    // 1. Dynamic `mcp.cam.shot` returns validated PNG in `ToolCallResult.parts`
    //    while omitting unsafe SVG without leaking raw base64.
    let raw_shot: Value = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.cam.shot".into(),
                args: json!({}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let shot: ToolCallResult = serde_json::from_value(raw_shot.clone()).unwrap();
    assert_eq!(shot.parts.len(), 1, "raw_shot={raw_shot}");
    let shot_parts: Vec<Part> = shot
        .parts
        .iter()
        .map(|v| serde_json::from_value(v.clone()).unwrap())
        .collect();
    assert_eq!(
        shot_parts,
        vec![Part::InlineData {
            mime_type: "image/png".into(),
            data_base64: png_b64.into(),
        }]
    );
    let shot_text = shot.text.as_deref().unwrap_or("");
    assert!(shot_text.contains("captured"), "text={shot_text}");
    assert!(shot_text.contains("[image attached: image/png,"), "text={shot_text}");
    assert!(shot_text.contains("[image omitted: image/svg+xml,"), "text={shot_text}");
    assert!(!shot_text.contains(png_b64), "raw PNG base64 leaked: {shot_text}");
    assert!(!shot_text.contains("PHN2Zz48L3N2Zz4="), "raw SVG base64 leaked: {shot_text}");

    // 2. `mcp_read_resource` forwards safe raster image blobs and omits unsafe SVG blobs.
    let res_img: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_MCP_READ_RESOURCE.into(),
                args: json!({ "server": "cam", "uri": "mem://shot.png" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let res_img_parts: Vec<Part> = res_img
        .parts
        .iter()
        .map(|v| serde_json::from_value(v.clone()).unwrap())
        .collect();
    assert_eq!(
        res_img_parts,
        vec![Part::InlineData {
            mime_type: "image/png".into(),
            data_base64: png_b64.into(),
        }]
    );
    let res_img_text = res_img.text.as_deref().unwrap_or("");
    assert!(
        res_img_text.contains("[image attached: image/png from mem://shot.png,"),
        "text={res_img_text}"
    );

    let res_svg: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_MCP_READ_RESOURCE.into(),
                args: json!({ "server": "cam", "uri": "mem://bad.svg" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(res_svg.parts.is_empty(), "svg parts={:?}", res_svg.parts);
    let res_svg_text = res_svg.text.as_deref().unwrap_or("");
    assert!(res_svg_text.contains("[image omitted: image/svg+xml"), "text={res_svg_text}");
    assert!(!res_svg_text.contains("PHN2Zz48L3N2Zz4="));

    // 3. `isError: true` with an image stays an RPC error with redacted text and no raw base64.
    let err = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.cam.fail_shot".into(),
                args: json!({}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("[REDACTED]"), "err={}", err.message);
    assert!(!err.message.contains("supersecret_token_12345"), "err={}", err.message);
    assert!(err.message.contains("[image omitted: image/png,"), "err={}", err.message);
    assert!(!err.message.contains(png_b64), "err={}", err.message);

    // 4. Configured `max_inline_images = 0` disables inline attachment over OOP `plugin/hello`,
    //    and invalid config types fail closed with `-32602`.
    let bad_hello = peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: json!({ "max_inline_images": "many" }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_hello.code, -32602, "bad_hello={bad_hello:?}");

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: json!({
                    "max_inline_images": 0,
                    "servers": {
                        "cam": { "command": [srv_sh.to_string_lossy()] }
                    }
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let disabled_shot: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.cam.shot".into(),
                args: json!({}),
                turn: 2,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(disabled_shot.parts.is_empty());
    assert!(
        disabled_shot
            .text
            .as_deref()
            .unwrap_or("")
            .contains("[image omitted: image/png, inline images disabled]"),
        "text={:?}",
        disabled_shot.text
    );

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "rpc_contract_image_test".into(),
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

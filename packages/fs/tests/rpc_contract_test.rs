//! Typed `MethodSpec` contract, `plugin.toml` schema sync, and live `:impromptu-fs` NDJSON
//! parity tests (`kn-020037` / `PluginBuilder` convention).

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_core_hello_methods,
    validate_hello_surface_methods,
    PluginPolicyConfig,
};
use impromptu_core::rpc::{schema_for, MethodSpec, RPC_METHODS_METHOD};
use impromptu_core::tool::DoorClass;
use impromptu_fs::contract::{
    self, EditArgs, FsChangeBatch, GlobArgs, GrepArgs, ListWatchesArgs, ListWatchesResult,
    ReadArgs, UnwatchArgs, UnwatchResult, WatchArgs, WatchResult, EVENT_FS_CHANGED, PLUGIN_NAME,
    RPC_VERSION, TABLE_WATCHED_PATHS, TOOL_EDIT_FILE, TOOL_FS_LIST_WATCHES, TOOL_FS_UNWATCH,
    TOOL_FS_WATCH, TOOL_GLOB, TOOL_GREP, TOOL_READ_FILE,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PLUGIN_TOML: &str = include_str!("../plugin.toml");

fn resolve_fs_bin_path() -> PathBuf {
    impromptu_fs::find_fs_bin()
        .or_else(|| option_env!("CARGO_BIN_EXE_impromptu-fs").map(PathBuf::from))
        .expect("impromptu-fs binary must be discoverable via find_fs_bin or CARGO_BIN_EXE")
}

/// TOML has no `null` literal, so nullable enums (`Option<EditMode>`) omit `null` from `enum = [...]`
/// in `plugin.toml` while JSON `schema_for::<T>()` includes `null`. Normalize only that TOML limit.
fn normalize_toml_schema(mut v: Value) -> Value {
    match &mut v {
        Value::Object(map) => {
            if let Some(Value::Array(arr)) = map.get_mut("enum") {
                arr.retain(|item| !item.is_null());
            }
            for child in map.values_mut() {
                let taken = std::mem::replace(child, Value::Null);
                *child = normalize_toml_schema(taken);
            }
        }
        Value::Array(arr) => {
            for child in arr.iter_mut() {
                let taken = std::mem::replace(child, Value::Null);
                *child = normalize_toml_schema(taken);
            }
        }
        _ => {}
    }
    v
}

#[test]
fn contract_methods_schemas_and_plugin_toml_are_in_sync() {
    let methods = contract::methods();
    assert_eq!(methods, contract::fs_plugin_methods());
    assert!(!methods.is_empty());
    for spec in &methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid plugin MethodSpec '{}': {e}", spec.method));
    }
    validate_core_hello_methods(PLUGIN_NAME, &methods).expect("validate_core_hello_methods");
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &methods)
        .expect("validate_hello_surface_methods");

    let host_methods = contract::fs_host_methods();
    assert_eq!(host_methods.len(), 4);
    for spec in &host_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid host MethodSpec '{}': {e}", spec.method));
    }

    // Parse plugin.toml and check constants + 1:1 tool/schema/door parity.
    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let (spec, _) = parse_plugin_manifest_str(PLUGIN_NAME, Path::new("."), PLUGIN_TOML, Some(&policy))
        .expect("parse packages/fs/plugin.toml");

    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(
        spec.handshake,
        Some(true),
        "packages/fs/plugin.toml must enable handshake = true so FsRuntime receives hello.host.cwd"
    );
    assert!(spec.emit_allow.iter().any(|e| e == EVENT_FS_CHANGED));
    assert!(!spec.emit_allow.iter().any(|e| e == "*"));
    assert!(spec.tables.iter().any(|t| t.name == TABLE_WATCHED_PATHS));

    let expected_tools: [(&str, DoorClass, Value); 7] = [
        (TOOL_READ_FILE, DoorClass::Read, schema_for::<ReadArgs>()),
        (TOOL_EDIT_FILE, DoorClass::TwoWay, schema_for::<EditArgs>()),
        (TOOL_GLOB, DoorClass::Read, schema_for::<GlobArgs>()),
        (TOOL_GREP, DoorClass::Read, schema_for::<GrepArgs>()),
        (TOOL_FS_WATCH, DoorClass::TwoWay, schema_for::<WatchArgs>()),
        (TOOL_FS_UNWATCH, DoorClass::TwoWay, schema_for::<UnwatchArgs>()),
        (TOOL_FS_LIST_WATCHES, DoorClass::Read, schema_for::<ListWatchesArgs>()),
    ];
    assert_eq!(spec.tools.len(), expected_tools.len());
    for (name, door, expected_schema) in &expected_tools {
        let m = spec
            .tools
            .iter()
            .find(|t| t.name == *name)
            .unwrap_or_else(|| panic!("plugin.toml missing tool '{name}'"));
        assert_eq!(m.door.as_deref(), Some(door.as_str()), "door mismatch for '{name}'");
        assert_eq!(
            m.parameters,
            normalize_toml_schema(expected_schema.clone()),
            "plugin.toml parameters drifted from schema_for::<*Args>() for '{name}'"
        );
    }

    // Verify positive schema bounds (`minLength: 1` and `minimum: 1`).
    let read_schema = schema_for::<ReadArgs>();
    assert_eq!(read_schema["properties"]["file_path"]["minLength"].as_u64(), Some(1));
    assert_eq!(read_schema["properties"]["offset"]["minimum"].as_u64(), Some(1));
    assert_eq!(read_schema["properties"]["limit"]["minimum"].as_u64(), Some(1));
    assert_eq!(schema_for::<EditArgs>()["properties"]["file_path"]["minLength"].as_u64(), Some(1));
    assert_eq!(schema_for::<GlobArgs>()["properties"]["pattern"]["minLength"].as_u64(), Some(1));
    assert_eq!(schema_for::<GlobArgs>()["properties"]["limit"]["minimum"].as_u64(), Some(1));
    assert_eq!(schema_for::<GrepArgs>()["properties"]["pattern"]["minLength"].as_u64(), Some(1));
    assert_eq!(schema_for::<GrepArgs>()["properties"]["limit"]["minimum"].as_u64(), Some(1));
    assert_eq!(schema_for::<WatchArgs>()["properties"]["path"]["minLength"].as_u64(), Some(1));

    // Verify result & event JsonSchema structs produce valid object schemas.
    for (label, s) in [
        ("WatchResult", schema_for::<WatchResult>()),
        ("UnwatchResult", schema_for::<UnwatchResult>()),
        ("ListWatchesResult", schema_for::<ListWatchesResult>()),
        ("FsChangeBatch", schema_for::<FsChangeBatch>()),
    ] {
        assert_eq!(s.get("type").and_then(Value::as_str), Some("object"), "{label}: {s}");
    }
}

#[tokio::test]
async fn live_impromptu_fs_hello_rpc_methods_tools_list_and_null_args_parity() {
    let bin = resolve_fs_bin_path();
    assert!(bin.exists(), "missing impromptu-fs binary at {}", bin.display());
    let ws = tempfile::tempdir().unwrap();

    let mut child = tokio::process::Command::new(&bin)
        .current_dir(ws.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn impromptu-fs");

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    async fn call(
        stdin: &mut tokio::process::ChildStdin,
        reader: &mut BufReader<tokio::process::ChildStdout>,
        req: Value,
    ) -> Value {
        stdin.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.unwrap();
        assert!(n > 0, "unexpected EOF from impromptu-fs");
        serde_json::from_str(line.trim()).unwrap()
    }

    // 1. plugin/hello -> HelloReply.methods matches contract::methods() 1:1.
    let hello = call(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "plugin/hello",
            "params": {
                "rpc_version": RPC_VERSION,
                "host_version": "0.4.0",
                "granted": ["tools", "events.emit"],
                "host": { "cwd": ws.path() }
            }
        }),
    )
    .await;
    let hello_methods: Vec<MethodSpec> =
        serde_json::from_value(hello["result"]["methods"].clone()).expect("HelloReply.methods");
    let expected = contract::methods();
    assert_eq!(hello_methods, expected, "live HelloReply.methods drifted from contract::methods()");
    validate_core_hello_methods(PLUGIN_NAME, &hello_methods)
        .expect("live validate_core_hello_methods");
    validate_hello_surface_methods(PLUGIN_NAME, true, false, false, false, &hello_methods)
        .expect("live validate_hello_surface_methods");

    // 2. rpc/methods -> live introspection matches contract::methods() 1:1.
    let introspect = call(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 2, "method": RPC_METHODS_METHOD, "params": null }),
    )
    .await;
    let rpc_methods: Vec<MethodSpec> =
        serde_json::from_value(introspect["result"].clone()).expect("rpc/methods result");
    assert_eq!(rpc_methods, expected, "live rpc/methods drifted from contract::methods()");

    // 3. tools/list -> all 7 tools match schema_for::<*Args>() & door classes 1:1.
    let list_resp = call(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {} }),
    )
    .await;
    let served = list_resp["result"]["tools"].as_array().expect("tools array");
    assert_eq!(served.len(), 7);
    for (name, door, expected_schema) in [
        (TOOL_READ_FILE, DoorClass::Read, schema_for::<ReadArgs>()),
        (TOOL_EDIT_FILE, DoorClass::TwoWay, schema_for::<EditArgs>()),
        (TOOL_GLOB, DoorClass::Read, schema_for::<GlobArgs>()),
        (TOOL_GREP, DoorClass::Read, schema_for::<GrepArgs>()),
        (TOOL_FS_WATCH, DoorClass::TwoWay, schema_for::<WatchArgs>()),
        (TOOL_FS_UNWATCH, DoorClass::TwoWay, schema_for::<UnwatchArgs>()),
        (TOOL_FS_LIST_WATCHES, DoorClass::Read, schema_for::<ListWatchesArgs>()),
    ] {
        let entry = served
            .iter()
            .find(|t| t["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("tools/list missing '{name}'"));
        assert_eq!(entry["door"].as_str(), Some(door.as_str()));
        assert_eq!(entry["parameters"], expected_schema, "tools/list schema drift for '{name}'");
    }

    // 4. Omitting args / passing args: null succeeds on fs_list_watches, and fs_unwatch returns
    //    its clean domain error (not a serde invalid-type: null error).
    let list_omitted = call(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": TOOL_FS_LIST_WATCHES } }),
    )
    .await;
    assert!(list_omitted.get("result").is_some(), "fs_list_watches omitted args failed: {list_omitted}");

    let list_null = call(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": TOOL_FS_LIST_WATCHES, "args": null } }),
    )
    .await;
    assert!(list_null.get("result").is_some(), "fs_list_watches null args failed: {list_null}");

    let unwatch_null = call(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": TOOL_FS_UNWATCH, "args": null } }),
    )
    .await;
    let unwatch_err = unwatch_null["error"]["message"].as_str().unwrap_or("");
    assert!(
        unwatch_err.contains("requires either 'path' or 'watch_id'"),
        "expected clean domain error for fs_unwatch null args, got: {unwatch_null}"
    );

    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
}

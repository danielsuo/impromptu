//! Manifest-vs-builder schema parity and live JSON-RPC stdio contract tests for
//! `impromptu-github` (`github` plugin).

use impromptu_core::plugin::{
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
    PluginPolicyConfig, parse_plugin_manifest_str, validate_hello_surface_methods,
};
use impromptu_core::rpc::{MethodSpec, RPC_METHODS_METHOD, RpcPeer, RpcRegistry};
use impromptu_github::{
    GITHUB_PLUGIN_TOML, GithubCommitLookupReq, GithubIssueCommentReq, GithubIssueCreateReq,
    GithubIssueGetReq, GithubIssueListReq, GithubIssueUpdateReq, GithubRepoPreviewReq,
    METHOD_GITHUB_COMMIT_LOOKUP, METHOD_GITHUB_ISSUE_COMMENT, METHOD_GITHUB_ISSUE_CREATE,
    METHOD_GITHUB_ISSUE_GET, METHOD_GITHUB_ISSUE_LIST, METHOD_GITHUB_ISSUE_UPDATE,
    METHOD_GITHUB_REPO_PREVIEW, METHOD_GITHUB_SYNC, PLUGIN_NAME, RPC_VERSION, find_github_bin,
    github_host_methods, github_plugin_methods, methods, plugin_builder, run_plugin_io_with_env,
};
use impromptu_turn::plugin::validate_hello_methods;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn method_specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn sorted_object_keys(schema: &Value, pointer: &str) -> Vec<String> {
    let mut keys: Vec<String> = schema
        .pointer(pointer)
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn sorted_string_array(schema: &Value, pointer: &str) -> Vec<String> {
    let mut items: Vec<String> = schema
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    items.sort();
    items
}

#[test]
fn plugin_toml_matches_builder_tools_and_schemas() {
    let plugin_methods = github_plugin_methods();
    assert!(github_host_methods().is_empty());
    for spec in &methods() {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, false, false, false, &plugin_methods)
        .unwrap();

    let builder = plugin_builder();
    let builder_methods = builder.method_specs().unwrap();
    assert_eq!(
        method_specs_by_name(builder_methods),
        method_specs_by_name(plugin_methods.clone())
    );

    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        GITHUB_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse plugins/github/plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.default_enabled, Some(false));
    assert!(spec.groups.is_empty());

    let manifest_tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    let builder_decls = builder.tool_decls();
    let builder_tools: Vec<String> = builder_decls.iter().map(|t| t.name.clone()).collect();
    assert_eq!(manifest_tools, builder_tools);

    for (mt, bt) in spec.tools.iter().zip(builder_decls.iter()) {
        assert_eq!(mt.door, bt.door, "door mismatch for {}", mt.name);
        assert_eq!(
            sorted_object_keys(&mt.parameters, "/properties"),
            sorted_object_keys(&bt.parameters, "/properties"),
            "parameter keys mismatch for {}",
            mt.name
        );
        assert_eq!(
            sorted_string_array(&mt.parameters, "/required"),
            sorted_string_array(&bt.parameters, "/required"),
            "required keys mismatch for {}",
            mt.name
        );
    }

    let req_schemas = [
        serde_json::to_value(schemars::schema_for!(GithubIssueListReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueGetReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueCreateReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueCommentReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueUpdateReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubCommitLookupReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubRepoPreviewReq)).unwrap(),
    ];
    for (mt, rs) in spec.tools.iter().zip(req_schemas.iter()) {
        assert_eq!(
            sorted_object_keys(&mt.parameters, "/properties"),
            sorted_object_keys(rs, "/properties"),
            "manifest tool '{}' drifted from Rust request struct",
            mt.name
        );
    }

    // Also verify all custom RPC method names are registered.
    let by_name = method_specs_by_name(plugin_methods);
    for m in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        METHOD_GITHUB_ISSUE_LIST,
        METHOD_GITHUB_ISSUE_GET,
        METHOD_GITHUB_ISSUE_CREATE,
        METHOD_GITHUB_ISSUE_COMMENT,
        METHOD_GITHUB_ISSUE_UPDATE,
        METHOD_GITHUB_COMMIT_LOOKUP,
        METHOD_GITHUB_REPO_PREVIEW,
        METHOD_GITHUB_SYNC,
    ] {
        assert!(by_name.contains_key(m), "missing RPC method {m}");
    }
    let _ = find_github_bin();
}

#[tokio::test]
async fn duplex_rpc_hello_tools_list_and_shutdown() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, cli_w) = tokio::io::split(client_io);

    let env = BTreeMap::new();
    let srv_task = tokio::spawn(async move { run_plugin_io_with_env(srv_r, srv_w, &env).await });

    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(cli_r),
        cli_w,
        RpcRegistry::default(),
    );
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "agent_id": "worker1",
                "rpc_version": RPC_VERSION,
                "capabilities": ["tools", "events.emit"],
                "config": {
                    "enabled": true,
                    "repos": []
                }
            }),
            None,
            None,
        )
        .await
        .expect("plugin/hello");
    assert_eq!(hello["name"], PLUGIN_NAME);
    assert_eq!(hello["has_background_source"], json!(false));

    let tools_resp: Value = peer
        .call(METHOD_TOOLS_LIST, json!({}), None, None)
        .await
        .expect("tools/list");
    let names: Vec<&str> = tools_resp["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "github_issue_list",
            "github_issue_get",
            "github_issue_create",
            "github_issue_comment",
            "github_issue_update",
            "github_commit_lookup",
            "github_repo_preview",
        ]
    );

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .expect("plugin/shutdown");
    peer.close();
    srv_task.await.unwrap().expect("server exit clean");
}

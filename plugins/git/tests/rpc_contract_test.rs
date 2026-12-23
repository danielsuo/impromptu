//! Manifest, config-schema parity, in-process `Func`, duplex, and standalone
//! `impromptu-git` OOP JSON-RPC contract tests.

mod common;

use common::{test_git, write_file};
use impromptu_core::config::parse_toml_str;
use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_hello_surface_methods, ConfigReloadResult,
    PluginPolicyConfig, METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_core::{Context, Event, Input};
use impromptu_git::{
    git_host_methods, git_plugin_methods, methods, plugin_builder, resolve_git_config,
    run_plugin_io_with_env, ConfigResolveInput, GitConfig, SnapshotConfig, GIT_PLUGIN_TOML,
    GROUP_GIT, METHOD_DIFF_PROVIDER_BLAME, METHOD_DIFF_PROVIDER_BLOB, METHOD_DIFF_PROVIDER_CONTEXT,
    METHOD_DIFF_PROVIDER_DESCRIBE, METHOD_DIFF_PROVIDER_FILE_DIFF, METHOD_DIFF_PROVIDER_INTERDIFF,
    METHOD_DIFF_PROVIDER_RESOLVE, METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE,
    METHOD_GIT_FORMAT_PATCH_EXPORT, METHOD_GIT_FORMAT_PATCH_PARSE, PLUGIN_NAME, RPC_VERSION,
};
use impromptu_turn::plugin::validate_hello_methods;
use impromptu_turn::{DoorClass, FuncToolExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::process::Stdio;

fn runfile_path(rel: &str) -> Option<std::path::PathBuf> {
    let srcdir = std::path::PathBuf::from(std::env::var_os("TEST_SRCDIR")?);
    if let Some(ws) = std::env::var_os("TEST_WORKSPACE") {
        let p = srcdir.join(ws).join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    let direct = srcdir.join(rel);
    direct.is_file().then_some(direct)
}

fn find_oop_bin() -> std::path::PathBuf {
    if let Some(bin) = option_env!("CARGO_BIN_EXE_impromptu-git") {
        let p = std::path::PathBuf::from(bin);
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
    }
    if let Some(rel) = option_env!("IMP_GIT_BIN_REL") {
        if let Some(p) = runfile_path(rel) {
            return p.canonicalize().unwrap_or(p);
        }
    }
    panic!("cannot locate compiled impromptu-git binary");
}

fn specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

#[test]
fn git_plugin_manifest_methods_and_config_schema_parity() {
    let plugin_methods = git_plugin_methods();
    assert!(git_host_methods().is_empty());
    for spec in &methods() {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, false, false, false, false, &plugin_methods)
        .unwrap();

    let builder = plugin_builder();
    assert!(builder.tool_decls().is_empty());
    assert_eq!(
        specs_by_name(builder.method_specs().unwrap()),
        specs_by_name(plugin_methods.clone())
    );

    let by_name = specs_by_name(plugin_methods);
    for m in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        RPC_METHODS_METHOD,
        METHOD_DIFF_PROVIDER_DESCRIBE,
        METHOD_DIFF_PROVIDER_RESOLVE,
        METHOD_DIFF_PROVIDER_INTERDIFF,
        METHOD_DIFF_PROVIDER_FILE_DIFF,
        METHOD_DIFF_PROVIDER_CONTEXT,
        METHOD_DIFF_PROVIDER_BLAME,
        METHOD_DIFF_PROVIDER_BLOB,
        METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE,
        METHOD_GIT_FORMAT_PATCH_EXPORT,
        METHOD_GIT_FORMAT_PATCH_PARSE,
    ] {
        assert!(by_name.contains_key(m), "missing method {m}");
    }
    for forbidden in ["submit", "merge", "abandon"] {
        assert!(
            !by_name
                .keys()
                .any(|k| k.ends_with(&format!("/{forbidden}"))),
            "forbidden method suffix /{forbidden} present"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        tmp.path(),
        GIT_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse plugins/git/plugin.toml");
    assert_eq!(spec.name, "git");
    assert_eq!(spec.rpc_version, 1);
    assert_eq!(spec.handshake, Some(true));
    assert_eq!(spec.cmd, vec!["impromptu-git"]);
    assert_eq!(spec.contracts.get("diff_provider"), Some(&1));
    assert_eq!(spec.groups.len(), 1);
    assert_eq!(spec.groups[0].name, GROUP_GIT);

    let raw_toml: Value = parse_toml_str(GIT_PLUGIN_TOML).unwrap();
    assert_eq!(raw_toml["distribution"], json!("external-only"));
    let schema = spec.groups[0].config_schema.as_ref().unwrap();
    assert_eq!(schema["x-section"], json!("plugins.git"));
    assert_eq!(schema["additionalProperties"], json!(false));

    // Verify GitConfig and SnapshotConfig defaults match plugin.toml schema.
    let rust_def = serde_json::to_value(GitConfig::default()).unwrap();
    let serde_def: GitConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(serde_def, GitConfig::default());
    let props = schema["properties"].as_object().unwrap();
    for (k, v) in rust_def.as_object().unwrap() {
        if k == "snapshots" {
            continue;
        }
        let prop = props
            .get(k)
            .unwrap_or_else(|| panic!("plugin.toml missing property '{k}'"));
        if !v.is_null() {
            assert_eq!(prop.get("default"), Some(v), "default drift for '{k}'");
        }
    }
    let _ = schemars::schema_for!(GitConfig);

    let snap_sec = &schema["x-sections"][0];
    assert_eq!(snap_sec["x-section"], json!("plugins.git.snapshots"));
    let snap_props = snap_sec["properties"].as_object().unwrap();
    let snap_def = serde_json::to_value(SnapshotConfig::default()).unwrap();
    for (k, v) in snap_def.as_object().unwrap() {
        assert_eq!(
            snap_props[k].get("default"),
            Some(v),
            "default drift for snapshots.{k}"
        );
    }

    // Strict deny_unknown_fields and bound validation.
    assert!(serde_json::from_value::<GitConfig>(json!({ "unknown_key": 1 })).is_err());
    assert!(
        serde_json::from_value::<GitConfig>(json!({ "snapshots": { "bogus": true } })).is_err()
    );
    assert!(resolve_git_config(ConfigResolveInput {
        cfg_path: None,
        host_state_dir: None,
        plugin_config: &json!({ "command_timeout_ms": 10 }),
        group_configs: &BTreeMap::new(),
    })
    .is_err());
}

#[tokio::test]
async fn git_plugin_inproc_funcs_and_duplex_rpc_roundtrip() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);
    tg.commit_file(&repo, "hello.rs", b"pub fn a() {}\n", "init");
    write_file(&repo, "hello.rs", b"pub fn a() {}\npub fn b() {}\n");

    // In-process Plugin install & Func invocation.
    let mut ctx = Context::new();
    let plugin = tg.provider(&repo, tmp.path(), &state);
    ctx.install(&plugin).unwrap();
    let desc_fn = ctx
        .funcs
        .iter()
        .find(|f| f.name == METHOD_DIFF_PROVIDER_DESCRIBE)
        .unwrap();
    assert!(!desc_fn.is_tool());
    assert_eq!(desc_fn.door(), DoorClass::Read);
    let cap_fn = ctx
        .funcs
        .iter()
        .find(|f| f.name == METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE)
        .unwrap();
    assert_eq!(cap_fn.door(), DoorClass::TwoWay);
    let out = desc_fn
        .invoke(
            Input::new(
                METHOD_DIFF_PROVIDER_DESCRIBE,
                Event::new(METHOD_DIFF_PROVIDER_DESCRIBE, json!({})),
                1,
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(out.value["id"], json!("git"));

    // Duplex JSON-RPC via run_plugin_io_with_env.
    let (cli_io, srv_io) = tokio::io::duplex(64 * 1024);
    let (srv_r, srv_w) = tokio::io::split(srv_io);
    let (cli_r, cli_w) = tokio::io::split(cli_io);
    let env = tg.env.clone();
    let srv = tokio::spawn(async move { run_plugin_io_with_env(srv_r, srv_w, &env).await });
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(cli_r),
        cli_w,
        RpcRegistry::default(),
    );

    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "test-agent",
                "host": {
                    "cwd": repo,
                    "state_dir": state,
                },
                "group_configs": {
                    "git": {
                        "enabled": true,
                        "config": {
                            "git_bin": tg.bin_str(),
                            "allowed_roots": [tmp.path()],
                        }
                    }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["name"], json!("git"));
    assert_eq!(hello["has_background_source"], json!(false));
    let advertised: Vec<&str> = hello["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["method"].as_str())
        .collect();
    assert!(advertised.contains(&METHOD_DIFF_PROVIDER_DESCRIBE));
    assert!(advertised.contains(&METHOD_DIFF_PROVIDER_INTERDIFF));

    let desc: Value = peer
        .call(METHOD_DIFF_PROVIDER_DESCRIBE, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(desc["schema_version"], json!(1));
    assert_eq!(desc["schemes"], json!(["git"]));
    assert_eq!(desc["caps"]["rebased_3way"], json!(true));

    let snap: Value = peer
        .call(
            METHOD_DIFF_PROVIDER_RESOLVE,
            json!({ "change_ref": "git:@worktree" }),
            None,
            None,
        )
        .await
        .unwrap();
    let shash = snap["rev"]["snapshot_hash"].as_str().unwrap().to_string();
    assert_eq!(snap["files"][0]["path"], json!("hello.rs"));

    let fd: Value = peer
        .call(
            METHOD_DIFF_PROVIDER_FILE_DIFF,
            json!({
                "change_ref": "git:@worktree",
                "snapshot_hash": shash,
                "path": "hello.rs",
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(fd["hunks"].as_array().unwrap().len(), 1);

    let r1: Value = peer
        .call(
            METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE,
            json!({ "change_ref": "git:@worktree", "label": "s1" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(r1["rev_id"], json!("r1"));

    write_file(
        &repo,
        "hello.rs",
        b"pub fn a() {}\npub fn b() {}\npub fn c() {}\n",
    );
    let r2: Value = peer
        .call(
            METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE,
            json!({ "change_ref": "git:@worktree", "label": "s2" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(r2["rev_id"], json!("r2"));

    let inter: Value = peer
        .call(
            METHOD_DIFF_PROVIDER_INTERDIFF,
            json!({ "change_ref": "git:@worktree", "from_rev": "r1", "to_rev": "r2" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(inter["interdiff"]["kind"], json!("exact"));

    // Disabling via config/reload fails closed on subsequent RPC calls.
    let reload: Value = peer
        .call(
            METHOD_CONFIG_RELOAD,
            json!({ "group_configs": { "git": { "enabled": false } } }),
            None,
            None,
        )
        .await
        .unwrap();
    let reload_parsed: ConfigReloadResult = serde_json::from_value(reload).unwrap();
    assert!(reload_parsed.ok);
    assert!(reload_parsed.active_groups.is_empty());
    let disabled_err = peer
        .call(METHOD_DIFF_PROVIDER_DESCRIBE, json!({}), None, None)
        .await
        .unwrap_err();
    assert_eq!(disabled_err.code, RpcErrorCode::InvalidRequest.code());

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .unwrap();
    peer.close();
    srv.await.unwrap().unwrap();
}

#[tokio::test]
async fn git_plugin_standalone_oop_binary_stdio_rpc() {
    let Some(tg) = test_git() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let state = tmp.path().join("state");
    tg.init_empty(&repo);
    tg.commit_file(&repo, "mod.rs", b"pub const V: u32 = 1;\n", "init");

    let bin = find_oop_bin();
    let mut child = tokio::process::Command::new(&bin)
        .envs(&tg.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-git");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(stdout),
        stdin,
        RpcRegistry::default(),
    );

    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "oop-test",
                "host": { "cwd": repo, "state_dir": state },
                "config": { "git_bin": tg.bin_str(), "allowed_roots": [tmp.path()] }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["name"], json!("git"));

    let snap: Value = peer
        .call(
            METHOD_DIFF_PROVIDER_RESOLVE,
            json!({ "change_ref": "git:@head", "repo_root": repo }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(snap["title"], json!("init"));
    let shash = snap["rev"]["snapshot_hash"].as_str().unwrap();

    let ctx: Value = peer
        .call(
            METHOD_DIFF_PROVIDER_CONTEXT,
            json!({
                "change_ref": "git:@head",
                "snapshot_hash": shash,
                "path": "mod.rs",
                "side": "new",
                "start": 1,
                "end": 1,
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(ctx["lines"][0]["text"], json!("pub const V: u32 = 1;"));

    let bad = peer
        .call(
            METHOD_DIFF_PROVIDER_RESOLVE,
            json!({ "change_ref": "git:--version" }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, RpcErrorCode::InvalidParams.code());

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "test complete" }))
        .await
        .unwrap();
    peer.close();
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("impromptu-git exit timeout")
        .expect("wait impromptu-git");
    assert!(status.success(), "impromptu-git exited {status}");
}

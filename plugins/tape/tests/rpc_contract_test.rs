//! Contract tests for `plugins/tape/` (`MethodSpec` catalog, `plugin.toml` parity,
//! `TapeHelloConfig` fail-closed validation, schema bounds, and live `impromptu-tape` NDJSON checks).

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    HelloParams,
    HelloReply,
    HostContext,
    PluginPolicyConfig,
    ShutdownParams,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_turn::plugin::validate_hello_methods;
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_tape::{
    build_tape_plugin, methods, tape_host_methods, tape_plugin_methods, FrictionDiagnosisInput,
    TapeEnvConfig, TapeHelloConfig, TapeRewindParams, METHOD_TAPE_DIAGNOSE_FRICTION,
    METHOD_TAPE_REWIND, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION, TAPE_CONSUMED_EVENTS,
    TAPE_PLUGIN_TOML,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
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

fn find_tape_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-tape")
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
        let cand = dir.join("impromptu-tape");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&srcdir), "impromptu-tape") {
            return found;
        }
    }
    panic!("could not locate compiled `impromptu-tape` binary");
}

fn by_method(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn assert_specs_eq(label: &str, left: Vec<MethodSpec>, right: Vec<MethodSpec>) {
    let lm = by_method(left);
    let rm = by_method(right);
    let lk: BTreeSet<&String> = lm.keys().collect();
    let rk: BTreeSet<&String> = rm.keys().collect();
    assert_eq!(lk, rk, "{label}: method keys differ");
    for (k, lv) in &lm {
        assert_eq!(Some(lv), rm.get(k), "{label}: MethodSpec differs for `{k}`");
    }
}

fn parse_toml_consumes(toml_src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut in_consumes = false;
    for line in toml_src.lines() {
        let t = line.trim();
        if t.starts_with("consumes = [") {
            in_consumes = true;
            continue;
        }
        if in_consumes {
            if t.starts_with(']') {
                break;
            }
            let item = t.trim_end_matches(',').trim().trim_matches('"');
            if !item.is_empty() {
                out.insert(item.to_string());
            }
        }
    }
    out
}

#[test]
fn tape_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = tape_plugin_methods();
    let host_methods = tape_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(host_methods.is_empty());
    assert_eq!(by_method(all_methods.clone()), by_method(plugin_methods.clone()));
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods("tape", &plugin_methods).unwrap();
    validate_hello_surface_methods("tape", false, true, true, false, &plugin_methods).unwrap();

    // Full MethodSpec equality against `build_tape_plugin(...).method_specs()`.
    let builder_methods = build_tape_plugin(Arc::default(), TapeEnvConfig::default())
        .method_specs()
        .unwrap();
    assert_specs_eq("builder vs contract", builder_methods, plugin_methods.clone());

    // Check `tape/rewind` exposes typed `TapeRewindResult` schema & `steps >= 1` bound.
    let map = by_method(plugin_methods);
    let rewind_spec = &map[METHOD_TAPE_REWIND];
    let rewind_out = rewind_spec.output_schema.as_ref().unwrap();
    let rewind_in = &rewind_spec.input_schema;
    assert!(
        rewind_out["properties"]["rewound_turns"].is_object(),
        "expected typed TapeRewindResult output_schema, got {rewind_out}"
    );
    assert_eq!(rewind_in["properties"]["steps"]["minimum"].as_u64(), Some(1));
    let diag_in = &map[METHOD_TAPE_DIAGNOSE_FRICTION].input_schema;
    assert_eq!(diag_in["properties"]["max_suggestions"]["maximum"].as_u64(), Some(10));
    assert_eq!(diag_in["properties"]["min_confidence"]["maximum"].as_u64(), Some(100));

    // Check `plugin.toml` `consumes`, `[[callbacks]]`, `emit_allow`, and `tools` parity.
    let (manifest, _) = parse_plugin_manifest_str(
        "tape",
        &std::env::temp_dir(),
        TAPE_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert!(manifest.tools.is_empty());
    assert_eq!(
        manifest.emit_allow,
        vec!["trace.idea_proposed".to_string(), "trace.skill_prune_audit".to_string()]
    );
    let expected_consumed: BTreeSet<String> =
        TAPE_CONSUMED_EVENTS.iter().map(|s| (*s).into()).collect();
    let cb_patterns: BTreeSet<String> = manifest
        .callbacks
        .iter()
        .map(|c| c.pattern.clone())
        .collect();
    assert_eq!(parse_toml_consumes(TAPE_PLUGIN_TOML), expected_consumed);
    assert_eq!(cb_patterns, expected_consumed);

    // Check `TapeHelloConfig` defaults Value::Null and rejects invalid config fail-closed.
    assert_eq!(
        TapeHelloConfig::from_plugin_value(&Value::Null).unwrap(),
        TapeHelloConfig::default()
    );
    assert!(TapeHelloConfig::from_plugin_value(&json!({"retenton_days": 7})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"retention_days": 0})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"max_files": 0})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"mode": "invalid"})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"prune": "not-a-bool"})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!("bad-root-type")).is_err());

    // `apply_hello_checked` must be atomic (no host field mutation when `config` fails validation).
    let mut env_cfg = TapeEnvConfig::default();
    assert!(env_cfg
        .apply_hello_checked(&HelloParams {
            rpc_version: RPC_VERSION,
            host: HostContext {
                state_dir: Some(PathBuf::from("/tmp/should-not-persist")),
                principal: Some("attacker".into()),
                ..Default::default()
            },
            config: json!({"retenton_days": 7}),
            ..Default::default()
        })
        .is_err());
    assert_eq!(env_cfg.state_dir, None);
    assert_eq!(env_cfg.principal, None);
    let _ = (
        impromptu_turn::schema_for::<TapeRewindParams>(),
        impromptu_turn::schema_for::<FrictionDiagnosisInput>(),
    );
}

#[tokio::test]
async fn tape_live_binary_ndjson_hello_rpc_methods_and_fail_closed_config() {
    let bin = find_tape_bin();
    let dir = TempDir::new().unwrap();
    let tape_path = dir.path().join("contract.tape.jsonl");

    // 1. Spawn a fresh binary to verify fail-closed `plugin/hello` on out-of-range & unknown keys.
    for bad_cfg in [json!({"retention_days": 0}), json!({"retenton_days": 7})] {
        let mut bad_child = tokio::process::Command::new(&bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn impromptu-tape binary");
        let bad_peer = RpcPeer::spawn(
            BufReader::new(bad_child.stdout.take().unwrap()),
            bad_child.stdin.take().unwrap(),
            RpcRegistry::new(),
        );
        let bad_err = bad_peer
            .call_typed::<_, HelloReply>(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "w-bad".into(),
                    config: bad_cfg,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(bad_err.code, RpcErrorCode::InvalidParams.code());
        bad_peer.close();
        drop(bad_peer);
        let _ = tokio::time::timeout(Duration::from_secs(5), bad_child.wait()).await;
    }

    // 2. Spawn main binary with `config: Value::Null` and verify full contract parity.
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-tape binary");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "w-contract".into(),
                host: HostContext {
                    state_dir: Some(dir.path().to_path_buf()),
                    ..Default::default()
                },
                config: json!({"tape_path": tape_path.to_string_lossy()}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    // `HelloReply.{name, version, rpc_version}` and `events` must match `plugin.toml` parity.
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        TAPE_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert_eq!(hello.name.as_deref(), Some(manifest.name.as_str()));
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), manifest.version.as_deref());
    assert_eq!(hello.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, manifest.rpc_version);
    assert_eq!(hello.rpc_version, RPC_VERSION);
    validate_hello_methods("tape", &hello.methods).unwrap();
    let expected_cb: BTreeMap<String, _> = manifest
        .callbacks
        .iter()
        .map(|c| (c.pattern.clone(), (c.mode, c.state, c.priority, c.non_lossy)))
        .collect();
    let hello_cb: BTreeMap<String, _> = hello
        .events
        .iter()
        .map(|c| (c.pattern.clone(), (c.mode, c.state, c.priority, c.non_lossy)))
        .collect();
    assert_eq!(hello_cb, expected_cb);

    // Full `MethodSpec` equality across `HelloReply.methods`, live `rpc/methods`, and `tape_plugin_methods()`.
    let rpc_methods: Vec<MethodSpec> = peer
        .call_typed(RPC_METHODS_METHOD, &Value::Null, None, None)
        .await
        .unwrap();
    let contract = tape_plugin_methods();
    assert_specs_eq("hello vs contract", hello.methods.clone(), contract.clone());
    assert_specs_eq("rpc/methods vs contract", rpc_methods, contract);

    // Fail-closed `tape/rewind` validation when `steps == 0` or unknown key `step` is passed.
    let rewind_err = peer
        .call_typed::<_, Value>(
            METHOD_TAPE_REWIND,
            &TapeRewindParams {
                tape_path: Some(tape_path.to_string_lossy().into_owned()),
                steps: Some(0),
                node_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(rewind_err.code, RpcErrorCode::InvalidParams.code());

    let typo_err = peer
        .call_typed::<_, Value>(
            METHOD_TAPE_REWIND,
            &json!({"tape_path": tape_path.to_string_lossy(), "step": 1}),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(typo_err.code, RpcErrorCode::InvalidParams.code());

    // Clean `plugin/shutdown` exits 0.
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
    assert!(status.success(), "impromptu-tape exited with {status}");
}

#[tokio::test]
async fn lightbulb_silent_idea_proposal_and_oop_group_disable_matrix() {
    use impromptu_core::{Context, Event, Input, Plugin, StateFn};
    use impromptu_core::plugin::{
        ConfigReloadParams,
        ConfigReloadResult,
        EventParams,
        GroupConfigEntry,
        METHOD_CONFIG_RELOAD,
        METHOD_EVENT_HANDLE,
    };
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_store::{NodeQuery, RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_tape::{
        Lightbulb, EVENT_TRACE_IDEA_PROPOSED, IDEA_STATUS_OPEN, KIND_IDEA, LIGHTBULB_NAME,
        STATE_LIGHTBULB_SIGNALS,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("store.db");
    let store = RpcStoreOpener::default()
        .open(&StoreTarget::Sqlite(store_path.clone()))
        .unwrap();

    // 1. In-process `Lightbulb`: accumulates repeated `tool.done` errors in `lightbulb.signals`,
    //    silently commits an open `idea` Node + emits `trace.idea_proposed` on `turn.done`,
    //    NEVER mutates `messages`, and is side-effect-free on `dry_run`.
    let lb = Lightbulb::default()
        .with_store(store.clone())
        .with_scope("impromptu");
    assert_eq!(Plugin::name(&lb), LIGHTBULB_NAME);
    let mut ctx = Context::new();
    lb.register(&mut ctx).unwrap();
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == "lightbulb.policy")
        .expect("lightbulb.policy registered")
        .clone();
    assert_eq!(func.meta["scope"], json!("agent"));
    assert_eq!(func.meta["requires"], json!(["turn"]));
    assert_eq!(func.meta["emits"], json!([EVENT_TRACE_IDEA_PROPOSED]));
    assert_eq!(func.meta["state_keys"]["reads"], json!([STATE_LIGHTBULB_SIGNALS]));
    assert_eq!(func.meta["state_keys"]["writes"], json!([STATE_LIGHTBULB_SIGNALS]));

    let kv: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let make_sf = || -> StateFn {
        let kv = kv.clone();
        Arc::new(move |k: String| {
            let v = kv.lock().unwrap().get(&k).cloned();
            Box::pin(async move { Ok(v) })
        })
    };
    let apply = |out: &impromptu_core::Output| {
        assert!(out.value.is_null(), "Lightbulb must never inject prompt/message values");
        for (k, v) in &out.state_patch {
            match v {
                Some(val) => {
                    kv.lock().unwrap().insert(k.clone(), val.clone());
                }
                None => {
                    kv.lock().unwrap().remove(k);
                }
            }
        }
    };

    let mk_in = |event: Event| Input {
        event,
        ..Default::default()
    };

    for _ in 0..2 {
        let out = func
            .invoke(
                mk_in(Event::new(
                    "tool.done",
                    json!({"name": "bash", "ok": false, "error": "permission denied: /etc/hosts"}),
                )),
                Some(make_sf()),
            )
            .await
            .unwrap();
        apply(&out);
    }

    // Dry-run emits proposal metadata without committing to Store.
    let dry_ev = Event::new("turn.done", json!({"turn": 1, "status": "ok"}))
        .with_meta(json!({"dry_run": true}));
    let dry_out = func.invoke(mk_in(dry_ev), Some(make_sf())).await.unwrap();
    assert_eq!(dry_out.emit.len(), 1);
    assert_eq!(dry_out.emit[0].kind, EVENT_TRACE_IDEA_PROPOSED);
    assert_eq!(dry_out.emit[0].payload["committed"], json!(false));
    assert!(store
        .node_query(NodeQuery {
            tags: vec![KIND_IDEA.into()],
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // Live turn.done silently commits the `idea` Node (`status:open`, `scope:impromptu`).
    let live_out = func
        .invoke(
            mk_in(Event::new("turn.done", json!({"turn": 1, "status": "ok"}))),
            Some(make_sf()),
        )
        .await
        .unwrap();
    apply(&live_out);
    assert_eq!(live_out.emit.len(), 1);
    assert_eq!(live_out.emit[0].kind, EVENT_TRACE_IDEA_PROPOSED);
    assert_eq!(live_out.emit[0].payload["committed"], json!(true));
    let ideas = store
        .node_query(NodeQuery {
            tags: vec![KIND_IDEA.into(), IDEA_STATUS_OPEN.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ideas.len(), 1);
    assert!(ideas[0].has_tag("scope:impromptu"));

    // Subsequent turn with same bucket does NOT re-propose or duplicate.
    let repeat_out = func
        .invoke(
            mk_in(Event::new("turn.done", json!({"turn": 2, "status": "ok"}))),
            Some(make_sf()),
        )
        .await
        .unwrap();
    assert!(repeat_out.emit.is_empty());

    // 2. OOP `impromptu-tape`: disabling `lightbulb` keeps `Tape` recording intact with zero
    //    `idea` proposals, and live `config/reload` enables `lightbulb` without respawn.
    let store2_path = tmp.path().join("store2.db");
    let store2 = RpcStoreOpener::default()
        .open(&StoreTarget::Sqlite(store2_path.clone()))
        .unwrap();
    let tape2_path = tmp.path().join("oop.tape.jsonl");
    let bin = find_tape_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-tape binary");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let mut hello = HelloParams {
        rpc_version: RPC_VERSION,
        agent_id: "worker-lb".into(),
        config: json!({"tape_path": tape2_path.to_string_lossy() }),
        group_configs: BTreeMap::from([
            (
                "tape".into(),
                GroupConfigEntry {
                    enabled: true,
                    config: json!({}),
                },
            ),
            (
                LIGHTBULB_NAME.into(),
                GroupConfigEntry {
                    enabled: false,
                    config: json!({}),
                },
            ),
        ]),
        host: Default::default(),
        ..Default::default()
    };
    hello.host.store_target = Some(store2_path.to_string_lossy().into_owned());
    let hreply: HelloReply = peer
        .call_typed(METHOD_PLUGIN_HELLO, &hello, None, None)
        .await
        .unwrap();
    assert!(!hreply.events.iter().any(|e| e.pattern == "turn.error"));

    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 42, "base_tools": []}),
                state: None,
                state_meta: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    for _ in 0..2 {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 1,
                    payload: json!({"name": "bash", "ok": false, "error": "command not found: rg"}),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    let td_disabled: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 1,
                payload: json!({"turn": 1, "status": "ok"}),
                state: None,
                state_meta: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(td_disabled.emit.is_empty());
    assert!(td_disabled.state_patch.is_empty());
    assert!(tape2_path.is_file(), "Tape capability must keep recording when lightbulb is off");
    assert!(store2
        .node_query(NodeQuery {
            tags: vec![KIND_IDEA.into()],
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // Live `config/reload` enables `lightbulb` in-place -> commits idea Node on next friction turn!
    let reload_res: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: BTreeMap::from([(
                    LIGHTBULB_NAME.into(),
                    GroupConfigEntry {
                        enabled: true,
                        config: json!({"min_occurrences": 2}),
                    },
                )]),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(reload_res.ok);
    for _ in 0..2 {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 2,
                    payload: json!({"name": "bash", "ok": false, "error": "command not found: fd"}),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    let td_enabled: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 2,
                payload: json!({"turn": 2, "status": "ok"}),
                state: None,
                state_meta: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(td_enabled.emit.len(), 1);
    assert_eq!(td_enabled.emit[0].kind, EVENT_TRACE_IDEA_PROPOSED);
    assert!(td_enabled.patch.is_none(), "Lightbulb must never patch messages");
    assert!(td_enabled.state_patch.contains_key(STATE_LIGHTBULB_SIGNALS));
    assert_eq!(
        store2
            .node_query(NodeQuery {
                tags: vec![KIND_IDEA.into(), IDEA_STATUS_OPEN.into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "lightbulb_test".into(),
            })
            .unwrap(),
        )
        .await;
    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

#[tokio::test]
async fn r1_p1_lightbulb_commits_as_authenticated_principal_on_armed_store_without_clobber() {
    use impromptu_store::{
        mint_principal_token_for_socket, Caller, NodePutReq, RpcStoreBackend, SharedStoreServer,
        Store, StoreOpenParams,
    };
    use impromptu_tape::{Lightbulb, LightbulbSignals, IDEA_STATUS_DISMISSED, KIND_IDEA};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("armed_lb.db");
    let sock = impromptu_store::resolve_shared_store_socket_path(&db_path);
    let sock_s = sock.clone();
    let srv = tokio::task::spawn_blocking(move || SharedStoreServer::spawn(None, None, &sock_s))
        .await
        .unwrap()
        .expect("spawn real armed OOP impromptu-store daemon");
    let worker_tok = mint_principal_token_for_socket(Some(&sock), None, "agent:worker7")
        .expect("mint principal-scoped agent:worker7 HMAC token");

    let sock_c = sock.clone();
    let target_s = db_path.to_string_lossy().into_owned();
    let store = tokio::task::spawn_blocking(move || {
        let be = RpcStoreBackend::connect_unix_with_token(
            &sock_c,
            Some(worker_tok),
            StoreOpenParams { target: target_s, ..Default::default() },
        )?;
        Ok::<Store, String>(Store::from_backend(std::sync::Arc::new(be)))
    })
    .await
    .unwrap()
    .expect("open principal-scoped armed store");

    let mut lb = Lightbulb::default()
        .with_store(store.clone())
        .with_principal("agent:worker7");
    lb.min_occurrences = 2;

    let mut sig = LightbulbSignals::default();
    for _ in 0..2 {
        let r = lb
            .evaluate_event(
                "tool.done",
                1,
                &json!({"name": "run_shell_command", "error": "permission denied: /etc/shadow"}),
                sig,
                false,
                Some("worker7"),
            )
            .await;
        sig = r.signals;
    }
    let done = lb
        .evaluate_event("turn.done", 1, &json!({}), sig, false, Some("worker7"))
        .await;
    assert_eq!(done.emit.len(), 1, "expected 1 trace.idea_proposed");
    assert_eq!(
        done.emit[0].payload["committed"],
        json!(true),
        "Lightbulb MUST commit cleanly as agent:worker7 on armed OOP store: {:?}",
        done.emit[0].payload
    );
    let idea_id = done.emit[0].payload["idea_id"].as_str().unwrap().to_string();

    let st_read = store.clone();
    let id_c = idea_id.clone();
    let node = tokio::task::spawn_blocking(move || st_read.node_get(&id_c))
        .await
        .unwrap()
        .unwrap()
        .expect("idea node persisted");
    assert_eq!(node.owner, "agent:worker7");

    // Dismiss the idea, then replay fresh friction producing the same `idea_id`:
    // `Precondition::NodeVersion { expected: 0 }` MUST prevent clobbering `status:dismissed`.
    let st_dis = store.clone();
    let id_d = idea_id.clone();
    let mut dis_body = node.body.clone();
    dis_body["status"] = json!("dismissed");
    tokio::task::spawn_blocking(move || {
        st_dis.node_put(
            &Caller::new("agent:worker7"),
            NodePutReq {
                id: Some(id_d),
                tags: vec![KIND_IDEA.into(), IDEA_STATUS_DISMISSED.into()],
                body: dis_body,
                expected_version: Some(node.version),
            },
        )
    })
    .await
    .unwrap()
    .expect("dismiss idea");

    let mut sig2 = LightbulbSignals::default();
    for _ in 0..2 {
        let r = lb
            .evaluate_event(
                "tool.done",
                2,
                &json!({"name": "run_shell_command", "error": "permission denied: /etc/shadow"}),
                sig2,
                false,
                Some("worker7"),
            )
            .await;
        sig2 = r.signals;
    }
    let done2 = lb
        .evaluate_event("turn.done", 2, &json!({}), sig2, false, Some("worker7"))
        .await;
    assert_eq!(done2.emit[0].payload["committed"], json!(false));

    let st_chk = store.clone();
    let id_chk = idea_id.clone();
    let after = tokio::task::spawn_blocking(move || st_chk.node_get(&id_chk))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        after.tags.iter().any(|t| t == IDEA_STATUS_DISMISSED),
        "dismissed idea must never be overwritten, got tags {:?}",
        after.tags
    );

    drop(store);
    drop(srv);
}

#[tokio::test]
async fn skill_prune_audit_enqueues_deduplicated_spare_quota_task_and_serves_rpcs() {
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_tape::{
        SkillPruneAudit, SkillPruneAuditInput, SkillPruneAuditReport, SkillPruneAuditState,
        SkillTelemetryInput, SkillTelemetryReport, EVENT_TRACE_SPARE_QUOTA_DISPATCH,
        METHOD_TAPE_SKILL_PRUNE_AUDIT, METHOD_TAPE_SKILL_TELEMETRY,
    };

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("skills/unused")).unwrap();
    std::fs::write(
        repo.join("skills/unused/SKILL.md"),
        "---\nname: unused\ndescription: Unused skill.\n---\nBody\n",
    )
    .unwrap();
    let store = RpcStoreOpener::default()
        .open(&StoreTarget::Sqlite(tmp.path().join("audit_store.db")))
        .unwrap();
    let mut policy = SkillPruneAudit::default()
        .with_store(store.clone())
        .with_principal("agent:auditor");
    policy.min_sessions = 0;
    policy.repo_root = fixture_str(&repo);
    policy.enqueue_backlog_task = true;

    let first = policy
        .evaluate_event(
            EVENT_TRACE_SPARE_QUOTA_DISPATCH,
            &json!({"force": true}),
            SkillPruneAuditState::default(),
            false,
            5_000_000,
        )
        .await;
    let tid = first.report.unwrap().enqueued_task_id.expect("enqueued spare-quota task");
    let created = store.node_get(&tid).unwrap().expect("task node stored");
    for tag in ["task", "status:todo", "priority:3", "spare-quota", "backlog", "skill-hygiene"] {
        assert!(created.tags.iter().any(|t| t == tag), "missing tag {tag} in {:?}", created.tags);
    }
    // Second identical audit is CAS-deduplicated (does not overwrite or re-enqueue).
    let second = policy
        .evaluate_event(
            EVENT_TRACE_SPARE_QUOTA_DISPATCH,
            &json!({"force": true}),
            first.state,
            false,
            6_000_000,
        )
        .await;
    assert!(second.report.unwrap().enqueued_task_id.is_none());

    // Live OOP RPC round-trip for `tape/skill_telemetry` and `tape/skill_prune_audit`.
    let bin = find_tape_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-tape binary");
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
                agent_id: "audit-cli".into(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let tel: SkillTelemetryReport = peer
        .call_typed(
            METHOD_TAPE_SKILL_TELEMETRY,
            &SkillTelemetryInput { repo_root: fixture_str(&repo), ..Default::default() },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(tel.zero_read_skills, vec!["unused"]);
    let audit: SkillPruneAuditReport = peer
        .call_typed(
            METHOD_TAPE_SKILL_PRUNE_AUDIT,
            &SkillPruneAuditInput {
                telemetry: SkillTelemetryInput { repo_root: fixture_str(&repo), ..Default::default() },
                force: true,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(audit.candidates.len(), 1);
    assert_eq!(audit.candidates[0].skill_name, "unused");
    let bad_pct: Result<SkillPruneAuditReport, _> = peer
        .call_typed(
            METHOD_TAPE_SKILL_PRUNE_AUDIT,
            &SkillPruneAuditInput { low_read_through_pct: Some(150), ..Default::default() },
            None,
            None,
        )
        .await;
    assert_eq!(bad_pct.unwrap_err().code, RpcErrorCode::InvalidParams.code());
    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "skill_audit_test".into() }).unwrap(),
        )
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

fn fixture_str(p: &std::path::Path) -> Option<String> {
    Some(p.to_string_lossy().into_owned())
}

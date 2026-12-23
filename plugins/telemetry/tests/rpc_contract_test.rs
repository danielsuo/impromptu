//! Live NDJSON binary & `MethodSpec` contract parity tests for `plugins/telemetry/`.

use impromptu_core::plugin::{CmdField, EmitMsg, HostContext, PluginManifest, ShutdownParams};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_turn::schema_for;
use impromptu_telemetry::contract::{
    declared_callbacks, declared_tables, methods, parse_null_default, telemetry_host_methods,
    telemetry_plugin_methods, EventHandleResult, EventParams, HelloParams, HelloReply,
    IngestQuotaParams, IngestQuotaResult, IngestUsageParams, IngestUsageResult,
    TelemetryIoStdoutPayload, TelemetryJsonlEvent, TelemetryPluginConfig, CALLBACK_EVENTS,
    CONSUMED_EVENTS, EMITTED_EVENTS, EVENT_APP_SHUTDOWN, EVENT_IO_STDOUT, EVENT_TURN_START,
    HOST_CAPABILITIES, METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_STORE_TABLE_DELETE,
    METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY,
    METHOD_TELEMETRY_INGEST_QUOTA, METHOD_TELEMETRY_INGEST_USAGE, PLUGIN_NAME, READ_TABLES,
    RPC_METHODS_METHOD, RPC_VERSION, WRITE_TABLES,
};
use impromptu_telemetry::{
    plugin_builder, query_quota_profiles, query_quota_snapshots, query_usage_events, CallOutcome,
    ContextTier, ModelTargetRef, ObservationProvenance, QuotaConstraint, QuotaPoolKind,
    QuotaProfile, QuotaSnapshot, SharingScope, SourceKind, TokenUsage, UsageEvent,
};
use impromptu_store::open_store_path;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::{Child, Command};

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_telemetry_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-telemetry") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-telemetry");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-telemetry")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate impromptu-telemetry binary");
}

fn find_telemetry_plugin_toml() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    if manifest_dir.exists() {
        return absolutize(manifest_dir);
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
                        && p.parent()
                            .and_then(|d| d.file_name())
                            .and_then(|s| s.to_str())
                            == Some("telemetry")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/telemetry/plugin.toml");
}

fn specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    let mut map = BTreeMap::new();
    for spec in specs {
        spec.validate().expect("invalid MethodSpec");
        assert!(
            map.insert(spec.method.clone(), spec).is_none(),
            "duplicate MethodSpec in catalog"
        );
    }
    map
}

type EmittedLog = Arc<Mutex<Vec<(String, Value)>>>;

fn spawn_telemetry_peer() -> (Child, RpcPeer, EmittedLog) {
    let bin = find_telemetry_bin();
    let mut cmd = Command::new(&bin);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Scrub host telemetry & XDG/agent env overrides so tests deterministically exercise HelloParams config.
    for k in [
        "IMP_CONFIG_PATH",
        "IMP_TELEMETRY_PATH",
        "IMP_TELEMETRY_DEFAULT_PATH",
        "IMP_TELEMETRY_CONSOLE",
        "IMP_TELEMETRY_DEFAULT_CONSOLE",
        "IMP_TELEMETRY_VERBOSE",
        "IMP_TELEMETRY_PREFIX",
        "IMP_TELEMETRY_DEFAULT_PREFIX",
        "IMP_TELEMETRY_JSONL",
        "IMP_TRACE_ID",
        "IMP_AGENT_ID",
        "SWARM_AGENT_ID",
        "IMP_PRINCIPAL",
        "IMP_MODEL",
        "IMP_TAPE_MODEL",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
    ] {
        cmd.env_remove(k);
    }
    let mut child = cmd.spawn().expect("spawn impromptu-telemetry");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();

    let emitted = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let emitted_reg = Arc::clone(&emitted);
    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let emitted = Arc::clone(&emitted_reg);
        async move {
            emitted.lock().unwrap().push((msg.kind, msg.payload));
            Ok(())
        }
    })
    .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, reg);
    (child, peer, emitted)
}

#[tokio::test]
async fn telemetry_contract_catalog_config_bounds_and_plugin_toml_parity() {
    let all = methods();
    assert!(!all.is_empty());
    let mut seen = BTreeSet::new();
    for spec in &all {
        spec.validate().expect("invalid MethodSpec");
        assert!(seen.insert(spec.method.clone()), "duplicate MethodSpec '{}'", spec.method);
    }

    let plugin_side = telemetry_plugin_methods();
    let host_side = telemetry_host_methods();
    assert_eq!(all.len(), plugin_side.len() + host_side.len());
    assert!(host_side.iter().any(|m| m.method == METHOD_EVENT_EMIT));
    assert!(host_side.iter().any(|m| m.method == METHOD_STORE_TABLE_GET));
    assert!(host_side.iter().any(|m| m.method == METHOD_STORE_TABLE_QUERY));
    assert!(host_side.iter().any(|m| m.method == METHOD_STORE_TABLE_PUT));
    assert!(host_side.iter().any(|m| m.method == METHOD_STORE_TABLE_DELETE));

    let by_name_contract = specs_by_name(plugin_side);
    let by_name_builder = specs_by_name(
        plugin_builder(None)
            .method_specs()
            .expect("PluginBuilder method_specs"),
    );
    assert_eq!(
        by_name_contract, by_name_builder,
        "telemetry::contract::telemetry_plugin_methods() drifted from PluginBuilder::method_specs()"
    );

    // Schema bounds & required arrays.
    let cfg_schema = schema_for::<TelemetryPluginConfig>();
    assert_eq!(cfg_schema["additionalProperties"].as_bool(), Some(false));
    for field in ["path", "console_prefix", "trace_id", "default_path", "default_prefix"] {
        assert_eq!(
            cfg_schema["properties"][field]["minLength"].as_u64(),
            Some(1),
            "TelemetryPluginConfig.{field} expected minLength: 1 in {cfg_schema}"
        );
    }
    assert_eq!(
        parse_null_default::<TelemetryPluginConfig>(Value::Null).unwrap(),
        TelemetryPluginConfig::default()
    );
    assert!(parse_null_default::<TelemetryPluginConfig>(json!({"unknown_key": true})).is_err());

    let io_schema = schema_for::<TelemetryIoStdoutPayload>();
    let io_req: Vec<&str> = io_schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(io_req.contains(&"text") && !io_req.contains(&"newline"), "{io_schema}");
    assert_eq!(io_schema["properties"]["text"]["minLength"].as_u64(), Some(1));

    let jsonl_schema = schema_for::<TelemetryJsonlEvent>();
    let jsonl_req: Vec<&str> = jsonl_schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for req in ["event", "turn", "step", "payload"] {
        assert!(jsonl_req.contains(&req), "missing required '{req}' in {jsonl_schema}");
    }

    // `plugin.toml` parity across callbacks, capabilities, consumes, and tables.
    let toml_str = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let manifest: PluginManifest =
        toml::from_str(&toml_str).expect("valid telemetry plugin.toml");
    assert_eq!(manifest.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(manifest.rpc_version, Some(RPC_VERSION));
    assert!(matches!(manifest.cmd, Some(CmdField::Args(ref a)) if a == &["impromptu-telemetry"]));
    assert_eq!(manifest.consumes, CONSUMED_EVENTS);

    let cb_patterns: Vec<&str> = manifest.callbacks.iter().map(|c| c.pattern.as_str()).collect();
    assert_eq!(cb_patterns, CALLBACK_EVENTS);
    assert_eq!(manifest.callbacks, declared_callbacks());

    let caps = &manifest.capabilities;
    assert_eq!(caps.allow, HOST_CAPABILITIES);
    assert_eq!(caps.emit_allow, EMITTED_EVENTS);
    assert_eq!(caps.read_tables, READ_TABLES);
    assert_eq!(caps.write_tables, WRITE_TABLES);

    let toml_val: toml::Value = toml::from_str(&toml_str).unwrap();
    let tables = toml_val["tables"].as_array().unwrap();
    let mut read_names = Vec::new();
    let mut write_toml_by_name = BTreeMap::new();
    for t in tables {
        let name = t["name"].as_str().unwrap();
        if t.get("access").and_then(toml::Value::as_str) == Some("read") {
            read_names.push(name);
        } else {
            write_toml_by_name.insert(name.to_string(), t);
        }
    }
    assert_eq!(read_names, READ_TABLES);
    let decls = declared_tables();
    assert_eq!(write_toml_by_name.len(), decls.len());
    for decl in decls {
        let tbl_toml = write_toml_by_name
            .get(&decl.name)
            .unwrap_or_else(|| panic!("missing plugin.toml [[tables]] entry for '{}'", decl.name));
        assert_eq!(tbl_toml["primary_key"].as_str(), Some(decl.primary_key.as_str()));
        assert_eq!(tbl_toml["versioned"].as_bool(), Some(decl.versioned));

        let toml_cols: Vec<(&str, &str, bool)> = tbl_toml["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["name"].as_str().unwrap(),
                    c["type"].as_str().unwrap(),
                    c.get("nullable").and_then(toml::Value::as_bool).unwrap_or(false),
                )
            })
            .collect();
        let decl_cols: Vec<(&str, &str, bool)> = decl
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.ty.as_str(), c.nullable))
            .collect();
        assert_eq!(toml_cols, decl_cols, "column mismatch on '{}'", decl.name);

        let toml_idx: Vec<(&str, Vec<&str>, bool)> = tbl_toml["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|idx| {
                (
                    idx["name"].as_str().unwrap(),
                    idx["columns"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .collect(),
                    idx.get("unique").and_then(toml::Value::as_bool).unwrap_or(false),
                )
            })
            .collect();
        let decl_idx: Vec<(&str, Vec<&str>, bool)> = decl
            .indexes
            .iter()
            .map(|idx| (idx.name.as_str(), idx.columns.iter().map(String::as_str).collect(), idx.unique))
            .collect();
        assert_eq!(toml_idx, decl_idx, "index mismatch on '{}'", decl.name);
    }
}

#[tokio::test]
async fn telemetry_live_binary_ndjson_hello_rpc_methods_bounds_null_default_and_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let tel_path = dir.path().join("live_tel.jsonl");
    let (mut child, peer, emitted) = spawn_telemetry_peer();

    // 1. `plugin/hello` with `config: Value::Null` defaults cleanly.
    let hello_null_val = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "telemetry-contract-test".into(),
                runtime_id: 1,
                granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                host: HostContext {
                    state_dir: Some(dir.path().to_path_buf()),
                    ..HostContext::default()
                },
                config: Value::Null,
                auth_token: None,
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello with null config");
    let hello_null: HelloReply = serde_json::from_value(hello_null_val).unwrap();
    assert_eq!(hello_null.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello_null.rpc_version, RPC_VERSION);
    assert_eq!(hello_null.events, declared_callbacks());
    assert_eq!(hello_null.tables, declared_tables());
    assert_eq!(
        hello_null.config_schema,
        Some(schema_for::<TelemetryPluginConfig>())
    );

    // 2. Full 4-way MethodSpec parity:
    //    `telemetry_plugin_methods()` == `PluginBuilder::method_specs()` == `HelloReply.methods` == live `rpc/methods`.
    let live_methods_val = peer
        .call(RPC_METHODS_METHOD, Value::Null, Some(Duration::from_secs(5)), None)
        .await
        .expect("rpc/methods");
    let live_methods: Vec<MethodSpec> = serde_json::from_value(live_methods_val).unwrap();

    let contract_map = specs_by_name(telemetry_plugin_methods());
    let builder_map = specs_by_name(plugin_builder(None).method_specs().unwrap());
    let hello_map = specs_by_name(hello_null.methods.clone());
    let rpc_map = specs_by_name(live_methods);
    assert_eq!(contract_map, builder_map);
    assert_eq!(contract_map, hello_map);
    assert_eq!(contract_map, rpc_map);

    // 3. Re-hello with valid typed `TelemetryPluginConfig` enables console stdout + custom file.
    let valid_cfg = TelemetryPluginConfig {
        default_path: Some(tel_path.display().to_string()),
        default_console: Some(true),
        default_prefix: Some("tel-live".into()),
        ..TelemetryPluginConfig::default()
    };
    let hello_ok_val = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "telemetry-contract-test".into(),
                runtime_id: 2,
                granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                host: HostContext {
                    state_dir: Some(dir.path().to_path_buf()),
                    ..HostContext::default()
                },
                config: serde_json::to_value(&valid_cfg).unwrap(),
                auth_token: None,
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("valid TelemetryPluginConfig hello");
    let _: HelloReply = serde_json::from_value(hello_ok_val).unwrap();

    // 4. Invalid unknown key & minLength violation MUST fail with -32602 without clobbering active config.
    for bad_cfg in [
        json!({ "unknown_telemetry_field": true }),
        json!({ "default_path": "   " }),
    ] {
        let err = peer
            .call(
                METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": RPC_VERSION,
                    "agent_id": "telemetry-contract-test",
                    "runtime_id": 3,
                    "granted": HOST_CAPABILITIES,
                    "host": {},
                    "config": bad_cfg,
                }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.error_code(),
            Some(RpcErrorCode::InvalidParams),
            "expected -32602 InvalidParams, got: {err}"
        );
    }

    // 5. Verify prior valid runtime state remained intact (`event/observe` -> `io.stdout` + `app.shutdown` handle).
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: EVENT_TURN_START.into(),
            turn: 1,
            payload: json!({ "user_input": "hello telemetry" }),
            ..EventParams::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();
    let handle_val = peer
        .call(
            METHOD_EVENT_HANDLE,
            serde_json::to_value(EventParams {
                kind: EVENT_APP_SHUTDOWN.into(),
                turn: 1,
                payload: json!({}),
                ..EventParams::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("event/handle app.shutdown");
    let handle_res: EventHandleResult = serde_json::from_value(handle_val).unwrap();
    assert!(handle_res.emit.is_empty());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if !emitted.lock().unwrap().is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for io.stdout emit from observed turn.start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let frames = emitted.lock().unwrap().clone();
    assert_eq!(frames[0].0, EVENT_IO_STDOUT);
    let io_payload: TelemetryIoStdoutPayload = serde_json::from_value(frames[0].1.clone()).unwrap();
    assert!(io_payload.text.contains("[tel-live] hello telemetry"), "{io_payload:?}");
    assert!(io_payload.newline);

    // 5b. Typed `telemetry.ingest_usage` + `telemetry.ingest_quota` RPC roundtrips persist into `telemetry.db`.
    let ingest_usage_val = peer
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![UsageEvent {
                    event_id: String::new(),
                    dedup_key: Some("req-rpc-1".into()),
                    ts_ms: 1_760_000_000_000,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "live".into(),
                        precedence: 3,
                        host: "ws-a".into(),
                        agent_id: "worker1".into(),
                        session_id: Some("sess-rpc".into()),
                        turn_seq: Some(1),
                        attempt_seq: 0,
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "openai".into(),
                        endpoint: "openai-main".into(),
                        bucket_key: "openai:gpt".into(),
                        model: "gpt-5".into(),
                        context_tier: ContextTier::Standard,
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage::from_openai(Some(100), Some(40), Some(50), Some(10))),
                    cost: None,
                    outcome: CallOutcome {
                        http_attempts: 1,
                        completed_turns: 1,
                        ..Default::default()
                    },
                }],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.ingest_usage RPC");
    let ingest_usage_res: IngestUsageResult = serde_json::from_value(ingest_usage_val).unwrap();
    assert_eq!(ingest_usage_res, IngestUsageResult { inserted: 1, upgraded: 0, deduped: 0 });

    let ingest_quota_val = peer
        .call(
            METHOD_TELEMETRY_INGEST_QUOTA,
            serde_json::to_value(IngestQuotaParams {
                profiles: vec![QuotaProfile {
                    bucket_key: "openai:gpt".into(),
                    display_name: "OpenAI GPT".into(),
                    pool_kind: QuotaPoolKind::Model,
                    sharing_scope: SharingScope::Isolated,
                    stale_after_ms: 900_000,
                    updated_ms: 1_760_000_000_000,
                    constraints: vec![QuotaConstraint::RollingBudget {
                        id: "5h".into(),
                        window_ms: 5 * 3_600_000,
                        unit: "pct".into(),
                        remaining_fraction: Some(0.85),
                        remaining_units: None,
                        limit_units: None,
                        reset_at_ms: Some(1_760_018_000_000),
                        burn_pct_per_hr: None,
                        eta_to_exhaust_ms: None,
                        scopes_sharing_cap: vec![],
                    }],
                    ..Default::default()
                }],
                snapshots: vec![QuotaSnapshot {
                    id: String::new(),
                    bucket_key: "openai:gpt".into(),
                    constraint_id: "5h".into(),
                    ts_ms: 1_760_000_000_000,
                    remaining_fraction: Some(0.85),
                    ..Default::default()
                }],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.ingest_quota RPC");
    let ingest_quota_res: IngestQuotaResult = serde_json::from_value(ingest_quota_val).unwrap();
    assert_eq!(
        ingest_quota_res,
        IngestQuotaResult {
            profiles_upserted: 1,
            snapshots_upserted: 1,
        }
    );

    let local_store = open_store_path(dir.path().join("store.db")).unwrap();
    let stored_ev = query_usage_events(&local_store, 0, None, Some("openai:gpt"), 10).unwrap();
    assert_eq!(stored_ev.len(), 1);
    assert_eq!(stored_ev[0].tokens.as_ref().unwrap().input_uncached, Some(60));
    assert_eq!(stored_ev[0].tokens.as_ref().unwrap().output_visible, Some(40));
    assert_eq!(query_quota_profiles(&local_store).unwrap().len(), 1);
    assert_eq!(query_quota_snapshots(&local_store, Some("openai:gpt"), 0, 10).unwrap().len(), 1);

    // 6. Clean `plugin/shutdown` + `peer.close()` exits with status 0.
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams::default()).unwrap(),
    )
    .await
    .expect("plugin/shutdown notify");
    peer.close();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("child exit timeout")
        .unwrap();
    assert!(status.success(), "impromptu-telemetry exited with {status}");
}

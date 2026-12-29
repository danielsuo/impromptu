//! Live NDJSON binary & `MethodSpec` contract parity tests for `packages/telemetry/`.

use impromptu_core::plugin::{
    CmdField, EmitMsg, HostContext, PluginManifest, ShutdownParams, METHOD_STATE_GET,
};
use impromptu_core::rpc::{schema_for, MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_telemetry::contract::{
    declared_callbacks, declared_tables, methods, parse_null_default, telemetry_host_methods,
    telemetry_plugin_methods, EnsureTablesParams, EnsureTablesResult, EventHandleResult,
    EventParams, HelloParams, HelloReply, HydrateProfilesParams, HydrateProfilesResult,
    IngestQuotaParams, IngestQuotaResult, IngestUsageParams, IngestUsageResult,
    RollupBackfillAction, RollupBackfillParams, RollupBackfillResult, RollupsParams, RollupsResult,
    SeriesSnapshotsRequest, TelemetryIoStdoutPayload, TelemetryJsonlEvent, TelemetryPluginConfig,
    UsageEventsFilter, UsageEventsParams, UsageEventsResult, UsageQueryParams, UsageQueryResult,
    UsageQueryRollupsRequest, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
    BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
    BRIDGE_METHOD_STORE_TRY_READ_TABLE, CALLBACK_EVENTS, CONSUMED_EVENTS, EMITTED_EVENTS,
    EVENT_APP_SHUTDOWN, EVENT_IO_STDOUT, EVENT_TURN_START, HOST_CAPABILITIES, METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TELEMETRY_ENSURE_TABLES, METHOD_TELEMETRY_HYDRATE_PROFILES,
    METHOD_TELEMETRY_INGEST_QUOTA, METHOD_TELEMETRY_INGEST_USAGE, METHOD_TELEMETRY_ROLLUPS,
    METHOD_TELEMETRY_ROLLUP_BACKFILL, METHOD_TELEMETRY_USAGE_EVENTS, METHOD_TELEMETRY_USAGE_QUERY,
    PLUGIN_NAME, READ_TABLES, RPC_METHODS_METHOD, RPC_VERSION, WRITE_TABLES,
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
    panic!("could not locate packages/telemetry/plugin.toml");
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

fn spawn_telemetry_peer_with_store(
    bridge_store: Option<impromptu_store::Store>,
) -> (Child, RpcPeer, EmittedLog) {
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
    if let Some(store) = bridge_store {
        impromptu_store::plugin_bridge::register_store_bridge_rpcs(&mut reg, store, PLUGIN_NAME)
            .expect("register_store_bridge_rpcs");
    }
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
    assert!(host_side.iter().any(|m| m.method == METHOD_STATE_GET));
    assert!(host_side.iter().any(|m| m.method == BRIDGE_METHOD_STORE_READ));
    assert!(host_side.iter().any(|m| m.method == BRIDGE_METHOD_STORE_TRY_READ_TABLE));
    assert!(host_side.iter().any(|m| m.method == BRIDGE_METHOD_STORE_COMMIT));
    assert!(host_side.iter().any(|m| m.method == BRIDGE_METHOD_STORE_ENSURE_TABLE));
    assert!(host_side.iter().any(|m| m.method == BRIDGE_METHOD_STORE_OPEN_SIBLING));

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
    assert_eq!(read_names, [impromptu_telemetry::contract::TABLE_MODELS]);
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
    let primary_db = dir.path().join("store.db");
    let primary_store = open_store_path(&primary_db).unwrap();
    let (mut child, peer, emitted) = spawn_telemetry_peer_with_store(Some(primary_store));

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
                    store_target: Some(primary_db.to_string_lossy().into_owned()),
                    principal: Some("human:local".into()),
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

    // 5b. Observatory query/hydration/rollup/events/backfill/ensure_tables RPCs + remote URI guard.
    let store_path_str = dir.path().join("store.db").to_string_lossy().into_owned();
    let ensure_res: EnsureTablesResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_ENSURE_TABLES,
            serde_json::to_value(EnsureTablesParams { store_path: Some(store_path_str.clone()) })
                .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.ensure_tables RPC"),
    )
    .unwrap();
    assert!(ensure_res.ok);

    let remote_err = peer
        .call(
            METHOD_TELEMETRY_ENSURE_TABLES,
            serde_json::to_value(EnsureTablesParams {
                store_path: Some("postgres://user:secret@example.invalid/db".into()),
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("remote store_path must be rejected");
    assert_eq!(remote_err.error_code(), Some(RpcErrorCode::InvalidParams));

    let profiles = query_quota_profiles(&local_store).unwrap();
    let hyd_res: HydrateProfilesResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_HYDRATE_PROFILES,
            serde_json::to_value(HydrateProfilesParams {
                store_path: Some(store_path_str.clone()),
                profiles: profiles.clone(),
                now_ms: 1_760_000_060_000,
                prefer_derived: true,
                snapshots_known_empty: false,
                series_snapshots: Some(SeriesSnapshotsRequest {
                    since_ms: 1_759_999_000_000,
                    until_ms: None,
                    bucket_key: Some("openai:gpt".into()),
                    slots_only: false,
                }),
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.hydrate_profiles RPC"),
    )
    .unwrap();
    assert_eq!(hyd_res.profiles.len(), 1);
    assert_eq!(hyd_res.quota_snapshots.len(), 1);
    assert_eq!(hyd_res.earliest_sample_ms, Some(1_760_000_000_000));

    let uq_res: UsageQueryResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_USAGE_QUERY,
            serde_json::to_value(UsageQueryParams {
                store_path: Some(store_path_str.clone()),
                include_series: true,
                since_ms: 0,
                now_ms: 1_760_000_060_000,
                is_all: true,
                rollups: Some(UsageQueryRollupsRequest {
                    include_models: true,
                    profiles: profiles.clone(),
                }),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.usage_query RPC"),
    )
    .unwrap();
    assert_eq!(uq_res.summary["requests"].as_u64(), Some(1));
    let standalone_rollups: RollupsResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_ROLLUPS,
            serde_json::to_value(RollupsParams {
                models: vec![],
                usage_summary: uq_res.summary.clone(),
                quota_profiles: profiles,
                endpoint: None,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.rollups RPC"),
    )
    .unwrap();
    assert_eq!(uq_res.rollups, Some(standalone_rollups));

    let ue_res: UsageEventsResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_USAGE_EVENTS,
            serde_json::to_value(UsageEventsParams {
                store_path: Some(store_path_str.clone()),
                filter: UsageEventsFilter {
                    bucket_key: Some("openai:gpt".into()),
                    since_ms: 0,
                    limit: Some(10),
                    ..Default::default()
                },
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.usage_events RPC"),
    )
    .unwrap();
    assert_eq!(ue_res.events.len(), 1);

    let bf_res: RollupBackfillResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_ROLLUP_BACKFILL,
            serde_json::to_value(RollupBackfillParams {
                store_path: Some(store_path_str.clone()),
                action: RollupBackfillAction::Frontier,
                chunk_pause_ms: None,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.rollup_backfill frontier RPC"),
    )
    .unwrap();
    assert_eq!(bf_res, RollupBackfillResult::Frontier { frontier_ts_ms: None });

    let bf_step: RollupBackfillResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_ROLLUP_BACKFILL,
            serde_json::to_value(RollupBackfillParams {
                store_path: Some(store_path_str),
                action: RollupBackfillAction::Step,
                chunk_pause_ms: Some(0),
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("telemetry.rollup_backfill step RPC"),
    )
    .unwrap();
    assert_eq!(bf_step, RollupBackfillResult::Complete);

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

#[tokio::test]
async fn standalone_oop_fail_closed_inproc_host_parity_no_sibling_and_multi_user_visibility() {
    use impromptu_core::rpc::RpcError;
    use impromptu_core::state::{
        parse_and_validate_bridge_request, BridgeStoreBackend, Caller, ColDef, ColType,
        CommitError, CommitMeta, CommitOp, CommitResult, Handle, NodePutReq, Precondition, SqlVal,
        StoreBackend, StoreBackendExt, StoreRead, StoreReadResult, StoreSubscription, TableQuery,
        TableSchema, TableSpec, BRIDGE_STORE_METHODS, REDACTED_URI_PASSWORD, STORE_MEMBERS_TABLE,
    };
    use impromptu_store::plugin_bridge::exec_store_bridge_rpc;
    use impromptu_store::tools::DefaultPluginStoreHost;
    use impromptu_store::{in_memory_store, MemoryBackend, Store};
    use impromptu_telemetry::contract::{
        QuotaProfilesParams, QuotaProfilesResult, QuotaSnapshotsParams, QuotaSnapshotsResult,
        METHOD_TELEMETRY_QUOTA_PROFILES, METHOD_TELEMETRY_QUOTA_SNAPSHOTS,
    };
    use impromptu_telemetry::{
        ingest_usage_attributed, load_usage_cursors, migrate_legacy_usage_cursors_from_primary,
        run_plugin_io_with_env_and_host, telemetry_store, AttributedUsageEvent, BillingScope,
        ObservatoryVisibility, UsageAttribution, UsageEventRecord, UsageSourceCursor,
        TELEMETRY_DB_FILENAME,
    };

    let sample_event = |dedup: &str, ts_ms: i64| UsageEvent {
        event_id: format!("ev-{dedup}"),
        dedup_key: Some(dedup.into()),
        ts_ms,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-oop".into(),
            agent_id: "worker1".into(),
            session_id: Some("sess-oop".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "openai".into(),
            endpoint: "openai-main".into(),
            bucket_key: "openai:api:gpt-5".into(),
            model: "gpt-5".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_openai(Some(120), Some(30), Some(20), Some(5))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            ..Default::default()
        },
    };

    // 1. Standalone OOP with NO Store bridge fails closed and never opens local SQLite directly.
    let unbridged_dir = tempfile::tempdir().unwrap();
    let unbridged_db = unbridged_dir.path().join("store.db");
    let (mut child_nb, peer_nb, _) = spawn_telemetry_peer_with_store(None);
    let _: HelloReply = serde_json::from_value(
        peer_nb
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "unbridged-host".into(),
                    runtime_id: 1,
                    granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        state_dir: Some(unbridged_dir.path().to_path_buf()),
                        store_target: Some(unbridged_db.to_string_lossy().into_owned()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("hello"),
    )
    .unwrap();
    let nb_err = peer_nb
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("nb-1", 1_760_000_000_000)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("standalone OOP without host bridge must fail closed");
    assert_eq!(nb_err.error_code(), Some(RpcErrorCode::MethodNotFound), "{nb_err}");
    assert!(!unbridged_db.exists(), "standalone OOP must never create primary store.db");
    assert!(
        !unbridged_dir.path().join(TELEMETRY_DB_FILENAME).exists(),
        "standalone OOP must never create state_dir/telemetry.db directly"
    );

    // Unattached `store_path`, remote URI with password, `:memory:`, `mode=memory`, and `noop`
    // all fail closed without leaking secrets or arbitrary paths.
    let other_path = unbridged_dir.path().join("secret-other.db").to_string_lossy().into_owned();
    let unattached_err = peer_nb
        .call(
            METHOD_TELEMETRY_USAGE_QUERY,
            serde_json::to_value(UsageQueryParams {
                store_path: Some(other_path),
                since_ms: 0,
                now_ms: 1_760_000_060_000,
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("unattached store_path must fail closed in standalone OOP");
    assert_eq!(unattached_err.error_code(), Some(RpcErrorCode::Forbidden), "{unattached_err}");
    assert!(!unattached_err.message.contains("secret-other.db"), "{unattached_err}");

    for bad_target in [
        "postgres://alice:s3cr3tPass@db.example/app",
        ":memory:",
        "file:memdb?mode=memory&cache=shared",
        "noop",
    ] {
        let err = peer_nb
            .call(
                METHOD_TELEMETRY_ENSURE_TABLES,
                serde_json::to_value(EnsureTablesParams {
                    store_path: Some(bad_target.into()),
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("non-local store_path must be rejected");
        assert_eq!(err.error_code(), Some(RpcErrorCode::InvalidParams), "{bad_target}: {err}");
        assert!(!err.message.contains("s3cr3tPass"), "{err}");
    }
    let _ = peer_nb
        .notify(METHOD_PLUGIN_SHUTDOWN, serde_json::to_value(ShutdownParams::default()).unwrap())
        .await;
    peer_nb.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), child_nb.wait()).await;

    // 2. Distributed no-sibling backend (`open_sibling -> Ok(None)`) + strict `file ==
    //    Some("telemetry.db")` enforcement + capability denial (`Forbidden`) + `rollup_backfill`
    //    Step + in-proc `DefaultPluginStoreHost` 1:1 parity.
    struct NoSiblingBackend {
        inner: Arc<MemoryBackend>,
        path: Option<PathBuf>,
        distributed: bool,
    }
    impl StoreBackend for NoSiblingBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            self.path.as_deref()
        }
        fn is_distributed(&self) -> bool {
            self.distributed
        }
        fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
            Ok(None)
        }
    }

    let dist_store = Store::from_backend(Arc::new(NoSiblingBackend {
        inner: Arc::new(MemoryBackend::new()),
        path: Some(PathBuf::from("postgres://db.example/telemetry")),
        distributed: true,
    }));
    let deny_tables = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (h2p_c, h2p_s) = tokio::io::duplex(65_536);
    let (p2h_c, p2h_s) = tokio::io::duplex(65_536);
    let oop_task = tokio::spawn(async move {
        impromptu_telemetry::run_plugin_io(BufReader::new(h2p_s), p2h_s, None).await
    });
    let mut dist_reg = RpcRegistry::new();
    dist_reg.register_notify(METHOD_EVENT_EMIT, |_: EmitMsg| async { Ok(()) }).unwrap();
    for method in BRIDGE_STORE_METHODS {
        let st = dist_store.clone();
        let deny = Arc::clone(&deny_tables);
        dist_reg
            .register_rpc(method, move |params: Value| {
                let st = st.clone();
                let deny = Arc::clone(&deny);
                async move {
                    if deny.load(std::sync::atomic::Ordering::Acquire) {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            "plugin 'telemetry': capability 'tables' denied",
                        ));
                    }
                    parse_and_validate_bridge_request(
                        PLUGIN_NAME,
                        method,
                        params.clone(),
                        |table, write, req_file| {
                            if WRITE_TABLES.contains(&table) {
                                if req_file != Some(TELEMETRY_DB_FILENAME) {
                                    return Err(format!(
                                        "table '{table}' bound to telemetry.db, got {req_file:?}"
                                    ));
                                }
                                Ok(())
                            } else if !write && READ_TABLES.contains(&table) && req_file.is_none() {
                                Ok(())
                            } else {
                                Err(format!("table '{table}' (write={write}) denied"))
                            }
                        },
                    )?;
                    tokio::task::spawn_blocking(move || {
                        exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                    })
                    .await
                    .unwrap()
                }
            })
            .unwrap();
    }
    let dist_peer = RpcPeer::spawn(BufReader::new(p2h_c), h2p_c, dist_reg);
    let _: HelloReply = serde_json::from_value(
        dist_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "dist-host".into(),
                    runtime_id: 1,
                    granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        store_target: Some("postgres://db.example/telemetry".into()),
                        principal: Some("human:local".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();

    deny_tables.store(true, std::sync::atomic::Ordering::Release);
    let denied = dist_peer
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("dist-1", 1_760_000_000_000)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("denied tables capability must fail closed");
    assert_eq!(denied.error_code(), Some(RpcErrorCode::Forbidden), "{denied}");
    deny_tables.store(false, std::sync::atomic::Ordering::Release);

    // Seed a legacy unrolled raw row directly on the distributed no-sibling store BEFORE
    // `ingest_usage` so `telemetry.rollup_backfill` observes a pending `Frontier`, advances to
    // `Complete` as `agent:telemetry` (even with `host.principal = "human:local"`), and folds it
    // alongside the subsequently ingested live event (`requests == 2`).
    let raw_rec =
        UsageEventRecord::from_event(&sample_event("dist-raw", 1_759_881_600_000)).unwrap();
    dist_store.ensure_record_table::<UsageEventRecord>().unwrap();
    dist_store
        .table_put(&Caller::new("agent:telemetry"), &raw_rec, None, true)
        .unwrap();

    let dist_ing: IngestUsageResult = serde_json::from_value(
        dist_peer
            .call(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![sample_event("dist-1", 1_760_000_000_000)],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("distributed ingest_usage"),
    )
    .unwrap();
    assert_eq!(dist_ing.inserted, 1);

    let frontier_res: RollupBackfillResult = serde_json::from_value(
        dist_peer
            .call(
                METHOD_TELEMETRY_ROLLUP_BACKFILL,
                serde_json::to_value(RollupBackfillParams {
                    store_path: None,
                    action: RollupBackfillAction::Frontier,
                    chunk_pause_ms: None,
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("distributed rollup_backfill frontier"),
    )
    .unwrap();
    assert!(
        matches!(frontier_res, RollupBackfillResult::Frontier { frontier_ts_ms: Some(_) }),
        "expected pending frontier for unrolled dist-raw, got {frontier_res:?}"
    );
    let mut saw_complete = false;
    for _ in 0..8 {
        let dist_bf: RollupBackfillResult = serde_json::from_value(
            dist_peer
                .call(
                    METHOD_TELEMETRY_ROLLUP_BACKFILL,
                    serde_json::to_value(RollupBackfillParams {
                        store_path: None,
                        action: RollupBackfillAction::Step,
                        chunk_pause_ms: Some(0),
                    })
                    .unwrap(),
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .expect("distributed rollup_backfill step"),
        )
        .unwrap();
        if matches!(dist_bf, RollupBackfillResult::Complete) {
            saw_complete = true;
            break;
        }
        assert!(
            matches!(dist_bf, RollupBackfillResult::Advanced { .. }),
            "unexpected backfill result: {dist_bf:?}"
        );
    }
    assert!(saw_complete, "distributed rollup_backfill must reach Complete");
    let dist_uq: UsageQueryResult = serde_json::from_value(
        dist_peer
            .call(
                METHOD_TELEMETRY_USAGE_QUERY,
                serde_json::to_value(UsageQueryParams {
                    store_path: None,
                    since_ms: 0,
                    now_ms: 1_760_000_060_000,
                    is_all: true,
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("distributed usage_query"),
    )
    .unwrap();
    assert_eq!(dist_uq.summary["requests"].as_u64(), Some(2));
    dist_peer.close();
    oop_task.await.unwrap().unwrap();

    // In-proc `DefaultPluginStoreHost` parity (including secondary `store_path` & quota RPCs).
    let inproc_dir = tempfile::tempdir().unwrap();
    let primary_inproc = inproc_dir.path().join("primary.db");
    let secondary_inproc = inproc_dir.path().join("secondary.db");
    let (ih2p_c, ih2p_s) = tokio::io::duplex(65_536);
    let (ip2h_c, ip2h_s) = tokio::io::duplex(65_536);
    let inproc_task = tokio::spawn(async move {
        run_plugin_io_with_env_and_host(
            BufReader::new(ih2p_s),
            ip2h_s,
            None,
            BTreeMap::new(),
            Arc::new(DefaultPluginStoreHost),
        )
        .await
    });
    let mut inproc_reg = RpcRegistry::new();
    inproc_reg.register_notify(METHOD_EVENT_EMIT, |_: EmitMsg| async { Ok(()) }).unwrap();
    let inproc_peer = RpcPeer::spawn(BufReader::new(ip2h_c), ih2p_c, inproc_reg);
    // In-proc `PluginStoreHost` MUST fail closed with `Forbidden` if `tables` capability is revoked.
    let _: HelloReply = serde_json::from_value(
        inproc_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "inproc-host".into(),
                    runtime_id: 1,
                    granted: vec!["events.observe".into(), "events.emit".into()],
                    host: HostContext {
                        state_dir: Some(inproc_dir.path().to_path_buf()),
                        store_target: Some(primary_inproc.to_string_lossy().into_owned()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let inproc_denied = inproc_peer
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("denied-inproc", 1_760_000_000_000)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("in-proc telemetry without 'tables' capability must fail closed");
    assert_eq!(inproc_denied.error_code(), Some(RpcErrorCode::Forbidden), "{inproc_denied}");
    assert!(!primary_inproc.exists(), "revoked 'tables' must not open or create primary.db");

    let _: HelloReply = serde_json::from_value(
        inproc_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "inproc-host".into(),
                    runtime_id: 2,
                    granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        state_dir: Some(inproc_dir.path().to_path_buf()),
                        store_target: Some(primary_inproc.to_string_lossy().into_owned()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let inproc_ing: IngestUsageResult = serde_json::from_value(
        inproc_peer
            .call(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![sample_event("dist-1", 1_760_000_000_000)],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(inproc_ing, dist_ing);
    let _: IngestQuotaResult = serde_json::from_value(
        inproc_peer
            .call(
                METHOD_TELEMETRY_INGEST_QUOTA,
                serde_json::to_value(IngestQuotaParams {
                    profiles: vec![QuotaProfile {
                        bucket_key: "openai:api:gpt-5".into(),
                        display_name: "GPT-5".into(),
                        pool_kind: QuotaPoolKind::Model,
                        sharing_scope: SharingScope::Isolated,
                        stale_after_ms: 900_000,
                        updated_ms: 1_760_000_000_000,
                        ..Default::default()
                    }],
                    snapshots: vec![QuotaSnapshot {
                        id: String::new(),
                        bucket_key: "openai:api:gpt-5".into(),
                        constraint_id: "5h".into(),
                        ts_ms: 1_760_000_000_000,
                        remaining_fraction: Some(0.75),
                        ..Default::default()
                    }],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let qp: QuotaProfilesResult = serde_json::from_value(
        inproc_peer
            .call(
                METHOD_TELEMETRY_QUOTA_PROFILES,
                serde_json::to_value(QuotaProfilesParams::default()).unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(qp.profiles.len(), 1);
    let qs: QuotaSnapshotsResult = serde_json::from_value(
        inproc_peer
            .call(
                METHOD_TELEMETRY_QUOTA_SNAPSHOTS,
                serde_json::to_value(QuotaSnapshotsParams::default()).unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(qs.snapshots.len(), 1);
    let sec_et: EnsureTablesResult = serde_json::from_value(
        inproc_peer
            .call(
                METHOD_TELEMETRY_ENSURE_TABLES,
                serde_json::to_value(EnsureTablesParams {
                    store_path: Some(secondary_inproc.to_string_lossy().into_owned()),
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(sec_et.ok);
    inproc_peer.close();
    inproc_task.await.unwrap().unwrap();

    // Verify end-to-end URI password redaction through telemetry's `map_bridge_err` RPC path when
    // a host bridge call fails with embedded credentials (plus pre-hello fail-closed `Forbidden`).
    let (eh2p_c, eh2p_s) = tokio::io::duplex(65_536);
    let (ep2h_c, ep2h_s) = tokio::io::duplex(65_536);
    let err_task = tokio::spawn(async move {
        impromptu_telemetry::run_plugin_io(BufReader::new(eh2p_s), ep2h_s, None).await
    });
    let mut err_reg = RpcRegistry::new();
    err_reg.register_notify(METHOD_EVENT_EMIT, |_: EmitMsg| async { Ok(()) }).unwrap();
    for method in BRIDGE_STORE_METHODS {
        err_reg
            .register_rpc(method, move |_params: Value| async move {
                Err::<Value, _>(RpcError::new(
                    RpcErrorCode::InternalError,
                    "connect postgres://bob:pgS3cret@db.example/app failed",
                ))
            })
            .unwrap();
    }
    let err_peer = RpcPeer::spawn(BufReader::new(ep2h_c), eh2p_c, err_reg);
    let pre_hello_err = err_peer
        .call(
            METHOD_TELEMETRY_ENSURE_TABLES,
            serde_json::to_value(EnsureTablesParams::default()).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("Store RPC before plugin/hello must fail closed");
    assert_eq!(pre_hello_err.error_code(), Some(RpcErrorCode::Forbidden), "{pre_hello_err}");
    let _: HelloReply = serde_json::from_value(
        err_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "redact-host".into(),
                    runtime_id: 1,
                    granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        store_target: Some("postgres://db.example/app".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let e2e_redacted = err_peer
        .call(
            METHOD_TELEMETRY_ENSURE_TABLES,
            serde_json::to_value(EnsureTablesParams::default()).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("failing bridge must propagate redacted error");
    assert!(
        !e2e_redacted.message.contains("pgS3cret")
            && e2e_redacted.message.contains(REDACTED_URI_PASSWORD),
        "unexpected unredacted RPC error: {e2e_redacted}"
    );
    err_peer.close();
    err_task.await.unwrap().unwrap();

    // 3. Personal vs multi-user (`store_members` populated) `ObservatoryVisibility` over
    //    `BridgeStoreBackend` + standalone OOP `impromptu-telemetry` binary.
    let personal = in_memory_store();
    let personal_c = personal.clone();
    let personal_bridge = BridgeStoreBackend::new(Arc::new(move |m, p| {
        exec_store_bridge_rpc(&personal_c, PLUGIN_NAME, None, m, p)
    }));
    assert_eq!(
        ObservatoryVisibility::from_store(&personal_bridge),
        ObservatoryVisibility { is_shared: false, store_uid: None }
    );

    let mu_dir = tempfile::tempdir().unwrap();
    let mu_db = mu_dir.path().join("shared.db");
    let mu_store = open_store_path(&mu_db).unwrap();
    let owner = Caller::new("human:alice");
    const MEMBERS_SCHEMA: TableSchema = TableSchema {
        name: STORE_MEMBERS_TABLE,
        columns: &[
            ColDef::new("principal", ColType::Text),
            ColDef::new("role", ColType::Text),
            ColDef::new("status", ColType::Text),
        ],
        primary_key: "principal",
        indexes: &[],
        versioned: false,
    };
    mu_store.ensure_table(&MEMBERS_SCHEMA).unwrap();
    mu_store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::TablePut {
                actor: owner.principal.clone(),
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:alice".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:alice".into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                ]),
                silent: false,
            }],
        )
        .unwrap();
    mu_store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("agent:plugin.telemetry".into()),
                tags: vec!["actor".into(), "agent".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let mu_uid = mu_store.sync_meta().unwrap().store_uid;
    let mu_c = mu_store.clone();
    let mu_bridge = BridgeStoreBackend::new(Arc::new(move |m, p| {
        exec_store_bridge_rpc(&mu_c, PLUGIN_NAME, None, m, p)
    }));
    assert_eq!(
        ObservatoryVisibility::from_store(&mu_bridge),
        ObservatoryVisibility { is_shared: true, store_uid: Some(mu_uid.clone()) }
    );

    ingest_usage_attributed(
        &mu_store,
        &owner,
        &[
            AttributedUsageEvent {
                event: sample_event("mu-personal", 1_760_000_000_000),
                attribution: UsageAttribution {
                    store_uid: Some(mu_uid.clone()),
                    billing_scope: Some(BillingScope::Personal),
                    ..Default::default()
                },
            },
            AttributedUsageEvent {
                event: sample_event("mu-foreign", 1_760_000_001_000),
                attribution: UsageAttribution {
                    store_uid: Some("00000000000000000000000000000000".into()),
                    billing_scope: Some(BillingScope::Team),
                    ..Default::default()
                },
            },
            AttributedUsageEvent {
                event: sample_event("mu-team", 1_760_000_002_000),
                attribution: UsageAttribution {
                    store_uid: Some(mu_uid.clone()),
                    billing_scope: Some(BillingScope::Team),
                    ..Default::default()
                },
            },
        ],
    )
    .unwrap();
    let (mut mu_child, mu_peer, _) = spawn_telemetry_peer_with_store(Some(mu_store.clone()));
    let _: HelloReply = serde_json::from_value(
        mu_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "mu-host".into(),
                    runtime_id: 1,
                    granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        store_target: Some(mu_db.to_string_lossy().into_owned()),
                        principal: Some("human:alice".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let mu_events: UsageEventsResult = serde_json::from_value(
        mu_peer
            .call(
                METHOD_TELEMETRY_USAGE_EVENTS,
                serde_json::to_value(UsageEventsParams {
                    store_path: None,
                    filter: UsageEventsFilter {
                        since_ms: 0,
                        limit: Some(10),
                        ..Default::default()
                    },
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("multi-user OOP usage_events"),
    )
    .unwrap();
    assert_eq!(mu_events.events.len(), 1);
    assert_eq!(mu_events.events[0].dedup_key.as_deref(), Some("mu-team"));
    let mu_uq: UsageQueryResult = serde_json::from_value(
        mu_peer
            .call(
                METHOD_TELEMETRY_USAGE_QUERY,
                serde_json::to_value(UsageQueryParams {
                    store_path: None,
                    since_ms: 0,
                    now_ms: 1_760_000_060_000,
                    is_all: true,
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("multi-user OOP usage_query"),
    )
    .unwrap();
    assert_eq!(mu_uq.summary["requests"].as_u64(), Some(1));
    let _ = mu_peer
        .notify(METHOD_PLUGIN_SHUTDOWN, serde_json::to_value(ShutdownParams::default()).unwrap())
        .await;
    mu_peer.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), mu_child.wait()).await;

    // 4. Self-sibling data-loss guard in `migrate_legacy_usage_cursors_from_primary`:
    //    already-sibling `BridgeStoreBackend` and custom self-returning backends (with `None` path
    //    + matching/failing `sync_meta` and `Some(same_path)`) MUST return `Ok(0)` and preserve
    //    every cursor row intact; `MemoryBackend` with a distinct sibling migrates cleanly.
    let cur_row = UsageSourceCursor {
        key: "src:/tmp/trace.jsonl".into(),
        source_id: "src".into(),
        path: "/tmp/trace.jsonl".into(),
        mtime_ms: 100,
        size_bytes: 200,
        byte_offset: 200,
        processed_count: 5,
        min_ts_ms: 10,
        max_ts_ms: 90,
        updated_at_ms: 100,
        inode: 42,
    };
    let plugin_caller = Caller::agent(PLUGIN_NAME).unwrap();
    let sib_dir = tempfile::tempdir().unwrap();
    let sib_primary = open_store_path(sib_dir.path().join("store.db")).unwrap();
    {
        let ts = telemetry_store(&sib_primary).unwrap();
        ts.ensure_record_table::<UsageSourceCursor>().unwrap();
        ts.table_put(&plugin_caller, &cur_row, None, true).unwrap();
    }
    let sib_primary_c = sib_primary.clone();
    let base_bridge = BridgeStoreBackend::new(Arc::new(move |m, p| {
        exec_store_bridge_rpc(&sib_primary_c, PLUGIN_NAME, None, m, p)
    }));
    let already_sib = base_bridge
        .open_sibling(TELEMETRY_DB_FILENAME)
        .unwrap()
        .expect("telemetry.db bridge sibling");
    assert_eq!(
        migrate_legacy_usage_cursors_from_primary(already_sib.as_ref(), &plugin_caller).unwrap(),
        0
    );
    assert_eq!(
        load_usage_cursors(&sib_primary).unwrap().get(&cur_row.key),
        Some(&cur_row),
        "self-sibling BridgeStoreBackend must never delete telemetry.db cursor rows"
    );

    struct SelfSiblingBackend {
        inner: Arc<MemoryBackend>,
        path: Option<PathBuf>,
        fail_sync_meta: bool,
    }
    impl StoreBackend for SelfSiblingBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            c: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            m: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(c, pre, ops, m)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if self.fail_sync_meta && matches!(req, StoreRead::SyncMeta) {
                return Err("sync_meta down".into());
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            self.path.as_deref()
        }
        fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
            Ok(Some(Arc::new(Self {
                inner: Arc::clone(&self.inner),
                path: self.path.clone(),
                fail_sync_meta: self.fail_sync_meta,
            })))
        }
        fn drop_table(&self, table: &str) -> Result<bool, String> {
            self.inner.drop_table(table)
        }
    }
    for (path, fail_sync_meta) in [
        (None, false),
        (None, true),
        (Some(sib_dir.path().join("same.db")), false),
    ] {
        let self_sib = SelfSiblingBackend {
            inner: Arc::new(MemoryBackend::new()),
            path,
            fail_sync_meta,
        };
        self_sib.ensure_record_table::<UsageSourceCursor>().unwrap();
        self_sib.table_put(&plugin_caller, &cur_row, None, true).unwrap();
        assert_eq!(
            migrate_legacy_usage_cursors_from_primary(&self_sib, &plugin_caller).unwrap(),
            0
        );
        let remaining =
            self_sib.table_query::<UsageSourceCursor>(TableQuery::default()).unwrap();
        assert_eq!(remaining, vec![cur_row.clone()]);
    }

    let mem_primary = in_memory_store();
    mem_primary.ensure_record_table::<UsageSourceCursor>().unwrap();
    mem_primary.table_put(&plugin_caller, &cur_row, None, true).unwrap();
    assert_eq!(migrate_legacy_usage_cursors_from_primary(&mem_primary, &plugin_caller).unwrap(), 1);
    assert!(mem_primary
        .try_table_query::<UsageSourceCursor>(TableQuery::default())
        .unwrap()
        .is_empty());
    assert_eq!(load_usage_cursors(&mem_primary).unwrap().get(&cur_row.key), Some(&cur_row));
}

#[tokio::test]
async fn inproc_remote_principal_bound_session_uses_pooled_store_host_and_enforces_boundaries() {
    use impromptu_core::rpc::RpcError;
    use impromptu_core::state::{
        parse_and_validate_bridge_request, CommitError, CommitMeta, CommitOp, CommitResult, Handle,
        PluginStoreHost, Precondition, PrimaryStoreConfigMeta, ResolvedTurnChoice,
        StoreAccessKind, StoreBackend, StoreBackendExt, StoreRead, StoreReadResult,
        StoreSubscription, StoreTarget, TableSchema, TableSpec, TurnRouteRequest,
        BRIDGE_STORE_METHODS, REDACTED_URI_PASSWORD, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    };
    use impromptu_store::plugin_bridge::exec_store_bridge_rpc;
    use impromptu_store::{MemoryBackend, Store};
    use impromptu_telemetry::contract::{
        QuotaProfilesParams, QuotaProfilesResult, EVENT_STEP_DONE, METHOD_TELEMETRY_QUOTA_PROFILES,
    };
    use impromptu_telemetry::{
        run_plugin_io_with_env_and_host, UsageEventRecord, TELEMETRY_DB_FILENAME,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct PrincipalBoundBackend {
        inner: Arc<MemoryBackend>,
        bound_principal: String,
        target_path: PathBuf,
        commit_callers: Arc<Mutex<Vec<String>>>,
        fail_commit_msg: Arc<Mutex<Option<String>>>,
    }

    impl StoreBackend for PrincipalBoundBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            preconditions: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            if let Some(msg) = self.fail_commit_msg.lock().unwrap().take() {
                return Err(CommitError::Backend(msg));
            }
            if caller != self.bound_principal {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: session bound to '{}' cannot commit as '{}'",
                    self.bound_principal, caller
                )));
            }
            self.commit_callers.lock().unwrap().push(caller.to_string());
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            Some(&self.target_path)
        }
        fn is_distributed(&self) -> bool {
            true
        }
        fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
            Ok(None)
        }
    }

    type HostOpenLog = Arc<Mutex<Vec<(String, Option<PathBuf>)>>>;

    struct RecordingStoreHost {
        backend: Arc<dyn StoreBackend>,
        opens: HostOpenLog,
        fail_open_msg: Arc<Mutex<Option<String>>>,
    }

    impl PluginStoreHost for RecordingStoreHost {
        fn in_memory_backend(&self) -> Arc<dyn StoreBackend> {
            Arc::new(MemoryBackend::new())
        }
        fn open_from_config(
            &self,
            target: &StoreTarget,
            cfg_path: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            self.open_from_config_with_socket(target, cfg_path, None)
        }
        fn open_from_config_with_socket(
            &self,
            target: &StoreTarget,
            _cfg_path: Option<&Path>,
            store_socket: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            let label = match target {
                StoreTarget::Uri(u) => u.clone(),
                StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
                StoreTarget::Memory => "memory".into(),
            };
            self.opens.lock().unwrap().push((label, store_socket.map(Path::to_path_buf)));
            if let Some(msg) = self.fail_open_msg.lock().unwrap().take() {
                return Err(msg);
            }
            Ok(Arc::clone(&self.backend))
        }
        fn load_primary_store_config(
            &self,
            _cfg_path: Option<&Path>,
            _override_target: Option<&StoreTarget>,
        ) -> Result<PrimaryStoreConfigMeta, String> {
            Ok(PrimaryStoreConfigMeta::default())
        }
        fn has_scoped_router(&self, _ctx: &impromptu_core::Context) -> bool {
            false
        }
        fn resolve_turn_store(
            &self,
            _requested: Option<&str>,
            _input: Option<&impromptu_core::Input>,
            _access: StoreAccessKind,
            _opts: &TurnRouteRequest<'_>,
        ) -> Result<ResolvedTurnChoice, String> {
            Err("unsupported in test RecordingStoreHost".into())
        }
    }

    let sample_event = |dedup: &str, ts_ms: i64| UsageEvent {
        event_id: format!("ev-{dedup}"),
        dedup_key: Some(dedup.into()),
        ts_ms,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-remote".into(),
            agent_id: "worker-x".into(),
            session_id: Some("sess-remote".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "openai".into(),
            endpoint: "openai-main".into(),
            bucket_key: "openai:api:gpt-5".into(),
            model: "gpt-5".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_openai(Some(100), Some(25), Some(10), Some(0))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            ..Default::default()
        },
    };

    // 1. Principal-bound in-proc remote session over shared socket:
    //    `store_host = Some(...)`, `bridge = Some(...)`, `store_target = postgres://...`,
    //    `IMP_STORE_SOCKET` + `IMP_STORE_SOCKET_BACKEND=postgres`, `principal = agent:worker-x`.
    //    Bridge rejects `agent:telemetry` (simulating principal-bound `pg.sock`), while
    //    `store_host` opens once with `Some(sock)` and commits as `agent:worker-x` with 0 bridge
    //    commits across `ingest_usage`, live `step.done`, and `ingest_quota`.
    let remote_state_dir = tempfile::tempdir().unwrap();
    let remote_uri = "postgres://db.example:5432/impromptu";
    let fake_sock = PathBuf::from("/tmp/fake-telemetry-pg.sock");
    let mem = Arc::new(MemoryBackend::new());
    let host_callers = Arc::new(Mutex::new(Vec::<String>::new()));
    let fail_commit_msg = Arc::new(Mutex::new(None::<String>));
    let bound_backend: Arc<dyn StoreBackend> = Arc::new(PrincipalBoundBackend {
        inner: Arc::clone(&mem),
        bound_principal: "agent:worker-x".into(),
        target_path: PathBuf::from(remote_uri),
        commit_callers: Arc::clone(&host_callers),
        fail_commit_msg: Arc::clone(&fail_commit_msg),
    });
    let host_opens = Arc::new(Mutex::new(Vec::<(String, Option<PathBuf>)>::new()));
    let fail_open_msg = Arc::new(Mutex::new(None::<String>));
    let store_host = Arc::new(RecordingStoreHost {
        backend: Arc::clone(&bound_backend),
        opens: Arc::clone(&host_opens),
        fail_open_msg: Arc::clone(&fail_open_msg),
    });
    let bridge_commits = Arc::new(AtomicUsize::new(0));
    let bridge_store = Store::from_backend_unhooked(Arc::clone(&bound_backend));

    let mut env = BTreeMap::new();
    env.insert(STORE_SOCKET_ENV.into(), fake_sock.to_string_lossy().into_owned());
    env.insert(STORE_SOCKET_BACKEND_ENV.into(), "postgres".into());

    let (h2p_c, h2p_s) = tokio::io::duplex(65_536);
    let (p2h_c, p2h_s) = tokio::io::duplex(65_536);
    let inproc_task = tokio::spawn({
        let sh = Arc::clone(&store_host);
        async move {
            run_plugin_io_with_env_and_host(BufReader::new(h2p_s), p2h_s, None, env, sh).await
        }
    });

    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, |_: EmitMsg| async { Ok(()) }).unwrap();
    reg.register_rpc(METHOD_STATE_GET, |_params: Value| async { Ok(json!({ "value": null })) })
        .unwrap();
    for method in BRIDGE_STORE_METHODS {
        let st = bridge_store.clone();
        let bc = Arc::clone(&bridge_commits);
        reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let bc = Arc::clone(&bc);
            async move {
                if method == BRIDGE_METHOD_STORE_COMMIT {
                    bc.fetch_add(1, Ordering::AcqRel);
                }
                parse_and_validate_bridge_request(
                    PLUGIN_NAME,
                    method,
                    params.clone(),
                    |table, write, req_file| {
                        if WRITE_TABLES.contains(&table) {
                            if req_file != Some(TELEMETRY_DB_FILENAME) {
                                return Err(format!(
                                    "table '{table}' bound to telemetry.db, got {req_file:?}"
                                ));
                            }
                            Ok(())
                        } else if !write && READ_TABLES.contains(&table) && req_file.is_none() {
                            Ok(())
                        } else {
                            Err(format!("table '{table}' (write={write}) denied"))
                        }
                    },
                )?;
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                })
                .await
                .unwrap()
            }
        })
        .unwrap();
    }
    let peer = RpcPeer::spawn(BufReader::new(p2h_c), h2p_c, reg);

    // 1a. Revoked `tables` capability MUST fail closed with `Forbidden` before opening via
    //     `store_host` or touching the bridge.
    let _: HelloReply = serde_json::from_value(
        peer.call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker-x".into(),
                runtime_id: 1,
                granted: vec!["events.observe".into(), "events.emit".into()],
                host: HostContext {
                    state_dir: Some(remote_state_dir.path().to_path_buf()),
                    store_target: Some(remote_uri.into()),
                    principal: Some("agent:worker-x".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let denied_err = peer
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("remote-denied", 1_760_000_000_000)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("revoked tables must fail closed on remote in-proc session");
    assert_eq!(denied_err.error_code(), Some(RpcErrorCode::Forbidden), "{denied_err}");
    assert!(host_opens.lock().unwrap().is_empty(), "revoked tables must not call store_host");
    assert_eq!(bridge_commits.load(Ordering::Acquire), 0);

    // 1b. Grant `tables` and verify `ingest_usage`, live `step.done` (with a drifted trusted
    //     principal attempt), and `ingest_quota` all route through 1 cached `store_host` handle
    //     with `Some(fake_sock)`, commit as `agent:worker-x`, and issue 0 bridge commits.
    let _: HelloReply = serde_json::from_value(
        peer.call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker-x".into(),
                runtime_id: 2,
                granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                host: HostContext {
                    state_dir: Some(remote_state_dir.path().to_path_buf()),
                    store_target: Some(remote_uri.into()),
                    principal: Some("agent:worker-x".into()),
                    trace_id: Some("trace-remote-1".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let ing_res: IngestUsageResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("remote-1", now_ms)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("in-proc remote ingest_usage must succeed as agent:worker-x"),
    )
    .unwrap();
    assert_eq!(ing_res.inserted, 1);

    let iq_res: IngestQuotaResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_INGEST_QUOTA,
            serde_json::to_value(IngestQuotaParams {
                profiles: vec![QuotaProfile {
                    bucket_key: "openai:api:gpt-5".into(),
                    display_name: "GPT-5".into(),
                    pool_kind: QuotaPoolKind::Model,
                    sharing_scope: SharingScope::Isolated,
                    stale_after_ms: 900_000,
                    updated_ms: now_ms,
                    ..Default::default()
                }],
                snapshots: vec![QuotaSnapshot {
                    id: String::new(),
                    bucket_key: "openai:api:gpt-5".into(),
                    constraint_id: "5h".into(),
                    ts_ms: now_ms,
                    remaining_fraction: Some(0.8),
                    ..Default::default()
                }],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("in-proc remote ingest_quota must succeed as agent:worker-x"),
    )
    .unwrap();
    assert_eq!(iq_res.profiles_upserted, 1);
    assert_eq!(iq_res.snapshots_upserted, 1);

    // Emit live `step.done` (with a foreign `trusted.principal` to verify bound `ctx.principal`
    // still wins for the Store commit caller) and flush via `app.shutdown`.
    peer.notify(
        METHOD_EVENT_OBSERVE,
        json!({
            "kind": EVENT_STEP_DONE,
            "turn": 1,
            "payload": {
                "step": 1,
                "model": "gpt-5",
                "provider": "openai",
                "endpoint": "openai-main",
                "tokens_in": 64,
                "tokens_out": 16,
                "ms": 42
            },
            "trusted": {
                "principal": "agent:other-spoof"
            }
        }),
    )
    .await
    .unwrap();
    // Notifications and requests dispatch concurrently on the plugin's RpcPeer, so wait briefly
    // for the `event/observe` notification to enqueue its `UsageJob::Record` before flushing.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let _: EventHandleResult = serde_json::from_value(
            peer.call(
                METHOD_EVENT_HANDLE,
                serde_json::to_value(EventParams {
                    kind: EVENT_APP_SHUTDOWN.into(),
                    turn: 1,
                    payload: json!({}),
                    state: None,
                    state_meta: None,
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        let count = mem
            .try_table_query::<UsageEventRecord>(impromptu_core::state::TableQuery::default())
            .unwrap()
            .len();
        if count >= 2 || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let opens_now = host_opens.lock().unwrap().clone();
    assert_eq!(
        opens_now,
        vec![(remote_uri.to_string(), Some(fake_sock.clone()))],
        "expected exactly 1 cached store_host open with shared postgres socket"
    );
    assert_eq!(
        bridge_commits.load(Ordering::Acquire),
        0,
        "in-proc remote session must make 0 bridge commits"
    );
    let callers_now = host_callers.lock().unwrap().clone();
    assert!(
        callers_now.len() >= 3 && callers_now.iter().all(|c| c == "agent:worker-x"),
        "all commits must use bound agent:worker-x caller, got {callers_now:?}"
    );
    let stored_events = mem
        .try_table_query::<UsageEventRecord>(impromptu_core::state::TableQuery::default())
        .unwrap();
    assert_eq!(
        stored_events.len(),
        2,
        "expected both ingest_usage and live step.done rows persisted"
    );

    // 1c. Commit error redacts URI passwords and evicts the cached store handle so the next call
    //     re-opens cleanly.
    *fail_commit_msg.lock().unwrap() =
        Some("commit failed against postgres://alice:topS3cretPw@db.example:5432/imp".into());
    let commit_err = peer
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("remote-err", 1_760_000_010_000)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("simulated commit error must propagate");
    assert!(
        !commit_err.message.contains("topS3cretPw")
            && commit_err.message.contains(REDACTED_URI_PASSWORD),
        "commit error must redact URI password: {commit_err}"
    );
    // Next call must re-open because `drop_store` evicted the failed cached handle.
    let qp_res: QuotaProfilesResult = serde_json::from_value(
        peer.call(
            METHOD_TELEMETRY_QUOTA_PROFILES,
            serde_json::to_value(QuotaProfilesParams::default()).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(qp_res.profiles.len(), 1);
    assert_eq!(
        host_opens.lock().unwrap().len(),
        2,
        "transient commit failure must evict cached store handle and re-open on next call"
    );

    // 1d. Open error redacts URI passwords.
    let cred_uri = "postgres://bob:openS3cretPw@db.example:5432/other";
    *fail_open_msg.lock().unwrap() = Some(format!("dial {cred_uri} refused"));
    let _: HelloReply = serde_json::from_value(
        peer.call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker-x".into(),
                runtime_id: 3,
                granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                host: HostContext {
                    state_dir: Some(remote_state_dir.path().to_path_buf()),
                    store_target: Some(cred_uri.into()),
                    principal: Some("agent:worker-x".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let open_err = peer
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("remote-open-err", 1_760_000_020_000)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("open failure must propagate");
    assert!(
        !open_err.message.contains("openS3cretPw")
            && open_err.message.contains(REDACTED_URI_PASSWORD),
        "open error must redact URI password: {open_err}"
    );

    peer.close();
    inproc_task.await.unwrap().unwrap();

    // 2. Socket backend mismatch (`IMP_STORE_SOCKET_BACKEND=sqlite` with `postgres://...` target):
    //    must NOT pass the SQLite socket to `open_from_config_with_socket`.
    let mismatch_opens = Arc::new(Mutex::new(Vec::<(String, Option<PathBuf>)>::new()));
    let mismatch_host = Arc::new(RecordingStoreHost {
        backend: Arc::clone(&bound_backend),
        opens: Arc::clone(&mismatch_opens),
        fail_open_msg: Arc::new(Mutex::new(None)),
    });
    let mut mismatch_env = BTreeMap::new();
    mismatch_env.insert(STORE_SOCKET_ENV.into(), "/tmp/fake-sqlite.sock".into());
    mismatch_env.insert(STORE_SOCKET_BACKEND_ENV.into(), "sqlite".into());
    let (mh2p_c, mh2p_s) = tokio::io::duplex(65_536);
    let (mp2h_c, mp2h_s) = tokio::io::duplex(65_536);
    let mismatch_task = tokio::spawn({
        let sh = Arc::clone(&mismatch_host);
        async move {
            run_plugin_io_with_env_and_host(BufReader::new(mh2p_s), mp2h_s, None, mismatch_env, sh)
                .await
        }
    });
    let mut mismatch_reg = RpcRegistry::new();
    mismatch_reg.register_notify(METHOD_EVENT_EMIT, |_: EmitMsg| async { Ok(()) }).unwrap();
    let mismatch_peer = RpcPeer::spawn(BufReader::new(mp2h_c), mh2p_c, mismatch_reg);
    let _: HelloReply = serde_json::from_value(
        mismatch_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "worker-x".into(),
                    runtime_id: 1,
                    granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        store_target: Some(remote_uri.into()),
                        principal: Some("agent:worker-x".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let _: IngestUsageResult = serde_json::from_value(
        mismatch_peer
            .call(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![sample_event("remote-mismatch", 1_760_000_030_000)],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        *mismatch_opens.lock().unwrap(),
        vec![(remote_uri.to_string(), None)],
        "sqlite socket must never be passed to open_from_config_with_socket for postgres:// target"
    );
    mismatch_peer.close();
    mismatch_task.await.unwrap().unwrap();

    // 3. Standalone OOP (`store_host: None`) with remote `store_target` still routes through
    //    `BridgeStoreBackend` as `agent:telemetry` (accepting only `agent:telemetry`).
    let oop_callers = Arc::new(Mutex::new(Vec::<String>::new()));
    let oop_backend: Arc<dyn StoreBackend> = Arc::new(PrincipalBoundBackend {
        inner: Arc::new(MemoryBackend::new()),
        bound_principal: "agent:telemetry".into(),
        target_path: PathBuf::from(remote_uri),
        commit_callers: Arc::clone(&oop_callers),
        fail_commit_msg: Arc::new(Mutex::new(None)),
    });
    let oop_store = Store::from_backend_unhooked(oop_backend);
    let oop_bridge_commits = Arc::new(AtomicUsize::new(0));
    let oop_deny = Arc::new(AtomicBool::new(false));
    let (oh2p_c, oh2p_s) = tokio::io::duplex(65_536);
    let (op2h_c, op2h_s) = tokio::io::duplex(65_536);
    let oop_task = tokio::spawn(async move {
        impromptu_telemetry::run_plugin_io(BufReader::new(oh2p_s), op2h_s, None).await
    });
    let mut oop_reg = RpcRegistry::new();
    oop_reg.register_notify(METHOD_EVENT_EMIT, |_: EmitMsg| async { Ok(()) }).unwrap();
    for method in BRIDGE_STORE_METHODS {
        let st = oop_store.clone();
        let bc = Arc::clone(&oop_bridge_commits);
        let deny = Arc::clone(&oop_deny);
        oop_reg
            .register_rpc(method, move |params: Value| {
                let st = st.clone();
                let bc = Arc::clone(&bc);
                let deny = Arc::clone(&deny);
                async move {
                    if deny.load(Ordering::Acquire) {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            "plugin 'telemetry': capability 'tables' denied",
                        ));
                    }
                    if method == BRIDGE_METHOD_STORE_COMMIT {
                        bc.fetch_add(1, Ordering::AcqRel);
                    }
                    tokio::task::spawn_blocking(move || {
                        exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                    })
                    .await
                    .unwrap()
                }
            })
            .unwrap();
    }
    let oop_peer = RpcPeer::spawn(BufReader::new(op2h_c), oh2p_c, oop_reg);
    let _: HelloReply = serde_json::from_value(
        oop_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "worker-x".into(),
                    runtime_id: 1,
                    granted: HOST_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
                    host: HostContext {
                        store_target: Some(remote_uri.into()),
                        principal: Some("agent:worker-x".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let oop_ing: IngestUsageResult = serde_json::from_value(
        oop_peer
            .call(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![sample_event("oop-remote-1", 1_760_000_040_000)],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("standalone OOP remote ingest_usage must bridge as agent:telemetry"),
    )
    .unwrap();
    assert_eq!(oop_ing.inserted, 1);
    assert!(oop_bridge_commits.load(Ordering::Acquire) >= 1);
    assert!(
        oop_callers.lock().unwrap().iter().all(|c| c == "agent:telemetry"),
        "standalone OOP remote commits must use agent:telemetry"
    );
    oop_deny.store(true, Ordering::Release);
    let oop_denied = oop_peer
        .call(
            METHOD_TELEMETRY_INGEST_USAGE,
            serde_json::to_value(IngestUsageParams {
                events: vec![sample_event("oop-remote-denied", 1_760_000_050_000)],
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("standalone OOP denied tables must return Forbidden");
    assert_eq!(oop_denied.error_code(), Some(RpcErrorCode::Forbidden), "{oop_denied}");
    oop_peer.close();
    oop_task.await.unwrap().unwrap();
}

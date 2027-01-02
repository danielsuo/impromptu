//! Behavioral tests for the non-native `telemetry` plugin (`plugin.toml` + `impromptu-telemetry`),
//! `Console`, `Telemetry`, `JsonlOutput`, `usage`, and `stats()`.

use impromptu_core::tool::{ContextToolExt, FuncToolExt, TrustedConfig};
use impromptu_turn::ContextTurnExt;
#[path = "../../../packages/turn/tests/common/mod.rs"]
mod common;

use common::MockModel;
use impromptu_core::plugin::{
    CallbackMode,
    CmdField,
    EmitMsg,
    EventParams,
    HelloParams,
    HelloReply,
    PluginManifest,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_core::agent::{ModelReply, ToolCall};
use impromptu_core::contracts::event_pattern_matches;
use impromptu_core::plugin::{
    LayoutDescriptor, PluginStoreBridge, TableAccessDecl, TableDecl, WidgetDescriptor,
    METHOD_STATE_GET,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_store::{
    exec_store_table_rpc, extract_store_table_and_write, table_decl_to_spec, RowFormat, Store,
    StoreBackendExt,
};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::{ChunkSink, Message, Model, StreamChunk};
use impromptu_telemetry::{
    reply_usage, set_reply_usage, stats, usage_from_value, Console, CostSnapshot, CostSource,
    JsonlOutput, Telemetry, Usage, UsageAccumulator,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::BufReader;
use tokio::process::Command;

fn load_plugins_from_config(
    cfg_path: Option<&std::path::Path>,
) -> Result<Vec<impromptu_core::plugin::PluginSpec>, String> {
    use impromptu_core::pkg::runtime::{
        lookup_config_value, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
    };
    use impromptu_core::plugin::{
        is_spec_enabled_in_config, merge_scoped_plugin_config_stripping_enabled,
        parse_plugin_manifest_str, resolve_spec_group_configs, HostContext, PluginManifest,
        PluginsConfig,
    };
    let Some(cfg) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let raw = std::fs::read_to_string(cfg)
        .map_err(|e| format!("failed to read {}: {e}", cfg.display()))?;
    let root_val = if raw.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        let fmt = ConfigFormat::from_path(cfg);
        parse_config_str(Some(fmt.as_str()), &raw)
            .map_err(|e| format!("{}: {e}", cfg.display()))?
    };
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        reject_legacy_plugin_config_keys(obj, Some(cfg))?;
    }
    let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
        None => PluginsConfig::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg.display()))?,
    };
    let policies = section.parse_policies()?;
    let cfg_dir = cfg.parent();
    let host = HostContext {
        config_path: Some(cfg.to_path_buf()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for raw_path in &section.paths {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = std::path::PathBuf::from(trimmed);
        let entry = match cfg_dir {
            Some(base) if p.is_relative() => base.join(p),
            _ => p,
        };
        let (root_dir, manifest_path) = if entry.is_dir() {
            (entry.clone(), entry.join("plugin.toml"))
        } else {
            let dir = entry.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
            (dir, entry)
        };
        let manifest_raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
        let fallback = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin");
        let parsed_manifest: PluginManifest =
            impromptu_core::pkg::runtime::parse_toml_str(&manifest_raw)?;
        let policy_key = parsed_manifest.name.as_deref().unwrap_or(fallback);
        let (mut spec, _) = parse_plugin_manifest_str(
            fallback,
            &root_dir,
            &manifest_raw,
            policies.get(policy_key),
        )?;
        if !spec.is_agent_oop_eligible() {
            continue;
        }
        spec.host = host.clone();
        let scope = spec.effective_scope();
        let mut merged = if scope.eq_ignore_ascii_case("store") {
            Value::Null
        } else {
            root_obj.and_then(|r| r.get(&spec.name)).cloned().unwrap_or(Value::Null)
        };
        merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            root_obj,
            scope,
            &spec.name,
            host.role.as_deref(),
            None,
        );
        spec.config = merged;
        spec.group_configs = resolve_spec_group_configs(
            &spec,
            root_obj,
            host.role.as_deref(),
            None,
            &std::collections::BTreeMap::new(),
        )?;
        spec.group_config_error = None;
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            continue;
        }
        if !seen.insert(spec.name.clone()) {
            return Err(format!("duplicate plugin name '{}'", spec.name));
        }
        out.push(spec);
    }
    Ok(out)
}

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
                        && p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str())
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

fn write_oop_telemetry_config(
    root: &Path,
    tel_path: &Path,
    console: bool,
    jsonl: bool,
) -> PathBuf {
    let bin = find_telemetry_bin();
    let pdir = root.join("plug_tel");
    std::fs::create_dir_all(&pdir).unwrap();
    let mut manifest = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    manifest = manifest.replace(
        "cmd = [\"impromptu-telemetry\"]",
        &format!("cmd = [\"{}\"]", bin.display()),
    );
    std::fs::write(pdir.join("plugin.toml"), manifest).unwrap();
    let cfg = root.join("config.toml");
    let c_flag = if console { "1" } else { "0" };
    let j_flag = if jsonl { "1" } else { "0" };
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"usage_rollup_1m\", \"usage_rollup_1h\", \"usage_rollup_1d\", \"quota_profiles\", \"quota_snapshots\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"{c_flag}\"\nIMP_TELEMETRY_PREFIX = \"test\"\nIMP_TELEMETRY_JSONL = \"{j_flag}\"\n",
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();
    cfg
}

fn mr(calls: Vec<ToolCall>, text: &str, ms: u64, ttft: u64, t: [u64; 4], cost: f64) -> ModelReply {
    let mut rep = ModelReply {
        calls,
        text: text.into(),
        ms,
        ttft_ms: Some(ttft),
        ..Default::default()
    };
    set_reply_usage(
        &mut rep,
        &Usage {
            cost_usd: Some(cost),
            tokens_in: t[0],
            tokens_out: t[1],
            tokens_thought: t[2],
            tokens_cached: t[3],
            ..Default::default()
        },
    );
    rep
}

#[test]
fn telemetry_plugin_manifest_declares_reliable_observe_and_valid_contracts() {
    let raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let m: PluginManifest = toml::from_str(&raw).unwrap();
    assert_eq!(m.name.as_deref(), Some("telemetry"));
    assert!(matches!(m.cmd, Some(CmdField::Args(ref a)) if a == &["impromptu-telemetry"]));
    assert_eq!(m.handshake, Some(true));
    assert_eq!(m.callbacks.len(), 2);
    assert_eq!(m.callbacks[0].pattern, "app.shutdown");
    assert_eq!(m.callbacks[0].mode, CallbackMode::Blocking);
    assert_eq!(m.callbacks[1].pattern, "*");
    assert_eq!(m.callbacks[1].mode, CallbackMode::Observe);
    assert!(m.callbacks[1].is_non_lossy());
    assert!(m.consumes.iter().any(|c| c == "turn.*"));
    assert!(m.consumes.iter().any(|c| c == "model.*"));

    let mut cfg_dir = tempfile::tempdir().unwrap();
    let cfg = write_oop_telemetry_config(cfg_dir.path(), &cfg_dir.path().join("t.jsonl"), false, false);
    let _ = &mut cfg_dir;
    let oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    assert_eq!(oop.specs().len(), 1);
    let spec = &oop.specs()[0];
    let host_and_turn_producers = [
        "app.*",
        "turn.*",
        "step.*",
        "model.*",
        "tool.*",
        "trace.*",
        "spawn.*",
        "io.stdout",
    ];
    for topic in m.consumes.iter().chain(spec.consumes.iter()) {
        assert!(
            host_and_turn_producers
                .iter()
                .any(|p| event_pattern_matches(p, topic) || event_pattern_matches(topic, p)),
            "telemetry consumes topic '{topic}' not covered by host/turn producers"
        );
    }
    for emit in &spec.emit_allow {
        assert!(
            host_and_turn_producers.iter().any(|p| event_pattern_matches(p, emit)),
            "unexpected emit_allow topic '{emit}'"
        );
    }
    for tbl in &spec.tables {
        table_decl_to_spec(tbl)
            .unwrap_or_else(|e| panic!("invalid [[tables]] '{}' in plugin.toml: {e}", tbl.name));
    }
}

/// Minimal test [`PluginStoreBridge`] over `impromptu_store::plugin_bridge` so `telemetry_test`
/// exercises `store/table_*` and `state/get` host RPCs with zero `impromptu_services` dependency.
#[derive(Default)]
struct TestStorePluginBridge {
    target: std::sync::OnceLock<(Store, String)>,
    schemas: Mutex<std::collections::BTreeMap<(String, String), TableDecl>>,
    access: Mutex<std::collections::BTreeMap<(String, String), TableAccessDecl>>,
}

impl TestStorePluginBridge {
    fn attach(
        &self,
        store: &Store,
        actor: &str,
        tables: &[(String, Vec<TableDecl>)],
        _widgets: &[WidgetDescriptor],
        _layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        let _ = self.target.set((store.clone(), actor.to_string()));
        for (plugin, decls) in tables {
            self.ensure_tables(plugin, decls)?;
        }
        Ok(())
    }
}

impl PluginStoreBridge for TestStorePluginBridge {
    fn ensure_tables(&self, plugin: &str, tables: &[TableDecl]) -> Result<(), String> {
        {
            let mut map = self.schemas.lock().unwrap();
            for t in tables {
                map.entry((plugin.to_string(), t.name.clone())).or_insert_with(|| t.clone());
            }
        }
        let Some((store, _)) = self.target.get() else {
            return Ok(());
        };
        for t in tables {
            let spec = table_decl_to_spec(t)?;
            let sib = match t.file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(f) => store.open_sibling(f)?,
                None => None,
            };
            sib.as_ref().unwrap_or(store).ensure_table_spec(&spec)?;
        }
        Ok(())
    }

    fn call_rpc(&self, plugin: &str, method: &str, params: Value) -> Result<Value, RpcError> {
        let Some((store, actor)) = self.target.get() else {
            return Err(RpcError::new(RpcErrorCode::InternalError, "Store is not configured"));
        };
        if method == METHOD_STATE_GET {
            let id = params
                .get("key")
                .and_then(Value::as_str)
                .and_then(|k| k.trim().strip_prefix("node:"))
                .map(str::trim)
                .filter(|id| !id.is_empty() && !id.starts_with("state:"))
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::InvalidParams,
                        "expected non-state 'node:<id>' key",
                    )
                })?;
            return match store.node_get(id) {
                Ok(Some(n)) if !n.deleted => serde_json::to_value(n)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string())),
                Ok(_) => Ok(Value::Null),
                Err(e) => Err(RpcError::new(RpcErrorCode::InternalError, e)),
            };
        }
        if impromptu_core::state::is_store_bridge_method(method) {
            return impromptu_store::plugin_bridge::exec_store_bridge_rpc(
                store, plugin, None, method, params,
            );
        }
        let (table, _) = extract_store_table_and_write(method, &params)?;
        let decl = self.schemas.lock().unwrap().get(&(plugin.to_string(), table.clone())).cloned();
        let access = self.access.lock().unwrap().get(&(plugin.to_string(), table)).cloned();
        exec_store_table_rpc(
            store,
            actor,
            decl.as_ref(),
            access.as_ref(),
            method,
            params,
            RowFormat::Nested,
        )
    }

    fn publish_descriptors(
        &self,
        _plugin: &str,
        _widgets: &[WidgetDescriptor],
        _layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test] // allow_core_test
async fn console_telemetry_stats_and_turn_denied() {
    struct M(AtomicUsize);
    #[async_trait::async_trait]
    impl Model for M {
        async fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            oc: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    oc(StreamChunk::Thought("th ".into()));
                    oc(StreamChunk::Text("ch ".into()));
                    let cs = vec![
                        ToolCall {
                            id: "t1".into(),
                            name: "ok_t".into(),
                            args: json!({}),
                            signature: None,
                        },
                        ToolCall {
                            id: "t2".into(),
                            name: "err_t".into(),
                            args: json!({}),
                            signature: None,
                        },
                    ];
                    Ok(mr(cs, "", 40, 12, [1_000, 200, 100, 600], 0.0036))
                }
                1 => {
                    oc(StreamChunk::Text("done".into()));
                    Ok(mr(vec![], "done", 100, 24, [500, 50, 0, 250], 0.0025))
                }
                _ => Err("upstream 503".into()),
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let tel = dir.path().join("t.jsonl");
    let cfg = write_oop_telemetry_config(dir.path(), &tel, true, false);
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();

    let errs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let errs_obs = Arc::clone(&errs);
    let mut ctx = Context::with_model(Arc::new(M(AtomicUsize::new(0)))).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|s, _| async move {
        for t in ["t1", "t2", "deny"] {
            s.push(Event::new("external", json!({"source": "u", "text": t})));
        }
    });
    ctx.tool(Func::tool(json!({"name": "ok_t", "description": "ok", "parameters": {"type": "OBJECT", "properties": {}}}), |_| async { Ok(Output::text("fine")) }))
        .tool(Func::tool(json!({"name": "err_t", "description": "err", "parameters": {"type": "OBJECT", "properties": {}}}), |_| async { Err("boom".into()) }));
    assert!(ctx.funcs.iter().any(|f| !f.on.is_empty() && f.name == "oop.telemetry"));
    ctx.on("role:worker", ["external"], |inp, _| async move {
        if inp.event.payload["text"] == "deny" {
            Err("worker: stale".into())
        } else {
            Ok(Output::default())
        }
    });
    ctx.on("spy", ["step.done"], move |inp, _| {
        let e = Arc::clone(&errs_obs);
        async move {
            if inp.event.payload.get("error").is_some() {
                e.lock().unwrap().push(inp.event.payload);
            }
            Ok(Output::default())
        }
    });
    assert!(ctx.run().await.is_err());

    assert!(errs.lock().unwrap()[0]["error"].as_str().unwrap().contains("503"));
    let raw = std::fs::read_to_string(&tel).unwrap();
    assert!(raw.contains("\"kind\":\"model.error\"") && raw.contains("\"kind\":\"turn.denied\""));
    let summary = stats(&tel).unwrap();
    for n in "tokens_in=1500|tokens_out=250|tokens_thought=100|tokens_cached=850|cost_usd=0.006100|model: calls=3 errors=1/3 (33.3%)|ttft_avg=18ms|tools: calls=2 errors=1/2 (50.0%)|turns: total=2 errors=1/2 (50.0%)".split('|') {
        assert!(summary.contains(n), "missing `{n}` in: {summary}");
    }
    assert!(stats(&dir.path().join("missing.jsonl")).is_err());

    let mut wctx = Context::with_model(Arc::new(MockModel::scripted(vec![Ok(mr(
        vec![],
        "ok",
        0,
        0,
        [120, 30, 0, 90],
        0.0012,
    ))])));
    impromptu_turn::Turn::default().register(&mut wctx);
    let step_usage = Arc::new(Mutex::new(None::<(u64, f64)>));
    let su2 = Arc::clone(&step_usage);
    wctx.on("test.step_usage", ["step.done"], move |inp, _| {
        let u = usage_from_value(&inp.event.payload);
        *su2.lock().unwrap() = Some((u.tokens_cached, u.cost_usd.unwrap_or(0.0)));
        async { Ok(Output::default()) }
    });
    let reply = impromptu_turn::run_single_turn_prompt(&mut wctx, "go").await.unwrap();
    let (cached, cost) = step_usage.lock().unwrap().unwrap();
    assert!(reply == "ok" && cached == 90 && (cost - 0.0012).abs() < 1e-9);
}

#[tokio::test] // allow_core_test
async fn telemetry_jsonl_scrubs_secrets_in_errors_and_denials() {
    let dir = tempfile::tempdir().unwrap();
    let tel = dir.path().join("redact.jsonl");
    let cfg = write_oop_telemetry_config(dir.path(), &tel, true, false);
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();

    let oai = ["sk", "-proj-", "TelemetrySecret123456"].join("");
    let gh = ["gh", "p_", "TelemetryGhToken98765432"].join("");
    let err_msg = format!("HTTP 500 Authorization: Bearer {oai} x-api-key: hdr_secret_123");
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![Err(err_msg)]))).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    let deny_txt = format!("https://u:pw@host.test/?token={gh}");
    ctx.source(move |s, _| {
        let deny_txt = deny_txt.clone();
        async move {
            s.push(Event::new("external", json!({"source": "u", "text": deny_txt})));
            s.push(Event::new("external", json!({"source": "u", "text": "trigger_err"})));
        }
    });
    ctx.on("guard", ["external"], |inp, _| async move {
        if inp.event.payload["text"].as_str().is_some_and(|t| t.contains("host.test")) {
            Err("denied x-goog-api-key: goog_secret_99".into())
        } else {
            Ok(Output::default())
        }
    });
    let _ = ctx.run().await;
    let raw = std::fs::read_to_string(&tel).unwrap();
    for secret in [&oai, &gh, "hdr_secret_123", "goog_secret_99", "u:pw"] {
        assert!(!raw.contains(secret), "telemetry leaked `{secret}` in:\n{raw}");
    }
    assert!(raw.contains("[REDACTED]"));
}

#[tokio::test] // allow_core_test
async fn telemetry_ndjson_stdio_console_verbose_and_jsonl_output() {
    let bin = find_telemetry_bin();
    let dir = tempfile::tempdir().unwrap();
    let tel = dir.path().join("stdio.jsonl");
    let mut child = Command::new(&bin)
        .env("IMP_TELEMETRY_PATH", &tel)
        .env("IMP_TELEMETRY_CONSOLE", "1")
        .env("IMP_TELEMETRY_PREFIX", "imp")
        .env("IMP_TELEMETRY_VERBOSE", "1")
        .env("IMP_TELEMETRY_JSONL", "1")
        .env("IMP_TRACE_ID", "trace-xyz")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let emits: Arc<Mutex<Vec<Value>>> = Arc::default();
    let emit_notify = Arc::new(tokio::sync::Notify::new());
    let emits_cb = emits.clone();
    let emit_notify_cb = emit_notify.clone();
    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let emits_cb = emits_cb.clone();
        let emit_notify_cb = emit_notify_cb.clone();
        async move {
            assert_eq!(msg.kind, "io.stdout");
            emits_cb.lock().unwrap().push(msg.payload);
            emit_notify_cb.notify_one();
            Ok(())
        }
    })
    .unwrap();
    let peer = RpcPeer::spawn(stdout, stdin, reg);

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "imp".into(),
                runtime_id: 1,
                granted: vec!["events.observe".into(), "events.emit".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("telemetry"));

    for (kind, payload) in [
        ("turn.start", json!({"user_input": "hello"})),
        ("step.start", json!({"step": 1})),
        ("model.thought", json!({"text": "thinking"})),
        ("model.chunk", json!({"text": "chunk1"})),
        ("step.done", json!({"step": 1, "tokens_in": 10, "tokens_out": 5, "ms": 20})),
        ("turn.done", json!({"status": "completed", "steps": 1, "final_text": "hi"})),
    ] {
        peer.notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: kind.into(),
                turn: 1,
                payload,
                state: None,
                ..Default::default()
            })
                .unwrap(),
        )
        .await
        .unwrap();
    }
    // Wait for the final turn.done console & JSONL emits before shutting down so
    // slow/deprioritized hosts cannot truncate in-flight notifications on close.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let notified = emit_notify.notified();
            let done = {
                let guard = emits.lock().unwrap();
                let has_console = guard.iter().any(|p| p["text"].as_str() == Some("[imp] #1: hi"));
                let has_jsonl = guard.iter().any(|p| {
                    p["text"]
                        .as_str()
                        .is_some_and(|t| t.starts_with('{') && t.contains("\"event\":\"turn.done\""))
                });
                has_console && has_jsonl
            };
            if done {
                break;
            }
            notified.await;
        }
    })
    .await;
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    if tokio::time::timeout(std::time::Duration::from_secs(10), peer.wait_closed()).await.is_err() {
        peer.close();
        peer.wait_closed().await;
    }
    drop(peer);
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("telemetry child exited within 10s after shutdown")
        .unwrap();
    assert!(status.success());
    let emits = emits.lock().unwrap().clone();

    let texts: Vec<(String, bool)> = emits
        .iter()
        .map(|p| (p["text"].as_str().unwrap().to_string(), p["newline"].as_bool().unwrap()))
        .collect();
    assert!(texts.iter().any(|(t, nl)| !nl && t == "chunk1"), "missing verbose chunk: {texts:?}");
    assert!(
        texts.iter().any(|(t, nl)| *nl && t == "[imp] #1.1 thought: thinking"),
        "missing thought line: {texts:?}"
    );
    assert!(
        texts.iter().any(|(t, nl)| *nl && t == "[imp] #1: hi"),
        "missing final console line: {texts:?}"
    );
    let jsonl_ev: Vec<Value> = texts
        .iter()
        .filter(|(t, nl)| *nl && t.starts_with('{'))
        .map(|(t, _)| serde_json::from_str::<Value>(t).unwrap())
        .collect();
    assert!(jsonl_ev.iter().any(|e| {
        e["event"] == "step.done" && e["step"] == 1 && e["trace_id"] == "trace-xyz"
    }));
    assert!(std::fs::read_to_string(&tel).unwrap().contains("\"kind\":\"turn.done\""));
}

#[test]
fn telemetry_formatters_and_usage_accumulator_contracts() {
    let mut console = Console::new("c", true);
    assert_eq!(
        console.format_event("model.chunk", 1, &json!({"text": "abc"})),
        vec![("abc".into(), false)]
    );
    let mut jsonl = JsonlOutput::new(Some("tid-1".into()));
    assert_eq!(jsonl.format_event("turn.start", 1, &json!({}))["step"], json!(0));
    let s1 = jsonl.format_event("step.start", 1, &json!({}));
    assert_eq!(s1["step"], json!(1));
    assert_eq!(s1["trace_id"], json!("tid-1"));

    let mut rep = ModelReply { text: "ok".into(), ..Default::default() };
    let u = Usage {
        tokens_in: 120,
        tokens_out: 45,
        tokens_thought: 15,
        tokens_cached: 60,
        tokens_cache_write_5m: 20,
        tokens_cache_write_1h: 10,
        tokens_cache_write_other: 0,
        cost_usd: Some(0.025),
        cost_source: Some(CostSource::ProviderReported),
        model: Some("anthropic/claude-opus-4-6".into()),
        provider: Some("anthropic".into()),
        endpoint: Some("https://api.anthropic.com".into()),
    };
    set_reply_usage(&mut rep, &u);
    assert_eq!(reply_usage(&rep), u);

    let dir = tempfile::tempdir().unwrap();
    let mut tel = Telemetry::open(&dir.path().join("acc.jsonl")).unwrap();
    let handle = tel.usage_handle();
    tel.record_event("turn.start", 1, &json!({}));
    let step_payload = json!({
        "step": 1,
        "tokens_in": 120,
        "tokens_out": 45,
        "tokens_thought": 15,
        "tokens_cached": 60,
        "tokens_cache_write_5m": 20,
        "tokens_cache_write_1h": 10,
        "cost_usd": 0.025,
        "cost_source": "provider_reported",
        "model": "anthropic/claude-opus-4-6",
        "provider": "anthropic",
        "endpoint": "https://api.anthropic.com"
    });
    assert_eq!(usage_from_value(&step_payload), u);
    tel.record_event("step.done", 1, &step_payload);
    tel.record_event("turn.done", 1, &json!({"status": "completed", "steps": 1}));
    tel.record_event("turn.start", 2, &json!({}));
    tel.record_event("step.done", 2, &json!({"step": 1, "tokens_in": 30, "tokens_out": 10, "cost_usd": 0.005}));
    tel.record_event("turn.done", 2, &json!({"status": "completed", "steps": 1}));

    let acc = handle.lock().unwrap().clone();
    assert_eq!(acc.turn, Usage::default());
    assert_eq!(acc.total.tokens_in, 150);
    assert_eq!(acc.total.tokens_out, 55);
    assert_eq!(acc.total.tokens_thought, 15);
    assert_eq!(acc.total.tokens_cached, 60);
    assert_eq!(acc.total.tokens_cache_write_5m, 20);
    assert_eq!(acc.total.tokens_cache_write_1h, 10);
    assert!((acc.total.cost_usd.unwrap() - 0.030).abs() < 1e-9);
    assert!((acc.cost.provider_reported_usd.unwrap() - 0.025).abs() < 1e-9);
    assert!((acc.cost.billed_usd.unwrap() - 0.030).abs() < 1e-9);
    assert_eq!(acc.cost.shadow_usd, None);

    let mut snap = CostSnapshot::default();
    let mut ua = UsageAccumulator::default();
    let corp = Usage {
        tokens_in: 100,
        tokens_out: 20,
        cost_usd: Some(0.012),
        cost_source: Some(CostSource::CorpInternal),
        ..Default::default()
    };
    let unpriced = Usage { tokens_in: 50, tokens_out: 10, ..Default::default() };
    snap.add_usage(&corp);
    snap.add_usage(&unpriced);
    ua.add_step(&corp);
    ua.add_step(&unpriced);
    assert_eq!(snap.billed_usd, None);
    assert!((snap.shadow_usd.unwrap() - 0.012).abs() < 1e-9);
    assert_eq!(snap.unpriced_requests, 1);
    assert_eq!(ua.cost, snap);
}

#[test]
fn telemetry_resolves_model_from_reply_and_tape_env_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let tel_path = dir.path().join("tel.jsonl");
    let mut tel = Telemetry::open(&tel_path).unwrap();
    tel.record_event(
        "step.done",
        1,
        &json!({
            "step": 1,
            "tokens_in": 100,
            "tokens_out": 20,
            "reply": {
                "model": "model-alpha-high",
                "provider": "cloud_a",
                "endpoint": "cloud_a:prod"
            }
        }),
    );
    tel.flush();
    let raw = std::fs::read_to_string(&tel_path).unwrap();
    let row: Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
    assert_eq!(row["model"], json!("model-alpha-high"));
    assert_eq!(row["provider"], json!("cloud_a"));
    assert_eq!(row["endpoint"], json!("cloud_a:prod"));
}

#[test]
fn telemetry_meters_advisor_and_judge_events_with_dedup() {
    use impromptu_telemetry::contract::{
        EVENT_MODEL_ADVISOR_COMPLETED, EVENT_MODEL_JUDGE_COMPLETED,
    };
    let dir = tempfile::tempdir().unwrap();
    let tel_path = dir.path().join("telemetry.jsonl");
    let mut tel = Telemetry::open(&tel_path).unwrap().with_trace_id(Some("tr-1".into()));
    let usage = tel.usage_handle();

    tel.record_event("turn.start", 1, &json!({}));
    tel.record_event(
        "step.done",
        1,
        &json!({
            "step": 1,
            "model": "exec-model",
            "tokens_in": 100,
            "tokens_out": 20,
            "cost_usd": 0.01,
            "ms": 50
        }),
    );
    let advisor_ev = json!({
        "route": "advisor",
        "calls": 1,
        "model": "advisor-pro",
        "provider": "acme",
        "endpoint": "models.advisor",
        "tokens_in": 300,
        "tokens_out": 40,
        "tokens_thought": 10,
        "tokens_cached": 50,
        "cost_usd": 0.02,
        "ms": 120,
        "turn_seq": 1,
        "dedup_key": "advisor:1:1000:0:1:1"
    });
    tel.record_event(EVENT_MODEL_ADVISOR_COMPLETED, 1, &advisor_ev);
    // Replaying the same `dedup_key` must not double-count tokens, cost, or call count.
    tel.record_event(EVENT_MODEL_ADVISOR_COMPLETED, 1, &advisor_ev);

    // Nested `AutoModeTelemetryEvent` shape emitted by `auto_mode_telemetry_sink`.
    let judge_ev = json!({
        "ts_ms": 1_700_000_000_000i64,
        "principal": "agent:worker1",
        "tool_name": "run_shell",
        "decision": "allow",
        "error": null,
        "dedup_key": "judge:1",
        "usage": {
            "model_id": "judge-fast",
            "provider": "acme",
            "tokens_in": 200,
            "tokens_cached": 25,
            "tokens_cache_write": 15,
            "tokens_out": 12,
            "tokens_thought": 5,
            "latency_ms": 30,
            "http_status": 200,
            "is_429": false
        }
    });
    tel.record_event(EVENT_MODEL_JUDGE_COMPLETED, 1, &judge_ev);
    tel.record_event(EVENT_MODEL_JUDGE_COMPLETED, 1, &judge_ev);
    // Post-reply judge error that still consumed tokens must remain metered.
    tel.record_event(
        EVENT_MODEL_JUDGE_COMPLETED,
        1,
        &json!({
            "model": "judge-fast",
            "tokens_in": 50,
            "tokens_out": 8,
            "cost_usd": 0.005,
            "error": "invalid judge json",
            "ms": 20
        }),
    );
    tel.flush();

    let snap = usage.lock().unwrap().clone();
    assert_eq!(snap.advisor_calls, 1);
    assert_eq!(snap.judge_calls, 2);
    assert_eq!(snap.total.tokens_in, 650);
    assert_eq!(snap.total.tokens_out, 80);
    assert_eq!(snap.total.tokens_thought, 15);
    assert_eq!(snap.total.tokens_cached, 75);
    assert_eq!(snap.total.tokens_cache_write_other, 15);
    assert_eq!(snap.total.model.as_deref(), Some("exec-model"));
    assert!((snap.total.cost_usd.unwrap() - 0.035).abs() < 1e-9);
    assert_eq!(snap.turn.tokens_in, 650);

    let raw = std::fs::read_to_string(&tel_path).unwrap();
    let rows: Vec<Value> = raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 4, "duplicate dedup_keys must not emit duplicate rows: {raw}");
    assert_eq!(rows[1]["kind"], json!(EVENT_MODEL_ADVISOR_COMPLETED));
    assert_eq!(rows[1]["route"], json!("advisor"));
    assert_eq!(rows[1]["model"], json!("advisor-pro"));
    assert_eq!(rows[1]["calls"], json!(1));
    assert_eq!(rows[1]["tokens_in"], json!(300));
    assert_eq!(rows[1]["tokens_out"], json!(40));
    assert_eq!(rows[1]["model_ms"], json!(120));

    assert_eq!(rows[2]["kind"], json!(EVENT_MODEL_JUDGE_COMPLETED));
    assert_eq!(rows[2]["route"], json!("judge"));
    assert_eq!(rows[2]["agent"], json!("worker1"));
    assert_eq!(rows[2]["model"], json!("judge-fast"));
    assert_eq!(rows[2]["calls"], json!(1));
    assert_eq!(rows[2]["tokens_in"], json!(200));
    assert_eq!(rows[2]["tokens_out"], json!(12));
    assert_eq!(rows[2]["tokens_cache_write_other"], json!(15));
    assert_eq!(rows[2]["model_ms"], json!(30));

    let summary = impromptu_telemetry::stats(&tel_path).unwrap();
    assert!(summary.contains("tokens_in=650 tokens_out=80"), "summary={summary}");
    assert!(summary.contains("cost_usd=0.035000"), "summary={summary}");
    assert!(summary.contains("model: calls=4 errors=1/4"), "summary={summary}");
}

#[test]
fn build_live_usage_event_handles_success_and_429_with_model_meta() {
    use impromptu_telemetry::{build_live_usage_event, LiveEventContext, SourceKind};
    let model_row = json!({
        "id": "model-pro-high",
        "provider": "acme",
        "surface": "acme:prod",
        "bucket_id": "daily",
        "meta": { "bucket_key": "acme:prod:daily", "surface": "acme:prod" }
    });
    let ok_payload = json!({
        "model": "model-pro-high",
        "tokens_in": 1000,
        "tokens_cached": 400,
        "tokens_out": 250,
        "tokens_thought": 50,
        "ms": 123,
        "cost_usd": 0.025,
        "cost_source": "provider_reported"
    });
    let ok_ev = build_live_usage_event(
        &LiveEventContext {
            ts_ms: 1_700_000_000_000,
            host: "local",
            agent_id: "w-usage",
            role: None,
            session_id: Some("sess-1"),
            task_id: None,
            turn_seq: Some(1),
            model_hint: None,
            model_row: Some(&model_row),
            agent_row: None,
            is_error_event: false,
        },
        &ok_payload,
    );
    assert_eq!(ok_ev.target.provider, "acme");
    assert_eq!(ok_ev.target.endpoint, "acme:prod");
    assert_eq!(ok_ev.target.bucket_key, "acme:prod:daily");
    assert_eq!(ok_ev.target.model, "model-pro-high");
    let toks = ok_ev.tokens.as_ref().unwrap();
    assert_eq!(toks.input_uncached, Some(600));
    assert_eq!(toks.cache_read, Some(400));
    assert_eq!(toks.output_visible, Some(250));
    assert_eq!(toks.output_thought, Some(50));
    assert_eq!(ok_ev.outcome.latency_ms, Some(123));
    assert_eq!(ok_ev.cost.as_ref().and_then(|c| c.billed_usd), Some(0.025));
    assert_eq!(ok_ev.outcome.errors_429, 0);
    assert_eq!(ok_ev.provenance.source_kind, SourceKind::LiveTurn);

    let err_payload = json!({
        "error": "HTTP 429 quota exhausted"
    });
    let agent_row = json!({
        "spec": { "model": "model-pro-high" },
        "meta": {}
    });
    let err_ev = build_live_usage_event(
        &LiveEventContext {
            ts_ms: 1_700_000_001_000,
            host: "local",
            agent_id: "w-usage",
            role: None,
            session_id: Some("sess-1"),
            task_id: None,
            turn_seq: Some(2),
            model_hint: None,
            model_row: Some(&model_row),
            agent_row: Some(&agent_row),
            is_error_event: true,
        },
        &err_payload,
    );
    assert_eq!(err_ev.target.model, "model-pro-high");
    assert_eq!(err_ev.target.bucket_key, "acme:prod:daily");
    assert_eq!(err_ev.outcome.http_status, Some(429));
    assert_eq!(err_ev.outcome.errors_429, 1);
}

#[tokio::test] // allow_core_test
async fn oop_telemetry_step_done_persists_usage_and_429_via_rpc() {
    use impromptu_core::plugin::{Capability, CapabilitySet};
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_store::{open_store_path, store_table, Caller, NodePutReq};
    use impromptu_telemetry::{query_usage_events_filtered, SourceKind, UsageEventQuery};

    store_table! {
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        #[serde(default)]
        struct TestModelRow {
            table: "models",
            pk: id,
            versioned: false,
            columns: {
                id: Text,
                provider: Text,
                surface: Option<Text>,
                bucket_id: Option<Text>,
                meta: Json,
            },
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("usage_e2e.db");
    let tel_path = tmp.path().join("t.jsonl");
    let manifest_raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"usage_rollup_1m\", \"usage_rollup_1h\", \"usage_rollup_1d\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"0\"\nIMP_TELEMETRY_JSONL = \"1\"\n",
            db.display(),
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("human:owner");
    store.ensure_record_table::<TestModelRow>().unwrap();
    store
        .table_put(
            &caller,
            &TestModelRow {
                id: "model-pro-high".into(),
                provider: "acme".into(),
                surface: Some("acme:prod".into()),
                bucket_id: Some("daily".into()),
                meta: json!({ "bucket_key": "acme:prod:daily", "surface": "acme:prod", "in_config": true }),
            },
            None,
            false,
        )
        .unwrap();
    impromptu_store::seed_store_owner_path(&db, &caller.principal).unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-usage".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({"spec": {"model": "model-pro-high"}, "meta": {}}),
                ..Default::default()
            },
        )
        .unwrap();

    let mut specs = load_plugins_from_config(Some(&cfg)).unwrap();
    specs[0].allowed = CapabilitySet(
        [Capability::EventsBlocking, Capability::EventsObserve, Capability::EventsEmit, Capability::Tables]
            .into_iter()
            .collect(),
    );
    let bridge = std::sync::Arc::new(TestStorePluginBridge::default());
    let mut exec = ExecPlugins::from_specs(specs)
        .with_agent_id("w-usage")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    let widgets = exec.widget_descriptors();
    let layouts = exec.layout_descriptors();
    bridge.attach(&store, "w-usage", &tables, &widgets, &layouts).unwrap();

    use impromptu_turn::Turn;
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Ok(mr(vec![], "ok", 123, 25, [1000, 250, 50, 400], 0.025)),
        Err("HTTP 429 quota exhausted".into()),
    ])));
    Turn::default().register(&mut ctx);
    exec.register(&mut ctx);
    let q = ctx
        .event_queue
        .get_or_insert_with(impromptu_core::EventQueue::default)
        .clone();
    q.push(Event::new("external", json!({"source": "user", "text": "hello"})));
    q.push(Event::new("shutdown", serde_json::Value::Null));
    let _ = impromptu_turn::run_turn_loop(&mut ctx).await;

    let rows = query_usage_events_filtered(
        &store,
        &UsageEventQuery { agent_id: Some("w-usage".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(rows.len(), 1, "expected persisted usage_events row for step.done: {rows:?}");
    assert_eq!(rows[0].target.provider, "acme");
    assert_eq!(rows[0].target.endpoint, "acme:prod");
    assert_eq!(rows[0].target.bucket_key, "acme:prod:daily");
    assert_eq!(rows[0].target.model, "model-pro-high");
    let toks = rows[0].tokens.as_ref().unwrap();
    assert_eq!(toks.input_uncached, Some(600));
    assert_eq!(toks.cache_read, Some(400));
    assert_eq!(toks.output_visible, Some(250));
    assert_eq!(toks.output_thought, Some(50));
    assert_eq!(rows[0].outcome.latency_ms, Some(123));
    assert_eq!(rows[0].cost.as_ref().and_then(|c| c.billed_usd), Some(0.025));
    assert_eq!(rows[0].outcome.errors_429, 0);
    assert_eq!(rows[0].provenance.source_kind, SourceKind::LiveTurn);

    // Second turn failing with HTTP 429 also enriches model from agents table and records errors_429 = 1.
    let mut specs2 = load_plugins_from_config(Some(&cfg)).unwrap();
    specs2[0].allowed = CapabilitySet(
        [Capability::EventsBlocking, Capability::EventsObserve, Capability::EventsEmit, Capability::Tables]
            .into_iter()
            .collect(),
    );
    let bridge2 = std::sync::Arc::new(TestStorePluginBridge::default());
    let mut exec2 = ExecPlugins::from_specs(specs2)
        .with_agent_id("w-usage")
        .with_store_bridge(bridge2.clone());
    exec2.prepare().await.unwrap();
    let tables2 = exec2.declared_tables_by_plugin();
    bridge2.attach(&store, "w-usage", &tables2, &[], &[]).unwrap();
    let mut ctx2 =
        Context::with_model(Arc::new(MockModel::scripted(vec![Err("HTTP 429 quota exhausted".into())])));
    Turn::default().register(&mut ctx2);
    exec2.register(&mut ctx2);
    let q2 = ctx2
        .event_queue
        .get_or_insert_with(impromptu_core::EventQueue::default)
        .clone();
    q2.push(Event::new("external", json!({"source": "user", "text": "hit 429"})));
    q2.push(Event::new("shutdown", serde_json::Value::Null));
    let _ = impromptu_turn::run_turn_loop(&mut ctx2).await;

    let rows2 = query_usage_events_filtered(
        &store,
        &UsageEventQuery { agent_id: Some("w-usage".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(rows2.len(), 2, "expected both success and 429 usage_events rows: {rows2:?}");
    assert_eq!(rows2[1].target.model, "model-pro-high");
    assert_eq!(rows2[1].target.bucket_key, "acme:prod:daily");
    assert_eq!(rows2[1].outcome.http_status, Some(429));
    assert_eq!(rows2[1].outcome.errors_429, 1);
}

#[tokio::test] // allow_core_test
async fn oop_telemetry_persists_retried_429_and_completed_turn_in_usage_events() {
    use impromptu_core::plugin::{Capability, CapabilitySet};
    use impromptu_store::{open_store_path, store_table, Caller, NodePutReq};
    use impromptu_telemetry::query_usage_events;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_turn::policy::TurnRetry;
    use impromptu_turn::Turn;

    store_table! {
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        #[serde(default)]
        struct TestModelRow {
            table: "models",
            pk: id,
            versioned: false,
            columns: {
                id: Text,
                provider: Text,
                surface: Option<Text>,
                bucket_id: Option<Text>,
                meta: Json,
            },
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("retry_e2e.db");
    let tel_path = tmp.path().join("t_retry.jsonl");
    let manifest_raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"usage_rollup_1m\", \"usage_rollup_1h\", \"usage_rollup_1d\", \"quota_profiles\", \"quota_snapshots\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"0\"\nIMP_TELEMETRY_JSONL = \"1\"\n",
            db.display(),
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("human:owner");
    store.ensure_record_table::<TestModelRow>().unwrap();
    store
        .table_put(
            &caller,
            &TestModelRow {
                id: "model-pro-high".into(),
                provider: "acme".into(),
                surface: Some("acme:prod".into()),
                bucket_id: Some("daily".into()),
                meta: json!({ "bucket_key": "acme:prod:daily", "surface": "acme:prod", "in_config": true }),
            },
            None,
            false,
        )
        .unwrap();
    impromptu_store::seed_store_owner_path(&db, &caller.principal).unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-retry".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({"spec": {"model": "model-pro-high"}, "meta": {}}),
                ..Default::default()
            },
        )
        .unwrap();

    let mut specs = load_plugins_from_config(Some(&cfg)).unwrap();
    specs[0].allowed = CapabilitySet(
        [Capability::EventsBlocking, Capability::EventsObserve, Capability::EventsEmit, Capability::Tables]
            .into_iter()
            .collect(),
    );
    let bridge = std::sync::Arc::new(TestStorePluginBridge::default());
    let mut exec = ExecPlugins::from_specs(specs)
        .with_agent_id("w-retry")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    bridge.attach(&store, "w-retry", &tables, &[], &[]).unwrap();

    // First attempt returns HTTP 429 (retried by TurnRetry), second attempt succeeds!
    // Then a second turn returns HTTP 503 (retried) and succeeds, exercising errors_other +
    // requests_429_tracked == 1 on both 429 and 503 attempts and on completed turns.
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Err("[model_error status=429 kind=rate_limit retryable=true] HTTP 429 rate limit exceeded".into()),
        Ok(mr(vec![], "recovered ok", 80, 15, [500, 100, 20, 200], 0.015)),
        Err("[model_error status=503 kind=server_error retryable=true] HTTP 503 unavailable".into()),
        Ok(mr(vec![], "ok after 503", 60, 10, [100, 20, 0, 0], 0.005)),
    ])));
    Turn::default().register(&mut ctx);
    TurnRetry {
        max_model_retries: 2,
        retry_base_delay_ms: 1,
        retry_max_delay_ms: 2,
        ..Default::default()
    }
    .register(&mut ctx);
    exec.register(&mut ctx);

    let q = ctx
        .event_queue
        .get_or_insert_with(impromptu_core::EventQueue::default)
        .clone();
    q.push(impromptu_core::Event::new(
        "external",
        json!({"source": "cli", "text": "retry test"}),
    ));
    q.push(impromptu_core::Event::new(
        "external",
        json!({"source": "cli", "text": "retry 503 test"}),
    ));
    q.push(impromptu_core::Event::new("shutdown", serde_json::Value::Null));
    let out = impromptu_turn::run_turn_loop(&mut ctx).await.unwrap();
    assert_eq!(out.value.as_str(), Some("ok after 503"));

    let events = query_usage_events(&store, 0, None, None, 20).unwrap();
    assert_eq!(events.len(), 4, "expected 429 + ok + 503 + ok in usage_events: {events:?}");
    let err_ev = events.iter().find(|e| e.outcome.errors_429 == 1).expect("retried 429 event");
    let err_503 = events.iter().find(|e| e.outcome.errors_other == 1).expect("retried 503 event");
    let ok_ev = events
        .iter()
        .find(|e| e.outcome.completed_turns == 1 && e.provenance.turn_seq == Some(1))
        .expect("completed turn 1 event");
    assert_eq!(err_ev.outcome.http_attempts, 1);
    assert_eq!(err_ev.outcome.completed_turns, 0);
    assert_eq!(err_ev.outcome.requests_429_tracked, 1);
    assert_eq!(err_ev.outcome.http_status, Some(429));
    assert_eq!(err_ev.provenance.attempt_seq, 0);
    assert!(err_ev.tokens.is_none());
    assert!(err_ev.dedup_key.is_none());
    assert_eq!(err_503.outcome.http_attempts, 1);
    assert_eq!(err_503.outcome.completed_turns, 0);
    assert_eq!(err_503.outcome.errors_429, 0);
    assert_eq!(err_503.outcome.errors_other, 1);
    assert_eq!(err_503.outcome.requests_429_tracked, 1);
    assert_eq!(err_503.outcome.http_status, Some(503));
    assert_eq!(ok_ev.provenance.attempt_seq, 1);
    assert_eq!(ok_ev.outcome.http_attempts, 1);
    assert_eq!(ok_ev.outcome.requests_429_tracked, 1);
    assert!(ok_ev.outcome.is_retry);
    assert_eq!(ok_ev.outcome.http_status, None);
    assert_eq!(ok_ev.target.context_tier, impromptu_telemetry::ContextTier::Unknown);
    assert_eq!(ok_ev.target.tier_cutoff_tokens, None);
    let toks = ok_ev.tokens.as_ref().unwrap();
    assert_eq!(toks.input_uncached, Some(300));
    assert_eq!(toks.cache_read, Some(200));
    assert_eq!(toks.output_visible, Some(100));
    assert_eq!(toks.output_thought, Some(20));

    // Also verify `build_live_usage_event` preserves split cache_write buckets and ttft_ms without double-counting.
    let cw_ev = impromptu_telemetry::build_live_usage_event(
        &impromptu_telemetry::LiveEventContext {
            ts_ms: 1_760_000_000_000,
            host: "local",
            agent_id: "w-retry",
            role: None,
            session_id: None,
            task_id: None,
            turn_seq: None,
            model_hint: Some("anthropic:claude-4-sonnet"),
            model_row: None,
            agent_row: None,
            is_error_event: false,
        },
        &serde_json::json!({
            "tokens_in": 1000,
            "tokens_cache_write": 250,
            "tokens_cache_write_5m": 120,
            "tokens_cache_write_1h": 80,
            "tokens_cache_write_other": 50,
            "tokens_out": 40,
            "ttft_ms": 95,
        }),
    );
    let cw_toks = cw_ev.tokens.as_ref().unwrap();
    assert_eq!(cw_toks.cache_write_5m, Some(120));
    assert_eq!(cw_toks.cache_write_1h, Some(80));
    assert_eq!(cw_toks.cache_write_other, Some(50));
    assert_eq!(cw_ev.outcome.ttft_ms, Some(95));
    assert_eq!(cw_ev.outcome.latency_ms, None);
}

#[tokio::test]
async fn oop_telemetry_ingest_usage_and_quota_via_store_bridge_rpc() {
    use impromptu_core::plugin::{Capability, CapabilitySet};
    use impromptu_store::open_store_path;
    use impromptu_telemetry::contract::{
        IngestQuotaParams, IngestQuotaResult, IngestUsageParams, IngestUsageResult,
        METHOD_TELEMETRY_INGEST_QUOTA, METHOD_TELEMETRY_INGEST_USAGE,
    };
    use impromptu_telemetry::{
        harness_transcript_event_id, live_turn_event_id, query_quota_profiles,
        query_quota_snapshots, query_usage_events, CallOutcome, ContextTier, ModelTargetRef,
        ObservationProvenance, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot,
        SharingScope, SourceKind, TokenUsage, UsageEvent,
    };
    use impromptu_turn::plugin::ExecPlugins;
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("bridge_e2e.db");
    let manifest_raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"usage_rollup_1m\", \"usage_rollup_1h\", \"usage_rollup_1d\", \"quota_profiles\", \"quota_snapshots\", \"usage_source_cursors\"]\n",
            db.display(),
            pdir.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let mut specs = load_plugins_from_config(Some(&cfg)).unwrap();
    specs[0].allowed = CapabilitySet(
        [
            Capability::EventsBlocking,
            Capability::EventsObserve,
            Capability::EventsEmit,
            Capability::Tables,
        ]
        .into_iter()
        .collect(),
    );
    let bridge = std::sync::Arc::new(TestStorePluginBridge::default());
    let mut exec = ExecPlugins::from_specs(specs)
        .with_agent_id("w-bridge")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    let widgets = exec.widget_descriptors();
    let layouts = exec.layout_descriptors();
    bridge.attach(&store, "w-bridge", &tables, &widgets, &layouts).unwrap();

    let proxy = exec.plugin_proxy("telemetry").expect("telemetry plugin proxy");
    let ts = 1_760_000_000_000i64;
    let transcript = UsageEvent {
        event_id: harness_transcript_event_id("h1", "ws-a", "/tmp/t.jsonl", 5),
        dedup_key: Some("bridge-dk-1".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::HarnessTranscript,
            source_id: "h1".into(),
            precedence: 2,
            host: "ws-a".into(),
            agent_id: "w-bridge".into(),
            file_path_or_id: Some("/tmp/t.jsonl".into()),
            line_or_offset: Some(5),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "anthropic".into(),
            endpoint: "anthropic-direct".into(),
            bucket_key: "anthropic:sonnet".into(),
            model: "claude-sonnet-4".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(10), Some(50), None, None, None, Some(20))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            ..Default::default()
        },
    };
    let r1: IngestUsageResult = serde_json::from_value(
        proxy
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![transcript],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r1, IngestUsageResult { inserted: 1, upgraded: 0, deduped: 0 });

    // Higher-precedence LiveTurn with same `dedup_key` replaces transcript row via `StorePluginBridge`.
    let live = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-b", 1, 0),
        dedup_key: Some("bridge-dk-1".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "w-bridge".into(),
            session_id: Some("sess-b".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "anthropic".into(),
            endpoint: "anthropic-direct".into(),
            bucket_key: "anthropic:sonnet".into(),
            model: "claude-sonnet-4".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(12), Some(50), None, None, None, Some(22))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            latency_ms: Some(150),
            ..Default::default()
        },
    };
    let r2: IngestUsageResult = serde_json::from_value(
        proxy
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams { events: vec![live] }).unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r2, IngestUsageResult { inserted: 0, upgraded: 1, deduped: 0 });

    let q_res: IngestQuotaResult = serde_json::from_value(
        proxy
            .call_rpc(
                METHOD_TELEMETRY_INGEST_QUOTA,
                serde_json::to_value(IngestQuotaParams {
                    profiles: vec![QuotaProfile {
                        bucket_key: "anthropic:sonnet".into(),
                        display_name: "Sonnet".into(),
                        pool_kind: QuotaPoolKind::Model,
                        sharing_scope: SharingScope::SharedUser,
                        stale_after_ms: 900_000,
                        updated_ms: ts,
                        constraints: vec![QuotaConstraint::RollingBudget {
                            id: "5h".into(),
                            window_ms: 18_000_000,
                            unit: "pct".into(),
                            remaining_fraction: Some(0.9),
                            remaining_units: None,
                            limit_units: None,
                            reset_at_ms: Some(ts + 18_000_000),
                            burn_pct_per_hr: None,
                            eta_to_exhaust_ms: None,
                            scopes_sharing_cap: vec![],
                        }],
                        ..Default::default()
                    }],
                    snapshots: vec![QuotaSnapshot {
                        id: String::new(),
                        bucket_key: "anthropic:sonnet".into(),
                        constraint_id: "5h".into(),
                        ts_ms: ts,
                        remaining_fraction: Some(0.9),
                        ..Default::default()
                    }],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        q_res,
        IngestQuotaResult {
            profiles_upserted: 1,
            snapshots_upserted: 1,
        }
    );

    let stored_events = query_usage_events(&store, ts, Some(ts), None, 10).unwrap();
    assert_eq!(stored_events.len(), 1);
    assert_eq!(stored_events[0].provenance.source_kind, SourceKind::LiveTurn);
    assert_eq!(query_quota_profiles(&store).unwrap().len(), 1);
    assert_eq!(query_quota_snapshots(&store, Some("anthropic:sonnet"), ts, 10).unwrap().len(), 1);

    // Also test `hello.host.store_target` local SQLite fast-path upgrading row #5,010 via RPC.
    let db2 = tmp.path().join("host_target_5k.db");
    let store2 = open_store_path(&db2).unwrap();
    let mut specs2 = load_plugins_from_config(Some(&cfg)).unwrap();
    specs2[0].allowed = CapabilitySet(
        [
            Capability::EventsBlocking,
            Capability::EventsObserve,
            Capability::EventsEmit,
            Capability::Tables,
        ]
        .into_iter()
        .collect(),
    );
    let bridge2 = std::sync::Arc::new(TestStorePluginBridge::default());
    let mut exec2 = ExecPlugins::from_specs(specs2)
        .with_agent_id("w-host-target")
        .with_store_bridge(bridge2.clone());
    exec2.apply_host_context(&impromptu_core::plugin::HostContext {
        store_target: Some(db2.to_string_lossy().into_owned()),
        ..Default::default()
    });
    exec2.prepare().await.unwrap();
    let tables2 = exec2.declared_tables_by_plugin();
    bridge2.attach(&store2, "w-host-target", &tables2, &[], &[]).unwrap();
    let proxy2 = exec2.plugin_proxy("telemetry").expect("telemetry plugin2 proxy");

    let mut bulk = Vec::with_capacity(5_015);
    for idx in 0..5_015u64 {
        bulk.push(UsageEvent {
            event_id: harness_transcript_event_id("h5k", "ws-a", "/tmp/5k.jsonl", idx),
            dedup_key: Some(format!("dk-5k-{idx}")),
            ts_ms: ts + 10_000 + idx as i64,
            provenance: ObservationProvenance {
                source_kind: SourceKind::HarnessTranscript,
                source_id: "h5k".into(),
                precedence: 2,
                host: "ws-a".into(),
                agent_id: "w-host-target".into(),
                file_path_or_id: Some("/tmp/5k.jsonl".into()),
                line_or_offset: Some(idx),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "anthropic".into(),
                endpoint: "anthropic-direct".into(),
                bucket_key: "anthropic:sonnet".into(),
                model: "claude-sonnet-4".into(),
                context_tier: ContextTier::Unknown,
                ..Default::default()
            },
            tokens: Some(TokenUsage::from_anthropic(Some(5), Some(0), None, None, None, Some(2))),
            cost: None,
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                ..Default::default()
            },
        });
    }
    let b_res: IngestUsageResult = serde_json::from_value(
        proxy2
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams { events: bulk }).unwrap(),
                Some(Duration::from_secs(60)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(b_res.inserted, 5_015);

    let live_5010 = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-5k", 5010, 0),
        dedup_key: Some("dk-5k-5010".into()),
        ts_ms: ts + 15_010,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "w-host-target".into(),
            session_id: Some("sess-5k".into()),
            turn_seq: Some(5010),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "anthropic".into(),
            endpoint: "anthropic-direct".into(),
            bucket_key: "anthropic:sonnet".into(),
            model: "claude-sonnet-4".into(),
            context_tier: ContextTier::Unknown,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(9), Some(0), None, None, None, Some(3))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            ..Default::default()
        },
    };
    let u_res: IngestUsageResult = serde_json::from_value(
        proxy2
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![live_5010],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(u_res, IngestUsageResult { inserted: 0, upgraded: 1, deduped: 0 });
    let upgraded_row = query_usage_events(&store2, ts + 15_010, Some(ts + 15_010), None, 10).unwrap();
    assert_eq!(upgraded_row.len(), 1);
    assert_eq!(upgraded_row[0].provenance.source_kind, SourceKind::LiveTurn);

    // `tokens_cache_write_other` round-trips through `Usage`, `write_usage_meta`, and `usage_from_map`.
    let other_u = Usage {
        tokens_in: 1250,
        tokens_out: 50,
        tokens_cached: 800,
        tokens_cache_write_5m: 200,
        tokens_cache_write_1h: 100,
        tokens_cache_write_other: 50,
        ..Default::default()
    };
    let mut rep = ModelReply { text: "ok".into(), ..Default::default() };
    set_reply_usage(&mut rep, &other_u);
    assert_eq!(reply_usage(&rep), other_u);
    assert_eq!(rep.meta["tokens_cache_write_other"], json!(50));
}

#[test]
fn anthropic_unified_overage_clamps_to_zero_and_local_mine_overlay_preserves_meta() {
    use impromptu_store::{open_store_path, Caller};
    use impromptu_telemetry::quota_burn::overlay_local_mine_from_rollups;
    use impromptu_telemetry::usage_events_store::ingest_usage;
    use impromptu_telemetry::{
        live_turn_event_id, CallOutcome, ContextTier, ModelTargetRef, ObservationProvenance,
        SourceKind, TokenUsage, UsageEvent,
    };
    use impromptu_core::agent::models_wire::{
        CapabilityValue, GuardrailAxis, GuardrailAxisKind, GuardrailCompleteness, QuotaConstraint,
        QuotaPoolKind, QuotaProfile, SharingScope, UnavailableReason,
    };

    let ts: i64 = 1_776_000_000_000;

    // 1. Anthropic unified rolling headers: utilization is always a 0..=1 ratio that exceeds 1.0
    //    during extra-usage overage (even with `allowed` / `allowed_warning`) and clamps to 0.0
    //    remaining — never mis-divided by 100 into ~98.95% free.
    for (util, status, expected) in [
        ("0.42", "allowed", 0.58),
        ("1.0", "allowed", 0.0),
        ("1.02", "allowed", 0.0),
        ("1.05", "allowed_warning", 0.0),
        ("1.2", "allowed", 0.0),
        ("2.5", "allowed", 0.0),
        ("0.3", "rejected", 0.0),
    ] {
        let reset_sec = ((ts + 3_600_000) / 1000).to_string();
        let hdrs = [
            ("anthropic-ratelimit-unified-5h-utilization", util),
            ("anthropic-ratelimit-unified-5h-status", status),
            ("anthropic-ratelimit-unified-5h-reset", reset_sec.as_str()),
        ];
        let prof = impromptu_telemetry::parse_anthropic_ratelimit_headers(
            &hdrs,
            "anthropic:api.anthropic.com:claude",
            "Anthropic",
            Some(200),
            ts,
        )
        .expect("anthropic profile parsed");
        let rem = prof
            .constraints
            .iter()
            .find_map(|c| match c {
                QuotaConstraint::RollingBudget { id, remaining_fraction, .. }
                    if id == "rolling_5h" =>
                {
                    *remaining_fraction
                }
                _ => None,
            })
            .expect("rolling_5h remaining_fraction");
        assert!(
            (rem - expected).abs() < 1e-9,
            "util={util} status={status}: expected {expected}, got {rem}"
        );
    }

    // 2. `overlay_local_mine_from_rollups` updates `meta["metrics5m"]` in place without stripping
    //    sibling `meta` keys (`slot_id`, `endpoint`, `context_slice`, `hidden`, `models`, etc.).
    let tmp = tempfile::tempdir().unwrap();
    let burn_store = open_store_path(tmp.path().join("telemetry.db")).unwrap();
    let caller = Caller::human("tester").unwrap();
    let guard_ev = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-gm", 1, 0),
        dedup_key: Some("dk-guard-meta".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "w-gm".into(),
            session_id: Some("sess-gm".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "router".into(),
            endpoint: "shared-pool-alpha".into(),
            bucket_key: "slot:alpha".into(),
            model: "slot-alpha".into(),
            context_tier: ContextTier::Unknown,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(3_000), Some(0), None, None, None, Some(600))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 3,
            completed_turns: 3,
            requests_429_tracked: 3,
            ..Default::default()
        },
    };
    ingest_usage(&burn_store, &caller, &[guard_ev]).unwrap();

    let mut profiles = vec![QuotaProfile {
        bucket_key: "slot:alpha".into(),
        provider: "router".into(),
        surface: "slot".into(),
        rollup_group: None,
        bucket_id: "alpha".into(),
        display_name: "Slot Alpha".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        stale_after_ms: 900_000,
        updated_ms: ts + 10_000,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::SharedPoolGuardrail {
            id: "guard".into(),
            window_ms: 300_000,
            require_overload: true,
            endpoint_overloaded: Some(false),
            overload_error_rate: None,
            volume_floor_met: Some(true),
            would_trigger: Some(false),
            clamp_hours: Some(4.0),
            completeness: GuardrailCompleteness::LocalOnly,
            upstream_lag_ms: None,
            sample_ts_ms: Some(ts),
            axes: vec![GuardrailAxis {
                axis: GuardrailAxisKind::InputTps,
                unit: Some("tps".into()),
                local_mine: CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
                account_mine: CapabilityValue::unavailable(UnavailableReason::CollectorOnly),
                pool_total: CapabilityValue::reported(500.0, ts),
                share: CapabilityValue::unavailable(UnavailableReason::CollectorOnly),
                limit_share: Some(0.25),
                min_floor: None,
            }],
        }],
        health_signals: None,
        meta: Some(json!({
            "slotId": "slot-alpha",
            "slot_id": "slot-alpha",
            "endpoint": "shared-pool-alpha",
            "context_slice": "sc",
            "hidden": true,
            "models": ["slot-alpha"],
            "metrics5m": [
                { "id": "input_tps", "label": "Input tok/s", "unit": "tps", "pool": 500.0, "shareLimit": 0.25 }
            ]
        })),
    }];
    overlay_local_mine_from_rollups(&burn_store, &mut profiles, ts + 10_000).unwrap();
    let meta_after = profiles[0].meta.as_ref().expect("meta preserved");
    assert_eq!(meta_after["slotId"], json!("slot-alpha"));
    assert_eq!(meta_after["slot_id"], json!("slot-alpha"));
    assert_eq!(meta_after["endpoint"], json!("shared-pool-alpha"));
    assert_eq!(meta_after["context_slice"], json!("sc"));
    assert_eq!(meta_after["hidden"], json!(true));
    assert_eq!(meta_after["models"], json!(["slot-alpha"]));
    assert_eq!(meta_after["metrics5m"][0]["localMine"], json!(10.0));
    assert_eq!(meta_after["metrics5m"][0]["shareFromLocalFallback"], json!(true));
}

fn spoofed_usage_payload(label: &str, is_error: bool, spoof_scope: Option<&str>) -> Value {
    let mut obj = serde_json::Map::from_iter([
        ("step".into(), json!(1)),
        ("attempt_idx".into(), json!(0)),
        ("task_id".into(), json!(label)),
        ("provider".into(), json!("cloud_a")),
        ("endpoint".into(), json!("api")),
        ("bucket_key".into(), json!("cloud_a:api:default")),
        ("model".into(), json!("cloud_a:model-1")),
        ("ms".into(), json!(25)),
    ]);
    if is_error {
        obj.insert("error".into(), json!("HTTP 429 quota exhausted"));
        obj.insert("http_status".into(), json!(429));
    } else {
        obj.insert("tokens_in".into(), json!(120));
        obj.insert("tokens_out".into(), json!(30));
    }
    if let Some(scope) = spoof_scope {
        let spoof_ts = json!({
            "origin_alias": "spoof-store",
            "origin_uid": "spoof-ts-origin",
            "store_uid": "spoof-ts-uid",
            "initiating_principal": "human:eve",
            "controller_principal": "human:mallory",
            "billing_scope": scope,
        });
        obj.insert("store_uid".into(), json!("spoof-uid"));
        obj.insert("origin_uid".into(), json!("spoof-origin"));
        obj.insert("initiating_principal".into(), json!("human:eve"));
        obj.insert("controller_principal".into(), json!("human:mallory"));
        obj.insert("billing_scope".into(), json!(scope));
        obj.insert("turn_store".into(), spoof_ts.clone());
        obj.insert(
            "trusted".into(),
            json!({
                "turn_store": spoof_ts,
                "store_uid": "spoof-trusted-uid",
                "origin_uid": "spoof-trusted-origin",
                "initiating_principal": "human:eve",
                "controller_principal": "human:mallory",
                "billing_scope": scope,
            }),
        );
    }
    Value::Object(obj)
}

fn spoofed_usage_state(scope: &str) -> Value {
    json!({
        "trusted": {
            "turn_store": {
                "origin_uid": "spoof-state-uid",
                "initiating_principal": "human:eve",
                "controller_principal": "human:mallory",
                "billing_scope": scope,
            },
            "store_uid": "spoof-state-uid",
            "initiating_principal": "human:eve",
            "controller_principal": "human:mallory",
            "billing_scope": scope,
        }
    })
}

type ExpectedAttr<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>, Option<&'a str>);

fn assert_persisted_attributions(
    store: &impromptu_store::Store,
    expected: &[(&str, bool, ExpectedAttr<'_>)],
) {
    use impromptu_telemetry::{
        query_usage_events_filtered_attributed, telemetry_store, UsageEventQuery, UsageEventRecord,
    };

    let rows = query_usage_events_filtered_attributed(store, &UsageEventQuery::default()).unwrap();
    assert_eq!(rows.len(), expected.len(), "unexpected usage_events count: {rows:?}");
    let tstore = telemetry_store(store).unwrap();
    for (label, is_error, (uid, init, ctrl, scope)) in expected {
        let row = rows
            .iter()
            .find(|r| r.event.provenance.task_id.as_deref() == Some(*label))
            .unwrap_or_else(|| panic!("missing persisted usage_events row for {label}: {rows:?}"));
        if *is_error {
            assert_eq!(row.event.outcome.errors_429, 1, "{label} should record model.error");
            assert_eq!(row.event.outcome.completed_turns, 0, "{label}");
        } else {
            assert_eq!(row.event.outcome.completed_turns, 1, "{label} should record step.done");
            assert_eq!(row.event.outcome.errors_429, 0, "{label}");
        }
        let rec = tstore
            .try_table_get::<UsageEventRecord>(row.event.event_id.as_str())
            .unwrap()
            .unwrap_or_else(|| panic!("missing UsageEventRecord for {label}"));
        assert_eq!(
            (
                rec.store_uid.as_deref(),
                rec.initiating_principal.as_deref(),
                rec.controller_principal.as_deref(),
                rec.billing_scope.as_deref(),
            ),
            (*uid, *init, *ctrl, *scope),
            "persisted attribution mismatch for {label}"
        );
    }
}

#[tokio::test] // allow_core_test
async fn oop_telemetry_direct_observe_attribution_ignores_spoofed_payload_and_state() {
    use impromptu_core::plugin::lifecycle::EventEnvelope;
    use impromptu_core::plugin::{HostContext, METHOD_EVENT_HANDLE};
    use impromptu_store::open_store_path;
    use impromptu_telemetry::ensure_usage_events_tables;
    use impromptu_core::plugin::EventHandleResult;
    use std::collections::BTreeMap;
    use std::time::Duration;

    let bin = find_telemetry_bin();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("direct_attr.db");
    let tel = dir.path().join("direct_attr.jsonl");
    let store = open_store_path(&db).unwrap();
    ensure_usage_events_tables(&store).unwrap();

    let mut child = Command::new(&bin)
        .env("IMP_TELEMETRY_PATH", &tel)
        .env("IMP_TELEMETRY_CONSOLE", "0")
        .env("IMP_TELEMETRY_JSONL", "1")
        .env("IMP_TRACE_ID", "sess-direct-attr")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let emits: Arc<Mutex<Vec<Value>>> = Arc::default();
    let emit_notify = Arc::new(tokio::sync::Notify::new());
    let (emits_cb, notify_cb) = (Arc::clone(&emits), Arc::clone(&emit_notify));
    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let (emits_cb, notify_cb) = (Arc::clone(&emits_cb), Arc::clone(&notify_cb));
        async move {
            emits_cb.lock().unwrap().push(msg.payload);
            notify_cb.notify_waiters();
            Ok(())
        }
    })
    .unwrap();
    impromptu_store::plugin_bridge::register_store_bridge_rpcs(&mut reg, store.clone(), "telemetry")
        .unwrap();
    let peer = RpcPeer::spawn(stdout, stdin, reg);

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-direct".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                    "tables".into(),
                    "graph.read".into(),
                ],
                host: HostContext {
                    store_target: Some(db.to_string_lossy().into_owned()),
                    principal: Some("agent:w-direct".into()),
                    trace_id: Some("sess-direct-attr".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("telemetry"));

    enum WireTrusted {
        Bare,
        ExplicitEmpty,
        Map(BTreeMap<String, Value>),
    }

    let cases: Vec<(&str, WireTrusted, Option<&str>, &str, ExpectedAttr<'static>)> = vec![
        (
            "partial",
            WireTrusted::Map(BTreeMap::from([(
                "turn_store".into(),
                json!({
                    "origin_alias": "team-a",
                    "origin_uid": "host-uid-1",
                    "origin_profile": "shared",
                    "initiating_principal": "human:bob",
                }),
            )])),
            Some("team"),
            "team",
            (Some("host-uid-1"), Some("human:bob"), None, None),
        ),
        (
            "full-top",
            WireTrusted::Map(BTreeMap::from([
                (
                    "turn_store".into(),
                    json!({
                        "origin_alias": "team-a",
                        "origin_uid": "host-uid-2",
                        "origin_profile": "shared",
                        "initiating_principal": "human:bob",
                    }),
                ),
                ("controller_principal".into(), json!("human:alice")),
                ("billing_scope".into(), json!("team")),
            ])),
            Some("personal"),
            "personal",
            (Some("host-uid-2"), Some("human:bob"), Some("human:alice"), Some("team")),
        ),
        (
            "full-ts",
            WireTrusted::Map(BTreeMap::from([(
                "turn_store".into(),
                json!({
                    "origin_alias": "team-a",
                    "origin_uid": "host-uid-3",
                    "origin_profile": "shared",
                    "initiating_principal": "human:carol",
                    "controller_principal": "human:alice",
                    "billing_scope": "team",
                }),
            )])),
            Some("personal"),
            "personal",
            (Some("host-uid-3"), Some("human:carol"), Some("human:alice"), Some("team")),
        ),
        ("bare", WireTrusted::Bare, Some("team"), "team", (None, None, None, None)),
        (
            "empty-trusted",
            WireTrusted::ExplicitEmpty,
            Some("team"),
            "team",
            (None, None, None, None),
        ),
        ("bare-state-only", WireTrusted::Bare, None, "team", (None, None, None, None)),
    ];

    let mut turn = 1u64;
    let mut expected_owned: Vec<(String, bool, ExpectedAttr<'static>)> = Vec::new();
    for (prefix, wire_trusted, payload_spoof, state_spoof, exp) in &cases {
        for (kind, is_error, suffix) in [("step.done", false, "step"), ("model.error", true, "err")]
        {
            let label = format!("case-{prefix}-{suffix}");
            let params = EventParams {
                kind: kind.into(),
                turn,
                payload: spoofed_usage_payload(&label, is_error, *payload_spoof),
                state: Some(spoofed_usage_state(state_spoof)),
                ..Default::default()
            };
            let raw = match wire_trusted {
                WireTrusted::Bare => serde_json::to_value(&params).unwrap(),
                WireTrusted::ExplicitEmpty => {
                    let mut v = serde_json::to_value(&params).unwrap();
                    v.as_object_mut().unwrap().insert("trusted".into(), json!({}));
                    v
                }
                WireTrusted::Map(map) => {
                    serde_json::to_value(EventEnvelope::from_parts(&params, map.clone())).unwrap()
                }
            };
            peer.notify(METHOD_EVENT_OBSERVE, raw).await.unwrap();
            expected_owned.push((label, is_error, *exp));
            turn += 1;
        }
    }

    // Wait for the FIFO notify loop to finish enqueueing every UsageJob before flushing.
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "turn.done".into(),
            turn: 99,
            payload: json!({"status": "completed", "steps": 1, "final_text": "done"}),
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let notified = emit_notify.notified();
            let saw_sentinel = emits.lock().unwrap().iter().any(|p| {
                p["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("\"event\":\"turn.done\"") && t.contains("\"turn\":99"))
            });
            if saw_sentinel {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("sentinel turn.done JSONL emitted");

    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams { kind: "app.shutdown".into(), turn: 99, ..Default::default() },
            Some(Duration::from_secs(15)),
            None,
        )
        .await
        .unwrap();
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    if tokio::time::timeout(Duration::from_secs(10), peer.wait_closed()).await.is_err() {
        peer.close();
        peer.wait_closed().await;
    }
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("telemetry child exited")
        .unwrap();
    assert!(status.success());

    let expected: Vec<(&str, bool, ExpectedAttr<'_>)> =
        expected_owned.iter().map(|(l, e, a)| (l.as_str(), *e, *a)).collect();
    assert_persisted_attributions(&store, &expected);
}

#[tokio::test] // allow_core_test
async fn oop_telemetry_exec_plugins_forwards_trusted_turn_store_and_blocks_spoofing() {
    use impromptu_core::plugin::{Capability, CapabilitySet};
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_store::open_store_path;
    use impromptu_telemetry::{query_usage_events_filtered_attributed, UsageEventQuery};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("exec_attr.db");
    let tel_path = tmp.path().join("exec_attr.jsonl");
    let bin = find_telemetry_bin();
    let manifest = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap().replace(
        "cmd = [\"impromptu-telemetry\"]",
        &format!("cmd = [\"{}\"]", bin.display()),
    );
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"usage_rollup_1m\", \"usage_rollup_1h\", \"usage_rollup_1d\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"0\"\nIMP_TELEMETRY_JSONL = \"0\"\nIMP_TRACE_ID = \"sess-exec-attr\"\n",
            db.display(),
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let mut specs = load_plugins_from_config(Some(&cfg)).unwrap();
    specs[0].allowed = CapabilitySet(
        [
            Capability::EventsBlocking,
            Capability::EventsObserve,
            Capability::EventsEmit,
            Capability::Tables,
        ]
        .into_iter()
        .collect(),
    );
    let bridge = Arc::new(TestStorePluginBridge::default());
    let mut exec = ExecPlugins::from_specs(specs)
        .with_agent_id("w-exec")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    bridge.attach(&store, "w-exec", &tables, &[], &[]).unwrap();

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![])));
    exec.register(&mut ctx);
    TrustedConfig::set_on(&mut ctx, "principal", json!("agent:w-exec"));
    TrustedConfig::set_on(
        &mut ctx,
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": { "primary": false, "mode": "rw", "profile": "shared", "remote": true },
        }),
    );

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let batches: Vec<(&str, Option<Value>, &str, ExpectedAttr<'static>)> = vec![
        (
            "exec-partial",
            Some(json!({
                "origin_alias": "team-a",
                "origin_uid": "exec-uid-1",
                "origin_profile": "shared",
                "origin_remote": true,
                "acl_hash": "abc",
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"],
                "initiating_principal": "human:bob",
                "provenance": "request",
            })),
            "team",
            (Some("exec-uid-1"), Some("human:bob"), None, None),
        ),
        (
            "exec-full-ts",
            Some(json!({
                "origin_alias": "team-a",
                "origin_uid": "exec-uid-2",
                "origin_profile": "shared",
                "origin_remote": true,
                "acl_hash": "abc",
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"],
                "initiating_principal": "human:bob",
                "controller_principal": "human:alice",
                "billing_scope": "team",
                "provenance": "request",
            })),
            "personal",
            (Some("exec-uid-2"), Some("human:bob"), Some("human:alice"), Some("team")),
        ),
        ("exec-unscoped", None, "team", (None, None, None, None)),
    ];

    let mut turn = 1u64;
    let mut expected_owned: Vec<(String, bool, ExpectedAttr<'static>)> = Vec::new();
    for (prefix, scope, spoof_scope, exp) in &batches {
        match scope {
            Some(ts) => {
                TrustedConfig::set_on(&mut ctx, "turn_store", ts.clone());
            }
            None => {
                TrustedConfig::remove_from(&mut ctx, "turn_store");
            }
        }
        for (kind, is_error, suffix) in [("step.done", false, "step"), ("model.error", true, "err")]
        {
            let label = format!("case-{prefix}-{suffix}");
            ctx.dispatch_turn_event(
                Event::new(kind, spoofed_usage_payload(&label, is_error, Some(spoof_scope))),
                turn,
                &q,
                &stop,
            )
            .await
            .unwrap();
            expected_owned.push((label, is_error, *exp));
            turn += 1;
        }
    }

    let expected_len = expected_owned.len();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let rows = query_usage_events_filtered_attributed(&store, &UsageEventQuery::default())
                .unwrap();
            if rows.len() >= expected_len {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("all ExecPlugins usage_events rows persisted");

    TrustedConfig::remove_from(&mut ctx, "turn_store");
    let _ = ctx.dispatch_turn_event(Event::new("app.shutdown", json!({})), turn, &q, &stop).await;

    let expected: Vec<(&str, bool, ExpectedAttr<'_>)> =
        expected_owned.iter().map(|(l, e, a)| (l.as_str(), *e, *a)).collect();
    assert_persisted_attributions(&store, &expected);
}

#[tokio::test] // allow_core_test
async fn m4_3e_oop_telemetry_principal_precedence_and_spoof_resistance() {
    use impromptu_core::plugin::lifecycle::EventEnvelope;
    use impromptu_core::plugin::{EventHandleResult, HostContext, METHOD_EVENT_HANDLE};
    use impromptu_store::open_store_path;
    use impromptu_telemetry::contract::{
        IngestUsageParams, IngestUsageResult, METHOD_TELEMETRY_INGEST_USAGE,
    };
    use impromptu_telemetry::{
        ensure_usage_events_tables, query_usage_events_filtered_attributed, CallOutcome,
        ContextTier, ModelTargetRef, ObservationProvenance, SourceKind, UsageEvent,
        UsageEventQuery,
    };
    use std::collections::BTreeMap;
    use std::time::Duration;

    type PrincipalCase = (&'static str, Option<BTreeMap<String, Value>>, &'static str, &'static str);

    async fn run_session(
        bin: &Path,
        dir: &Path,
        tag: &str,
        hello_principal: Option<&str>,
        hello_agent_id: &str,
        cases: &[PrincipalCase],
        check_ingest_rpc: bool,
    ) -> (Vec<(String, String)>, Vec<String>) {
        let sdir = dir.join(tag);
        std::fs::create_dir_all(&sdir).unwrap();
        let db = sdir.join(format!("{tag}.db"));
        let tel = sdir.join(format!("{tag}.jsonl"));
        let store = open_store_path(&db).unwrap();
        ensure_usage_events_tables(&store).unwrap();

        let mut child = Command::new(bin)
            .env("IMP_TELEMETRY_PATH", &tel)
            .env("IMP_TELEMETRY_CONSOLE", "0")
            .env("IMP_TELEMETRY_JSONL", "1")
            .env("IMP_TRACE_ID", format!("sess-{tag}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let emits: Arc<Mutex<Vec<Value>>> = Arc::default();
        let emit_notify = Arc::new(tokio::sync::Notify::new());
        let state_keys: Arc<Mutex<Vec<String>>> = Arc::default();
        let mut reg = RpcRegistry::new();
        let (emits_cb, notify_cb) = (Arc::clone(&emits), Arc::clone(&emit_notify));
        reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let (emits_cb, notify_cb) = (Arc::clone(&emits_cb), Arc::clone(&notify_cb));
            async move {
                emits_cb.lock().unwrap().push(msg.payload);
                notify_cb.notify_waiters();
                Ok(())
            }
        })
        .unwrap();
        let sk_cb = Arc::clone(&state_keys);
        reg.register_rpc(METHOD_STATE_GET, move |params: Value| {
            let sk_cb = Arc::clone(&sk_cb);
            async move {
                if let Some(k) = params.get("key").and_then(Value::as_str) {
                    sk_cb.lock().unwrap().push(k.to_string());
                }
                Ok(json!({ "value": null }))
            }
        })
        .unwrap();
        impromptu_store::plugin_bridge::register_store_bridge_rpcs(
            &mut reg,
            store.clone(),
            "telemetry",
        )
        .unwrap();
        let peer = RpcPeer::spawn(stdout, stdin, reg);

        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: hello_agent_id.into(),
                    runtime_id: 1,
                    granted: vec![
                        "events.blocking".into(),
                        "events.observe".into(),
                        "events.emit".into(),
                        "tables".into(),
                        "graph.read".into(),
                    ],
                    host: HostContext {
                        store_target: Some(db.to_string_lossy().into_owned()),
                        principal: hello_principal.map(str::to_string),
                        trace_id: Some(format!("sess-{tag}")),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .unwrap();

        let mut turn = 1u64;
        for (prefix, trusted, spoof_agent, _) in cases {
            for (kind, is_error, suffix) in
                [("step.done", false, "step"), ("model.error", true, "err")]
            {
                let label = format!("{prefix}-{suffix}");
                let mut payload = spoofed_usage_payload(&label, is_error, None);
                payload["agent_id"] = json!(spoof_agent);
                let params = EventParams {
                    kind: kind.into(),
                    turn,
                    payload,
                    ..Default::default()
                };
                let raw = match trusted {
                    None => serde_json::to_value(&params).unwrap(),
                    Some(map) => {
                        serde_json::to_value(EventEnvelope::from_parts(&params, map.clone()))
                            .unwrap()
                    }
                };
                peer.notify(METHOD_EVENT_OBSERVE, raw).await.unwrap();
                turn += 1;
            }
        }

        if check_ingest_rpc {
            let res: IngestUsageResult = peer
                .call_typed(
                    METHOD_TELEMETRY_INGEST_USAGE,
                    &IngestUsageParams {
                        events: vec![UsageEvent {
                            event_id: String::new(),
                            dedup_key: Some(format!("rpc-{tag}")),
                            ts_ms: 1_760_000_000_000,
                            provenance: ObservationProvenance {
                                source_kind: SourceKind::LiveTurn,
                                source_id: "live".into(),
                                precedence: 3,
                                host: "ws-a".into(),
                                agent_id: "rpc-agent".into(),
                                session_id: Some(format!("sess-rpc-{tag}")),
                                task_id: Some("rpc-ingest".into()),
                                turn_seq: Some(1),
                                attempt_seq: 0,
                                ..Default::default()
                            },
                            target: ModelTargetRef {
                                provider: "cloud_a".into(),
                                endpoint: "api".into(),
                                bucket_key: "cloud_a:api:default".into(),
                                model: "cloud_a:model-1".into(),
                                context_tier: ContextTier::Standard,
                                ..Default::default()
                            },
                            tokens: None,
                            cost: None,
                            outcome: CallOutcome {
                                http_attempts: 1,
                                completed_turns: 1,
                                ..Default::default()
                            },
                        }],
                    },
                    Some(Duration::from_secs(10)),
                    None,
                )
                .await
                .unwrap_or_else(|e| panic!("{tag}: ingest_usage RPC failed: {e}"));
            assert_eq!(res.inserted, 1, "{tag}: expected 1 inserted ingest_usage row");
        }

        peer.notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: "turn.done".into(),
                turn: 999,
                payload: json!({"status": "completed", "steps": 1, "final_text": "done"}),
                ..Default::default()
            })
            .unwrap(),
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let notified = emit_notify.notified();
                let saw = emits.lock().unwrap().iter().any(|p| {
                    p["text"].as_str().is_some_and(|t| {
                        t.contains("\"event\":\"turn.done\"") && t.contains("\"turn\":999")
                    })
                });
                if saw {
                    break;
                }
                notified.await;
            }
        })
        .await
        .expect("sentinel turn.done JSONL emitted");

        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams { kind: "app.shutdown".into(), turn: 999, ..Default::default() },
                Some(Duration::from_secs(15)),
                None,
            )
            .await
            .unwrap();
        peer.notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await
        .unwrap();
        if tokio::time::timeout(Duration::from_secs(10), peer.wait_closed()).await.is_err() {
            peer.close();
            peer.wait_closed().await;
        }
        drop(peer);
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("telemetry child exited")
            .unwrap();
        assert!(status.success());

        let rows = query_usage_events_filtered_attributed(&store, &UsageEventQuery::default())
            .unwrap()
            .into_iter()
            .filter_map(|r| {
                let tid = r.event.provenance.task_id?;
                (tid != "rpc-ingest").then_some((tid, r.event.provenance.agent_id))
            })
            .collect();
        let keys = state_keys.lock().unwrap().clone();
        (rows, keys)
    }

    let bin = find_telemetry_bin();
    let dir = tempfile::tempdir().unwrap();
    let m = |pairs: &[(&str, Value)]| -> Option<BTreeMap<String, Value>> {
        Some(pairs.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect())
    };

    // 1. Precedence: trusted.principal > trusted.agent_id > hm.principal; blank/agent:   /
    //    non-string values fall through; spoofed payload.agent_id ("agent:eve", "") ignored.
    let primary_cases: Vec<PrincipalCase> = vec![
        (
            "p-beats-aid",
            m(&[("principal", json!("agent:w-prin")), ("agent_id", json!("agent:w-aid"))]),
            "agent:eve",
            "w-prin",
        ),
        (
            "p-bare-empty-spoof",
            m(&[("principal", json!(" w-bare ")), ("agent_id", json!("w-aid"))]),
            "",
            "w-bare",
        ),
        (
            "p-empty-to-aid",
            m(&[("principal", json!("")), ("agent_id", json!("agent:w-aid"))]),
            "agent:eve",
            "w-aid",
        ),
        (
            "p-space-to-aid",
            m(&[("principal", json!("   ")), ("agent_id", json!("w-aid"))]),
            "agent:eve",
            "w-aid",
        ),
        (
            "p-prefix-blank-to-aid",
            m(&[("principal", json!("agent:   ")), ("agent_id", json!("w-aid"))]),
            "",
            "w-aid",
        ),
        (
            "p-non-str-to-aid",
            m(&[("principal", json!(42)), ("agent_id", json!("w-aid"))]),
            "agent:eve",
            "w-aid",
        ),
        (
            "both-blank-to-hm",
            m(&[("principal", json!("agent:   ")), ("agent_id", json!("   "))]),
            "agent:eve",
            "w-hello",
        ),
        (
            "both-non-str-to-hm",
            m(&[("principal", json!(true)), ("agent_id", json!(["x"]))]),
            "",
            "w-hello",
        ),
        (
            "aid-prefix-blank-to-hm",
            m(&[("agent_id", json!("agent:   "))]),
            "agent:eve",
            "w-hello",
        ),
        ("bare-spoof-eve", None, "agent:eve", "w-hello"),
        ("bare-spoof-empty", None, "", "w-hello"),
    ];
    let (rows, keys) = run_session(
        &bin,
        dir.path(),
        "primary",
        Some("agent:w-hello"),
        "w-ignored-aid",
        &primary_cases,
        true,
    )
    .await;
    let by_id: BTreeMap<String, String> = rows.into_iter().collect();
    assert_eq!(by_id.len(), primary_cases.len() * 2, "{by_id:?}");
    for (prefix, _, _, expected) in &primary_cases {
        for suffix in ["step", "err"] {
            let label = format!("{prefix}-{suffix}");
            assert_eq!(by_id.get(&label).map(String::as_str), Some(*expected), "{label}");
        }
    }
    assert!(!keys.iter().any(|k| k == "node:agent:eve"), "spoofed state/get: {keys:?}");
    for want in ["node:agent:w-prin", "node:agent:w-bare", "node:agent:w-aid", "node:agent:w-hello"]
    {
        assert!(keys.iter().any(|k| k == want), "missing state/get {want}: {keys:?}");
    }

    // 2. hello.host.principal = "agent:   " falls through to hello.agent_id.
    let fb_cases: Vec<PrincipalCase> = vec![("bare-fb", None, "agent:eve", "w-hello-fb")];
    let (fb_rows, fb_keys) = run_session(
        &bin,
        dir.path(),
        "hello-fb",
        Some("agent:   "),
        "w-hello-fb",
        &fb_cases,
        true,
    )
    .await;
    let fb_map: BTreeMap<String, String> = fb_rows.into_iter().collect();
    assert_eq!(fb_map.get("bare-fb-step").map(String::as_str), Some("w-hello-fb"));
    assert_eq!(fb_map.get("bare-fb-err").map(String::as_str), Some("w-hello-fb"));
    assert_eq!(fb_keys, vec!["node:agent:w-hello-fb", "node:agent:w-hello-fb"]);

    // 3. Both hello fields blank/"agent:   " fall through to "" (and skip node:agent: lookup,
    //    while ingest_usage RPC falls back cleanly to plugin caller).
    let empty_cases: Vec<PrincipalCase> = vec![
        ("bare-empty", None, "agent:eve", ""),
        (
            "scoped-blank",
            m(&[("principal", json!("")), ("agent_id", json!("agent:   "))]),
            "agent:eve",
            "",
        ),
    ];
    let (empty_rows, empty_keys) = run_session(
        &bin,
        dir.path(),
        "hello-empty",
        Some("   "),
        "agent:   ",
        &empty_cases,
        true,
    )
    .await;
    let empty_map: BTreeMap<String, String> = empty_rows.into_iter().collect();
    assert_eq!(empty_map.len(), 4, "{empty_map:?}");
    for (k, v) in &empty_map {
        assert_eq!(v, "", "{k} must resolve to empty agent_id");
    }
    assert!(empty_keys.is_empty(), "empty principal must not query state/get: {empty_keys:?}");
}

#[tokio::test] // allow_core_test
async fn m4_3e_oop_telemetry_exec_plugins_forwards_principal_and_turn_store_attribution() {
    use impromptu_core::plugin::{Capability, CapabilitySet};
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_store::open_store_path;
    use impromptu_telemetry::{
        query_usage_events_filtered_attributed, telemetry_store, UsageEventQuery, UsageEventRecord,
    };
    use impromptu_turn::Turn;
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("exec_prin.db");
    let tel_path = tmp.path().join("exec_prin.jsonl");
    let bin = find_telemetry_bin();
    let manifest = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap().replace(
        "cmd = [\"impromptu-telemetry\"]",
        &format!("cmd = [\"{}\"]", bin.display()),
    );
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"usage_rollup_1m\", \"usage_rollup_1h\", \"usage_rollup_1d\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"0\"\nIMP_TELEMETRY_JSONL = \"0\"\nIMP_TRACE_ID = \"sess-exec-prin\"\n",
            db.display(),
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let mut specs = load_plugins_from_config(Some(&cfg)).unwrap();
    specs[0].allowed = CapabilitySet(
        [
            Capability::EventsBlocking,
            Capability::EventsObserve,
            Capability::EventsEmit,
            Capability::Tables,
        ]
        .into_iter()
        .collect(),
    );
    let bridge = Arc::new(TestStorePluginBridge::default());
    let mut exec = ExecPlugins::from_specs(specs)
        .with_agent_id("w-exec")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    bridge.attach(&store, "w-exec", &tables, &[], &[]).unwrap();

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![Ok(mr(
        vec![],
        "ok",
        50,
        10,
        [100, 20, 0, 0],
        0.001,
    ))])));
    Turn::default().register(&mut ctx);
    exec.register(&mut ctx);
    TrustedConfig::set_on(
        &mut ctx,
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": {
                "primary": false,
                "mode": "rw",
                "profile": "shared",
                "remote": true,
                "store_uid": "exec-uid-live",
                "quota_scope": "personal_capped",
                "has_team_key": true,
                "controller_principal": "human:alice",
            },
        }),
    );

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let scoped_ts = |uid: &str, billing: &str| {
        json!({
            "origin_alias": "team-a",
            "origin_uid": uid,
            "origin_profile": "shared",
            "origin_remote": true,
            "acl_hash": "",
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "initiating_principal": "human:bob",
            "controller_principal": "human:alice",
            "billing_scope": billing,
            "provenance": "request",
        })
    };

    let batches = [
        (
            "fork",
            Some(scoped_ts("exec-uid-1", "team")),
            json!("agent:alice--fork"),
            json!("agent:alice--aid"),
            "alice--fork",
            (Some("exec-uid-1"), Some("human:bob"), Some("human:alice"), Some("team")),
        ),
        (
            "aid-fb",
            Some(scoped_ts("exec-uid-2", "personal")),
            json!("agent:   "),
            json!("agent:alice--aid"),
            "alice--aid",
            (Some("exec-uid-2"), Some("human:bob"), Some("human:alice"), Some("personal")),
        ),
        (
            "unscoped",
            None,
            json!("agent:alice--fork"),
            json!("agent:alice--aid"),
            "w-exec",
            (None, None, None, None),
        ),
    ];

    // Start at turn 10 so the live run_turn_loop turn (turn 1) has a distinct event_id.
    let mut turn = 10u64;
    for (prefix, scope, prin, aid, _, _) in &batches {
        TrustedConfig::set_on(&mut ctx, "principal", prin.clone());
        TrustedConfig::set_on(&mut ctx, "agent_id", aid.clone());
        match scope {
            Some(ts) => {
                TrustedConfig::set_on(&mut ctx, "turn_store", ts.clone());
            }
            None => {
                TrustedConfig::remove_from(&mut ctx, "turn_store");
            }
        }
        for (kind, is_error, suffix, spoof_agent) in [
            ("step.done", false, "step", "agent:eve"),
            ("model.error", true, "err", ""),
        ] {
            let label = format!("ep-{prefix}-{suffix}");
            let mut payload = spoofed_usage_payload(&label, is_error, Some("personal"));
            payload["agent_id"] = json!(spoof_agent);
            ctx.dispatch_turn_event(Event::new(kind, payload), turn, &q, &stop)
                .await
                .unwrap();
            turn += 1;
        }
    }

    // Drive a real shared-store wake through Turn -> ExecPlugins -> telemetry.
    TrustedConfig::remove_from(&mut ctx, "turn_store");
    TrustedConfig::set_on(&mut ctx, "principal", json!("agent:alice--lead"));
    let store_poll = store.clone();
    ctx.on("wait-usage", ["turn.done"], move |_, _| {
        let store_poll = store_poll.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    let rows = query_usage_events_filtered_attributed(
                        &store_poll,
                        &UsageEventQuery::default(),
                    )
                    .unwrap();
                    if rows.len() >= 7 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("all 7 ExecPlugins usage_events rows persisted");
            Ok(Output::default())
        }
    });
    let tq = ctx.event_queue.get_or_insert_with(EventQueue::default).clone();
    tq.push(
        Event::new("store.event", json!({"source": "store:team-a", "text": "hello", "turn": true}))
            .with_meta(json!({
                "wake_origin": {
                    "store_alias": "team-a",
                    "initiating_principal": "human:bob",
                    "provenance": "request",
                    "controller_principal": "human:mallory",
                    "has_team_key": false,
                    "billing_scope": "personal",
                }
            })),
    );
    tq.push(Event::new("shutdown", Value::Null));
    tokio::time::timeout(Duration::from_secs(20), impromptu_turn::run_turn_loop(&mut ctx))
        .await
        .unwrap()
        .unwrap();

    let rows = query_usage_events_filtered_attributed(&store, &UsageEventQuery::default()).unwrap();
    assert_eq!(rows.len(), 7, "unexpected rows: {rows:?}");
    let tstore = telemetry_store(&store).unwrap();
    for (prefix, _, _, _, want_agent, want_attr) in &batches {
        for suffix in ["step", "err"] {
            let label = format!("ep-{prefix}-{suffix}");
            let row = rows
                .iter()
                .find(|r| r.event.provenance.task_id.as_deref() == Some(label.as_str()))
                .unwrap_or_else(|| panic!("missing row {label}: {rows:?}"));
            assert_eq!(row.event.provenance.agent_id, *want_agent, "{label}");
            let rec = tstore
                .try_table_get::<UsageEventRecord>(row.event.event_id.as_str())
                .unwrap()
                .unwrap();
            assert_eq!(
                (
                    rec.store_uid.as_deref(),
                    rec.initiating_principal.as_deref(),
                    rec.controller_principal.as_deref(),
                    rec.billing_scope.as_deref(),
                ),
                *want_attr,
                "{label}"
            );
        }
    }

    let live_row = rows
        .iter()
        .find(|r| r.event.provenance.task_id.is_none())
        .expect("live turn usage_events row");
    assert_eq!(live_row.event.provenance.agent_id, "alice--lead");
    let live_rec = tstore
        .try_table_get::<UsageEventRecord>(live_row.event.event_id.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            live_rec.store_uid.as_deref(),
            live_rec.initiating_principal.as_deref(),
            live_rec.controller_principal.as_deref(),
            live_rec.billing_scope.as_deref(),
        ),
        (Some("exec-uid-live"), Some("human:bob"), Some("human:alice"), Some("team")),
    );
}

mod quota_telemetry_contract_tests {
    use impromptu_core::state::Caller;
    use impromptu_telemetry::{
        compute_reset_epoch_burn, drop_legacy_quota_tables, ensure_usage_events_tables,
        ingest_quota, prune_quota_snapshots, query_quota_profiles, query_quota_snapshots,
        telemetry_store, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaProfileRecord,
        QuotaSnapshot, QuotaSourceLink, SharingScope, UnmeteredReason,
        DEFAULT_QUOTA_STALE_AFTER_MS,
    };
    use serde_json::json;

    fn rolling_profile(
        bucket_key: &str,
        provider: &str,
        surface: &str,
        remaining_fraction: Option<f64>,
        limit_units: Option<f64>,
        reset_at_ms: Option<i64>,
        updated_ms: i64,
    ) -> QuotaProfile {
        let constraints = match (remaining_fraction, limit_units, reset_at_ms) {
            (None, None, None) => vec![],
            _ => vec![QuotaConstraint::RollingBudget {
                id: "default".into(),
                window_ms: 3_600_000,
                unit: "req".into(),
                remaining_fraction,
                remaining_units: match (remaining_fraction, limit_units) {
                    (Some(rf), Some(lim)) if rf.is_finite() && lim.is_finite() && lim >= 0.0 => {
                        Some(rf.clamp(0.0, 1.0) * lim)
                    }
                    _ => None,
                },
                limit_units,
                reset_at_ms,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
        };
        QuotaProfile {
            bucket_key: bucket_key.into(),
            provider: provider.into(),
            surface: surface.into(),
            bucket_id: bucket_key.rsplit_once(':').map_or(bucket_key, |(_, r)| r).into(),
            rollup_group: None,
            display_name: bucket_key.into(),
            pool_kind: QuotaPoolKind::Model,
            sharing_scope: SharingScope::Isolated,
            stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
            updated_ms,
            errors_429_tracked: true,
            circuit_open_until_ms: None,
            constraints,
            health_signals: None,
            meta: None,
        }
    }

    #[test]
    fn quota_profiles_crud_validation_and_bounded_snapshot_history() {
        let store = impromptu_store::in_memory_store();
        let caller = Caller::new("test");
        let now_ms = 1_796_200_000_000i64;
        let secret = ["sk", "-proj-", "QuotaSecretToken123456789"].join("");

        // 2. QuotaProfile CRUD, strict boundary validation, clamping, and secret redaction.
        assert!(ingest_quota(
            &store,
            &caller,
            &[rolling_profile("", "openai", "prod", Some(0.5), None, None, now_ms)],
            &[],
        )
        .is_err());
        assert!(ingest_quota(
            &store,
            &caller,
            &[rolling_profile("bad", "openai", "prod", Some(f64::NAN), None, None, now_ms)],
            &[],
        )
        .is_err());
        assert!(ingest_quota(
            &store,
            &caller,
            &[rolling_profile("neg-cap", "openai", "prod", Some(0.5), Some(-10.0), None, now_ms)],
            &[],
        )
        .is_err());

        let mut openai_shared = rolling_profile(
            "openai:shared",
            "openai",
            "prod",
            Some(1.4),
            Some(1000.0),
            Some(now_ms + 1_800_000),
            now_ms,
        );
        openai_shared.rollup_group = Some(" openai ".into());
        openai_shared.sharing_scope = SharingScope::SharedPool;
        openai_shared.meta = Some(json!({
            "how_usage_affects_quota": ["1x per call"],
            "auth_hint": format!("Authorization: Bearer {secret}")
        }));
        let anthropic_unmetered = QuotaProfile {
            bucket_key: "anthropic:unthrottled".into(),
            provider: "anthropic".into(),
            surface: "direct".into(),
            bucket_id: "unthrottled".into(),
            rollup_group: None,
            display_name: "Anthropic Direct".into(),
            pool_kind: QuotaPoolKind::Model,
            sharing_scope: SharingScope::Isolated,
            stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
            updated_ms: now_ms,
            errors_429_tracked: true,
            circuit_open_until_ms: None,
            constraints: vec![QuotaConstraint::Unmetered {
                id: "default".into(),
                reason: UnmeteredReason::InternalUnlimited,
            }],
            health_signals: None,
            meta: None,
        };
        ingest_quota(&store, &caller, &[openai_shared, anthropic_unmetered], &[]).unwrap();

        let profiles = query_quota_profiles(&store).unwrap();
        assert_eq!(profiles.len(), 2);
        let p_un = profiles.iter().find(|p| p.bucket_key == "anthropic:unthrottled").unwrap();
        assert!(p_un.is_purely_unmetered());
        let p_oa = profiles.iter().find(|p| p.bucket_key == "openai:shared").unwrap();
        assert_eq!(p_oa.rollup_group.as_deref(), Some("openai"));
        assert_eq!(p_oa.min_remaining_fraction_at(now_ms), Some(1.0));
        assert!(!p_oa.meta.as_ref().unwrap().to_string().contains(&secret));

        ingest_quota(
            &store,
            &caller,
            &[rolling_profile(
                "openai:shared",
                "openai",
                "prod",
                Some(0.42),
                Some(1000.0),
                Some(now_ms + 1_800_000),
                now_ms + 60_000,
            )],
            &[],
        )
        .unwrap();
        let ts = telemetry_store(&store).unwrap();
        let refreshed = impromptu_store::StoreBackendExt::table_get_versioned::<QuotaProfileRecord>(
            &*ts,
            "openai:shared",
        )
        .unwrap()
        .unwrap();
        assert_eq!(refreshed.version, 2);
        assert_eq!(
            refreshed.record.into_profile().unwrap().min_remaining_fraction_at(now_ms + 60_000),
            Some(0.42)
        );

        // 3. QuotaSnapshot append, bucket/time-window filtering, and retention prune.
        let retention_ms: i64 = 7 * 24 * 60 * 60 * 1000;
        let expired_ts = now_ms - retention_ms - 1;
        let boundary_ts = now_ms - retention_ms;
        assert!(ingest_quota(
            &store,
            &caller,
            &[],
            &[QuotaSnapshot { bucket_key: String::new(), ..Default::default() }],
        )
        .is_err());
        ingest_quota(
            &store,
            &caller,
            &[],
            &[
                QuotaSnapshot {
                    bucket_key: "openai:shared".into(),
                    constraint_id: "default".into(),
                    ts_ms: expired_ts,
                    remaining_fraction: Some(0.9),
                    ..Default::default()
                },
                QuotaSnapshot {
                    bucket_key: "openai:shared".into(),
                    constraint_id: "default".into(),
                    ts_ms: boundary_ts,
                    remaining_fraction: Some(0.8),
                    errors_429: 1,
                    latency_p50_ms: Some(145),
                    ..Default::default()
                },
                QuotaSnapshot {
                    bucket_key: "anthropic:unthrottled".into(),
                    constraint_id: "default".into(),
                    ts_ms: now_ms - 60_000,
                    ..Default::default()
                },
            ],
        )
        .unwrap();
        let deleted = prune_quota_snapshots(&store, &caller, boundary_ts).unwrap();
        assert_eq!(deleted, 1);
        let oa_snaps = query_quota_snapshots(&store, Some("openai:shared"), 0, 100).unwrap();
        assert_eq!(oa_snaps.len(), 1);
        assert_eq!(oa_snaps[0].ts_ms, boundary_ts);
        assert_eq!(oa_snaps[0].remaining_fraction, Some(0.8));
        assert_eq!(
            query_quota_snapshots(&store, Some("anthropic:unthrottled"), 0, 100).unwrap().len(),
            1
        );
    }

    #[test]
    fn burn_pct_per_hr_1h_handles_resets_trailing_window_and_short_spans() {
        let now_ms = 1_796_500_000_000i64;
        let snap = |ts_ms: i64, rf: f64| QuotaSnapshot {
            bucket_key: "cloud_a:prod:b1".into(),
            constraint_id: "default".into(),
            ts_ms,
            remaining_fraction: Some(rf),
            ..Default::default()
        };
        // 1. Mid-window quota reset inside last 1h: 0.40 -> 0.95 (reset) -> 0.75 over 30m = 40.0%/hr.
        let samples_reset = vec![
            snap(now_ms - 3_000_000, 0.40),
            snap(now_ms - 1_800_000, 0.95),
            snap(now_ms, 0.75),
        ];
        let est = compute_reset_epoch_burn(&samples_reset, None, None, now_ms);
        let rate = *est.burn_rate_per_hour.value().expect("burn rate derived");
        assert!((rate * 100.0 - 40.0).abs() < 1e-6, "expected 40%/hr, got {rate}");

        // 2. Old 12h samples must be ignored relative to now_ms -> Unavailable.
        let samples_old =
            vec![snap(now_ms - 12 * 3_600_000, 0.90), snap(now_ms - 11 * 3_600_000, 0.50)];
        assert!(compute_reset_epoch_burn(&samples_old, None, None, now_ms)
            .burn_rate_per_hour
            .value()
            .is_none());

        // 3. Span < 60s returns Unavailable.
        let samples_short = vec![snap(now_ms - 30_000, 0.90), snap(now_ms, 0.80)];
        assert!(compute_reset_epoch_burn(&samples_short, None, None, now_ms)
            .burn_rate_per_hour
            .value()
            .is_none());
    }

    #[test]
    fn drop_legacy_quota_tables_cleans_primary_and_sibling_telemetry_db_idempotently() {
        use impromptu_core::state::{ColDef, ColType, StoreRead, StoreRecord, TableQuery, TableSchema, TableSpec};

        let has = |db: &dyn impromptu_store::StoreBackend, spec: &TableSpec| {
            db.try_read_table_spec(
                spec,
                StoreRead::TableQuery {
                    table: spec.name.clone(),
                    query: TableQuery::new().limit(1),
                },
            )
            .unwrap()
            .is_some()
        };
        let dir = tempfile::tempdir().unwrap();
        let store = impromptu_store::open_store_path(dir.path().join("store.db")).unwrap();

        // Idempotent no-op when neither legacy table exists and no telemetry.db exists yet.
        drop_legacy_quota_tables(&store).unwrap();
        assert!(!dir.path().join("telemetry.db").exists());

        // Create legacy physical tables on both primary store.db and sibling telemetry.db; verify
        // `ensure_usage_events_tables` drops both cleanly while preserving `quota_profiles`/`quota_snapshots`.
        const LEGACY_BUCKETS: TableSchema = TableSchema {
            name: "quota_buckets",
            columns: &[ColDef::new("bucket_key", ColType::Text)],
            primary_key: "bucket_key",
            indexes: &[],
            versioned: true,
        };
        const LEGACY_SAMPLES: TableSchema = TableSchema {
            name: "quota_samples",
            columns: &[ColDef::new("id", ColType::Text)],
            primary_key: "id",
            indexes: &[],
            versioned: false,
        };
        let legacy_buckets_spec = TableSpec::from(&LEGACY_BUCKETS);
        let legacy_samples_spec = TableSpec::from(&LEGACY_SAMPLES);
        store.ensure_table(&LEGACY_BUCKETS).unwrap();
        store.ensure_table(&LEGACY_SAMPLES).unwrap();
        let tel = telemetry_store(&store).unwrap();
        tel.ensure_table(&LEGACY_BUCKETS).unwrap();
        tel.ensure_table(&LEGACY_SAMPLES).unwrap();
        assert!(has(&store, &legacy_buckets_spec));
        assert!(has(&*tel, &legacy_samples_spec));

        ensure_usage_events_tables(&store).unwrap();
        for db in [&store as &dyn impromptu_store::StoreBackend, &*tel] {
            assert!(!has(db, &legacy_buckets_spec));
            assert!(!has(db, &legacy_samples_spec));
        }
        assert!(has(&*tel, &TableSpec::from(&QuotaProfileRecord::SCHEMA)));
        assert!(has(&*tel, &TableSpec::from(&impromptu_telemetry::QuotaSnapshotRecord::SCHEMA)));

        drop_legacy_quota_tables(&store).unwrap();
    }

    #[test]
    fn drop_legacy_quota_tables_and_cursor_migration_preserve_remote_single_namespace_store() {
        use impromptu_core::state::{
            ColDef, ColType, CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend,
            StoreRead, StoreReadResult, StoreRecord, StoreSubscription, TableQuery, TableSchema,
            TableSpec,
        };
        use impromptu_store::{MemoryBackend, Store};
        use impromptu_telemetry::{
            migrate_legacy_usage_cursors_from_primary, migrate_legacy_usage_to_events,
            QuotaSnapshotRecord, UsageSourceCursor,
        };
        use std::path::{Path, PathBuf};
        use std::sync::Arc;

        struct RemoteSingleNamespaceBackend {
            inner: MemoryBackend,
            reported_path: Option<PathBuf>,
            distributed: bool,
        }

        impl StoreBackend for RemoteSingleNamespaceBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
                self.inner.ensure_table_spec(spec)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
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
                self.reported_path.as_deref()
            }
            fn is_distributed(&self) -> bool {
                self.distributed
            }
            fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
                Ok(None)
            }
            fn drop_table(&self, table: &str) -> Result<bool, String> {
                self.inner.drop_table(table)
            }
        }

        const LEGACY_BUCKETS: TableSchema = TableSchema {
            name: "quota_buckets",
            columns: &[ColDef::new("bucket_key", ColType::Text)],
            primary_key: "bucket_key",
            indexes: &[],
            versioned: true,
        };
        const LEGACY_SAMPLES: TableSchema = TableSchema {
            name: "quota_samples",
            columns: &[ColDef::new("id", ColType::Text)],
            primary_key: "id",
            indexes: &[],
            versioned: false,
        };
        let has = |db: &Store, spec: &TableSpec| {
            db.try_read_table_spec(
                spec,
                StoreRead::TableQuery {
                    table: spec.name.clone(),
                    query: TableQuery::new().limit(1),
                },
            )
            .unwrap()
            .is_some()
        };
        let schema_ver = |db: &Store| match db.backend().read(StoreRead::SyncMeta).unwrap() {
            StoreReadResult::SyncMeta(meta) => meta.schema_version,
            other => panic!("unexpected SyncMeta result: {other:?}"),
        };

        // Test `RpcStoreBackend`-style remote URI (`is_distributed() == false`),
        // an in-process distributed backend reporting a non-URI path, and a
        // pathless single-namespace backend (`path() == None`, `open_sibling() == Ok(None)`).
        let tmp = tempfile::tempdir().unwrap();
        let cases = [
            (
                Some(PathBuf::from(
                    "postgres://app:<redacted>@127.0.0.1:55432/impromptu?sslmode=verify-full&schema=impromptu&scope=default",
                )),
                false,
            ),
            (Some(tmp.path().join("distributed.db")), true),
            (None, false),
        ];
        for (reported_path, distributed) in cases {
            let label = reported_path
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<none>".to_string());
            let store = Store::from_backend(Arc::new(RemoteSingleNamespaceBackend {
                inner: MemoryBackend::new(),
                reported_path,
                distributed,
            }));
            let caller = Caller::new("discover-models");
            store.ensure_table(&LEGACY_BUCKETS).unwrap();
            store.ensure_table(&LEGACY_SAMPLES).unwrap();
            ensure_usage_events_tables(&store).unwrap();
            assert!(!has(&store, &TableSpec::from(&LEGACY_BUCKETS)));
            assert!(!has(&store, &TableSpec::from(&LEGACY_SAMPLES)));
            assert!(has(&store, &TableSpec::from(&QuotaProfileRecord::SCHEMA)));
            assert!(has(&store, &TableSpec::from(&QuotaSnapshotRecord::SCHEMA)));
            assert!(has(&store, &TableSpec::from(&UsageSourceCursor::SCHEMA)));

            let now_ms = 1_800_000_000_000;
            ingest_quota(
                &store,
                &caller,
                &[rolling_profile(
                    "acme:pro",
                    "acme",
                    "api",
                    Some(0.8),
                    Some(1000.0),
                    Some(now_ms + 3_600_000),
                    now_ms,
                )],
                &[QuotaSnapshot {
                    bucket_key: "acme:pro".into(),
                    constraint_id: "default".into(),
                    ts_ms: now_ms,
                    remaining_fraction: Some(0.8),
                    ..Default::default()
                }],
            )
            .unwrap();
            let ver_before = schema_ver(&store);

            drop_legacy_quota_tables(&store).unwrap();
            assert_eq!(migrate_legacy_usage_to_events(&store, &caller).unwrap(), 0);
            assert_eq!(migrate_legacy_usage_cursors_from_primary(&store, &caller).unwrap(), 0);
            assert!(
                impromptu_telemetry::local_telemetry_sibling_path(&store).is_none(),
                "expected no local telemetry sibling for {label}"
            );
            assert!(
                has(&store, &TableSpec::from(&UsageSourceCursor::SCHEMA)),
                "empty usage_source_cursors dropped for {label}"
            );
            ensure_usage_events_tables(&store).unwrap();

            assert_eq!(
                query_quota_profiles(&store).unwrap().len(),
                1,
                "quota_profiles wiped for {label}"
            );
            assert_eq!(
                query_quota_snapshots(&store, None, 0, 10).unwrap().len(),
                1,
                "quota_snapshots wiped for {label}"
            );
            assert_eq!(
                schema_ver(&store),
                ver_before,
                "schema_version churned for {label}"
            );
        }

        let remote_tel = impromptu_telemetry::telemetry_db_path_for_store(Path::new(
            "postgres://app:tel_pw_secret@127.0.0.1:55432/impromptu?sslmode=verify-full&sslrootcert=/etc/ca.crt",
        ));
        let remote_tel_s = remote_tel.to_string_lossy();
        assert!(!remote_tel_s.contains("tel_pw_secret") && !remote_tel_s.contains("postgres:"), "{remote_tel_s}");
        assert!(remote_tel.ends_with("telemetry.db"), "{remote_tel_s}");
    }

    #[test]
    fn quota_source_link_rejects_unsafe_schemes() {
        assert!(QuotaSourceLink { label: "Bad".into(), url: "javascript:alert(1)".into() }
            .normalized()
            .is_err());
        assert!(QuotaSourceLink { label: "Bad".into(), url: "data:text/html,hi".into() }
            .normalized()
            .is_err());
        assert!(QuotaSourceLink { label: "Ok".into(), url: "HTTPS://example.com/dash".into() }
            .normalized()
            .is_ok());
    }

    #[test]
    fn quota_metric_5m_normalizes_3series_fractional_burst_blocked_idle_and_meta_overlay() {
        use impromptu_core::agent::models_wire::quota_window::QuotaWindow;
        use impromptu_telemetry::{
            GuardrailSeriesPoint, QuotaMetric5m, QuotaProfileMeta, SlotWindowSummary,
            TRAILING_5M_WINDOW_MS,
        };

        assert_eq!(TRAILING_5M_WINDOW_MS, 300_000);

        // 2.5% account share of a 25% allowed level -> 10% of level (ratio 0.10), not blocked,
        // while keeping local_mine (1_200) and account_mine (2_500) strictly separate.
        let m10 = QuotaMetric5m {
            id: " input_tps ".into(),
            label: " Input tok/s ".into(),
            local_mine: Some(1_200.0),
            account_mine: Some(2_500.0),
            level: Some(25_000.0),
            unit: Some(" tok/s ".into()),
            share_limit: Some(0.25),
            share_usage: Some(0.025),
            share_from_local_fallback: None,
            pool: Some(100_000.0),
            min_floor: Some(1_000.0),
            ts_ms: Some(1_800_000_000_000),
        }
        .normalized()
        .expect("valid metric");
        assert_eq!(m10.id, "input_tps");
        assert_eq!(m10.label, "Input tok/s");
        assert_eq!(m10.unit.as_deref(), Some("tok/s"));
        assert_eq!(m10.local_mine, Some(1_200.0));
        assert_eq!(m10.account_mine, Some(2_500.0));
        assert!(!m10.is_blocked_level());
        assert!((m10.usage_of_level_ratio().unwrap() - 0.10).abs() < 1e-9);

        // Over-level burst: 30% of a 25% level -> 120% (unclamped ratio 1.20).
        let burst = QuotaMetric5m {
            id: "output_tps".into(),
            label: "Output tok/s".into(),
            local_mine: None,
            account_mine: Some(300.0),
            level: Some(250.0),
            unit: Some("tok/s".into()),
            share_limit: Some(0.25),
            share_usage: Some(0.30),
            share_from_local_fallback: None,
            pool: Some(1_000.0),
            min_floor: None,
            ts_ms: Some(1_800_000_000_000),
        }
        .normalized()
        .expect("burst metric");
        assert!((burst.usage_of_level_ratio().unwrap() - 1.20).abs() < 1e-9);

        // Zero level (blocked): is_blocked_level() == true, usage_of_level_ratio() == None (no NaN/Inf).
        let blocked = QuotaMetric5m {
            id: "qps".into(),
            label: "QPS".into(),
            local_mine: None,
            account_mine: Some(0.0),
            level: Some(0.0),
            unit: Some("req/s".into()),
            share_limit: Some(0.0),
            share_usage: Some(0.0),
            share_from_local_fallback: None,
            pool: Some(10.0),
            min_floor: None,
            ts_ms: Some(1_800_000_000_000),
        }
        .normalized()
        .expect("blocked metric");
        assert!(blocked.is_blocked_level());
        assert_eq!(blocked.usage_of_level_ratio(), None);

        // Idle shared pool (pool=0, account_mine=0, share_limit=0.25) is NOT blocked and reports verified 0.0;
        // missing pool denominator (pool=None, account_mine=0.5, level=None) reports honest None.
        let idle = QuotaMetric5m {
            id: "qps".into(),
            label: "QPS".into(),
            local_mine: None,
            account_mine: Some(0.0),
            level: Some(0.0),
            unit: Some("req/s".into()),
            share_limit: Some(0.25),
            share_usage: None,
            share_from_local_fallback: None,
            pool: Some(0.0),
            min_floor: None,
            ts_ms: Some(1_800_000_000_000),
        }
        .normalized()
        .unwrap();
        assert!(!idle.is_blocked_level());
        assert_eq!(idle.usage_of_level_ratio(), Some(0.0));

        // Zero pool denominator with active usage and no floor never fabricates 100% / 400%.
        let zero_pool = QuotaMetric5m {
            id: "qps".into(),
            label: "QPS".into(),
            local_mine: Some(0.5),
            account_mine: None,
            level: None,
            unit: Some("req/s".into()),
            share_limit: Some(0.25),
            share_usage: None,
            share_from_local_fallback: None,
            pool: Some(0.0),
            min_floor: None,
            ts_ms: Some(1_800_000_000_000),
        }
        .normalized()
        .unwrap();
        assert!(!zero_pool.is_blocked_level());
        assert_eq!(zero_pool.usage_of_level_ratio(), None);

        let unknown = QuotaMetric5m {
            id: "qps".into(),
            label: "QPS".into(),
            local_mine: None,
            account_mine: Some(0.5),
            level: None,
            unit: Some("req/s".into()),
            share_limit: Some(0.25),
            share_usage: None,
            share_from_local_fallback: None,
            pool: None,
            min_floor: None,
            ts_ms: Some(1_800_000_000_000),
        }
        .normalized()
        .unwrap();
        assert_eq!(unknown.usage_of_level_ratio(), None);

        // Rejects empty id and non-finite/negative numbers; supports w5m window key and 3-series keys.
        assert!(QuotaMetric5m { id: "  ".into(), ..m10.clone() }.normalized().is_err());
        assert!(QuotaMetric5m { account_mine: Some(f64::NAN), ..m10.clone() }.normalized().is_err());
        assert_eq!(
            serde_json::to_string(&QuotaWindow::W5m).unwrap(),
            "\"w5m\""
        );
        let w5 = SlotWindowSummary {
            ts_ms: Some(1_800_000_000_000),
            local_mine_requests: Some(4.0),
            account_mine_requests: Some(12.0),
            pool_requests: 480.0,
            request_share_pct: Some(2.5),
            ..Default::default()
        };
        let v = serde_json::to_value(&w5).unwrap();
        assert_eq!(v["localMineRequests"], 4.0);
        assert_eq!(v["accountMineRequests"], 12.0);
        assert_eq!(v["requestSharePct"], 2.5);
        assert!(v.get("accountMineTokensCached").is_none());
        assert!(v.get("accountMineUncachedIn").is_none());
        assert!(v.get("poolUncachedIn").is_none());

        let w_unc = SlotWindowSummary {
            local_mine_tokens_in: Some(400.0),
            account_mine_tokens_in: Some(1_000.0),
            pool_tokens_in: 100_000.0,
            account_mine_tokens_cached: Some(1_000.0),
            account_mine_uncached_in: Some(0.0),
            pool_uncached_in: Some(20_000.0),
            ..Default::default()
        }
        .normalized()
        .unwrap();
        let vu = serde_json::to_value(&w_unc).unwrap();
        assert_eq!(vu["localMineTokensIn"], 400.0);
        assert_eq!(vu["accountMineTokensCached"], 1_000.0);
        assert_eq!(vu["accountMineUncachedIn"], 0.0);
        assert_eq!(vu["poolUncachedIn"], 20_000.0);
        assert_eq!(serde_json::from_value::<SlotWindowSummary>(vu).unwrap(), w_unc);
        assert!(SlotWindowSummary { account_mine_uncached_in: Some(-1.0), ..Default::default() }
            .normalized()
            .is_err());

        let sp = GuardrailSeriesPoint {
            ts_ms: 1_800_000_000_000,
            local_mine_qps: Some(0.2),
            account_mine_qps: Some(0.8),
            pool_qps: 10.0,
            account_mine_uncached_in_tps: Some(0.0),
            pool_uncached_in_tps: Some(50_000.0),
            ..Default::default()
        }
        .normalized()
        .unwrap();
        let sp_v = serde_json::to_value(&sp).unwrap();
        assert_eq!(sp_v["localMineQps"], 0.2);
        assert_eq!(sp_v["accountMineQps"], 0.8);
        assert_eq!(sp_v["accountMineUncachedInTps"], 0.0);
        assert_eq!(sp_v["poolUncachedInTps"], 50_000.0);
        assert_eq!(serde_json::from_value::<GuardrailSeriesPoint>(sp_v).unwrap(), sp);
        assert!(GuardrailSeriesPoint {
            account_mine_uncached_in_tps: Some(f64::NAN),
            ..Default::default()
        }
        .normalized()
        .is_err());

        let base = QuotaProfileMeta { metrics_5m: vec![m10.clone()], ..Default::default() }
            .normalized()
            .unwrap();
        let raw = serde_json::to_value(&base).unwrap();
        assert_eq!(raw["metrics5m"][0]["localMine"], 1_200.0);
        assert_eq!(raw["metrics5m"][0]["accountMine"], 2_500.0);
        assert_eq!(raw["metrics5m"][0]["shareLimit"], 0.25);
        assert_eq!(raw["metrics5m"][0]["shareUsage"], 0.025);
    }
}

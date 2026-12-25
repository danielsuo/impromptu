//! Out-of-process UI Live Runtime Inspector & `*scratch*` endpoints:
//! - `GET  /api/inspect`         — unified [`RuntimeInspection`] + live `PluginHost` state + recent trace/events
//! - `POST /api/inspect/dry-run` — side-effect-free JSON-RPC 2.0 `MethodSpec` & tool JSON Schema validator
//! - `POST /api/inspect/scratch` — ephemeral, rolled-back `*scratch*` Store commit/read simulator

use crate::config::{merge_runtime_defaults, restart_required_keys};
use crate::multistore::{resolve_target_store, MountedStore};
use crate::server::{blocking, json_ok, parse_req_json, ActiveStore, ApiErr, AppState};
use crate::trace_rpc::{rpc_since_seq, TraceEntry};
use crate::ServerConfig;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_core::config::{load_config_json, opt_trimmed};
use impromptu_core::plugin::{discover_config_and_root_plugins_tolerant, discover_config_root_and_builtin_plugins_tolerant, PluginSpec};
use impromptu_services::plugin_host::{PluginRunState, PluginRuntimeStatus};
use impromptu_store::rpc::METHOD_STORE_READ;
use impromptu_core::rpc::MethodSpec;
use impromptu_core::Context;
use impromptu_services::plugin_bridge::{
    is_retired_builtin_record, table_decl_to_spec, PluginRecord,
};
use impromptu_services::{
    build_config_provenance, build_runtime_inspection, check_tool_policy, collect_imp_env_layer,
    dry_run_rpc, dry_run_tool, load_manifest_models, match_hooks_for_event,
    tool_inspect_from_func, ConfigInspection, ConfigLayerInput, GetInput, HookInspectEntry,
    PluginInspectInput, RuntimeInspection, ToolInspectEntry, ToolPolicy,
};
use impromptu_store::backend::{Caller, CommitOp, Precondition, StoreEvent, StoreRead};
use impromptu_store::orm::TableSpec;
use impromptu_store::{store_methods, ScratchCommitRequest, Store, StoreRouter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LIVE_RPC_TIMEOUT: Duration = Duration::from_millis(1500);
const DEFAULT_EVENT_LIMIT: usize = 60;
const MAX_EVENT_LIMIT: usize = 250;

#[derive(Debug, Serialize)]
struct UiInspectPayload {
    #[serde(flatten)]
    inspection: RuntimeInspection,
    store_id: String,
    head_seq: u64,
    plugin_host_lock_held: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    event_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    matched_hooks: Vec<HookInspectEntry>,
    recent_events: Vec<StoreEvent>,
    recent_traces: Vec<TraceEntry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct DryRunReq {
    /// `"rpc"` or `"tool"`.
    kind: String,
    /// Method name when `kind == "rpc"`.
    method: Option<String>,
    /// Params value when `kind == "rpc"`.
    params: Option<Value>,
    /// Tool name when `kind == "tool"` (also accepts `tool`).
    name: Option<String>,
    tool: Option<String>,
    /// Arguments object when `kind == "tool"`.
    args: Option<Value>,
    /// When `true` and `method == "store/read"`, evaluates the read against an isolated in-memory
    /// fork of the store without mutating runtime state.
    simulate_read: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UiScratchReq {
    preconditions: Vec<Precondition>,
    ops: Vec<CommitOp>,
    reads: Vec<StoreRead>,
    tables: Vec<TableSpec>,
    max_rows: Option<usize>,
    /// Start from an empty in-memory store rather than forking the active store.
    empty: bool,
}

fn store_query_param(q: &HashMap<String, String>) -> Option<String> {
    q.get("store").map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn collect_env_overrides() -> Value {
    collect_imp_env_layer(&[("IMP_FS_WATCH_PATHS", "fs_watch_paths")])
}

fn build_ui_config_provenance(
    cfg: &ServerConfig,
    act: &ActiveStore,
    mounted: &[MountedStore],
) -> Result<ConfigInspection, String> {
    let cfg_path = cfg.config_path.as_deref();
    let exists = cfg_path.is_some_and(Path::is_file);
    let disk = if let Some(p) = cfg_path.filter(|p| p.is_file()) {
        load_config_json(p)?
    } else {
        json!({})
    };

    let defaults = Value::Object(merge_runtime_defaults(cfg, act, mounted, Map::new()));
    let mut layers = vec![
        ConfigLayerInput {
            id: "defaults".into(),
            kind: "default".into(),
            label: "builtin runtime defaults".into(),
            path: None,
            loaded: true,
            values: defaults,
        },
        ConfigLayerInput {
            id: "config".into(),
            kind: "config".into(),
            label: cfg_path
                .map(|p| format!("config.toml ({})", p.display()))
                .unwrap_or_else(|| "config.toml (unconfigured)".into()),
            path: cfg_path.map(|p| p.display().to_string()),
            loaded: exists,
            values: disk.clone(),
        },
    ];

    let active_role = cfg
        .active_role
        .as_deref()
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| disk["store"]["role"].as_str().and_then(|s| opt_trimmed(Some(s))));
    if let Some(ref role_name) = active_role {
        let resolve_path = cfg_path.unwrap_or_else(|| Path::new("config.toml"));
        if let Some((label, role_val)) =
            impromptu_swarm::resolve_effective_agent_config(&disk, resolve_path, role_name)?
        {
            if role_val.is_object() {
                layers.push(ConfigLayerInput {
                    id: format!("role:{role_name}"),
                    kind: "role".into(),
                    label: format!("[{label}]"),
                    path: cfg_path.map(|p| p.display().to_string()),
                    loaded: true,
                    values: role_val,
                });
            }
        }
    }

    let env_vals = collect_env_overrides();
    let env_loaded = env_vals.as_object().is_some_and(|m| !m.is_empty());
    layers.push(ConfigLayerInput {
        id: "env".into(),
        kind: "env".into(),
        label: "environment (IMP_*)".into(),
        path: None,
        loaded: env_loaded,
        values: env_vals,
    });

    let mut runtime = Map::new();
    let active_path = impromptu_store::redact_store_path(&act.store_path);
    if exists && disk["store"]["path"].as_str().is_some_and(|p| impromptu_store::redact_store_uri(p) != active_path) {
        let mut st = Map::new();
        st.insert("path".into(), json!(active_path));
        runtime.insert("store".into(), Value::Object(st));
    }
    let runtime_loaded = !runtime.is_empty();
    if runtime_loaded {
        layers.push(ConfigLayerInput {
            id: "runtime".into(),
            kind: "cli".into(),
            label: "live server override".into(),
            path: None,
            loaded: true,
            values: Value::Object(runtime),
        });
    }

    let restart_keys = restart_required_keys();
    Ok(build_config_provenance(
        cfg_path.map(|p| p.display().to_string()),
        exists,
        layers,
        &restart_keys,
    ))
}

fn collect_ui_builtin_tools(policy: &ToolPolicy) -> Vec<ToolInspectEntry> {
    let mut kernel_ctx = Context::default();
    GetInput::reject_headless().register(&mut kernel_ctx);
    let mut out: Vec<ToolInspectEntry> = kernel_ctx
        .funcs
        .iter()
        .filter_map(|f| tool_inspect_from_func(f, "core", "kernel"))
        .collect();

    let mut store_ctx = Context::default();
    StoreRouter::new(Store::noop(), Caller::default()).register(&mut store_ctx);
    out.extend(
        store_ctx
            .funcs
            .iter()
            .filter_map(|f| tool_inspect_from_func(f, "store", "host")),
    );

    for t in &mut out {
        let (ok, _) = check_tool_policy(policy, &t.name, t.door);
        if !ok {
            t.permitted = false;
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Strictly read-only plugin discovery + Store override merge: NEVER writes to or runs DDL on
/// `store`, preserving the zero-live-write invariant for `/api/inspect*` and `*scratch*`.
fn collect_plugin_inputs_readonly(
    store: Option<&Store>,
    cfg_path: Option<&Path>,
    roots: &[PathBuf],
    builtin_roots: &[PathBuf],
    statuses: &BTreeMap<String, PluginRuntimeStatus>,
    merge_runtime: bool,
) -> (Vec<PluginInspectInput>, Vec<TableSpec>) {
    let report = if builtin_roots.is_empty() {
        discover_config_and_root_plugins_tolerant(cfg_path, roots)
    } else {
        discover_config_root_and_builtin_plugins_tolerant(cfg_path, roots, builtin_roots)
    };
    let stored_by_name: BTreeMap<String, PluginRecord> = store
        .and_then(|s| s.try_table_list_versioned::<PluginRecord>().ok())
        .unwrap_or_default()
        .into_iter()
        .map(|row| (row.record.name.clone(), row.record))
        .collect();

    let mut inputs = Vec::new();
    let mut tables = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    for (spec, cfg_enabled, source) in report.plugins {
        let name = spec.name.clone();
        seen.insert(name.clone());
        let (enabled, effective_source) = match stored_by_name.get(&name) {
            Some(rec) if rec.removed => continue,
            Some(rec) => (rec.enabled && cfg_enabled, rec.source.clone()),
            None => (cfg_enabled, source),
        };
        if enabled {
            for decl in &spec.tables {
                if let Ok(ts) = table_decl_to_spec(decl) {
                    tables.push(ts);
                }
            }
        }
        let runtime = if merge_runtime { statuses.get(&name).cloned() } else { None };
        let models = if spec.root_dir.as_os_str().is_empty() {
            spec.models.clone()
        } else {
            load_manifest_models(&spec.root_dir)
        };
        inputs.push(PluginInspectInput {
            spec,
            enabled,
            source: effective_source,
            runtime,
            models,
            live_tools: None,
            live_methods: None,
            parse_error: None,
        });
    }

    // Include any store-registered plugins that were not part of static discovery,
    // skipping retired `source = "builtin"` rows without mutating the Store.
    for (name, rec) in &stored_by_name {
        if rec.removed
            || seen.contains(name)
            || is_retired_builtin_record(rec, &seen, builtin_roots)
        {
            continue;
        }
        let path = PathBuf::from(&rec.path);
        let runtime = if merge_runtime { statuses.get(name).cloned() } else { None };
        match crate::plugins::load_spec_for_entry(&rec.name, &rec.path, &rec.source, cfg_path) {
            Ok(spec) => {
                if rec.enabled {
                    for decl in &spec.tables {
                        if let Ok(ts) = table_decl_to_spec(decl) {
                            tables.push(ts);
                        }
                    }
                }
                let models = if spec.root_dir.as_os_str().is_empty() {
                    spec.models.clone()
                } else {
                    load_manifest_models(&spec.root_dir)
                };
                inputs.push(PluginInspectInput {
                    spec,
                    enabled: rec.enabled,
                    source: rec.source.clone(),
                    runtime,
                    models,
                    live_tools: None,
                    live_methods: None,
                    parse_error: None,
                });
            }
            Err(err) => {
                let placeholder =
                    PluginSpec { name: rec.name.clone(), root_dir: path, ..Default::default() };
                inputs.push(PluginInspectInput {
                    spec: placeholder,
                    enabled: rec.enabled,
                    source: rec.source.clone(),
                    runtime,
                    models: Vec::new(),
                    live_tools: None,
                    live_methods: None,
                    parse_error: Some(err),
                });
            }
        }
    }

    inputs.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
    (inputs, tables)
}

async fn assemble_runtime_inspection(
    state: &AppState,
    target: &MountedStore,
) -> Result<(RuntimeInspection, Vec<TableSpec>), ApiErr> {
    let cfg = state.cfg.clone();
    let cfg_path = cfg.config_path.clone();
    let roots = cfg.plugin_roots.clone();
    let builtin_roots = cfg.builtin_plugin_roots.clone();
    let statuses = state.plugin_host.statuses();
    let act = state.active.borrow().clone();
    let mounted = state.mounted.borrow().clone();
    let merge_runtime = target.store_id == act.store_id;
    let store = target.store.clone();

    let (mut inputs, tables, config_insp) = blocking(move || {
        let (inputs, tables) = collect_plugin_inputs_readonly(
            Some(&store),
            cfg_path.as_deref(),
            &roots,
            &builtin_roots,
            &statuses,
            merge_runtime,
        );
        let config_insp = build_ui_config_provenance(&cfg, &act, &mounted)?;
        Ok((inputs, tables, config_insp))
    })
    .await?;

    let mut any_live = false;
    if merge_runtime {
        for inp in &mut inputs {
            let is_running = inp
                .runtime
                .as_ref()
                .is_some_and(|r| r.state == PluginRunState::Running);
            if !inp.enabled || !is_running {
                continue;
            }
            if let Some(Ok(ms)) = state
                .plugin_host
                .list_methods_if_running(&inp.spec.name, Some(LIVE_RPC_TIMEOUT))
                .await
            {
                inp.live_methods = Some(ms);
                any_live = true;
            }
            if !inp.spec.tools.is_empty() {
                if let Some(Ok(ts)) = state
                    .plugin_host
                    .list_tools_if_running(&inp.spec.name, Some(LIVE_RPC_TIMEOUT))
                    .await
                {
                    inp.live_tools = Some(ts);
                    any_live = true;
                }
            }
        }
    }

    let policy = ToolPolicy::from_env();
    let builtins = collect_ui_builtin_tools(&policy);
    let mut extra_methods: Vec<(MethodSpec, &str, &str)> = store_methods()
        .into_iter()
        .map(|m| (m, "store_backend", "store"))
        .collect();
    extra_methods.extend(crate::rpc::methods().into_iter().map(|m| (m, "ui_rpc", "ui")));

    let has_cfg = config_insp.exists;
    let mut insp = build_runtime_inspection(
        &inputs,
        builtins,
        &extra_methods,
        config_insp,
        has_cfg,
        any_live || merge_runtime,
    );
    for t in &mut insp.tools {
        if t.permitted {
            let (ok, _) = check_tool_policy(&policy, &t.name, t.door);
            if !ok {
                t.permitted = false;
            }
        }
    }
    insp.summary.tools_active = insp.tools.iter().filter(|t| t.enabled && t.permitted).count();
    insp.store = Some(json!({
        "store_id": target.store_id,
        "path": impromptu_store::redact_store_path(&target.store_path),
        "exists": target.store_path.is_file() || impromptu_store::is_remote_store_target(&target.store_path.to_string_lossy()),
    }));
    Ok((insp, tables))
}

pub(crate) async fn handle_get_inspect(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let target = resolve_target_store(&state, store_query_param(&q).as_deref())?;
    let event_limit = q
        .get("event_limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    let trace_limit = q
        .get("trace_limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    let event_filter = q.get("event").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

    let (inspection, _) = assemble_runtime_inspection(&state, &target).await?;

    let store_for_events = target.store.clone();
    let (head_seq, recent_events) = blocking(move || {
        let head = store_for_events.head_seq()?;
        let since = head.saturating_sub(event_limit as u64);
        let evs = store_for_events.events_since(since, Some(event_limit))?;
        Ok((head, evs))
    })
    .await?;

    let recent_traces =
        rpc_since_seq(&state.plugin_host, &target.store_path, 0, None, trace_limit, true)
            .await
            .unwrap_or_default();

    let matched_hooks = match event_filter.as_deref() {
        Some(ev) => match_hooks_for_event(&inspection.hooks, ev).into_iter().cloned().collect(),
        None => Vec::new(),
    };

    let payload = UiInspectPayload {
        inspection,
        store_id: target.store_id,
        head_seq,
        plugin_host_lock_held: state.plugin_host.lock_held(),
        event_filter,
        matched_hooks,
        recent_events,
        recent_traces,
    };
    Ok(json_ok(StatusCode::OK, crate::config::redact_serialize_uri_passwords(&payload)?))
}

pub(crate) async fn handle_post_inspect_dry_run(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let req: DryRunReq = parse_req_json(&body, "inspect dry-run")?;
    let target = resolve_target_store(&state, store_query_param(&q).as_deref())?;
    let (inspection, tables) = assemble_runtime_inspection(&state, &target).await?;

    match req.kind.trim() {
        "rpc" => {
            let method = req
                .method
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiErr::bad("missing 'method' for rpc dry-run"))?;
            let params = req.params.unwrap_or_else(|| json!({}));
            let mut report = dry_run_rpc(&inspection.methods, method, params.clone());
            if report.valid && req.simulate_read && report.method == METHOD_STORE_READ {
                if let Some(read_val) = params.get("read").cloned() {
                    if let Ok(sr) = serde_json::from_value::<StoreRead>(read_val) {
                        let st = target.store.clone();
                        let scratch_req = ScratchCommitRequest {
                            reads: vec![sr],
                            ..Default::default()
                        };
                        let sim = blocking(move || {
                            Ok(st.simulate_scratch(&tables, &scratch_req)?)
                        })
                        .await?;
                        if let Some(first) = sim.reads.into_iter().next() {
                            report.simulated_result = serde_json::to_value(first).ok();
                        }
                    }
                }
            }
            Ok(json_ok(
                StatusCode::OK,
                json!({
                "ok": report.valid,
                "kind": "rpc",
                "dry_run": true,
                "persisted": false,
                "report": report,
            })))
        }
        "tool" => {
            let name = req
                .name
                .as_deref()
                .or(req.tool.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiErr::bad("missing 'name' for tool dry-run"))?;
            let args = req.args.unwrap_or_else(|| json!({}));
            let policy = ToolPolicy::from_env();
            let mut report = dry_run_tool(&inspection.tools, name, args);
            if let Some(door) = report.door {
                let (ok, reason) = check_tool_policy(&policy, &report.tool, door);
                if !ok {
                    if let Some(r) = reason {
                        if !report.errors.contains(&r) {
                            report.errors.push(r);
                        }
                    }
                    report.permitted = false;
                    report.valid = false;
                }
            }
            Ok(json_ok(
                StatusCode::OK,
                json!({
                "ok": report.valid,
                "kind": "tool",
                "dry_run": true,
                "persisted": false,
                "report": report,
            })))
        }
        other => Err(ApiErr::bad(format!(
            "unsupported dry-run kind '{other}' (expected 'rpc' or 'tool')"
        ))),
    }
}

pub(crate) async fn handle_post_inspect_scratch(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let req: UiScratchReq = parse_req_json(&body, "inspect scratch")?;
    let target = resolve_target_store(&state, store_query_param(&q).as_deref())?;
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let store = target.store.clone();
    let empty = req.empty;
    let scratch_req = ScratchCommitRequest {
        preconditions: req.preconditions,
        ops: req.ops,
        reads: req.reads,
        tables: req.tables,
        max_rows: req.max_rows,
    };

    let resp = blocking(move || {
        let src = if empty { None } else { Some(&store) };
        let (_, declared) = collect_plugin_inputs_readonly(
            src,
            cfg_path.as_deref(),
            &roots,
            &builtin_roots,
            &BTreeMap::new(),
            false,
        );
        if empty {
            match store.simulate_scratch_empty(&declared, &scratch_req) {
                Ok(resp) => Ok(resp),
                Err(err) if err.contains("not supported by this backend") => Ok(
                    impromptu_store::RpcStoreOpener::from_config_path(cfg_path.as_deref())?
                        .simulate_scratch_empty(&declared, &scratch_req)?,
                ),
                Err(err) => Err(err.into()),
            }
        } else {
            Ok(store.simulate_scratch(&declared, &scratch_req)?)
        }
    })
    .await?;

    Ok(json_ok(StatusCode::OK, resp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_services::plugin_bridge::{list_plugins, seed_plugins_into_store};

    fn write_manifest(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("plugin.toml"), body).unwrap();
        p
    }

    #[test]
    fn collect_plugin_inputs_readonly_skips_retired_builtin_without_mutating_store() {
        let tmp = tempfile::tempdir().unwrap();
        let active_dir = write_manifest(
            tmp.path(),
            "active_builtin",
            "name = \"active_builtin\"\nversion = \"0.1.0\"\nrpc_version = 1\n",
        );
        let retired_dir = write_manifest(
            tmp.path(),
            "retired_tags",
            "name = \"retired_tags\"\nversion = \"0.1.0\"\nrpc_version = 1\n\
             emits = [\"tags.applied\"]\nconsumes = [\"node.put\"]\n",
        );
        let broken_dir = write_manifest(tmp.path(), "broken_builtin", "not valid toml = [[[\n");
        let user_dir = write_manifest(
            tmp.path(),
            "user_ui",
            "name = \"user_ui\"\nversion = \"0.1.0\"\nrpc_version = 1\n",
        );
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(&cfg_path, "[plugins]\npaths = []\n").unwrap();

        let store = impromptu_store::in_memory_store();
        let caller = impromptu_store::human_caller();
        let mk = |name: &str, dir: &Path| PluginSpec {
            name: name.into(),
            root_dir: dir.to_path_buf(),
            ..Default::default()
        };
        seed_plugins_into_store(
            &store,
            &caller,
            &[
                (mk("active_builtin", &active_dir), true, "builtin".into()),
                (mk("retired_tags", &retired_dir), true, "builtin".into()),
                (mk("broken_builtin", &broken_dir), true, "builtin".into()),
                (mk("user_ui", &user_dir), true, "ui".into()),
            ],
        )
        .unwrap();
        let seq_before = store.head_seq().unwrap();

        let builtin_roots = vec![active_dir.clone(), broken_dir.join("plugin.toml")];
        let (inputs, _) = collect_plugin_inputs_readonly(
            Some(&store),
            Some(&cfg_path),
            &[],
            &builtin_roots,
            &BTreeMap::new(),
            false,
        );
        let names: Vec<&str> = inputs.iter().map(|i| i.spec.name.as_str()).collect();
        assert_eq!(names, vec!["active_builtin", "broken_builtin", "user_ui"]);
        let broken = inputs.iter().find(|i| i.spec.name == "broken_builtin").unwrap();
        assert!(broken.parse_error.is_some(), "broken active builtin must stay visible");

        // Strictly read-only: Store head_seq and persisted retired row are untouched.
        assert_eq!(store.head_seq().unwrap(), seq_before);
        assert!(list_plugins(&store).unwrap().iter().any(|r| r.name == "retired_tags"));

        // Empty builtin_roots means partial discovery: keep stored builtin rows visible.
        let (partial, _) = collect_plugin_inputs_readonly(
            Some(&store),
            Some(&cfg_path),
            &[],
            &[],
            &BTreeMap::new(),
            false,
        );
        assert!(partial.iter().any(|i| i.spec.name == "retired_tags"));
    }
}

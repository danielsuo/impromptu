//! Trace query and side-effect-free `rpc`, `tool`, and `*scratch* commit` dry-run handlers.

use super::super::AgentCli;
use super::collect::{
    collect_declared_tables, dispatch_dry_run_tool_call_policies, load_inspect_tool_policy,
    open_existing_store,
};
use super::render::{compact_val, parse_json_arg, print_json, render_scratch};
use impromptu_host::plugin::{
    load_plugins_from_config, load_plugins_from_roots, resolve_bare_plugin_exe, ExecPlugins,
    PluginSpec, TapeLatestSeqParams, TapeLatestSeqResult, TapeSinceSeqParams, METHOD_STORE_READ,
    METHOD_TAPE_LATEST_SEQ, METHOD_TAPE_SINCE_SEQ,
};
use impromptu_services::services::AgentServices;
use impromptu_services::{
    check_tool_policy, door_class_label, dry_run_rpc, dry_run_tool, event_matches_pattern,
    RuntimeInspection,
};
use impromptu_store::backend::{CommitOp, Precondition, StoreEvent, StoreRead};
use impromptu_store::{RpcStoreOpener, ScratchCommitRequest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct TraceEntryView {
    pub(super) seq: i64,
    pub(super) agent_id: String,
    pub(super) turn: u64,
    pub(super) step: u32,
    pub(super) kind: String,
    pub(super) payload: Value,
    pub(super) created_at: i64,
}

#[derive(Debug, Serialize)]
pub(super) struct TraceReport {
    pub(super) store_path: Option<String>,
    pub(super) connected: bool,
    pub(super) head_seq: u64,
    pub(super) since_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) kind_filter: Option<String>,
    pub(super) events: Vec<StoreEvent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) traces_db_path: Option<String>,
    pub(super) trace_head_seq: i64,
    pub(super) traces: Vec<TraceEntryView>,
}

pub(super) struct TraceQueryOpts<'a> {
    pub(super) limit: usize,
    pub(super) since_seq: u64,
    pub(super) kind: Option<&'a str>,
    pub(super) as_json: bool,
    pub(super) builtin_plugin_roots: &'a [PathBuf],
}

pub(super) struct RpcDryRunOpts<'a> {
    pub(super) method: &'a str,
    pub(super) params: Option<&'a str>,
    pub(super) simulate_read: bool,
    pub(super) as_json: bool,
}

pub(super) struct CommitDryRunOpts<'a> {
    pub(super) ops: Option<&'a str>,
    pub(super) preconditions: Option<&'a str>,
    pub(super) reads: Option<&'a str>,
    pub(super) request: Option<&'a str>,
    pub(super) empty: bool,
    pub(super) as_json: bool,
}

pub(super) async fn run_rpc_dry_run(
    cli: &AgentCli,
    cfg: Option<&Path>,
    services: &AgentServices,
    inspection: &RuntimeInspection,
    opts: RpcDryRunOpts<'_>,
) -> Result<(), String> {
    let RpcDryRunOpts { method, params, simulate_read, as_json } = opts;
    let val = parse_json_arg(params, "{}", "params")?;
    let mut report = dry_run_rpc(&inspection.methods, method, val.clone());
    if report.valid && simulate_read {
        if report.method != METHOD_STORE_READ {
            return Err(format!(
                "--simulate-read only supports '{METHOD_STORE_READ}' (got '{}')",
                report.method
            ));
        }
        let read_val = val
            .get("read")
            .cloned()
            .ok_or_else(|| "store/read --simulate-read requires params.read".to_string())?;
        let sr: StoreRead = serde_json::from_value(read_val)
            .map_err(|e| format!("invalid params.read for --simulate-read: {e}"))?;
        let declared_tables = collect_declared_tables(services);
        let live_store = open_existing_store(cli, cfg, services)?.map(|(_, s)| s);
        let scratch_req = ScratchCommitRequest { reads: vec![sr], ..Default::default() };
        let sim = match live_store.as_ref() {
            Some(st) => st.simulate_scratch(&declared_tables, &scratch_req)?,
            None => RpcStoreOpener::from_config_path(cfg)?
                .simulate_scratch_empty(&declared_tables, &scratch_req)?,
        };
        if let Some(first) = sim.reads.into_iter().next() {
            report.simulated_result = serde_json::to_value(first).ok();
        }
    }
    if as_json {
        print_json(&report)?;
    } else {
        println!(
            "dry-run rpc {} -> {} (persisted={})",
            report.method,
            if report.valid { "VALID" } else { "INVALID" },
            report.persisted
        );
        if let (Some(mode), Some(cat)) = (&report.mode, &report.category) {
            println!("  mode: {mode}  category: {cat}  providers: {}", report.providers.join(", "));
        }
        println!("  request: {}", compact_val(&report.request));
        if let Some(ref sim) = report.simulated_result {
            println!("  simulated_result: {}", compact_val(sim));
        }
        for err in &report.errors {
            println!("  error: {err}");
        }
    }
    if report.valid {
        Ok(())
    } else {
        Err(format!("dry-run rpc '{}' failed validation", report.method))
    }
}

pub(super) async fn run_tool_dry_run(
    cli: &AgentCli,
    cfg: Option<&Path>,
    services: &AgentServices,
    inspection: &RuntimeInspection,
    name: &str,
    raw_args: Option<&str>,
    as_json: bool,
) -> Result<(), String> {
    let val = parse_json_arg(raw_args, "{}", "args")?;
    let policy = load_inspect_tool_policy(cfg, cli.role.as_deref())?;
    let mut report = dry_run_tool(&inspection.tools, name, val.clone());
    if let Some(door) = report.door {
        if policy.enabled {
            let (allowed, reason) = check_tool_policy(&policy, &report.tool, door);
            if !allowed {
                if let Some(r) = reason {
                    if !report.errors.contains(&r) {
                        report.errors.push(r);
                    }
                }
                report.permitted = false;
                report.valid = false;
            }
        }
        if report.enabled && report.valid {
            let vetoes =
                dispatch_dry_run_tool_call_policies(services, &policy, &report.tool, &val, door)
                    .await;
            if !vetoes.is_empty() {
                for err in vetoes {
                    if !report.errors.contains(&err) {
                        report.errors.push(err);
                    }
                }
                report.permitted = false;
                report.valid = false;
            }
        }
    }
    if as_json {
        print_json(&report)?;
    } else {
        println!(
            "dry-run tool {} -> {} (persisted={})",
            report.tool,
            if report.valid { "VALID" } else { "INVALID" },
            report.persisted
        );
        if let (Some(src), Some(door)) = (&report.source, report.door) {
            println!(
                "  source: {src}  door: {}  enabled: {}  permitted: {}",
                door_class_label(door),
                report.enabled,
                report.permitted
            );
        }
        for err in &report.errors {
            println!("  error: {err}");
        }
    }
    if report.valid {
        Ok(())
    } else {
        Err(format!("dry-run tool '{}' failed validation", report.tool))
    }
}

pub(super) fn run_commit_dry_run(
    cli: &AgentCli,
    cfg: Option<&Path>,
    services: &AgentServices,
    opts: CommitDryRunOpts<'_>,
) -> Result<(), String> {
    let CommitDryRunOpts { ops, preconditions, reads, request, empty, as_json } = opts;
    let req = build_scratch_request(ops, preconditions, reads, request)?;
    let declared_tables = collect_declared_tables(services);
    let live_store =
        if empty { None } else { open_existing_store(cli, cfg, services)?.map(|(_, s)| s) };
    let resp = match live_store.as_ref() {
        Some(st) => st.simulate_scratch(&declared_tables, &req)?,
        None => RpcStoreOpener::from_config_path(cfg)?
            .simulate_scratch_empty(&declared_tables, &req)?,
    };
    render_scratch(&resp, as_json)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "*scratch* commit failed validation".into()))
    }
}

fn build_scratch_request(
    ops: Option<&str>,
    preconditions: Option<&str>,
    reads: Option<&str>,
    request: Option<&str>,
) -> Result<ScratchCommitRequest, String> {
    let mut req: ScratchCommitRequest = if let Some(raw) = request {
        serde_json::from_str(raw).map_err(|e| format!("invalid --request JSON: {e}"))?
    } else {
        ScratchCommitRequest::default()
    };
    if let Some(raw) = ops {
        req.ops =
            serde_json::from_str::<Vec<CommitOp>>(raw).map_err(|e| format!("invalid --ops JSON: {e}"))?;
    }
    if let Some(raw) = preconditions {
        req.preconditions = serde_json::from_str::<Vec<Precondition>>(raw)
            .map_err(|e| format!("invalid --preconditions JSON: {e}"))?;
    }
    if let Some(raw) = reads {
        req.reads = serde_json::from_str::<Vec<StoreRead>>(raw)
            .map_err(|e| format!("invalid --reads JSON: {e}"))?;
    }
    Ok(req)
}

async fn query_traces_via_tape_rpc(
    store_path: &Path,
    cfg: Option<&Path>,
    builtin_plugin_roots: &[PathBuf],
    since_seq: u64,
    cap: usize,
) -> Result<(i64, Vec<TraceEntryView>), String> {
    let mut spec = cfg
        .and_then(|p| load_plugins_from_config(Some(p)).ok())
        .and_then(|v| v.into_iter().find(|s| s.name == "tape"))
        .or_else(|| {
            load_plugins_from_roots(builtin_plugin_roots)
                .ok()
                .and_then(|v| v.into_iter().find(|s| s.name == "tape"))
        })
        .unwrap_or_else(|| PluginSpec {
            name: "tape".into(),
            cmd: vec![if impromptu_host::plugin::has_builtin_plugin("tape") {
                "impromptu-tape".to_string()
            } else {
                resolve_bare_plugin_exe("impromptu-tape")
                    .unwrap_or_else(|| PathBuf::from("impromptu-tape"))
                    .display()
                    .to_string()
            }],
            handshake: Some(true),
            ..Default::default()
        });
    spec.callbacks.clear();
    spec.env.insert("IMP_STORE_PATH".into(), store_path.display().to_string());
    let mut exec = ExecPlugins::from_specs(vec![spec])
        .with_extra_env(BTreeMap::from([("IMP_STORE_PATH".into(), store_path.display().to_string())]));
    exec.prepare().await?;
    let res = async {
        let proxy = exec
            .plugin_proxy("tape")
            .ok_or_else(|| "impromptu-tape plugin did not prepare".to_string())?;
        let to = std::time::Duration::from_secs(5);
        let store_str = Some(store_path.display().to_string());
        let head_val = proxy
            .call_rpc(
                METHOD_TAPE_LATEST_SEQ,
                json!(TapeLatestSeqParams { store_path: store_str.clone() }),
                Some(to),
            )
            .await?;
        let head: TapeLatestSeqResult = serde_json::from_value(head_val)
            .map_err(|e| format!("invalid tape/latest_seq reply: {e}"))?;
        let rows_val = proxy
            .call_rpc(
                METHOD_TAPE_SINCE_SEQ,
                json!(TapeSinceSeqParams {
                    store_path: store_str,
                    since_seq: i64::try_from(since_seq).unwrap_or(i64::MAX),
                    agent_id: None,
                    limit: cap,
                    tail: false,
                }),
                Some(to),
            )
            .await?;
        let rows: Vec<TraceEntryView> = serde_json::from_value(rows_val["entries"].clone())
            .map_err(|e| format!("invalid tape/since_seq entries: {e}"))?;
        Ok((head.seq, rows))
    }
    .await;
    exec.shutdown().await;
    res
}

pub(super) async fn run_trace(
    cli: &AgentCli,
    cfg: Option<&Path>,
    services: &AgentServices,
    opts: TraceQueryOpts<'_>,
) -> Result<(), String> {
    let TraceQueryOpts { limit, since_seq, kind, as_json, builtin_plugin_roots } = opts;
    let cap = limit.clamp(1, 500);
    let opened = open_existing_store(cli, cfg, services)?;
    let report = match opened {
        Some((path, store)) => {
            let head_seq = store.head_seq()?;
            let mut events = store.events_since(since_seq, Some(cap))?;
            if let Some(pat) = kind {
                events.retain(|ev| event_matches_pattern(pat, &ev.kind));
            }
            let tdb_path = impromptu_host::config::traces_db_path_for_store(&path);
            let (traces_db_path, trace_head_seq, traces) = if tdb_path.is_file() {
                let (t_head, mut rows) =
                    query_traces_via_tape_rpc(&path, cfg, builtin_plugin_roots, since_seq, cap)
                        .await?;
                if let Some(pat) = kind {
                    rows.retain(|tr| event_matches_pattern(pat, &tr.kind));
                }
                (Some(tdb_path.display().to_string()), t_head, rows)
            } else {
                (None, 0, Vec::new())
            };
            TraceReport {
                store_path: Some(path.display().to_string()),
                connected: true,
                head_seq,
                since_seq,
                kind_filter: kind.map(str::to_string),
                events,
                traces_db_path,
                trace_head_seq,
                traces,
            }
        }
        None => TraceReport {
            store_path: services.store_path.as_ref().map(|p| p.display().to_string()),
            connected: false,
            head_seq: 0,
            since_seq,
            kind_filter: kind.map(str::to_string),
            events: Vec::new(),
            traces_db_path: None,
            trace_head_seq: 0,
            traces: Vec::new(),
        },
    };
    if as_json {
        return print_json(&report);
    }
    println!(
        "Store trace: {} (connected={}, head_seq={}, events={})",
        report.store_path.as_deref().unwrap_or("<unconfigured>"),
        report.connected,
        report.head_seq,
        report.events.len()
    );
    for ev in &report.events {
        println!("  #{:<6} {:<20} target={} actor={}", ev.seq, ev.kind, ev.target, ev.actor);
    }
    println!(
        "Turn traces: {} (head_seq={}, traces={})",
        report.traces_db_path.as_deref().unwrap_or("<none>"),
        report.trace_head_seq,
        report.traces.len()
    );
    for tr in &report.traces {
        println!(
            "  #{:<6} {:<20} agent={} turn={}.{}",
            tr.seq, tr.kind, tr.agent_id, tr.turn, tr.step
        );
    }
    Ok(())
}

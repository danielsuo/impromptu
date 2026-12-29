//! RPC server builder and query/rewind handlers for the `impromptu-tape` plugin.

use crate::branch_ops::summarize_abandoned_branch_compact;
#[cfg(feature = "sqlite")]
use crate::stdio_plugin::wait_trajectory_init;
use crate::stdio_plugin::{
    is_tape_group_enabled, tape_callback_decls, TapeEnvConfig, TapeHelloConfig, TapePluginRuntime,
    METHOD_TAPE_BRANCH_SUMMARY, METHOD_TAPE_REWIND, METHOD_TAPE_SKILL_TELEMETRY_TRACES,
    PLUGIN_NAME, PLUGIN_VERSION,
};
#[cfg(feature = "sqlite")]
use crate::trace_db::TraceDb;
#[cfg(feature = "sqlite")]
use crate::trace_wire::{is_remote_store_target, traces_db_path_for_store};
use crate::trace_wire::{SkillUsageRecord, SkillUsageSummary, TraceEntry};
use crate::{
    non_empty, read_compact_tape_log, resolve_tape_target, rewind_tape_turns, split_tape_ref,
    TapeBranchSummary, TapeRewindResult,
};
use impromptu_core::agent::{Message, TurnEventHandleResult};
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, EventHandleResult, EventParams, PluginBuilder,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex as AsyncMutex;

pub const METHOD_TAPE_LOAD: &str = "tape/load";
pub const METHOD_TAPE_LATEST_SEQ: &str = "tape/latest_seq";
pub const METHOD_TAPE_SINCE_SEQ: &str = "tape/since_seq";
pub const METHOD_TAPE_SKILL_USAGE: &str = "tape/skill_usage";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeLoadParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeLoadResult {
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeLatestSeqParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeLatestSeqResult {
    pub seq: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeSinceSeqParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    pub since_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub limit: usize,
    #[serde(default)]
    pub tail: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeSkillUsageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    pub limit: usize,
}

/// Returns the core `tape/*` contract [`impromptu_core::rpc::MethodSpec`] entries.
pub fn tape_contract_methods() -> Vec<impromptu_core::rpc::MethodSpec> {
    vec![
        impromptu_core::rpc::MethodSpec::rpc::<TapeLoadParams, TapeLoadResult>(METHOD_TAPE_LOAD),
        impromptu_core::rpc::MethodSpec::rpc::<TapeLatestSeqParams, TapeLatestSeqResult>(
            METHOD_TAPE_LATEST_SEQ,
        ),
        impromptu_core::rpc::MethodSpec::rpc::<TapeSinceSeqParams, serde_json::Value>(
            METHOD_TAPE_SINCE_SEQ,
        ),
        impromptu_core::rpc::MethodSpec::rpc::<TapeSkillUsageParams, serde_json::Value>(
            METHOD_TAPE_SKILL_USAGE,
        ),
        impromptu_core::rpc::MethodSpec::rpc::<TapeSinceSeqParams, serde_json::Value>(
            METHOD_TAPE_SKILL_TELEMETRY_TRACES,
        ),
    ]
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeSinceSeqResult {
    pub entries: Vec<TraceEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeSkillUsageResult {
    pub usage: Vec<SkillUsageRecord>,
    pub summary: Vec<SkillUsageSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TapeBranchSummaryParams {
    pub tape_path: Option<String>,
    pub fork_node_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeBranchSummaryResult {
    pub branch_summary: TapeBranchSummary,
    pub has_abandoned_branch: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TapeRewindParams {
    pub tape_path: Option<String>,
    #[schemars(range(min = 1))]
    pub steps: Option<usize>,
    pub node_id: Option<String>,
}

#[cfg(feature = "sqlite")]
async fn handle_latest_seq_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: TapeLatestSeqParams,
) -> Result<TapeLatestSeqResult, RpcError> {
    let Some(db) = resolve_query_db(rt, cfg, p.store_path.as_deref()).await? else {
        return Ok(TapeLatestSeqResult { seq: 0 });
    };
    let seq = tokio::task::spawn_blocking(move || db.latest_seq())
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    Ok(TapeLatestSeqResult { seq })
}

#[cfg(not(feature = "sqlite"))]
async fn handle_latest_seq_rpc(
    _rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    _cfg: &TapeEnvConfig,
    _p: TapeLatestSeqParams,
) -> Result<TapeLatestSeqResult, RpcError> {
    Ok(TapeLatestSeqResult { seq: 0 })
}

#[cfg(feature = "sqlite")]
async fn handle_since_seq_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: TapeSinceSeqParams,
) -> Result<TapeSinceSeqResult, RpcError> {
    let Some(db) = resolve_query_db(rt, cfg, p.store_path.as_deref()).await? else {
        return Ok(TapeSinceSeqResult { entries: Vec::new() });
    };
    let limit = if p.limit == 0 { 500 } else { p.limit.clamp(1, 5000) };
    let entries = tokio::task::spawn_blocking(move || {
        if p.tail {
            return match p.agent_id.as_deref() {
                Some(aid) => db.tail(aid, limit),
                None => db.tail_all(limit),
            };
        }
        db.since_seq(p.since_seq, p.agent_id.as_deref(), limit)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    Ok(TapeSinceSeqResult { entries })
}

#[cfg(not(feature = "sqlite"))]
async fn handle_since_seq_rpc(
    _rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    _cfg: &TapeEnvConfig,
    _p: TapeSinceSeqParams,
) -> Result<TapeSinceSeqResult, RpcError> {
    Ok(TapeSinceSeqResult { entries: Vec::new() })
}

#[cfg(feature = "sqlite")]
async fn handle_skill_usage_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: TapeSkillUsageParams,
) -> Result<TapeSkillUsageResult, RpcError> {
    let Some(db) = resolve_query_db(rt, cfg, p.store_path.as_deref()).await? else {
        return Ok(TapeSkillUsageResult { usage: Vec::new(), summary: Vec::new() });
    };
    let limit = if p.limit == 0 { 100 } else { p.limit.clamp(1, 5000) };
    let (usage, summary) = tokio::task::spawn_blocking(move || {
        let u = db.skill_usage(p.agent_id.as_deref(), p.skill.as_deref(), p.turn, limit)?;
        let s = db.skill_usage_summary(p.agent_id.as_deref(), p.skill.as_deref(), limit)?;
        Ok::<_, String>((u, s))
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    Ok(TapeSkillUsageResult { usage, summary })
}

#[cfg(not(feature = "sqlite"))]
async fn handle_skill_usage_rpc(
    _rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    _cfg: &TapeEnvConfig,
    _p: TapeSkillUsageParams,
) -> Result<TapeSkillUsageResult, RpcError> {
    Ok(TapeSkillUsageResult { usage: Vec::new(), summary: Vec::new() })
}

#[cfg(feature = "sqlite")]
async fn handle_skill_telemetry_traces_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: TapeSinceSeqParams,
) -> Result<TapeSinceSeqResult, RpcError> {
    let Some(db) = resolve_query_db(rt, cfg, p.store_path.as_deref()).await? else {
        return Ok(TapeSinceSeqResult { entries: Vec::new() });
    };
    const DEFAULT_SKILL_TELEMETRY_TRACE_LIMIT: usize = 5_000;
    const MAX_SKILL_TELEMETRY_TRACE_LIMIT: usize = 5_000;
    let limit = if p.limit == 0 {
        DEFAULT_SKILL_TELEMETRY_TRACE_LIMIT
    } else {
        p.limit.clamp(1, MAX_SKILL_TELEMETRY_TRACE_LIMIT)
    };
    let entries = tokio::task::spawn_blocking(move || {
        db.skill_telemetry_traces(p.since_seq, p.agent_id.as_deref(), limit)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    Ok(TapeSinceSeqResult { entries })
}

#[cfg(not(feature = "sqlite"))]
async fn handle_skill_telemetry_traces_rpc(
    _rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    _cfg: &TapeEnvConfig,
    _p: TapeSinceSeqParams,
) -> Result<TapeSinceSeqResult, RpcError> {
    Ok(TapeSinceSeqResult { entries: Vec::new() })
}

async fn handle_rewind_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    p: TapeRewindParams,
) -> Result<TapeRewindResult, RpcError> {
    let mut g = rt.lock().await;
    if let Some(r) = g.as_mut() {
        let _ = r.ensure_target_init().await;
    }
    let explicit = p.tape_path.as_deref().and_then(non_empty).map(PathBuf::from);
    let active_path = g.as_ref().and_then(|r| r.tape_path.clone());
    let target_path = match explicit.or_else(|| active_path.clone()) {
        Some(path) => path,
        None => {
            if let Some(err) = g.as_ref().and_then(|r| r.init_error.clone()) {
                return Err(RpcError::new(RpcErrorCode::InternalError, err));
            }
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                "no tape_path specified and no active session tape open",
            ));
        }
    };
    if p.steps == Some(0) {
        return Err(RpcError::new(RpcErrorCode::InvalidParams, "undo steps must be >= 1"));
    }
    let matches_active = active_path.as_deref() == Some(target_path.as_path());
    let (active_open, active_head) = if matches_active {
        if let Some(rec) = g.as_mut().and_then(|r| r.recorder.as_mut()) {
            rec.flush().map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            (rec.is_active(), rec.active_head_id().map(str::to_owned))
        } else {
            (false, None)
        }
    } else {
        (false, None)
    };
    if active_open
        && active_head.is_none()
        && p.node_id.as_deref().and_then(non_empty).is_none()
    {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams,
            "nothing to undo on current tape branch",
        ));
    }
    let res: TapeRewindResult =
        rewind_tape_turns(&target_path, active_head.as_deref(), p.steps, p.node_id.as_deref())
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    if matches_active {
        if let Some(r) = g.as_mut() {
            r.apply_rewind(&target_path, &res)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
        }
    }
    Ok(res)
}

async fn handle_branch_summary_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: TapeBranchSummaryParams,
) -> Result<TapeBranchSummaryResult, RpcError> {
    let explicit = p.tape_path.as_deref().and_then(non_empty);
    let active_path = if explicit.is_none() {
        resolve_active_tape_path(rt).await?
    } else {
        None
    };
    let (path, fork_id) = match (explicit, active_path, cfg.state_dir.as_deref()) {
        (Some(spec), _, Some(dir)) if !std::path::Path::new(split_tape_ref(spec).0).is_file() => {
            resolve_tape_target(dir, spec)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
        }
        (Some(p_str), _, _) => {
            let (p_ref, nid) = split_tape_ref(p_str);
            (PathBuf::from(p_ref), nid.map(str::to_owned))
        }
        (None, Some(ap), _) => (ap, None),
        (None, None, _) => {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                "no tape_path specified and no active session tape open",
            ));
        }
    };
    let fork_node_id = p.fork_node_id.or(fork_id);
    let summary = tokio::task::spawn_blocking(move || {
        let compact = read_compact_tape_log(&path)?;
        summarize_abandoned_branch_compact(&path, &compact, fork_node_id.as_deref())
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let has_abandoned_branch = summary.abandoned_branch_id.is_some();
    Ok(TapeBranchSummaryResult { branch_summary: summary, has_abandoned_branch })
}

fn to_core_event_result(res: TurnEventHandleResult) -> Result<EventHandleResult, RpcError> {
    let encode_err =
        |e: serde_json::Error| RpcError::new(RpcErrorCode::InternalError, format!("encode result: {e}"));
    Ok(EventHandleResult {
        next: res.next.map(serde_json::to_value).transpose().map_err(encode_err)?,
        patch: res.patch.map(serde_json::to_value).transpose().map_err(encode_err)?,
        state: res.state,
        state_patch: res.state_patch,
        emit: res.emit,
        retry: res.retry,
        compact: res.compact,
        decision: res.decision.map(serde_json::to_value).transpose().map_err(encode_err)?,
    })
}

pub fn build_tape_plugin(
    runtime: Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: TapeEnvConfig,
) -> PluginBuilder {
    let cfg_shared: Arc<AsyncMutex<TapeEnvConfig>> = Arc::new(AsyncMutex::new(cfg.clone()));
    let (rt_hello, cfg_hello) = (runtime.clone(), cfg_shared);
    let (rt_ev, cfg_ev) = (runtime.clone(), cfg.clone());
    let (rt_obs, cfg_obs) = (runtime.clone(), cfg.clone());
    let (rt1, cfg1) = (runtime.clone(), cfg.clone());
    let (rt2, cfg2) = (runtime.clone(), cfg.clone());
    let (rt3, cfg3) = (runtime.clone(), cfg.clone());
    let (rt4, cfg4) = (runtime.clone(), cfg.clone());
    let (rt5, rt6, cfg6) = (runtime.clone(), runtime.clone(), cfg.clone());
    let (rt_reload, cfg_reload) = (runtime, cfg);

    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config_schema(serde_json::json!({
            "section": "tape",
            "title": "Tape Recorder Plugin",
            "fields": [
                { "key": "retention_days", "type": "integer", "label": "Retention (days)" },
                { "key": "max_files", "type": "integer", "label": "Max tape files" }
            ]
        }));
    for cb in tape_callback_decls() {
        builder = builder.callback(cb);
    }
    builder
        .on_hello(move |p, reply, _| {
            let mut eff = cfg_hello
                .try_lock()
                .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "tape cfg lock busy"))?;
            eff.apply_hello_checked(&p)
                .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
            let tape_enabled = is_tape_group_enabled(&p.group_configs);
            if !tape_enabled {
                reply.events.clear();
            }
            let initialized =
                TapePluginRuntime::from_config_with_enabled(eff.clone(), &p.agent_id, tape_enabled);
            let mut g = rt_hello.try_lock().map_err(|_| {
                RpcError::new(RpcErrorCode::InternalError, "tape runtime lock busy during hello")
            })?;
            *g = Some(initialized);
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let (rt, cfg) = (rt_reload.clone(), cfg_reload.clone());
            async move {
                if !params.config.is_null() {
                    let _ = TapeHelloConfig::from_plugin_value(&params.config)
                        .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
                }
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| TapePluginRuntime::from_config(cfg, "agent"));
                r.apply_group_reload(&params.group_configs);
                let mut active_groups = Vec::new();
                if r.tape_enabled {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                Ok(ConfigReloadResult { ok: true, active_groups, ..Default::default() })
            }
        })
        .on_event_handle_with_trusted(move |ev: EventParams, trusted| {
            let (rt, cfg) = (rt_ev.clone(), cfg_ev.clone());
            async move {
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| TapePluginRuntime::from_config(cfg, "agent"));
                to_core_event_result(r.handle_event_trusted(ev, &trusted, true).await?)
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let (rt, cfg) = (rt_obs.clone(), cfg_obs.clone());
            async move {
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| TapePluginRuntime::from_config(cfg, "agent"));
                let _ = r
                    .handle_event_trusted(ev, &std::collections::BTreeMap::new(), false)
                    .await?;
                Ok(())
            }
        })
        .rpc_method(METHOD_TAPE_LATEST_SEQ, move |p: TapeLatestSeqParams| {
            let (rt, cfg) = (rt1.clone(), cfg1.clone());
            async move { handle_latest_seq_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_TAPE_SINCE_SEQ, move |p: TapeSinceSeqParams| {
            let (rt, cfg) = (rt2.clone(), cfg2.clone());
            async move { handle_since_seq_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_TAPE_SKILL_USAGE, move |p: TapeSkillUsageParams| {
            let (rt, cfg) = (rt3.clone(), cfg3.clone());
            async move { handle_skill_usage_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_TAPE_SKILL_TELEMETRY_TRACES, move |p: TapeSinceSeqParams| {
            let (rt, cfg) = (rt4.clone(), cfg4.clone());
            async move { handle_skill_telemetry_traces_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_TAPE_REWIND, move |p: TapeRewindParams| {
            let rt = rt5.clone();
            async move { handle_rewind_rpc(&rt, p).await }
        })
        .rpc_method(METHOD_TAPE_BRANCH_SUMMARY, move |p: TapeBranchSummaryParams| {
            let (rt, cfg) = (rt6.clone(), cfg6.clone());
            async move { handle_branch_summary_rpc(&rt, &cfg, p).await }
        })
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W, cfg: TapeEnvConfig) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let runtime: Arc<AsyncMutex<Option<TapePluginRuntime>>> = Arc::default();
    let res = build_tape_plugin(Arc::clone(&runtime), cfg).serve_io(reader, writer).await;
    if let Some(mut r) = runtime.lock().await.take() {
        r.shutdown().await;
    }
    res
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let cfg = TapeEnvConfig::from_env();
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), cfg).await
}

async fn resolve_active_tape_path(
    runtime: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
) -> Result<Option<PathBuf>, RpcError> {
    let mut g = runtime.lock().await;
    let Some(r) = g.as_mut() else {
        return Ok(None);
    };
    let _ = r.ensure_target_init().await;
    if r.tape_path.is_none() {
        if let Some(err) = r.init_error.clone() {
            return Err(RpcError::new(RpcErrorCode::InternalError, err));
        }
    }
    Ok(r.tape_path.clone())
}

#[cfg(feature = "sqlite")]
async fn active_trajectory_db(
    runtime: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
) -> (Option<TraceDb>, Option<PathBuf>) {
    let (init_rx, existing_db, store_path) = {
        let g = runtime.lock().await;
        let init_rx = g.as_ref().and_then(|r| r.trajectory_init.as_ref()).map(|i| i.rx.clone());
        let existing_db =
            g.as_ref().and_then(|r| r.trajectory.as_ref()).map(|traj| traj.db().clone());
        let store_path =
            g.as_ref().and_then(|r| r.store_path.clone()).or_else(|| cfg.store_path.clone());
        (init_rx, existing_db, store_path)
    };
    if let Some(rx) = init_rx {
        if let Some(traj) = wait_trajectory_init(rx).await {
            return (Some(traj.db().clone()), store_path);
        }
    }
    (existing_db, store_path)
}

#[cfg(feature = "sqlite")]
async fn resolve_query_db(
    runtime: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    store_path: Option<&str>,
) -> Result<Option<TraceDb>, RpcError> {
    if let Some(sp) = store_path.and_then(non_empty) {
        let raw = std::path::Path::new(sp);
        let p = if !is_remote_store_target(sp) && raw.file_name().is_some_and(|n| n == "traces.db")
        {
            raw.to_path_buf()
        } else {
            traces_db_path_for_store(raw)
        };
        return tokio::task::spawn_blocking(move || TraceDb::open_readonly(p))
            .await
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e));
    }
    let (active_db, sp) = active_trajectory_db(runtime, cfg).await;
    if let Some(db) = active_db {
        return Ok(Some(db));
    }
    if let Some(sp) = sp.as_deref() {
        let p = traces_db_path_for_store(sp);
        return tokio::task::spawn_blocking(move || TraceDb::open_readonly(p))
            .await
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e));
    }
    Ok(None)
}

//! RPC server builder and query/rewind handlers for the `impromptu-tape` plugin.

use crate::friction::{
    diagnose_friction_with_db, distill_dream_observations, FrictionDiagnosisInput,
    FrictionDiagnosisReport, DreamDistillInput, DreamDistillReport, METHOD_TAPE_DIAGNOSE_FRICTION,
    METHOD_TAPE_DISTILL_DREAM,
};
use crate::lightbulb::{EVENT_TURN_ERROR, LIGHTBULB_EVENTS, LIGHTBULB_NAME};
use crate::skill_telemetry::{
    build_skill_prune_audit, collect_skill_telemetry_with_db, load_input_tapes,
    SkillPruneAuditInput, SkillPruneAuditReport, SkillTelemetryInput, SkillTelemetryReport,
    METHOD_TAPE_SKILL_PRUNE_AUDIT, METHOD_TAPE_SKILL_TELEMETRY, SKILL_PRUNE_AUDIT_NAME,
};
use crate::stdio_plugin::{
    is_tape_group_enabled, parse_lightbulb_group, parse_skill_prune_audit_group,
    tape_callback_decls, wait_trajectory_init, TapeEnvConfig, TapeHelloConfig, TapePluginRuntime,
    EVENT_TRACE_GLOB, EVENT_TURN_DONE, METHOD_TAPE_BRANCH_SUMMARY, METHOD_TAPE_REWIND, PLUGIN_NAME,
    PLUGIN_VERSION,
};
use crate::trace_db::{
    traces_db_path_for_store, SkillUsageRecord, SkillUsageSummary, TraceDb, TraceEntry,
};
use crate::branch_ops::summarize_abandoned_branch_compact;
use crate::{
    non_empty, read_compact_tape_log, read_tape_log, resolve_tape_target, rewind_tape_turns,
    split_tape_ref, TapeBranchSummary, TapeRewindResult,
};
use serde_json::Value;
use impromptu_core::plugin::{ConfigReloadParams, ConfigReloadResult, EventParams};
use impromptu_turn::plugin::PluginBuilder;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_turn::{JsonSchema, Message};
use serde::{Deserialize, Serialize};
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
            if let Some(aid) = p.agent_id.as_deref() {
                return db.tail(aid, limit);
            }
        }
        db.since_seq(p.since_seq, p.agent_id.as_deref(), limit)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    Ok(TapeSinceSeqResult { entries })
}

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

async fn handle_skill_telemetry_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: SkillTelemetryInput,
) -> Result<SkillTelemetryReport, RpcError> {
    let explicit_store = p.store_path.as_deref().and_then(non_empty);
    let has_explicit_tapes = !p.tape_paths.is_empty()
        || p.tape_dir.as_deref().and_then(non_empty).is_some();
    let db = if explicit_store.is_none() && has_explicit_tapes {
        None
    } else {
        resolve_readonly_db(rt, cfg, explicit_store).await?
    };
    let active_tape = if !has_explicit_tapes && db.is_none() {
        resolve_active_tape_path(rt).await?
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let mut tapes = load_input_tapes(&p)?;
        if tapes.is_empty() && !has_explicit_tapes && db.is_none() {
            if let Some(tp) = active_tape.filter(|tp| tp.is_file()) {
                let label = tp.to_string_lossy().into_owned();
                tapes.push((label, read_tape_log(&tp)?));
            }
        }
        collect_skill_telemetry_with_db(db.as_ref(), &tapes, &p)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_skill_prune_audit_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    mut p: SkillPruneAuditInput,
) -> Result<SkillPruneAuditReport, RpcError> {
    if p.low_read_through_pct.is_some_and(|v| v > 100) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams,
            "low_read_through_pct must be <= 100",
        ));
    }
    {
        let g = rt.lock().await;
        if let Some(r) = g.as_ref() {
            let spa = &r.skill_prune_audit;
            if p.telemetry.repo_root.is_none() {
                p.telemetry.repo_root = spa.repo_root.clone();
            }
            if p.telemetry.skill_roots.is_empty() {
                p.telemetry.skill_roots = spa.skill_roots.clone();
            }
            if p.telemetry.skills_manifests.is_empty() {
                p.telemetry.skills_manifests = spa.skills_manifests.clone();
            }
            if p.telemetry.tape_dir.is_none() && p.telemetry.tape_paths.is_empty() {
                p.telemetry.tape_dir = spa.tape_dir.clone();
            }
            p.min_sessions.get_or_insert(spa.min_sessions);
            p.min_hints_for_low_read.get_or_insert(spa.min_hints_for_low_read);
            p.low_read_through_pct.get_or_insert(spa.low_read_through_pct);
            p.max_candidates.get_or_insert(spa.max_candidates);
            if p.model_generation.is_none() {
                p.model_generation = spa.model_generation.clone();
            }
            if p.previous_model_generation.is_none() {
                p.previous_model_generation = r.skill_prune_audit_state.last_model_generation.clone();
            }
        }
    }
    let tel = handle_skill_telemetry_rpc(rt, cfg, p.telemetry.clone()).await?;
    Ok(build_skill_prune_audit(tel, &p, impromptu_store::epoch_now_ms()))
}

async fn handle_diagnose_friction_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: FrictionDiagnosisInput,
) -> Result<FrictionDiagnosisReport, RpcError> {
    let explicit_store = p.store_path.as_deref().and_then(non_empty);
    let explicit_tape = p.tape_path.as_deref().and_then(non_empty).map(PathBuf::from);
    let db = if explicit_store.is_none() && explicit_tape.is_some() {
        None
    } else {
        resolve_readonly_db(rt, cfg, explicit_store).await?
    };
    let active_tape = if explicit_tape.is_none() && db.is_none() {
        resolve_active_tape_path(rt).await?
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let tape_log = if let Some(tp) = explicit_tape {
            Some(read_tape_log(&tp)?)
        } else if db.is_none() {
            active_tape.filter(|tp| tp.is_file()).map(|tp| read_tape_log(&tp)).transpose()?
        } else {
            None
        };
        diagnose_friction_with_db(db.as_ref(), tape_log.as_ref(), &p)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_distill_dream_rpc(
    rt: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    p: DreamDistillInput,
) -> Result<DreamDistillReport, RpcError> {
    let explicit_store = p.store_path.as_deref().and_then(non_empty);
    let explicit_tape = p.tape_path.as_deref().and_then(non_empty).map(PathBuf::from);
    let db = if explicit_store.is_none() && explicit_tape.is_some() {
        None
    } else {
        resolve_readonly_db(rt, cfg, explicit_store).await?
    };
    let active_tape = if explicit_tape.is_none() && db.is_none() {
        resolve_active_tape_path(rt).await?
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let tape_log = if let Some(tp) = explicit_tape {
            Some(read_tape_log(&tp)?)
        } else if db.is_none() {
            active_tape.filter(|tp| tp.is_file()).map(|tp| read_tape_log(&tp)).transpose()?
        } else {
            None
        };
        distill_dream_observations(db.as_ref(), tape_log.as_ref(), &p)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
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
    let (rt7, cfg7) = (runtime.clone(), cfg.clone());
    let (rt8, cfg8) = (runtime.clone(), cfg.clone());
    let (rt9, cfg9) = (runtime.clone(), cfg.clone());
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
            let lightbulb = parse_lightbulb_group(&p.group_configs)
                .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
            let skill_prune_audit = parse_skill_prune_audit_group(&p.group_configs)
                .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
            if !tape_enabled || !lightbulb.enabled || !skill_prune_audit.enabled {
                reply.events.retain(|cb| {
                    let wanted_by_lb =
                        lightbulb.enabled && LIGHTBULB_EVENTS.contains(&cb.pattern.as_str());
                    let wanted_by_spa = skill_prune_audit.enabled
                        && matches!(cb.pattern.as_str(), EVENT_TURN_DONE | EVENT_TRACE_GLOB);
                    let wanted_by_tape = tape_enabled && cb.pattern != EVENT_TURN_ERROR;
                    wanted_by_lb || wanted_by_spa || wanted_by_tape
                });
            }
            let initialized = TapePluginRuntime::from_config_with_groups(
                eff.clone(),
                &p.agent_id,
                tape_enabled,
                lightbulb,
            )
            .with_skill_prune_audit(skill_prune_audit);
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
                r.apply_group_reload(&params.group_configs)
                    .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
                let mut active_groups = Vec::new();
                if r.tape_enabled {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                if r.lightbulb.enabled {
                    active_groups.push(LIGHTBULB_NAME.to_string());
                }
                if r.skill_prune_audit.enabled {
                    active_groups.push(SKILL_PRUNE_AUDIT_NAME.to_string());
                }
                Ok(ConfigReloadResult { ok: true, active_groups, ..Default::default() })
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let (rt, cfg) = (rt_ev.clone(), cfg_ev.clone());
            async move {
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| TapePluginRuntime::from_config(cfg, "agent"));
                r.handle_event(&ev.kind, ev.turn, ev.payload, ev.state, ev.state_meta.as_ref(), true)
                    .await
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let (rt, cfg) = (rt_obs.clone(), cfg_obs.clone());
            async move {
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| TapePluginRuntime::from_config(cfg, "agent"));
                let _ = r
                    .handle_event(
                        &ev.kind,
                        ev.turn,
                        ev.payload,
                        ev.state,
                        ev.state_meta.as_ref(),
                        false,
                    )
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
        .rpc_method(METHOD_TAPE_SKILL_TELEMETRY, move |p: SkillTelemetryInput| {
            let (rt, cfg) = (rt7.clone(), cfg7.clone());
            async move { handle_skill_telemetry_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_TAPE_SKILL_PRUNE_AUDIT, move |p: SkillPruneAuditInput| {
            let (rt, cfg) = (rt8.clone(), cfg8.clone());
            async move { handle_skill_prune_audit_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_TAPE_DIAGNOSE_FRICTION, move |p: FrictionDiagnosisInput| {
            let (rt, cfg) = (rt4.clone(), cfg4.clone());
            async move { handle_diagnose_friction_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_TAPE_DISTILL_DREAM, move |p: DreamDistillInput| {
            let (rt, cfg) = (rt9.clone(), cfg9.clone());
            async move { handle_distill_dream_rpc(&rt, &cfg, p).await }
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

async fn resolve_query_db(
    runtime: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    store_path: Option<&str>,
) -> Result<Option<TraceDb>, RpcError> {
    if let Some(sp) = store_path.and_then(non_empty) {
        let p = traces_db_path_for_store(std::path::Path::new(sp));
        if !p.exists() {
            return Ok(None);
        }
        return tokio::task::spawn_blocking(move || TraceDb::open(p))
            .await
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            .map(Some)
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e));
    }
    let (active_db, sp) = active_trajectory_db(runtime, cfg).await;
    if let Some(db) = active_db {
        return Ok(Some(db));
    }
    if let Some(sp) = sp.as_deref() {
        let p = traces_db_path_for_store(sp);
        if p.exists() {
            return tokio::task::spawn_blocking(move || TraceDb::open(p))
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                .map(Some)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e));
        }
    }
    Ok(None)
}

async fn resolve_readonly_db(
    runtime: &Arc<AsyncMutex<Option<TapePluginRuntime>>>,
    cfg: &TapeEnvConfig,
    store_path: Option<&str>,
) -> Result<Option<TraceDb>, RpcError> {
    if let Some(sp) = store_path.and_then(non_empty) {
        let raw = std::path::Path::new(sp);
        let p = if !impromptu_store::is_remote_store_target(sp)
            && raw.file_name().is_some_and(|n| n == "traces.db")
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

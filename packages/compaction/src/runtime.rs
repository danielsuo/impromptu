//! Non-native `impromptu-compaction` `core::rpc` runtime and NDJSON builder.

use crate::commands::{self, ContextBreakdown, ContextParams};
use crate::contract;
use crate::strategies::{
    capture_prefix_snapshot, summarize_prefix_snapshot, CompactionCheckpointPayload,
    PrefixSnapshot, PrefixSnapshotRequest,
};
use crate::{fixed_floor_tokens, msgs_bytes, sys_text, threshold_for, tok};
use crate::{
    bump, clamp_threshold_for_model_and_window, handle_model_error_for_role, handle_step_done,
    handle_step_start_for_role, handle_step_start_with_meta_anchor, is_context_overflow_error,
    resolve_compaction_config_path, resolve_model_context_window, resolve_model_key,
    state_patch_out, CompactionConfig, HookState, MetaAnchor, COMPACTION_CONFIG_KEY,
    COMPACTION_DONE_EVENT, COMPACTION_LAST_KEY, COMPACTION_LIMIT_REACHED_EVENT,
    COMPACTION_ROTATION_KEY, COMPACTION_STATE_KEY, DEFAULT_COMPACT_TOKENS, DEFAULT_MODEL_KEY,
};
use impromptu_core::pkg::runtime::opt_trimmed;
use crate::contract::{
    CompactParams, CompactResult, CompactionEventResult as EventHandleResult, StatePatch,
    TurnState as State,
};
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, ConfigReloadParams, ConfigReloadResult, EmitMsg, EventParams,
    HelloParams, PluginBuilder, StateMeta, StateView,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::tool::TrustedConfig;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsStr;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const MAX_COMPACTION_PARTITIONS: usize = 64;

type PartitionKey = (String, &'static str, String);

#[derive(Debug, Clone, Default)]
struct PartitionRuntimeState {
    flushed_before_compact: Option<(usize, usize)>,
    meta_anchor: Option<MetaAnchor>,
}

#[derive(Debug, Default)]
struct PartitionRuntimeMap {
    default: PartitionRuntimeState,
    named: BTreeMap<String, PartitionRuntimeState>,
    order: VecDeque<String>,
}

impl PartitionRuntimeMap {
    fn slot_mut(&mut self, key: Option<&str>) -> &mut PartitionRuntimeState {
        let Some(k) = key else {
            return &mut self.default;
        };
        self.order.retain(|existing| existing != k);
        self.order.push_back(k.to_string());
        if !self.named.contains_key(k) {
            while self.named.len() >= MAX_COMPACTION_PARTITIONS {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if oldest != k {
                    self.named.remove(&oldest);
                }
            }
            self.named.insert(k.to_string(), PartitionRuntimeState::default());
        }
        self.named.get_mut(k).expect("inserted partition slot")
    }

    fn slot(&self, key: Option<&str>) -> Option<&PartitionRuntimeState> {
        match key {
            None => Some(&self.default),
            Some(k) => self.named.get(k),
        }
    }
}

#[derive(Deserialize)]
struct CompactEnvelope {
    #[serde(flatten)]
    params: CompactParams,
    #[serde(default)]
    trusted: BTreeMap<String, Value>,
}

impl schemars::JsonSchema for CompactEnvelope {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        CompactParams::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        CompactParams::schema_id()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        CompactParams::json_schema(generator)
    }
}

fn partition_label(part: Option<&PartitionKey>) -> Option<String> {
    part.map(|(alias, tier, acl)| format!("{alias}/{tier}/{acl}"))
}

fn partition_history_path(path: &Path, part: &PartitionKey) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().unwrap_or_else(|| OsStr::new("history.jsonl"));
    Ok(TrustedConfig::partition_dir(parent, &part.0, part.1, &part.2)?.join(file_name))
}

fn strip_partition_history_override(st: &mut State, is_partitioned: bool) {
    if !is_partitioned {
        return;
    }
    if let Some(obj) = st
        .plugin_state
        .get_mut(COMPACTION_CONFIG_KEY)
        .and_then(Value::as_object_mut)
    {
        obj.remove("local_history_path");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchProgressState {
    pub active_branch_id: String,
    pub tip_seq: u64,
    pub tip_record_id: Option<String>,
    pub rewound_below_seq: Option<u64>,
    pub latest_compaction_boundary_seq: u64,
    pub latest_compaction_boundary_id: Option<String>,
}

impl Default for BranchProgressState {
    fn default() -> Self {
        Self {
            active_branch_id: "main".to_string(),
            tip_seq: 0,
            tip_record_id: None,
            rewound_below_seq: None,
            latest_compaction_boundary_seq: 0,
            latest_compaction_boundary_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundJobStatus {
    InFlight,
    Committed(Box<CompactionCheckpointPayload>),
    AbortedStale(String),
    Failed(String),
    Cancelled,
}

#[derive(Debug)]
struct InFlightBackgroundJob {
    cut_record_id: String,
    cut_seq: u64,
    cancel: CancellationToken,
    done_rx: watch::Receiver<BackgroundJobStatus>,
}

#[derive(Debug, Clone)]
struct PendingBackgroundEmit {
    session_id: String,
    emit: EmitMsg,
}

#[derive(Debug)]
struct BackgroundCompactionCoordinator {
    shutdown: CancellationToken,
    branches: Mutex<BTreeMap<String, BranchProgressState>>,
    in_flight: Mutex<BTreeMap<(String, String), InFlightBackgroundJob>>,
    pending_emits: Mutex<VecDeque<PendingBackgroundEmit>>,
    committed: Mutex<Vec<CompactionCheckpointPayload>>,
}

impl Default for BackgroundCompactionCoordinator {
    fn default() -> Self {
        Self {
            shutdown: CancellationToken::new(),
            branches: Mutex::new(BTreeMap::new()),
            in_flight: Mutex::new(BTreeMap::new()),
            pending_emits: Mutex::new(VecDeque::new()),
            committed: Mutex::new(Vec::new()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompactionRuntime {
    pub config: CompactionConfig,
    pub config_err: Option<String>,
    config_override: Arc<Mutex<Option<CompactionConfig>>>,
    host_role: Arc<Mutex<Option<String>>>,
    host_model: Arc<Mutex<Option<String>>>,
    partitions: Arc<Mutex<PartitionRuntimeMap>>,
    allow_events_emit: Arc<AtomicBool>,
    background: Arc<BackgroundCompactionCoordinator>,
}

impl Default for CompactionRuntime {
    fn default() -> Self {
        Self {
            config: CompactionConfig::default(),
            config_err: None,
            config_override: Arc::new(Mutex::new(None)),
            host_role: Arc::new(Mutex::new(None)),
            host_model: Arc::new(Mutex::new(None)),
            partitions: Arc::new(Mutex::new(PartitionRuntimeMap::default())),
            allow_events_emit: Arc::new(AtomicBool::new(true)),
            background: Arc::new(BackgroundCompactionCoordinator::default()),
        }
    }
}

fn resolve_event_session_id(
    payload: &Value,
    st: &State,
    trusted: &BTreeMap<String, Value>,
) -> Option<String> {
    opt_trimmed(payload.get("session_id").and_then(Value::as_str))
        .or_else(|| opt_trimmed(trusted.get("session_id").and_then(Value::as_str)))
        .or_else(|| {
            st.plugin_state
                .get("tape")
                .and_then(|v| v.get("session_id"))
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
        })
}

fn non_default_turn_partition(
    trusted: &BTreeMap<String, Value>,
) -> Result<Option<(String, &'static str, String)>, String> {
    TrustedConfig::non_default_turn_partition_with_stores(
        trusted.get("turn_store"),
        trusted.get("stores"),
    )
}

fn parse_agent_state(
    plugin_name: &str,
    kind: &str,
    state: Option<Value>,
) -> Result<State, RpcError> {
    let raw = state.ok_or_else(|| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!(
                "{plugin_name} '{kind}' callback requires include_state = true (missing state)"
            ),
        )
    })?;
    serde_json::from_value::<State>(raw).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{plugin_name} '{kind}' callback received invalid agent State: {e}"),
        )
    })
}

fn ok_result(patch: Option<StatePatch>, retry: bool) -> EventHandleResult {
    EventHandleResult {
        patch,
        retry,
        ..Default::default()
    }
}

impl CompactionRuntime {
    pub fn from_config(config: CompactionConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Self {
        match cfg_path {
            Some(p) => match CompactionConfig::load_from_config_path(p) {
                Ok(config) => Self::from_config(config),
                Err(err) => Self {
                    config_err: Some(err),
                    ..Self::default()
                },
            },
            None => Self::default(),
        }
    }

    pub fn set_host_identity(&self, role: Option<&str>, model: Option<&str>) {
        *self.host_role.lock().unwrap_or_else(|e| e.into_inner()) = opt_trimmed(role);
        *self.host_model.lock().unwrap_or_else(|e| e.into_inner()) = opt_trimmed(model);
    }

    pub fn active_role(&self) -> Option<String> {
        self.host_role.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn active_host_model(&self) -> Option<String> {
        self.host_model.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn active_config_with_host_model(&self) -> CompactionConfig {
        let mut cfg = self.active_config();
        if cfg.model.is_none() {
            cfg.model = self.active_host_model();
        }
        cfg
    }

    fn active_config_for_partition(
        &self,
        part: Option<&PartitionKey>,
    ) -> Result<CompactionConfig, RpcError> {
        let mut cfg = self.active_config_with_host_model();
        if let (Some(p), Some(ref hist)) = (part, cfg.local_history_path.clone()) {
            cfg.local_history_path = Some(
                partition_history_path(hist, p)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?,
            );
        }
        Ok(cfg)
    }

    /// Validates and applies a `plugin/hello` or `config/reload` `config` payload atomically.
    ///
    /// - `Value::Null` clears any prior override and restores the runtime's base `self.config`.
    /// - Valid JSON objects override `CompactionConfig` fields for subsequent RPC calls.
    /// - Unknown keys, `Some(0)` positive-bounded fields, invalid `role_thresholds`, non-objects,
    ///   or malformed values fail closed with `InvalidParams` (`-32602`) without mutating state.
    pub fn apply_hello_config(&self, raw: &Value) -> Result<(), RpcError> {
        if raw.is_null() {
            let mut guard = self
                .config_override
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = None;
            return Ok(());
        }
        let parsed = CompactionConfig::from_plugin_value(raw)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let mut guard = self
            .config_override
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(parsed);
        Ok(())
    }

    /// Atomically applies a live `config/reload` request, failing closed on invalid overrides.
    pub fn apply_config_reload(
        &self,
        params: &ConfigReloadParams,
    ) -> Result<ConfigReloadResult, RpcError> {
        let raw = if !params.config.is_null() {
            &params.config
        } else {
            params.group_config(contract::PLUGIN_NAME).unwrap_or(&Value::Null)
        };
        self.apply_hello_config(raw)?;
        let enabled = params.group_enabled(contract::PLUGIN_NAME, true);
        let active_groups =
            if enabled { vec![contract::PLUGIN_NAME.to_string()] } else { Vec::new() };
        Ok(ConfigReloadResult {
            ok: true,
            active_groups,
            tools: Vec::new(),
            events: Vec::new(),
        })
    }

    fn active_config(&self) -> CompactionConfig {
        self.config_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| self.config.clone())
    }

    fn maybe_attach_emits(&self, st: &State, res: &mut EventHandleResult) -> Option<(usize, usize)> {
        if !self.allow_events_emit.load(Ordering::Acquire) {
            return None;
        }
        let mut hook = res
            .patch
            .as_ref()
            .and_then(|p| p.plugin_state_patch.get(COMPACTION_STATE_KEY))
            .map(|v| {
                let mut patched_st = st.clone();
                patched_st
                    .plugin_state
                    .insert(COMPACTION_STATE_KEY.into(), v.clone());
                HookState::from_state(&patched_st)
            })
            .unwrap_or_else(|| HookState::from_state(st));
        let mut changed = false;
        if hook.compaction_count > hook.emitted_done_count {
            if let Some(payload) = res
                .patch
                .as_ref()
                .and_then(|p| p.plugin_state_patch.get(COMPACTION_LAST_KEY))
                .or_else(|| st.plugin_state.get(COMPACTION_LAST_KEY))
                .filter(|p| {
                    p.get("compaction_count").and_then(Value::as_u64)
                        == Some(hook.compaction_count as u64)
                        && p.get("freed_tokens").and_then(Value::as_u64).is_some_and(|f| f > 0)
                })
                .cloned()
            {
                hook.emitted_done_count = hook.compaction_count;
                changed = true;
                res.emit.push(EmitMsg {
                    kind: COMPACTION_DONE_EVENT.into(),
                    payload,
                    ..Default::default()
                });
            }
        }
        if hook.limit_reached && hook.compaction_count > hook.emitted_limit_count {
            let payload = res
                .patch
                .as_ref()
                .and_then(|p| p.plugin_state_patch.get(COMPACTION_ROTATION_KEY))
                .or_else(|| st.plugin_state.get(COMPACTION_ROTATION_KEY))
                .cloned()
                .unwrap_or_else(|| {
                    json!({
                        "compaction_count": hook.compaction_count,
                        "compaction_limit": self.active_config().compaction_limit,
                    })
                });
            hook.emitted_limit_count = hook.compaction_count;
            changed = true;
            res.emit.push(EmitMsg {
                kind: COMPACTION_LIMIT_REACHED_EVENT.into(),
                payload,
                ..Default::default()
            });
        }
        if !changed {
            return None;
        }
        let patch = res.patch.get_or_insert_with(StatePatch::default);
        patch
            .plugin_state_patch
            .insert(COMPACTION_STATE_KEY.into(), hook.to_value());
        Some((hook.emitted_done_count, hook.emitted_limit_count))
    }

    fn arm_compact_reply(&self, part_key: Option<&str>, st: &State) -> EventHandleResult {
        let mut res = EventHandleResult {
            compact: true,
            ..Default::default()
        };
        let flushed = self.maybe_attach_emits(st, &mut res);
        self.partitions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot_mut(part_key)
            .flushed_before_compact = flushed;
        res
    }

    fn apply_flushed_watermarks(
        &self,
        part_key: Option<&str>,
        st: &State,
        patch: &mut Option<StatePatch>,
    ) {
        let flushed = {
            let mut guard = self.partitions.lock().unwrap_or_else(|e| e.into_inner());
            match part_key {
                None => guard.default.flushed_before_compact.take(),
                Some(k) => guard.named.get_mut(k).and_then(|s| s.flushed_before_compact.take()),
            }
        };
        let Some((done_wm, limit_wm)) = flushed else {
            return;
        };
        let p = patch.get_or_insert_with(StatePatch::default);
        let mut hook = p
            .plugin_state_patch
            .get(COMPACTION_STATE_KEY)
            .map(|v| {
                let mut patched_st = st.clone();
                patched_st.plugin_state.insert(COMPACTION_STATE_KEY.into(), v.clone());
                HookState::from_state(&patched_st)
            })
            .unwrap_or_else(|| HookState::from_state(st));
        hook.emitted_done_count = hook.emitted_done_count.max(done_wm);
        hook.emitted_limit_count = hook.emitted_limit_count.max(limit_wm);
        p.plugin_state_patch.insert(COMPACTION_STATE_KEY.into(), hook.to_value());
    }

    pub fn handle_event(
        &self,
        kind: &str,
        payload: Value,
        state: Option<Value>,
    ) -> Result<EventHandleResult, RpcError> {
        self.handle_event_with_meta(kind, payload, state, None)
    }

    pub fn handle_event_with_meta(
        &self,
        kind: &str,
        payload: Value,
        state: Option<Value>,
        state_meta: Option<&StateMeta>,
    ) -> Result<EventHandleResult, RpcError> {
        self.handle_event_with_trusted(kind, payload, state, state_meta, &BTreeMap::new())
    }

    pub fn handle_event_with_trusted(
        &self,
        kind: &str,
        payload: Value,
        state: Option<Value>,
        state_meta: Option<&StateMeta>,
        trusted: &BTreeMap<String, Value>,
    ) -> Result<EventHandleResult, RpcError> {
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let bad = |e: String| RpcError::new(RpcErrorCode::InvalidParams, e);
        let part = non_default_turn_partition(trusted).map_err(bad)?;
        let part_label = partition_label(part.as_ref());
        let part_key = part_label.as_deref();
        let mut st = parse_agent_state(contract::PLUGIN_NAME, kind, state)?;
        strip_partition_history_override(&mut st, part.is_some());
        let active_cfg = self.active_config_for_partition(part.as_ref())?;
        let trusted_role = self.active_role();
        let event_session_id = resolve_event_session_id(&payload, &st, trusted);
        if let Some(meta) = state_meta.filter(|_| st.messages.is_empty()) {
            let mut res = match kind {
                contract::EVENT_STEP_START => {
                    let cfg = active_cfg
                        .effective_for_state_with_role(&st, trusted_role.as_deref())
                        .map_err(bad)?;
                    let prev = HookState::from_state(&st);
                    let mut hook = prev.clone();
                    let model_key =
                        resolve_model_key(&cfg, &payload, meta.model.as_deref(), &hook);
                    if model_key != DEFAULT_MODEL_KEY {
                        hook.last_model = Some(model_key.clone());
                    }
                    let raw_t = cfg
                        .threshold_tokens
                        .unwrap_or(DEFAULT_COMPACT_TOKENS)
                        .min(u32::MAX as usize) as u32;
                    let context_window = resolve_model_context_window(&st, &payload, &model_key);
                    let base_t = clamp_threshold_for_model_and_window(
                        raw_t,
                        0,
                        &hook,
                        &model_key,
                        context_window,
                    );
                    hook.last_thresh = base_t;
                    if meta.message_count == 0 {
                        self.clear_meta_anchor(part_key);
                        (hook.cooldown, hook.anchor, hook.prefix_anchor, hook.awaiting_reply) =
                            (0, None, None, false);
                        ok_result(
                            state_patch_out(&st, &prev, &hook, None, None, None),
                            false,
                        )
                    } else {
                        let eff_tok = self.estimate_meta_tokens(
                            part_key,
                            meta,
                            hook.compaction_count,
                            &model_key,
                        );
                        if base_t == 0 || eff_tok <= base_t.max(hook.cooldown) {
                            if base_t == 0
                                || eff_tok <= crate::strategies::proactive_ceiling_tokens(base_t)
                            {
                                hook.cooldown = 0;
                            }
                            ok_result(
                                state_patch_out(&st, &prev, &hook, None, None, None),
                                false,
                            )
                        } else {
                            let mut armed = self.arm_compact_reply(part_key, &st);
                            if self.allow_events_emit.load(Ordering::Acquire) {
                                armed.emit.extend(
                                    self.drain_pending_background_emits_opt(
                                        event_session_id.as_deref(),
                                    ),
                                );
                            }
                            return Ok(armed);
                        }
                    }
                }
                contract::EVENT_STEP_DONE => {
                    if payload.get("error").is_some_and(|v| !v.is_null()) {
                        ok_result(None, false)
                    } else {
                        let prev = HookState::from_state(&st);
                        let mut hook = prev.clone();
                        let tokens_in = payload
                            .get("tokens_in")
                            .or_else(|| payload.pointer("/reply/tokens_in"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let tokens_out = payload
                            .get("tokens_out")
                            .or_else(|| payload.pointer("/reply/tokens_out"))
                            .and_then(Value::as_u64)
                            .filter(|&n| n > 0)
                            .unwrap_or_else(|| {
                                payload
                                    .get("text")
                                    .or_else(|| payload.pointer("/reply/text"))
                                    .and_then(Value::as_str)
                                    .map_or(0, |t| t.len().div_ceil(4) as u64)
                            });
                        let ti = tokens_in.min(u32::MAX as u64) as u32;
                        let t = hook.last_thresh;
                        if std::mem::take(&mut hook.awaiting_reply)
                            && t > 0
                            && ti > crate::strategies::proactive_ceiling_tokens(t)
                        {
                            bump(&mut hook.cooldown, ti.max(t), t);
                        }
                        if tokens_in > 0 && meta.message_count > 0 && meta.approx_bytes > 0 {
                            let eff_cfg = active_cfg
                                .effective_for_state_with_role(&st, trusted_role.as_deref())
                                .map_err(bad)?;
                            let model = resolve_model_key(
                                &eff_cfg,
                                &Value::Null,
                                meta.model.as_deref(),
                                &hook,
                            );
                            self.partitions
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .slot_mut(part_key)
                                .meta_anchor = Some(MetaAnchor {
                                    tokens: tokens_in.saturating_add(tokens_out),
                                    message_count: meta.message_count,
                                    approx_bytes: meta.approx_bytes,
                                    compaction_count: hook.compaction_count,
                                    turns: meta.turns,
                                    model,
                                });
                        }
                        self.maybe_spawn_background_from_event(
                            &active_cfg,
                            &payload,
                            &st,
                            trusted_role.as_deref(),
                        );
                        ok_result(state_patch_out(&st, &prev, &hook, None, None, None), false)
                    }
                }
                contract::EVENT_MODEL_ERROR => {
                    let err = payload.get("error").and_then(Value::as_str).unwrap_or("");
                    if !is_context_overflow_error(err) || meta.message_count == 0 {
                        ok_result(None, false)
                    } else {
                        let _cfg = active_cfg
                            .effective_for_state_with_role(&st, trusted_role.as_deref())
                            .map_err(bad)?;
                        let mut armed = self.arm_compact_reply(part_key, &st);
                        if self.allow_events_emit.load(Ordering::Acquire) {
                            armed.emit.extend(
                                self.drain_pending_background_emits_opt(
                                    event_session_id.as_deref(),
                                ),
                            );
                        }
                        return Ok(armed);
                    }
                }
                _ => ok_result(None, false),
            };
            self.maybe_attach_emits(&st, &mut res);
            if self.allow_events_emit.load(Ordering::Acquire) {
                res.emit.extend(
                    self.drain_pending_background_emits_opt(event_session_id.as_deref()),
                );
            }
            return Ok(res);
        }
        let mut res = match kind {
            contract::EVENT_STEP_START => {
                let patch = handle_step_start_for_role(
                    &active_cfg,
                    &payload,
                    &st,
                    trusted_role.as_deref(),
                )
                .map_err(bad)?;
                ok_result(patch, false)
            }
            contract::EVENT_STEP_DONE => {
                let res = ok_result(handle_step_done(&payload, &st), false);
                self.maybe_spawn_background_from_event(&active_cfg, &payload, &st, trusted_role.as_deref());
                res
            }
            "turn.done" => {
                self.maybe_spawn_background_from_event(&active_cfg, &payload, &st, trusted_role.as_deref());
                ok_result(None, false)
            }
            contract::EVENT_MODEL_ERROR => {
                let (patch, retry) = handle_model_error_for_role(
                    &active_cfg,
                    &payload,
                    &st,
                    trusted_role.as_deref(),
                )
                .map_err(bad)?;
                ok_result(patch, retry)
            }
            _ => ok_result(None, false),
        };
        if res.patch.as_ref().is_some_and(|p| p.replace_messages.is_some()) {
            self.clear_meta_anchor(part_key);
        }
        self.maybe_attach_emits(&st, &mut res);
        if self.allow_events_emit.load(Ordering::Acquire) {
            res.emit.extend(self.drain_pending_background_emits_opt(event_session_id.as_deref()));
        }
        Ok(res)
    }

    pub fn record_branch_progress(
        &self,
        session_id: &str,
        branch_id: &str,
        tip_seq: u64,
        tip_record_id: Option<&str>,
    ) {
        let mut branches = self
            .background
            .branches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = branches.entry(session_id.to_string()).or_default();
        if entry.active_branch_id != branch_id {
            entry.active_branch_id = branch_id.to_string();
            entry.rewound_below_seq = None;
            entry.latest_compaction_boundary_seq = 0;
            entry.latest_compaction_boundary_id = None;
        }
        entry.tip_seq = entry.tip_seq.max(tip_seq);
        if let Some(tid) = tip_record_id.map(str::trim).filter(|s| !s.is_empty()) {
            entry.tip_record_id = Some(tid.to_string());
        }
    }

    pub fn record_branch_rewind(&self, session_id: &str, branch_id: &str, target_seq: u64) {
        let mut branches = self
            .background
            .branches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = branches.entry(session_id.to_string()).or_default();
        entry.active_branch_id = branch_id.to_string();
        entry.tip_seq = target_seq;
        entry.rewound_below_seq = Some(
            entry
                .rewound_below_seq
                .map_or(target_seq, |prev| prev.min(target_seq)),
        );
        drop(branches);
        let in_flight = self
            .background
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(job) = in_flight.get(&(session_id.to_string(), branch_id.to_string())) {
            if job.cut_seq > target_seq {
                job.cancel.cancel();
            }
        }
    }

    pub fn record_committed_compaction_boundary(
        &self,
        session_id: &str,
        branch_id: &str,
        boundary_seq: u64,
        boundary_record_id: &str,
    ) {
        let mut branches = self
            .background
            .branches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = branches.entry(session_id.to_string()).or_insert_with(|| BranchProgressState {
            active_branch_id: branch_id.to_string(),
            ..Default::default()
        });
        if entry.active_branch_id != branch_id {
            return;
        }
        if boundary_seq >= entry.latest_compaction_boundary_seq {
            entry.latest_compaction_boundary_seq = boundary_seq;
            entry.latest_compaction_boundary_id = Some(boundary_record_id.to_string());
        }
    }

    pub fn branch_progress(&self, session_id: &str) -> Option<BranchProgressState> {
        self.background
            .branches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
    }

    pub fn shutdown_background_compactions(&self) {
        self.background.shutdown.cancel();
    }

    pub fn is_background_job_in_flight(&self, session_id: &str, branch_id: &str) -> bool {
        self.background
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&(session_id.to_string(), branch_id.to_string()))
    }

    pub fn drain_pending_background_emits(&self) -> Vec<EmitMsg> {
        self.background
            .pending_emits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .map(|p| p.emit)
            .collect()
    }

    pub fn drain_pending_background_emits_for_session(&self, session_id: &str) -> Vec<EmitMsg> {
        self.drain_pending_background_emits_opt(Some(session_id))
    }

    fn drain_pending_background_emits_opt(&self, session_id: Option<&str>) -> Vec<EmitMsg> {
        let Some(sid) = session_id else {
            return Vec::new();
        };
        let mut queue = self
            .background
            .pending_emits
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut matched = Vec::new();
        let mut kept = VecDeque::with_capacity(queue.len());
        while let Some(item) = queue.pop_front() {
            if item.session_id == sid {
                matched.push(item.emit);
            } else {
                kept.push_back(item);
            }
        }
        *queue = kept;
        matched
    }

    pub fn committed_background_checkpoints(&self) -> Vec<CompactionCheckpointPayload> {
        self.background
            .committed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn try_commit_background_boundary(
        &self,
        snap: &PrefixSnapshot,
        ckpt: &CompactionCheckpointPayload,
    ) -> Result<(), String> {
        let mut branches = self
            .background
            .branches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let st = branches
            .entry(snap.session_id.clone())
            .or_insert_with(|| BranchProgressState {
                active_branch_id: snap.branch_id.clone(),
                tip_seq: snap.cut_seq,
                tip_record_id: Some(snap.cut_record_id.clone()),
                ..Default::default()
            });
        if st.active_branch_id != snap.branch_id {
            return Err(format!(
                "branch switched from '{}' to '{}' while background compaction ran",
                snap.branch_id, st.active_branch_id
            ));
        }
        if st.rewound_below_seq.is_some_and(|rw| rw < snap.cut_seq) || st.tip_seq < snap.cut_seq {
            return Err(format!(
                "branch rewound past cut_record_id '{}' (cut_seq={}, tip_seq={}, rewound_below={:?})",
                snap.cut_record_id, snap.cut_seq, st.tip_seq, st.rewound_below_seq
            ));
        }
        if st.latest_compaction_boundary_seq >= snap.cut_seq && st.latest_compaction_boundary_seq > 0
        {
            return Err(format!(
                "newer compaction checkpoint (seq={}) landed concurrently past cut_seq={}",
                st.latest_compaction_boundary_seq, snap.cut_seq
            ));
        }
        if ckpt.boundary_seq >= st.latest_compaction_boundary_seq {
            st.latest_compaction_boundary_seq = ckpt.boundary_seq;
            st.latest_compaction_boundary_id = Some(ckpt.boundary_record_id.clone());
        }
        Ok(())
    }

    /// Spawns a non-blocking background compaction task for `(snapshot.session_id,
    /// snapshot.branch_id)` using [`summarize_prefix_snapshot`]. Returns `Ok(false)` if a
    /// background job is already in flight for that `(session_id, branch_id)`.
    pub fn spawn_background_compaction(&self, snapshot: PrefixSnapshot) -> Result<bool, String> {
        self.spawn_background_compaction_with(snapshot, |snap| async move {
            summarize_prefix_snapshot(&snap)
        })
    }

    /// Spawns a non-blocking background compaction task with a custom async summarizer.
    pub fn spawn_background_compaction_with<F, Fut>(
        &self,
        snapshot: PrefixSnapshot,
        summarizer: F,
    ) -> Result<bool, String>
    where
        F: FnOnce(PrefixSnapshot) -> Fut + Send + 'static,
        Fut: Future<Output = Result<CompactionCheckpointPayload, String>> + Send + 'static,
    {
        if snapshot.prefix_messages.is_empty() {
            return Err("cannot spawn background compaction on empty prefix".into());
        }
        if !crate::strategies::tool_pairing_is_valid(&snapshot.prefix_messages) {
            return Err("PrefixSnapshot violated tool_pairing_is_valid()".into());
        }
        let rt_handle = tokio::runtime::Handle::try_current()
            .map_err(|e| format!("background compaction requires active tokio runtime: {e}"))?;
        let key = (snapshot.session_id.clone(), snapshot.branch_id.clone());
        let job_cancel = self.background.shutdown.child_token();
        let (done_tx, done_rx) = watch::channel(BackgroundJobStatus::InFlight);

        {
            let mut in_flight = self
                .background
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if in_flight.contains_key(&key) {
                return Ok(false);
            }
            in_flight.insert(
                key.clone(),
                InFlightBackgroundJob {
                    cut_record_id: snapshot.cut_record_id.clone(),
                    cut_seq: snapshot.cut_seq,
                    cancel: job_cancel.clone(),
                    done_rx,
                },
            );
        }

        // Seed branch tip_seq at least up to cut_seq if not yet recorded.
        self.record_branch_progress(
            &snapshot.session_id,
            &snapshot.branch_id,
            snapshot.cut_seq,
            Some(&snapshot.cut_record_id),
        );

        let rt = self.clone();
        rt_handle.spawn(async move {
            let outcome = tokio::select! {
                _ = job_cancel.cancelled() => BackgroundJobStatus::Cancelled,
                res = summarizer(snapshot.clone()) => match res {
                    Ok(ckpt) => {
                        match rt.try_commit_background_boundary(&snapshot, &ckpt) {
                            Ok(()) => {
                                let count = {
                                    let mut c = rt.background.committed.lock().unwrap_or_else(|e| e.into_inner());
                                    c.push(ckpt.clone());
                                    c.len()
                                };
                                let emit_payload = json!({
                                    "session_id": snapshot.session_id,
                                    "branch_id": snapshot.branch_id,
                                    "compaction_count": count,
                                    "freed_tokens": ckpt.freed_tokens,
                                    "est_tokens_after": ckpt.post_tokens,
                                    "messages_before": snapshot.prefix_messages.len(),
                                    "messages_after": 1,
                                    "reason": "background",
                                    "strategy": ckpt.strategy,
                                    "checkpoint": ckpt,
                                });
                                rt.background
                                    .pending_emits
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .push_back(PendingBackgroundEmit {
                                        session_id: snapshot.session_id.clone(),
                                        emit: EmitMsg {
                                            kind: COMPACTION_DONE_EVENT.into(),
                                            payload: emit_payload,
                                            ..Default::default()
                                        },
                                    });
                                BackgroundJobStatus::Committed(Box::new(ckpt))
                            }
                            Err(reason) => BackgroundJobStatus::AbortedStale(reason),
                        }
                    }
                    Err(e) => BackgroundJobStatus::Failed(e),
                }
            };
            {
                let mut in_flight = rt
                    .background
                    .in_flight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if in_flight
                    .get(&key)
                    .is_some_and(|j| j.cut_record_id == snapshot.cut_record_id && j.cut_seq == snapshot.cut_seq)
                {
                    in_flight.remove(&key);
                }
            }
            let _ = done_tx.send(outcome);
        });

        Ok(true)
    }

    /// Awaits an already-running background compaction job for `(session_id, branch_id)` if one
    /// is in flight, returning `None` if no job is running.
    pub async fn await_in_flight_background(
        &self,
        session_id: &str,
        branch_id: &str,
    ) -> Option<BackgroundJobStatus> {
        let mut rx = {
            let in_flight = self
                .background
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            in_flight
                .get(&(session_id.to_string(), branch_id.to_string()))
                .map(|j| j.done_rx.clone())
        }?;
        loop {
            let status = rx.borrow().clone();
            if !matches!(status, BackgroundJobStatus::InFlight) {
                return Some(status);
            }
            if rx.changed().await.is_err() {
                return Some(rx.borrow().clone());
            }
        }
    }

    /// Used on blocking-threshold or overflow paths: awaits an in-flight background compaction
    /// first to avoid duplicate summarizer calls, falling back to `fallback` only if no usable
    /// background checkpoint committed. Returns `(payload, reused_background_job)`.
    pub async fn await_in_flight_or_compact<F>(
        &self,
        session_id: &str,
        branch_id: &str,
        fallback: F,
    ) -> Result<(CompactionCheckpointPayload, bool), String>
    where
        F: FnOnce() -> Result<CompactionCheckpointPayload, String>,
    {
        if let Some(BackgroundJobStatus::Committed(ckpt)) =
            self.await_in_flight_background(session_id, branch_id).await
        {
            return Ok((*ckpt, true));
        }
        let ckpt = fallback()?;
        self.record_committed_compaction_boundary(
            session_id,
            branch_id,
            ckpt.boundary_seq,
            &ckpt.boundary_record_id,
        );
        Ok((ckpt, false))
    }

    fn maybe_spawn_background_from_event(
        &self,
        active_cfg: &CompactionConfig,
        payload: &Value,
        st: &State,
        trusted_role: Option<&str>,
    ) {
        let Some(session_id) = payload.get("session_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let branch_id = payload
            .get("branch_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("main");
        if let Some(tip_seq) = payload.get("tip_seq").and_then(Value::as_u64) {
            let tip_rec = payload.get("tip_record_id").and_then(Value::as_str);
            self.record_branch_progress(session_id, branch_id, tip_seq, tip_rec);
        }
        let Ok(cfg) = active_cfg.effective_for_state_with_role(st, trusted_role) else {
            return;
        };
        let hook = HookState::from_state(st);
        let model_key = resolve_model_key(&cfg, payload, None, &hook);
        let sys_n = st.messages.iter().take_while(|m| m.role == "system").count();
        let sys = sys_text(&st.messages[..sys_n], &st.system_prompt);
        let ns = &st.messages[sys_n..];
        let floor_tok = fixed_floor_tokens(&sys, &st.tool_specs);
        let context_window = resolve_model_context_window(st, payload, &model_key);
        let eff_blocking = clamp_threshold_for_model_and_window(
            threshold_for(&cfg, &sys, &st.tool_specs),
            floor_tok,
            &hook,
            &model_key,
            context_window,
        );
        let thresholds = cfg.resolve_two_tier_thresholds(eff_blocking, context_window);
        let est_tokens = payload
            .get("est_tokens")
            .and_then(Value::as_u64)
            .map(|t| t.min(u32::MAX as u64) as u32)
            .unwrap_or_else(|| tok(sys.len() + msgs_bytes(ns)));
        if est_tokens < thresholds.background_tokens || self.is_background_job_in_flight(session_id, branch_id) {
            return;
        }
        if let Some(raw_snap) = payload.get("background_snapshot") {
            if let Ok(snap) = serde_json::from_value::<PrefixSnapshot>(raw_snap.clone()) {
                let _ = self.spawn_background_compaction(snap);
            }
            return;
        }
        if let (Some(ids_v), Some(seqs_v)) = (
            payload.get("record_ids").and_then(Value::as_array),
            payload.get("record_seqs").and_then(Value::as_array),
        ) {
            let record_ids: Vec<String> = ids_v
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            let record_seqs: Vec<u64> = seqs_v.iter().filter_map(Value::as_u64).collect();
            let desired_cut = payload
                .get("desired_cut")
                .and_then(Value::as_u64)
                .map_or_else(|| ns.len().saturating_sub(2), |c| c as usize);
            if let Ok(Some(snap)) = capture_prefix_snapshot(PrefixSnapshotRequest {
                session_id,
                branch_id,
                messages: ns,
                record_ids: &record_ids,
                record_seqs: &record_seqs,
                sys_len: sys.len(),
                system_sections: BTreeMap::from([("system".into(), sys)]),
                tool_digests: st.tool_specs.clone(),
                pre_tokens: est_tokens,
                desired_cut,
                focus: payload.get("focus").and_then(Value::as_str),
                cfg: &cfg,
            }) {
                let _ = self.spawn_background_compaction(snap);
            }
        }
    }

    fn clear_meta_anchor(&self, part_key: Option<&str>) {
        let mut guard = self.partitions.lock().unwrap_or_else(|e| e.into_inner());
        match part_key {
            None => guard.default.meta_anchor = None,
            Some(k) => {
                if let Some(slot) = guard.named.get_mut(k) {
                    slot.meta_anchor = None;
                }
            }
        }
    }

    fn estimate_meta_tokens(
        &self,
        part_key: Option<&str>,
        meta: &StateMeta,
        compaction_count: usize,
        model: &str,
    ) -> u32 {
        let mut guard = self.partitions.lock().unwrap_or_else(|e| e.into_inner());
        let anchor_slot = match part_key {
            None => Some(&mut guard.default.meta_anchor),
            Some(k) => guard.named.get_mut(k).map(|s| &mut s.meta_anchor),
        };
        if let Some(slot) = anchor_slot {
            if let Some(ref a) = *slot {
                if a.compaction_count == compaction_count
                    && a.model == model
                    && meta.turns >= a.turns
                    && meta.message_count >= a.message_count
                    && meta.approx_bytes >= a.approx_bytes
                {
                    let delta = (meta.approx_bytes - a.approx_bytes).div_ceil(4);
                    return (a.tokens.min(u32::MAX as u64) as u32)
                        .saturating_add(delta.min(u32::MAX as usize) as u32);
                }
                *slot = None;
            }
        }
        meta.est_tokens.min(u32::MAX as usize) as u32
    }

    pub fn handle_compact(&self, params: CompactParams) -> Result<CompactResult, RpcError> {
        self.handle_compact_with_trusted(params, &BTreeMap::new())
    }

    pub fn handle_compact_with_trusted(
        &self,
        params: CompactParams,
        trusted: &BTreeMap<String, Value>,
    ) -> Result<CompactResult, RpcError> {
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let part = non_default_turn_partition(trusted)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let part_label = partition_label(part.as_ref());
        let part_key = part_label.as_deref();
        let active_cfg = self.active_config_for_partition(part.as_ref())?;
        let trusted_role = self.active_role();
        let mut st = params
            .state
            .and_then(|v| serde_json::from_value::<State>(v).ok())
            .unwrap_or_default();
        strip_partition_history_override(&mut st, part.is_some());
        if st.messages.is_empty() && !params.messages.is_empty() {
            st.messages = Arc::new(params.messages);
        }
        let kind = params.kind.as_deref().unwrap_or(contract::EVENT_STEP_START);
        let payload = params.payload.unwrap_or_default();
        if st.tool_specs.is_empty() {
            if let Some(specs) = payload
                .get("tool_specs")
                .and_then(|v| serde_json::from_value::<Vec<Value>>(v.clone()).ok())
            {
                st.tool_specs = specs;
            }
        }
        let focus = payload
            .get("focus")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let bad = |e: String| RpcError::new(RpcErrorCode::InvalidParams, e);
        if kind == "manual" || focus.is_some() || params.budget.is_some() {
            let out = commands::compact_with_focus_for_role(
                &active_cfg,
                &st,
                focus,
                params.budget,
                trusted_role.as_deref(),
            )
            .map_err(bad)?;
            if out.patch.as_ref().is_some_and(|p| p.replace_messages.is_some()) {
                self.clear_meta_anchor(part_key);
            }
            return Ok(out);
        }
        let meta_anchor = self
            .partitions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot(part_key)
            .and_then(|s| s.meta_anchor.clone());
        let (mut patch, retry) = if kind == contract::EVENT_MODEL_ERROR {
            handle_model_error_for_role(&active_cfg, &payload, &st, trusted_role.as_deref())
                .map_err(bad)?
        } else {
            (
                handle_step_start_with_meta_anchor(
                    &active_cfg,
                    &payload,
                    &st,
                    trusted_role.as_deref(),
                    meta_anchor.as_ref(),
                )
                .map_err(bad)?,
                false,
            )
        };
        if patch.as_ref().is_some_and(|p| p.replace_messages.is_some()) {
            self.clear_meta_anchor(part_key);
        }
        self.apply_flushed_watermarks(part_key, &st, &mut patch);
        let messages = patch
            .as_ref()
            .and_then(|p| p.replace_messages.clone())
            .unwrap_or_else(|| (*st.messages).clone());
        Ok(CompactResult {
            messages,
            patch,
            retry,
        })
    }

    pub fn handle_context(&self, params: ContextParams) -> Result<ContextBreakdown, RpcError> {
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let active_cfg = self.active_config_with_host_model();
        let trusted_role = self.active_role();
        let mut st = match params.state {
            Some(v) if !v.is_null() => serde_json::from_value::<State>(v).map_err(|e| {
                RpcError::new(
                    RpcErrorCode::InvalidParams,
                    format!("invalid state payload: {e}"),
                )
            })?,
            _ => State::default(),
        };
        if st.messages.is_empty() && !params.messages.is_empty() {
            st.messages = Arc::new(params.messages);
        }
        if st.system_prompt.is_empty() {
            if let Some(sp) = params.system_prompt {
                st.system_prompt = sp;
            }
        }
        if st.tool_specs.is_empty() && !params.tool_specs.is_empty() {
            st.tool_specs = params.tool_specs;
        }
        commands::context_breakdown_for_role(&active_cfg, &st, trusted_role.as_deref())
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
    }
}

pub fn plugin_builder(runtime: CompactionRuntime) -> PluginBuilder {
    let rt = Arc::new(runtime);
    let rt_hello = rt.clone();
    let rt_reload = rt.clone();
    let rt_ev = rt.clone();
    let rt_cp = rt.clone();
    let rt_ctx = rt;
    let cb = |pattern: &str| CallbackDecl {
        pattern: pattern.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Meta,
        include_state: true,
        ..CallbackDecl::default()
    };
    PluginBuilder::new(contract::PLUGIN_NAME)
        .version(contract::PLUGIN_VERSION)
        .config::<CompactionConfig>()
        .callbacks(contract::COMPACTION_CONSUMED_EVENTS.iter().map(|p| cb(p)))
        .on_hello(move |params: HelloParams, _, _| {
            rt_hello.apply_hello_config(&params.config)?;
            rt_hello.set_host_identity(
                params.host.role.as_deref(),
                params.host.model.as_deref(),
            );
            let allow = params.granted.iter().any(|g| g == "events.emit" || g == "*");
            rt_hello.allow_events_emit.store(allow, Ordering::Release);
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let rt = rt_reload.clone();
            async move { rt.apply_config_reload(&params) }
        })
        .on_event_handle_with_trusted(move |ev: EventParams, trusted| {
            let rt = rt_ev.clone();
            async move {
                rt.handle_event_with_trusted(
                    &ev.kind,
                    ev.payload,
                    ev.state,
                    ev.state_meta.as_ref(),
                    &trusted,
                )?
                .into_rpc_result()
            }
        })
        .rpc_method(contract::METHOD_CONTEXT_COMPACT, move |req: CompactEnvelope| {
            let rt = rt_cp.clone();
            async move { rt.handle_compact_with_trusted(req.params, &req.trusted) }
        })
        .rpc_method(
            contract::METHOD_COMPACTION_CONTEXT,
            move |params: ContextParams| {
                let rt = rt_ctx.clone();
                async move { rt.handle_context(params) }
            },
        )
}

pub async fn run_plugin_io<R, W>(
    reader: R,
    writer: W,
    runtime: CompactionRuntime,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(runtime).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin(explicit_cfg: Option<&Path>) -> Result<(), String> {
    let cfg_path = resolve_compaction_config_path(explicit_cfg);
    let runtime = CompactionRuntime::from_config_path(cfg_path.as_deref());
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), runtime).await
}

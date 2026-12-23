//! Non-native `impromptu-compaction` `core::rpc` runtime and NDJSON builder.

use crate::commands::{self, ContextBreakdown, ContextParams};
use crate::contract;
use crate::{
    bump, clamp_threshold_for_model_and_window, handle_model_error_for_role, handle_step_done,
    handle_step_start_for_role, handle_step_start_with_meta_anchor, is_context_overflow_error,
    resolve_compaction_config_path, resolve_model_context_window, resolve_model_key,
    state_patch_out, CompactionConfig, HookState, MetaAnchor, COMPACTION_DONE_EVENT,
    COMPACTION_LAST_KEY, COMPACTION_LIMIT_REACHED_EVENT, COMPACTION_ROTATION_KEY,
    COMPACTION_STATE_KEY, DEFAULT_COMPACT_TOKENS, DEFAULT_MODEL_KEY,
};
use impromptu_core::config::opt_trimmed;
use crate::contract::{CompactParams, CompactResult};
use impromptu_core::plugin::{
    CallbackDecl,
    CallbackMode,
    ConfigReloadParams,
    ConfigReloadResult,
    EmitMsg,
    EventParams,
    HelloParams,
    StateMeta,
    StateView,
};
use impromptu_turn::plugin::{parse_agent_state, EventHandleResult, PluginBuilder};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_turn::{StatePatch, TurnState as State};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug, Clone)]
pub struct CompactionRuntime {
    pub config: CompactionConfig,
    pub config_err: Option<String>,
    config_override: Arc<Mutex<Option<CompactionConfig>>>,
    host_role: Arc<Mutex<Option<String>>>,
    host_model: Arc<Mutex<Option<String>>>,
    flushed_before_compact: Arc<Mutex<Option<(usize, usize)>>>,
    meta_anchor: Arc<Mutex<Option<MetaAnchor>>>,
    allow_events_emit: Arc<AtomicBool>,
}

impl Default for CompactionRuntime {
    fn default() -> Self {
        Self {
            config: CompactionConfig::default(),
            config_err: None,
            config_override: Arc::new(Mutex::new(None)),
            host_role: Arc::new(Mutex::new(None)),
            host_model: Arc::new(Mutex::new(None)),
            flushed_before_compact: Arc::new(Mutex::new(None)),
            meta_anchor: Arc::new(Mutex::new(None)),
            allow_events_emit: Arc::new(AtomicBool::new(true)),
        }
    }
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

    fn set_host_identity(&self, role: Option<&str>, model: Option<&str>) {
        *self.host_role.lock().unwrap_or_else(|e| e.into_inner()) = opt_trimmed(role);
        *self.host_model.lock().unwrap_or_else(|e| e.into_inner()) = opt_trimmed(model);
    }

    fn active_role(&self) -> Option<String> {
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

    fn arm_compact_reply(&self, st: &State) -> EventHandleResult {
        let mut res = EventHandleResult {
            compact: true,
            ..Default::default()
        };
        let flushed = self.maybe_attach_emits(st, &mut res);
        *self.flushed_before_compact.lock().unwrap_or_else(|e| e.into_inner()) = flushed;
        res
    }

    fn apply_flushed_watermarks(&self, st: &State, patch: &mut Option<StatePatch>) {
        let Some((done_wm, limit_wm)) = self
            .flushed_before_compact
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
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
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let st = parse_agent_state(contract::PLUGIN_NAME, kind, state)?;
        let active_cfg = self.active_config_with_host_model();
        let trusted_role = self.active_role();
        let bad = |e: String| RpcError::new(RpcErrorCode::InvalidParams, e);
        if let Some(meta) = state_meta.filter(|_| st.messages.is_empty()) {
            match kind {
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
                        self.clear_meta_anchor();
                        (hook.cooldown, hook.anchor, hook.prefix_anchor, hook.awaiting_reply) =
                            (0, None, None, false);
                        let mut res = ok_result(
                            state_patch_out(&st, &prev, &hook, None, None, None),
                            false,
                        );
                        self.maybe_attach_emits(&st, &mut res);
                        return Ok(res);
                    }
                    let eff_tok = self.estimate_meta_tokens(meta, hook.compaction_count, &model_key);
                    if base_t == 0 || eff_tok <= base_t.max(hook.cooldown) {
                        if base_t == 0
                            || eff_tok <= crate::strategies::proactive_ceiling_tokens(base_t)
                        {
                            hook.cooldown = 0;
                        }
                        let mut res = ok_result(
                            state_patch_out(&st, &prev, &hook, None, None, None),
                            false,
                        );
                        self.maybe_attach_emits(&st, &mut res);
                        return Ok(res);
                    }
                    return Ok(self.arm_compact_reply(&st));
                }
                contract::EVENT_STEP_DONE => {
                    if payload.get("error").is_some_and(|v| !v.is_null()) {
                        let mut res = ok_result(None, false);
                        self.maybe_attach_emits(&st, &mut res);
                        return Ok(res);
                    }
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
                        *self.meta_anchor.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(MetaAnchor {
                                tokens: tokens_in.saturating_add(tokens_out),
                                message_count: meta.message_count,
                                approx_bytes: meta.approx_bytes,
                                compaction_count: hook.compaction_count,
                                turns: meta.turns,
                                model,
                            });
                    }
                    let mut res =
                        ok_result(state_patch_out(&st, &prev, &hook, None, None, None), false);
                    self.maybe_attach_emits(&st, &mut res);
                    return Ok(res);
                }
                contract::EVENT_MODEL_ERROR => {
                    let err = payload.get("error").and_then(Value::as_str).unwrap_or("");
                    if !is_context_overflow_error(err) || meta.message_count == 0 {
                        let mut res = ok_result(None, false);
                        self.maybe_attach_emits(&st, &mut res);
                        return Ok(res);
                    }
                    let _cfg = active_cfg
                        .effective_for_state_with_role(&st, trusted_role.as_deref())
                        .map_err(bad)?;
                    return Ok(self.arm_compact_reply(&st));
                }
                _ => return Ok(ok_result(None, false)),
            }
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
            contract::EVENT_STEP_DONE => ok_result(handle_step_done(&payload, &st), false),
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
            self.clear_meta_anchor();
        }
        self.maybe_attach_emits(&st, &mut res);
        Ok(res)
    }

    fn clear_meta_anchor(&self) {
        *self.meta_anchor.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn estimate_meta_tokens(&self, meta: &StateMeta, compaction_count: usize, model: &str) -> u32 {
        let mut guard = self.meta_anchor.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref a) = *guard {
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
            *guard = None;
        }
        meta.est_tokens.min(u32::MAX as usize) as u32
    }

    pub fn handle_compact(&self, params: CompactParams) -> Result<CompactResult, RpcError> {
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let active_cfg = self.active_config_with_host_model();
        let trusted_role = self.active_role();
        let mut st = params
            .state
            .and_then(|v| serde_json::from_value::<State>(v).ok())
            .unwrap_or_default();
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
                self.clear_meta_anchor();
            }
            return Ok(out);
        }
        let meta_anchor = self.meta_anchor.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
            self.clear_meta_anchor();
        }
        self.apply_flushed_watermarks(&st, &mut patch);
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
        .on_event_handle(move |ev: EventParams| {
            let rt = rt_ev.clone();
            async move {
                rt.handle_event_with_meta(&ev.kind, ev.payload, ev.state, ev.state_meta.as_ref())
            }
        })
        .rpc_method(contract::METHOD_CONTEXT_COMPACT, move |req: CompactParams| {
            let rt = rt_cp.clone();
            async move { rt.handle_compact(req) }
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

impl impromptu_core::Plugin for CompactionRuntime {
    fn name(&self) -> &str {
        contract::PLUGIN_NAME
    }

    fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        impromptu_turn::install_host_hooks(ctx);
        if self.active_role().is_none() {
            if let Some(role) = impromptu_turn::ContextTurnExt::trusted(ctx)
                .get("role")
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
            {
                self.set_host_identity(Some(&role), None);
            }
        }
        let rt = self.clone();
        ctx.func(impromptu_core::Func::on(
            contract::PLUGIN_NAME,
            contract::COMPACTION_CONSUMED_EVENTS.iter().copied(),
            move |inp: impromptu_core::Input, _state| {
                let rt = rt.clone();
                async move {
                    let st_val = serde_json::to_value(impromptu_turn::InputTurnExt::turn_state(&inp))
                        .map_err(|e| format!("encode turn state: {e}"))?;
                    let res = rt
                        .handle_event(&inp.event.kind, inp.event.payload, Some(st_val))
                        .map_err(|e| e.message)?;
                    let mut out = impromptu_turn::OutputTurnExt::with_retry(
                        impromptu_core::Output::default(),
                        res.retry,
                    );
                    out = impromptu_turn::OutputTurnExt::with_compact(out, res.compact);
                    if let Some(patch) = res.patch {
                        out = impromptu_turn::OutputTurnExt::with_patch(out, patch);
                    }
                    out.emit = res
                        .emit
                        .into_iter()
                        .map(|em| {
                            impromptu_core::Event::new(em.kind, em.payload).with_priority(em.priority)
                        })
                        .collect();
                    Ok(out)
                }
            },
        ));
        Ok(())
    }
}

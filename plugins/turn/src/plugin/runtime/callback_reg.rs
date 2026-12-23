use super::state_view::build_event_params;
use super::tool_proxy::{
    extract_forwarded_trusted, invoke_blocking_callback, invoke_blocking_callback_trusted,
    invoke_tool_call, BlockingCallbackOpts, TurnStartSystemCache,
};
use impromptu_core::plugin::PreparedSpec;
use super::super::emit::{apply_callback_result_scoped, validate_emit_allowed, validate_patch_namespace};
use impromptu_core::plugin::supervisor::{
    oneshot_sem, run_oneshot_command, EmitInbox, PluginChildHandle,
};
use super::super::{
    CallbackDecl, CallbackMode, EmitMsg, EventHandleResult, EventParams, OnTimeout, PluginSpec,
    StateView, ToolDecl, ToolsListResult, DEFAULT_CALLBACK_TIMEOUT_MS, DEFAULT_TOOL_TIMEOUT_MS,
    METHOD_EVENT_EMIT, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::Request;
use crate::{
    lock_or_recover, matches_event_pattern, Context, ContextTurnExt, Func, FuncToolExt, Input,
    InputTurnExt, Output, StateFn, StatePatch, TurnState as State, TURN_START_EVENT,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Reusable client handle for calling tools and blocking event callbacks on an already-prepared
/// external plugin subprocess.
#[derive(Clone)]
pub struct PluginProxy {
    handle: Arc<PluginChildHandle>,
    spec: PluginSpec,
    tools: Vec<ToolDecl>,
    callbacks: Vec<CallbackDecl>,
    turn_start_cache: Arc<TurnStartSystemCache>,
}

impl PluginProxy {
    pub(crate) fn from_prepared(p: &PreparedSpec) -> Option<Self> {
        Some(Self {
            handle: p.handle.clone()?,
            spec: p.spec.clone(),
            tools: p.tools.clone(),
            callbacks: p.callbacks.clone(),
            turn_start_cache: Arc::new(TurnStartSystemCache::default()),
        })
    }

    pub async fn call_tool(
        &self,
        name: &str,
        args: Value,
        turn: u64,
        is_subagent: bool,
        cancel: Option<&CancellationToken>,
    ) -> Result<Output, String> {
        let timeout_ms = self.tools.iter().find(|t| t.name == name).and_then(|t| t.timeout_ms);
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_TOOL_TIMEOUT_MS).max(1));
        if !self.spec.allow_in_subagent && is_subagent {
            return Err(format!("plugin tool '{name}' is disabled in sub-agents"));
        }
        invoke_tool_call(&self.handle, None, name, args, turn, timeout, cancel).await
    }

    pub async fn list_tools(&self) -> Result<Vec<ToolDecl>, String> {
        let raw = self
            .handle
            .call_raw(METHOD_TOOLS_LIST, json!({}), Some(Duration::from_secs(5)))
            .await?;
        let parsed: ToolsListResult = serde_json::from_value(raw)
            .map_err(|e| format!("plugin '{}' invalid tools/list reply: {e}", self.spec.name))?;
        Ok(parsed.tools)
    }

    pub async fn list_methods(&self) -> Result<Vec<impromptu_core::rpc::MethodSpec>, String> {
        let raw = self
            .handle
            .call_raw(impromptu_core::rpc::RPC_METHODS_METHOD, Value::Null, Some(Duration::from_secs(5)))
            .await?;
        serde_json::from_value(raw)
            .map_err(|e| format!("plugin '{}' invalid rpc/methods reply: {e}", self.spec.name))
    }

    pub async fn call_rpc(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        self.handle.call_raw(method, params, timeout).await
    }

    pub async fn call_callback(
        &self,
        kind: &str,
        turn: u64,
        payload: Value,
        state: Option<&State>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Output, String> {
        let cb = self
            .callbacks
            .iter()
            .find(|c| c.pattern == kind)
            .or_else(|| self.callbacks.iter().find(|c| matches_event_pattern(&c.pattern, kind)));
        let timeout = Duration::from_millis(
            cb.and_then(|c| c.timeout_ms).unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1),
        );
        let on_timeout = cb.map_or(OnTimeout::FailClosed, |c| c.on_timeout);
        let view = cb.map_or(StateView::None, CallbackDecl::effective_state_view);
        let params = match state {
            Some(s) => build_event_params(
                &self.spec.name,
                view,
                kind,
                turn,
                &payload,
                s,
                Some(&self.handle.delta_cursor),
            ),
            None => EventParams {
                kind: kind.to_string(),
                turn,
                payload,
                state: None,
                state_meta: None,
            },
        };
        let state_fn: Option<StateFn> = state.map(|s| {
            let map = Arc::new(s.plugin_state.clone());
            Arc::new(move |key: String| {
                let val = map.get(&key).cloned();
                Box::pin(async move { Ok(val) }) as impromptu_core::BoxFut<_>
            }) as StateFn
        });
        let allow_foreign = matches!(view, StateView::Full | StateView::Delta);
        let _state_guard = self.handle.enter_state(state_fn, allow_foreign);
        invoke_blocking_callback(
            &self.handle,
            &self.spec,
            params,
            state,
            BlockingCallbackOpts {
                timeout,
                on_timeout,
                cancel,
                turn_start_cache: Some(&self.turn_start_cache),
            },
        )
        .await
    }

    pub async fn call_callback_with_state_fn(
        &self,
        kind: &str,
        turn: u64,
        payload: Value,
        state: Option<StateFn>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Output, String> {
        let cb = self
            .callbacks
            .iter()
            .find(|c| c.pattern == kind)
            .or_else(|| self.callbacks.iter().find(|c| matches_event_pattern(&c.pattern, kind)));
        let timeout = Duration::from_millis(
            cb.and_then(|c| c.timeout_ms).unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1),
        );
        let on_timeout = cb.map_or(OnTimeout::FailClosed, |c| c.on_timeout);
        let view = cb.map_or(StateView::None, CallbackDecl::effective_state_view);
        let allow_foreign = matches!(view, StateView::Full | StateView::Delta);
        let params = EventParams {
            kind: kind.to_string(),
            turn,
            payload,
            state: None,
            state_meta: None,
        };
        let _state_guard = self.handle.enter_state(state, allow_foreign);
        invoke_blocking_callback(
            &self.handle,
            &self.spec,
            params,
            None,
            BlockingCallbackOpts {
                timeout,
                on_timeout,
                cancel,
                turn_start_cache: Some(&self.turn_start_cache),
            },
        )
        .await
    }
}

fn encode_oneshot_event(
    plugin_name: &str,
    cb: &CallbackDecl,
    inp: &Input,
    state: &State,
) -> Result<Vec<u8>, String> {
    let params = build_event_params(
        plugin_name,
        cb.effective_state_view(),
        inp.kind(),
        inp.turn(),
        inp.payload(),
        state,
        None,
    );
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "method": "event/handle",
        "params": params,
    }))
    .map_err(|e| e.to_string())
}

async fn invoke_oneshot_blocking(
    plugin_name: &str,
    cb: &CallbackDecl,
    spec: &PluginSpec,
    inp: &Input,
    state: &State,
) -> Result<Output, String> {
    let Some(cmd) = cb.command.as_deref() else {
        return Err(format!("plugin callback '{}' missing command", cb.pattern));
    };
    let ev_json = encode_oneshot_event(plugin_name, cb, inp, state)?;
    let timeout =
        Duration::from_millis(cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1));
    let cancel = inp.ctx().map(|c| &c.cancel);
    match run_oneshot_command(cmd, &spec.cwd, &spec.env, &ev_json, timeout, cancel).await? {
        Err("timed out") => match cb.on_timeout {
            OnTimeout::FailOpen => Ok(Output::default()),
            OnTimeout::FailClosed => {
                Err(format!("plugin one-shot callback '{plugin_name}:{}' timed out", cb.pattern))
            }
        },
        Err(other) => {
            Err(format!("plugin one-shot callback '{plugin_name}:{}' {other}", cb.pattern))
        }
        Ok((code, stdout, stderr)) => {
            let trimmed = stdout.trim();
            if trimmed.is_empty() {
                return if code == 0 {
                    Ok(Output::default())
                } else {
                    Err(format!(
                        "plugin one-shot callback '{plugin_name}' exited {code}: {}",
                        stderr.trim()
                    ))
                };
            }
            let val: Value = serde_json::from_str(trimmed).map_err(|e| {
                format!("plugin one-shot callback '{plugin_name}' invalid JSON stdout: {e}")
            })?;
            if !val["ok"].as_bool().unwrap_or(code == 0) {
                return Err(val["error"].as_str().map(str::to_string).unwrap_or_else(|| {
                    format!("plugin one-shot '{plugin_name}' denied (exit {code})")
                }));
            }
            let next = val
                .get("next")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<State>(v.clone()))
                .transpose()
                .map_err(|e| format!("invalid next state from '{plugin_name}': {e}"))?;
            let patch = val
                .get("patch")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<StatePatch>(v.clone()))
                .transpose()
                .map_err(|e| format!("invalid state patch from '{plugin_name}': {e}"))?;
            if let Some(ref p) = patch {
                validate_patch_namespace(plugin_name, p)?;
            }
            let state_patch = val
                .get("state_patch")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<BTreeMap<String, Option<Value>>>(v.clone()))
                .transpose()
                .map_err(|e| format!("invalid state_patch from '{plugin_name}': {e}"))?
                .unwrap_or_default();
            let st = val.get("state").filter(|v| !v.is_null()).cloned();
            let retry = val.get("retry").and_then(Value::as_bool).unwrap_or(false);
            let compact = val.get("compact").and_then(Value::as_bool).unwrap_or(false);
            let decision = val
                .get("decision")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<crate::StepDecision>(v.clone()))
                .transpose()
                .map_err(|e| format!("invalid decision from '{plugin_name}': {e}"))?;
            let raw_emits = val.get("emit").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut emit = Vec::with_capacity(raw_emits.len());
            for item in raw_emits {
                let em: EmitMsg = serde_json::from_value(item)
                    .map_err(|e| format!("invalid emit from '{plugin_name}': {e}"))?;
                emit.push(em);
            }
            apply_callback_result_scoped(
                plugin_name,
                spec.is_store_scope(),
                &spec.allowed,
                &spec.emit_allow,
                None,
                EventHandleResult {
                    next,
                    patch,
                    state: st,
                    state_patch,
                    emit,
                    retry,
                    compact,
                    decision,
                },
                Some(spec),
            )
        }
    }
}

async fn spawn_oneshot_async_or_observe(
    cb: &CallbackDecl,
    spec: &PluginSpec,
    inbox: &EmitInbox,
    inp: &Input,
    state: &State,
) {
    let Some(cmd) = cb.command.clone() else { return };
    let sem = oneshot_sem();
    let permit = if cb.mode == CallbackMode::Observe {
        if cb.is_non_lossy() {
            let Ok(p) = sem.acquire_owned().await else { return };
            Some(p)
        } else {
            let Ok(p) = sem.try_acquire_owned() else { return };
            Some(p)
        }
    } else {
        None
    };
    let (cwd, env) = (spec.cwd.clone(), spec.env.clone());
    let (allowed, emit_allow) = (spec.allowed.clone(), spec.emit_allow.clone());
    let inbox = inbox.clone();
    let mode = cb.mode;
    let timeout =
        Duration::from_millis(cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1));
    let Ok(ev_json) = encode_oneshot_event(&spec.name, cb, inp, state) else { return };
    tokio::spawn(async move {
        let _permit = permit;
        let Ok(Ok((_code, stdout, _stderr))) =
            run_oneshot_command(&cmd, &cwd, &env, &ev_json, timeout, None).await
        else {
            return;
        };
        if mode != CallbackMode::Async {
            return;
        }
        for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Ok(req) = serde_json::from_str::<Request>(line) {
                if req.method == METHOD_EVENT_EMIT {
                    if let Ok(em) = serde_json::from_value::<EmitMsg>(req.params) {
                        if let Ok(ev) = validate_emit_allowed(&allowed, &emit_allow, em) {
                            inbox.push(ev);
                        }
                    }
                }
            }
        }
    });
}

pub(crate) fn register_callback(ctx: &mut Context, p: &PreparedSpec, cb: &CallbackDecl) {
    let fname = format!("oop.{}", p.spec.name);
    let cb = cb.clone();
    let spec = p.spec.clone();
    let handle = p.handle.clone();
    let inbox = p.inbox.clone();
    let live_groups = p.live_groups.clone();
    let priority = cb.priority;
    let pattern = cb.pattern.clone();

    let is_oop_stream = cb.mode != CallbackMode::Blocking
        && (matches_event_pattern(&pattern, "model.chunk")
            || matches_event_pattern(&pattern, "model.thought"));

    let turn_start_cache = (cb.mode == CallbackMode::Blocking
        && cb.on_timeout == OnTimeout::FailOpen
        && matches_event_pattern(&pattern, TURN_START_EVENT))
    .then(|| Arc::new(TurnStartSystemCache::default()));

    let func = Func::on(fname, [pattern], move |inp, state| {
        let (cb, spec, handle, inbox, live_groups, turn_start_cache) = (
            cb.clone(),
            spec.clone(),
            handle.clone(),
            inbox.clone(),
            live_groups.clone(),
            turn_start_cache.clone(),
        );
        async move {
            if !spec.allow_in_subagent
                && inp.ctx().is_some_and(|c| c.trusted().contains_key("spawn_id"))
            {
                return Ok(Output::default());
            }
            if !spec.groups.is_empty()
                && !spec.is_callback_enabled_with(&cb.pattern, &lock_or_recover(&live_groups))
            {
                if inp.kind() == TURN_START_EVENT {
                    if let Some(ref cache) = turn_start_cache {
                        cache.clear_for(&extract_forwarded_trusted(inp.ctx()));
                    }
                }
                return Ok(Output::default());
            }
            let app = inp.turn_state_arc();
            if cb.command.is_some() {
                return match cb.mode {
                    CallbackMode::Blocking => {
                        invoke_oneshot_blocking(&spec.name, &cb, &spec, &inp, &app).await
                    }
                    CallbackMode::Async | CallbackMode::Observe => {
                        spawn_oneshot_async_or_observe(&cb, &spec, &inbox, &inp, &app).await;
                        Ok(Output::default())
                    }
                };
            }
            let Some(handle) = handle else {
                return Ok(Output::default());
            };
            let view = cb.effective_state_view();
            let params = build_event_params(
                &spec.name,
                view,
                inp.kind(),
                inp.turn(),
                inp.payload(),
                &app,
                Some(&handle.delta_cursor),
            );
            let cancel = (!matches!(inp.kind(), "turn.done" | "app.shutdown"))
                .then(|| inp.ctx().map(|c| &c.cancel))
                .flatten();
            match cb.mode {
                CallbackMode::Observe => {
                    if cb.is_non_lossy() {
                        handle.send_observe(params, cancel).await;
                    } else {
                        handle.try_observe(params);
                    }
                    Ok(Output::default())
                }
                CallbackMode::Async => {
                    if cb.is_non_lossy() {
                        handle.send_async(params, cancel).await;
                    } else {
                        handle.try_send_async(params);
                    }
                    Ok(Output::default())
                }
                CallbackMode::Blocking => {
                    let timeout = Duration::from_millis(
                        cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1),
                    );
                    let allow_foreign =
                        matches!(view, StateView::Full | StateView::Delta) || spec.is_store_scope();
                    let trusted = extract_forwarded_trusted(inp.ctx());
                    let _state_guard = handle.enter_state(state, allow_foreign);
                    invoke_blocking_callback_trusted(
                        &handle,
                        &spec,
                        params,
                        trusted,
                        Some(&app),
                        BlockingCallbackOpts {
                            timeout,
                            on_timeout: cb.on_timeout,
                            cancel,
                            turn_start_cache: turn_start_cache.as_deref(),
                        },
                    )
                    .await
                }
            }
        }
    })
    .with_priority(priority)
    .with_stream_coalesce(is_oop_stream);
    ctx.func(func);
}

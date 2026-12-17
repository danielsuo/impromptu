use super::super::exec::PreparedPlugin;
use super::super::supervisor::{
    apply_callback_result_scoped, run_oneshot_command, PluginChildHandle,
};
use super::super::{
    tool_decl_from_func, Capability, CompactParams, EventHandleResult, EventParams, OnTimeout,
    PluginSpec, StateMeta, ToolCallParams, ToolCallResult, ToolDecl, ToolsListResult,
    DEFAULT_TOOL_TIMEOUT_MS, METHOD_EVENT_HANDLE, METHOD_TOOLS_CALL,
};
use crate::process::is_sensitive_env_var;
use crate::rpc::{RpcError, RpcErrorCode};
use crate::{
    lock_or_recover, Context, ContextToolExt, ContextTurnExt, EventQueue, Func, FuncToolExt,
    InputTurnExt, NestedSideEffects, Output, OutputTurnExt, Part, StatePatch, ToolCall,
    TurnState as State,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

/// Host-owned `Context::trusted()` keys forwarded out-of-band (never inside model-writable `args`)
/// on host-to-plugin `tools/call` and blocking `event/handle` RPCs so forked `inproc://` workers
/// stay isolated across shared plugin runtimes.
const FORWARDED_TRUSTED_KEYS: &[&str] = &[
    "workspace_cwd",
    "spawn_cwd",
    "spawn_env",
    "fs_jail_roots",
    "shell_jail_root",
    "principal",
    "agent_id",
    "spawn_id",
    "role",
    "timeout_secs",
    "trace_id",
];

fn sanitize_spawn_env_value(val: &Value) -> Option<Value> {
    let obj = val.as_object()?;
    let mut clean = serde_json::Map::new();
    for (k, v) in obj {
        let Some(s) = v.as_str() else { continue };
        if k.is_empty()
            || k.contains('=')
            || k.contains('\0')
            || s.contains('\0')
            || k.eq_ignore_ascii_case("IMP_STORE_ADMIN_TOKEN")
            || k.eq_ignore_ascii_case("IMP_STORE_AUTH_TOKEN")
            || is_sensitive_env_var(k)
        {
            continue;
        }
        clean.insert(k.clone(), Value::String(s.to_string()));
    }
    (!clean.is_empty()).then_some(Value::Object(clean))
}

pub(crate) fn extract_forwarded_trusted(ctx: Option<&Context>) -> BTreeMap<String, Value> {
    let Some(ctx) = ctx else {
        return BTreeMap::new();
    };
    let trusted = ctx.trusted();
    let mut out = BTreeMap::new();
    for &key in FORWARDED_TRUSTED_KEYS {
        let Some(val) = trusted.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        if key == "spawn_env" {
            if let Some(clean) = sanitize_spawn_env_value(val) {
                out.insert(key.to_string(), clean);
            }
        } else {
            out.insert(key.to_string(), val.clone());
        }
    }
    out
}

/// Wire envelope for host-to-plugin `tools/call` carrying an optional allowlisted `trusted` map
/// alongside `ToolCallParams` without widening the published v1 schema or exposing it to `args`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ToolCallEnvelope {
    pub name: String,
    pub args: Value,
    pub turn: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trusted: BTreeMap<String, Value>,
}

/// Wire envelope for host-to-plugin `event/handle` carrying an optional allowlisted `trusted` map
/// alongside `EventParams`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EventEnvelope {
    pub kind: String,
    pub turn: u64,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_meta: Option<StateMeta>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trusted: BTreeMap<String, Value>,
}

impl EventEnvelope {
    pub(crate) fn from_parts(params: &EventParams, trusted: BTreeMap<String, Value>) -> Self {
        Self {
            kind: params.kind.clone(),
            turn: params.turn,
            payload: params.payload.clone(),
            state: params.state.clone(),
            state_meta: params.state_meta.clone(),
            trusted,
        }
    }

    pub(crate) fn into_parts(self) -> (EventParams, BTreeMap<String, Value>) {
        (
            EventParams {
                kind: self.kind,
                turn: self.turn,
                payload: self.payload,
                state: self.state,
                state_meta: self.state_meta,
            },
            self.trusted,
        )
    }
}

pub(crate) async fn invoke_tool_call(
    handle: &PluginChildHandle,
    spec_opt: Option<&PluginSpec>,
    tname: &str,
    args: Value,
    turn: u64,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Output, String> {
    let env = ToolCallEnvelope {
        name: tname.to_string(),
        args,
        turn,
        trusted: BTreeMap::new(),
    };
    invoke_tool_call_envelope(handle, spec_opt, env, timeout, cancel).await
}

async fn invoke_tool_call_envelope(
    handle: &PluginChildHandle,
    spec_opt: Option<&PluginSpec>,
    env: ToolCallEnvelope,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Output, String> {
    use super::super::supervisor::{validate_state_keys, validate_state_keys_for_spec};
    let res = if env.trusted.is_empty() {
        handle.request_tool_call(&env.name, env.args, env.turn, timeout, cancel).await?
    } else {
        handle
            .peer()
            .call_typed::<ToolCallEnvelope, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &env,
                Some(timeout),
                cancel.cloned(),
            )
            .await
            .map_err(|e| format!("plugin '{}' tool '{}': {e}", handle.plugin_name(), env.name))?
    };
    let mut out = Output::text(res.text.unwrap_or_default()).with_parts(res.parts);
    if !res.state_patch.is_empty() {
        match spec_opt {
            Some(sp) => validate_state_keys_for_spec(sp, res.state_patch.keys())?,
            None => validate_state_keys(handle.plugin_name(), res.state_patch.keys())?,
        }
        out = out.with_directive(crate::TurnDirective {
            mutations: vec![crate::TurnMutation::StatePatch(res.state_patch.clone())],
            ..Default::default()
        });
        out.state_patch = res.state_patch;
    }
    Ok(out)
}

async fn maybe_escalate_compact(
    handle: &PluginChildHandle,
    spec: &PluginSpec,
    params: &EventParams,
    state: Option<&State>,
    reply: EventHandleResult,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Output, String> {
    if reply.compact {
        if let Some(st) = state {
            let state_meta_only = State { messages: Arc::default(), ..st.clone() };
            let cparams = CompactParams {
                messages: (*st.messages).clone(),
                budget: None,
                last_tokens_in: None,
                kind: Some(params.kind.clone()),
                payload: Some(params.payload.clone()),
                state: serde_json::to_value(&state_meta_only).ok(),
            };
            let cres = handle.request_compact(cparams, timeout, cancel).await?;
            let patch = cres.patch.or_else(|| {
                Some(StatePatch { replace_messages: Some(cres.messages), ..Default::default() })
            });
            let merged = EventHandleResult {
                next: reply.next,
                patch: patch.or(reply.patch),
                state: reply.state,
                state_patch: reply.state_patch,
                emit: reply.emit,
                retry: reply.retry || cres.retry,
                compact: false,
                decision: reply.decision,
            };
            return apply_callback_result_scoped(
                &spec.name,
                spec.is_store_scope(),
                &spec.allowed,
                &spec.emit_allow,
                state.map(|s| &s.plugin_state),
                merged,
                Some(spec),
            );
        }
    }
    apply_callback_result_scoped(
        &spec.name,
        spec.is_store_scope(),
        &spec.allowed,
        &spec.emit_allow,
        state.map(|s| &s.plugin_state),
        reply,
        Some(spec),
    )
}

pub(crate) struct BlockingCallbackOpts<'a> {
    pub timeout: Duration,
    pub on_timeout: OnTimeout,
    pub cancel: Option<&'a CancellationToken>,
}

pub(crate) async fn invoke_blocking_callback(
    handle: &PluginChildHandle,
    spec: &PluginSpec,
    params: EventParams,
    state: Option<&State>,
    timeout: Duration,
    on_timeout: OnTimeout,
    cancel: Option<&CancellationToken>,
) -> Result<Output, String> {
    invoke_blocking_callback_trusted(
        handle,
        spec,
        params,
        BTreeMap::new(),
        state,
        BlockingCallbackOpts { timeout, on_timeout, cancel },
    )
    .await
}

pub(crate) async fn invoke_blocking_callback_trusted(
    handle: &PluginChildHandle,
    spec: &PluginSpec,
    params: EventParams,
    trusted: BTreeMap<String, Value>,
    state: Option<&State>,
    opts: BlockingCallbackOpts<'_>,
) -> Result<Output, String> {
    let BlockingCallbackOpts { timeout, on_timeout, cancel } = opts;
    let res = if trusted.is_empty() {
        handle.request_event(params.clone(), timeout, cancel).await
    } else {
        let env = EventEnvelope::from_parts(&params, trusted);
        handle
            .peer()
            .call_typed::<EventEnvelope, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &env,
                Some(timeout),
                cancel.cloned(),
            )
            .await
            .map_err(|e| {
                if e.error_code() == Some(RpcErrorCode::InvalidParams) {
                    e.message
                } else {
                    format!("plugin '{}' event/handle: {e}", handle.plugin_name())
                }
            })
    };
    match res {
        Ok(reply) => {
            maybe_escalate_compact(handle, spec, &params, state, reply, timeout, cancel).await
        }
        Err(e) if e.contains("timed out") => match on_timeout {
            OnTimeout::FailOpen => Ok(Output::default()),
            OnTimeout::FailClosed => Err(e),
        },
        Err(e) => Err(e),
    }
}

async fn invoke_oneshot_tool(
    cmd: &[String],
    spec: &PluginSpec,
    call: &ToolCallEnvelope,
    timeout: Duration,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<Output, String> {
    let tname = call.name.as_str();
    let stdin_bytes = serde_json::to_vec(&json!({
        "name": tname,
        "args": call.args,
        "turn": call.turn,
    }))
    .map_err(|e| e.to_string())?;
    let eff_cwd = call
        .trusted
        .get("spawn_cwd")
        .or_else(|| call.trusted.get("workspace_cwd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let cwd_ref = eff_cwd.as_deref().unwrap_or(&spec.cwd);
    let mut merged_env;
    let env_ref = if let Some(obj) = call.trusted.get("spawn_env").and_then(Value::as_object) {
        merged_env = spec.env.clone();
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                merged_env.insert(k.clone(), s.to_string());
            }
        }
        &merged_env
    } else {
        &spec.env
    };
    let (code, stdout, stderr) =
        run_oneshot_command(cmd, cwd_ref, env_ref, &stdin_bytes, timeout, cancel)
            .await?
            .map_err(|e| format!("tool '{tname}' failed: {e}"))?;
    let trimmed = stdout.trim_end_matches(['\r', '\n']);
    if code != 0 {
        let detail = if stderr.trim().is_empty() {
            trimmed
        } else {
            stderr.trim()
        };
        return Err(format!("tool '{tname}' exited {code}: {detail}"));
    }
    if trimmed.is_empty() {
        return Ok(Output::default());
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
        if let Some(err) = obj.get("error").filter(|v| !v.is_null()) {
            let msg = err.as_str().map(str::to_string).unwrap_or_else(|| err.to_string());
            return Err(format!("tool '{tname}' error: {msg}"));
        }
        if obj.contains_key("parts") || obj.contains_key("text") {
            let mut parts = obj
                .get("parts")
                .and_then(|v| serde_json::from_value::<Vec<Part>>(v.clone()).ok())
                .unwrap_or_default();
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                if parts.is_empty() {
                    return Ok(Output::text(text));
                }
                parts.insert(0, Part::Text { text: text.to_string() });
            }
            return Ok(Output::default().with_parts(parts));
        }
    }
    Ok(Output::text(trimmed))
}

struct ActiveToolSession {
    ctx: AsyncMutex<Context>,
    queue: EventQueue,
    stop: CancellationToken,
    turn: u64,
    next_step: AtomicU64,
    initial_plugin_state: Mutex<BTreeMap<String, Value>>,
    parent_effects: Option<Arc<NestedSideEffects>>,
}

impl ActiveToolSession {
    fn drain_side_effects(
        &self,
        child: &Context,
    ) -> (bool, BTreeMap<String, Option<Value>>, Vec<crate::Event>) {
        let child_state = child.turn_state();
        let tainted = child_state.tainted;
        let mut baseline = lock_or_recover(&self.initial_plugin_state);
        let mut state_patch = BTreeMap::new();
        for (k, v) in &child_state.plugin_state {
            if baseline.get(k) != Some(v) {
                state_patch.insert(k.clone(), Some(v.clone()));
                baseline.insert(k.clone(), v.clone());
            }
        }
        let removed: Vec<String> = baseline
            .keys()
            .filter(|k| !child_state.plugin_state.contains_key(*k))
            .cloned()
            .collect();
        for k in removed {
            baseline.remove(&k);
            state_patch.insert(k, None);
        }
        let mut emit = Vec::new();
        while let Some(ev) = self.queue.try_pop() {
            if !matches!(ev.kind.as_str(), "model.call" | "tool.exec") {
                emit.push(ev);
            }
        }
        (tainted, state_patch, emit)
    }

    fn flush_to_parent(&self, child: &Context) {
        if let Some(ref effects) = self.parent_effects {
            let (tainted, state_patch, emit) = self.drain_side_effects(child);
            if tainted || !state_patch.is_empty() || !emit.is_empty() {
                effects.record(tainted, state_patch, emit);
            }
        }
    }
}

struct ActiveSessionGuard {
    active: Arc<Mutex<BTreeMap<String, Arc<ActiveToolSession>>>>,
    plugin: String,
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        lock_or_recover(&self.active).remove(&self.plugin);
    }
}

/// Deferred tool bridge wired by [`super::ExecPlugins`] so `tools.invoke`-capable OOP
/// plugins invoke host tools exclusively through [`Context::invoke_tool_checked`], enforcing
/// `ToolPolicy`, `DoorClass`, `tainted` clamping, and `tool.call`/`tool.done` hooks with zero
/// self-recursion.
#[derive(Default)]
pub(crate) struct ContextToolBridge {
    active: Arc<Mutex<BTreeMap<String, Arc<ActiveToolSession>>>>,
    gates: Mutex<BTreeMap<String, Arc<AsyncMutex<()>>>>,
    blocked_tools: Mutex<BTreeSet<String>>,
}

impl ContextToolBridge {
    pub(crate) fn block_tools(&self, names: impl IntoIterator<Item = String>) {
        lock_or_recover(&self.blocked_tools).extend(names);
    }

    fn plugin_gate(&self, plugin: &str) -> Arc<AsyncMutex<()>> {
        lock_or_recover(&self.gates)
            .entry(plugin.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn blocked_snapshot(&self) -> BTreeSet<String> {
        lock_or_recover(&self.blocked_tools).clone()
    }

    fn install_session(
        &self,
        plugin: &str,
        parent: &Context,
        turn: u64,
    ) -> (Arc<ActiveToolSession>, ActiveSessionGuard, bool) {
        let blocked = self.blocked_snapshot();
        let mut child = parent.clone();
        let parent_effects = child.take_nested_effects();
        child.funcs.retain(|f| !f.is_tool() || !blocked.contains(&f.name));
        let mut child_state = child.turn_state();
        child_state
            .tool_specs
            .retain(|v| v["name"].as_str().is_none_or(|n| !blocked.contains(n)));
        let was_tainted = child_state.tainted;
        let initial_plugin_state = child_state.plugin_state.clone();
        child.set_turn_state(child_state);
        let stop = child.cancel.child_token();
        let session = Arc::new(ActiveToolSession {
            ctx: AsyncMutex::new(child),
            queue: EventQueue::default(),
            stop,
            turn,
            next_step: AtomicU64::new(0),
            initial_plugin_state: Mutex::new(initial_plugin_state),
            parent_effects,
        });
        lock_or_recover(&self.active).insert(plugin.to_string(), session.clone());
        let guard = ActiveSessionGuard { active: self.active.clone(), plugin: plugin.to_string() };
        (session, guard, was_tainted)
    }

    pub(crate) async fn list_tools(&self, plugin: &str) -> Result<ToolsListResult, RpcError> {
        let session = lock_or_recover(&self.active).get(plugin).cloned();
        let blocked = self.blocked_snapshot();
        let Some(sess) = session else {
            return Err(RpcError::new(
                RpcErrorCode::InternalError,
                format!("no active tool session for plugin '{plugin}'"),
            ));
        };
        let ctx = sess.ctx.lock().await;
        let allowed = ctx.authorized_tool_names();
        let tools = ctx
            .funcs
            .iter()
            .filter(|f| f.is_tool() && !f.name.is_empty())
            .filter(|f| !blocked.contains(&f.name))
            .filter(|f| allowed.as_ref().is_none_or(|names| names.iter().any(|n| n == &f.name)))
            .map(|f| tool_decl_from_func(f, None))
            .collect();
        Ok(ToolsListResult { tools })
    }

    pub(crate) async fn call_tool(
        &self,
        plugin: &str,
        params: ToolCallParams,
    ) -> Result<ToolCallResult, RpcError> {
        let session = lock_or_recover(&self.active).get(plugin).cloned();
        let blocked = self.blocked_snapshot();
        let tname = params.name.trim().to_string();
        if blocked.contains(&tname) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("nested tools.invoke tool call '{tname}' is forbidden"),
            ));
        }
        let Some(sess) = session else {
            return Err(RpcError::new(
                RpcErrorCode::InternalError,
                format!("no active tool session for plugin '{plugin}'"),
            ));
        };
        let step = sess.next_step.fetch_add(1, Ordering::Relaxed) + 1;
        let call = ToolCall {
            id: format!("plugin-{plugin}-{step}"),
            name: tname,
            args: params.args,
            signature: None,
        };
        let mut ctx = sess.ctx.lock().await;
        let invoke_res = ctx
            .invoke_tool_checked(call, sess.turn, step, &sess.queue, &sess.stop)
            .await;
        // Flush monotonic `tainted`, `plugin_state_patch` diffs, and emitted events into the
        // parent accumulator immediately so even subsequent JS throws, timeouts, or
        // cancellations cannot bypass taint clamping or drop side effects.
        sess.flush_to_parent(&ctx);
        let res = invoke_res.map_err(|p| {
            RpcError::new(
                RpcErrorCode::Cancelled,
                p.reason.halt_error().unwrap_or("tool invocation preempted"),
            )
        })?;
        match res.output {
            Ok(text) => {
                Ok(ToolCallResult { text: Some(text), parts: res.parts, ..Default::default() })
            }
            Err(err) => {
                let is_policy = err.contains("blocked by")
                    || err.contains("tainted turn")
                    || err.contains("not allowed")
                    || err.contains("max_door")
                    || err.contains("one-way")
                    || err.contains("denied");
                let code =
                    if is_policy { RpcErrorCode::Forbidden } else { RpcErrorCode::InternalError };
                Err(RpcError::new(code, err))
            }
        }
    }
}

pub(crate) fn register_tool_proxy(
    ctx: &mut Context,
    p: &PreparedPlugin,
    t: &ToolDecl,
    tool_bridge: Option<Arc<ContextToolBridge>>,
) -> Result<(), String> {
    if ctx.funcs.iter().any(|f| f.is_tool() && f.name == t.name) {
        return Err(format!("plugin tool '{}' collides with existing tool", t.name));
    }
    let handle = p.handle.clone();
    let oneshot_cmd = t.command.clone();
    if handle.is_none() && oneshot_cmd.is_none() {
        return Ok(());
    }
    let params = if t.parameters.is_null() {
        json!({"type": "object", "properties": {}})
    } else {
        t.parameters.clone()
    };
    let spec = json!({
        "name": t.name,
        "description": t.description,
        "parameters": params,
    });
    let tname = t.name.clone();
    let allow_sub = p.spec.allow_in_subagent;
    let p_spec = p.spec.clone();
    let live_groups = p.live_groups.clone();
    let can_invoke_tools = p.spec.allowed.allows(Capability::ToolsInvoke);
    let timeout = Duration::from_millis(t.timeout_ms.unwrap_or(DEFAULT_TOOL_TIMEOUT_MS).max(1));
    let mut func = Func::tool_with_state(spec.clone(), move |inp, state| {
        let (handle, oneshot_cmd, tname, p_spec, live_groups, tool_bridge) = (
            handle.clone(),
            oneshot_cmd.clone(),
            tname.clone(),
            p_spec.clone(),
            live_groups.clone(),
            tool_bridge.clone(),
        );
        async move {
            if !allow_sub && inp.ctx().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                return Err(format!("plugin tool '{tname}' is disabled in sub-agents"));
            }
            if !p_spec.groups.is_empty()
                && !p_spec.is_tool_enabled_with(&tname, &lock_or_recover(&live_groups))
            {
                return Err(format!("plugin tool '{tname}' is disabled by group policy"));
            }
            let cancel = inp.ctx().map(|c| &c.cancel);
            let turn = inp.turn();
            let call = ToolCallEnvelope {
                name: tname.clone(),
                args: inp.payload().clone(),
                turn,
                trusted: extract_forwarded_trusted(inp.ctx()),
            };
            if let Some(ref cmd) = oneshot_cmd {
                return invoke_oneshot_tool(cmd, &p_spec, &call, timeout, cancel).await;
            }
            let Some(ref h) = handle else {
                return Err(format!("plugin tool '{tname}' has no active handle"));
            };
            let active_session = if can_invoke_tools {
                match (tool_bridge.as_ref(), inp.ctx()) {
                    (Some(cb), Some(parent)) => {
                        let gate = cb.plugin_gate(&p_spec.name);
                        let gate_guard = gate.lock_owned().await;
                        let (sess, guard, was_tainted) =
                            cb.install_session(&p_spec.name, parent, turn);
                        Some((gate_guard, sess, guard, was_tainted))
                    }
                    _ => None,
                }
            } else {
                None
            };
            let call_res = {
                let _state_guard = h.enter_state(state, false);
                invoke_tool_call_envelope(h, Some(&p_spec), call, timeout, cancel).await
            };
            if let Some((_gate_guard, sess, _guard, was_tainted)) = active_session {
                let child = sess.ctx.lock().await;
                if sess.parent_effects.is_some() {
                    sess.flush_to_parent(&child);
                    return call_res;
                }
                if let Ok(mut out) = call_res {
                    let (tainted, state_patch, emit) = sess.drain_side_effects(&child);
                    if tainted && !was_tainted {
                        out = out.with_patch(StatePatch {
                            tainted: Some(true),
                            ..Default::default()
                        });
                    }
                    if !state_patch.is_empty() {
                        out = out.with_directive(crate::TurnDirective {
                            mutations: vec![crate::TurnMutation::StatePatch(state_patch.clone())],
                            ..Default::default()
                        });
                        out.state_patch.extend(state_patch);
                    }
                    out.emit.extend(emit);
                    return Ok(out);
                }
            }
            call_res
        }
    })
    .with_meta(json!({ crate::META_TOOL_SCHEMA: spec }))
    .with_door(t.effective_door());
    if let Some(ui) = t.effective_ui_renderer() {
        func = func.with_ui_renderer(ui);
    }
    ctx.tool(func);
    Ok(())
}

//! Hermetic unit + E2E tests for `packages/codemode/` covering the `HostToolClient` sandbox/search
//! engine (`run_tool_search`, `run_tool_execute`) and live `core::rpc` (`impromptu-codemode`
//! subprocess + `Capability::ToolsInvoke`) execution.

use impromptu_codemode::{
    builtin_plugin_spec, descriptor_from_func, format_bounded_execute_result,
    format_bounded_search_result, is_reserved_tool, run_tool_execute, run_tool_search, BoxFuture,
    CodeModeConfig, CodeModeError, ErrorCode, HostToolClient, ToolDescriptor, ToolExecuteArgs,
    ToolExecuteResult, ToolSearchArgs, ToolSearchEntry, ToolSearchResult, CODEMODE_PLUGIN_TOML,
    PLUGIN_NAME, RPC_VERSION, TOOL_EXECUTE, TOOL_EXECUTE_DESCRIPTION, TOOL_SEARCH,
    TOOL_SEARCH_DESCRIPTION,
};
use impromptu_core::plugin::{
    parse_plugin_manifest_str, Capability, HelloParams, HelloReply, PluginPolicyConfig, PluginSpec,
    ShutdownParams, ToolCallParams, ToolCallResult, ToolDecl, ToolsListParams, ToolsListResult,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::tool::{
    glob_match, tool_decl_from_func, ContextToolExt, DefaultTaintAuthorizer, DoorClass,
    FuncToolExt, OutputTurnExt, ToolAuthState, ToolAuthorizer, ToolInvocation,
};
use impromptu_core::{
    lock_or_recover, Context, Event, EventQueue, Func, Input, Output, Plugin, RefFut, TraceRecord,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct TestSideEffectsInner {
    tainted: bool,
    state_patch: BTreeMap<String, Option<Value>>,
    emit: Vec<Event>,
}

#[derive(Default)]
struct TestSideEffects {
    inner: Mutex<TestSideEffectsInner>,
}

impl TestSideEffects {
    fn record(
        &self,
        tainted: bool,
        state_patch: BTreeMap<String, Option<Value>>,
        emit: Vec<Event>,
    ) {
        let mut g = lock_or_recover(&self.inner);
        g.tainted |= tainted;
        g.state_patch.extend(state_patch);
        g.emit.extend(emit);
    }

    async fn apply_to(&self, ctx: &mut Context, q: &EventQueue) -> Result<(), String> {
        let (tainted, state_patch, emit) = {
            let mut g = lock_or_recover(&self.inner);
            (
                std::mem::take(&mut g.tainted),
                std::mem::take(&mut g.state_patch),
                std::mem::take(&mut g.emit),
            )
        };
        if tainted {
            let mut st = ctx.tool_auth_state();
            st.tainted = true;
            ctx.set_tool_auth_state(st);
        }
        if !state_patch.is_empty() {
            if !ctx.has_state() {
                ctx.enable_memory_state();
            }
            ctx.apply_state_patch(state_patch).await?;
        }
        if !emit.is_empty() {
            q.push_all(emit);
        }
        Ok(())
    }
}

fn classify_test_tool_error(tool: &str, msg: String) -> CodeModeError {
    let lc = msg.to_ascii_lowercase();
    let denied = lc.contains("blocked by")
        || lc.contains("tainted turn")
        || lc.contains("not allowed")
        || lc.contains("max_door")
        || lc.contains("one-way")
        || lc.contains("one_way")
        || lc.contains("denied")
        || lc.contains("forbidden")
        || lc.contains("veto");
    let code = if msg.starts_with("unknown tool '") {
        ErrorCode::UnknownTool
    } else if denied {
        ErrorCode::Forbidden
    } else {
        ErrorCode::ToolError
    };
    CodeModeError::for_tool(code, tool, msg)
}

/// Test-only [`HostToolClient`] driving a local `impromptu_core::Context` with `ToolAuthorizer`,
/// blocking `tool.call`/`tool.done` hooks, `trace.tool`, and immediate `TestSideEffects` flushing.
struct TestContextClient {
    ctx: AsyncMutex<Context>,
    queue: EventQueue,
    stop: CancellationToken,
    turn: u64,
    next_step: AtomicU64,
    baseline_state: Mutex<BTreeMap<String, Value>>,
    parent_effects: Option<Arc<TestSideEffects>>,
}

impl TestContextClient {
    fn from_parent(parent: &Context, turn: u64) -> Self {
        let mut child = parent.clone();
        let parent_effects = child
            .extensions
            .remove::<Arc<TestSideEffects>>()
            .map(|e| Arc::clone(&*e));
        child
            .funcs
            .retain(|f| !f.is_tool() || !is_reserved_tool(&f.name));
        let mut st = child.tool_auth_state();
        st.tool_specs
            .retain(|v| v["name"].as_str().is_none_or(|n| !is_reserved_tool(n)));
        child.set_tool_auth_state(st);
        if !child.has_state() {
            child.enable_memory_state();
        }
        let baseline_state = (**child.memory_kv()).clone();
        let stop = child.cancel.child_token();
        Self {
            ctx: AsyncMutex::new(child),
            queue: EventQueue::default(),
            stop,
            turn,
            next_step: AtomicU64::new(0),
            baseline_state: Mutex::new(baseline_state),
            parent_effects,
        }
    }

    fn flush_to_parent(&self, child: &mut Context) {
        let Some(ref effects) = self.parent_effects else {
            return;
        };
        let tainted = child.tool_auth_state().tainted;
        let mut state_patch = BTreeMap::new();
        if !child.has_external_state() {
            let kv = child.memory_kv();
            let mut baseline = lock_or_recover(&self.baseline_state);
            for (k, v) in kv.iter() {
                if baseline.get(k) != Some(v) {
                    state_patch.insert(k.clone(), Some(v.clone()));
                    baseline.insert(k.clone(), v.clone());
                }
            }
            let removed: Vec<String> = baseline
                .keys()
                .filter(|k| !kv.contains_key(*k))
                .cloned()
                .collect();
            for k in removed {
                baseline.remove(&k);
                state_patch.insert(k, None);
            }
        }
        let mut emit = Vec::new();
        while let Some(ev) = self.queue.try_pop() {
            emit.push(ev);
        }
        if tainted || !state_patch.is_empty() || !emit.is_empty() {
            effects.record(tainted, state_patch, emit);
        }
    }

    async fn dispatch_subcall(
        &self,
        ctx: &mut Context,
        call: ToolInvocation,
        step: u64,
    ) -> Result<Result<String, String>, impromptu_core::Preempted> {
        let found = ctx
            .funcs
            .iter()
            .rfind(|f| f.is_tool() && f.name == call.name)
            .cloned();
        let door = found.as_ref().map_or(DoorClass::TwoWay, FuncToolExt::door);
        let st = ctx.tool_auth_state();
        let auth_res = match ctx.extensions.get::<Arc<dyn ToolAuthorizer>>() {
            Some(auth) => auth.check_call(&st, &call, door).await,
            None => DefaultTaintAuthorizer.check_call(&st, &call, door).await,
        };
        if let Err(err) = auth_res {
            return Ok(Err(err));
        }
        let Some(func) = found else {
            return Ok(Err(format!("unknown tool '{}'", call.name)));
        };
        let call_pl = json!({
            "id": &call.id,
            "name": &call.name,
            "args": &call.args,
            "door": door.as_str(),
            "step": step,
        });
        let mut hook_tainted = false;
        let call_hook = ctx
            .dispatch_event_with(
                Event::new("tool.call", call_pl),
                self.turn,
                &self.queue,
                &self.stop,
                |_, o| hook_tainted |= o.tainted(),
            )
            .await;
        if hook_tainted {
            let mut next_st = ctx.tool_auth_state();
            next_st.tainted = true;
            ctx.set_tool_auth_state(next_st);
        }
        if let Err((_, reason)) = call_hook {
            return Ok(Err(reason));
        }

        let started = Instant::now();
        let mut snap = ctx.clone();
        snap.cancel = self.stop.child_token();
        let inp = Input::new(
            &call.name,
            Event::new("tool.invoke", call.args.clone()),
            self.turn,
        )
        .with_ctx(Arc::new(snap));
        let state_fn = ctx.state_fn();
        let raw = ctx
            .race_preempt(&self.queue, &self.stop, func.invoke(inp, state_fn))
            .await?;
        let ms = started.elapsed().as_millis() as u64;
        let mut output = match raw {
            Ok(mut out) => {
                let val = std::mem::take(&mut out.value);
                let tainted = out.tainted();
                match ctx.apply_output(out, &self.queue).await {
                    Ok(_) => {
                        if tainted {
                            let mut next_st = ctx.tool_auth_state();
                            next_st.tainted = true;
                            ctx.set_tool_auth_state(next_st);
                        }
                        Ok(match val {
                            Value::Null => String::new(),
                            Value::String(s) => s,
                            other => other.to_string(),
                        })
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };

        let result_json = json!({ "id": &call.id, "name": &call.name, "output": &output });
        let done_pl = json!({
            "ok": output.is_ok(),
            "turn": self.turn,
            "step": step,
            "ms": ms,
            "call": &call,
            "result": &result_json,
        });
        let mut done_tainted = false;
        let mut rewritten: Option<String> = None;
        let _ = ctx
            .dispatch_event_with(
                Event::new("tool.done", done_pl),
                self.turn,
                &self.queue,
                &self.stop,
                |_, o| {
                    done_tainted |= o.tainted();
                    if let Some(txt) = o.as_text() {
                        rewritten = Some(txt.to_string());
                    }
                },
            )
            .await;
        if done_tainted {
            let mut next_st = ctx.tool_auth_state();
            next_st.tainted = true;
            ctx.set_tool_auth_state(next_st);
        }
        if let Some(txt) = rewritten {
            output = if output.is_ok() { Ok(txt) } else { Err(txt) };
        }
        ctx.emit_trace_event(
            &self.queue,
            &self.stop,
            TraceRecord {
                kind: "tool",
                seq: self.turn,
                input: json!(&call),
                output: json!({ "id": &call.id, "name": &call.name, "output": &output }),
                ms,
            },
        )
        .await;
        Ok(output)
    }

    async fn finish(&self) {
        self.stop.cancel();
        let mut child = self.ctx.lock().await;
        self.flush_to_parent(&mut child);
    }
}

impl HostToolClient for TestContextClient {
    fn list_tools(&self) -> BoxFuture<'_, Result<Vec<ToolDescriptor>, CodeModeError>> {
        Box::pin(async move {
            let ctx = self.ctx.lock().await;
            let allowed = ctx.authorized_tool_names();
            let ordered: BTreeMap<String, ToolDescriptor> = ctx
                .funcs
                .iter()
                .filter(|f| f.is_tool() && !f.name.is_empty() && !is_reserved_tool(&f.name))
                .filter(|f| {
                    allowed
                        .as_ref()
                        .is_none_or(|names| names.iter().any(|n| n == &f.name))
                })
                .map(|f| (f.name.clone(), descriptor_from_func(f)))
                .collect();
            Ok(ordered.into_values().collect())
        })
    }

    fn call_tool(&self, name: String, args: Value) -> BoxFuture<'_, Result<String, CodeModeError>> {
        Box::pin(async move {
            let tname = name.trim().to_string();
            if is_reserved_tool(&tname) {
                return Err(CodeModeError::for_tool(
                    ErrorCode::RecursiveCall,
                    &tname,
                    format!("recursive call to '{tname}' is forbidden"),
                ));
            }
            let step = self.next_step.fetch_add(1, Ordering::Relaxed) + 1;
            let call = ToolInvocation {
                id: format!("codemode-{step}"),
                name: tname.clone(),
                args,
            };
            let mut ctx = self.ctx.lock().await;
            let invoke_res = self.dispatch_subcall(&mut ctx, call, step).await;
            self.flush_to_parent(&mut ctx);
            let output = invoke_res.map_err(|p| {
                CodeModeError::for_tool(
                    ErrorCode::Cancelled,
                    &tname,
                    p.reason.halt_error().unwrap_or("tool invocation preempted"),
                )
            })?;
            output.map_err(|msg| classify_test_tool_error(&tname, msg))
        })
    }
}

/// Test-only harness registering `tool_search` and `tool_execute` against [`TestContextClient`].
#[derive(Clone)]
struct CodeModeHarness {
    config: CodeModeConfig,
    enabled: bool,
}

impl Default for CodeModeHarness {
    fn default() -> Self {
        Self {
            config: CodeModeConfig::default(),
            enabled: true,
        }
    }
}

impl CodeModeHarness {
    fn new(config: CodeModeConfig) -> Self {
        Self { config, enabled: true }
    }

    fn disabled() -> Self {
        Self {
            config: CodeModeConfig::default(),
            enabled: false,
        }
    }
}

impl Plugin for CodeModeHarness {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        self.config.validate()?;
        let cfg_s = self.config.clone();
        let search = Func::tool_typed_null_safe_with_door(
            TOOL_SEARCH,
            TOOL_SEARCH_DESCRIPTION,
            DoorClass::Read,
            move |args: ToolSearchArgs, inp: Input| {
                let cfg = cfg_s.clone();
                async move {
                    let parent = inp.ctx().expect("active Context snapshot");
                    let client = Arc::new(TestContextClient::from_parent(parent, inp.seq));
                    let cancel = client.stop.clone();
                    let res = run_tool_search(&args, &cfg, client, cancel)
                        .await
                        .map_err(|e| e.to_json_string())?;
                    Ok(Output::text(format_bounded_search_result(res, cfg.max_output_bytes)?))
                }
            },
        );
        let cfg_e = self.config.clone();
        let execute = Func::tool_typed_with_door(
            TOOL_EXECUTE,
            TOOL_EXECUTE_DESCRIPTION,
            DoorClass::TwoWay,
            move |args: ToolExecuteArgs, inp: Input| {
                let cfg = cfg_e.clone();
                async move {
                    let parent = inp.ctx().expect("active Context snapshot");
                    let client = Arc::new(TestContextClient::from_parent(parent, inp.seq));
                    let cancel = client.stop.clone();
                    let dyn_client: Arc<dyn HostToolClient> = client.clone();
                    let raw = async {
                        let cap = cfg
                            .effective_max_output_bytes(args.max_output_bytes)
                            .map_err(|e| e.to_json_string())?;
                        let outcome = run_tool_execute(&args, &cfg, dyn_client, cancel)
                            .await
                            .map_err(|e| e.to_json_string())?;
                        Ok(Output::text(format_bounded_execute_result(outcome, cap)?))
                    }
                    .await;
                    client.finish().await;
                    raw
                }
            },
        );
        for tool in [search, execute] {
            ctx.funcs.retain(|f| !f.is_tool() || f.name != tool.name);
            ctx.tool(tool);
        }
        Ok(())
    }
}

#[derive(Default, Clone)]
struct TestToolPolicy {
    deny: Vec<String>,
    max_door: Option<DoorClass>,
    require_one_way_confirmation: bool,
    defer_tools: Vec<String>,
}

impl TestToolPolicy {
    fn with_defer_tools<I, S>(mut self, patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.defer_tools = patterns.into_iter().map(Into::into).collect();
        self
    }

    fn allows(&self, state: &ToolAuthState, name: &str, door: DoorClass) -> Result<(), String> {
        if state.tainted && door != DoorClass::Read && name != "return_output" {
            return Err(format!(
                "tainted turn restricts '{name}' ({}) to read-only tools",
                door.as_str()
            ));
        }
        if self.deny.iter().any(|p| glob_match(p, name)) {
            return Err(format!("tool '{name}' denied by tool policy"));
        }
        if let Some(max) = self.max_door {
            if door > max {
                return Err(format!(
                    "tool '{name}' ({}) exceeds max_door ({})",
                    door.as_str(),
                    max.as_str()
                ));
            }
        }
        if self.require_one_way_confirmation && door == DoorClass::OneWay {
            return Err(format!(
                "tool '{name}' (one_way) blocked by confirmation policy"
            ));
        }
        Ok(())
    }
}

impl ToolAuthorizer for TestToolPolicy {
    fn filter_tool_names(
        &self,
        state: &ToolAuthState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        Some(
            doors
                .iter()
                .filter(|(name, door)| self.allows(state, name, **door).is_ok())
                .map(|(name, _)| name.clone())
                .collect(),
        )
    }

    fn filter_visible_tool_names(
        &self,
        state: &ToolAuthState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        let allowed = self.filter_tool_names(state, doors)?;
        Some(
            allowed
                .into_iter()
                .filter(|name| !self.defer_tools.iter().any(|p| glob_match(p, name)))
                .collect(),
        )
    }

    fn check_call<'a>(
        &'a self,
        state: &'a ToolAuthState,
        call: &'a ToolInvocation,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        let res = self.allows(state, &call.name, door);
        Box::pin(async move { res })
    }
}

fn set_tool_policy(ctx: &mut Context, policy: TestToolPolicy) {
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(policy);
    ctx.extensions.insert(auth);
}

struct OopCodemodeHarness {
    child: tokio::process::Child,
    peer: Arc<RpcPeer>,
    active_ctx: Arc<AsyncMutex<Option<Context>>>,
    tools: Vec<ToolDecl>,
}

impl OopCodemodeHarness {
    fn error_code_for(err: &CodeModeError) -> RpcErrorCode {
        match err.code {
            ErrorCode::Forbidden | ErrorCode::RecursiveCall => RpcErrorCode::Forbidden,
            ErrorCode::UnknownTool => RpcErrorCode::MethodNotFound,
            ErrorCode::Cancelled => RpcErrorCode::Cancelled,
            ErrorCode::Timeout => RpcErrorCode::Timeout,
            ErrorCode::InvalidArguments => RpcErrorCode::InvalidParams,
            _ => RpcErrorCode::InternalError,
        }
    }

    async fn spawn(spec: PluginSpec) -> Result<Self, String> {
        let active_ctx: Arc<AsyncMutex<Option<Context>>> = Arc::default();
        let blocked_self: Arc<Mutex<BTreeSet<String>>> = Arc::default();
        let granted = spec.allowed.allows(Capability::ToolsInvoke);

        let mut reg = RpcRegistry::default();
        let ctx_list = Arc::clone(&active_ctx);
        let blocked_list = Arc::clone(&blocked_self);
        reg.register_rpc(METHOD_TOOLS_LIST, move |_params: ToolsListParams| {
            let ctx_list = Arc::clone(&ctx_list);
            let blocked_list = Arc::clone(&blocked_list);
            async move {
                if !granted {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        "capability 'tools.invoke' is not granted",
                    ));
                }
                let guard = ctx_list.lock().await;
                let Some(ref ctx) = *guard else {
                    return Ok(ToolsListResult { tools: Vec::new() });
                };
                let blocked = lock_or_recover(&blocked_list).clone();
                let allowed = ctx.authorized_tool_names();
                let tools: Vec<ToolDecl> = ctx
                    .funcs
                    .iter()
                    .filter(|f| f.is_tool() && !blocked.contains(&f.name))
                    .filter(|f| {
                        allowed
                            .as_ref()
                            .is_none_or(|names| names.iter().any(|n| n == &f.name))
                    })
                    .map(|f| tool_decl_from_func(f, None))
                    .collect();
                Ok(ToolsListResult { tools })
            }
        })?;

        let ctx_call = Arc::clone(&active_ctx);
        let blocked_call = Arc::clone(&blocked_self);
        reg.register_rpc(METHOD_TOOLS_CALL, move |params: ToolCallParams| {
            let ctx_call = Arc::clone(&ctx_call);
            let blocked_call = Arc::clone(&blocked_call);
            async move {
                if !granted {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        "capability 'tools.invoke' is not granted",
                    ));
                }
                if lock_or_recover(&blocked_call).contains(params.name.trim()) {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("recursive call to '{}' is forbidden", params.name),
                    ));
                }
                let effects = Arc::new(TestSideEffects::default());
                let mut snap = {
                    let guard = ctx_call.lock().await;
                    guard.clone().ok_or_else(|| {
                        RpcError::new(RpcErrorCode::InternalError, "no active host context")
                    })?
                };
                snap.extensions.insert(Arc::clone(&effects));
                let client = TestContextClient::from_parent(&snap, params.turn);
                let res = client.call_tool(params.name, params.args).await;
                if let Some(ref mut live) = *ctx_call.lock().await {
                    let discard = EventQueue::default();
                    let _ = effects.apply_to(live, &discard).await;
                    if let Some(parent_fx) =
                        live.extensions.get::<Arc<TestSideEffects>>().map(|e| Arc::clone(&*e))
                    {
                        let mut emitted = Vec::new();
                        while let Some(ev) = discard.try_pop() {
                            emitted.push(ev);
                        }
                        let tainted = live.tool_auth_state().tainted;
                        let patch: BTreeMap<String, Option<Value>> = live
                            .memory_kv()
                            .iter()
                            .map(|(k, v)| (k.clone(), Some(v.clone())))
                            .collect();
                        if tainted || !patch.is_empty() || !emitted.is_empty() {
                            parent_fx.record(tainted, patch, emitted);
                        }
                    }
                }
                let text = res.map_err(|e| RpcError::new(Self::error_code_for(&e), e.message))?;
                Ok(ToolCallResult {
                    text: Some(text),
                    ..Default::default()
                })
            }
        })?;

        let (prog, args) = spec.cmd.split_first().ok_or("empty cmd")?;
        let mut cmd = tokio::process::Command::new(prog);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        if !spec.cwd.as_os_str().is_empty() {
            cmd.current_dir(&spec.cwd);
        }
        cmd.envs(&spec.env);
        let mut child = cmd.spawn().map_err(|e| format!("spawn {prog}: {e}"))?;
        let stdin = child.stdin.take().ok_or("missing child stdin")?;
        let stdout = child.stdout.take().ok_or("missing child stdout")?;
        let peer = Arc::new(RpcPeer::spawn(
            tokio::io::BufReader::new(stdout),
            stdin,
            reg,
        ));

        let hello: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    config: spec.config.clone(),
                    host: spec.host.clone(),
                    group_configs: spec.group_configs.clone(),
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .map_err(|e| e.message)?;
        let tools = if !hello.tools.is_empty() {
            hello.tools
        } else {
            let listed: ToolsListResult = peer
                .call_typed(
                    METHOD_TOOLS_LIST,
                    &ToolsListParams::default(),
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .map_err(|e| e.message)?;
            listed.tools
        };
        if granted {
            lock_or_recover(&blocked_self).extend(tools.iter().map(|t| t.name.clone()));
        }
        Ok(Self {
            child,
            peer,
            active_ctx,
            tools,
        })
    }

    fn install_into(&self, ctx: &mut Context) {
        for decl in &self.tools {
            let peer = Arc::clone(&self.peer);
            let active_ctx = Arc::clone(&self.active_ctx);
            let name = decl.name.clone();
            let door = DoorClass::from_slug(decl.effective_door_slug()).unwrap_or_default();
            let schema = json!({
                "name": decl.name,
                "description": decl.description,
                "parameters": decl.parameters,
            });
            ctx.tool(
                Func::tool(schema, move |inp| {
                    let peer = Arc::clone(&peer);
                    let active_ctx = Arc::clone(&active_ctx);
                    let name = name.clone();
                    async move {
                        let prev = {
                            let mut g = active_ctx.lock().await;
                            std::mem::replace(&mut *g, inp.ctx().cloned())
                        };
                        let res: Result<ToolCallResult, RpcError> = peer
                            .call_typed(
                                METHOD_TOOLS_CALL,
                                &ToolCallParams {
                                    name,
                                    args: inp.event.payload,
                                    turn: inp.seq,
                                },
                                Some(Duration::from_secs(30)),
                                None,
                            )
                            .await;
                        *active_ctx.lock().await = prev;
                        let out = res.map_err(|e| e.message)?;
                        Ok(Output::text(out.text.unwrap_or_default()))
                    }
                })
                .with_door(door),
            );
        }
    }

    async fn shutdown(mut self) {
        let _ = self
            .peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams::default()).unwrap(),
            )
            .await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn walk_find(root: &Path, file: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|s| s.to_str()) == Some(file) {
                return Some(absolutize(p));
            }
        }
    }
    None
}

fn find_codemode_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-codemode")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return absolutize(pb);
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-codemode");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&srcdir), "impromptu-codemode") {
            return found;
        }
    }
    panic!("could not locate compiled `impromptu-codemode` binary");
}

async fn invoke(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    invoke_with(ctx, name, args, &q, &stop).await
}

async fn invoke_with(
    ctx: &mut Context,
    name: &str,
    args: Value,
    q: &EventQueue,
    stop: &CancellationToken,
) -> Result<String, String> {
    let call_pl = json!({ "id": format!("tc-{name}"), "name": name, "args": &args });
    if let Err((_, reason)) = ctx
        .dispatch_event(Event::new("tool.call", call_pl), 1, q, stop)
        .await
    {
        return Err(reason);
    }
    let effects = Arc::new(TestSideEffects::default());
    ctx.extensions.insert(Arc::clone(&effects));
    let call = ToolInvocation {
        id: format!("tc-{name}"),
        name: name.into(),
        args,
    };
    let out = ctx
        .invoke_tool_checked(call, 1, q, stop)
        .await
        .expect("not preempted")
        .output;
    let _ = ctx.extensions.remove::<Arc<TestSideEffects>>();
    effects.apply_to(ctx, q).await.expect("apply nested side effects");
    out
}

fn parse_err(raw: &str) -> CodeModeError {
    serde_json::from_str(raw)
        .unwrap_or_else(|e| panic!("expected JSON CodeModeError, got {raw:?} ({e})"))
}

fn register_catalog_tools(ctx: &mut Context) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let list_hits = Arc::new(AtomicUsize::new(0));
    let detail_hits = Arc::new(AtomicUsize::new(0));

    let lh = list_hits.clone();
    ctx.tool(
        Func::tool(
            json!({
                "name": "list_items",
                "description": "List all 500 inventory items with bulky payload blobs",
                "parameters": {
                    "type": "object",
                    "x-tags": ["inventory", "catalog"],
                    "properties": {
                        "bucket": { "type": "string", "description": "Optional bucket filter" }
                    }
                }
            }),
            move |_inp| {
                lh.fetch_add(1, Ordering::SeqCst);
                async move {
                    let blob = "x".repeat(120);
                    let items: Vec<Value> = (0..500)
                        .map(|i| {
                            let status = if matches!(i, 7 | 213 | 499) {
                                "urgent"
                            } else {
                                "ok"
                            };
                            json!({ "id": i, "status": status, "blob": blob })
                        })
                        .collect();
                    Ok(Output::text(serde_json::to_string(&items).unwrap()))
                }
            },
        )
        .with_door(DoorClass::Read)
        .with_meta_field("tags", json!(["inventory", "catalog"]))
        .with_meta_field("plugin", json!("inv")),
    );

    let dh = detail_hits.clone();
    ctx.tool(
        Func::tool(
            json!({
                "name": "get_item_detail",
                "description": "Fetch full metadata for one inventory item by id",
                "parameters": {
                    "type": "object",
                    "x-tags": ["inventory"],
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "integer" }
                    }
                }
            }),
            move |inp| {
                dh.fetch_add(1, Ordering::SeqCst);
                let id = inp.event.payload["id"].as_i64().unwrap_or(-1);
                async move {
                    Ok(Output::text(
                        json!({
                            "id": id,
                            "owner": format!("team-{id}"),
                            "extra_noise": "z".repeat(400)
                        })
                        .to_string(),
                    ))
                }
            },
        )
        .with_door(DoorClass::Read)
        .with_meta_field("tags", json!(["inventory"]))
        .with_meta_field("plugin", json!("inv")),
    );

    ctx.tool(
        Func::tool(
            json!({
                "name": "plain_ping",
                "description": "Return a plain non-JSON greeting string",
                "parameters": { "type": "object", "properties": {} }
            }),
            |_inp| async { Ok(Output::text("pong: hello")) },
        )
        .with_door(DoorClass::Read),
    );

    (list_hits, detail_hits)
}

type AuditLog = Arc<Mutex<Vec<String>>>;

fn attach_audit_log(ctx: &mut Context) -> (AuditLog, AuditLog) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let traces = Arc::new(Mutex::new(Vec::new()));
    let c = calls.clone();
    ctx.func(Func::on("audit_calls", ["tool.call"], move |inp, _| {
        let c = c.clone();
        async move {
            let name = inp.event.payload["name"]
                .as_str()
                .or_else(|| inp.event.payload["tool"].as_str())
                .unwrap_or("")
                .to_string();
            lock_or_recover(&c).push(name);
            Ok(Output::default())
        }
    }));
    let t = traces.clone();
    ctx.func(Func::on("audit_traces", ["trace.tool"], move |inp, _| {
        let t = t.clone();
        async move {
            let name = inp.event.payload["input"]["name"]
                .as_str()
                .unwrap_or("")
                .to_string();
            lock_or_recover(&t).push(name);
            Ok(Output::default())
        }
    }));
    (calls, traces)
}

#[tokio::test]
async fn inproc_multi_tool_chaining_and_payload_filtering_500_to_3() {
    let mut ctx = Context::default();
    let (list_hits, detail_hits) = register_catalog_tools(&mut ctx);
    let (audit_calls, audit_traces) = attach_audit_log(&mut ctx);
    ctx.install(&CodeModeHarness::default()).unwrap();

    let script = r#"
        const items = call("list_items", {});
        const urgent = items.filter((it) => it.status === "urgent");
        const summary = urgent.map((it) => {
            const d = call("get_item_detail", { id: it.id });
            return { id: d.id, owner: d.owner };
        });
        return { total_seen: items.length, urgent: summary };
    "#;

    let raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    assert!(
        raw.len() < 1024,
        "expected compact <1KB summary, got {} bytes: {raw}",
        raw.len()
    );
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert!(res.ok);
    assert!(!res.truncated);
    assert_eq!(res.calls, 4);
    assert_eq!(
        res.result,
        Some(json!({
            "total_seen": 500,
            "urgent": [
                { "id": 7, "owner": "team-7" },
                { "id": 213, "owner": "team-213" },
                { "id": 499, "owner": "team-499" }
            ]
        }))
    );
    assert_eq!(list_hits.load(Ordering::SeqCst), 1);
    assert_eq!(detail_hits.load(Ordering::SeqCst), 3);

    // Every sub-call fired tool.call and trace.tool on the normal tool bus.
    let seen_calls = lock_or_recover(&audit_calls).clone();
    assert!(
        seen_calls
            .iter()
            .filter(|n| n.as_str() == "list_items")
            .count()
            == 1,
        "{seen_calls:?}"
    );
    assert!(
        seen_calls
            .iter()
            .filter(|n| n.as_str() == "get_item_detail")
            .count()
            == 3,
        "{seen_calls:?}"
    );
    let seen_traces = lock_or_recover(&audit_traces).clone();
    assert_eq!(
        seen_traces
            .iter()
            .filter(|n| n.as_str() == "list_items")
            .count(),
        1
    );
    assert_eq!(
        seen_traces
            .iter()
            .filter(|n| n.as_str() == "get_item_detail")
            .count(),
        3
    );

    // Plain non-JSON tool output returns raw string; final-expression syntax works without `return`.
    let raw_expr = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('plain_ping').toUpperCase()" }),
    )
    .await
    .unwrap();
    let expr_res: ToolExecuteResult = serde_json::from_str(&raw_expr).unwrap();
    assert_eq!(expr_res.result, Some(json!("PONG: HELLO")));
}

#[tokio::test]
async fn tool_search_progressive_discovery_structured_predicate_and_policy_filter() {
    let mut ctx = Context::default();
    let mk = |name: &str, desc: &str, door: DoorClass, tags: &[&str], params: Value| {
        Func::tool(
            json!({ "name": name, "description": desc, "parameters": params }),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(door)
        .with_meta_field("tags", json!(tags))
    };
    ctx.tool(mk(
        "fs_read",
        "Read UTF-8 file contents from workspace",
        DoorClass::Read,
        &["fs", "io"],
        json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "fs_write",
        "Write file contents to workspace",
        DoorClass::TwoWay,
        &["fs", "io"],
        json!({ "type": "object", "properties": { "path": { "type": "string" }, "content": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "git_status",
        "Inspect repository working tree status",
        DoorClass::Read,
        &["vcs"],
        json!({ "type": "object", "properties": { "repo": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "db_drop",
        "Permanently drop database table",
        DoorClass::OneWay,
        &["db", "danger"],
        json!({ "type": "object", "properties": { "table": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "secret_dump",
        "Read secret tokens",
        DoorClass::Read,
        &["secret"],
        json!({ "type": "object", "properties": {} }),
    ));
    ctx.install(&CodeModeHarness::default()).unwrap();
    set_tool_policy(
        &mut ctx,
        TestToolPolicy {
            deny: vec!["secret_dump".into()],
            ..TestToolPolicy::default()
        },
    );

    async fn search(ctx: &mut Context, args: Value) -> ToolSearchResult {
        let raw = invoke(ctx, TOOL_SEARCH, args).await.unwrap();
        serde_json::from_str::<ToolSearchResult>(&raw).unwrap()
    }

    // Null defaults cleanly; excludes reserved codemode tools and RBAC-denied secret_dump.
    let all = search(&mut ctx, Value::Null).await;
    let all_names: Vec<&str> = all.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(all.total_available, 4, "{all_names:?}");
    assert!(!all_names.contains(&TOOL_EXECUTE));
    assert!(!all_names.contains(&TOOL_SEARCH));
    assert!(!all_names.contains(&"secret_dump"));

    // Keyword query, glob, names, doors, max_door, tags (AND), any_tags (OR), has_param.
    let by_q = search(&mut ctx, json!({ "query": "repository status" })).await;
    assert_eq!(
        by_q.tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        vec!["git_status"]
    );

    let by_glob = search(&mut ctx, json!({ "name_pattern": "{fs,git}_*" })).await;
    assert_eq!(by_glob.total_matches, 3);

    let by_names = search(&mut ctx, json!({ "names": ["fs_read", "db_drop"] })).await;
    assert_eq!(by_names.total_matches, 2);

    let by_doors = search(&mut ctx, json!({ "doors": ["one_way"] })).await;
    assert_eq!(by_doors.tools[0].name, "db_drop");

    let by_max = search(&mut ctx, json!({ "max_door": "read" })).await;
    assert_eq!(by_max.total_matches, 2);

    let by_tags = search(&mut ctx, json!({ "tags": ["FS", "io"] })).await;
    assert_eq!(by_tags.total_matches, 2);

    let by_any = search(&mut ctx, json!({ "any_tags": ["vcs", "danger"] })).await;
    assert_eq!(by_any.total_matches, 2);

    let by_param = search(
        &mut ctx,
        json!({ "has_param": "content", "include_schema": false }),
    )
    .await;
    assert_eq!(by_param.tools.len(), 1);
    assert_eq!(by_param.tools[0].name, "fs_write");
    assert!(by_param.tools[0].parameters.is_none());

    // Pagination.
    let page1 = search(&mut ctx, json!({ "limit": 2, "offset": 0 })).await;
    let page2 = search(&mut ctx, json!({ "limit": 2, "offset": 2 })).await;
    assert_eq!(page1.returned, 2);
    assert!(page1.has_more);
    assert_eq!(page2.returned, 2);
    assert!(!page2.has_more);

    // Bounded JS predicate with ZERO host bindings.
    let pred = search(
        &mut ctx,
        json!({
            "predicate": "typeof call === 'undefined' && typeof search === 'undefined' && tool.door === 'read' && tool.tags.includes('fs') && ('path' in tool.parameters.properties)"
        }),
    )
    .await;
    assert_eq!(
        pred.tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        vec!["fs_read"]
    );

    // Runaway predicate terminates cleanly with loop cap.
    let bad_pred = invoke(
        &mut ctx,
        TOOL_SEARCH,
        json!({ "predicate": "(() => { while (true) {} })()" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&bad_pred).code, ErrorCode::LoopLimitExceeded);

    // In-sandbox search() supports string shorthand, object filter, and chaining into call().
    let chained = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": r#"
                const found = search({ tags: ["vcs"], max_door: "read" });
                const byStr = search("workspace");
                const out = call(found.tools[0].name, { repo: "." });
                return { vcs: found.tools[0].name, ws_count: byStr.total_matches, out };
            "#
        }),
    )
    .await
    .unwrap();
    let parsed: ToolExecuteResult = serde_json::from_str(&chained).unwrap();
    assert_eq!(parsed.searches, 2);
    assert_eq!(parsed.calls, 1);
    assert_eq!(
        parsed.result,
        Some(json!({ "vcs": "git_status", "ws_count": 2, "out": "ok" }))
    );
}

#[tokio::test]
async fn sandbox_isolation_only_search_and_call_no_ambient_access() {
    let mut ctx = Context::default();
    ctx.install(&CodeModeHarness::default()).unwrap();

    let script = r#"
        const absent = [
            "fetch", "require", "process", "fs", "Deno", "Bun", "console",
            "setTimeout", "setInterval", "XMLHttpRequest", "WebSocket", "importScripts",
            "readFile", "exec", "env",
        ].every((k) => typeof globalThis[k] === "undefined");

        const throws = (fn) => { try { fn(); return false; } catch (_) { return true; } };
        globalThis.__leak = 42;
        return {
            has_search: typeof search === "function",
            has_call: typeof call === "function",
            absent,
            fixed_clock: Date.now() === 0,
            eval_blocked: throws(() => eval("1 + 1")),
            fn_ctor_blocked: throws(() => Function("return 1")()),
            arrow_ctor_blocked: throws(() => (() => {}).constructor("return 1")()),
            random_blocked: throws(() => Math.random()),
        };
    "#;
    let raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        res.result,
        Some(json!({
            "has_search": true,
            "has_call": true,
            "absent": true,
            "fixed_clock": true,
            "eval_blocked": true,
            "fn_ctor_blocked": true,
            "arrow_ctor_blocked": true,
            "random_blocked": true,
        }))
    );

    // Fresh context per call: no cross-call global leakage.
    let raw2 = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "typeof globalThis.__leak" }),
    )
    .await
    .unwrap();
    let res2: ToolExecuteResult = serde_json::from_str(&raw2).unwrap();
    assert_eq!(res2.result, Some(json!("undefined")));
}

#[tokio::test]
async fn security_rbac_one_way_door_and_blocking_hook_enforced() {
    let mut ctx = Context::default();
    let delete_hits = Arc::new(AtomicUsize::new(0));
    let secret_hits = Arc::new(AtomicUsize::new(0));
    let write_hits = Arc::new(AtomicUsize::new(0));

    let dh = delete_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "delete_prod", "description": "Destroy prod", "parameters": { "type": "object" } }),
            move |_| {
                dh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("deleted")) }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    let sh = secret_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "secret_read", "description": "Read secret", "parameters": { "type": "object" } }),
            move |_| {
                sh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("s3cr3t")) }
            },
        )
        .with_door(DoorClass::Read),
    );
    let wh = write_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "write_note", "description": "Write note", "parameters": { "type": "object" } }),
            move |_| {
                wh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("saved")) }
            },
        )
        .with_door(DoorClass::TwoWay),
    );

    // Blocking tool.call hook vetoes write_note when args.blocked === true.
    ctx.func(Func::on("veto_hook", ["tool.call"], |inp, _| async move {
        let name = inp.event.payload["name"].as_str().unwrap_or("");
        let blocked = inp.event.payload["args"]["blocked"]
            .as_bool()
            .unwrap_or(false);
        if name == "write_note" && blocked {
            return Err("blocked by policy hook".into());
        }
        Ok(Output::default())
    }));

    ctx.install(&CodeModeHarness::default()).unwrap();
    set_tool_policy(
        &mut ctx,
        TestToolPolicy {
            deny: vec!["secret_read".into()],
            max_door: Some(DoorClass::TwoWay),
            ..TestToolPolicy::default()
        },
    );

    let script = r#"
        function attempt(name, args) {
            try { return { ok: true, val: call(name, args) }; }
            catch (e) { return { ok: false, code: e.code, tool: e.tool }; }
        }
        return {
            del: attempt("delete_prod", {}),
            sec: attempt("secret_read", {}),
            vetoed: attempt("write_note", { blocked: true }),
            allowed: attempt("write_note", { blocked: false }),
            missing: attempt("no_such_tool", {}),
        };
    "#;
    let raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        res.result,
        Some(json!({
            "del": { "ok": false, "code": "forbidden", "tool": "delete_prod" },
            "sec": { "ok": false, "code": "forbidden", "tool": "secret_read" },
            "vetoed": { "ok": false, "code": "forbidden", "tool": "write_note" },
            "allowed": { "ok": true, "val": "saved" },
            "missing": { "ok": false, "code": "unknown_tool", "tool": "no_such_tool" },
        }))
    );
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);
    assert_eq!(secret_hits.load(Ordering::SeqCst), 0);
    assert_eq!(write_hits.load(Ordering::SeqCst), 1);

    // Uncaught one_way denial with require_one_way_confirmation (no confirm callback).
    set_tool_policy(
        &mut ctx,
        TestToolPolicy {
            require_one_way_confirmation: true,
            ..TestToolPolicy::default()
        },
    );
    let err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('delete_prod', {})" }),
    )
    .await
    .unwrap_err();
    let parsed = parse_err(&err);
    assert_eq!(parsed.code, ErrorCode::Forbidden, "{parsed:?}");
    assert_eq!(parsed.tool.as_deref(), Some("delete_prod"));
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn security_monotonic_taint_and_side_effects_propagate_even_on_error() {
    let mut ctx = Context::default();
    let mutate_hits = Arc::new(AtomicUsize::new(0));

    ctx.tool(
        Func::tool(
            json!({ "name": "fetch_untrusted", "description": "Read untrusted input", "parameters": { "type": "object" } }),
            |_| async {
                let mut out = Output::text("untrusted").with_tainted(true);
                out.state_patch.insert("demo.seen".into(), Some(json!(true)));
                out.emit.push(Event::new("demo.tainted", json!({ "src": "subcall" })));
                Ok(out)
            },
        )
        .with_door(DoorClass::Read),
    );
    let mh = mutate_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "mutate_state", "description": "Mutate state", "parameters": { "type": "object" } }),
            move |_| {
                mh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("mutated")) }
            },
        )
        .with_door(DoorClass::TwoWay),
    );
    ctx.install(&CodeModeHarness::default()).unwrap();

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let err = invoke_with(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": r#"
                call("fetch_untrusted", {});
                call("mutate_state", {});
            "#
        }),
        &q,
        &stop,
    )
    .await
    .unwrap_err();
    let parsed = parse_err(&err);
    assert_eq!(parsed.code, ErrorCode::Forbidden, "{parsed:?}");
    assert_eq!(mutate_hits.load(Ordering::SeqCst), 0);

    // Even though tool_execute failed, monotonic taint, state_patch, and emitted event propagated.
    let st = ctx.tool_auth_state();
    assert!(
        st.tainted,
        "outer turn must remain tainted after failed tool_execute"
    );
    assert_eq!(ctx.memory_kv().get("demo.seen"), Some(&json!(true)));
    let mut emitted = Vec::new();
    while let Some(ev) = q.try_pop() {
        emitted.push(ev.kind);
    }
    assert!(
        emitted.iter().any(|k| k == "demo.tainted"),
        "emitted={emitted:?}"
    );
}

#[tokio::test]
async fn recursive_tool_execute_and_tool_search_rejected_before_dispatch() {
    let mut ctx = Context::default();
    let (audit_calls, _) = attach_audit_log(&mut ctx);
    ctx.install(&CodeModeHarness::default()).unwrap();

    let raw = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": r#"
                const out = {};
                for (const t of ["tool_execute", "tool_search"]) {
                    try { call(t, { code: "1" }); out[t] = "allowed"; }
                    catch (e) { out[t] = { code: e.code, tool: e.tool }; }
                }
                return out;
            "#
        }),
    )
    .await
    .unwrap();
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert_eq!(res.calls, 0);
    assert_eq!(
        res.result,
        Some(json!({
            "tool_execute": { "code": "recursive_call", "tool": "tool_execute" },
            "tool_search": { "code": "recursive_call", "tool": "tool_search" },
        }))
    );
    let seen = lock_or_recover(&audit_calls).clone();
    assert_eq!(
        seen,
        vec![TOOL_EXECUTE.to_string()],
        "recursive calls must never reach tool bus"
    );

    let uncaught = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('tool_execute', { code: '1' })" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&uncaught).code, ErrorCode::RecursiveCall);
}

#[tokio::test]
async fn caps_loop_recursion_call_search_timeout_cancel_memory_and_code_size() {
    let mut ctx = Context::default();
    let echo_hits = Arc::new(AtomicUsize::new(0));
    let eh = echo_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "echo", "description": "Echo", "parameters": { "type": "object" } }),
            move |inp| {
                eh.fetch_add(1, Ordering::SeqCst);
                let n = inp.event.payload["bytes"].as_u64().unwrap_or(1) as usize;
                async move { Ok(Output::text("a".repeat(n))) }
            },
        )
        .with_door(DoorClass::Read),
    );
    ctx.tool(
        Func::tool(
            json!({ "name": "slow", "description": "Sleep", "parameters": { "type": "object" } }),
            |_| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(Output::text("late"))
            },
        )
        .with_door(DoorClass::Read),
    );

    let cfg = CodeModeConfig {
        timeout_ms: 2_000,
        max_calls: 3,
        max_searches: 2,
        max_loop_iterations: 1_000,
        max_recursion_depth: 16,
        max_memory_bytes: 64 * 1024,
        max_code_bytes: 2_048,
        ..CodeModeConfig::default()
    };
    ctx.install(&CodeModeHarness::new(cfg)).unwrap();

    // Infinite loop (even inside try/catch or try/finally) is uncatchable.
    for code in [
        "while (true) {}",
        "try { while (true) {} } catch (e) { return 'swallowed'; }",
        "try { while (true) {} } finally { return 'swallowed'; }",
    ] {
        let err = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": code }))
            .await
            .unwrap_err();
        assert_eq!(
            parse_err(&err).code,
            ErrorCode::LoopLimitExceeded,
            "code={code}"
        );
    }

    // User JS cannot spoof uncatchable sandbox budget/lifecycle error codes.
    let spoof = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "throw { code: 'timeout', message: 'fake' };" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&spoof).code, ErrorCode::ScriptError);

    // Infinite recursion (even inside try/catch).
    let rec_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "try { function f() { return f(); } f(); } catch (e) { return 'ok'; }" }),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            parse_err(&rec_err).code,
            ErrorCode::RecursionLimitExceeded | ErrorCode::StackLimitExceeded
        ),
        "got {rec_err}"
    );

    // max_calls cap (even when caller requests higher max_calls=50 and wraps in try/catch).
    let call_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": "for (let i = 0; i < 10; i++) { try { call('echo', {}); } catch (e) {} }",
            "max_calls": 50
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&call_err).code, ErrorCode::CallLimitExceeded);
    assert_eq!(echo_hits.load(Ordering::SeqCst), 3);

    // Caller can tighten max_calls; out-of-range max_calls rejected.
    echo_hits.store(0, Ordering::SeqCst);
    let tight_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('echo'); call('echo');", "max_calls": 1 }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&tight_err).code, ErrorCode::CallLimitExceeded);
    assert_eq!(echo_hits.load(Ordering::SeqCst), 1);

    let bad_arg = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "1", "max_calls": 0 }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&bad_arg).code, ErrorCode::InvalidArguments);

    // max_searches cap (uncatchable).
    let search_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "for (let i = 0; i < 5; i++) { try { search(); } catch (e) {} }" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&search_err).code, ErrorCode::SearchLimitExceeded);

    // Wall-clock timeout (uncatchable) terminates promptly.
    let t0 = Instant::now();
    let to_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": "try { call('slow', {}); } catch (e) { return 'swallowed'; }",
            "timeout_ms": 120
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&to_err).code, ErrorCode::Timeout);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "timeout took {:?}",
        t0.elapsed()
    );

    // External cancellation interrupts an in-flight call.
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let stop_bg = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        stop_bg.cancel();
    });
    let call = ToolInvocation {
        id: "tc-cancel".into(),
        name: TOOL_EXECUTE.into(),
        args: json!({ "code": "call('slow', {})" }),
    };
    let t1 = Instant::now();
    let cancel_res = ctx.invoke_tool_checked(call, 1, &q, &stop).await;
    assert!(t1.elapsed() < Duration::from_secs(2));
    if let Ok(tr) = cancel_res {
        let err = tr.output.unwrap_err();
        assert_eq!(parse_err(&err).code, ErrorCode::Cancelled);
    }

    // Memory caps: repeat, padEnd, Array.fill, Array.join, ArrayBuffer, TOCTOU valueOf, payload.
    for mem_code in [
        "try { 'a'.repeat(1000000); } catch (e) { return 'swallowed'; }",
        "try { 'a'.padEnd(1000000, 'x'); } catch (e) { return 'swallowed'; }",
        "try { new Array(100000).fill(1); } catch (e) { return 'swallowed'; }",
        "try { new Array(1000).join('x'.repeat(200)); } catch (e) { return 'swallowed'; }",
        "new ArrayBuffer(1000000)",
        "let n = 0; 'a'.repeat({ valueOf() { return n++ === 0 ? 1 : 10000000; } }).length",
        "try { call('echo', { bytes: 40000 }); call('echo', { bytes: 40000 }); } catch (e) { return 'swallowed'; }",
    ] {
        let out = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": mem_code })).await;
        if mem_code.contains("valueOf") {
            // TOCTOU-free coercion passes the first coerced value (1), never 10_000_000.
            let res: ToolExecuteResult = serde_json::from_str(&out.unwrap()).unwrap();
            assert_eq!(res.result, Some(json!(1)));
        } else {
            let err = out.unwrap_err();
            assert_eq!(parse_err(&err).code, ErrorCode::MemoryLimitExceeded, "code={mem_code} err={err}");
        }
    }

    // Code size cap applies to both tool_execute code and tool_search predicate.
    let huge_code = format!("// {}", "a".repeat(3_000));
    let size_err = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": huge_code }))
        .await
        .unwrap_err();
    assert_eq!(parse_err(&size_err).code, ErrorCode::CodeTooLarge);
    let pred_size_err = invoke(
        &mut ctx,
        TOOL_SEARCH,
        json!({ "predicate": format!("true /* {} */", "a".repeat(3_000)) }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&pred_size_err).code, ErrorCode::CodeTooLarge);
}

#[tokio::test]
async fn oversized_output_deterministic_utf8_safe_truncation() {
    let mut ctx = Context::default();
    ctx.install(&CodeModeHarness::default()).unwrap();

    for cap in [256usize, 512, 1024] {
        let code = "'🚀日本語αβγ'.repeat(400)";
        let r1 = invoke(
            &mut ctx,
            TOOL_EXECUTE,
            json!({ "code": code, "max_output_bytes": cap }),
        )
        .await
        .unwrap();
        let r2 = invoke(
            &mut ctx,
            TOOL_EXECUTE,
            json!({ "code": code, "max_output_bytes": cap }),
        )
        .await
        .unwrap();
        assert_eq!(r1, r2, "truncation must be deterministic");
        assert!(
            r1.len() <= cap,
            "serialized len {} exceeded cap {cap}: {r1}",
            r1.len()
        );
        let parsed: ToolExecuteResult = serde_json::from_str(&r1).unwrap();
        assert!(parsed.ok);
        assert!(parsed.truncated);
        assert!(parsed.result.is_none());
        assert!(parsed.result_preview.is_some());
        let meta = parsed.truncation.expect("truncation metadata");
        assert_eq!(meta.max_output_bytes, cap);
        assert_eq!(
            meta.original_bytes,
            meta.returned_bytes + meta.omitted_bytes
        );
        assert!(meta.omitted_bytes > 0);
    }

    // Search result truncation stays strictly <= cap with consistent byte accounting.
    let tools: Vec<ToolSearchEntry> = (0..10)
        .map(|i| ToolSearchEntry {
            name: format!("tool_{i}"),
            description: "d".repeat(200),
            door: DoorClass::Read,
            tags: vec!["tag".into()],
            plugin: None,
            parameters: Some(json!({ "type": "object" })),
        })
        .collect();
    let bounded = format_bounded_search_result(
        ToolSearchResult {
            returned: tools.len(),
            total_matches: tools.len(),
            total_available: tools.len(),
            tools,
            offset: 0,
            has_more: false,
            truncated: false,
            truncation: None,
        },
        600,
    )
    .unwrap();
    assert!(bounded.len() <= 600, "len={}", bounded.len());
    let sr: ToolSearchResult = serde_json::from_str(&bounded).unwrap();
    assert!(sr.truncated);
    assert!(sr.has_more);
    assert_eq!(sr.returned, sr.tools.len());
    let meta = sr.truncation.unwrap();
    assert_eq!(
        meta.original_bytes,
        meta.returned_bytes + meta.omitted_bytes
    );
    assert!(meta.omitted_bytes > 0);
}

#[test]
fn disabled_inproc_invalid_config_and_opt_in_manifest_default() {
    let mut ctx = Context::default();
    ctx.install(&CodeModeHarness::disabled()).unwrap();
    assert!(ctx.tool_doors().is_empty());

    let mut ctx_bad = Context::default();
    let bad = CodeModeConfig {
        max_calls: 0,
        ..CodeModeConfig::default()
    };
    assert!(bad.validate().is_err());
    assert!(ctx_bad.install(&CodeModeHarness::new(bad)).is_err());

    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("codemode");
    std::fs::create_dir_all(&pdir).unwrap();
    let (default_spec, default_enabled) =
        parse_plugin_manifest_str(PLUGIN_NAME, &pdir, CODEMODE_PLUGIN_TOML, None).unwrap();
    assert!(
        default_enabled && default_spec.name == PLUGIN_NAME,
        "default_enabled = true plugin must auto-load by default"
    );
    let enabled_cfg = tmp.path().join("default.toml");
    std::fs::write(&enabled_cfg, "").unwrap();
    let loaded = builtin_plugin_spec(Some(&enabled_cfg)).expect("default builtin_plugin_spec");
    assert_eq!(loaded.name, PLUGIN_NAME);
    assert!(loaded.allowed.allows(Capability::ToolsInvoke));

    let opt_out_cfg = tmp.path().join("opt_out.toml");
    std::fs::write(&opt_out_cfg, "[plugins.codemode]\nenabled = false\n").unwrap();
    assert!(
        builtin_plugin_spec(Some(&opt_out_cfg)).is_none(),
        "explicit [plugins.codemode] enabled = false must disable codemode"
    );

    let legacy_cfg = tmp.path().join("legacy.toml");
    std::fs::write(&legacy_cfg, "[plugins.oop.codemode]\nenabled = true\n").unwrap();
    assert!(
        builtin_plugin_spec(Some(&legacy_cfg)).is_none(),
        "legacy [plugins.oop] section must fail closed in policy_for_plugin"
    );
}

fn oop_spec(bin: &Path, root: &Path, policy: &PluginPolicyConfig) -> PluginSpec {
    let (mut spec, _) =
        parse_plugin_manifest_str(PLUGIN_NAME, root, CODEMODE_PLUGIN_TOML, Some(policy)).unwrap();
    spec.default_enabled = Some(true);
    spec.cmd = vec![bin.to_string_lossy().into_owned()];
    spec
}

#[tokio::test]
async fn oop_exec_plugins_e2e_chaining_search_rbac_recursion_and_cap_gate() {
    let bin = find_codemode_bin();
    let tmp = tempfile::tempdir().unwrap();

    // 1. Granted `tools` + `tools.invoke` over live child-process RPC.
    let spec = oop_spec(
        &bin,
        tmp.path(),
        &PluginPolicyConfig {
            enabled: Some(true),
            grant_manifest: true,
            ..Default::default()
        },
    );
    let oop = OopCodemodeHarness::spawn(spec)
        .await
        .expect("prepare impromptu-codemode");

    let mut ctx = Context::default();
    let (list_hits, detail_hits) = register_catalog_tools(&mut ctx);
    let delete_hits = Arc::new(AtomicUsize::new(0));
    let dh = delete_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "delete_prod", "description": "Danger", "parameters": { "type": "object" } }),
            move |_| {
                dh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("boom")) }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    let (_, audit_traces) = attach_audit_log(&mut ctx);
    oop.install_into(&mut ctx);
    set_tool_policy(
        &mut ctx,
        TestToolPolicy {
            max_door: Some(DoorClass::TwoWay),
            ..TestToolPolicy::default()
        },
    );

    // OOP tool_search reads x-tags from parameters schema and runs bounded predicate.
    let sr_raw = invoke(
        &mut ctx,
        TOOL_SEARCH,
        json!({ "tags": ["catalog"], "predicate": "tool.door === 'read'" }),
    )
    .await
    .unwrap();
    let sr: ToolSearchResult = serde_json::from_str(&sr_raw).unwrap();
    assert_eq!(
        sr.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        vec!["list_items"]
    );

    // OOP 500 -> 3 chaining + one_way denial + recursive call rejection in one turn.
    let script = r#"
        const items = call("list_items", {});
        const urgent = items
            .filter((x) => x.status === "urgent")
            .map((x) => call("get_item_detail", { id: x.id }).owner);
        let delCode = null;
        try { call("delete_prod", {}); } catch (e) { delCode = e.code; }
        let recCode = null;
        try { call("tool_execute", { code: "1" }); } catch (e) { recCode = e.code; }
        return { urgent, delCode, recCode };
    "#;
    let exec_raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    assert!(exec_raw.len() < 1024);
    let exec_res: ToolExecuteResult = serde_json::from_str(&exec_raw).unwrap();
    assert_eq!(
        exec_res.result,
        Some(json!({
            "urgent": ["team-7", "team-213", "team-499"],
            "delCode": "forbidden",
            "recCode": "recursive_call",
        }))
    );
    assert_eq!(list_hits.load(Ordering::SeqCst), 1);
    assert_eq!(detail_hits.load(Ordering::SeqCst), 3);
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);
    let traces = lock_or_recover(&audit_traces).clone();
    assert_eq!(
        traces.iter().filter(|n| n.as_str() == "list_items").count(),
        1
    );
    assert_eq!(
        traces
            .iter()
            .filter(|n| n.as_str() == "get_item_detail")
            .count(),
        3
    );

    // Cross-sub-call monotonic taint persists over OOP tools/call even when script fails.
    let oop_mut_hits = Arc::new(AtomicUsize::new(0));
    let omh = oop_mut_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "read_taint", "description": "Taint", "parameters": { "type": "object" } }),
            |_| async { Ok(Output::text("tainted").with_tainted(true)) },
        )
        .with_door(DoorClass::Read),
    );
    ctx.tool(
        Func::tool(
            json!({ "name": "write_after_taint", "description": "Mutate", "parameters": { "type": "object" } }),
            move |_| {
                omh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("mutated")) }
            },
        )
        .with_door(DoorClass::TwoWay),
    );
    let taint_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('read_taint', {}); call('write_after_taint', {});" }),
    )
    .await
    .unwrap_err();
    let taint_json = &taint_err[taint_err.find('{').expect("JSON CodeModeError suffix")..];
    let taint_parsed = parse_err(taint_json);
    assert_eq!(taint_parsed.code, ErrorCode::Forbidden);
    assert_eq!(taint_parsed.tool.as_deref(), Some("write_after_taint"));
    assert_eq!(oop_mut_hits.load(Ordering::SeqCst), 0);
    assert!(ctx.tool_auth_state().tainted);

    oop.shutdown().await;

    // 2. Without `tools.invoke` capability granted, host rejects nested tools/list and tools/call.
    let unpriv_spec = oop_spec(
        &bin,
        tmp.path(),
        &PluginPolicyConfig {
            enabled: Some(true),
            grant_manifest: false,
            allow: Some(vec!["tools".into()]),
            ..Default::default()
        },
    );
    let oop_unpriv = OopCodemodeHarness::spawn(unpriv_spec)
        .await
        .expect("prepare unprivileged impromptu-codemode");
    let mut ctx2 = Context::default();
    let (lh2, _) = register_catalog_tools(&mut ctx2);
    oop_unpriv.install_into(&mut ctx2);

    let denied = invoke(
        &mut ctx2,
        TOOL_EXECUTE,
        json!({ "code": "call('list_items', {})" }),
    )
    .await
    .unwrap_err();
    assert!(
        denied.contains("forbidden") || denied.contains("tools.invoke"),
        "expected forbidden error without tools.invoke, got {denied}"
    );
    assert_eq!(lh2.load(Ordering::SeqCst), 0);

    // Pure JS still works without tools.invoke, and tool_search is denied.
    let pure_raw = invoke(&mut ctx2, TOOL_EXECUTE, json!({ "code": "21 * 2" }))
        .await
        .unwrap();
    let pure_res: ToolExecuteResult = serde_json::from_str(&pure_raw).unwrap();
    assert_eq!(pure_res.result, Some(json!(42)));
    let search_denied = invoke(&mut ctx2, TOOL_SEARCH, json!({})).await.unwrap_err();
    assert!(
        search_denied.contains("forbidden") || search_denied.contains("tools.invoke"),
        "expected forbidden error for tool_search without tools.invoke, got {search_denied}"
    );
    oop_unpriv.shutdown().await;
}

#[tokio::test]
async fn deferred_tools_hidden_from_model_specs_but_discoverable_and_callable_via_codemode() {
    let policy = TestToolPolicy::default().with_defer_tools(["get_item_*"]);
    let mut ctx = Context::default();
    set_tool_policy(&mut ctx, policy);
    let (_lh, dh) = register_catalog_tools(&mut ctx);
    ctx.install(&CodeModeHarness::default()).unwrap();

    // `visible_tool_names()` excludes deferred `get_item_detail`, keeping `list_items` + codemode.
    let visible = ctx.visible_tool_names().unwrap();
    assert!(visible.iter().any(|n| n == "list_items"));
    assert!(visible.iter().any(|n| n == TOOL_SEARCH));
    assert!(visible.iter().any(|n| n == TOOL_EXECUTE));
    assert!(!visible.iter().any(|n| n == "get_item_detail"));

    // Filtered visible `tool_specs` omits `get_item_detail` and is sorted deterministically.
    let mut auth_state = ctx.tool_auth_state();
    auth_state
        .tool_specs
        .retain(|s| s["name"].as_str().is_some_and(|n| visible.iter().any(|v| v == n)));
    ctx.set_tool_auth_state(auth_state);
    let spec_names: Vec<String> = ctx
        .tool_auth_state()
        .tool_specs
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(!spec_names.iter().any(|n| n == "get_item_detail"));
    let mut sorted = spec_names.clone();
    sorted.sort();
    assert_eq!(spec_names, sorted, "tool_specs must remain sorted by name");

    // `tool_search` discovers the deferred tool and returns its schema.
    let found_raw = invoke(&mut ctx, TOOL_SEARCH, json!({ "query": "get_item_detail" }))
        .await
        .unwrap();
    let found: ToolSearchResult = serde_json::from_str(&found_raw).unwrap();
    assert!(found.tools.iter().any(|t| t.name == "get_item_detail"));

    // `tool_execute` invokes the deferred tool through the normal authorized tool bus.
    let exec_raw = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "return call('get_item_detail', { id: 7 });" }),
    )
    .await
    .unwrap();
    let exec_res: ToolExecuteResult = serde_json::from_str(&exec_raw).unwrap();
    assert_eq!(dh.load(Ordering::SeqCst), 1);
    assert_eq!(exec_res.result.unwrap()["id"], json!(7));
}

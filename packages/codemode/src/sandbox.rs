//! Bounded pure-Rust `boa_engine` JavaScript sandbox for `tool_execute` and `tool_search`
//! predicates.
//!
//! Exposes zero ambient filesystem, network, process, timer, or console globals. In plain
//! `tool_execute`, only `search(filter?)` and `call(tool_name, args?)` are registered; when a
//! host-authoritative [`CallContext`] and [`AgentInvoker`] are attached, a frozen `agent.invoke`
//! binding (and optional read-only `input` global) are also exposed. In `tool_search` predicates,
//! zero host bindings are registered.

use crate::bridge::HostToolClient;
use crate::callable::{
    effective_deadline_duration, epoch_now_ms, invoke_agent_bounded, next_run_id,
    settle_child_budget, AgentInvokeFailure, AgentInvokeSpec, AgentInvoker, BudgetUsage,
    CallContext, CallError, CallErrorCode, CallTraceEntry, Callable, CallableKind,
};
use crate::contract::{
    CodeModeConfig, CodeModeError, ErrorCode, ExecutionOutcome, ToolDescriptor, ToolExecuteArgs,
    ToolSearchArgs, ToolSearchResult, PREDICATE_MAX_LOOP_ITERATIONS, PREDICATE_MAX_TIMEOUT_MS,
    TOOL_AGENT_INVOKE, TOOL_EXECUTE, TOOL_SEARCH,
};
use crate::search::{filter_tools_structured, paginate_tools};
use boa_engine::builtins::promise::PromiseState;
use boa_engine::context::time::FixedClock;
use boa_engine::context::{ContextBuilder, HostHooks};
use boa_engine::job::{IdleJobExecutor, Job, JobExecutor, PromiseJob};
use boa_engine::module::IdleModuleLoader;
use boa_engine::object::builtins::JsPromise;
use boa_engine::object::{IntegrityLevel, JsObject, ObjectInitializer};
use boa_engine::property::Attribute;
use boa_engine::realm::Realm;
use boa_engine::{
    js_string, Context as JsContext, JsArgs, JsError, JsNativeError, JsResult, JsString, JsValue,
    NativeFunction, Script, Source,
};
use impromptu_core::protocol::ScopeBudget;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::runtime::Handle as TokioHandle;
use tokio_util::sync::CancellationToken;

const SANDBOX_THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;
const SANDBOX_BACKTRACE_LIMIT: usize = 16;
const RECV_GRACE: Duration = Duration::from_millis(50);

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct SandboxHooks {
    max_buffer_bytes: u64,
}

impl HostHooks for SandboxHooks {
    fn ensure_can_compile_strings(
        &self,
        _realm: Realm,
        _parameters: &[JsString],
        _body: &JsString,
        _direct: bool,
        _context: &mut JsContext,
    ) -> JsResult<()> {
        Err(JsNativeError::typ()
            .with_message("dynamic code evaluation (eval/Function) is disabled in codemode sandbox")
            .into())
    }

    fn local_timezone_offset_seconds(&self, _unix_time_seconds: i64) -> i32 {
        0
    }

    fn max_buffer_size(&self, _context: &mut JsContext) -> u64 {
        self.max_buffer_bytes
    }
}

/// FIFO `PromiseJob`-only executor enforcing `max_jobs`, wall-clock `deadline`, and cancellation
/// so `await` / `Promise.then` microtask loops cannot spin the sandbox thread unboundedly.
struct BoundedJobExecutor {
    queue: RefCell<VecDeque<PromiseJob>>,
    max_jobs: u64,
    deadline: Instant,
    cancel: CancellationToken,
}

impl BoundedJobExecutor {
    fn new(max_jobs: u64, deadline: Instant, cancel: CancellationToken) -> Self {
        Self {
            queue: RefCell::new(VecDeque::new()),
            max_jobs,
            deadline,
            cancel,
        }
    }
}

impl JobExecutor for BoundedJobExecutor {
    fn enqueue_job(self: Rc<Self>, job: Job, _context: &mut JsContext) {
        if let Job::PromiseJob(pj) = job {
            let mut q = self.queue.borrow_mut();
            if (q.len() as u64) >= self.max_jobs {
                let _ = record_fatal(CodeModeError::new(
                    ErrorCode::LoopLimitExceeded,
                    format!(
                        "codemode promise microtask queue limit ({}) exceeded",
                        self.max_jobs
                    ),
                ));
                return;
            }
            q.push_back(pj);
        }
    }

    fn run_jobs(self: Rc<Self>, context: &mut JsContext) -> JsResult<()> {
        let mut ran = 0u64;
        loop {
            if let Some(fatal) = ACTIVE_FATAL.with(|c| c.borrow().clone()) {
                return Err(JsNativeError::runtime_limit()
                    .with_message(fatal.message)
                    .into());
            }
            if self.cancel.is_cancelled() {
                return Err(record_fatal(CodeModeError::new(
                    ErrorCode::Cancelled,
                    "codemode execution cancelled",
                )));
            }
            if Instant::now() >= self.deadline {
                return Err(record_fatal(CodeModeError::new(
                    ErrorCode::Timeout,
                    "codemode execution timed out",
                )));
            }
            let Some(job) = self.queue.borrow_mut().pop_front() else {
                return Ok(());
            };
            if ran >= self.max_jobs {
                return Err(record_fatal(CodeModeError::new(
                    ErrorCode::LoopLimitExceeded,
                    format!(
                        "codemode promise microtask limit ({}) exceeded",
                        self.max_jobs
                    ),
                )));
            }
            ran += 1;
            let _ = job.call(context)?;
        }
    }
}

struct SandboxCallState {
    invoker: Arc<dyn AgentInvoker>,
    run_id: String,
    context: CallContext,
    children: Vec<CallTraceEntry>,
    usage: BudgetUsage,
    evidence_blobs: Vec<String>,
}

struct ThreadSandbox {
    client: Arc<dyn HostToolClient>,
    rt: TokioHandle,
    cfg: CodeModeConfig,
    max_calls: u32,
    calls: u32,
    searches: u32,
    payload_bytes: usize,
    deadline: Instant,
    cancel: CancellationToken,
    call_state: Option<SandboxCallState>,
}

thread_local! {
    static ACTIVE_SANDBOX: RefCell<Option<ThreadSandbox>> = const { RefCell::new(None) };
    static ACTIVE_FATAL: RefCell<Option<CodeModeError>> = const { RefCell::new(None) };
}

struct ClearThreadState;

impl Drop for ClearThreadState {
    fn drop(&mut self) {
        ACTIVE_SANDBOX.with(|cell| *cell.borrow_mut() = None);
        ACTIVE_FATAL.with(|cell| *cell.borrow_mut() = None);
    }
}

fn record_fatal(err: CodeModeError) -> JsError {
    let msg = err.message.clone();
    ACTIVE_FATAL.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(err);
        }
    });
    JsNativeError::runtime_limit().with_message(msg).into()
}

fn with_sandbox<R>(f: impl FnOnce(&mut ThreadSandbox) -> JsResult<R>) -> JsResult<R> {
    ACTIVE_SANDBOX.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(sb) = guard.as_mut() else {
            return Err(JsNativeError::error()
                .with_message("codemode sandbox inactive")
                .into());
        };
        f(sb)
    })
}

fn remaining_budget(sb: &ThreadSandbox) -> JsResult<Duration> {
    if let Some(fatal) = ACTIVE_FATAL.with(|c| c.borrow().clone()) {
        return Err(JsNativeError::runtime_limit()
            .with_message(fatal.message)
            .into());
    }
    if sb.cancel.is_cancelled() {
        return Err(record_fatal(CodeModeError::new(
            ErrorCode::Cancelled,
            "codemode execution cancelled",
        )));
    }
    let now = Instant::now();
    if now >= sb.deadline {
        return Err(record_fatal(CodeModeError::new(
            ErrorCode::Timeout,
            "codemode execution timed out",
        )));
    }
    Ok(sb.deadline.saturating_duration_since(now))
}

fn charge_payload_bytes(sb: &mut ThreadSandbox, add: usize, label: &str) -> JsResult<()> {
    let next = sb.payload_bytes.saturating_add(add);
    if next > sb.cfg.max_memory_bytes {
        return Err(record_fatal(CodeModeError::new(
            ErrorCode::MemoryLimitExceeded,
            format!(
                "codemode memory limit ({} bytes) exceeded by {label} (cumulative {next} bytes)",
                sb.cfg.max_memory_bytes
            ),
        )));
    }
    sb.payload_bytes = next;
    Ok(())
}

fn structured_js_error(err: CodeModeError, ctx: &mut JsContext) -> JsError {
    if err.code.is_uncatchable() {
        return record_fatal(err);
    }
    let native = JsNativeError::error().with_message(err.message.clone());
    let opaque = native.to_opaque(ctx);
    let _ = opaque.set(
        js_string!("code"),
        js_string!(err.code.as_str()),
        false,
        ctx,
    );
    if let Some(ref tool) = err.tool {
        let _ = opaque.set(js_string!("tool"), js_string!(tool.as_str()), false, ctx);
    }
    JsError::from_opaque(opaque.into())
}

fn run_host_future<T, F>(
    rt: &TokioHandle,
    remaining: Duration,
    cancel: CancellationToken,
    fut: F,
) -> Result<T, CodeModeError>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, CodeModeError>> + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = rt.spawn(async move {
        let res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                Err(CodeModeError::new(ErrorCode::Cancelled, "codemode execution cancelled"))
            }
            r = tokio::time::timeout(remaining, fut) => match r {
                Ok(inner) => inner,
                Err(_) => Err(CodeModeError::new(ErrorCode::Timeout, "codemode execution timed out")),
            }
        };
        let _ = tx.send(res);
    });
    match rx.recv_timeout(remaining.saturating_add(RECV_GRACE)) {
        Ok(res) => res,
        Err(_) => {
            handle.abort();
            Err(CodeModeError::new(
                ErrorCode::Timeout,
                "codemode execution timed out",
            ))
        }
    }
}

fn js_disabled_random(_: &JsValue, _: &[JsValue], _: &mut JsContext) -> JsResult<JsValue> {
    Err(JsNativeError::typ()
        .with_message("Math.random is disabled in codemode sandbox")
        .into())
}

fn parse_search_arg(args: &[JsValue], ctx: &mut JsContext) -> JsResult<ToolSearchArgs> {
    let Some(first) = args.first() else {
        return Ok(ToolSearchArgs::default());
    };
    if first.is_undefined() || first.is_null() {
        return Ok(ToolSearchArgs::default());
    }
    if let Some(s) = first.as_string() {
        return Ok(ToolSearchArgs {
            query: Some(s.to_std_string_escaped()),
            ..ToolSearchArgs::default()
        });
    }
    let val = first.to_json(ctx)?.unwrap_or(Value::Null);
    if !val.is_object() {
        return Err(structured_js_error(
            CodeModeError::new(
                ErrorCode::InvalidArguments,
                "search(filter?) expects a query string, filter object, or no arguments",
            ),
            ctx,
        ));
    }
    serde_json::from_value::<ToolSearchArgs>(val).map_err(|e| {
        structured_js_error(
            CodeModeError::new(
                ErrorCode::InvalidArguments,
                format!("invalid search filter: {e}"),
            ),
            ctx,
        )
    })
}

fn js_search(_: &JsValue, args: &[JsValue], ctx: &mut JsContext) -> JsResult<JsValue> {
    let search_args = parse_search_arg(args, ctx)?;
    let (client, rt, remaining, cfg, deadline, cancel, allowed_tools) = with_sandbox(|sb| {
        let rem = remaining_budget(sb)?;
        if sb.searches >= sb.cfg.max_searches {
            return Err(record_fatal(CodeModeError::new(
                ErrorCode::SearchLimitExceeded,
                format!(
                    "codemode max_searches limit ({}) exceeded",
                    sb.cfg.max_searches
                ),
            )));
        }
        sb.searches += 1;
        let allowed = sb
            .call_state
            .as_ref()
            .map(|cs| cs.context.allowed_tools.clone());
        Ok((
            sb.client.clone(),
            sb.rt.clone(),
            rem,
            sb.cfg.clone(),
            sb.deadline,
            sb.cancel.clone(),
            allowed,
        ))
    })?;

    let mut catalog = run_host_future(&rt, remaining, cancel.clone(), async move {
        client.list_tools().await
    })
    .map_err(|e| structured_js_error(e, ctx))?;
    if let Some(ref allowed) = allowed_tools {
        catalog.retain(|t| allowed.contains(t.name.trim()));
    }

    let (total_available, mut candidates) =
        filter_tools_structured(&catalog, &search_args).map_err(|e| structured_js_error(e, ctx))?;
    if let Some(ref pred) = search_args.predicate {
        let pred_deadline =
            deadline.min(Instant::now() + Duration::from_millis(PREDICATE_MAX_TIMEOUT_MS));
        candidates = evaluate_predicate_sync(candidates, pred, &cfg, pred_deadline, &cancel)
            .map_err(|e| structured_js_error(e, ctx))?;
    }
    let result = paginate_tools(total_available, candidates, &search_args)
        .map_err(|e| structured_js_error(e, ctx))?;
    let json_val = serde_json::to_value(&result).map_err(|e| {
        structured_js_error(
            CodeModeError::new(ErrorCode::InternalError, e.to_string()),
            ctx,
        )
    })?;
    let approx_len = serde_json::to_vec(&json_val).map_or(0, |b| b.len());
    with_sandbox(|sb| charge_payload_bytes(sb, approx_len, "search() response"))?;
    JsValue::from_json(&json_val, ctx)
}

fn js_call(_: &JsValue, args: &[JsValue], ctx: &mut JsContext) -> JsResult<JsValue> {
    let raw_name = args
        .get_or_undefined(0)
        .as_string()
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_default();
    let name = raw_name.trim().to_string();
    if name.is_empty() {
        return Err(structured_js_error(
            CodeModeError::new(
                ErrorCode::InvalidArguments,
                "call(tool_name, args?) requires a non-empty string tool name",
            ),
            ctx,
        ));
    }
    if name == TOOL_EXECUTE {
        return Err(structured_js_error(
            CodeModeError::for_tool(
                ErrorCode::RecursiveCall,
                TOOL_EXECUTE,
                "recursive call to 'tool_execute' is forbidden",
            ),
            ctx,
        ));
    }
    if name == TOOL_SEARCH {
        return Err(structured_js_error(
            CodeModeError::for_tool(
                ErrorCode::RecursiveCall,
                TOOL_SEARCH,
                "calling 'tool_search' via call() is forbidden; use search(...) instead",
            ),
            ctx,
        ));
    }
    if name == TOOL_AGENT_INVOKE {
        return Err(structured_js_error(
            CodeModeError::for_tool(
                ErrorCode::RecursiveCall,
                TOOL_AGENT_INVOKE,
                "calling 'agent.invoke' via call() is forbidden; use await agent.invoke(...) instead",
            ),
            ctx,
        ));
    }

    let arg_val = match args.get(1) {
        None => Value::Object(Default::default()),
        Some(v) if v.is_undefined() || v.is_null() => Value::Object(Default::default()),
        Some(v) => v.to_json(ctx)?.unwrap_or(Value::Null),
    };
    if !arg_val.is_object() {
        return Err(structured_js_error(
            CodeModeError::for_tool(
                ErrorCode::InvalidArguments,
                &name,
                "call(tool_name, args?) requires args to be a JSON object",
            ),
            ctx,
        ));
    }
    let arg_bytes = serde_json::to_vec(&arg_val).map_or(0, |b| b.len());

    let (client, rt, remaining, cancel) = with_sandbox(|sb| {
        let rem = remaining_budget(sb)?;
        if let Some(ref cs) = sb.call_state {
            if !cs.context.allowed_tools.contains(&name) {
                return Err(structured_js_error(
                    CodeModeError::for_tool(
                        ErrorCode::Forbidden,
                        &name,
                        format!("tool '{name}' is not in CallContext.allowed_tools"),
                    ),
                    ctx,
                ));
            }
        }
        if sb.calls >= sb.max_calls {
            return Err(record_fatal(CodeModeError::for_tool(
                ErrorCode::CallLimitExceeded,
                &name,
                format!("codemode max_calls limit ({}) exceeded", sb.max_calls),
            )));
        }
        charge_payload_bytes(sb, arg_bytes, "call() arguments")?;
        sb.calls += 1;
        Ok((sb.client.clone(), sb.rt.clone(), rem, sb.cancel.clone()))
    })?;

    let call_name = name.clone();
    let text = run_host_future(&rt, remaining, cancel, async move {
        client.call_tool(call_name, arg_val).await
    })
    .map_err(|e| structured_js_error(e, ctx))?;

    with_sandbox(|sb| charge_payload_bytes(sb, text.len(), "call() response"))?;
    match serde_json::from_str::<Value>(&text) {
        Ok(parsed) => JsValue::from_json(&parsed, ctx),
        Err(_) => Ok(JsValue::from(js_string!(text))),
    }
}

fn reject_or_fatal(err: CodeModeError, ctx: &mut JsContext) -> JsResult<JsValue> {
    if err.code.is_uncatchable() {
        return Err(record_fatal(err));
    }
    let js_err = structured_js_error(err, ctx);
    Ok(JsPromise::reject(js_err, ctx).into())
}

struct PreparedAgentCall {
    invoker: Arc<dyn AgentInvoker>,
    rt: TokioHandle,
    child_ctx: CallContext,
    child_run_id: String,
    child_timeout: Duration,
    child_reserved: Option<ScopeBudget>,
    parent_rem: Option<ScopeBudget>,
    cancel: CancellationToken,
}

fn js_agent_invoke(_: &JsValue, args: &[JsValue], ctx: &mut JsContext) -> JsResult<JsValue> {
    if args.len() != 1 {
        return reject_or_fatal(
            CodeModeError::for_tool(
                ErrorCode::InvalidArguments,
                TOOL_AGENT_INVOKE,
                "agent.invoke(spec) expects exactly one JSON object argument",
            ),
            ctx,
        );
    }
    let arg_val = args[0].to_json(ctx)?.unwrap_or(Value::Null);
    if !arg_val.is_object() {
        return reject_or_fatal(
            CodeModeError::for_tool(
                ErrorCode::InvalidArguments,
                TOOL_AGENT_INVOKE,
                "agent.invoke(spec) requires spec to be a JSON object",
            ),
            ctx,
        );
    }
    let arg_bytes = serde_json::to_vec(&arg_val).map_or(0, |b| b.len());
    let spec: AgentInvokeSpec = match serde_json::from_value(arg_val) {
        Ok(s) => s,
        Err(e) => {
            return reject_or_fatal(
                CodeModeError::for_tool(
                    ErrorCode::InvalidArguments,
                    TOOL_AGENT_INVOKE,
                    format!("invalid agent.invoke spec: {e}"),
                ),
                ctx,
            );
        }
    };

    let prep_res = with_sandbox(|sb| {
        let rem = remaining_budget(sb)?;
        if sb.calls >= sb.max_calls {
            return Err(record_fatal(CodeModeError::for_tool(
                ErrorCode::CallLimitExceeded,
                TOOL_AGENT_INVOKE,
                format!("codemode max_calls limit ({}) exceeded", sb.max_calls),
            )));
        }
        charge_payload_bytes(sb, arg_bytes, "agent.invoke() arguments")?;
        let Some(ref mut cs) = sb.call_state else {
            return Ok(Err(CallError::new(
                CallErrorCode::Forbidden,
                "agent.invoke is unavailable without an active CallContext",
            )));
        };
        let (child_ctx, parent_rem) =
            match cs.context.derive_child(&cs.run_id, &Callable::Agent(spec.clone())) {
                Ok(pair) => pair,
                Err(err) => return Ok(Err(err)),
            };
        let child_timeout = match effective_deadline_duration(
            child_ctx.timeout_s,
            child_ctx.budget.as_ref(),
            epoch_now_ms(),
        ) {
            Ok(d) => d.min(rem),
            Err(err) => return Ok(Err(err)),
        };
        sb.calls += 1;
        let child_reserved = child_ctx.budget;
        if parent_rem.is_some() {
            cs.context.budget = parent_rem;
        }
        let child_run_id = next_run_id(&child_ctx.trace_id);
        Ok(Ok(PreparedAgentCall {
            invoker: cs.invoker.clone(),
            rt: sb.rt.clone(),
            child_ctx,
            child_run_id,
            child_timeout,
            child_reserved,
            parent_rem,
            cancel: sb.cancel.clone(),
        }))
    })?;

    let prep = match prep_res {
        Ok(p) => p,
        Err(err) => return reject_or_fatal(CodeModeError::from(err), ctx),
    };

    let child_depth = prep.child_ctx.remaining_depth;
    let trace_meta = (
        prep.child_run_id.clone(),
        prep.child_ctx.parent_run_id.clone(),
        prep.child_ctx.trace_id.clone(),
        prep.child_ctx.origin_automation_id.clone(),
    );
    let call_cancel = prep.cancel.child_token();
    let _call_cancel_guard = CancelOnDrop(call_cancel.clone());
    let fut_cancel = call_cancel.clone();
    let invoker = prep.invoker;
    let child_ctx = prep.child_ctx;
    let child_run_id = prep.child_run_id;
    let child_timeout = prep.child_timeout;
    let started = Instant::now();

    let host_res = run_host_future(
        &prep.rt,
        child_timeout.saturating_add(RECV_GRACE),
        prep.cancel,
        async move {
            Ok(invoke_agent_bounded(
                &invoker,
                spec,
                child_ctx,
                child_run_id,
                child_timeout,
                &fut_cancel,
            )
            .await)
        },
    );

    let invoke_res = match host_res {
        Ok(inner) => inner,
        Err(cm_err) => {
            call_cancel.cancel();
            Err(AgentInvokeFailure {
                error: CallError::from(cm_err),
                observed_usage: None,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            })
        }
    };

    match invoke_res {
        Ok(res) => {
            let out_bytes = serde_json::to_vec(&res.output).map_or(0, |b| b.len());
            with_sandbox(|sb| {
                charge_payload_bytes(sb, out_bytes, "agent.invoke() response")?;
                if let Some(ref mut cs) = sb.call_state {
                    if let (Some(ref rem), Some(ref reserved)) =
                        (prep.parent_rem, prep.child_reserved)
                    {
                        let settled = settle_child_budget(rem, reserved, &res.usage)
                            .map_err(|e| record_fatal(CodeModeError::from(e)))?;
                        cs.context.budget = Some(settled);
                    }
                    cs.usage = cs
                        .usage
                        .checked_add_child_agent(&res.usage)
                        .map_err(|e| record_fatal(CodeModeError::from(e)))?;
                    cs.evidence_blobs.extend(res.evidence_blobs.iter().cloned());
                    cs.children.push(res.to_trace_entry(child_depth));
                }
                Ok(())
            })?;
            let js_val = JsValue::from_json(&res.output, ctx)?;
            Ok(JsPromise::resolve(js_val, ctx).into())
        }
        Err(fail) => {
            with_sandbox(|sb| {
                if let Some(ref mut cs) = sb.call_state {
                    let charged = match (
                        prep.parent_rem.as_ref(),
                        prep.child_reserved.as_ref(),
                        fail.observed_usage.as_ref(),
                    ) {
                        (Some(rem), Some(reserved), Some(obs)) => {
                            if let Ok(settled) = settle_child_budget(rem, reserved, obs) {
                                cs.context.budget = Some(settled);
                                *obs
                            } else {
                                BudgetUsage::from_reserved(reserved)
                            }
                        }
                        (Some(_), Some(reserved), None) => BudgetUsage::from_reserved(reserved),
                        _ => fail.observed_usage.unwrap_or_default(),
                    };
                    cs.children.push(CallTraceEntry {
                        run_id: trace_meta.0,
                        parent_run_id: trace_meta.1,
                        trace_id: trace_meta.2,
                        origin_automation_id: trace_meta.3,
                        kind: CallableKind::Agent,
                        remaining_depth: child_depth,
                        status: fail.error.code.to_status(),
                        duration_ms: fail.duration_ms,
                        error_code: Some(fail.error.code),
                        children: Vec::new(),
                    });
                    cs.usage = cs
                        .usage
                        .checked_add_child_agent(&charged)
                        .map_err(|e| record_fatal(CodeModeError::from(e)))?;
                }
                Ok(())
            })?;
            reject_or_fatal(CodeModeError::from(fail.error), ctx)
        }
    }
}

fn memory_limit_err(max_bytes: usize, op: &str, requested_bytes: u128) -> JsError {
    record_fatal(CodeModeError::new(
        ErrorCode::MemoryLimitExceeded,
        format!(
            "codemode memory limit ({max_bytes} bytes) exceeded by {op} \
             (requested ~{requested_bytes} bytes)"
        ),
    ))
}

fn prototype_of(ctx: &mut JsContext, ctor_name: &str) -> Result<Option<JsObject>, String> {
    let ctor = ctx
        .global_object()
        .get(js_string!(ctor_name), ctx)
        .map_err(|e| format!("{ctor_name} lookup failed: {e}"))?;
    let Some(ctor_obj) = ctor.as_object() else {
        return Ok(None);
    };
    let proto = ctor_obj
        .get(js_string!("prototype"), ctx)
        .map_err(|e| format!("{ctor_name}.prototype lookup failed: {e}"))?;
    Ok(proto.as_object())
}

fn install_allocation_guards(ctx: &mut JsContext, max_memory_bytes: usize) -> Result<(), String> {
    let max_bytes = max_memory_bytes;
    if let Some(str_proto) = prototype_of(ctx, "String")? {
        if let Some(orig) = str_proto
            .get(js_string!("repeat"), ctx)
            .map_err(|e| format!("String.prototype.repeat lookup failed: {e}"))?
            .as_object()
        {
            let wrapped = NativeFunction::from_copy_closure_with_captures(
                move |this, args, orig_fn: &JsObject, ctx| {
                    let s = this.to_string(ctx)?;
                    let count = args.get_or_undefined(0).to_number(ctx)?;
                    if count.is_finite() && count > 0.0 && !s.is_empty() {
                        let c = count.trunc() as u128;
                        let est = (s.len() as u128).saturating_mul(c).saturating_mul(2);
                        if est > max_bytes as u128 {
                            return Err(memory_limit_err(
                                max_bytes,
                                "String.prototype.repeat",
                                est,
                            ));
                        }
                    }
                    // Pass already-coerced primitives to avoid valueOf/toString TOCTOU.
                    orig_fn.call(&JsValue::from(s), &[JsValue::from(count)], ctx)
                },
                orig,
            )
            .to_js_function(ctx.realm());
            str_proto
                .set(js_string!("repeat"), wrapped, false, ctx)
                .map_err(|e| format!("wrapping String.prototype.repeat failed: {e}"))?;
        }
        for method in ["padStart", "padEnd"] {
            if let Some(orig) = str_proto
                .get(js_string!(method), ctx)
                .map_err(|e| format!("String.prototype.{method} lookup failed: {e}"))?
                .as_object()
            {
                let wrapped = NativeFunction::from_copy_closure_with_captures(
                    move |this, args, orig_fn: &JsObject, ctx| {
                        let s = this.to_string(ctx)?;
                        let target = args.get_or_undefined(0).to_number(ctx)?;
                        if target.is_finite() && target > 0.0 {
                            let est = (target.trunc() as u128).saturating_mul(2);
                            if est > max_bytes as u128 {
                                return Err(memory_limit_err(
                                    max_bytes,
                                    "String.prototype.pad*",
                                    est,
                                ));
                            }
                        } else if target.is_infinite() && target.is_sign_positive() {
                            return Err(memory_limit_err(
                                max_bytes,
                                "String.prototype.pad*",
                                u128::MAX,
                            ));
                        }
                        let fill = args.get_or_undefined(1).clone();
                        orig_fn.call(&JsValue::from(s), &[JsValue::from(target), fill], ctx)
                    },
                    orig,
                )
                .to_js_function(ctx.realm());
                str_proto
                    .set(js_string!(method), wrapped, false, ctx)
                    .map_err(|e| format!("wrapping String.prototype.{method} failed: {e}"))?;
            }
        }
    }

    if let Some(arr_proto) = prototype_of(ctx, "Array")? {
        for (method, is_join) in [("fill", false), ("join", true)] {
            if let Some(orig) = arr_proto
                .get(js_string!(method), ctx)
                .map_err(|e| format!("Array.prototype.{method} lookup failed: {e}"))?
                .as_object()
            {
                let wrapped = NativeFunction::from_copy_closure_with_captures(
                    move |this, args, orig_fn: &JsObject, ctx| {
                        let sep = if is_join {
                            match args.first() {
                                Some(v) if !v.is_undefined() => Some(v.to_string(ctx)?),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some(obj) = this.as_object() {
                            let len = obj.get(js_string!("length"), ctx)?.to_length(ctx)?;
                            let per_elem = if is_join {
                                let sep_len = sep.as_ref().map_or(1, JsString::len) as u128;
                                16u128.saturating_add(sep_len.saturating_mul(2))
                            } else {
                                16u128
                            };
                            let est = (len as u128).saturating_mul(per_elem);
                            if est > max_bytes as u128 {
                                return Err(memory_limit_err(
                                    max_bytes,
                                    "Array.prototype bulk operation",
                                    est,
                                ));
                            }
                        }
                        if let Some(sep_str) = sep {
                            orig_fn.call(this, &[JsValue::from(sep_str)], ctx)
                        } else {
                            orig_fn.call(this, args, ctx)
                        }
                    },
                    orig,
                )
                .to_js_function(ctx.realm());
                arr_proto
                    .set(js_string!(method), wrapped, false, ctx)
                    .map_err(|e| format!("wrapping Array.prototype.{method} failed: {e}"))?;
            }
        }
    }
    Ok(())
}

struct JsContextOptions<'a> {
    loop_limit: u64,
    with_host_bindings: bool,
    with_agent_binding: bool,
    input: Option<&'a Value>,
    job_executor: Option<Rc<BoundedJobExecutor>>,
}

fn build_js_context(
    cfg: &CodeModeConfig,
    opts: JsContextOptions<'_>,
) -> Result<JsContext, CodeModeError> {
    let hooks = Rc::new(SandboxHooks {
        max_buffer_bytes: cfg.max_memory_bytes as u64,
    });
    let builder = ContextBuilder::default()
        .host_hooks(hooks)
        .clock(Rc::new(FixedClock::from_millis(0)))
        .module_loader(Rc::new(IdleModuleLoader))
        .can_block(false);
    let builder = match opts.job_executor {
        Some(exec) => builder.job_executor(exec),
        None => builder.job_executor(Rc::new(IdleJobExecutor)),
    };
    let mut ctx = builder.build().map_err(|e| {
        CodeModeError::new(
            ErrorCode::InternalError,
            format!("failed to initialize JS sandbox: {e}"),
        )
    })?;

    let limits = ctx.runtime_limits_mut();
    limits.set_loop_iteration_limit(opts.loop_limit);
    limits.set_recursion_limit(cfg.max_recursion_depth);
    limits.set_stack_size_limit(cfg.max_stack_size);
    limits.set_backtrace_limit(SANDBOX_BACKTRACE_LIMIT);

    let math_val = ctx
        .global_object()
        .get(js_string!("Math"), &mut ctx)
        .map_err(|e| {
            CodeModeError::new(
                ErrorCode::InternalError,
                format!("Math global lookup failed: {e}"),
            )
        })?;
    if let Some(math_obj) = math_val.as_object() {
        let random_fn = NativeFunction::from_fn_ptr(js_disabled_random).to_js_function(ctx.realm());
        math_obj
            .set(js_string!("random"), random_fn, false, &mut ctx)
            .map_err(|e| {
                CodeModeError::new(
                    ErrorCode::InternalError,
                    format!("disabling Math.random failed: {e}"),
                )
            })?;
    }

    install_allocation_guards(&mut ctx, cfg.max_memory_bytes)
        .map_err(|e| CodeModeError::new(ErrorCode::InternalError, e))?;

    if opts.with_host_bindings {
        let search_fn = NativeFunction::from_fn_ptr(js_search).to_js_function(ctx.realm());
        let call_fn = NativeFunction::from_fn_ptr(js_call).to_js_function(ctx.realm());
        let attrs = Attribute::READONLY | Attribute::NON_ENUMERABLE | Attribute::PERMANENT;
        ctx.register_global_property(js_string!("search"), search_fn, attrs)
            .map_err(|e| {
                CodeModeError::new(
                    ErrorCode::InternalError,
                    format!("register search failed: {e}"),
                )
            })?;
        ctx.register_global_property(js_string!("call"), call_fn, attrs)
            .map_err(|e| {
                CodeModeError::new(
                    ErrorCode::InternalError,
                    format!("register call failed: {e}"),
                )
            })?;
        if opts.with_agent_binding {
            let invoke_fn =
                NativeFunction::from_fn_ptr(js_agent_invoke).to_js_function(ctx.realm());
            let agent_obj = ObjectInitializer::new(&mut ctx)
                .property(
                    js_string!("invoke"),
                    invoke_fn,
                    Attribute::READONLY | Attribute::PERMANENT,
                )
                .build();
            agent_obj
                .set_integrity_level(IntegrityLevel::Frozen, &mut ctx)
                .map_err(|e| {
                    CodeModeError::new(
                        ErrorCode::InternalError,
                        format!("freeze agent binding failed: {e}"),
                    )
                })?;
            ctx.register_global_property(js_string!("agent"), agent_obj, attrs)
                .map_err(|e| {
                    CodeModeError::new(
                        ErrorCode::InternalError,
                        format!("register agent failed: {e}"),
                    )
                })?;
        }
        if let Some(input_val) = opts.input {
            let input_js =
                JsValue::from_json(input_val, &mut ctx).map_err(|e| classify_js_error(&e, &mut ctx))?;
            ctx.register_global_property(js_string!("input"), input_js, attrs)
                .map_err(|e| {
                    CodeModeError::new(
                        ErrorCode::InternalError,
                        format!("register input failed: {e}"),
                    )
                })?;
        }
    }

    Ok(ctx)
}

fn classify_js_error(err: &JsError, ctx: &mut JsContext) -> CodeModeError {
    if let Some(fatal) = ACTIVE_FATAL.with(|c| c.borrow().clone()) {
        return fatal;
    }
    if let Some(native) = err.as_native() {
        let msg = native.to_string();
        if native.is_runtime_limit() {
            let lc = msg.to_ascii_lowercase();
            let code = if lc.contains("loop iteration") {
                ErrorCode::LoopLimitExceeded
            } else if lc.contains("recurs") {
                ErrorCode::RecursionLimitExceeded
            } else if lc.contains("stack") {
                ErrorCode::StackLimitExceeded
            } else if lc.contains("memory") {
                ErrorCode::MemoryLimitExceeded
            } else if lc.contains("timed out") {
                ErrorCode::Timeout
            } else if lc.contains("cancelled") {
                ErrorCode::Cancelled
            } else {
                ErrorCode::ScriptError
            };
            return CodeModeError::new(code, msg);
        }
        if msg.contains("exceeds the maximum buffer size") {
            return CodeModeError::new(ErrorCode::MemoryLimitExceeded, msg);
        }
        return CodeModeError::new(ErrorCode::ScriptError, msg);
    }
    if let Some(opaque) = err.as_opaque() {
        if let Some(obj) = opaque.as_object() {
            let code = obj
                .get(js_string!("code"), ctx)
                .ok()
                .and_then(|v| v.as_string().map(|s| s.to_std_string_escaped()))
                .and_then(|s| ErrorCode::parse(&s));
            let tool = obj
                .get(js_string!("tool"), ctx)
                .ok()
                .and_then(|v| v.as_string().map(|s| s.to_std_string_escaped()));
            let message = obj
                .get(js_string!("message"), ctx)
                .ok()
                .and_then(|v| v.as_string().map(|s| s.to_std_string_escaped()))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    opaque
                        .to_string(ctx)
                        .ok()
                        .map(|s| s.to_std_string_escaped())
                })
                .unwrap_or_else(|| err.to_string());
            if let Some(code) = code.filter(|c| !c.is_uncatchable()) {
                return match tool {
                    Some(t) => CodeModeError::for_tool(code, t, message),
                    None => CodeModeError::new(code, message),
                };
            }
            if message.contains("exceeds the maximum buffer size") {
                return CodeModeError::new(ErrorCode::MemoryLimitExceeded, message);
            }
            return CodeModeError::new(ErrorCode::ScriptError, message);
        }
        if let Ok(s) = opaque.to_string(ctx) {
            return CodeModeError::new(ErrorCode::ScriptError, s.to_std_string_escaped());
        }
    }
    CodeModeError::new(ErrorCode::ScriptError, err.to_string())
}

fn parse_script_allowing_return(ctx: &mut JsContext, code: &str) -> Result<Script, CodeModeError> {
    match Script::parse(Source::from_bytes(code), None, ctx) {
        Ok(script) => Ok(script),
        Err(first_err) => {
            let msg = first_err.to_string();
            let mut last_err = first_err;
            if msg.contains("return") {
                let wrapped = format!("(function() {{\n{code}\n}})()");
                match Script::parse(Source::from_bytes(wrapped.as_bytes()), None, ctx) {
                    Ok(script) => return Ok(script),
                    Err(e) => last_err = e,
                }
            }
            if code.contains("await") {
                let async_expr = format!("(async function() {{\nreturn (\n{code}\n);\n}})()");
                if let Ok(script) =
                    Script::parse(Source::from_bytes(async_expr.as_bytes()), None, ctx)
                {
                    return Ok(script);
                }
                let async_body = format!("(async function() {{\n{code}\n}})()");
                match Script::parse(Source::from_bytes(async_body.as_bytes()), None, ctx) {
                    Ok(script) => return Ok(script),
                    Err(e) => last_err = e,
                }
            }
            Err(classify_js_error(&last_err, ctx))
        }
    }
}

fn eval_script(ctx: &mut JsContext, code: &str) -> Result<Value, CodeModeError> {
    let script = parse_script_allowing_return(ctx, code)?;
    let mut val = script
        .evaluate(ctx)
        .map_err(|e| classify_js_error(&e, ctx))?;
    if let Some(fatal) = ACTIVE_FATAL.with(|c| c.borrow().clone()) {
        return Err(fatal);
    }
    ctx.run_jobs().map_err(|e| classify_js_error(&e, ctx))?;
    if let Some(fatal) = ACTIVE_FATAL.with(|c| c.borrow().clone()) {
        return Err(fatal);
    }
    if let Some(promise) = val.as_object().and_then(|o| JsPromise::from_object(o).ok()) {
        match promise.state() {
            PromiseState::Fulfilled(resolved) => val = resolved,
            PromiseState::Rejected(reason) => {
                return Err(classify_js_error(&JsError::from_opaque(reason), ctx));
            }
            PromiseState::Pending => {
                return Err(CodeModeError::new(
                    ErrorCode::ScriptError,
                    "JS script returned an unsettled Promise",
                ));
            }
        }
    }
    if val.is_undefined() {
        return Ok(Value::Null);
    }
    let out = match val.to_json(ctx) {
        Ok(Some(v)) => v,
        Ok(None) => Value::Null,
        Err(e) => {
            let inner = classify_js_error(&e, ctx);
            return Err(CodeModeError::new(
                inner.code,
                format!(
                    "JS return value is not JSON-serializable: {}",
                    inner.message
                ),
            ));
        }
    };
    if let Some(fatal) = ACTIVE_FATAL.with(|c| c.borrow().clone()) {
        return Err(fatal);
    }
    Ok(out)
}

/// Evaluates a read-only JS boolean predicate expression over `candidates` in a fresh sandbox
/// context with **zero** host bindings.
pub fn evaluate_predicate_sync(
    candidates: Vec<ToolDescriptor>,
    predicate: &str,
    cfg: &CodeModeConfig,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<Vec<ToolDescriptor>, CodeModeError> {
    if predicate.trim().is_empty() {
        return Err(CodeModeError::new(
            ErrorCode::InvalidArguments,
            "predicate must be non-empty when provided",
        ));
    }
    if predicate.len() > cfg.max_code_bytes {
        return Err(CodeModeError::new(
            ErrorCode::CodeTooLarge,
            format!(
                "tool_search 'predicate' exceeds max_code_bytes ({} > {})",
                predicate.len(),
                cfg.max_code_bytes
            ),
        ));
    }
    let loop_limit = cfg.max_loop_iterations.min(PREDICATE_MAX_LOOP_ITERATIONS);
    let mut ctx = build_js_context(
        cfg,
        JsContextOptions {
            loop_limit,
            with_host_bindings: false,
            with_agent_binding: false,
            input: None,
            job_executor: None,
        },
    )?;
    let src = format!("(function(tool) {{ \"use strict\"; return (\n{predicate}\n); }})");
    let script = Script::parse(Source::from_bytes(src.as_bytes()), None, &mut ctx)
        .map_err(|e| classify_js_error(&e, &mut ctx))?;
    let pred_val = script
        .evaluate(&mut ctx)
        .map_err(|e| classify_js_error(&e, &mut ctx))?;
    let Some(pred_fn) = pred_val.as_callable() else {
        return Err(CodeModeError::new(
            ErrorCode::InvalidArguments,
            "predicate did not compile to a callable expression",
        ));
    };

    let mut kept = Vec::new();
    for tool in candidates {
        if cancel.is_cancelled() {
            return Err(CodeModeError::new(
                ErrorCode::Cancelled,
                "tool_search cancelled",
            ));
        }
        if Instant::now() >= deadline {
            return Err(CodeModeError::new(
                ErrorCode::Timeout,
                "tool_search predicate timed out",
            ));
        }
        let tool_json = serde_json::to_value(&tool)
            .map_err(|e| CodeModeError::new(ErrorCode::InternalError, e.to_string()))?;
        let tool_js = JsValue::from_json(&tool_json, &mut ctx)
            .map_err(|e| classify_js_error(&e, &mut ctx))?;
        let res = pred_fn
            .call(&JsValue::undefined(), &[tool_js], &mut ctx)
            .map_err(|e| classify_js_error(&e, &mut ctx))?;
        if res.to_boolean() {
            kept.push(tool);
        }
    }
    Ok(kept)
}

/// Runs `tool_search` against `client`, isolating any JS `predicate` on a bounded worker thread.
pub async fn run_tool_search(
    args: &ToolSearchArgs,
    cfg: &CodeModeConfig,
    client: Arc<dyn HostToolClient>,
    cancel: CancellationToken,
) -> Result<ToolSearchResult, CodeModeError> {
    cfg.validate()
        .map_err(|e| CodeModeError::new(ErrorCode::InvalidArguments, e))?;
    let _ = args.effective_limit()?;
    let timeout = Duration::from_millis(cfg.timeout_ms);
    let catalog = tokio::select! {
        _ = cancel.cancelled() => {
            return Err(CodeModeError::new(ErrorCode::Cancelled, "tool_search cancelled"));
        }
        r = tokio::time::timeout(timeout, client.list_tools()) => match r {
            Ok(inner) => inner?,
            Err(_) => return Err(CodeModeError::new(ErrorCode::Timeout, "tool_search timed out")),
        }
    };

    let (total_available, candidates) = filter_tools_structured(&catalog, args)?;
    let Some(ref predicate) = args.predicate else {
        return paginate_tools(total_available, candidates, args);
    };

    let pred_timeout = Duration::from_millis(cfg.timeout_ms.min(PREDICATE_MAX_TIMEOUT_MS));
    let deadline = Instant::now() + pred_timeout;
    let run_cancel = cancel.child_token();
    let _cancel_guard = CancelOnDrop(run_cancel.clone());
    let cancel_thread = run_cancel.clone();
    let pred_owned = predicate.clone();
    let cfg_owned = cfg.clone();

    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("impromptu-codemode-pred".to_string())
        .stack_size(SANDBOX_THREAD_STACK_BYTES)
        .spawn(move || {
            let _clear = ClearThreadState;
            let res = catch_unwind(AssertUnwindSafe(|| {
                evaluate_predicate_sync(
                    candidates,
                    &pred_owned,
                    &cfg_owned,
                    deadline,
                    &cancel_thread,
                )
            }))
            .unwrap_or_else(|_| {
                Err(CodeModeError::new(
                    ErrorCode::InternalError,
                    "predicate sandbox panicked",
                ))
            });
            let _ = tx.send(res);
        })
        .map_err(|e| {
            CodeModeError::new(
                ErrorCode::InternalError,
                format!("failed to spawn predicate sandbox thread: {e}"),
            )
        })?;

    let filtered = tokio::select! {
        _ = run_cancel.cancelled() => {
            return Err(CodeModeError::new(ErrorCode::Cancelled, "tool_search cancelled"));
        }
        _ = tokio::time::sleep(pred_timeout) => {
            run_cancel.cancel();
            return Err(CodeModeError::new(ErrorCode::Timeout, "tool_search predicate timed out"));
        }
        res = rx => res.map_err(|_| {
            CodeModeError::new(ErrorCode::InternalError, "predicate sandbox exited unexpectedly")
        })??,
    };
    paginate_tools(total_available, filtered, args)
}

pub(crate) struct ProgramSandboxRequest {
    pub code: String,
    pub input: Option<Value>,
    pub cfg: CodeModeConfig,
    pub timeout: Duration,
    pub max_calls: u32,
    pub client: Arc<dyn HostToolClient>,
    pub invoker: Arc<dyn AgentInvoker>,
    pub run_id: String,
    pub context: CallContext,
    pub cancel: CancellationToken,
}

pub(crate) struct ProgramSandboxOutcome {
    pub outcome: ExecutionOutcome,
    pub children: Vec<CallTraceEntry>,
    pub usage: BudgetUsage,
    pub remaining_budget: Option<ScopeBudget>,
    pub evidence_blobs: Vec<String>,
}

struct ExecuteRequest {
    code: String,
    input: Option<Value>,
    cfg: CodeModeConfig,
    timeout: Duration,
    max_calls: u32,
    client: Arc<dyn HostToolClient>,
    call_state: Option<SandboxCallState>,
    cancel: CancellationToken,
}

async fn run_execute_inner(req: ExecuteRequest) -> Result<ProgramSandboxOutcome, CodeModeError> {
    req.cfg
        .validate()
        .map_err(|e| CodeModeError::new(ErrorCode::InvalidArguments, e))?;
    if req.code.trim().is_empty() {
        return Err(CodeModeError::new(
            ErrorCode::InvalidArguments,
            "tool_execute 'code' must be non-empty",
        ));
    }
    if req.code.len() > req.cfg.max_code_bytes {
        return Err(CodeModeError::new(
            ErrorCode::CodeTooLarge,
            format!(
                "tool_execute 'code' exceeds max_code_bytes ({} > {})",
                req.code.len(),
                req.cfg.max_code_bytes
            ),
        ));
    }
    let input_bytes = match req.input.as_ref() {
        Some(v) => serde_json::to_vec(v).map_or(0, |b| b.len()),
        None => 0,
    };
    if input_bytes > req.cfg.max_memory_bytes {
        return Err(CodeModeError::new(
            ErrorCode::MemoryLimitExceeded,
            format!(
                "codemode memory limit ({} bytes) exceeded by program input ({input_bytes} bytes)",
                req.cfg.max_memory_bytes
            ),
        ));
    }

    let timeout = req.timeout;
    let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    let deadline = Instant::now() + timeout;
    let code = req.code;
    let input = req.input;
    let cfg_owned = req.cfg;
    let max_calls = req.max_calls;
    let client = req.client;
    let call_state = req.call_state;
    let with_agent_binding = call_state.is_some();
    let rt = TokioHandle::current();
    let run_cancel = req.cancel.child_token();
    let _cancel_guard = CancelOnDrop(run_cancel.clone());
    let cancel_thread = run_cancel.clone();

    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("impromptu-codemode".to_string())
        .stack_size(SANDBOX_THREAD_STACK_BYTES)
        .spawn(move || {
            let _clear = ClearThreadState;
            let job_cancel = cancel_thread.clone();
            ACTIVE_SANDBOX.with(|cell| {
                *cell.borrow_mut() = Some(ThreadSandbox {
                    client,
                    rt,
                    cfg: cfg_owned.clone(),
                    max_calls,
                    calls: 0,
                    searches: 0,
                    payload_bytes: input_bytes,
                    deadline,
                    cancel: cancel_thread,
                    call_state,
                });
            });
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let job_executor = Rc::new(BoundedJobExecutor::new(
                    cfg_owned.max_loop_iterations,
                    deadline,
                    job_cancel,
                ));
                let mut ctx = build_js_context(
                    &cfg_owned,
                    JsContextOptions {
                        loop_limit: cfg_owned.max_loop_iterations,
                        with_host_bindings: true,
                        with_agent_binding,
                        input: input.as_ref(),
                        job_executor: Some(job_executor),
                    },
                )?;
                let result = eval_script(&mut ctx, &code)?;
                let (calls, searches, children, usage, remaining_budget, evidence_blobs) =
                    ACTIVE_SANDBOX.with(|cell| {
                        let mut guard = cell.borrow_mut();
                        let Some(sb) = guard.as_mut() else {
                            return (0, 0, Vec::new(), BudgetUsage::default(), None, Vec::new());
                        };
                        match sb.call_state.take() {
                            Some(cs) => (
                                sb.calls,
                                sb.searches,
                                cs.children,
                                cs.usage,
                                cs.context.budget,
                                cs.evidence_blobs,
                            ),
                            None => (
                                sb.calls,
                                sb.searches,
                                Vec::new(),
                                BudgetUsage::default(),
                                None,
                                Vec::new(),
                            ),
                        }
                    });
                Ok(ProgramSandboxOutcome {
                    outcome: ExecutionOutcome {
                        result,
                        calls,
                        searches,
                    },
                    children,
                    usage,
                    remaining_budget,
                    evidence_blobs,
                })
            }))
            .unwrap_or_else(|_| {
                Err(CodeModeError::new(
                    ErrorCode::InternalError,
                    "codemode sandbox panicked",
                ))
            });
            let _ = tx.send(outcome);
        })
        .map_err(|e| {
            CodeModeError::new(
                ErrorCode::InternalError,
                format!("failed to spawn codemode sandbox thread: {e}"),
            )
        })?;

    tokio::select! {
        biased;
        _ = run_cancel.cancelled() => {
            Err(CodeModeError::new(ErrorCode::Cancelled, "codemode execution cancelled"))
        }
        _ = tokio::time::sleep(timeout) => {
            run_cancel.cancel();
            Err(CodeModeError::new(
                ErrorCode::Timeout,
                format!("codemode execution timed out after {timeout_ms} ms"),
            ))
        }
        res = rx => res.map_err(|_| {
            CodeModeError::new(ErrorCode::InternalError, "codemode sandbox exited unexpectedly")
        })?,
    }
}

pub(crate) async fn run_program_sandbox(
    req: ProgramSandboxRequest,
) -> Result<ProgramSandboxOutcome, CodeModeError> {
    run_execute_inner(ExecuteRequest {
        code: req.code,
        input: req.input,
        cfg: req.cfg,
        timeout: req.timeout,
        max_calls: req.max_calls,
        client: req.client,
        call_state: Some(SandboxCallState {
            invoker: req.invoker,
            run_id: req.run_id,
            context: req.context,
            children: Vec::new(),
            usage: BudgetUsage::default(),
            evidence_blobs: Vec::new(),
        }),
        cancel: req.cancel,
    })
    .await
}

/// Executes a bounded JavaScript snippet on a dedicated OS thread with strict `RuntimeLimits`,
/// memory guards, wall-clock timeout, cancellation, and `search`/`call` bindings only.
pub async fn run_tool_execute(
    args: &ToolExecuteArgs,
    cfg: &CodeModeConfig,
    client: Arc<dyn HostToolClient>,
    cancel: CancellationToken,
) -> Result<ExecutionOutcome, CodeModeError> {
    cfg.validate()
        .map_err(|e| CodeModeError::new(ErrorCode::InvalidArguments, e))?;
    let timeout_ms = cfg.effective_timeout_ms(args.timeout_ms)?;
    let max_calls = cfg.effective_max_calls(args.max_calls)?;
    let _ = cfg.effective_max_output_bytes(args.max_output_bytes)?;
    let out = run_execute_inner(ExecuteRequest {
        code: args.code.clone(),
        input: None,
        cfg: cfg.clone(),
        timeout: Duration::from_millis(timeout_ms),
        max_calls,
        client,
        call_state: None,
        cancel,
    })
    .await?;
    Ok(out.outcome)
}

/// Executes `tool_execute` with a host-authoritative [`CallContext`] and [`AgentInvoker`],
/// enabling bounded `await agent.invoke(...)` and enforcing `CallContext.allowed_tools` while
/// still keeping `CodeModeConfig.timeout_ms` as an upper bound.
pub async fn run_tool_execute_with_callable(
    args: &ToolExecuteArgs,
    cfg: &CodeModeConfig,
    client: Arc<dyn HostToolClient>,
    invoker: Arc<dyn AgentInvoker>,
    envelope: crate::callable::TrustedCallEnvelope,
    cancel: CancellationToken,
) -> Result<ExecutionOutcome, CodeModeError> {
    cfg.validate()
        .map_err(|e| CodeModeError::new(ErrorCode::InvalidArguments, e))?;
    envelope.validate().map_err(CodeModeError::from)?;
    let timeout_ms = cfg.effective_timeout_ms(args.timeout_ms)?;
    let ctx_timeout = effective_deadline_duration(
        envelope.context.timeout_s,
        envelope.context.budget.as_ref(),
        epoch_now_ms(),
    )
    .map_err(CodeModeError::from)?;
    let max_calls = cfg.effective_max_calls(args.max_calls)?;
    let _ = cfg.effective_max_output_bytes(args.max_output_bytes)?;
    let out = run_program_sandbox(ProgramSandboxRequest {
        code: args.code.clone(),
        input: None,
        cfg: cfg.clone(),
        timeout: Duration::from_millis(timeout_ms).min(ctx_timeout),
        max_calls,
        client,
        invoker,
        run_id: envelope.run_id,
        context: envelope.context,
        cancel,
    })
    .await?;
    Ok(out.outcome)
}

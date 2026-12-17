//! Bounded pure-Rust `boa_engine` JavaScript sandbox for `tool_execute` and `tool_search`
//! predicates.
//!
//! Exposes zero ambient filesystem, network, process, timer, or console globals. In
//! `tool_execute`, only `search(filter?)` and `call(tool_name, args?)` are registered; in
//! `tool_search` predicates, zero host bindings are registered.

use crate::bridge::HostToolClient;
use crate::contract::{
    CodeModeConfig, CodeModeError, ErrorCode, ExecutionOutcome, ToolDescriptor, ToolExecuteArgs,
    ToolSearchArgs, ToolSearchResult, PREDICATE_MAX_LOOP_ITERATIONS, PREDICATE_MAX_TIMEOUT_MS,
    TOOL_EXECUTE, TOOL_SEARCH,
};
use crate::search::{filter_tools_structured, paginate_tools};
use boa_engine::context::time::FixedClock;
use boa_engine::context::{ContextBuilder, HostHooks};
use boa_engine::module::IdleModuleLoader;
use boa_engine::object::JsObject;
use boa_engine::property::Attribute;
use boa_engine::realm::Realm;
use boa_engine::{
    js_string, Context as JsContext, JsArgs, JsError, JsNativeError, JsResult, JsString, JsValue,
    NativeFunction, Script, Source,
};
use serde_json::Value;
use std::cell::RefCell;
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
    rt.spawn(async move {
        let res = tokio::select! {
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
        Err(_) => Err(CodeModeError::new(
            ErrorCode::Timeout,
            "codemode execution timed out",
        )),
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
    let (client, rt, remaining, cfg, deadline, cancel) = with_sandbox(|sb| {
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
        Ok((
            sb.client.clone(),
            sb.rt.clone(),
            rem,
            sb.cfg.clone(),
            sb.deadline,
            sb.cancel.clone(),
        ))
    })?;

    let catalog = run_host_future(&rt, remaining, cancel.clone(), async move {
        client.list_tools().await
    })
    .map_err(|e| structured_js_error(e, ctx))?;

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

fn build_js_context(
    cfg: &CodeModeConfig,
    loop_limit: u64,
    with_host_bindings: bool,
) -> Result<JsContext, CodeModeError> {
    let hooks = Rc::new(SandboxHooks {
        max_buffer_bytes: cfg.max_memory_bytes as u64,
    });
    let mut ctx = ContextBuilder::default()
        .host_hooks(hooks)
        .clock(Rc::new(FixedClock::from_millis(0)))
        .module_loader(Rc::new(IdleModuleLoader))
        .can_block(false)
        .build()
        .map_err(|e| {
            CodeModeError::new(
                ErrorCode::InternalError,
                format!("failed to initialize JS sandbox: {e}"),
            )
        })?;

    let limits = ctx.runtime_limits_mut();
    limits.set_loop_iteration_limit(loop_limit);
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

    if with_host_bindings {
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
            if msg.contains("return") {
                let wrapped = format!("(function() {{\n{code}\n}})()");
                Script::parse(Source::from_bytes(wrapped.as_bytes()), None, ctx)
                    .map_err(|e| classify_js_error(&e, ctx))
            } else {
                Err(classify_js_error(&first_err, ctx))
            }
        }
    }
}

fn eval_script(ctx: &mut JsContext, code: &str) -> Result<Value, CodeModeError> {
    let script = parse_script_allowing_return(ctx, code)?;
    let val = script
        .evaluate(ctx)
        .map_err(|e| classify_js_error(&e, ctx))?;
    if let Some(fatal) = ACTIVE_FATAL.with(|c| c.borrow().clone()) {
        return Err(fatal);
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
    let mut ctx = build_js_context(cfg, loop_limit, false)?;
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
    if args.code.trim().is_empty() {
        return Err(CodeModeError::new(
            ErrorCode::InvalidArguments,
            "tool_execute 'code' must be non-empty",
        ));
    }
    if args.code.len() > cfg.max_code_bytes {
        return Err(CodeModeError::new(
            ErrorCode::CodeTooLarge,
            format!(
                "tool_execute 'code' exceeds max_code_bytes ({} > {})",
                args.code.len(),
                cfg.max_code_bytes
            ),
        ));
    }
    let timeout_ms = cfg.effective_timeout_ms(args.timeout_ms)?;
    let max_calls = cfg.effective_max_calls(args.max_calls)?;
    let _ = cfg.effective_max_output_bytes(args.max_output_bytes)?;

    let timeout = Duration::from_millis(timeout_ms);
    let deadline = Instant::now() + timeout;
    let code = args.code.clone();
    let cfg_owned = cfg.clone();
    let rt = TokioHandle::current();
    let run_cancel = cancel.child_token();
    let _cancel_guard = CancelOnDrop(run_cancel.clone());
    let cancel_thread = run_cancel.clone();

    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("impromptu-codemode".to_string())
        .stack_size(SANDBOX_THREAD_STACK_BYTES)
        .spawn(move || {
            let _clear = ClearThreadState;
            ACTIVE_SANDBOX.with(|cell| {
                *cell.borrow_mut() = Some(ThreadSandbox {
                    client,
                    rt,
                    cfg: cfg_owned.clone(),
                    max_calls,
                    calls: 0,
                    searches: 0,
                    payload_bytes: 0,
                    deadline,
                    cancel: cancel_thread,
                });
            });
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let mut ctx = build_js_context(&cfg_owned, cfg_owned.max_loop_iterations, true)?;
                let result = eval_script(&mut ctx, &code)?;
                let (calls, searches) = ACTIVE_SANDBOX.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .map_or((0, 0), |sb| (sb.calls, sb.searches))
                });
                Ok(ExecutionOutcome {
                    result,
                    calls,
                    searches,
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

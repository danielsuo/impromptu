//! Local turn execution (`imp run`), event emission (`imp emit`), and `--stdio` `event/emit` RPC loop.

use crate::cli::{EngineCommand, OutputFormat};
use crate::event_router::{load_net_config, serve_via_net_plugin};
use crate::{repl, EngineRunOpts};
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Func, Output};
use impromptu_core::plugin::{EmitMsg, METHOD_AGENT_PING, METHOD_EVENT_EMIT};
use impromptu_core::rpc::{validate_json_schema, RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use tokio::io::BufReader;
use tokio::sync::Notify;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunOutcome {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default)]
    pub tokens_thought: u64,
    #[serde(default)]
    pub tokens_cached: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub turns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tape_path: Option<String>,
}

fn build_return_output_tool(
    schema: Value,
    sink: EventQueue,
) -> (Func, Arc<Mutex<Option<Value>>>, bool) {
    let ty = schema["type"].as_str().unwrap_or("");
    let plain_str = ty.eq_ignore_ascii_case("string")
        && schema.as_object().is_some_and(|m| {
            m.keys().all(|k| matches!(k.as_str(), "type" | "title" | "description"))
        });
    let is_obj = ty.eq_ignore_ascii_case("OBJECT");
    let params = if is_obj {
        schema.clone()
    } else {
        json!({"type": "object", "properties": {"value": schema}, "required": ["value"]})
    };
    let slot = Arc::new(Mutex::new(None));
    let slot2 = slot.clone();
    let spec = json!({
        "name": "return_output",
        "description": "Return the final structured output and complete this run.",
        "parameters": params
    });
    let tool = Func::tool(spec, move |inp| {
        let (slot, schema, sink, args) =
            (slot2.clone(), schema.clone(), sink.clone(), inp.event.payload);
        async move {
            let raw = match args {
                _ if is_obj => args,
                Value::Object(mut obj) => obj
                    .remove("value")
                    .or_else(|| plain_str.then_some(Value::Object(obj)))
                    .ok_or("Invalid arguments for 'return_output': missing 'value'")?,
                other => other,
            };
            validate_json_schema(&schema, &raw)
                .map_err(|e| format!("Invalid arguments for 'return_output': {e}"))?;
            *lock_or_recover(&slot) = Some(raw);
            sink.push(Event::new("shutdown", Value::Null).with_priority(100));
            Ok(Output::text("output accepted"))
        }
    });
    (tool, slot, plain_str)
}

fn emit_run_outcome(fmt: OutputFormat, outcome: &RunOutcome) -> Result<(), String> {
    match fmt {
        OutputFormat::Text => {
            if let Some(out) = &outcome.output {
                let s = match out {
                    Value::String(s) => s.clone(),
                    other => serde_json::to_string(other).unwrap_or_default(),
                };
                if !s.is_empty() {
                    println!("{s}");
                }
            }
        }
        OutputFormat::Json => {
            println!("{}", serde_json::to_string(outcome).map_err(|e| e.to_string())?);
        }
        OutputFormat::Jsonl => {
            let mut v = serde_json::to_value(outcome).map_err(|e| e.to_string())?;
            if let Some(obj) = v.as_object_mut() {
                obj.insert("event".into(), json!("run.done"));
            }
            println!("{}", serde_json::to_string(&v).map_err(|e| e.to_string())?);
        }
    }
    Ok(())
}

pub struct RunOpts<'a> {
    pub bin_name: &'a str,
    pub prompt: Option<String>,
    pub keep_alive: bool,
    pub idle_timeout_ms: Option<u64>,
    pub output_schema: Option<Value>,
    pub fmt: OutputFormat,
}

pub struct EmitOpts {
    pub kind: Option<String>,
    pub payload: Option<String>,
    pub target: Option<String>,
    pub targets: Vec<String>,
    pub priority: i32,
    pub delay_ms: Option<u64>,
    pub stdio: bool,
    pub fmt: OutputFormat,
}

fn install_keep_alive_sources(ctx: &mut Context, idle_timeout_ms: Option<u64>) {
    ctx.source(|sink, stop| async move {
        tokio::select! {
            _ = stop.cancelled() => {}
            _ = crate::runtime::wait_shutdown_signal() => {
                sink.push(Event::new("shutdown", json!({"reason": "signal"})).with_priority(100));
            }
        }
    });
    let Some(ms) = idle_timeout_ms else {
        return;
    };
    let idle_dur = Duration::from_millis(ms);
    let (last, in_turn, idle_notify) = (
        Arc::new(Mutex::new(Instant::now())),
        Arc::new(AtomicBool::new(false)),
        Arc::new(Notify::new()),
    );
    let (l2, t2, n2) = (last.clone(), in_turn.clone(), idle_notify.clone());
    ctx.on("imp.run.idle", ["*"], move |inp, _| {
        *lock_or_recover(&l2) = Instant::now();
        match inp.event.kind.as_str() {
            "turn.start" => t2.store(true, Ordering::Release),
            "turn.done" | "turn.error" => t2.store(false, Ordering::Release),
            _ => {}
        }
        n2.notify_one();
        async { Ok(Output::default()) }
    });
    ctx.source(move |sink, stop| {
        let (last, in_turn, idle_notify) = (last.clone(), in_turn.clone(), idle_notify.clone());
        async move {
            loop {
                let wait_until = *lock_or_recover(&last) + idle_dur;
                if !in_turn.load(Ordering::Acquire) && Instant::now() >= wait_until {
                    sink.push(Event::new("shutdown", json!({"reason": "idle_timeout"})));
                    break;
                }
                let wake = idle_notify.notified();
                tokio::pin!(wake);
                wake.as_mut().enable();
                if in_turn.load(Ordering::Acquire) {
                    tokio::select! { _ = stop.cancelled() => break, _ = wake => {} }
                } else {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(wait_until)) => {}
                        _ = wake => {}
                    }
                }
            }
        }
    });
}

pub async fn run_agent_loop(ctx: &mut Context, opts: RunOpts<'_>) -> Result<(), String> {
    let RunOpts { bin_name, prompt, keep_alive, idle_timeout_ms, output_schema, fmt } = opts;
    if idle_timeout_ms == Some(0) {
        return Err("idle_timeout_ms must be > 0".into());
    }
    let text = prompt.unwrap_or_default();
    if !keep_alive && text.trim().is_empty() {
        return Err(format!("{bin_name} run requires -p/--prompt <text> (or --keep-alive)"));
    }

    let queue = ctx.event_queue.get_or_insert_with(EventQueue::default).clone();
    let had_prompt = !text.trim().is_empty();
    if had_prompt {
        queue.push(Event::new("external", json!({"source": "cli", "text": text})));
    }
    let schema_hook = output_schema.map(|sch| {
        let (tool, captured, is_plain_string) = build_return_output_tool(sch, queue.clone());
        ctx.tool(tool);
        if !is_plain_string {
            let mut sys = ctx.system_prompt();
            if !sys.trim().is_empty() {
                sys.push_str("\n\n");
            }
            sys.push_str(
                "When you have the final answer, call the `return_output` tool with the result matching its schema.",
            );
            ctx.set_system_prompt(sys);
        }
        (captured, is_plain_string)
    });

    let usage = Arc::new(Mutex::new((0u64, 0u64, 0u64, 0u64, None::<f64>)));
    let u2 = usage.clone();
    ctx.on("imp.run.usage", ["step.done"], move |inp, _| {
        let p = &inp.event.payload;
        let mut g = lock_or_recover(&u2);
        g.0 = g.0.saturating_add(p["tokens_in"].as_u64().unwrap_or(0));
        g.1 = g.1.saturating_add(p["tokens_out"].as_u64().unwrap_or(0));
        g.2 = g.2.saturating_add(p["tokens_thought"].as_u64().unwrap_or(0));
        g.3 = g.3.saturating_add(p["tokens_cached"].as_u64().unwrap_or(0));
        if let Some(c) = p["cost_usd"].as_f64().filter(|c| c.is_finite() && *c >= 0.0) {
            g.4 = Some(g.4.unwrap_or(0.0) + c);
        }
        async { Ok(Output::default()) }
    });

    if !keep_alive {
        queue.push(Event::new("shutdown", Value::Null));
    } else {
        install_keep_alive_sources(ctx, idle_timeout_ms);
    }

    let run_res = ctx.run().await;
    let tape_path = ctx
        .plugin_state_get("tape")
        .as_ref()
        .and_then(|v| v.get("path"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let (tokens_in, tokens_out, tokens_thought, tokens_cached, cost_usd) = *lock_or_recover(&usage);
    let turns = ctx.turn_state().turns;

    let fail = |err: String| -> Result<(), String> {
        let outcome = RunOutcome {
            ok: false,
            error: Some(err.clone()),
            tokens_in,
            tokens_out,
            tokens_thought,
            tokens_cached,
            cost_usd,
            turns,
            tape_path: tape_path.clone(),
            ..Default::default()
        };
        if fmt != OutputFormat::Text {
            let _ = emit_run_outcome(fmt, &outcome);
        }
        Err(err)
    };

    let acc = match run_res {
        Ok(a) => a,
        Err(e) => return fail(e),
    };

    let output = match schema_hook {
        Some((captured, is_plain_string)) => {
            match (lock_or_recover(&captured).take(), is_plain_string) {
                (Some(v), _) => Some(v),
                (None, true) => Some(Value::String(acc.as_text().unwrap_or_default().to_string())),
                (None, false) => {
                    return fail("model finished without calling 'return_output'".into())
                }
            }
        }
        None => acc
            .as_text()
            .map(|t| Value::String(t.to_string()))
            .or_else(|| had_prompt.then(|| json!(""))),
    };

    let outcome = RunOutcome {
        ok: true,
        output,
        tokens_in,
        tokens_out,
        tokens_thought,
        tokens_cached,
        cost_usd,
        turns,
        tape_path,
        ..Default::default()
    };
    emit_run_outcome(fmt, &outcome)
}

pub async fn run_emit_cmd(ctx: &mut Context, opts: EmitOpts) -> Result<(), String> {
    let EmitOpts { kind, payload, target, targets, priority, delay_ms, stdio, fmt } = opts;
    if stdio {
        return serve_stdio_events(ctx).await;
    }
    let kind = kind
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "emit requires --kind <kind> (or --stdio)".to_string())?;
    let val = match payload.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => serde_json::from_str::<Value>(raw)
            .map_err(|e| format!("invalid --payload JSON: {e}"))?,
        None => json!({}),
    };
    let ev = Event::new(kind, val).with_priority(priority);
    let mut explicit: Vec<String> =
        targets.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if let Some(t) = target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !explicit.iter().any(|x| x == t) {
            explicit.push(t.to_string());
        }
    }

    if let Some(ms) = delay_ms.filter(|&d| d > 0) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    let mut remote = Vec::new();
    let mut self_count = 0usize;
    for t in explicit {
        if t.eq_ignore_ascii_case("self") {
            self_count += 1;
        } else {
            remote.push(t);
        }
    }
    if remote.is_empty() && self_count == 0 {
        self_count = 1;
    }

    let mut receipts = Vec::new();
    if !remote.is_empty() {
        let refs: Vec<&str> = remote.iter().map(String::as_str).collect();
        receipts.extend(
            ctx.emit_router()
                .emit(
                    ev.clone(),
                    Some(refs.as_slice()),
                    ctx.turn_state().turns,
                    ctx.state_fn(),
                    None,
                )
                .await?,
        );
    }
    if self_count > 0 {
        let queue = ctx.event_queue.get_or_insert_with(EventQueue::default).clone();
        for _ in 0..self_count {
            queue.push(ev.clone());
        }
        queue.push(Event::new("shutdown", Value::Null));
        let _ = ctx.run().await?;
        for _ in 0..self_count {
            receipts.push(impromptu_core::emit::EmitReceipt {
                target: "self".into(),
                status: impromptu_core::emit::EmitStatus::Queued,
            });
        }
    }

    match fmt {
        OutputFormat::Text => {
            for r in &receipts {
                println!("{:?} -> {}", r.status, r.target);
            }
        }
        OutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string(&json!({"ok": true, "receipts": receipts}))
                    .map_err(|e| e.to_string())?
            );
        }
        OutputFormat::Jsonl => {
            println!(
                "{}",
                serde_json::to_string(
                    &json!({"event": "emit.done", "ok": true, "receipts": receipts})
                )
                .map_err(|e| e.to_string())?
            );
        }
    }
    Ok(())
}

async fn serve_stdio_events(ctx: &mut Context) -> Result<(), String> {
    let router = ctx.emit_router().clone();
    let state = ctx.state_fn();

    let mut reg = RpcRegistry::new();
    reg.register_rpc(METHOD_AGENT_PING, |_: Value| async { Ok(json!({"ok": true})) })?;
    reg.register_rpc(METHOD_EVENT_EMIT, move |mut msg: EmitMsg| {
        let (router, state) = (router.clone(), state.clone());
        async move {
            let targets = std::mem::take(&mut msg.targets);
            let ev = msg.into_event().map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
            router
                .emit(ev, (!refs.is_empty()).then_some(refs.as_slice()), 0, state, None)
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            Ok(json!({"ok": true}))
        }
    })?;

    let reg_slot = Arc::new(Mutex::new(Some(reg)));
    ctx.source(move |sink, stop| {
        let reg = lock_or_recover(&reg_slot).take();
        async move {
            let Some(reg) = reg else { return };
            let peer = RpcPeer::spawn(BufReader::new(tokio::io::stdin()), tokio::io::stdout(), reg);
            tokio::select! {
                _ = stop.cancelled() => { peer.close(); }
                _ = peer.wait_closed() => {
                    sink.push(Event::new("shutdown", Value::Null));
                }
            }
            peer.wait_closed().await;
        }
    });

    ctx.run().await.map(|_| ())
}

pub async fn dispatch_engine_command(
    cmd: EngineCommand,
    ctx: &mut Context,
    opts: EngineRunOpts<'_>,
) -> Result<(), String> {
    match cmd {
        EngineCommand::Run { prompt: None, keep_alive: false, .. } => {
            if opts.has_bg {
                return match ctx.run().await {
                    Err(e) if e != "force shutdown" => Err(e),
                    _ => Ok(()),
                };
            }
            match opts.output_format {
                OutputFormat::Json => println!("{}", json!({"ok": true, "status": "idle"})),
                OutputFormat::Jsonl => println!("{}", json!({"event": "idle", "ok": true})),
                OutputFormat::Text => println!(
                    "[{0}] Idle (run '{0} run -p <text>', '{0} repl', or pass --config).",
                    opts.bin_name
                ),
            }
            Ok(())
        }
        EngineCommand::Run { prompt, keep_alive, idle_timeout_ms } => {
            run_agent_loop(
                ctx,
                RunOpts {
                    bin_name: opts.bin_name,
                    prompt,
                    keep_alive,
                    idle_timeout_ms,
                    output_schema: opts.output_schema,
                    fmt: opts.output_format,
                },
            )
            .await
        }
        EngineCommand::Emit {
            kind,
            payload,
            target,
            targets,
            priority,
            delay_ms,
            bearer_token: _,
            stdio,
        } => {
            run_emit_cmd(
                ctx,
                EmitOpts {
                    kind,
                    payload,
                    target,
                    targets,
                    priority,
                    delay_ms,
                    stdio,
                    fmt: opts.output_format,
                },
            )
            .await
        }
        EngineCommand::Serve { command: None, http, unix, bearer_token } => {
            let mut nc = load_net_config(ctx);
            nc.http_listen = http.or(nc.http_listen);
            nc.unix_listen = unix.map(|u| u.display().to_string()).or(nc.unix_listen);
            nc.bearer_token = bearer_token.or(nc.bearer_token);
            serve_via_net_plugin(ctx, opts.bin_name, nc).await
        }
        EngineCommand::Repl => {
            if opts.output_format != OutputFormat::Text {
                return Err("repl requires --output-format text".into());
            }
            let b = opts.bin_name;
            println!("[{b}] Interactive REPL started. Type 'exit' or 'quit' to finish.");
            repl::drive_repl(ctx, |c| Box::pin(async move { c.run().await })).await?;
            let _ = std::io::Write::write_all(
                &mut std::io::stdout(),
                format!("[{b}] Exiting interactive REPL.\n").as_bytes(),
            );
            Ok(())
        }
        _ => unreachable!(),
    }
}

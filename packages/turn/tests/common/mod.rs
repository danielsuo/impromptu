#![allow(dead_code)]

use impromptu_core::{
    matches_event, shutdown_sources, CancellationToken, Context, Event, EventQueue, Output,
    PreemptReason, RefFut, RunDriver,
};
use impromptu_turn::{
    install_host_hooks, ChunkSink, ContextToolExt, ContextTurnExt, EventPartsExt, FuncToolExt,
    Message, Model, ModelReply, Part, StreamChunk, ToolCall, TurnState as State,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::task::JoinSet;

/// Minimal test-only [`RunDriver`] for `packages/turn/tests/` (production uses `impromptu_turn::Turn`).
struct TestTurnDriver;

impl RunDriver for TestTurnDriver {
    fn run<'a>(
        &'a self,
        ctx: &'a mut Context,
        q: &'a EventQueue,
    ) -> RefFut<'a, Result<Output, String>> {
        Box::pin(async move {
            install_host_hooks(ctx);
            if !ctx.has_state() {
                ctx.enable_memory_state();
            }
            let (stop, mut bg) = ctx
                .take_run_scope()
                .unwrap_or_else(|| (ctx.cancel.child_token(), JoinSet::new()));
            let bt: Vec<_> = ctx.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
            let sys0 = ctx.system_prompt();
            ctx.update_turn_state(|s| {
                s.shutting_down = false;
                s.system_prompt = sys0;
                s.tool_specs = bt.clone();
            });
            if let Err((p, r)) = ctx
                .dispatch_turn_event(
                    Event::new("app.start", json!({"runtime_id": 1, "base_tools": bt})),
                    0,
                    q,
                    &stop,
                )
                .await
            {
                return Err(format!("app.start failed ({p}): {r}"));
            }
            let after = ctx.turn_state();
            ctx.set_system_prompt(after.system_prompt.clone());
            let (bp, bt) = (after.system_prompt, after.tool_specs);
            ctx.spawn_sources(q, &stop, &mut bg);
            let mut outcome = Ok(Output::default());
            while !(ctx.shutting_down || ctx.turn_state().shutting_down) {
                let (ev, text, parts) =
                    match ctx.await_queue_event(q, &stop, Some(&mut bg), |_| true).await {
                        Err(r) => {
                            if r == PreemptReason::ForceShutdown {
                                ctx.update_turn_state(|s| s.shutting_down = true);
                            }
                            outcome = Err(r.halt_error().unwrap_or("preempted").into());
                            break;
                        }
                        Ok(None) => {
                            ctx.update_turn_state(|s| s.shutting_down = true);
                            break;
                        }
                        Ok(Some(mut ev)) => {
                            if ev.kind == "shutdown" {
                                ctx.update_turn_state(|s| s.shutting_down = true);
                                if ev.payload["force"] == true {
                                    outcome = Err("force shutdown".into());
                                    break;
                                }
                                continue;
                            }
                            let turn_ok = impromptu_turn::event_triggers_turn(&ev);
                            let cur_turns = ctx.turn_state().turns;
                            if ctx.dispatch_turn_event(ev.clone(), cur_turns, q, &stop).await.is_err()
                            {
                                continue;
                            }
                            let text = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
                            if ctx.shutting_down
                                || ctx.turn_state().shutting_down
                                || text.is_empty()
                                || !turn_ok
                            {
                                continue;
                            }
                            let parts = ev.take_parts();
                            (ev, text, parts)
                        }
                    };
                ctx.emit_router().reset_depth();
                let num = ctx.turn_state().turns + 1;
                ctx.update_turn_state(|s| {
                    s.system_prompt = bp.clone();
                    s.tool_specs = bt.clone();
                });
                let ts = ctx
                    .dispatch_turn_event(
                        Event::new(
                            "turn.start",
                            json!({"turn": num, "trigger_kind": &ev.kind, "user_input": &text}),
                        ),
                        num,
                        q,
                        &stop,
                    )
                    .await;
                if ts.is_ok() {
                    ctx.apply_tool_policy_now();
                }
                ctx.update_turn_state(|s| {
                    let sys = s.system_prompt.trim().to_string();
                    if !sys.is_empty() {
                        let msgs = Arc::make_mut(&mut s.messages);
                        if let Some(m) = msgs.first_mut().filter(|m| m.role == "system") {
                            m.content = sys;
                        } else {
                            msgs.insert(0, Message { role: "system".into(), ..Message::user(sys) });
                        }
                    }
                    Arc::make_mut(&mut s.messages).push(Message { parts, ..Message::user(text) });
                });
                if let Err((_, r)) = ts {
                    ctx.update_turn_state(|s| s.turns += 1);
                    outcome = Err(format!("[turn denied: {r}]"));
                    continue;
                }
                let mut step = 0u64;
                loop {
                    step += 1;
                    let _ = ctx
                        .dispatch_turn_event(
                            Event::new("step.start", json!({"turn": num, "step": step})),
                            num,
                            q,
                            &stop,
                        )
                        .await;
                    let cur = ctx.turn_state();
                    let (msgs, specs) = (cur.messages.clone(), cur.tool_specs.clone());
                    let Some(model) = ctx.model() else {
                        outcome = Err("no model configured on Context".into());
                        break;
                    };
                    let t0 = Instant::now();
                    let cbs: Vec<_> = ctx
                        .funcs
                        .iter()
                        .filter(|f| {
                            matches_event(&f.on, "model.chunk")
                                || matches_event(&f.on, "model.thought")
                        })
                        .cloned()
                        .collect();
                    let (state_fn, snap, (tx, rx)) = (
                        ctx.state_fn(),
                        ctx.snap_with_stop(&stop),
                        tokio::sync::mpsc::unbounded_channel(),
                    );
                    let run = async {
                        let mut on_c = |c: StreamChunk| {
                            if !cbs.is_empty() {
                                let _ = tx.send(c);
                            }
                        };
                        let r = model.complete(&msgs, &specs, &mut on_c).await;
                        drop(tx);
                        r
                    };
                    let drain = impromptu_turn::plugin::drain_model_stream(
                        &cbs,
                        rx,
                        num,
                        step,
                        &snap,
                        &state_fn,
                        q,
                    );
                    let (reply, outs) = match ctx
                        .race_preempt(q, &stop, async { tokio::join!(run, drain) })
                        .await
                    {
                        Ok(pair) => pair,
                        Err(pre) => {
                            let _ = ctx
                                .dispatch_turn_event(
                                    Event::new(
                                        "turn.done",
                                        json!({"turn": num, "step": step, "steps": step, "status": "preempted", "reason": pre.reason.status_reason(), "force_stop": pre.reason.is_force_stop()}),
                                    ),
                                    num,
                                    q,
                                    &stop,
                                )
                                .await;
                            if let Some(r) = pre.reason.halt_error() {
                                if pre.reason == PreemptReason::ForceShutdown {
                                    ctx.update_turn_state(|s| s.shutting_down = true);
                                }
                                outcome = Err(r.into());
                            }
                            break;
                        }
                    };
                    let ms = t0.elapsed().as_millis() as u64;
                    for (_, o) in outs {
                        let _ = ctx.apply_turn_output(o, q).await;
                    }
                    let mut r = match reply {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = ctx
                                .dispatch_turn_event(
                                    Event::new(
                                        "step.done",
                                        json!({"turn": num, "step": step, "error": &e, "ms": ms}),
                                    ),
                                    num,
                                    q,
                                    &stop,
                                )
                                .await;
                            let mut m = Message::user(format!("[model error: {e}]"));
                            m.role = "model".into();
                            ctx.update_turn_state(|s| {
                                Arc::make_mut(&mut s.messages).push(m);
                                s.turns += 1;
                            });
                            let _ = ctx
                                .dispatch_turn_event(
                                    Event::new(
                                        "turn.done",
                                        json!({"turn": num, "step": step, "steps": step, "status": "error", "error": &e}),
                                    ),
                                    num,
                                    q,
                                    &stop,
                                )
                                .await;
                            outcome = Err(format!("[model error: {e}]"));
                            break;
                        }
                    };
                    for (i, c) in r.calls.iter_mut().enumerate().filter(|(_, c)| c.id.is_empty()) {
                        c.id = format!("call_{num}_{step}_{i}");
                    }
                    let mut m = Message::user(&r.text);
                    m.role = "model".into();
                    (m.thought, m.signature, m.calls) =
                        (r.thought.clone(), r.signature.clone(), r.calls.clone());
                    ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(m));
                    let mut sd = json!(&r);
                    (sd["turn"], sd["step"], sd["reply"]) = (json!(num), json!(step), json!(&r));
                    let _ = ctx.dispatch_turn_event(Event::new("step.done", sd), num, q, &stop).await;
                    if r.calls.is_empty() {
                        ctx.update_turn_state(|s| s.turns += 1);
                        let _ = ctx
                            .dispatch_turn_event(
                                Event::new(
                                    "turn.done",
                                    json!({"turn": num, "step": step, "steps": step, "status": "completed", "final_text": &r.text, "reply": &r.text}),
                                ),
                                num,
                                q,
                                &stop,
                            )
                            .await;
                        outcome = Ok(Output::text(r.text));
                        break;
                    }
                    match ctx.invoke_tools_checked(r.calls, num, step, q, &stop).await {
                        Ok(results) => {
                            ctx.update_turn_state(|s| {
                                Arc::make_mut(&mut s.messages).push(Message {
                                    role: "user".into(),
                                    results,
                                    ..Default::default()
                                });
                            });
                        }
                        Err(pre) => {
                            let _ = ctx
                                .dispatch_turn_event(
                                    Event::new(
                                        "turn.done",
                                        json!({"turn": num, "step": step, "steps": step, "status": "preempted", "reason": pre.reason.status_reason(), "force_stop": pre.reason.is_force_stop()}),
                                    ),
                                    num,
                                    q,
                                    &stop,
                                )
                                .await;
                            if let Some(r) = pre.reason.halt_error() {
                                if pre.reason == PreemptReason::ForceShutdown {
                                    ctx.update_turn_state(|s| s.shutting_down = true);
                                }
                                outcome = Err(r.into());
                            }
                            break;
                        }
                    }
                }
            }
            shutdown_sources(&stop, &mut bg).await;
            let final_turns = ctx.turn_state().turns;
            let _ = ctx
                .dispatch_turn_event(
                    Event::new("app.shutdown", json!({"runtime_id": 1})),
                    final_turns,
                    q,
                    &CancellationToken::new(),
                )
                .await;
            outcome
        })
    }
}

pub fn with_test_turn_driver(mut ctx: Context) -> Context {
    install_host_hooks(&mut ctx);
    ctx.set_run_driver(Arc::new(TestTurnDriver));
    ctx
}

type ModelFut<'a> = Pin<Box<dyn Future<Output = Result<ModelReply, String>> + Send + 'a>>;

type DynStep = Box<dyn Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync>;

#[derive(Default)]
pub struct MockStep {
    pub chunks: Vec<(StreamChunk, Duration)>,
    pub post_stream_delay: Duration,
    pub result: Option<Result<ModelReply, String>>,
    pub on_before_return: Option<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
pub struct MockModel {
    pub requests: Mutex<Vec<Vec<Message>>>,
    pub tool_schemas: Mutex<Vec<Vec<Value>>>,
    script: Mutex<VecDeque<MockStep>>,
    fallback: Option<ModelReply>,
    dynamic: Option<DynStep>,
}
impl MockModel {
    pub fn scripted(steps: Vec<Result<ModelReply, String>>) -> Self {
        let q = steps.into_iter().map(|r| MockStep { result: Some(r), ..Default::default() });
        Self::streamed(q.collect())
    }
    pub fn streamed(steps: Vec<MockStep>) -> Self {
        Self { script: Mutex::new(steps.into()), ..Default::default() }
    }
    pub fn static_reply(text: impl Into<String>) -> Self {
        Self {
            fallback: Some(ModelReply { text: text.into(), ..<_>::default() }),
            ..<_>::default()
        }
    }
    pub fn dynamic(
        f: impl Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync + 'static,
    ) -> Self {
        Self { dynamic: Some(Box::new(f)), ..Default::default() }
    }
    pub fn reqs(&self) -> Vec<Vec<Message>> {
        self.requests.lock().unwrap().clone()
    }
}
pub struct AsyncModel<F>(pub F);
impl<F, Fut> Model for AsyncModel<F>
where
    F: Fn(Vec<Message>) -> Fut + Send + Sync,
    Fut: Future<Output = Result<ModelReply, String>> + Send + 'static,
{
    fn complete<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        m: &'life1 [Message],
        _: &'life2 [Value],
        _: ChunkSink<'life3>,
    ) -> ModelFut<'async_trait>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        let fut = (self.0)(m.to_vec());
        Box::pin(fut)
    }
}
pub fn s_ctx(steps: Vec<Result<ModelReply, String>>) -> (Context, Arc<MockModel>) {
    let m = Arc::new(MockModel::scripted(steps));
    (with_test_turn_driver(Context::with_model(m.clone())), m)
}
pub fn d_ctx(
    f: impl Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync + 'static,
) -> Context {
    with_test_turn_driver(Context::with_model(Arc::new(MockModel::dynamic(f))))
}
pub fn slow_ctx(ms: u64) -> Context {
    with_test_turn_driver(Context::with_model(Arc::new(AsyncModel(move |_| async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        reply_text("ok")
    }))))
}
pub fn tc(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall { id: id.into(), name: name.into(), args, signature: None }
}
pub fn reply_text(t: &str) -> Result<ModelReply, String> {
    Ok(ModelReply { text: t.into(), ..<_>::default() })
}
pub fn reply_calls(calls: Vec<ToolCall>) -> Result<ModelReply, String> {
    Ok(ModelReply { calls, ..Default::default() })
}
pub async fn run_turn(mut ctx: Context, text: &str) -> Result<State, String> {
    if ctx.run_driver().is_none() {
        ctx = with_test_turn_driver(ctx);
    }
    let p = text.to_string();
    ctx.source_with_ctx(move |ac, sink, _| {
        let (p, is_root) = (p.clone(), !ac.trusted().contains_key("spawn_id"));
        async move {
            if is_root {
                sink.push(Event::new("external", json!({"source": "user", "text": p})));
                sink.push(Event::new("shutdown", Value::Null));
            }
        }
    });
    ctx.run().await?;
    Ok(ctx.turn_state())
}
impl Model for MockModel {
    fn complete<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        msgs: &'life1 [Message],
        tools: &'life2 [Value],
        on_chunk: ChunkSink<'life3>,
    ) -> ModelFut<'async_trait>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.requests.lock().unwrap().push(msgs.to_vec());
            self.tool_schemas.lock().unwrap().push(tools.to_vec());
            let step = self.script.lock().unwrap().pop_front();
            let mut has_c = false;
            let rep = if let Some(f) = &self.dynamic {
                f(msgs)?
            } else if let Some(st) = step {
                has_c = !st.chunks.is_empty();
                for (c, d) in st.chunks {
                    on_chunk(c);
                    tokio::time::sleep(d).await;
                }
                tokio::time::sleep(st.post_stream_delay).await;
                let _ = st.on_before_return.map(|cb| cb());
                st.result.unwrap_or_else(|| Ok(ModelReply::default()))?
            } else {
                self.fallback.clone().unwrap_or_default()
            };
            if !has_c {
                if !rep.thought.is_empty() {
                    on_chunk(StreamChunk::Thought(rep.thought.clone()));
                }
                if !rep.text.is_empty() {
                    on_chunk(StreamChunk::Text(rep.text.clone()));
                }
            }
            Ok(rep)
        })
    }
}
#[derive(Debug, Default)]
pub struct EchoModel;
fn join_parts(parts: &[Part]) -> String {
    parts
        .iter()
        .map(|p| match p {
            Part::Text { text } => text.clone(),
            Part::InlineData { mime_type: m, data_base64: d } => {
                format!("[inline_data:{m} {}b64]", d.len())
            }
            Part::FileUri { mime_type: m, uri: u } => format!("[file_uri:{m} {u}]"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}
impl Model for EchoModel {
    fn complete<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        msgs: &'life1 [Message],
        _: &'life2 [Value],
        on_chunk: ChunkSink<'life3>,
    ) -> ModelFut<'async_trait>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let last = match msgs.iter().rev().find(|m| m.role == "user") {
                Some(m) if !m.results.is_empty() => m
                    .results
                    .iter()
                    .map(|r| {
                        let (Ok(s) | Err(s)) = &r.output;
                        let tag = if r.output.is_err() { "error: " } else { "" };
                        let parts = if r.parts.is_empty() {
                            String::new()
                        } else {
                            format!(" {}", join_parts(&r.parts))
                        };
                        format!("{}: {tag}{}{parts}", r.name, s.trim())
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
                Some(m) if !m.parts.is_empty() && m.content.is_empty() => join_parts(&m.parts),
                Some(m) => m.content.clone(),
                None => String::new(),
            };
            let text = format!("echo: {last}");
            on_chunk(StreamChunk::Text(text.clone()));
            Ok(ModelReply {
                text,
                meta: [("tokens_in".into(), serde_json::json!(1)), ("tokens_out".into(), serde_json::json!(1))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            })
        })
    }
}

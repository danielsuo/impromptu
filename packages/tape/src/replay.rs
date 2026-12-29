//! Deterministic zero-I/O `replay` engine over recorded [`TapeRecord`] logs.

pub use crate::branch_ops::{extract_branch, reconstruct_branch_from_path};
pub(crate) use crate::branch_ops::inject_branch_summary_message;
use crate::{read_tape_log, str_err, subscriptions, Subscription, TapeHeader, TapeRecord};
use impromptu_core::agent::model::{
    ensure_tool_call_auth_gate, read_turn_state, register_turn_tool, turn_input_from_json,
    turn_input_to_json, turn_output_result_from_json, turn_output_result_to_json,
    write_output_parts, write_turn_state, ModelSlot, StepDecision,
};
use impromptu_core::agent::{
    ChunkSink, DefaultTurnTaintAuthorizer, Message, Model, ModelReply, RuntimeBridgeFactory,
    SystemPrompt, ToolResult, TurnDirective, TurnToolAuthorizer,
};
use impromptu_core::pkg::runtime::{trace_id, TRUSTED_TRACE_ID};
use impromptu_core::tool::{FuncToolExt, TrustedConfig};
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Func, Output, RefFut};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

const OPT_CB_KEYS: &str = "reply,call,messages,tools,result,prompt,event,usage,tokens_in,tokens_out,tokens_thought,tokens_cached,cost_usd,plugin,reason,trigger_kind,source,user_input";

#[derive(Debug, Clone, PartialEq)]
pub struct CallbackRerun {
    pub seq: u64,
    pub event: String,
    pub matched: bool,
    pub recorded: Result<Output, String>,
    pub fresh: Result<Output, String>,
}

#[derive(Debug, Default)]
pub struct ReplayReport {
    pub steps: usize,
    pub mismatches: Vec<String>,
    pub reruns: Vec<CallbackRerun>,
}

fn is_app_shutdown_cb(r: &TapeRecord) -> bool {
    r.kind == "callback" && r.input["kind"] == "app.shutdown"
}

fn strip_keys(obj: Option<&mut serde_json::Map<String, Value>>, keys: &[&str]) {
    if let Some(m) = obj {
        keys.iter().for_each(|&k| drop(m.remove(k)));
    }
}

fn callback_matches(act: &Value, rec_input: &Value, turn_cwd: Option<&Value>) -> bool {
    let (mut act, mut want) = (act.clone(), rec_input.clone());
    if let Some(m) = want.as_object_mut() {
        for k in ["step", "plugin_state", "trace_id"] {
            if act.get(k).is_none() {
                m.remove(k);
            }
        }
    }
    let is_turn_start = act["kind"] == "turn.start";
    if let (Some(ap), Some(rp)) = (
        act.get_mut("payload").and_then(Value::as_object_mut),
        want.get_mut("payload").and_then(Value::as_object_mut),
    ) {
        if is_turn_start {
            let _ = match turn_cwd {
                Some(c) => ap.insert("cwd".into(), c.clone()),
                None => ap.remove("cwd"),
            };
        }
        for m in [&mut *ap, &mut *rp] {
            strip_keys(Some(m), &["runtime_id", "ms", "ttft_ms", "now"]);
            strip_keys(m.get_mut("reply").and_then(Value::as_object_mut), &["ms", "ttft_ms"]);
        }
        for k in OPT_CB_KEYS.split(',').filter(|&k| !ap.contains_key(k)) {
            rp.remove(k);
        }
    }
    act == want
}

#[derive(Default)]
struct ReplayHub {
    records: Vec<TapeRecord>,
    cursor: usize,
    pushed_idx: Option<usize>,
    queue: Option<EventQueue>,
    notify: Arc<Notify>,
    report: ReplayReport,
    claimed_tools: HashSet<usize>,
}

impl ReplayHub {
    fn done_pumping(&self) -> bool {
        self.cursor >= self.records.len()
            || self.records[self.cursor..]
                .iter()
                .all(|r| is_app_shutdown_cb(r) || (r.kind == "callback" && r.input["kind"] == "app.start"))
    }
    fn is_mid_turn_preempt(&self) -> bool {
        self.records.get(self.cursor).is_some_and(|r| {
            r.kind == "event"
                && r.input["mid_turn"] == true
                && (r.output["kind"] == "interrupt"
                    || (r.output["kind"] == "shutdown" && r.output["payload"]["force"] == true))
        })
    }
    fn event_at_cursor(&self) -> Option<Event> {
        self.records
            .get(self.cursor)
            .filter(|r| r.kind == "event")
            .and_then(|r| serde_json::from_value(r.output.clone()).ok())
    }
    fn push_cursor_event(&mut self) {
        if let (Some(q), Some(ev)) = (self.queue.clone(), self.event_at_cursor()) {
            self.pushed_idx = Some(self.cursor);
            q.push(ev);
        }
    }
    fn poll_or_preempt<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> Option<T> {
        if !self.is_mid_turn_preempt() {
            return Some(f(self));
        }
        if self.pushed_idx != Some(self.cursor) {
            self.push_cursor_event();
        }
        None
    }
    fn turn_cwd(&self, turn: u64) -> Option<Value> {
        self.records.iter().find_map(|r| {
            (r.kind == "callback" && r.input["kind"] == "turn.start" && r.input["turn"] == turn)
                .then(|| r.input["payload"].get("cwd").filter(|v| !v.is_null()).cloned())?
        })
    }
    fn pump_if_event(&mut self) {
        let Some(q) = self.queue.clone() else { return };
        while self.pushed_idx != Some(self.cursor) && !self.is_mid_turn_preempt() {
            let Some(ev) = self.event_at_cursor() else { break };
            if self.records[self.cursor].input["mid_turn"] != true
                && matches!(ev.kind.as_str(), "shutdown" | "interrupt")
            {
                self.cursor += 1;
                self.report.steps += 1;
                if ev.kind == "shutdown" {
                    q.push(ev);
                }
                continue;
            }
            self.pushed_idx = Some(self.cursor);
            q.push(ev);
            break;
        }
    }
    fn expect(&mut self, kind: &str, act: &Value) -> Option<TapeRecord> {
        let Some(rec) = self.records.get(self.cursor).cloned() else {
            return (
                self.report.mismatches.push(format!("missing tape record for '{kind}'")),
                None,
            )
                .1;
        };
        self.cursor += 1;
        self.report.steps += 1;
        if rec.kind != kind {
            self.report
                .mismatches
                .push(format!("seq {}: kind '{}' != '{}'", rec.seq, kind, rec.kind));
        }
        let matches = match kind {
            "callback" => callback_matches(
                act,
                &rec.input,
                self.turn_cwd(act["turn"].as_u64().unwrap_or(0)).as_ref(),
            ),
            "event" => act == &rec.input || (act.is_null() && rec.input == json!({})),
            _ => act == &rec.input,
        };
        if !matches {
            let want = &rec.input;
            let msg = format!("seq {} ({kind}): input mismatch (got={act}, want={want})", rec.seq);
            self.report.mismatches.push(msg);
        }
        self.pump_if_event();
        self.notify.notify_one();
        Some(rec)
    }
}

struct ReplayModel(Arc<Mutex<ReplayHub>>);

impl Model for ReplayModel {
    fn complete<'a>(
        &'a self,
        _messages: &'a [Message],
        _tools: &'a [Value],
        _on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        let hub = self.0.clone();
        Box::pin(async move {
            let slot = lock_or_recover(&hub)
                .poll_or_preempt(|g| g.records.get(g.cursor).map(|r| r.output.clone()));
            match slot {
                None => std::future::pending().await,
                Some(None) => Err("missing tape record for 'model'".into()),
                Some(Some(val)) => serde_json::from_value(val).unwrap_or_else(|e| Err(str_err(e))),
            }
        })
    }
}

fn stub_callback(sub: Subscription, hub: Arc<Mutex<ReplayHub>>, rerun_fn: Option<Func>) -> Func {
    let evs: Vec<String> = if rerun_fn.is_some() {
        sub.on
    } else {
        sub.on.into_iter().filter(|e| e != "app.start").collect()
    };
    Func::on(sub.name, evs, move |inp, st| {
        let (hub, rerun_fn) = (hub.clone(), rerun_fn.clone());
        async move {
            let act = turn_input_to_json(&inp);
            if inp.event.kind == "app.start" {
                return match rerun_fn {
                    Some(cb) => cb.invoke(inp, st).await,
                    None => Ok(Output::default()),
                };
            }
            let rec = {
                let mut g = lock_or_recover(&hub);
                if inp.event.kind == "app.shutdown"
                    && !g.records.get(g.cursor).is_some_and(is_app_shutdown_cb)
                {
                    return Ok(Output::default());
                }
                let Some(rec) = g.expect("callback", &act) else { return Ok(Output::default()) };
                rec
            };
            let mut saved: Result<Output, String> =
                turn_output_result_from_json(&rec.output)
                    .unwrap_or_else(|_| Ok(Output::default()));
            if let Some(cb) = rerun_fn {
                let mut arg =
                    turn_input_from_json(&rec.input).unwrap_or_else(|_| inp.clone());
                arg.ctx = inp.ctx.clone();
                let fresh = cb.invoke(arg, st).await;
                let matched =
                    turn_output_result_to_json(&fresh) == turn_output_result_to_json(&saved);
                let (seq, event, recorded) =
                    (rec.seq, inp.event.kind, saved.clone());
                let cr = CallbackRerun { seq, event, matched, recorded, fresh };
                lock_or_recover(&hub).report.reruns.push(cr);
            }
            if let Ok(out) = &mut saved {
                out.emit.clear();
            }
            saved
        }
    })
}


fn stub_tool(schema: Value, hub: Arc<Mutex<ReplayHub>>) -> Func {
    Func::tool(schema, move |inp| {
        let hub = hub.clone();
        async move {
            let slot = lock_or_recover(&hub).poll_or_preempt(|g| {
                let pos = (g.cursor..g.records.len()).find(|&i| {
                    let r = &g.records[i];
                    !g.claimed_tools.contains(&i)
                        && r.kind == "tool"
                        && r.input["name"] == inp.name
                        && r.input["args"] == inp.event.payload
                })?;
                g.claimed_tools.insert(pos);
                Some(g.records[pos].output.clone())
            });
            let Some(rec) = slot else { return std::future::pending().await };
            let val = rec.ok_or("missing tape record for 'tool'")?;
            let res: ToolResult =
                serde_json::from_value(val).map_err(|_| "corrupt tape tool result".to_string())?;
            res.output.map(|txt| {
                let mut out = Output::text(txt);
                write_output_parts(&mut out, res.parts);
                out
            })
        }
    })
}

fn sub_matches_event(pat: &str, event: &str) -> bool {
    (pat == "*" && !event.starts_with("trace."))
        || pat == event
        || pat
            .strip_suffix(".*")
            .is_some_and(|x| event.starts_with(x) && event.as_bytes().get(x.len()) == Some(&b'.'))
}

fn collect_callback_subscriptions(records: &[TapeRecord], out: &mut Vec<Subscription>) {
    for rec in records.iter().filter(|r| r.kind == "callback") {
        if let (Some(p), Some(e)) = (
            rec.input["name"].as_str().filter(|&n| n != "tape" && n != "oop.tape"),
            rec.input["kind"].as_str(),
        ) {
            if out.iter().any(|s| s.name == p && s.on.iter().any(|x| sub_matches_event(x, e))) {
                continue;
            }
            match out.iter_mut().find(|s| s.name == p && s.priority == 0) {
                Some(s) => s.on.push(e.into()),
                None => out.push(Subscription { name: p.into(), on: vec![e.into()], priority: 0 }),
            }
        }
    }
}

fn callback_topo_order(records: &[TapeRecord], subs: &[Subscription]) -> HashMap<String, i32> {
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    let mut indeg: HashMap<String, usize> = subs.iter().map(|s| (s.name.clone(), 0)).collect();
    let mut prev: Option<(&str, i64, &str)> = None;
    for r in records.iter().filter(|r| r.kind == "callback") {
        let (Some(name), Some(ev)) = (r.input["name"].as_str(), r.input["kind"].as_str()) else {
            continue;
        };
        let turn = r.input["turn"].as_i64().unwrap_or(0);
        if let Some((pn, pt, pe)) = prev {
            if pe == ev && pt == turn && pn != name && indeg.contains_key(pn) && indeg.contains_key(name) {
                let list = adj.entry(pn.to_string()).or_default();
                if !list.iter().any(|x| x == name) {
                    list.push(name.to_string());
                    *indeg.entry(name.to_string()).or_insert(0) += 1;
                }
            }
        }
        prev = Some((name, turn, ev));
    }
    let mut q: std::collections::VecDeque<String> = subs
        .iter()
        .filter(|s| indeg.get(&s.name).copied().unwrap_or(0) == 0)
        .map(|s| s.name.clone())
        .collect();
    let mut out = HashMap::new();
    let mut next_prio = 0i32;
    while let Some(u) = q.pop_front() {
        if out.contains_key(&u) {
            continue;
        }
        out.insert(u.clone(), next_prio);
        next_prio += 1;
        for v in adj.get(&u).into_iter().flatten() {
            if let Some(d) = indeg.get_mut(v) {
                *d = d.saturating_sub(1);
                if *d == 0 {
                    q.push_back(v.clone());
                }
            }
        }
    }
    for s in subs {
        out.entry(s.name.clone()).or_insert_with(|| {
            let p = next_prio;
            next_prio += 1;
            p
        });
    }
    out
}

async fn replay_records(
    ctx: &mut Context,
    hdr: &TapeHeader,
    records: Vec<TapeRecord>,
    rerun: Option<&str>,
) -> Result<ReplayReport, String> {
    let driver = ctx.run_driver().ok_or_else(|| {
        "impromptu_tape::replay requires a TurnDriver on Context (register impromptu_turn::Turn::default() first)"
            .to_string()
    })?;
    if let Some(init) = &hdr.init_state {
        let prev_msgs = read_turn_state(ctx).messages;
        let mut next = init.clone();
        if next.messages.is_empty() && hdr.parent_tape.is_some() {
            next.messages = prev_msgs;
        }
        write_turn_state(ctx, next);
    }
    if trace_id(&TrustedConfig::get_from(ctx)).is_none() {
        if let Some(tid) = hdr.trace_id.as_deref() {
            ensure_tool_call_auth_gate(ctx);
            TrustedConfig::set_on(ctx, TRUSTED_TRACE_ID, tid);
        }
    }
    let base_tools = if hdr.base_tools.is_empty() {
        ctx.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect()
    } else {
        hdr.base_tools.clone()
    };
    let mut subs =
        if hdr.subscriptions.is_empty() { subscriptions(ctx) } else { hdr.subscriptions.clone() };
    collect_callback_subscriptions(&records, &mut subs);
    let topo = callback_topo_order(&records, &subs);
    let base_prompt = records
        .iter()
        .find_map(|r| (r.kind == "config").then(|| r.output["prompt"].as_str()).flatten())
        .map(str::to_string)
        .unwrap_or_else(|| read_turn_state(ctx).system_prompt);

    let notify = Arc::new(Notify::new());
    let hub =
        Arc::new(Mutex::new(ReplayHub { records, notify: notify.clone(), ..Default::default() }));

    let mut rctx = Context::new();
    rctx.enable_memory_state();
    if let Some(factory) = ctx.extensions.get::<RuntimeBridgeFactory>() {
        factory().install_hooks(&mut rctx);
    } else {
        rctx.register_ext_merger::<TurnDirective>(TurnDirective::merge);
        rctx.register_ext_merger::<StepDecision>(StepDecision::merge);
        let auth: Arc<dyn TurnToolAuthorizer> = Arc::new(DefaultTurnTaintAuthorizer);
        rctx.extensions.insert(auth);
    }
    rctx.extensions.insert(ModelSlot(Arc::new(ReplayModel(hub.clone()))));
    rctx.set_run_driver(driver);
    let mut rstate = read_turn_state(ctx);
    rstate.system_prompt = base_prompt.clone();
    rctx.extensions.insert(SystemPrompt(base_prompt));
    write_turn_state(&mut rctx, rstate);
    ensure_tool_call_auth_gate(&mut rctx);
    TrustedConfig::set_map_on(&mut rctx, TrustedConfig::get_from(ctx));

    let has_explicit_prio = subs.iter().any(|s| s.priority != 0);
    for (idx, sub) in subs.into_iter().enumerate() {
        let prio = if has_explicit_prio {
            sub.priority
        } else {
            topo.get(&sub.name).copied().unwrap_or(idx as i32)
        };
        let cb = rerun.filter(|name| *name == sub.name).and_then(|name| {
            ctx.funcs
                .iter()
                .find(|f| {
                    f.name == name
                        && !f.on.is_empty()
                        && (f.on == sub.on || sub.on.iter().all(|e| f.on.contains(e)))
                })
                .or_else(|| ctx.funcs.iter().find(|f| !f.on.is_empty() && f.name == name))
                .cloned()
        });
        rctx.func(stub_callback(sub, hub.clone(), cb).with_priority(prio));
    }
    base_tools.into_iter().for_each(|s| {
        register_turn_tool(&mut rctx, stub_tool(s, hub.clone()));
    });

    let tap_hub = hub.clone();
    rctx.on("replay.trace", ["trace.*"], move |inp, _| {
        let kind = inp.event.kind.strip_prefix("trace.").unwrap_or(&inp.event.kind);
        if !matches!(kind, "app.start" | "app.shutdown" | "callback" | "error") {
            lock_or_recover(&tap_hub).expect(kind, &inp.event.payload["input"]);
        }
        async { Ok(Output::default()) }
    });
    let td_hub = hub.clone();
    let td_fn = Func::on("replay.turn_done", ["turn.done"], move |inp, _| {
        if crate::should_record_turn_done(&inp.event.payload) {
            let td = json!({"turn": inp.event.payload["turn"], "steps": inp.event.payload["steps"], "status": inp.event.payload["status"]});
            lock_or_recover(&td_hub).expect("turn.done", &td);
        }
        async { Ok(Output::default()) }
    });
    rctx.func(td_fn.with_priority(i32::MAX));
    let src_hub = hub.clone();
    rctx.source(move |q, stop| {
        let (hub, notify) = (src_hub.clone(), notify.clone());
        async move {
            lock_or_recover(&hub).queue = Some(q);
            loop {
                let fut = notify.notified();
                tokio::pin!(fut);
                fut.as_mut().enable();
                let done = {
                    let mut g = lock_or_recover(&hub);
                    (g.pump_if_event(), g.done_pumping()).1
                };
                if done || stop.run_until_cancelled(fut).await.is_none() {
                    break;
                }
            }
        }
    });

    let _ = rctx.run().await;
    write_turn_state(ctx, read_turn_state(&rctx));
    ensure_tool_call_auth_gate(ctx);
    TrustedConfig::set_map_on(ctx, TrustedConfig::get_from(&rctx));

    let mut g = lock_or_recover(&hub);
    if let Some(kind) = g.records.get(g.cursor).map(|r| r.kind.clone()) {
        let left = g.records.len() - g.cursor;
        g.report
            .mismatches
            .push(format!("unconsumed tape records: {left} remaining (next kind={kind})"));
    }
    Ok(std::mem::take(&mut g.report))
}

pub async fn replay(
    ctx: &mut Context,
    path: &Path,
    rerun: Option<&str>,
) -> Result<ReplayReport, String> {
    if let Some(name) =
        rerun.filter(|name| !ctx.funcs.iter().any(|f| !f.on.is_empty() && f.name == *name))
    {
        return Err(format!("plugin '{name}' is not registered"));
    }
    let log = read_tape_log(path)?;
    let recs = extract_branch(&log, None)?
        .into_iter()
        .map(|n| n.record)
        .filter(|r| {
            !(r.kind == "callback"
                && r.input["kind"] == "app.start"
                && rerun.is_none_or(|name| r.input["name"].as_str() != Some(name)))
        })
        .collect();
    replay_records(ctx, &log.header, recs, rerun).await
}

pub async fn run_replay(
    ctx: &mut Context,
    pfx: &str,
    tp: &Path,
    rr: Option<&str>,
) -> Result<(), String> {
    let rep = replay(ctx, tp, rr).await?;
    println!("[{pfx}] replayed {} steps, {} mismatch(es)", rep.steps, rep.mismatches.len());
    if let Some(name) = rr {
        let diffs: Vec<_> = rep.reruns.iter().filter(|r| !r.matched).collect();
        let (tot, n_diff) = (rep.reruns.len(), diffs.len());
        println!("[{pfx}] rerun-plugin '{name}': {tot} invocation(s), {n_diff} output diff(s)");
        for d in diffs {
            let (rec, fresh) = (json!(d.recorded), json!(d.fresh));
            println!("  seq {} ({}): recorded={rec} fresh={fresh}", d.seq, d.event);
        }
    }
    rep.mismatches.is_empty().then_some(()).ok_or_else(|| rep.mismatches.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::agent::model::push_turn_directive;
    use impromptu_core::tool::ToolCallAuthGate;
    use impromptu_core::RunDriver;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ProbeDriver(Arc<AtomicBool>);

    impl RunDriver for ProbeDriver {
        fn run<'a>(
            &'a self,
            ctx: &'a mut Context,
            q: &'a EventQueue,
        ) -> RefFut<'a, Result<Output, String>> {
            let ok = Arc::clone(&self.0);
            Box::pin(async move {
                assert!(ctx.extensions.contains::<ModelSlot>());
                assert!(ctx.extensions.contains::<ToolCallAuthGate>());
                assert!(ctx.extensions.contains::<Arc<dyn TurnToolAuthorizer>>());
                assert_eq!(
                    ctx.extensions.get::<SystemPrompt>().as_deref().map(|s| s.0.as_str()),
                    Some("custom-sys")
                );
                let mut o1 = push_turn_directive(
                    Output::default(),
                    TurnDirective { retry: true, ..Default::default() },
                );
                o1.extensions.insert(StepDecision::fail(Some("boom".into())));
                let mut o2 = push_turn_directive(
                    Output::default(),
                    TurnDirective { compact: true, ..Default::default() },
                );
                o2.extensions.insert(StepDecision::retry(Some(10)));
                ctx.apply_output(o1, q).await?;
                ctx.apply_output(o2, q).await?;
                let dir = ctx.extensions.get::<TurnDirective>().expect("merged TurnDirective");
                assert!(dir.retry && dir.compact, "TurnDirective merger must preserve both flags");
                assert_eq!(
                    ctx.extensions.get::<StepDecision>().as_deref(),
                    Some(&StepDecision::fail(Some("boom".into()))),
                    "StepDecision merger must preserve higher-precedence Fail"
                );
                ok.store(true, Ordering::SeqCst);
                Ok(Output::default())
            })
        }
    }

    #[tokio::test]
    async fn replay_without_runtime_bridge_factory_installs_fallback_hooks() {
        let ran = Arc::new(AtomicBool::new(false));
        let mut ctx = Context::new();
        ctx.set_run_driver(Arc::new(ProbeDriver(Arc::clone(&ran))));
        let mut st = read_turn_state(&ctx);
        st.system_prompt = "custom-sys".into();
        write_turn_state(&mut ctx, st);

        let rep = replay_records(&mut ctx, &TapeHeader::default(), Vec::new(), None)
            .await
            .expect("replay succeeds");
        assert!(ran.load(Ordering::SeqCst));
        assert!(rep.mismatches.is_empty(), "{:?}", rep.mismatches);
    }
}

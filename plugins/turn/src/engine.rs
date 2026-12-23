//! Turn loop driver (`drive_turn_loop`, `step_ev`, `finish_turn`) and `PluginTurnDriver`.

use crate::config::{
    build_turn_error_payload, summarize_turn_error, TurnConfig, TurnErrorInfo,
    DEFAULT_ERROR_MAX_CHARS, MAX_STEP_DECISION_RETRIES, TURN_DONE_EVENT, TURN_ERROR_EVENT,
    TURN_START_EVENT, TURN_STATE_KEY,
};
use crate::contract;
use crate::policy::{self, TurnErrorGuardState, TurnRetry, TURN_ERROR_GUARD_KEY};
use crate::step::{
    emit_repaired_tool_traces, emit_tr, emit_tr_uncancelled, enter_park, match_wake_event,
    read_compaction_count, repair_unmatched_tool_calls_collect, reset_step_queue, resume_park,
    sleep_preemptible, step_model, step_tools, ParkedResume, TurnCursor, TurnOutcome,
};
use impromptu_core::{
    has_pending_event, matches_event_pattern, shutdown_sources, state_get, Context, Event,
    EventQueue, Output, PreemptReason, Preempted, RefFut, RunDriver,
};
use crate::{
    install_host_hooks, output_to_tool_text, ContextToolExt, ContextTurnExt, EventPartsExt,
    Message, StepDecision,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub(crate) struct PluginTurnDriver {
    pub cfg: TurnConfig,
    pub explicit_retries: bool,
}

impl RunDriver for PluginTurnDriver {
    fn run<'a>(&'a self, ctx: &'a mut Context, q: &'a EventQueue) -> RefFut<'a, Result<Output, String>> {
        let cfg = self.cfg.clone();
        let explicit = self.explicit_retries;
        Box::pin(async move {
            let (stop, bg) = ctx
                .take_run_scope()
                .unwrap_or_else(|| (ctx.cancel.child_token(), JoinSet::new()));
            drive_turn_loop(ctx, q.clone(), stop, bg, cfg, explicit).await
        })
    }
}

async fn finish_turn(
    ctx: &mut Context,
    t: &mut TurnCursor,
    outcome: TurnOutcome,
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    let num = t.num.unwrap();
    t.flush_partial_tool_results(ctx);
    let is_recoverable_failure = matches!(outcome, TurnOutcome::Failure(_));
    let (st, mut repair_reason, denied, mut res) = match outcome {
        TurnOutcome::Completed(txt) => ("completed", "completed".to_string(), None, Ok(txt)),
        TurnOutcome::Denied { plugin, reason, payload, message } => {
            let mut m = Message::user(&message);
            m.role = "model".into();
            ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(m));
            ("denied", reason.clone(), Some((plugin, reason, payload)), Err(message))
        }
        TurnOutcome::StepAborted(msg) => {
            let mut m = Message::user(&msg);
            m.role = "model".into();
            ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(m));
            ("error", msg.clone(), None, Err(msg))
        }
        TurnOutcome::Failure(msg) => ("error", msg.clone(), None, Err(msg)),
    };
    let suppressed = if st == "error" {
        let initial_text = match &res {
            Ok(s) | Err(s) => s.as_str(),
        };
        let summary = summarize_turn_error(initial_text, DEFAULT_ERROR_MAX_CHARS);
        let (consecutive_errors, suppressed) =
            if let Some(policy) = ctx.extensions.get::<TurnRetry>() {
                let live_state = ctx.state_fn();
                let raw = state_get(&live_state, TURN_ERROR_GUARD_KEY).await.ok().flatten();
                let mut preview = TurnErrorGuardState::from_value(raw.as_ref());
                let (cnt, sup) = preview.record_error(&summary, policy::now_epoch_ms(), &policy);
                (cnt.max(1), sup)
            } else {
                (1, false)
            };
        if !suppressed {
            let pl = build_turn_error_payload(TurnErrorInfo {
                turn: num,
                step: t.step,
                steps: t.step,
                summary: &summary,
                consecutive_errors,
                suppressed: false,
                source: &t.source,
                trigger_kind: &t.trigger_kind,
            });
            let te_res = ctx
                .dispatch_turn_event(Event::new(TURN_ERROR_EVENT, pl), num, &t.q, &t.stop)
                .await;
            if is_recoverable_failure && !ctx.turn_state().shutting_down && !ctx.shutting_down {
                if let Ok(dir) = te_res {
                    match dir.effective_decision() {
                        Some(StepDecision::Fail { reason: Some(r) }) => {
                            repair_reason = r.clone();
                            res = Err(r);
                        }
                        Some(StepDecision::Fail { reason: None }) | None => {}
                        Some(StepDecision::Park(park)) => {
                            enter_park(ctx, t, park, ParkedResume::TurnRetry).await;
                            return None;
                        }
                        Some(StepDecision::Retry { after_ms })
                            if t.turn_error_retries < MAX_STEP_DECISION_RETRIES =>
                        {
                            if let Err(pre) =
                                sleep_preemptible(ctx, &t.q, &t.stop, after_ms).await
                            {
                                return Some(pre);
                            }
                            t.turn_error_retries = t.turn_error_retries.saturating_add(1);
                            reset_step_queue(&t.q, true);
                            return None;
                        }
                        Some(StepDecision::Retry { .. }) => {}
                    }
                }
            }
        }
        Some(suppressed)
    } else {
        None
    };

    let _ = t.num.take();
    t.turn_error_retries = 0;
    t.reset_turn_guards(None);
    let text = match &res {
        Ok(s) | Err(s) => s.as_str(),
    };
    let mut td = json!({
        "turn": num, "step": t.step, "steps": t.step, "status": st,
        "final_text": text, "reply": text
    });
    if let Some(sup) = suppressed {
        td["error"] = json!(text);
        td["turn_error_dispatched"] = json!(true);
        td["suppressed"] = json!(sup);
    } else if res.is_err() {
        td["error"] = json!(text);
    }
    if let Some((plugin, reason, payload)) = denied {
        (td["plugin"], td["reason"], td["event"]) = (json!(plugin), json!(reason), payload);
    }
    let mut repaired = Vec::new();
    ctx.update_turn_state(|s| {
        repaired =
            repair_unmatched_tool_calls_collect(Arc::make_mut(&mut s.messages), &repair_reason);
        s.turns += 1;
    });
    if !repaired.is_empty() {
        emit_repaired_tool_traces(ctx, &t.q, num, &repaired).await;
    }
    let _ = ctx.dispatch_turn_event(Event::new(TURN_DONE_EVENT, td), num, &t.q, &t.stop).await;
    reset_step_queue(&t.q, false);
    t.step = 0;
    *out = res.map(Output::text);
    None
}

async fn step_steer_event(
    ctx: &mut Context,
    t: &mut TurnCursor,
    num: u64,
    mut ev: Event,
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    let mut trace_ev = ev.clone();
    let parts = ev.take_parts();
    let _ = trace_ev.take_parts();
    let trace_json = if parts.is_empty() {
        json!(&trace_ev)
    } else {
        let mut v = json!(&trace_ev);
        v["parts"] = json!(&parts);
        v
    };
    emit_tr(ctx, t, "event", json!({"mid_turn": true}), trace_json, 0).await;
    let txt = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
    if !txt.is_empty() {
        ctx.update_turn_state(|s| {
            Arc::make_mut(&mut s.messages).push(Message {
                parts: parts.clone(),
                ..Message::user(&txt)
            });
        });
    }
    let steer_ev = Event::new(contract::TURN_STEER_EVENT, ev.payload).with_parts(parts);
    if let Err((_, r)) = ctx.dispatch_turn_event(steer_ev, num, &t.q, &t.stop).await {
        return finish_turn(ctx, t, TurnOutcome::StepAborted(format!("[step aborted: {r}]")), out)
            .await;
    }
    if t.parked.as_ref().is_some_and(|p| {
        p.park.wake_on.iter().any(|pat| matches_event_pattern(pat, contract::TURN_STEER_EVENT))
    }) {
        if let Err(pre) = resume_park(ctx, t, "event", Some(contract::TURN_STEER_EVENT)).await {
            return Some(pre);
        }
    } else if t.parked.is_none() {
        reset_step_queue(&t.q, true);
    }
    None
}

async fn step_start_turn_event(
    ctx: &mut Context,
    t: &mut TurnCursor,
    mut ev: Event,
    bp: &str,
    bt: &[Value],
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    let turn_ok = triggers_turn(&ev);
    let cur_turn = ctx.turn_state().turns;
    emit_tr(ctx, t, "event", Value::Null, json!(&ev), 0).await;
    if let Err((p, r)) = ctx.dispatch_turn_event(ev.clone(), cur_turn, &t.q, &t.stop).await {
        if turn_ok {
            let next_turn = ctx.turn_state().turns + 1;
            let td = json!({
                "turn": next_turn, "step": t.step, "steps": t.step,
                "status": "denied", "event": &ev.kind, "plugin": p, "reason": r,
                "payload": &ev.payload
            });
            let _ = ctx
                .dispatch_turn_event(Event::new(TURN_DONE_EVENT, td), next_turn, &t.q, &t.stop)
                .await;
        }
        return None;
    }
    let text = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
    if ctx.shutting_down || ctx.turn_state().shutting_down || text.is_empty() || !turn_ok {
        return None;
    }
    ctx.emit_router().reset_depth();
    let num = ctx.turn_state().turns + 1;
    (t.num, t.step, t.text) = (Some(num), 0, String::new());
    t.reset_turn_guards(read_compaction_count(ctx).await);
    let turn_tools = ctx.pinned_wire_tool_specs().map_or_else(|| bt.to_vec(), |p| (*p).clone());
    ctx.update_turn_state(|s| {
        s.system_prompt = bp.into();
        s.tool_specs = turn_tools;
    });
    let names: Vec<_> = bt.iter().filter_map(|s| s["name"].as_str()).collect();
    emit_tr(ctx, t, "config", json!({"turn": num}), json!({"prompt": bp, "tools": names}), 0).await;
    let src = ev.payload["source"].as_str().unwrap_or(&ev.kind).to_string();
    (t.source, t.trigger_kind) = (src.clone(), ev.kind.clone());
    let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned());
    let ts_pl = json!({
        "turn": num, "trigger_kind": &ev.kind, "source": src, "user_input": &text, "cwd": cwd
    });
    let ts = ctx
        .dispatch_turn_event(Event::new(TURN_START_EVENT, ts_pl), num, &t.q, &t.stop)
        .await;
    if ts.is_ok() {
        ctx.apply_tool_policy_now();
    }
    // Re-baseline after `turn.start` in case a plugin hydrated persisted compaction state on start.
    t.reset_turn_guards(read_compaction_count(ctx).await);
    let trig = json!(&ev);
    let parts = ev.take_parts();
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
    if let Err((p, r)) = ts {
        return finish_turn(
            ctx,
            t,
            TurnOutcome::Denied {
                plugin: p,
                message: format!("[turn denied: {r}]"),
                reason: r,
                payload: trig,
            },
            out,
        )
        .await;
    }
    reset_step_queue(&t.q, true);
    None
}

async fn step_ev(
    ctx: &mut Context,
    t: &mut TurnCursor,
    (cfg, explicit_retries): (&TurnConfig, bool),
    ev: Event,
    bp: &str,
    bt: &[Value],
    out: &mut Result<Output, String>,
) -> Option<Preempted> {
    match (ev.kind.as_str(), t.num) {
        ("interrupt", Some(_)) => {
            Some(Preempted::from_reason(PreemptReason::Interrupt(ev.payload)))
        }
        ("interrupt", None) => None,
        ("shutdown", _) => {
            ctx.update_turn_state(|s| s.shutting_down = true);
            if ev.payload["force"] == true {
                return Some(Preempted {
                    reason: PreemptReason::ForceShutdown,
                    mid_turn_event: t.num.is_some().then(|| Box::new(ev)),
                });
            }
            if t.num.is_some() {
                emit_tr(ctx, t, "event", json!({"mid_turn": true}), json!(&ev), 0).await;
                return finish_turn(ctx, t, TurnOutcome::Completed(t.text.clone()), out).await;
            }
            None
        }
        (contract::MODEL_CALL_EVENT, Some(_)) => match step_model(ctx, t, cfg, explicit_retries).await {
            Err(h) => Some(h),
            Ok(Some(outcome)) => finish_turn(ctx, t, outcome, out).await,
            Ok(None) => None,
        },
        (contract::TOOL_EXEC_EVENT, Some(_)) => {
            let calls = serde_json::from_value(ev.payload).unwrap_or_default();
            match step_tools(ctx, t, cfg, calls).await {
                Err(h) => Some(h),
                Ok(Some(outcome)) => finish_turn(ctx, t, outcome, out).await,
                Ok(None) => None,
            }
        }
        (contract::TURN_STEER_EVENT, Some(num)) if !is_non_turn(&ev) => {
            step_steer_event(ctx, t, num, ev, out).await
        }
        (_, Some(num)) => {
            let wake_kind =
                t.parked.as_ref().and_then(|p| p.matched_wake(&ev)).map(str::to_string);
            emit_tr(ctx, t, "event", json!({"mid_turn": true}), json!(&ev), 0).await;
            if ctx.dispatch_turn_event(ev, num, &t.q, &t.stop).await.is_ok() {
                if let Some(ref wk) = wake_kind {
                    if let Err(pre) = resume_park(ctx, t, "event", Some(wk)).await {
                        return Some(pre);
                    }
                }
            }
            None
        }
        (_, None) => step_start_turn_event(ctx, t, ev, bp, bt, out).await,
    }
}

fn is_non_turn(ev: &Event) -> bool {
    crate::event_is_non_turn(ev)
}

fn triggers_turn(ev: &Event) -> bool {
    crate::event_triggers_turn(ev)
}

/// Drive the turn loop on `ctx`: bare `Turn` makes a single attempt per step unless a
/// `model.error` policy callback (such as `TurnRetry` or `compaction`) explicitly returns
/// `retry = true`, bounded by `TurnRetry.max_model_retries` / `TurnConfig::default()`.
pub async fn run_turn_loop(ctx: &mut Context) -> Result<Output, String> {
    run_turn_loop_inner(ctx, TurnConfig::default(), false).await
}

/// Drive the turn loop on `ctx` using explicit `cfg` (spawning background `ctx.sources` and
/// dispatching `app.start` / `app.shutdown`).
pub async fn run_turn_loop_with(ctx: &mut Context, cfg: TurnConfig) -> Result<Output, String> {
    run_turn_loop_inner(ctx, cfg, true).await
}

async fn run_turn_loop_inner(
    ctx: &mut Context,
    cfg: TurnConfig,
    explicit_retries: bool,
) -> Result<Output, String> {
    install_host_hooks(ctx);
    let prev = ctx.run_driver();
    ctx.set_run_driver(Arc::new(PluginTurnDriver { cfg, explicit_retries }));
    let res = ctx.run().await;
    ctx.set_run_driver_opt(prev);
    res
}

fn resolve_seed_turn_config(ctx: &Context, cfg: &TurnConfig, explicit_retries: bool) -> TurnConfig {
    let mut out = cfg.clone();
    if !explicit_retries {
        // Default single-attempt (`0`) when `TurnRetry` is not installed; preserves a recorded
        // `turn.max_model_retries` restored by `impromptu_tape::replay` on a fresh `Context`.
        out.max_model_retries = match ctx.extensions.get::<TurnRetry>() {
            Some(rp) => rp.max_model_retries,
            None => ctx
                .turn_state()
                .plugin_state
                .get(TURN_STATE_KEY)
                .and_then(|v| v.get("max_model_retries"))
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
        };
    }
    out
}

async fn compute_turn_backoff_deadline(
    ctx: &Context,
    in_turn: bool,
    has_pending_turn: bool,
    bg_empty: bool,
) -> Option<Instant> {
    if in_turn || (!has_pending_turn && bg_empty) || ctx.extensions.get::<TurnRetry>().is_none() {
        return None;
    }
    let live_state = ctx.state_fn();
    let raw = state_get(&live_state, TURN_ERROR_GUARD_KEY).await.ok().flatten();
    let guard = TurnErrorGuardState::from_value(raw.as_ref());
    let now_ms = policy::now_epoch_ms();
    guard
        .backoff_until_ms
        .filter(|&until| until > now_ms)
        .map(|until| Instant::now() + Duration::from_millis(until - now_ms))
}

async fn await_next_turn_event(
    ctx: &Context,
    t: &TurnCursor,
    bg: &mut JoinSet<()>,
    park_wake: &Option<(Vec<String>, Option<Instant>)>,
    backoff_deadline: Option<Instant>,
    has_pending_turn: bool,
) -> Result<Option<Event>, Option<PreemptReason>> {
    let in_turn = t.num.is_some();
    let unbounded_park = park_wake.as_ref().is_some_and(|(_, dl)| dl.is_none());
    let park_accept_eof_shutdown = park_wake.as_ref().is_some_and(|(wake_on, dl)| {
        dl.is_none()
            && bg.is_empty()
            && !has_pending_event(&t.q, |e| {
                e.kind == "interrupt"
                    || (e.kind == contract::TURN_STEER_EVENT && e.priority > 0)
                    || match_wake_event(wake_on, e).is_some()
            })
    });
    let has_tools = in_turn
        && park_wake.is_none()
        && has_pending_event(&t.q, |e| e.kind == contract::TOOL_EXEC_EVENT);
    let want = |e: &Event| {
        if let Some((ref wake_on, _)) = park_wake {
            return e.kind == "interrupt"
                || (e.kind == "shutdown"
                    && (e.priority > 0 || e.payload["force"] == true || park_accept_eof_shutdown))
                || (e.kind == contract::TURN_STEER_EVENT && e.priority > 0)
                || match_wake_event(wake_on, e).is_some()
                || (is_non_turn(e)
                    && !matches!(
                        e.kind.as_str(),
                        "shutdown" | contract::MODEL_CALL_EVENT | contract::TOOL_EXEC_EVENT
                    ));
        }
        if backoff_deadline.is_some() {
            return e.kind == "shutdown" || e.kind == "interrupt" || !triggers_turn(e);
        }
        !in_turn
            || matches!(e.kind.as_str(), contract::TOOL_EXEC_EVENT | "interrupt")
            || (is_non_turn(e)
                && !matches!(e.kind.as_str(), "shutdown" | contract::MODEL_CALL_EVENT))
            || (!has_tools
                && (e.kind == contract::MODEL_CALL_EVENT
                    || (e.kind == contract::TURN_STEER_EVENT && e.priority > 0)))
            || (e.kind == "shutdown" && (e.priority > 0 || e.payload["force"] == true))
    };
    if let Some((_, Some(dl))) = park_wake {
        return match tokio::time::timeout_at(*dl, ctx.await_queue_event(&t.q, &t.stop, None, want))
            .await
        {
            Ok(Ok(ev)) => Ok(ev),
            Ok(Err(r)) => Err(Some(r)),
            Err(_) => Err(None), // park timeout sentinel
        };
    }
    if let Some(dl) = backoff_deadline {
        let bg_opt = (!has_pending_turn).then_some(bg);
        return match tokio::time::timeout_at(dl, ctx.await_queue_event(&t.q, &t.stop, bg_opt, want))
            .await
        {
            Ok(Ok(ev)) => Ok(ev),
            Ok(Err(r)) => Err(Some(r)),
            Err(_) => Ok(None),
        };
    }
    let bg_opt = (!in_turn || (unbounded_park && !bg.is_empty())).then_some(bg);
    ctx.await_queue_event(&t.q, &t.stop, bg_opt, want).await.map_err(Some)
}

async fn handle_preemption(
    ctx: &mut Context,
    t: &mut TurnCursor,
    pre: Preempted,
    outcome: &mut Result<Output, String>,
) -> bool {
    let trace_seq = t.num.unwrap_or_else(|| ctx.turn_state().turns);
    if let Some(ev) = pre.mid_turn_event {
        emit_tr_uncancelled(ctx, &t.q, trace_seq, "event", json!({"mid_turn": true}), json!(&ev))
            .await;
    }
    reset_step_queue(&t.q, false);
    t.flush_partial_tool_results(ctx);
    let status_reason = pre.reason.status_reason().to_string();
    let mut repaired = Vec::new();
    ctx.update_turn_state(|s| {
        repaired =
            repair_unmatched_tool_calls_collect(Arc::make_mut(&mut s.messages), &status_reason);
        if pre.reason == PreemptReason::ForceShutdown {
            s.shutting_down = true;
        }
    });
    if !repaired.is_empty() {
        emit_repaired_tool_traces(ctx, &t.q, trace_seq, &repaired).await;
    }
    if let Some(num) = t.num.take() {
        let mut td = json!({
            "turn": num,
            "step": t.step,
            "steps": t.step,
            "status": "preempted",
            "reason": pre.reason.status_reason(),
            "force_stop": pre.reason.is_force_stop()
        });
        if let Some(p) = pre.reason.interrupt_payload() {
            td["interrupt"] = p.clone();
        }
        let uncancelled;
        let td_stop = if pre.reason.is_force_stop() {
            uncancelled = CancellationToken::new();
            &uncancelled
        } else {
            &t.stop
        };
        let _ = ctx.dispatch_turn_event(Event::new(TURN_DONE_EVENT, td), num, &t.q, td_stop).await;
        t.step = 0;
        t.turn_error_retries = 0;
        t.reset_turn_guards(None);
    }
    if let Some(r) = pre.reason.halt_error() {
        if pre.reason == PreemptReason::ForceShutdown {
            ctx.update_turn_state(|s| s.shutting_down = true);
        }
        *outcome = Err(r.into());
        return true;
    }
    false
}

async fn handle_idle_or_orphaned_park(
    ctx: &mut Context,
    t: &mut TurnCursor,
    park_wake: &Option<(Vec<String>, Option<Instant>)>,
    outcome: &mut Result<Output, String>,
) -> Option<Preempted> {
    let unbounded_park = park_wake.as_ref().is_some_and(|(_, dl)| dl.is_none());
    if unbounded_park {
        let has_wake_or_shutdown = park_wake.as_ref().is_some_and(|(wake_on, _)| {
            has_pending_event(&t.q, |e| {
                e.kind == "shutdown"
                    || e.kind == "interrupt"
                    || (e.kind == contract::TURN_STEER_EVENT && e.priority > 0)
                    || match_wake_event(wake_on, e).is_some()
            })
        });
        if has_wake_or_shutdown {
            return None;
        }
        ctx.update_turn_state(|s| s.shutting_down = true);
        let reason = t
            .parked
            .as_ref()
            .map(|p| p.park.reason.clone())
            .unwrap_or_else(|| "parked".into());
        return finish_turn(
            ctx,
            t,
            TurnOutcome::Failure(format!("[turn parked with no active wake source: {reason}]")),
            outcome,
        )
        .await;
    }
    if !has_pending_event(&t.q, |e| {
        !matches!(e.kind.as_str(), "shutdown" | "interrupt") && triggers_turn(e)
    }) {
        ctx.update_turn_state(|s| s.shutting_down = true);
    }
    None
}

async fn drive_turn_loop(
    ctx: &mut Context,
    q: EventQueue,
    stop: CancellationToken,
    mut bg: JoinSet<()>,
    cfg: TurnConfig,
    explicit_retries: bool,
) -> Result<Output, String> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    install_host_hooks(ctx);
    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let rid = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut t = TurnCursor {
        q,
        stop,
        num: None,
        step: 0,
        text: String::new(),
        source: String::new(),
        trigger_kind: String::new(),
        parked: None,
        resume_model: None,
        resume_tools: None,
        turn_error_retries: 0,
        compactions_in_turn: 0,
        compactions_since_progress: 0,
        last_seen_compaction_count: None,
        file_writes_in_turn: 0,
        steps_since_write: 0,
        last_tool_batch_sig: None,
        identical_tool_streak: 0,
    };
    let bt = ctx.base_tool_specs();
    let initial_tools = ctx.pinned_wire_tool_specs().map_or_else(|| bt.clone(), |p| (*p).clone());
    let sys0 = ctx.system_prompt();
    ctx.update_turn_state(|s| {
        s.shutting_down = false;
        s.system_prompt = sys0;
        s.tool_specs = initial_tools;
    });
    if let Err((plugin, reason)) = ctx
        .dispatch_turn_event(
            Event::new("app.start", json!({"runtime_id": rid, "base_tools": bt})),
            0,
            &t.q,
            &t.stop,
        )
        .await
    {
        let msg = format!("app.start failed ({plugin}): {reason}");
        eprintln!("[turn] {msg}");
        return Err(msg);
    }
    let after_start = ctx.turn_state();
    ctx.set_system_prompt(after_start.system_prompt.clone());
    let (bp, bt) = (after_start.system_prompt, after_start.tool_specs);
    ctx.spawn_sources(&t.q, &t.stop, &mut bg);
    let mut outcome = Ok(Output::default());
    while !(ctx.shutting_down || ctx.turn_state().shutting_down) || t.num.is_some() {
        let in_turn = t.num.is_some();
        let park_wake = t.parked.as_ref().map(|p| (p.park.wake_on.clone(), p.deadline));
        let unbounded_park = park_wake.as_ref().is_some_and(|(_, dl)| dl.is_none());
        if !in_turn || unbounded_park {
            while bg.try_join_next().is_some() {}
        }
        let has_pending_turn = !in_turn
            && has_pending_event(&t.q, |e| {
                !matches!(e.kind.as_str(), "shutdown" | "interrupt") && triggers_turn(e)
            });
        let backoff_deadline =
            compute_turn_backoff_deadline(ctx, in_turn, has_pending_turn, bg.is_empty()).await;
        let awaited = await_next_turn_event(
            ctx,
            &t,
            &mut bg,
            &park_wake,
            backoff_deadline,
            has_pending_turn,
        )
        .await;
        if backoff_deadline.is_some() && matches!(awaited, Ok(None)) {
            continue;
        }
        let preempt = match awaited {
            Err(None) => resume_park(ctx, &mut t, "timeout", None).await.err(),
            Err(Some(reason)) => Some(Preempted::from_reason(reason)),
            Ok(None) => handle_idle_or_orphaned_park(ctx, &mut t, &park_wake, &mut outcome).await,
            Ok(Some(ev)) => {
                let seed_cfg = resolve_seed_turn_config(ctx, &cfg, explicit_retries);
                step_ev(ctx, &mut t, (&seed_cfg, explicit_retries), ev, &bp, &bt, &mut outcome)
                    .await
            }
        };
        if let Some(pre) = preempt {
            if handle_preemption(ctx, &mut t, pre, &mut outcome).await {
                break;
            }
        }
    }
    shutdown_sources(&t.stop, &mut bg).await;
    let final_turns = ctx.turn_state().turns;
    let _ = ctx
        .dispatch_turn_event(
            Event::new("app.shutdown", json!({"runtime_id": rid})),
            final_turns,
            &t.q,
            &CancellationToken::new(),
        )
        .await;
    outcome
}

/// Queue one prompt + graceful shutdown onto `ctx` and run a single turn via [`run_turn_loop`].
pub async fn run_single_turn_prompt(
    ctx: &mut Context,
    prompt: impl Into<String>,
) -> Result<String, String> {
    let q = ctx.event_queue.get_or_insert_with(EventQueue::default).clone();
    q.push(Event::new("external", json!({"source": "cli", "text": prompt.into()})));
    q.push(Event::new("shutdown", Value::Null));
    let out = run_turn_loop(ctx).await?;
    Ok(output_to_tool_text(out.value))
}

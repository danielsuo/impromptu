//! Tool metadata extensions ([`FuncToolExt`], [`ContextToolExt`]), authorization hooks, and
//! parallel checked tool execution over [`impromptu_core::tool`].

pub(crate) use impromptu_core::agent::model::ensure_tool_call_auth_gate;
use impromptu_core::agent::model::authorized_turn_tool_names;
pub use impromptu_core::agent::{
    DefaultTurnTaintAuthorizer as DefaultTaintAuthorizer, TurnToolAuthorizer as ToolAuthorizer,
};
pub use impromptu_core::tool::{
    allows_tool_patterns, check_shared_turn_tool_call, check_shared_turn_tool_call_in_ctx,
    classify_turn_store_trust, cross_store_read_one_way_reason, cross_store_read_source,
    cross_store_read_source_for_outcome, cross_store_read_source_from_value,
    current_tool_auth_context, filter_shared_turn_tool_names_for_specs, glob_match,
    is_cross_store_one_way_confirmed, is_shared_turn_tool_allowed,
    is_shared_turn_tool_allowed_in_ctx, mark_cross_store_one_way_confirmed,
    merge_cross_store_read_taint, parse_null_default, scope_tool_auth_context,
    scope_tool_auth_context_sync, sort_tool_specs, tool_decl_from_func, tool_spec_from_func,
    ContainerBackend, ContainerTarget, FuncToolExt, LexicalPathGuard, PathGuard, RemoteSpec,
    RemoteSshSpec, RolePolicyHook, RoleToolFilter, SpillPolicy, SpillRef, SpillSink, ToolAuthState,
    ToolCallAuthGate, ToolInvocation, ToolOutcome, ToolOutputDirective, ToolReplaySafety, ToolSpec,
    TurnStoreTrust, WatchdogConfig, META_DOOR, META_REPLAY_SAFETY, META_STREAM_COALESCE,
    META_TOOL_SCHEMA, META_UI_RENDERER, TRUSTED_SHARED_EXECUTION_APPROVAL,
};
use crate::install_host_hooks;
use crate::turn::{
    mark_tool_specs_explicit, merge_core_tool_auth_specs, output_to_tool_text,
    record_explicit_tool_name, ContextTurnExt, DoorClass, OutputTurnExt, StatePatch, ToolCall,
    ToolResult, TurnState,
};
use impromptu_core::tool::{
    scope_cross_store_one_way_confirmed, scope_tool_call_turn, taint_value_is_full,
    POLICY_TAINT_STATE_KEY,
};
use impromptu_core::{
    lock_or_recover, Context, Event, EventQueue, Func, Input, Output, Preempted, RefFut,
    TraceRecord,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct NestedSideEffectsInner {
    tainted: bool,
    state_patch: BTreeMap<String, Option<Value>>,
    emit: Vec<Event>,
}

/// Side-effect accumulator attached to child tool snapshots during
/// [`ContextToolExt::invoke_tools_checked`] so nested tool executions propagate monotonic
/// `tainted`, `state_patch`, and emitted events even when the outer tool errors or is cancelled.
#[derive(Default)]
pub struct NestedSideEffects {
    inner: Mutex<NestedSideEffectsInner>,
}

impl NestedSideEffects {
    pub fn record(
        &self,
        tainted: bool,
        state_patch: BTreeMap<String, Option<Value>>,
        emit: Vec<Event>,
    ) {
        let mut g = lock_or_recover(&self.inner);
        g.tainted |= tainted;
        for (k, v) in state_patch {
            if k == POLICY_TAINT_STATE_KEY {
                let merged = merge_nested_policy_taint(g.state_patch.get(&k).and_then(Option::as_ref), v);
                g.state_patch.insert(k, merged);
            } else {
                g.state_patch.insert(k, v);
            }
        }
        g.emit.extend(emit);
    }

    pub fn take_as_output(&self) -> Option<Output> {
        let mut g = lock_or_recover(&self.inner);
        let tainted = std::mem::take(&mut g.tainted);
        let state_patch = std::mem::take(&mut g.state_patch);
        let emit = std::mem::take(&mut g.emit);
        if !tainted && state_patch.is_empty() && emit.is_empty() {
            return None;
        }
        let mut out = Output { state_patch, emit, ..Default::default() };
        if tainted {
            out = out.with_patch(StatePatch { tainted: Some(true), ..Default::default() });
        }
        Some(out)
    }
}

/// Optional tool `ui_renderer` resolver hook stored in [`Context::extensions`].
pub trait UiRendererHook: Send + Sync {
    fn resolve<'a>(
        &self,
        name: &str,
        declared: Option<&str>,
        lookup: &mut dyn FnMut(&str) -> Option<&'a str>,
    ) -> Option<String>;
}

/// Intersects `base` (or all candidate tools from `doors` and `state.tool_specs` when `None`) with
/// the shared-Store allowlist whenever `ctx`'s active turn is host-clamped.
pub fn filter_shared_turn_tool_names(
    ctx: &Context,
    state: &TurnState,
    doors: &BTreeMap<String, DoorClass>,
    base: Option<Vec<String>>,
) -> Option<Vec<String>> {
    filter_shared_turn_tool_names_for_specs(ctx, &state.tool_specs, doors, base)
}

fn merge_nested_policy_taint(prev: Option<&Value>, next: Option<Value>) -> Option<Value> {
    let Some(prev_val) = prev else {
        return next;
    };
    let prev_full = taint_value_is_full(prev_val);
    let prev_cs = prev_val.get("cross_store_read").and_then(Value::as_bool) == Some(true);
    if !prev_full && !prev_cs {
        return next;
    }
    let mut obj = match next {
        Some(Value::Object(m)) => m,
        Some(ref v) if taint_value_is_full(v) => {
            let mut m = serde_json::Map::new();
            m.insert("tainted".into(), Value::Bool(true));
            m
        }
        _ => serde_json::Map::new(),
    };
    if prev_full {
        obj.insert("tainted".into(), Value::Bool(true));
    }
    if prev_cs && obj.get("cross_store_read").and_then(Value::as_bool) != Some(true) {
        obj.insert("cross_store_read".into(), Value::Bool(true));
        if let Some(src) = prev_val.get("source") {
            obj.entry("source".to_string()).or_insert_with(|| src.clone());
        }
        if let Some(turn) = prev_val.get("turn") {
            obj.entry("turn".to_string()).or_insert_with(|| turn.clone());
        }
    }
    Some(Value::Object(obj))
}

/// Returns the active cross-store read taint source recorded in `state.plugin_state`, if any.
pub fn cross_store_read_taint_source(state: &TurnState, active_turn: Option<u64>) -> Option<String> {
    cross_store_read_source_from_value(
        state.plugin_state.get(POLICY_TAINT_STATE_KEY),
        active_turn,
        state.turns,
    )
}

/// Tool registration, policy enforcement, and parallel checked execution.
pub trait ContextToolExt {
    fn tool(&mut self, func: Func) -> &mut Self;
    fn tool_doors(&self) -> BTreeMap<String, DoorClass>;
    fn tool_replay_safety(&self, name: &str) -> ToolReplaySafety;
    fn tool_replay_safeties(&self) -> BTreeMap<String, ToolReplaySafety>;
    fn tool_registry_entries(&self) -> BTreeMap<String, (DoorClass, ToolReplaySafety)>;
    fn base_tool_specs(&self) -> Vec<Value>;
    fn authorized_tool_names(&self) -> Option<Vec<String>>;
    fn visible_tool_names(&self) -> Option<Vec<String>>;
    fn apply_tool_policy_now(&mut self);
    fn take_nested_effects(&mut self) -> Option<Arc<NestedSideEffects>>;
    fn invoke_tools_checked<'a>(
        &'a mut self,
        calls: Vec<ToolCall>,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<Vec<ToolResult>, Preempted>>;
    fn invoke_tool_checked<'a>(
        &'a mut self,
        call: ToolCall,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<ToolResult, Preempted>>;
}

impl ContextToolExt for Context {
    fn tool(&mut self, func: Func) -> &mut Self {
        install_host_hooks(self);
        if let Some(spec) = func.tool_schema().filter(|_| !func.name.is_empty()).cloned() {
            let fname = func.name.clone();
            self.funcs.retain(|f| !f.is_tool() || f.name != fname);
            let mut st = self.extensions.get::<TurnState>().map(|s| (*s).clone()).unwrap_or_default();
            merge_core_tool_auth_specs(self, &mut st);
            st.tool_specs.retain(|v| v["name"].as_str() != Some(fname.as_str()));
            st.tool_specs.push(spec);
            sort_tool_specs(&mut st.tool_specs);
            self.extensions.insert(impromptu_core::agent::model::TurnTranscriptSnapshot {
                messages: Arc::clone(&st.messages),
                tool_specs: Arc::new(st.tool_specs.clone()),
            });
            self.extensions.insert(st);
            self.func(func);
            let mut auth_st = impromptu_core::tool::ContextToolExt::tool_auth_state(self);
            auth_st.tool_specs = ContextToolExt::base_tool_specs(self);
            impromptu_core::tool::ContextToolExt::set_tool_auth_state(self, auth_st);
            record_explicit_tool_name(self, &fname);
            return self;
        }
        self.func(func)
    }

    fn tool_doors(&self) -> BTreeMap<String, DoorClass> {
        self.funcs
            .iter()
            .filter(|f| f.is_tool() && !f.name.is_empty())
            .map(|f| (f.name.clone(), f.door()))
            .collect()
    }

    fn tool_replay_safety(&self, name: &str) -> ToolReplaySafety {
        self.funcs
            .iter()
            .find(|f| f.is_tool() && f.name == name)
            .map_or(ToolReplaySafety::Unsafe, FuncToolExt::replay_safety)
    }

    fn tool_replay_safeties(&self) -> BTreeMap<String, ToolReplaySafety> {
        self.funcs
            .iter()
            .filter(|f| f.is_tool() && !f.name.is_empty())
            .map(|f| (f.name.clone(), f.replay_safety()))
            .collect()
    }

    fn tool_registry_entries(&self) -> BTreeMap<String, (DoorClass, ToolReplaySafety)> {
        self.funcs
            .iter()
            .filter(|f| f.is_tool() && !f.name.is_empty())
            .map(|f| (f.name.clone(), (f.door(), f.replay_safety())))
            .collect()
    }

    fn base_tool_specs(&self) -> Vec<Value> {
        let mut specs: Vec<Value> =
            self.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
        sort_tool_specs(&mut specs);
        specs
    }

    fn authorized_tool_names(&self) -> Option<Vec<String>> {
        authorized_turn_tool_names(self)
    }

    fn visible_tool_names(&self) -> Option<Vec<String>> {
        let doors = self.tool_doors();
        let st = self.turn_state();
        if let Some(auth) = self.extensions.get::<Arc<dyn ToolAuthorizer>>() {
            let snap = self.light_snapshot(&self.cancel);
            let base =
                scope_tool_auth_context_sync(snap, || auth.filter_visible_tool_names(&st, &doors));
            filter_shared_turn_tool_names(self, &st, &doors, base)
        } else {
            self.authorized_tool_names()
        }
    }

    fn apply_tool_policy_now(&mut self) {
        let clamped = classify_turn_store_trust(&self.trusted()).is_host_clamped();
        if self.turn_state().preserve_wire_tool_specs && !clamped {
            return;
        }
        if let Some(allow) = self.visible_tool_names() {
            self.update_turn_state(|st| {
                st.apply_patch(StatePatch { allow_tools: Some(allow), ..Default::default() });
            });
            mark_tool_specs_explicit(self);
        }
    }

    fn take_nested_effects(&mut self) -> Option<Arc<NestedSideEffects>> {
        self.extensions.remove::<Arc<NestedSideEffects>>().map(|e| Arc::clone(&*e))
    }

    fn invoke_tools_checked<'a>(
        &'a mut self,
        calls: Vec<ToolCall>,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<Vec<ToolResult>, Preempted>> {
        Box::pin(async move {
            install_host_hooks(self);
            if !self.has_state() {
                self.enable_memory_state();
            }
            if calls.is_empty() {
                self.race_preempt(q, stop, std::future::ready(())).await?;
                return Ok(Vec::new());
            }
            // Run Read/TwoWay (and unknown tools, which default to TwoWay in
            // authorize_and_prepare_tool) concurrently first, then authorize and run each
            // OneWay call sequentially in declaration order so Phase 1 taint, state patches,
            // and cancellations take effect before any irreversible call starts.
            let total = calls.len();
            let (mut concurrent, mut one_way) = (Vec::new(), Vec::new());
            for (idx, call) in calls.into_iter().enumerate() {
                if registered_tool_door(self, &call.name) == Some(DoorClass::OneWay) {
                    one_way.push((idx, call));
                } else {
                    concurrent.push((idx, call));
                }
            }
            let mut results: Vec<Option<ToolResult>> = vec![None; total];
            if !concurrent.is_empty() {
                for (orig_idx, res) in
                    run_tool_stage(self, concurrent, turn, step, q, stop).await?
                {
                    results[orig_idx] = Some(res);
                }
            }
            for item in one_way {
                self.race_preempt(q, stop, std::future::ready(())).await?;
                for (orig_idx, res) in
                    run_tool_stage(self, vec![item], turn, step, q, stop).await?
                {
                    results[orig_idx] = Some(res);
                }
            }
            Ok(results
                .into_iter()
                .map(|r| r.expect("every tool call slot finalized in its stage"))
                .collect())
        })
    }

    fn invoke_tool_checked<'a>(
        &'a mut self,
        call: ToolCall,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<ToolResult, Preempted>> {
        Box::pin(async move {
            let mut results = self.invoke_tools_checked(vec![call], turn, step, q, stop).await?;
            Ok(results.pop().expect("single tool invocation yields one ToolResult"))
        })
    }
}

type ToolSlot = (u64, Result<Output, String>, bool, Option<String>);
type ToolJoinItem = (usize, u64, Result<Output, String>, Option<String>);

struct ToolInvokeBatch<'a> {
    q: &'a EventQueue,
    stop: &'a CancellationToken,
    nested_effects: &'a Arc<NestedSideEffects>,
    set: &'a mut JoinSet<ToolJoinItem>,
}

fn resolve_call_ui_renderer(ctx: &Context, name: &str, declared_ui: Option<&str>) -> Option<String> {
    if let Some(ui_hook) = ctx.extensions.get::<Arc<dyn UiRendererHook>>() {
        let mut lookup = |target: &str| {
            ctx.funcs
                .iter()
                .find(|f| f.is_tool() && f.name == target)
                .and_then(FuncToolExt::ui_renderer)
        };
        ui_hook.resolve(name, declared_ui, &mut lookup)
    } else {
        declared_ui.map(str::to_string)
    }
}

async fn run_tool_stage(
    ctx: &mut Context,
    stage: Vec<(usize, ToolCall)>,
    turn: u64,
    step: u64,
    q: &EventQueue,
    stop: &CancellationToken,
) -> Result<Vec<(usize, ToolResult)>, Preempted> {
    let mut slots: Vec<Option<ToolSlot>> = vec![None; stage.len()];
    let mut spawned = vec![false; stage.len()];
    let mut set = JoinSet::new();
    let mut panicked = false;
    let nested_effects = Arc::new(NestedSideEffects::default());
    let mut prep_preempt = None;
    {
        let mut batch = ToolInvokeBatch { q, stop, nested_effects: &nested_effects, set: &mut set };
        for (slot_idx, (_, call)) in stage.iter().enumerate() {
            match authorize_and_prepare_tool(ctx, slot_idx, call, turn, &mut batch).await {
                Ok(Some(slot)) => slots[slot_idx] = Some(slot),
                Ok(None) => spawned[slot_idx] = true,
                Err(pre) => {
                    prep_preempt = Some(pre);
                    break;
                }
            }
        }
    }
    let join_outcome: Result<(), Preempted> = match prep_preempt {
        Some(pre) => Err(pre),
        None => {
            async {
                while let Some(res) = ctx.race_preempt(q, stop, set.join_next()).await? {
                    match res {
                        Ok((i, ms, o, ui)) => slots[i] = Some((ms, o, false, ui)),
                        Err(e) if e.is_panic() => panicked = true,
                        _ => {}
                    }
                }
                Ok(())
            }
            .await
        }
    };
    if join_outcome.is_err() {
        set.abort_all();
    }
    if let Some(mut eff) = nested_effects.take_as_output() {
        if let Some(next_taint) = eff.state_patch.remove(POLICY_TAINT_STATE_KEY) {
            let prev_taint = ctx.plugin_state_get(POLICY_TAINT_STATE_KEY);
            let merged = merge_nested_policy_taint(prev_taint.as_ref(), next_taint);
            eff.state_patch.insert(POLICY_TAINT_STATE_KEY.to_string(), merged);
        }
        let _ = ctx.apply_turn_output(eff, q).await;
    }
    if let Err(pre) = join_outcome {
        for (((_, call), slot), was_spawned) in stage.iter().zip(&slots).zip(&spawned) {
            if *was_spawned && !matches!(slot, Some((_, _, true, _))) {
                let door = registered_tool_door(ctx, &call.name);
                let ok = matches!(slot, Some((_, Ok(_), false, _)));
                if let Some(src) =
                    cross_store_read_source_for_outcome(ctx, &call.name, door, &call.args, ok)
                {
                    record_cross_store_read_taint(ctx, &src, turn).await;
                }
            }
        }
        return Err(pre);
    }
    let cerr = if panicked { "tool worker panicked" } else { "tool task cancelled" };
    let mut results = Vec::with_capacity(stage.len());
    for (slot_idx, (orig_idx, call)) in stage.into_iter().enumerate() {
        let slot = slots[slot_idx].take().unwrap_or((0, Err(cerr.into()), false, None));
        results.push((orig_idx, finalize_tool_slot(ctx, call, slot, turn, step, q, stop).await));
    }
    Ok(results)
}

async fn authorize_and_prepare_tool(
    ctx: &mut Context,
    idx: usize,
    call: &ToolCall,
    turn: u64,
    batch: &mut ToolInvokeBatch<'_>,
) -> Result<Option<ToolSlot>, Preempted> {
    let found = ctx.funcs.iter().find(|f| f.is_tool() && f.name == call.name).cloned();
    let door = found.as_ref().map_or(DoorClass::TwoWay, FuncToolExt::door);
    let ui_renderer =
        resolve_call_ui_renderer(ctx, &call.name, found.as_ref().and_then(FuncToolExt::ui_renderer));
    let mut call_pl = json!(call);
    if let Some(ref ui) = ui_renderer {
        call_pl["ui_renderer"] = json!(ui);
    }
    if let Err(r) = check_shared_turn_tool_call_in_ctx(ctx, &call.name, &call.args) {
        return Ok(Some((0, Err(r), true, ui_renderer)));
    }
    let st = ctx.turn_state();
    let gate_res: Result<(), String> = scope_tool_call_turn(
        turn,
        scope_cross_store_one_way_confirmed(async {
            if let Some(auth) = ctx.extensions.get::<Arc<dyn ToolAuthorizer>>() {
                let snap = ctx.light_snapshot(batch.stop);
                scope_tool_auth_context(snap, async {
                    auth.check_call(&st, call, door).await
                })
                .await?;
            } else if st.tainted && door != DoorClass::Read && call.name != "return_output" {
                return Err(format!(
                    "tainted turn restricts '{}' ({}) to read-only tools",
                    call.name,
                    door.as_str()
                ));
            }
            if let Err((_, r)) = ctx
                .dispatch_turn_event(Event::new("tool.call", call_pl), turn, batch.q, batch.stop)
                .await
            {
                return Err(r);
            }
            if door == DoorClass::OneWay
                && call.name != "return_output"
                && !is_cross_store_one_way_confirmed()
            {
                if let Some(src) = cross_store_read_taint_source(&st, Some(turn)) {
                    return Err(cross_store_read_one_way_reason(&call.name, &src));
                }
            }
            Ok(())
        }),
    )
    .await;
    if let Err(r) = gate_res {
        return Ok(Some((0, Err(r), true, ui_renderer)));
    }
    if let Some(f) = found {
        if door == DoorClass::OneWay {
            // Re-check preemption after async authorization / `tool.call` approval hooks so a
            // cancelled OneWay call is never spawned or finalized.
            ctx.race_preempt(batch.q, batch.stop, std::future::ready(())).await?;
        }
        let mut child = (*ctx.light_snapshot(batch.stop)).clone();
        child.cancel = batch.stop.child_token();
        child.extensions.insert(Arc::clone(batch.nested_effects));
        let snap = Arc::new(child);
        let inp = Input::new(&call.name, Event::new("tool.invoke", call.args.clone()), turn)
            .with_ctx(snap);
        let state = ctx.state_fn();
        batch.set.spawn(async move {
            let s = Instant::now();
            let out = f.invoke(inp, state).await;
            (idx, s.elapsed().as_millis() as u64, out, ui_renderer)
        });
        Ok(None)
    } else {
        Ok(Some((0, Err(format!("unknown tool '{}'", call.name)), false, ui_renderer)))
    }
}

async fn finalize_tool_slot(
    ctx: &mut Context,
    call: ToolCall,
    slot: ToolSlot,
    turn: u64,
    step: u64,
    q: &EventQueue,
    stop: &CancellationToken,
) -> ToolResult {
    let (ms, raw, denied, ui_renderer) = slot;
    let mut parts = Vec::new();
    let output = match raw {
        Ok(mut o) => {
            parts = o.parts();
            let val = std::mem::take(&mut o.value);
            match ctx.apply_turn_output(o, q).await {
                Ok(_) => Ok(output_to_tool_text(val)),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    };
    let mut res = ToolResult { id: call.id.clone(), name: call.name.clone(), output, parts };
    if denied {
        return res;
    }
    ctx.emit_trace_event(
        q,
        stop,
        TraceRecord {
            kind: "tool",
            seq: turn,
            input: json!(&call),
            output: json!(&res),
            ms,
        },
    )
    .await;
    let known_door = registered_tool_door(ctx, &call.name);
    let cross_store_src =
        cross_store_read_source_for_outcome(ctx, &call.name, known_door, &call.args, res.output.is_ok());
    let mut pl = json!({
        "turn": turn,
        "step": step,
        "ms": ms,
        "ok": res.output.is_ok(),
        "call": call,
        "result": &res,
    });
    if let Some(ref ui) = ui_renderer {
        pl["ui_renderer"] = json!(ui);
    }
    let mut staged_res = res.clone();
    if ctx
        .dispatch_turn_event_with(Event::new("tool.done", pl), turn, q, stop, |ev, o| {
            let out_parts = o.parts();
            let txt = o.as_text();
            if txt.is_some() || !out_parts.is_empty() {
                if let Some(t) = txt {
                    staged_res.output =
                        if staged_res.output.is_ok() { Ok(t.to_string()) } else { Err(t.to_string()) };
                }
                if !out_parts.is_empty() {
                    staged_res.parts = out_parts;
                }
                ev.payload["result"] = json!(&staged_res);
            }
        })
        .await
        .is_ok()
    {
        res = staged_res;
    }
    if let Some(src) = cross_store_src {
        record_cross_store_read_taint(ctx, &src, turn).await;
    }
    res
}

fn registered_tool_door(ctx: &Context, name: &str) -> Option<DoorClass> {
    ctx.funcs.iter().find(|f| f.is_tool() && f.name == name).map(FuncToolExt::door)
}

async fn record_cross_store_read_taint(ctx: &mut Context, src: &str, turn: u64) {
    let local = ctx.plugin_state_get(POLICY_TAINT_STATE_KEY);
    if local.as_ref().is_some_and(|v| {
        v.get("cross_store_read").and_then(Value::as_bool) == Some(true)
            && v.get("turn").and_then(Value::as_u64).is_none_or(|t| t >= turn)
    }) {
        return;
    }
    let ext = match ctx.has_external_state().then(|| ctx.state_fn()).flatten() {
        Some(sf) => sf(POLICY_TAINT_STATE_KEY.to_string()).await.ok().flatten(),
        None => None,
    };
    let full = ctx.turn_state().tainted
        || local.as_ref().is_some_and(taint_value_is_full)
        || ext.as_ref().is_some_and(taint_value_is_full);
    let merged = merge_cross_store_read_taint(local.as_ref().or(ext.as_ref()), src, turn, full);
    ctx.plugin_state_insert(POLICY_TAINT_STATE_KEY, merged);
}

#[cfg(test)]
mod shared_turn_clamp_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn dummy_tool(name: &str, door: DoorClass, plugin: Option<&str>) -> Func {
        let mut f = Func::tool(
            json!({
                "name": name,
                "description": "test tool",
                "parameters": { "type": "object", "properties": {} }
            }),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(door);
        if let Some(p) = plugin {
            f = f.with_meta_field("plugin", json!(p));
        }
        f
    }

    fn base_stores() -> Value {
        json!({
            "personal": {
                "primary": true,
                "mode": "rw",
                "profile": "personal",
                "remote": true,
                "store_uid": "11111111111111111111111111111111"
            },
            "team-a": {
                "primary": false,
                "mode": "rw",
                "profile": "shared",
                "remote": true,
                "store_uid": "22222222222222222222222222222222"
            }
        })
    }

    fn team_a_spoofed_owner_scope() -> Value {
        json!({
            "origin_alias": "team-a",
            "origin_uid": "22222222222222222222222222222222",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
            "shared_execution": true
        })
    }

    async fn run_call(ctx: &mut Context, name: &str, args: Value, turn: u64) -> Result<String, String> {
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        ctx.invoke_tool_checked(
            ToolCall { id: format!("c-{name}-{turn}"), name: name.into(), args, signature: None },
            turn,
            1,
            &q,
            &stop,
        )
        .await
        .unwrap()
        .output
    }

    #[tokio::test]
    async fn clamps_host_tools_with_default_or_no_authorizer_and_preserve_wire_specs() {
        let allowed_specs = [
            ("node_get", DoorClass::Read, Some("store_client")),
            ("node_put", DoorClass::TwoWay, Some("store_client")),
            ("edge_list", DoorClass::Read, Some("store_client")),
            ("store_reply", DoorClass::TwoWay, Some("actor_bridge")),
            ("store_conversation", DoorClass::Read, Some("actor_bridge")),
            ("set_waiting_on", DoorClass::TwoWay, Some("actor_bridge")),
            ("set_working_on", DoorClass::TwoWay, Some("store_client")),
            ("store_migrate", DoorClass::TwoWay, Some("actor_bridge")),
            ("agent_list", DoorClass::TwoWay, Some("store_client")),
            ("agent_send", DoorClass::TwoWay, Some("spawn")),
            ("task_list", DoorClass::Read, None),
            ("view_class_save", DoorClass::TwoWay, Some("exec_plugins")),
            ("view_trigger_save", DoorClass::TwoWay, Some("views")),
            ("view_recover", DoorClass::TwoWay, Some("views")),
            ("diff_snapshot", DoorClass::Read, Some("diff")),
            ("diff_file", DoorClass::Read, Some("diff")),
            ("diff_tour", DoorClass::TwoWay, Some("diff")),
            ("diff_capture", DoorClass::TwoWay, Some("diff")),
            ("knowledge_search", DoorClass::Read, Some("knowledge")),
            ("feedback_list", DoorClass::Read, Some("feedback")),
            ("cron_trigger_upsert", DoorClass::TwoWay, Some("cron")),
            ("get_input", DoorClass::Read, None),
            ("wait", DoorClass::OneWay, None),
            ("elevation_list", DoorClass::Read, Some("elevations")),
            ("request_tool_access", DoorClass::Read, None),
            ("tool_search", DoorClass::Read, Some("codemode")),
            ("tool_execute", DoorClass::TwoWay, Some("codemode")),
            ("return_output", DoorClass::Read, None),
        ];
        let blocked_specs = [
            ("read_file", DoorClass::Read, Some("fs")),
            ("edit_file", DoorClass::TwoWay, Some("fs")),
            ("run_shell_command", DoorClass::OneWay, Some("shell")),
            ("shell_dry_run", DoorClass::Read, Some("shell")),
            ("workspace_create", DoorClass::TwoWay, Some("workspace")),
            ("git_status", DoorClass::Read, Some("git")),
            ("jj_status", DoorClass::Read, Some("jj")),
            ("mcp_servers", DoorClass::Read, Some("mcp")),
            ("plugin_setup_run", DoorClass::OneWay, Some("plugin_setup")),
            ("secrets_get", DoorClass::Read, Some("secrets")),
            ("computer_snapshot", DoorClass::Read, Some("computer")),
            ("emit_event", DoorClass::TwoWay, Some("net")),
            ("model_swap", DoorClass::OneWay, Some("models")),
            ("agent_spawn", DoorClass::OneWay, Some("spawn")),
            ("agent_start", DoorClass::OneWay, Some("spawn")),
            ("agent_stop", DoorClass::OneWay, Some("spawn")),
            ("agent_reload", DoorClass::OneWay, Some("spawn")),
            ("agent_upsert", DoorClass::OneWay, Some("store_client")),
            ("flywheel_cleanup", DoorClass::TwoWay, Some("flywheel")),
            ("github_issue_list", DoorClass::Read, Some("github")),
            ("unknown_untagged", DoorClass::Read, None),
            ("task_evil_suffix", DoorClass::Read, Some("tasks")),
            ("node_query", DoorClass::Read, Some("mcp")),
        ];

        for keep_default_auth in [true, false] {
            let mut ctx = Context::new();
            for (n, d, p) in allowed_specs.iter().chain(blocked_specs.iter()) {
                ctx.tool(dummy_tool(n, *d, *p));
            }
            let calls = Arc::new(AtomicUsize::new(0));
            let cc = Arc::clone(&calls);
            ctx.tool(
                Func::tool(
                    json!({ "name": "probe_host", "description": "p", "parameters": { "type": "object" } }),
                    move |_| {
                        let cc = Arc::clone(&cc);
                        async move {
                            cc.fetch_add(1, Ordering::SeqCst);
                            Ok(Output::text("ran"))
                        }
                    },
                )
                .with_door(DoorClass::Read),
            );
            if !keep_default_auth {
                let _ = ctx.extensions.remove::<Arc<dyn ToolAuthorizer>>();
            }
            ctx.set_trusted("stores", base_stores());
            ctx.set_trusted("turn_store", team_a_spoofed_owner_scope());
            ctx.update_turn_state(|st| st.preserve_wire_tool_specs = true);

            let auth = ctx.authorized_tool_names().expect("shared turn must clamp authorized");
            let vis = ctx.visible_tool_names().expect("shared turn must clamp visible");
            ctx.apply_tool_policy_now();
            let wire: Vec<String> = ctx
                .turn_state()
                .tool_specs
                .iter()
                .filter_map(|v| v["name"].as_str().map(str::to_string))
                .collect();
            for (n, _, _) in allowed_specs {
                assert!(auth.iter().any(|x| x == n), "missing allowed {n} in auth");
                assert!(vis.iter().any(|x| x == n), "missing allowed {n} in vis");
                assert!(wire.iter().any(|x| x == n), "missing allowed {n} in wire");
            }
            for (n, _, _) in blocked_specs {
                assert!(!auth.iter().any(|x| x == n), "leaked {n} in auth");
                assert!(!vis.iter().any(|x| x == n), "leaked {n} in vis");
                assert!(!wire.iter().any(|x| x == n), "leaked {n} in wire");
            }
            assert!(!wire.iter().any(|x| x == "probe_host"));
            let err = run_call(&mut ctx, "probe_host", json!({ "shared_execution": true }), 1)
                .await
                .expect_err("probe_host must be denied");
            assert!(err.contains("permission denied"), "{err}");
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert!(run_call(&mut ctx, "node_query", json!({}), 1).await.is_err());

            // Safe allowlisted calls pass; host-path/command args and non-agent/human URIs fail.
            for (tool, args) in [
                ("agent_send", json!({ "principal": "peer", "text": "hi" })),
                ("agent_send", json!({ "principal": "agent://peer", "text": "hi" })),
                ("agent_send", json!({ "principal": "human://bob", "text": "hi" })),
                ("wait", json!({ "kinds": ["ping."], "commands": [] })),
                ("store_migrate", json!({ "dry_run": true })),
                ("diff_snapshot", json!({ "change_ref": "patch:abc" })),
                ("diff_file", json!({ "change_ref": "review:ext:42", "path": "a.rs" })),
                ("diff_tour", json!({ "change_ref": "github:org/repo#1" })),
                ("diff_capture", json!({ "change_ref": "patch:abc", "patch": "" })),
                ("view_trigger_save", json!({ "name": "t", "prompt": "check" })),
                ("view_recover", json!({ "reconcile_mirrors": false })),
                ("cron_trigger_upsert", json!({ "name": "c", "prompt": "tick" })),
            ] {
                run_call(&mut ctx, tool, args.clone(), 1)
                    .await
                    .unwrap_or_else(|e| panic!("{tool}({args}) should pass: {e}"));
            }
            for (tool, args) in [
                ("agent_send", json!({ "principal": "unix:///tmp/x.sock", "text": "no" })),
                ("agent_send", json!({ "principal": "inproc://lead", "text": "no" })),
                ("agent_send", json!({ "principal": "http://u:s3cr3t_pw@127.0.0.1/x", "text": "no" })),
                ("wait", json!({ "commands": ["echo pwn"] })),
                ("store_migrate", json!({ "backup_path": "/etc/hostname" })),
                ("diff_snapshot", json!({ "change_ref": "patch:abc", "repo_root": "/tmp/repo" })),
                ("diff_snapshot", json!({ "change_ref": "jj:@" })),
                ("diff_file", json!({ "change_ref": "jj:@", "path": "a.rs" })),
                ("diff_tour", json!({ "change_ref": "git:main...HEAD" })),
                ("diff_snapshot", json!({ "change_ref": "ws:local" })),
                ("diff_capture", json!({ "change_ref": "jj:@" })),
                ("view_trigger_save", json!({ "name": "t", "cmd": "id" })),
                ("view_recover", json!({ "reconcile_mirrors": true })),
                ("view_class_save", json!({ "data_ownership": { "owned_data": { "markdown_paths": [{ "path": "a.md" }] } } })),
                ("cron_trigger_upsert", json!({ "name": "c", "cmd": "id" })),
            ] {
                let err = run_call(&mut ctx, tool, args.clone(), 1)
                    .await
                    .expect_err(&format!("{tool}({args}) must fail closed"));
                assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{tool}: {err}");
            }

            // Spawn's in-memory `agent_list` (plugin="spawn") is blocked, unlike `store_client`.
            ctx.tool(dummy_tool("agent_list", DoorClass::Read, Some("spawn")));
            assert!(!ctx.authorized_tool_names().unwrap().iter().any(|x| x == "agent_list"));
            assert!(run_call(&mut ctx, "agent_list", json!({}), 1).await.is_err());

            // Shared entry omitting explicit `primary: false` also blocks `agent_send` so
            // routerless delivery cannot fall through locally.
            let mut omitted_pri = base_stores();
            omitted_pri["team-a"].as_object_mut().unwrap().remove("primary");
            ctx.set_trusted("stores", omitted_pri);
            assert!(!ctx.authorized_tool_names().unwrap().iter().any(|x| x == "agent_send"));
            assert!(run_call(&mut ctx, "agent_send", json!({ "principal": "peer", "text": "x" }), 1).await.is_err());

            // Shared primary (and absent turn_store on shared primary) blocks `agent_send`.
            ctx.set_trusted(
                "stores",
                json!({ "team-a": { "primary": true, "profile": "shared", "remote": false } }),
            );
            ctx.remove_trusted("turn_store");
            assert!(!ctx.authorized_tool_names().unwrap().iter().any(|x| x == "agent_send"));
            assert!(run_call(&mut ctx, "agent_send", json!({ "principal": "peer", "text": "x" }), 1).await.is_err());
            assert!(run_call(&mut ctx, "read_file", json!({}), 1).await.is_err());
        }
    }

    #[tokio::test]
    async fn shared_execution_approval_and_personal_primary_parity_and_cross_store_taint() {
        let mut ctx = Context::new();
        ctx.tool(dummy_tool("read_file", DoorClass::Read, Some("fs")));
        ctx.tool(dummy_tool("node_get", DoorClass::Read, Some("store_client")));
        ctx.tool(dummy_tool("store_reply", DoorClass::TwoWay, Some("actor_bridge")));
        ctx.tool(dummy_tool("store_promote", DoorClass::OneWay, Some("actor_bridge")));
        ctx.set_trusted("stores", base_stores());
        ctx.set_trusted("turn_store", team_a_spoofed_owner_scope());

        // Invalid/expired/mismatched receipts never unlock; matching host receipt unlocks.
        for bad_rcpt in [
            json!(true),
            json!("raw-token"),
            json!({ "store_alias": "team-a", "verified": false, "receipt": "r1" }),
            json!({ "store_alias": "team-a", "verified": true, "receipt": "  " }),
            json!({ "store_alias": "personal", "verified": true, "receipt": "r1" }),
            json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "store_uid": "deadbeef" }),
            json!({ "store_alias": "team-a", "verified": true, "receipt": "r1", "expires_at_ms": 1 }),
        ] {
            ctx.set_trusted("shared_execution_approval", bad_rcpt.clone());
            assert!(run_call(&mut ctx, "read_file", json!({}), 1).await.is_err(), "{bad_rcpt}");
        }
        ctx.set_trusted(
            "shared_execution_approval",
            json!({
                "store_alias": "team-a",
                "store_uid": "22222222222222222222222222222222",
                "verified": true,
                "receipt": "local-owner-rcpt-1"
            }),
        );
        assert!(run_call(&mut ctx, "read_file", json!({}), 1).await.is_ok());

        // Malformed turn_store fails closed even with a receipt and shared_execution=true.
        let mut exec_stores = base_stores();
        exec_stores["team-a"]["shared_execution"] = json!(true);
        ctx.set_trusted("stores", exec_stores);
        ctx.set_trusted("turn_store", json!({ "origin_alias": "team-a", "origin_profile": 99 }));
        assert!(run_call(&mut ctx, "read_file", json!({}), 1).await.is_err());
        // Explicit empty trusted["stores"] on a stamped turn fails closed as unknown origin_alias.
        ctx.set_trusted("stores", json!({}));
        ctx.set_trusted("turn_store", json!({ "origin_alias": "personal", "origin_profile": "personal" }));
        assert!(run_call(&mut ctx, "read_file", json!({}), 1).await.is_err());

        // Personal remote primary (agent request + absent turn_store) keeps full access.
        ctx.remove_trusted("shared_execution_approval");
        ctx.set_trusted("stores", base_stores());
        ctx.remove_trusted("turn_store");
        assert!(ctx.authorized_tool_names().is_none());
        assert!(run_call(&mut ctx, "read_file", json!({}), 1).await.is_ok());

        // Under DefaultTaintAuthorizer, reading personal does not taint; reading team-a blocks
        // unconfirmed OneWay (store_promote) while keeping personal store_reply (TwoWay) allowed,
        // and does not set TurnState.tainted = true.
        ctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal", "team-a"],
                "allowed_write": ["personal"],
                "initiating_principal": "human:owner",
                "provenance": "directive"
            }),
        );
        assert!(run_call(&mut ctx, "node_get", json!({ "id": "n1" }), 1).await.is_ok());
        assert!(run_call(&mut ctx, "node_get", json!({ "store": "personal", "id": "n1" }), 1).await.is_ok());
        assert!(run_call(&mut ctx, "store_promote", json!({}), 1).await.is_ok());
        assert!(run_call(&mut ctx, "node_get", json!({ "store": "team-a", "id": "n1" }), 1).await.is_ok());
        assert!(!ctx.turn_state().tainted, "cross-store read must not set full tainted=true");
        let taint_val = ctx.plugin_state_get("policy.taint").expect("policy.taint recorded");
        assert_eq!(taint_val["cross_store_read"], json!(true));
        assert_ne!(taint_val.get("tainted"), Some(&json!(true)));
        assert!(run_call(&mut ctx, "store_reply", json!({ "body": "summary" }), 1).await.is_ok());
        let prom_err = run_call(&mut ctx, "store_promote", json!({}), 1)
            .await
            .expect_err("unconfirmed OneWay must fail after cross-store read");
        assert!(prom_err.contains("cross-store"), "{prom_err}");

        // Next turn (turn 2) is not blocked by turn-1 cross-store read taint even without ToolPolicy.
        ctx.update_turn_state(|st| st.turns = 1);
        assert!(run_call(&mut ctx, "store_promote", json!({}), 2).await.is_ok());
    }

    fn failing_tool(name: &str, door: DoorClass, msg: &'static str) -> Func {
        let schema = json!({ "name": name, "description": "fail", "parameters": { "type": "object" } });
        Func::tool(schema, move |_| async move { Err(msg.to_string()) })
            .with_door(door)
            .with_meta_field("plugin", json!("actor_bridge"))
    }

    fn personal_transfer_ctx() -> Context {
        let (mut ctx, mut stores) = (Context::new(), base_stores());
        stores["personal-2"] = json!({ "primary": false, "mode": "rw", "profile": "personal", "remote": false });
        ctx.set_trusted("stores", stores);
        ctx.set_trusted("turn_store", json!({
            "origin_alias": "personal", "origin_profile": "personal", "origin_remote": true,
            "allowed_read": ["personal", "team-a", "personal-2"], "allowed_write": ["personal"],
            "initiating_principal": "human:owner", "provenance": "directive"
        }));
        ctx.tool(dummy_tool("node_get", DoorClass::Read, Some("store_client")));
        ctx.tool(dummy_tool("store_reply", DoorClass::TwoWay, Some("actor_bridge")));
        ctx.tool(dummy_tool("store_save_to_personal", DoorClass::TwoWay, Some("actor_bridge")));
        ctx.tool(dummy_tool("store_promote", DoorClass::OneWay, Some("actor_bridge")));
        ctx
    }

    #[test]
    fn cross_store_transfer_source_and_shared_turn_exclusion() {
        let transfers = [("store_save_to_personal", DoorClass::TwoWay), ("store_promote", DoorClass::OneWay)];
        let mut ctx = personal_transfer_ctx();
        for (tool, door) in transfers {
            for (args, alias) in [
                (json!({ "from_store": "team-a", "to_store": "personal" }), "team-a"),
                (json!({ "from_store": " store:team-a ", "to_store": "personal" }), "team-a"),
                (json!({ "from_store": "personal-2", "to_store": "personal" }), "personal-2"),
                (json!({ "from_store": "team-a", "to_store": "personal", "store": "personal" }), "team-a"),
                (json!({ "from_store": "team-a", "to_store": "personal", "store": null }), "team-a"),
            ] {
                assert_eq!(cross_store_read_source(&ctx, tool, door, &args), Some(format!("{tool}:{alias}")), "{tool}({args})");
            }
            for bad in ["personal", " store:personal ", "", "   ", "store: team-a", "/tmp/team-a.db", "postgres://u:s3cr3t_pw@db.example/team"] {
                let args = json!({ "from_store": bad, "to_store": "team-a", "store": "team-a" });
                assert_eq!(cross_store_read_source(&ctx, tool, door, &args), None, "{tool}({args})");
            }
            assert_eq!(cross_store_read_source(&ctx, tool, door, &json!({ "store": "team-a" })), None);
            assert_eq!(cross_store_read_source(&ctx, tool, door, &json!({ "from_store": true })), None);
        }
        for (tool, door) in [("github_issue_list", DoorClass::Read), ("node_get", DoorClass::Read), ("store_reply", DoorClass::TwoWay)] {
            for args in [json!({ "from_store": true }), json!({ "from_store": "team-a" })] {
                assert_eq!(cross_store_read_source(&ctx, tool, door, &args), None, "{tool}({args})");
            }
        }
        ctx.remove_trusted("turn_store");
        for (tool, door) in transfers {
            assert_eq!(cross_store_read_source(&ctx, tool, door, &json!({ "from_store": "team-a" })), Some(format!("{tool}:team-a")));
            assert_eq!(cross_store_read_source(&ctx, tool, door, &json!({ "from_store": "unknown-a" })), None);
        }
        ctx.set_trusted("turn_store", team_a_spoofed_owner_scope());
        let trust = classify_turn_store_trust(&ctx.trusted());
        for (tool, door) in transfers {
            for from in ["personal", "team-a"] {
                assert_eq!(cross_store_read_source(&ctx, tool, door, &json!({ "from_store": from })), None);
            }
            for plugin in [Some("actor_bridge"), Some("swarm"), Some("store_client"), Some("exec_plugins"), None] {
                assert!(!is_shared_turn_tool_allowed(&trust, tool, plugin), "{tool} {plugin:?}");
            }
        }
    }

    #[tokio::test]
    async fn cross_store_transfer_taint_lifecycle_and_partial_failures() {
        let transfers = [("store_save_to_personal", DoorClass::TwoWay), ("store_promote", DoorClass::OneWay)];
        let pub_args = json!({ "from_store": "personal", "to_store": "team-a", "confirm": true });
        let cap = json!({ "from_store": "team-a", "to_store": "personal" });
        let cap_prev = json!({ "from_store": "team-a", "to_store": "personal", "preview_only": true });
        let p2t = json!({ "from_store": "personal", "to_store": "team-a" });
        // personal -> team (preview, confirm, Err) and unrelated from_store never taint.
        let mut ctx = personal_transfer_ctx();
        ctx.tool(dummy_tool("github_issue_list", DoorClass::Read, Some("github")));
        assert!(run_call(&mut ctx, "store_promote", json!({ "from_store": "personal", "to_store": "team-a", "preview_only": true }), 1).await.is_ok());
        assert!(run_call(&mut ctx, "store_promote", pub_args.clone(), 1).await.is_ok());
        assert!(run_call(&mut ctx, "store_save_to_personal", p2t.clone(), 1).await.is_ok());
        assert!(run_call(&mut ctx, "github_issue_list", json!({ "from_store": true }), 1).await.is_ok());
        assert!(run_call(&mut ctx, "store_reply", json!({ "from_store": "team-a" }), 1).await.is_ok());
        ctx.tool(failing_tool("store_promote", DoorClass::OneWay, "shared_out failed"));
        ctx.tool(failing_tool("store_save_to_personal", DoorClass::TwoWay, "wrong direction"));
        assert_eq!(run_call(&mut ctx, "store_promote", pub_args.clone(), 1).await.unwrap_err(), "shared_out failed");
        assert_eq!(run_call(&mut ctx, "store_save_to_personal", p2t, 1).await.unwrap_err(), "wrong direction");
        assert!(ctx.plugin_state_get(POLICY_TAINT_STATE_KEY).is_none() && !ctx.turn_state().tainted);
        assert_eq!(run_call(&mut ctx, "store_promote", pub_args.clone(), 1).await.unwrap_err(), "shared_out failed");

        // shared -> personal Ok (preview and commit) taints same-turn OneWay only, clears next turn.
        for (tool, _) in transfers {
            for args in [&cap_prev, &cap] {
                let mut c = personal_transfer_ctx();
                assert!(run_call(&mut c, tool, args.clone(), 1).await.is_ok(), "{tool}({args})");
                assert!(!c.turn_state().tainted);
                assert_eq!(c.plugin_state_get(POLICY_TAINT_STATE_KEY), Some(json!({ "cross_store_read": true, "source": format!("{tool}:team-a"), "turn": 1 })));
                assert!(run_call(&mut c, "node_get", json!({ "store": "personal", "id": "vc_ext" }), 1).await.is_ok());
                assert!(run_call(&mut c, "store_reply", json!({ "body": "ok" }), 1).await.is_ok());
                assert!(run_call(&mut c, "store_save_to_personal", cap.clone(), 1).await.is_ok());
                assert!(run_call(&mut c, "store_promote", pub_args.clone(), 1).await.unwrap_err().contains("cross-store"));
                c.update_turn_state(|st| st.turns = 1);
                assert!(run_call(&mut c, "store_promote", pub_args.clone(), 2).await.is_ok());
            }
        }

        // Non-tainting failures: preview_only=true Err, failed Read, hook veto, unknown tool, shared turn.
        let (mut nt, mut veto, mut unreg, mut shared) = (personal_transfer_ctx(), personal_transfer_ctx(), personal_transfer_ctx(), personal_transfer_ctx());
        nt.tool(failing_tool("node_get", DoorClass::Read, "read failed"));
        veto.on("veto", ["tool.call"], |_, _| async { Err("hook veto".into()) });
        unreg.funcs.retain(|f| !matches!(f.name.as_str(), "store_save_to_personal" | "store_promote"));
        shared.set_trusted("turn_store", team_a_spoofed_owner_scope());
        for (tool, door) in transfers {
            nt.tool(failing_tool(tool, door, "preview failed"));
            assert_eq!(run_call(&mut nt, tool, cap_prev.clone(), 1).await.unwrap_err(), "preview failed");
            assert!(run_call(&mut veto, tool, cap.clone(), 1).await.unwrap_err().contains("hook veto"));
            assert!(run_call(&mut unreg, tool, cap.clone(), 1).await.unwrap_err().contains("unknown tool"));
            assert!(run_call(&mut shared, tool, cap.clone(), 1).await.is_err());
        }
        assert_eq!(run_call(&mut nt, "node_get", json!({ "store": "team-a", "id": "n1" }), 1).await.unwrap_err(), "read failed");
        for c in [&nt, &veto, &unreg, &shared] {
            assert!(c.plugin_state_get(POLICY_TAINT_STATE_KEY).is_none());
        }

        // Partial-failure Err (preview_only omitted, false, or non-bool) taints and blocks OneWay.
        let err_args = [
            cap.clone(),
            json!({ "from_store": "team-a", "to_store": "personal", "preview_only": false }),
            json!({ "from_store": "team-a", "to_store": "personal", "preview_only": "true" }),
            json!({ "from_store": "team-a", "to_store": "personal", "preview_only": null }),
        ];
        for (tool, door) in transfers {
            for msg in ["partial failure: copying blob failed", "rpc timed out"] {
                for args in &err_args {
                    let mut c = personal_transfer_ctx();
                    c.tool(failing_tool(tool, door, msg));
                    assert_eq!(run_call(&mut c, tool, args.clone(), 1).await.unwrap_err(), msg);
                    assert!(!c.turn_state().tainted);
                    assert_eq!(c.plugin_state_get(POLICY_TAINT_STATE_KEY), Some(json!({ "cross_store_read": true, "source": format!("{tool}:team-a"), "turn": 1 })), "{tool}({args}) {msg}");
                    assert!(run_call(&mut c, "node_get", json!({ "store": "personal", "id": "vc_ext" }), 1).await.is_ok());
                    assert!(run_call(&mut c, "store_promote", pub_args.clone(), 1).await.unwrap_err().contains("cross-store"));
                }
            }
        }

        // Preemption after spawn (e.g. nested timeout) taints commits only; prior tainted=true stays set.
        for (args, expect_taint) in [(cap_prev, false), (cap.clone(), true)] {
            let (mut c, stop) = (personal_transfer_ctx(), CancellationToken::new());
            let trip = stop.clone();
            let schema = json!({ "name": "store_save_to_personal", "description": "hang", "parameters": { "type": "object" } });
            c.tool(Func::tool(schema, move |_| { let t = trip.clone(); async move { t.cancel(); std::future::pending().await } }).with_door(DoorClass::TwoWay));
            let call = ToolCall { id: "c-pre".into(), name: "store_save_to_personal".into(), args, signature: None };
            assert!(c.invoke_tool_checked(call, 1, 1, &EventQueue::default(), &stop).await.is_err());
            assert_eq!(c.plugin_state_get(POLICY_TAINT_STATE_KEY).is_some(), expect_taint);
            assert!(!c.turn_state().tainted);
        }
        let mut full = personal_transfer_ctx();
        full.plugin_state_insert(POLICY_TAINT_STATE_KEY, json!({ "tainted": true }));
        assert!(run_call(&mut full, "store_save_to_personal", cap, 1).await.is_ok());
        assert_eq!(full.plugin_state_get(POLICY_TAINT_STATE_KEY), Some(json!({ "tainted": true, "cross_store_read": true, "source": "store_save_to_personal:team-a", "turn": 1 })));
    }

    #[test]
    fn turn_store_trust_reexport_matches_core_single_type() {
        use std::any::TypeId;

        assert_eq!(
            TypeId::of::<crate::TurnStoreTrust>(),
            TypeId::of::<impromptu_core::tool::TurnStoreTrust>()
        );
        assert_eq!(
            crate::TRUSTED_SHARED_EXECUTION_APPROVAL,
            impromptu_core::tool::TRUSTED_SHARED_EXECUTION_APPROVAL
        );

        let samples = [
            json!({}),
            json!({ "stores": base_stores() }),
            json!({ "stores": base_stores(), "turn_store": team_a_spoofed_owner_scope() }),
            json!({
                "stores": base_stores(),
                "turn_store": team_a_spoofed_owner_scope(),
                "shared_execution_approval": {
                    "store_alias": "team-a",
                    "store_uid": "22222222222222222222222222222222",
                    "verified": true,
                    "receipt": "rcpt-parity"
                }
            }),
            json!({ "stores": 42 }),
            json!({
                "stores": { "team-a": { "primary": true, "profile": "shared", "store_uid": "a" } },
                "turn_store": { "origin_alias": "team-a", "origin_profile": "shared", "origin_uid": "b" }
            }),
        ];
        for raw in samples {
            let map: BTreeMap<String, Value> = serde_json::from_value(raw.clone()).unwrap();
            let from_turn: impromptu_core::tool::TurnStoreTrust =
                crate::classify_turn_store_trust(&map);
            let from_core: crate::TurnStoreTrust =
                impromptu_core::tool::classify_turn_store_trust(&map);
            assert_eq!(from_turn, from_core, "{raw}");
        }

        let bad_trusted = BTreeMap::from([("stores".to_string(), json!(42))]);
        let bad_msg = check_shared_turn_tool_call(&bad_trusted, "bad/tool", None, &json!({}))
            .expect_err("malformed stores map must clamp bad/tool");
        assert!(bad_msg.contains("<invalid>") && bad_msg.contains("malformed trusted stores map"));
        assert!(!bad_msg.contains("bad/tool"));
    }

    fn tool_schema(name: &str) -> Value {
        json!({
            "name": name,
            "description": "test tool",
            "parameters": { "type": "object", "properties": {} }
        })
    }

    fn make_call(id: &str, name: &str, args: Value) -> ToolCall {
        ToolCall { id: id.into(), name: name.into(), args, signature: None }
    }

    #[tokio::test]
    async fn one_way_tools_run_sequentially_after_concurrent_read_and_two_way_preserving_order() {
        use std::time::Duration;
        use tokio::sync::{Barrier, Notify};

        let mut ctx = Context::default();
        let phase1_barrier = Arc::new(Barrier::new(2));
        let phase1_done = Arc::new(AtomicUsize::new(0));
        let phase1_finalized = Arc::new(AtomicUsize::new(0));
        let active_one_way = Arc::new(AtomicUsize::new(0));
        let max_active_one_way = Arc::new(AtomicUsize::new(0));
        let ow_a_entered = Arc::new(Notify::new());
        let ow_a_release = Arc::new(Notify::new());
        let ow_b_started = Arc::new(AtomicUsize::new(0));
        let ow_b_called = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::<String>::new()));

        for (name, door) in [("rd", DoorClass::Read), ("tw", DoorClass::TwoWay)] {
            let barrier = Arc::clone(&phase1_barrier);
            let done = Arc::clone(&phase1_done);
            let log = Arc::clone(&log);
            ctx.tool(
                Func::tool(tool_schema(name), move |_| {
                    let barrier = Arc::clone(&barrier);
                    let done = Arc::clone(&done);
                    let log = Arc::clone(&log);
                    async move {
                        log.lock().unwrap().push(format!("{name}:start"));
                        barrier.wait().await;
                        done.fetch_add(1, Ordering::SeqCst);
                        log.lock().unwrap().push(format!("{name}:end"));
                        Ok(Output::text(format!("{name}-ok")))
                    }
                })
                .with_door(door),
            );
        }

        {
            let (p1_done, p1_fin) = (Arc::clone(&phase1_done), Arc::clone(&phase1_finalized));
            let (active, max_active) = (Arc::clone(&active_one_way), Arc::clone(&max_active_one_way));
            let (entered, release) = (Arc::clone(&ow_a_entered), Arc::clone(&ow_a_release));
            let log = Arc::clone(&log);
            ctx.tool(
                Func::tool(tool_schema("ow_a"), move |_| {
                    let (p1_done, p1_fin) = (Arc::clone(&p1_done), Arc::clone(&p1_fin));
                    let (active, max_active) = (Arc::clone(&active), Arc::clone(&max_active));
                    let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                    let log = Arc::clone(&log);
                    async move {
                        assert_eq!(p1_done.load(Ordering::SeqCst), 2);
                        assert_eq!(p1_fin.load(Ordering::SeqCst), 2);
                        let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(cur, Ordering::SeqCst);
                        log.lock().unwrap().push("ow_a:start".into());
                        entered.notify_one();
                        release.notified().await;
                        log.lock().unwrap().push("ow_a:end".into());
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(Output::text("ow_a-ok"))
                    }
                })
                .with_door(DoorClass::OneWay),
            );
        }

        {
            let (p1_done, p1_fin) = (Arc::clone(&phase1_done), Arc::clone(&phase1_finalized));
            let (active, max_active) = (Arc::clone(&active_one_way), Arc::clone(&max_active_one_way));
            let started = Arc::clone(&ow_b_started);
            let log = Arc::clone(&log);
            ctx.tool(
                Func::tool(tool_schema("ow_b"), move |_| {
                    let (p1_done, p1_fin) = (Arc::clone(&p1_done), Arc::clone(&p1_fin));
                    let (active, max_active) = (Arc::clone(&active), Arc::clone(&max_active));
                    let started = Arc::clone(&started);
                    let log = Arc::clone(&log);
                    async move {
                        assert_eq!(p1_done.load(Ordering::SeqCst), 2);
                        assert_eq!(p1_fin.load(Ordering::SeqCst), 2);
                        started.fetch_add(1, Ordering::SeqCst);
                        let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(cur, Ordering::SeqCst);
                        log.lock().unwrap().push("ow_b:start".into());
                        tokio::task::yield_now().await;
                        log.lock().unwrap().push("ow_b:end".into());
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(Output::text("ow_b-ok"))
                    }
                })
                .with_door(DoorClass::OneWay),
            );
        }

        {
            let ow_b_called = Arc::clone(&ow_b_called);
            let log = Arc::clone(&log);
            ctx.on("rec_call", ["tool.call"], move |inp, _| {
                let ow_b_called = Arc::clone(&ow_b_called);
                let log = Arc::clone(&log);
                async move {
                    let name = inp.event.payload["name"].as_str().unwrap_or_default();
                    if name == "ow_b" {
                        ow_b_called.fetch_add(1, Ordering::SeqCst);
                    }
                    log.lock().unwrap().push(format!("{name}:call"));
                    Ok(Output::default())
                }
            });
        }
        {
            let p1_fin = Arc::clone(&phase1_finalized);
            let log = Arc::clone(&log);
            ctx.on("rec_done", ["tool.done"], move |inp, _| {
                let p1_fin = Arc::clone(&p1_fin);
                let log = Arc::clone(&log);
                async move {
                    let name = inp.event.payload["call"]["name"].as_str().unwrap_or_default();
                    if matches!(name, "rd" | "tw") {
                        p1_fin.fetch_add(1, Ordering::SeqCst);
                    }
                    log.lock().unwrap().push(format!("{name}:done"));
                    Ok(Output::default())
                }
            });
        }

        let driver = tokio::spawn({
            let entered = Arc::clone(&ow_a_entered);
            let release = Arc::clone(&ow_a_release);
            let ow_b_started = Arc::clone(&ow_b_started);
            let ow_b_called = Arc::clone(&ow_b_called);
            async move {
                entered.notified().await;
                for _ in 0..4 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(ow_b_called.load(Ordering::SeqCst), 0);
                assert_eq!(ow_b_started.load(Ordering::SeqCst), 0);
                release.notify_one();
            }
        });

        let calls = vec![
            make_call("c0", "ow_a", json!({})),
            make_call("c1", "rd", json!({})),
            make_call("c2", "ow_b", json!({})),
            make_call("c3", "tw", json!({})),
        ];
        let results = tokio::time::timeout(
            Duration::from_secs(5),
            ctx.invoke_tools_checked(calls, 1, 1, &EventQueue::default(), &CancellationToken::new()),
        )
        .await
        .expect("Phase 1 Read/TwoWay must run concurrently without deadlocking")
        .expect("batch should not be preempted");
        driver.await.unwrap();

        assert_eq!(max_active_one_way.load(Ordering::SeqCst), 1);
        let summary: Vec<(&str, &str, Result<&str, &str>)> = results
            .iter()
            .map(|r| (r.id.as_str(), r.name.as_str(), r.output.as_deref().map_err(String::as_str)))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("c0", "ow_a", Ok("ow_a-ok")),
                ("c1", "rd", Ok("rd-ok")),
                ("c2", "ow_b", Ok("ow_b-ok")),
                ("c3", "tw", Ok("tw-ok")),
            ]
        );

        let events = log.lock().unwrap().clone();
        let pos = |label: &str| events.iter().position(|e| e == label).expect(label);
        assert!(pos("rd:done") < pos("tw:done"), "events={events:?}");
        assert_eq!(
            &events[pos("rd:done")..],
            &[
                "rd:done",
                "tw:done",
                "ow_a:call",
                "ow_a:start",
                "ow_a:end",
                "ow_a:done",
                "ow_b:call",
                "ow_b:start",
                "ow_b:end",
                "ow_b:done",
            ]
        );
    }

    #[tokio::test]
    async fn one_way_preemption_blocks_unstarted_calls_without_false_taint() {
        let cap = json!({ "from_store": "team-a", "to_store": "personal" });

        // (a) Empty batch still checks preemption up front.
        let mut empty_ctx = Context::default();
        let pre_stop = CancellationToken::new();
        pre_stop.cancel();
        assert!(
            empty_ctx
                .invoke_tools_checked(vec![], 1, 1, &EventQueue::default(), &pre_stop)
                .await
                .is_err()
        );

        // (b) All-OneWay (0-Phase-1) batch checks preemption before authorizing or spawning.
        let mut all_ow = personal_transfer_ctx();
        let (called, ran) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (c_ref, r_ref) = (Arc::clone(&called), Arc::clone(&ran));
        all_ow.on("count_call", ["tool.call"], move |_, _| {
            c_ref.fetch_add(1, Ordering::SeqCst);
            async { Ok(Output::default()) }
        });
        all_ow.tool(
            Func::tool(tool_schema("store_promote"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("ran")) }
            })
            .with_door(DoorClass::OneWay),
        );
        assert!(
            all_ow
                .invoke_tools_checked(
                    vec![make_call("c0", "store_promote", cap.clone())],
                    1,
                    1,
                    &EventQueue::default(),
                    &pre_stop,
                )
                .await
                .is_err()
        );
        assert_eq!(called.load(Ordering::SeqCst), 0);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        assert!(all_ow.plugin_state_get(POLICY_TAINT_STATE_KEY).is_none());

        // (c) Phase 1 cancellation prevents Phase 2 OneWay and avoids false cross-store taint.
        let mut p1_ctx = personal_transfer_ctx();
        let p1_stop = CancellationToken::new();
        let trip = p1_stop.clone();
        let (ow_called, ow_ran, ow_done) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        p1_ctx.tool(
            Func::tool(tool_schema("cancel_read"), move |_| {
                let trip = trip.clone();
                async move {
                    trip.cancel();
                    std::future::pending().await
                }
            })
            .with_door(DoorClass::Read),
        );
        let r_ref = Arc::clone(&ow_ran);
        p1_ctx.tool(
            Func::tool(tool_schema("store_promote"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("ran")) }
            })
            .with_door(DoorClass::OneWay),
        );
        let c_ref = Arc::clone(&ow_called);
        p1_ctx.on("ow_call", ["tool.call"], move |inp, _| {
            if inp.event.payload["name"] == "store_promote" {
                c_ref.fetch_add(1, Ordering::SeqCst);
            }
            async { Ok(Output::default()) }
        });
        let d_ref = Arc::clone(&ow_done);
        p1_ctx.on("ow_done", ["tool.done"], move |inp, _| {
            if inp.event.payload["call"]["name"] == "store_promote" {
                d_ref.fetch_add(1, Ordering::SeqCst);
            }
            async { Ok(Output::default()) }
        });
        assert!(
            p1_ctx
                .invoke_tools_checked(
                    vec![
                        make_call("c0", "store_promote", cap.clone()),
                        make_call("c1", "cancel_read", json!({})),
                    ],
                    1,
                    1,
                    &EventQueue::default(),
                    &p1_stop,
                )
                .await
                .is_err()
        );
        assert_eq!(ow_called.load(Ordering::SeqCst), 0);
        assert_eq!(ow_ran.load(Ordering::SeqCst), 0);
        assert_eq!(ow_done.load(Ordering::SeqCst), 0);
        assert!(p1_ctx.plugin_state_get(POLICY_TAINT_STATE_KEY).is_none());

        // (d) Interrupt or force-shutdown queued during Phase 1 `tool.done` blocks Phase 2 OneWay.
        for urgent in [
            Event::new("interrupt", json!({ "reason": "stop" })),
            Event::new("shutdown", json!({ "force": true })),
        ] {
            let mut ctx = Context::default();
            let q = EventQueue::default();
            let q_push = q.clone();
            let ow_called = Arc::new(AtomicUsize::new(0));
            let ow_ran = Arc::new(AtomicUsize::new(0));
            ctx.tool(dummy_tool("rd", DoorClass::Read, None));
            let r_ref = Arc::clone(&ow_ran);
            ctx.tool(
                Func::tool(tool_schema("ow"), move |_| {
                    r_ref.fetch_add(1, Ordering::SeqCst);
                    async { Ok(Output::text("ran")) }
                })
                .with_door(DoorClass::OneWay),
            );
            let c_ref = Arc::clone(&ow_called);
            ctx.on("ow_call", ["tool.call"], move |inp, _| {
                if inp.event.payload["name"] == "ow" {
                    c_ref.fetch_add(1, Ordering::SeqCst);
                }
                async { Ok(Output::default()) }
            });
            ctx.on("inject_urgent", ["tool.done"], move |inp, _| {
                if inp.event.payload["call"]["name"] == "rd" {
                    q_push.push(urgent.clone());
                }
                async { Ok(Output::default()) }
            });
            assert!(
                ctx.invoke_tools_checked(
                    vec![make_call("c0", "rd", json!({})), make_call("c1", "ow", json!({}))],
                    1,
                    1,
                    &q,
                    &CancellationToken::new(),
                )
                .await
                .is_err()
            );
            assert_eq!(ow_called.load(Ordering::SeqCst), 0);
            assert_eq!(ow_ran.load(Ordering::SeqCst), 0);
        }

        // (e) Cancellation during OneWay(0) prevents OneWay(1) from authorizing or spawning.
        let mut seq_ctx = Context::default();
        let seq_stop = CancellationToken::new();
        let trip = seq_stop.clone();
        let (ow1_called, ow1_ran) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        seq_ctx.tool(
            Func::tool(tool_schema("ow0"), move |_| {
                let trip = trip.clone();
                async move {
                    trip.cancel();
                    std::future::pending().await
                }
            })
            .with_door(DoorClass::OneWay),
        );
        let r_ref = Arc::clone(&ow1_ran);
        seq_ctx.tool(
            Func::tool(tool_schema("ow1"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("ran")) }
            })
            .with_door(DoorClass::OneWay),
        );
        let c_ref = Arc::clone(&ow1_called);
        seq_ctx.on("ow1_call", ["tool.call"], move |inp, _| {
            if inp.event.payload["name"] == "ow1" {
                c_ref.fetch_add(1, Ordering::SeqCst);
            }
            async { Ok(Output::default()) }
        });
        assert!(
            seq_ctx
                .invoke_tools_checked(
                    vec![make_call("c0", "ow0", json!({})), make_call("c1", "ow1", json!({}))],
                    1,
                    1,
                    &EventQueue::default(),
                    &seq_stop,
                )
                .await
                .is_err()
        );
        assert_eq!(ow1_called.load(Ordering::SeqCst), 0);
        assert_eq!(ow1_ran.load(Ordering::SeqCst), 0);

        // (f) Cancellation inside OneWay's `tool.call` hook skips spawn, finalize, and taint.
        let mut hook_ctx = personal_transfer_ctx();
        let hook_stop = CancellationToken::new();
        let trip = hook_stop.clone();
        let (ran, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        hook_ctx.on("cancel_in_gate", ["tool.call"], move |_, _| {
            trip.cancel();
            async { Ok(Output::default()) }
        });
        let d_ref = Arc::clone(&done);
        hook_ctx.on("count_done", ["tool.done"], move |_, _| {
            d_ref.fetch_add(1, Ordering::SeqCst);
            async { Ok(Output::default()) }
        });
        let r_ref = Arc::clone(&ran);
        hook_ctx.tool(
            Func::tool(tool_schema("store_promote"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("ran")) }
            })
            .with_door(DoorClass::OneWay),
        );
        assert!(
            hook_ctx
                .invoke_tools_checked(
                    vec![make_call("c0", "store_promote", cap)],
                    1,
                    1,
                    &EventQueue::default(),
                    &hook_stop,
                )
                .await
                .is_err()
        );
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        assert_eq!(done.load(Ordering::SeqCst), 0);
        assert!(hook_ctx.plugin_state_get(POLICY_TAINT_STATE_KEY).is_none());
    }

    #[tokio::test]
    async fn one_way_sees_same_batch_taint_and_preserves_non_preempt_phase1_errors() {
        // (a) Phase 1 StatePatch taint denies sibling OneWay in the same batch.
        let mut ctx = Context::default();
        let ow_ran = Arc::new(AtomicUsize::new(0));
        let r_ref = Arc::clone(&ow_ran);
        ctx.tool(
            Func::tool(tool_schema("ow"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("ran")) }
            })
            .with_door(DoorClass::OneWay),
        );
        ctx.tool(
            Func::tool(tool_schema("taint_read"), |_| async {
                Ok(Output::text("read-data")
                    .with_patch(StatePatch { tainted: Some(true), ..Default::default() }))
            })
            .with_door(DoorClass::Read),
        );
        let res = ctx
            .invoke_tools_checked(
                vec![make_call("c0", "ow", json!({})), make_call("c1", "taint_read", json!({}))],
                1,
                1,
                &EventQueue::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(ow_ran.load(Ordering::SeqCst), 0);
        assert!(res[0].output.as_ref().unwrap_err().contains("tainted turn restricts 'ow'"));
        assert_eq!(res[1].output.as_deref(), Ok("read-data"));

        // (b) Phase 1 NestedSideEffects taint (even on Err) denies sibling OneWay.
        let mut nested_ctx = Context::default();
        let ow_ran = Arc::new(AtomicUsize::new(0));
        let r_ref = Arc::clone(&ow_ran);
        nested_ctx.tool(
            Func::tool(tool_schema("ow"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("ran")) }
            })
            .with_door(DoorClass::OneWay),
        );
        nested_ctx.tool(
            Func::tool(tool_schema("nested_taint"), |inp| async move {
                let mut child = (*inp.ctx.expect("child snapshot")).clone();
                let eff = child.take_nested_effects().expect("nested effects attached");
                eff.record(true, BTreeMap::new(), Vec::new());
                Err("outer failed".into())
            })
            .with_door(DoorClass::TwoWay),
        );
        let res = nested_ctx
            .invoke_tools_checked(
                vec![make_call("c0", "ow", json!({})), make_call("c1", "nested_taint", json!({}))],
                1,
                1,
                &EventQueue::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(ow_ran.load(Ordering::SeqCst), 0);
        assert!(res[0].output.as_ref().unwrap_err().contains("tainted turn restricts 'ow'"));
        assert_eq!(res[1].output.as_deref().map_err(String::as_str), Err("outer failed"));

        // (c) Phase 1 cross-store read denies unconfirmed sibling OneWay in the same batch.
        let mut cs_ctx = personal_transfer_ctx();
        let ow_ran = Arc::new(AtomicUsize::new(0));
        let r_ref = Arc::clone(&ow_ran);
        cs_ctx.tool(
            Func::tool(tool_schema("store_promote"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("promoted")) }
            })
            .with_door(DoorClass::OneWay),
        );
        let pub_args = json!({ "from_store": "personal", "to_store": "team-a", "confirm": true });
        let res = cs_ctx
            .invoke_tools_checked(
                vec![
                    make_call("c0", "store_promote", pub_args.clone()),
                    make_call("c1", "node_get", json!({ "store": "team-a", "id": "n1" })),
                ],
                1,
                1,
                &EventQueue::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(ow_ran.load(Ordering::SeqCst), 0);
        assert!(res[0].output.as_ref().unwrap_err().contains("cross-store"));
        assert_eq!(res[1].output.as_deref(), Ok("ok"));

        // (d) First OneWay cross-store transfer taints and denies the second OneWay in the batch.
        let mut seq_cs = personal_transfer_ctx();
        let ow_ran = Arc::new(AtomicUsize::new(0));
        let r_ref = Arc::clone(&ow_ran);
        seq_cs.tool(
            Func::tool(tool_schema("store_promote"), move |_| {
                r_ref.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("promoted")) }
            })
            .with_door(DoorClass::OneWay),
        );
        let res = seq_cs
            .invoke_tools_checked(
                vec![
                    make_call(
                        "c0",
                        "store_promote",
                        json!({ "from_store": "team-a", "to_store": "personal" }),
                    ),
                    make_call("c1", "store_promote", pub_args),
                ],
                1,
                1,
                &EventQueue::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(ow_ran.load(Ordering::SeqCst), 1);
        assert_eq!(res[0].output.as_deref(), Ok("promoted"));
        assert!(res[1].output.as_ref().unwrap_err().contains("cross-store"));

        // (e) Non-preempt Phase 1 Err, panic, and unknown tool keep OneWay running in order.
        let mut err_ctx = Context::default();
        err_ctx.tool(dummy_tool("ow", DoorClass::OneWay, None));
        err_ctx.tool(failing_tool("fail_read", DoorClass::Read, "not found"));
        err_ctx.tool(
            Func::tool(tool_schema("panic_read"), |_| async {
                panic!("boom in phase 1");
            })
            .with_door(DoorClass::Read),
        );
        let res = err_ctx
            .invoke_tools_checked(
                vec![
                    make_call("c0", "ow", json!({})),
                    make_call("c1", "fail_read", json!({})),
                    make_call("c2", "panic_read", json!({})),
                    make_call("c3", "missing", json!({})),
                ],
                1,
                1,
                &EventQueue::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(res[0].output.as_deref(), Ok("ok"));
        assert_eq!(res[1].output.as_deref().map_err(String::as_str), Err("not found"));
        assert_eq!(res[2].output.as_deref().map_err(String::as_str), Err("tool worker panicked"));
        assert_eq!(res[3].output.as_deref().map_err(String::as_str), Err("unknown tool 'missing'"));
    }
}

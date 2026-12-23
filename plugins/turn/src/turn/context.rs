use super::model::{Message, Model, Part};
use super::state::{StatePatch, StepDecision, TurnDirective, TurnMutation, TurnPark, TurnState};
use crate::install_host_hooks;
use crate::tools::ContextToolExt;
use impromptu_core::{
    state_get, Context, Event, EventQueue, ForkHook, Input, Output, RefFut, StateFn,
};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Multimodal [`Part`] list carried in [`Output::extensions`] for tool replies and rewrites.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolParts(pub Vec<Part>);

/// Active [`Model`] wrapper stored in [`Context::extensions`].
#[derive(Clone)]
pub struct ModelSlot(pub Arc<dyn Model>);

/// Trusted host-only configuration map stored in [`Context::extensions`].
#[derive(Debug, Clone, Default)]
pub struct TrustedConfig(pub Arc<BTreeMap<String, Value>>);

/// Base system prompt configured on [`Context`] stored in [`Context::extensions`].
#[derive(Debug, Clone, Default)]
pub struct SystemPrompt(pub String);

/// Pinned wire `tool_specs` preserved across `app.start` / `turn.start` / `apply_tool_policy_now`
/// on warm prefix-forked contexts so call-time authorization enforces restrictions without
/// invalidating the parent's KV-cache tool schema prefix.
#[derive(Debug, Clone, Default)]
pub struct PinnedWireToolSpecs(pub Arc<Vec<Value>>);

/// Trims any trailing unanswered (or partially answered) assistant tool-call turn from a forked
/// message slice in place via copy-on-write, preserving all completed prior turns and tool results
/// while guaranteeing the child never starts a step with a dangling `ToolCall`.
fn trim_trailing_unanswered_tool_calls(messages: &mut Arc<Vec<Message>>) {
    let is_assistant_calls =
        |m: &Message| matches!(m.role.as_str(), "model" | "assistant") && !m.calls.is_empty();
    loop {
        let len = messages.len();
        if len == 0 {
            break;
        }
        if is_assistant_calls(&messages[len - 1]) {
            Arc::make_mut(messages).pop();
            continue;
        }
        if len >= 2
            && !messages[len - 1].results.is_empty()
            && is_assistant_calls(&messages[len - 2])
        {
            let answered = &messages[len - 1].results;
            let all_matched =
                messages[len - 2].calls.iter().all(|c| answered.iter().any(|r| r.id == c.id));
            if !all_matched {
                let v = Arc::make_mut(messages);
                v.truncate(len - 2);
                continue;
            }
        }
        break;
    }
}

/// Fork hook for agent contexts: copy-on-write inherits `TurnState.messages` (trimming any
/// trailing in-flight unanswered `ToolCall` on mid-turn forks so child mutations never affect the
/// parent), detaches parent `NestedSideEffects` / `TurnDirective`, and forks the installed
/// [`Model`] when supported.
pub struct TurnForkHook;

impl ForkHook for TurnForkHook {
    fn on_fork(&self, parent: &Context, child: &mut Context) {
        let mut forked_slot: Option<crate::plugin::ActiveModelSlot> = None;
        if let Some(slot) = parent.extensions.get::<ModelSlot>() {
            if let Some(forked) = slot.0.fork() {
                forked_slot = forked.active_model_slot();
                child.extensions.insert(ModelSlot(forked));
            }
        }
        if let Some(st) = parent.extensions.get::<TurnState>() {
            let mut next = (*st).clone();
            next.preserve_wire_tool_specs = false;
            trim_trailing_unanswered_tool_calls(&mut next.messages);
            child.extensions.insert(next);
        }
        let _ = child.extensions.remove::<PinnedWireToolSpecs>();
        if let Some(slot) = forked_slot {
            child.extensions.insert(slot);
        } else if let Some(slot) = parent.extensions.get::<crate::plugin::ActiveModelSlot>() {
            child.extensions.insert(crate::plugin::ActiveModelSlot::new(slot.get()));
        }
        let _ = child.extensions.remove::<Arc<crate::tools::NestedSideEffects>>();
        let _ = child.extensions.remove::<TurnDirective>();
    }
}

const META_PARTS_KEY: &str = "parts";

/// Multimodal [`Part`] accessors stored in [`Event::meta`].
pub trait EventPartsExt {
    fn parts(&self) -> Vec<Part>;
    fn has_parts(&self) -> bool;
    fn take_parts(&mut self) -> Vec<Part>;
    fn set_parts(&mut self, parts: Vec<Part>);
    fn with_parts(self, parts: Vec<Part>) -> Self;
}

impl EventPartsExt for Event {
    fn parts(&self) -> Vec<Part> {
        self.meta
            .get(META_PARTS_KEY)
            .and_then(|v| serde_json::from_value::<Vec<Part>>(v.clone()).ok())
            .unwrap_or_default()
    }

    fn has_parts(&self) -> bool {
        self.meta.get(META_PARTS_KEY).and_then(Value::as_array).is_some_and(|a| !a.is_empty())
    }

    fn take_parts(&mut self) -> Vec<Part> {
        let Some(obj) = self.meta.as_object_mut() else {
            return Vec::new();
        };
        let out = obj
            .remove(META_PARTS_KEY)
            .and_then(|v| serde_json::from_value::<Vec<Part>>(v).ok())
            .unwrap_or_default();
        if obj.is_empty() {
            self.meta = Value::Null;
        }
        out
    }

    fn set_parts(&mut self, parts: Vec<Part>) {
        if parts.is_empty() {
            let _ = self.take_parts();
            return;
        }
        if !self.meta.is_object() {
            self.meta = Value::Object(Map::new());
        }
        if let Ok(v) = serde_json::to_value(parts) {
            self.meta.as_object_mut().expect("object").insert(META_PARTS_KEY.into(), v);
        }
    }

    fn with_parts(mut self, parts: Vec<Part>) -> Self {
        self.set_parts(parts);
        self
    }
}

/// Turn-aware accessors on [`Input`] (`turn` aliases `seq` 1:1 per OOP v1 / Tape compatibility).
pub trait InputTurnExt {
    fn turn(&self) -> u64;
    fn parts(&self) -> Vec<Part>;
    fn turn_state(&self) -> TurnState;
    fn turn_state_arc(&self) -> Arc<TurnState>;
}

impl InputTurnExt for Input {
    fn turn(&self) -> u64 {
        self.seq
    }

    fn parts(&self) -> Vec<Part> {
        self.event.parts()
    }

    fn turn_state(&self) -> TurnState {
        self.ctx().map(ContextTurnExt::turn_state).unwrap_or_default()
    }

    fn turn_state_arc(&self) -> Arc<TurnState> {
        self.ctx().map(ContextTurnExt::turn_state_arc).unwrap_or_default()
    }
}

/// Turn-aware builders & accessors on [`Output`] backed by `state_patch` and [`TurnDirective`].
pub trait OutputTurnExt: Sized {
    fn with_directive(self, dir: TurnDirective) -> Self;
    fn with_decision(self, decision: StepDecision) -> Self;
    fn with_patch(self, patch: StatePatch) -> Self;
    fn with_next(self, next: TurnState) -> Self;
    fn with_retry(self, retry: bool) -> Self;
    fn with_retry_after(self, after_ms: u64) -> Self;
    fn with_park(self, park: TurnPark) -> Self;
    fn with_fail(self, reason: impl Into<String>) -> Self;
    fn with_compact(self, compact: bool) -> Self;
    fn with_model_slot(self, model: Arc<dyn Model>) -> Self;
    fn with_plugin_state<T: Serialize>(self, key: impl Into<String>, val: &T) -> Self;
    fn with_parts(self, parts: Vec<Part>) -> Self;
    fn directive(&self) -> Option<Arc<TurnDirective>>;
    fn decision(&self) -> Option<StepDecision>;
    fn retry(&self) -> bool;
    fn compact(&self) -> bool;
    fn parts(&self) -> Vec<Part>;
    fn set_parts(&mut self, parts: Vec<Part>);
}

impl OutputTurnExt for Output {
    fn with_directive(mut self, dir: TurnDirective) -> Self {
        if dir.is_noop() {
            return self;
        }
        let next = match self.extensions.get::<TurnDirective>() {
            Some(prev) => TurnDirective::merge(&prev, &dir),
            None => dir,
        };
        self.extensions.insert(next);
        self
    }

    fn with_decision(self, decision: StepDecision) -> Self {
        self.with_directive(TurnDirective::from_decision(decision))
    }

    fn with_patch(mut self, patch: StatePatch) -> Self {
        for (k, v) in &patch.plugin_state_patch {
            self.state_patch.insert(k.clone(), Some(v.clone()));
        }
        self.with_directive(TurnDirective::from_patch(patch))
    }

    fn with_next(mut self, next: TurnState) -> Self {
        for (k, v) in &mut self.state_patch {
            if !next.plugin_state.contains_key(k) {
                *v = None;
            }
        }
        for (k, v) in &next.plugin_state {
            self.state_patch.insert(k.clone(), Some(v.clone()));
        }
        self.with_directive(TurnDirective::from_next(next))
    }

    fn with_retry(self, retry: bool) -> Self {
        if !retry {
            return self;
        }
        self.with_directive(TurnDirective { retry: true, ..Default::default() })
    }

    fn with_retry_after(self, after_ms: u64) -> Self {
        self.with_decision(StepDecision::Retry { after_ms: Some(after_ms) })
    }

    fn with_park(self, park: TurnPark) -> Self {
        self.with_decision(StepDecision::Park(park))
    }

    fn with_fail(self, reason: impl Into<String>) -> Self {
        self.with_decision(StepDecision::fail(Some(reason.into())))
    }

    fn with_compact(self, compact: bool) -> Self {
        if !compact {
            return self;
        }
        self.with_directive(TurnDirective { compact: true, ..Default::default() })
    }

    fn with_model_slot(mut self, model: Arc<dyn Model>) -> Self {
        self.extensions.insert(ModelSlot(model));
        self
    }

    fn with_plugin_state<T: Serialize>(mut self, key: impl Into<String>, val: &T) -> Self {
        if let Ok(v) = serde_json::to_value(val) {
            let k = key.into();
            self.state_patch.insert(k.clone(), Some(v.clone()));
            return self.with_directive(TurnDirective {
                mutations: vec![TurnMutation::StatePatch(BTreeMap::from([(k, Some(v))]))],
                ..Default::default()
            });
        }
        self
    }

    fn with_parts(mut self, parts: Vec<Part>) -> Self {
        self.set_parts(parts);
        self
    }

    fn directive(&self) -> Option<Arc<TurnDirective>> {
        self.extensions.get::<TurnDirective>()
    }

    fn decision(&self) -> Option<StepDecision> {
        self.directive().and_then(|d| d.effective_decision())
    }

    fn retry(&self) -> bool {
        self.directive().is_some_and(|d| d.retry)
    }

    fn compact(&self) -> bool {
        self.directive().is_some_and(|d| d.compact)
    }

    fn parts(&self) -> Vec<Part> {
        self.extensions.get::<ToolParts>().map(|p| p.0.clone()).unwrap_or_default()
    }

    fn set_parts(&mut self, parts: Vec<Part>) {
        if parts.is_empty() {
            let _ = self.extensions.remove::<ToolParts>();
        } else {
            self.extensions.insert(ToolParts(parts));
        }
    }
}

fn sync_memory_plugin_state(ctx: &Context, st: &mut TurnState) {
    if ctx.has_state() && !ctx.has_external_state() {
        st.plugin_state = (**ctx.memory_kv()).clone();
    }
    st.shutting_down |= ctx.shutting_down;
}

/// Agent turn/model/trusted-config operations on [`Context`].
pub trait ContextTurnExt {
    fn with_model(model: Arc<dyn Model>) -> Context;
    fn model(&self) -> Option<Arc<dyn Model>>;
    fn set_model(&mut self, model: Arc<dyn Model>) -> &mut Self;
    fn set_model_opt(&mut self, model: Option<Arc<dyn Model>>) -> &mut Self;
    fn system_prompt(&self) -> String;
    fn set_system_prompt(&mut self, prompt: impl Into<String>) -> &mut Self;
    fn trusted(&self) -> Arc<BTreeMap<String, Value>>;
    fn set_trusted(&mut self, key: impl Into<String>, value: impl Into<Value>) -> &mut Self;
    fn set_trusted_map(&mut self, map: Arc<BTreeMap<String, Value>>) -> &mut Self;
    fn remove_trusted(&mut self, key: &str) -> Option<Value>;
    fn turn_state(&self) -> TurnState;
    fn turn_state_arc(&self) -> Arc<TurnState>;
    fn set_turn_state(&mut self, state: TurnState) -> &mut Self;
    fn update_turn_state(&mut self, f: impl FnOnce(&mut TurnState)) -> &mut Self;
    fn pin_wire_tool_specs(&mut self, specs: Vec<Value>) -> &mut Self;
    fn pinned_wire_tool_specs(&self) -> Option<Arc<Vec<Value>>>;
    fn light_snapshot(&self, stop: &CancellationToken) -> Arc<Context>;
    fn plugin_state_get(&self, key: &str) -> Option<Value>;
    fn plugin_state_insert(&mut self, key: impl Into<String>, value: Value) -> &mut Self;
    fn plugin_state_remove(&mut self, key: &str) -> Option<Value>;
    fn sync_turn_state_from_kv(&mut self);
    fn dispatch_turn_event<'a>(
        &'a mut self,
        event: Event,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<TurnDirective, (String, String)>>;
    fn dispatch_turn_event_with<'a, F>(
        &'a mut self,
        event: Event,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
        on_each: F,
    ) -> RefFut<'a, Result<TurnDirective, (String, String)>>
    where
        F: FnMut(&mut Event, &Output) + Send + 'a;
    fn apply_turn_output<'a>(
        &'a mut self,
        out: Output,
        q: &'a EventQueue,
    ) -> RefFut<'a, Result<TurnDirective, String>>;
}

fn sync_active_model_slot_from_hint(ctx: &Context, hint: Option<&Value>) {
    let Some(slot) = ctx.extensions.get::<crate::plugin::ActiveModelSlot>() else {
        return;
    };
    match hint {
        Some(v) => {
            if let Some(m) =
                v.get("model").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            {
                slot.set(Some(m.to_string()));
            }
        }
        None => slot.set(None),
    }
}

/// Build the full ordered [`TurnDirective`] for a single [`Output`], appending any `Output.state_patch`
/// upserts/deletes (e.g. from [`Output::with_state_put`] / [`Output::with_state_delete`]) not already
/// matched by the directive's own trailing mutations.
pub fn effective_turn_directive(out: &Output) -> TurnDirective {
    let mut dir = out.extensions.get::<TurnDirective>().map(|d| (*d).clone()).unwrap_or_default();
    if out.state_patch.is_empty() {
        return dir;
    }
    let mut implied: BTreeMap<String, Option<Value>> = BTreeMap::new();
    let mut has_next = false;
    for m in &dir.mutations {
        match m {
            TurnMutation::Next(next) => {
                has_next = true;
                implied.clear();
                for (k, v) in &next.plugin_state {
                    implied.insert(k.clone(), Some(v.clone()));
                }
            }
            TurnMutation::Patch(patch) => {
                for (k, v) in &patch.plugin_state_patch {
                    implied.insert(k.clone(), Some(v.clone()));
                }
            }
            TurnMutation::StatePatch(sp) => {
                for (k, v) in sp {
                    implied.insert(k.clone(), v.clone());
                }
            }
        }
    }
    let mut trailing: BTreeMap<String, Option<Value>> = BTreeMap::new();
    for (k, v) in &out.state_patch {
        let already = match implied.get(k) {
            Some(prev) => prev == v,
            None => has_next && v.is_none(),
        };
        if !already {
            trailing.insert(k.clone(), v.clone());
        }
    }
    if !trailing.is_empty() {
        dir.mutations.push(TurnMutation::StatePatch(trailing));
    }
    dir
}

async fn commit_ordered_directive(
    ctx: &mut Context,
    mut pre_state: TurnState,
    dir: TurnDirective,
    committed: BTreeMap<String, Option<Value>>,
) -> Result<TurnDirective, String> {
    let _ = ctx.extensions.remove::<TurnDirective>();
    if dir.is_noop() && committed.is_empty() {
        return Ok(dir);
    }
    let pre_keys: std::collections::BTreeSet<String> =
        pre_state.plugin_state.keys().cloned().collect();
    let was_tainted = pre_state.tainted;
    let kv_diff = dir.apply_to(&mut pre_state);
    let mut pending: BTreeMap<String, Option<Value>> = BTreeMap::new();
    for (k, v) in kv_diff {
        if committed.get(&k) == Some(&v) {
            continue;
        }
        if v.is_none() && !pre_keys.contains(&k) && !committed.get(&k).is_some_and(Option::is_some)
        {
            continue;
        }
        pending.insert(k, v);
    }
    if !pending.is_empty() {
        if !ctx.has_state() {
            ctx.enable_memory_state();
        }
        ctx.apply_state_patch(pending.clone()).await?;
    }
    if let Some(opt) = pending.get("model_hint").or_else(|| committed.get("model_hint")) {
        sync_active_model_slot_from_hint(ctx, opt.as_ref());
    }
    if !ctx.has_external_state() && ctx.has_state() {
        pre_state.plugin_state = (**ctx.memory_kv()).clone();
    }
    let newly_tainted = !was_tainted && pre_state.tainted;
    ctx.seq = pre_state.turns;
    ctx.shutting_down = pre_state.shutting_down;
    ctx.extensions.insert(pre_state);
    if newly_tainted {
        ctx.apply_tool_policy_now();
    }
    Ok(dir)
}

impl ContextTurnExt for Context {
    fn with_model(model: Arc<dyn Model>) -> Context {
        let mut ctx = Context::new();
        ctx.enable_memory_state();
        install_host_hooks(&mut ctx);
        ctx.set_model(model);
        ctx
    }

    fn model(&self) -> Option<Arc<dyn Model>> {
        self.extensions.get::<ModelSlot>().map(|s| Arc::clone(&s.0))
    }

    fn set_model(&mut self, model: Arc<dyn Model>) -> &mut Self {
        install_host_hooks(self);
        self.extensions.insert(ModelSlot(model));
        self
    }

    fn set_model_opt(&mut self, model: Option<Arc<dyn Model>>) -> &mut Self {
        match model {
            Some(m) => {
                self.set_model(m);
            }
            None => {
                let _ = self.extensions.remove::<ModelSlot>();
            }
        }
        self
    }

    fn system_prompt(&self) -> String {
        self.extensions.get::<SystemPrompt>().map(|s| s.0.clone()).unwrap_or_default()
    }

    fn set_system_prompt(&mut self, prompt: impl Into<String>) -> &mut Self {
        let s = prompt.into();
        self.extensions.insert(SystemPrompt(s.clone()));
        self.update_turn_state(|st| st.system_prompt = s);
        self
    }

    fn trusted(&self) -> Arc<BTreeMap<String, Value>> {
        self.extensions.get::<TrustedConfig>().map(|t| Arc::clone(&t.0)).unwrap_or_default()
    }

    fn set_trusted(&mut self, key: impl Into<String>, value: impl Into<Value>) -> &mut Self {
        let mut map = self.trusted();
        Arc::make_mut(&mut map).insert(key.into(), value.into());
        self.extensions.insert(TrustedConfig(map));
        self
    }

    fn set_trusted_map(&mut self, map: Arc<BTreeMap<String, Value>>) -> &mut Self {
        self.extensions.insert(TrustedConfig(map));
        self
    }

    fn remove_trusted(&mut self, key: &str) -> Option<Value> {
        let mut map = self.trusted();
        let removed = Arc::make_mut(&mut map).remove(key);
        self.extensions.insert(TrustedConfig(map));
        removed
    }

    fn turn_state(&self) -> TurnState {
        let mut st = self.extensions.get::<TurnState>().map(|s| (*s).clone()).unwrap_or_default();
        sync_memory_plugin_state(self, &mut st);
        if let Some(dir) = self.extensions.get::<TurnDirective>() {
            let kv_diff = dir.apply_to(&mut st);
            if self.has_state() && !self.has_external_state() {
                let kv = self.memory_kv();
                for (k, v) in kv.iter() {
                    if !matches!(kv_diff.get(k), Some(None)) {
                        st.plugin_state.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
            st.shutting_down |= self.shutting_down;
        }
        st
    }

    fn turn_state_arc(&self) -> Arc<TurnState> {
        if !self.extensions.contains::<TurnDirective>() {
            if let Some(st) = self.extensions.get::<TurnState>() {
                let kv_matches = !self.has_state()
                    || self.has_external_state()
                    || st.plugin_state == **self.memory_kv();
                if kv_matches && (st.shutting_down || !self.shutting_down) {
                    return st;
                }
            }
        }
        Arc::new(self.turn_state())
    }

    fn set_turn_state(&mut self, state: TurnState) -> &mut Self {
        install_host_hooks(self);
        self.seq = state.turns;
        self.shutting_down = state.shutting_down;
        if !self.has_external_state() {
            if !state.plugin_state.is_empty() {
                self.enable_memory_state();
            }
            if self.has_state() {
                self.set_memory_kv(state.plugin_state.clone());
            }
        }
        self.extensions.insert(state);
        self
    }

    fn update_turn_state(&mut self, f: impl FnOnce(&mut TurnState)) -> &mut Self {
        let mut st = self.turn_state();
        f(&mut st);
        self.set_turn_state(st)
    }

    fn pin_wire_tool_specs(&mut self, specs: Vec<Value>) -> &mut Self {
        self.extensions.insert(PinnedWireToolSpecs(Arc::new(specs.clone())));
        self.update_turn_state(|st| {
            st.tool_specs = specs;
            st.preserve_wire_tool_specs = true;
        })
    }

    fn pinned_wire_tool_specs(&self) -> Option<Arc<Vec<Value>>> {
        self.extensions.get::<PinnedWireToolSpecs>().map(|p| Arc::clone(&p.0))
    }

    fn light_snapshot(&self, stop: &CancellationToken) -> Arc<Context> {
        let mut cloned = self.clone();
        cloned.cancel = stop.child_token();
        if let Some(st) = cloned.extensions.get::<TurnState>() {
            if !st.messages.is_empty() {
                let mut stripped = (*st).clone();
                stripped.messages = Arc::default();
                cloned.extensions.insert(stripped);
            }
        }
        Arc::new(cloned)
    }

    fn plugin_state_get(&self, key: &str) -> Option<Value> {
        if self.has_state() && !self.has_external_state() {
            self.memory_kv().get(key).cloned()
        } else {
            self.extensions.get::<TurnState>().and_then(|s| s.plugin_state.get(key).cloned())
        }
    }

    fn plugin_state_insert(&mut self, key: impl Into<String>, value: Value) -> &mut Self {
        let k = key.into();
        if k == "model_hint" {
            sync_active_model_slot_from_hint(self, Some(&value));
        }
        if !self.has_external_state() {
            self.enable_memory_state();
            self.memory_put(k.clone(), value.clone());
        }
        let mut st = self.extensions.get::<TurnState>().map(|s| (*s).clone()).unwrap_or_default();
        st.plugin_state.insert(k, value);
        self.extensions.insert(st);
        self
    }

    fn plugin_state_remove(&mut self, key: &str) -> Option<Value> {
        if key == "model_hint" {
            sync_active_model_slot_from_hint(self, None);
        }
        let mut st = self.turn_state();
        let removed = st.plugin_state.remove(key);
        self.set_turn_state(st);
        removed
    }

    fn sync_turn_state_from_kv(&mut self) {
        if self.has_state() && !self.has_external_state() {
            let kv = (**self.memory_kv()).clone();
            let mut st =
                self.extensions.get::<TurnState>().map(|s| (*s).clone()).unwrap_or_default();
            if st.plugin_state != kv {
                if st.plugin_state.get("model_hint") != kv.get("model_hint") {
                    sync_active_model_slot_from_hint(self, kv.get("model_hint"));
                }
                st.plugin_state = kv;
                self.extensions.insert(st);
            }
        }
    }

    fn dispatch_turn_event<'a>(
        &'a mut self,
        event: Event,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<TurnDirective, (String, String)>> {
        self.dispatch_turn_event_with(event, turn, q, stop, |_, _| {})
    }

    fn dispatch_turn_event_with<'a, F>(
        &'a mut self,
        event: Event,
        turn: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
        mut on_each: F,
    ) -> RefFut<'a, Result<TurnDirective, (String, String)>>
    where
        F: FnMut(&mut Event, &Output) + Send + 'a,
    {
        Box::pin(async move {
            install_host_hooks(self);
            if !self.has_state() {
                self.enable_memory_state();
            }
            self.sync_turn_state_from_kv();
            let pre_state = self.turn_state();
            let mut ordered = TurnDirective::default();
            let mut committed: BTreeMap<String, Option<Value>> = BTreeMap::new();
            let _ = self
                .dispatch_event_with(event, turn, q, stop, |ev, o| {
                    let eff = effective_turn_directive(o);
                    if !eff.is_noop() {
                        ordered = TurnDirective::merge(&ordered, &eff);
                    }
                    for (k, v) in &o.state_patch {
                        committed.insert(k.clone(), v.clone());
                    }
                    on_each(ev, o);
                })
                .await?;
            commit_ordered_directive(self, pre_state, ordered, committed)
                .await
                .map_err(|e| ("turn.directive".into(), e))
        })
    }

    fn apply_turn_output<'a>(
        &'a mut self,
        out: Output,
        q: &'a EventQueue,
    ) -> RefFut<'a, Result<TurnDirective, String>> {
        Box::pin(async move {
            install_host_hooks(self);
            if !out.state_patch.is_empty() && !self.has_state() {
                self.enable_memory_state();
            }
            self.sync_turn_state_from_kv();
            let pre_state = self.turn_state();
            let ordered = effective_turn_directive(&out);
            let committed = out.state_patch.clone();
            self.apply_output(out, q).await?;
            commit_ordered_directive(self, pre_state, ordered, committed).await
        })
    }
}

/// Returns `true` when an event explicitly opts out of starting/steering a turn (`payload.turn == false`).
pub fn event_is_non_turn(ev: &Event) -> bool {
    ev.payload["turn"].as_bool() == Some(false)
}

/// Returns `true` when an idle event triggers an LLM turn (`payload.turn`, defaulting to `true`
/// only for `"external"` and `"steer"`).
pub fn event_triggers_turn(ev: &Event) -> bool {
    ev.payload["turn"].as_bool().unwrap_or(matches!(ev.kind.as_str(), "external" | "steer"))
}

/// Overlay live keys from `state: Option<StateFn>` (including in-flight C0 overlay upserts/deletes
/// and external `Store`-backed keys) onto a [`TurnState`] snapshot.
pub async fn overlay_state_keys(
    base: &TurnState,
    state: &Option<StateFn>,
    keys: impl IntoIterator<Item = &str>,
) -> TurnState {
    let mut out = base.clone();
    if state.is_none() {
        return out;
    }
    let mut checked = std::collections::HashSet::new();
    for k in keys {
        if checked.insert(k.to_string()) {
            if let Ok(val) = state_get(state, k).await {
                match val {
                    Some(v) => drop(out.plugin_state.insert(k.to_string(), v)),
                    None => drop(out.plugin_state.remove(k)),
                }
            }
        }
    }
    let existing: Vec<String> = out.plugin_state.keys().cloned().collect();
    for k in existing {
        if checked.insert(k.clone()) {
            if let Ok(val) = state_get(state, &k).await {
                match val {
                    Some(v) => drop(out.plugin_state.insert(k, v)),
                    None => drop(out.plugin_state.remove(&k)),
                }
            }
        }
    }
    out
}

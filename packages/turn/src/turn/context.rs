use super::model::{Message, Model, Part};
use super::state::{StatePatch, StepDecision, TurnDirective, TurnMutation, TurnPark, TurnState};
use crate::install_host_hooks;
use crate::tools::{ensure_tool_call_auth_gate, scope_tool_auth_context, ContextToolExt};
use crate::{CoreModelAdapter, TurnModelAdapter};
pub(crate) use impromptu_core::agent::model::{
    mark_tool_specs_explicit, merge_core_tool_auth_specs, record_explicit_tool_name,
};
pub use impromptu_core::agent::model::{
    effective_turn_directive, overlay_state_keys, EventPartsExt, PinnedWireToolSpecs, SystemPrompt,
};
use impromptu_core::agent::model::{
    has_unmerged_core_tool_auth, insert_turn_plugin_state, light_turn_snapshot,
    push_turn_directive, push_turn_next, push_turn_patch, read_output_directive, read_output_parts,
    read_turn_plugin_state, read_turn_state, sync_core_tool_auth_taint,
    sync_turn_transcript_snapshot, write_output_parts, write_turn_state, LightSnapshotScrubber,
    ModelSlot as CoreModelSlot,
};
use impromptu_core::tool::{
    ToolOutputDirective as CoreToolOutputDirective, TrustedConfig as CoreTrustedConfig,
};
use impromptu_core::{
    lock_or_recover, Context, Event, EventQueue, Extensions, ForkHook, Input, Output, RefFut,
    StateFn, StatePutFn,
};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// Multimodal [`Part`] list carried in [`Output::extensions`] for tool replies and rewrites.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolParts(pub Vec<Part>);

/// Active [`Model`] wrapper (`impromptu_core::agent::model::ModelSlot` stores the canonical slot
/// in [`Context::extensions`] and [`Output::extensions`]).
#[derive(Clone)]
pub struct ModelSlot(pub Arc<dyn Model>);

fn ensure_light_snapshot_scrubber(ctx: &mut Context) {
    if !ctx.extensions.contains::<LightSnapshotScrubber>() {
        let scrub: LightSnapshotScrubber = Arc::new(|cloned| {
            let _ = cloned.extensions.remove::<TurnPartitionStore>();
            let _ = CoreTrustedConfig::take_pending_trace_turn_store(cloned);
        });
        ctx.extensions.insert(scrub);
    }
}

fn insert_partition_store(ctx: &mut Context, store: TurnPartitionStore) {
    ensure_light_snapshot_scrubber(ctx);
    ctx.extensions.insert(store);
}

/// Trusted host-only configuration namespace (`impromptu_core::tool::TrustedConfig` stores the
/// canonical map in [`Context::extensions`]).
#[derive(Debug, Clone, Default)]
pub struct TrustedConfig(pub Arc<BTreeMap<String, Value>>);

const TRUSTED_TURN_STORE_KEY: &str = "turn_store";
const TRUSTED_STORES_KEY: &str = "stores";
const META_WAKE_ORIGIN_KEY: &str = "wake_origin";
const MAX_SAVED_TURN_PARTITIONS: usize = 64;

type PartitionTuple = (String, &'static str, String);

#[derive(Debug, Clone, PartialEq, Eq)]
enum PartitionId {
    Named(PartitionTuple),
    Quarantine,
}

#[derive(Clone, Default)]
struct PartitionSlot {
    messages: Arc<Vec<Message>>,
    plugin_state: BTreeMap<String, Value>,
    tainted: bool,
    preserve_wire_tool_specs: bool,
    system_prompt: String,
    tool_specs: Vec<Value>,
    pinned_wire_tool_specs: Option<Arc<Vec<Value>>>,
    ext_kv: Option<Arc<Mutex<BTreeMap<String, Value>>>>,
}

#[derive(Clone, Default)]
struct TurnPartitionStore {
    active: Option<PartitionId>,
    active_ext_kv: Option<Arc<Mutex<BTreeMap<String, Value>>>>,
    primary: Option<PartitionSlot>,
    primary_state_io: Option<(StateFn, StatePutFn)>,
    saved: BTreeMap<PartitionTuple, PartitionSlot>,
    order: VecDeque<PartitionTuple>,
    suspended: Vec<(PartitionId, PartitionSlot)>,
    ever_partitioned: bool,
}

fn memory_state_io(kv: Arc<Mutex<BTreeMap<String, Value>>>) -> (StateFn, StatePutFn) {
    let r = Arc::clone(&kv);
    let get: StateFn = Arc::new(move |key: String| {
        let val = lock_or_recover(&r).get(&key).cloned();
        Box::pin(async move { Ok(val) })
    });
    let put: StatePutFn = Arc::new(move |patch: BTreeMap<String, Option<Value>>| {
        {
            let mut g = lock_or_recover(&kv);
            for (k, v) in patch {
                match v {
                    Some(val) => drop(g.insert(k, val)),
                    None => drop(g.remove(&k)),
                }
            }
        }
        Box::pin(async { Ok(()) })
    });
    (get, put)
}

fn capture_primary_state_io(ctx: &Context, store: &mut TurnPartitionStore) {
    if !ctx.has_external_state() {
        store.primary_state_io = None;
        return;
    }
    let Some(cur_get) = ctx.state_fn() else {
        return;
    };
    if let Some((ref cached_get, _)) = store.primary_state_io {
        if std::ptr::addr_eq(Arc::as_ptr(cached_get), Arc::as_ptr(&cur_get)) {
            return;
        }
    }
    let mut carrier = ctx.clone();
    carrier.funcs.clear();
    carrier.extensions = Extensions::default();
    carrier.cancel = CancellationToken::new();
    carrier.set_memory_kv(BTreeMap::new());
    let carrier = Arc::new(carrier);
    let orig_put: StatePutFn = Arc::new(move |patch| {
        let mut c = (*carrier).clone();
        Box::pin(async move { c.apply_state_patch(patch).await })
    });
    store.primary_state_io = Some((cur_get, orig_put));
}

fn capture_slot(
    ctx: &Context,
    ext_kv: Option<Arc<Mutex<BTreeMap<String, Value>>>>,
) -> (PartitionSlot, u64, bool) {
    let st = ctx.turn_state();
    let turns = st.turns;
    let shutting_down = st.shutting_down || ctx.shutting_down;
    let slot = PartitionSlot {
        messages: st.messages,
        plugin_state: st.plugin_state,
        tainted: st.tainted,
        preserve_wire_tool_specs: st.preserve_wire_tool_specs,
        system_prompt: st.system_prompt,
        tool_specs: st.tool_specs,
        pinned_wire_tool_specs: ctx.pinned_wire_tool_specs(),
        ext_kv,
    };
    (slot, turns, shutting_down)
}

fn apply_slot(
    ctx: &mut Context,
    slot: PartitionSlot,
    prev_model_hint: Option<&Value>,
    turns: u64,
    shutting_down: bool,
) -> Option<Arc<Mutex<BTreeMap<String, Value>>>> {
    let _ = ctx.extensions.remove::<TurnDirective>();
    let _ = ctx.extensions.remove::<CoreToolOutputDirective>();
    let _ = ctx.extensions.remove::<StepDecision>();
    if prev_model_hint != slot.plugin_state.get("model_hint") {
        sync_active_model_slot_from_hint(ctx, slot.plugin_state.get("model_hint"));
    }
    match slot.pinned_wire_tool_specs {
        Some(specs) => drop(ctx.extensions.insert(PinnedWireToolSpecs(specs))),
        None => drop(ctx.extensions.remove::<PinnedWireToolSpecs>()),
    }
    ctx.set_turn_state(TurnState {
        turns,
        shutting_down,
        tainted: slot.tainted,
        preserve_wire_tool_specs: slot.preserve_wire_tool_specs,
        messages: slot.messages,
        plugin_state: slot.plugin_state,
        system_prompt: slot.system_prompt,
        tool_specs: slot.tool_specs,
    });
    slot.ext_kv
}

impl TurnPartitionStore {
    fn save_named(&mut self, key: PartitionTuple, slot: PartitionSlot) {
        self.order.retain(|k| k != &key);
        self.order.push_back(key.clone());
        self.saved.insert(key, slot);
        while self.saved.len() > MAX_SAVED_TURN_PARTITIONS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.saved.remove(&oldest);
        }
    }

    fn take_named(&mut self, key: &PartitionTuple) -> Option<PartitionSlot> {
        self.order.retain(|k| k != key);
        self.saved.remove(key)
    }

    fn stash_active(&mut self, id: PartitionId, slot: PartitionSlot) {
        if let PartitionId::Named(key) = id {
            self.save_named(key, slot);
        }
    }
}

impl TrustedConfig {
    /// Partition trust tier for the primary `personal` Store.
    pub const TRUST_TIER_OWNER: &'static str = CoreTrustedConfig::TRUST_TIER_OWNER;
    /// Partition trust tier for every shared or non-primary Store.
    pub const TRUST_TIER_SHARED: &'static str = CoreTrustedConfig::TRUST_TIER_SHARED;
    /// Canonical `acl_hash` path segment used when `turn_store.acl_hash` is absent or empty.
    pub const DEFAULT_ACL_HASH: &'static str = CoreTrustedConfig::DEFAULT_ACL_HASH;
    /// Maximum byte length of a validated Store attachment alias.
    pub const MAX_STORE_ALIAS_LEN: usize = CoreTrustedConfig::MAX_STORE_ALIAS_LEN;
    /// Maximum byte length of a validated `acl_hash` partition segment (well below `NAME_MAX`).
    pub const MAX_ACL_HASH_LEN: usize = CoreTrustedConfig::MAX_ACL_HASH_LEN;

    /// Returns `true` when `alias` is a safe Store attachment alias (`1..=64` ASCII
    /// `[A-Za-z0-9_-]`, rejecting `/`, `\`, `.`, `..`, NUL, and whitespace).
    pub fn is_valid_store_alias(alias: &str) -> bool {
        CoreTrustedConfig::is_valid_store_alias(alias)
    }

    /// Validates a partition `trust_tier` segment (`"owner"` or `"shared"`).
    pub fn validate_trust_tier(raw: &str) -> Result<&'static str, String> {
        CoreTrustedConfig::validate_trust_tier(raw)
    }

    /// Normalizes and validates an `acl_hash` segment: empty maps to [`Self::DEFAULT_ACL_HASH`];
    /// non-empty must be `1..=128` ASCII `[A-Za-z0-9_-]` (rejecting `/`, `\`, `.`, `..`, NUL).
    pub fn normalize_acl_hash(raw: &str) -> Result<String, String> {
        CoreTrustedConfig::normalize_acl_hash(raw)
    }

    /// Validates a `(store_alias, trust_tier, acl_hash)` partition tuple fail-closed.
    pub fn validate_partition(
        store_alias: &str,
        trust_tier: &str,
        acl_hash: &str,
    ) -> Result<(String, &'static str, String), String> {
        CoreTrustedConfig::validate_partition(store_alias, trust_tier, acl_hash)
    }

    /// Builds `<state_dir>/partitions/<store_alias>/<trust_tier>/<acl_hash>` after validating
    /// every segment so remote values can never traverse outside `state_dir/partitions/`.
    pub fn partition_dir(
        state_dir: &Path,
        store_alias: &str,
        trust_tier: &str,
        acl_hash: &str,
    ) -> Result<PathBuf, String> {
        CoreTrustedConfig::partition_dir(state_dir, store_alias, trust_tier, acl_hash)
    }

    /// Parses `(origin_alias, trust_tier, acl_hash)` from a raw `turn_store` value, optionally
    /// validating `origin_alias` and clamping `trust_tier` against host `trusted["stores"]`.
    pub fn parse_turn_store_partition(
        raw_scope: Option<&Value>,
        host_stores: Option<&Value>,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        if raw_scope.is_some_and(|v| !v.is_null()) {
            if let Some(Value::Object(map)) = host_stores {
                for entry_val in map.values() {
                    let Some(entry) = entry_val.as_object() else {
                        return Err("permission denied: malformed trusted store entry".into());
                    };
                    if entry.get("primary").is_some_and(|v| !v.is_null() && !v.is_boolean()) {
                        return Err("permission denied: malformed trusted store entry".into());
                    }
                }
            }
        }
        CoreTrustedConfig::parse_turn_store_partition(raw_scope, host_stores)
    }

    /// Parses `(origin_alias, trust_tier, acl_hash)` from `trusted["turn_store"]` against
    /// `trusted["stores"]` (when present).
    pub fn turn_store_partition_key(
        trusted: &BTreeMap<String, Value>,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        Self::parse_turn_store_partition(
            trusted.get(TRUSTED_TURN_STORE_KEY),
            trusted.get(TRUSTED_STORES_KEY),
        )
    }

    /// Returns `Ok(Some((alias, tier, acl_hash)))` strictly for non-default partitions; returns
    /// `Ok(None)` for unscoped turns and primary `personal` turns with default `acl_hash`
    /// (including `origin_remote = true, origin_profile = "personal"`).
    pub fn non_default_turn_partition(
        trusted: &BTreeMap<String, Value>,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        Self::non_default_turn_partition_with_stores(
            trusted.get(TRUSTED_TURN_STORE_KEY),
            trusted.get(TRUSTED_STORES_KEY),
        )
    }

    /// Like [`Self::non_default_turn_partition`] with an explicit out-of-band `host_stores` map.
    pub fn non_default_turn_partition_with_stores(
        raw_scope: Option<&Value>,
        host_stores: Option<&Value>,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        Ok(Self::parse_turn_store_partition(raw_scope, host_stores)?.filter(|(_, tier, acl)| {
            *tier != Self::TRUST_TIER_OWNER || acl != Self::DEFAULT_ACL_HASH
        }))
    }

    /// Returns the active `trusted["turn_store"]` value, or the host-only pre-start trace scope
    /// attached while an idle event is being traced/dispatched before `turn.start`.
    pub fn effective_turn_store(ctx: &Context) -> Option<Value> {
        CoreTrustedConfig::effective_turn_store(ctx)
    }

    /// Resolves the non-default partition for `trace.*` recording, falling back to the
    /// host-only pre-start trace scope when `ctx.trusted()["turn_store"]` is not yet installed.
    pub fn non_default_trace_partition(
        ctx: &Context,
    ) -> Result<Option<(String, &'static str, String)>, String> {
        CoreTrustedConfig::non_default_trace_partition(ctx)
    }

    pub(crate) fn pending_trace_turn_store(ctx: &Context) -> Option<Value> {
        CoreTrustedConfig::pending_trace_turn_store(ctx)
    }

    pub(crate) fn set_pending_trace_turn_store(ctx: &mut Context, scope: Value) {
        ensure_light_snapshot_scrubber(ctx);
        CoreTrustedConfig::set_pending_trace_turn_store(ctx, scope);
    }

    pub(crate) fn take_pending_trace_turn_store(ctx: &mut Context) -> Option<Value> {
        CoreTrustedConfig::take_pending_trace_turn_store(ctx)
    }

    pub(crate) fn is_in_non_default_partition(ctx: &Context) -> bool {
        ctx.extensions.get::<TurnPartitionStore>().is_some_and(|s| s.active.is_some())
    }

    pub(crate) fn has_ever_partitioned(ctx: &Context) -> bool {
        ctx.extensions.get::<TurnPartitionStore>().is_some_and(|s| s.ever_partitioned)
    }

    pub(crate) fn activate_turn_partition(
        ctx: &mut Context,
        scope: &Value,
        base_prompt: &str,
        base_tools: &[Value],
    ) {
        let trusted = ctx.trusted();
        let target = match Self::non_default_turn_partition_with_stores(
            Some(scope),
            trusted.get(TRUSTED_STORES_KEY),
        ) {
            Ok(None) => {
                Self::restore_primary_partition(ctx);
                return;
            }
            Ok(Some(key)) => PartitionId::Named(key),
            Err(_) => PartitionId::Quarantine,
        };
        let mut store = ctx
            .extensions
            .get::<TurnPartitionStore>()
            .map_or_else(TurnPartitionStore::default, |s| (*s).clone());
        if matches!((&store.active, &target), (Some(PartitionId::Named(a)), PartitionId::Named(b)) if a == b)
        {
            return;
        }
        let (cur_slot, turns, shutting_down) = match store.active.take() {
            None => {
                capture_primary_state_io(ctx, &mut store);
                capture_slot(ctx, None)
            }
            Some(prev_id) => {
                let prev_kv = store.active_ext_kv.take();
                let (slot, t, sd) = capture_slot(ctx, prev_kv);
                let hint = slot.plugin_state.get("model_hint").cloned();
                store.stash_active(prev_id, slot);
                let mut dummy = PartitionSlot::default();
                if let Some(h) = hint {
                    dummy.plugin_state.insert("model_hint".into(), h);
                }
                (dummy, t, sd)
            }
        };
        let prev_hint = cur_slot.plugin_state.get("model_hint").cloned();
        if store.primary.is_none() {
            store.primary = Some(cur_slot);
        }
        let mut next_slot = match &target {
            PartitionId::Named(key) => store.take_named(key),
            PartitionId::Quarantine => None,
        }
        .unwrap_or_else(|| PartitionSlot {
            system_prompt: base_prompt.to_string(),
            tool_specs: base_tools.to_vec(),
            ..PartitionSlot::default()
        });
        if store.primary_state_io.is_some() {
            let kv = next_slot
                .ext_kv
                .get_or_insert_with(|| Arc::new(Mutex::new(next_slot.plugin_state.clone())))
                .clone();
            let (get, put) = memory_state_io(kv);
            ctx.set_state_io(get, put);
        }
        store.active_ext_kv =
            apply_slot(ctx, next_slot, prev_hint.as_ref(), turns, shutting_down);
        store.active = Some(target);
        store.ever_partitioned = true;
        insert_partition_store(ctx, store);
    }

    pub(crate) fn restore_primary_partition(ctx: &mut Context) {
        let Some(existing) = ctx.extensions.get::<TurnPartitionStore>() else {
            return;
        };
        if existing.active.is_none() && existing.suspended.is_empty() {
            return;
        }
        let mut store = (*existing).clone();
        for (id, slot) in std::mem::take(&mut store.suspended) {
            store.stash_active(id, slot);
        }
        if let Some(active_id) = store.active.take() {
            let active_kv = store.active_ext_kv.take();
            let (cur_slot, turns, shutting_down) = capture_slot(ctx, active_kv);
            let prev_hint = cur_slot.plugin_state.get("model_hint").cloned();
            store.stash_active(active_id, cur_slot);
            if let Some((ref get, ref put)) = store.primary_state_io {
                ctx.set_state_io(Arc::clone(get), Arc::clone(put));
            }
            if let Some(primary) = store.primary.take() {
                let _ = apply_slot(ctx, primary, prev_hint.as_ref(), turns, shutting_down);
            }
        }
        insert_partition_store(ctx, store);
    }

    pub(crate) fn suspend_to_primary_partition(ctx: &mut Context) -> bool {
        let Some(existing) = ctx.extensions.get::<TurnPartitionStore>() else {
            return false;
        };
        if existing.active.is_none() {
            return false;
        }
        let mut store = (*existing).clone();
        let Some(active_id) = store.active.take() else {
            return false;
        };
        let active_kv = store.active_ext_kv.take();
        let (cur_slot, turns, shutting_down) = capture_slot(ctx, active_kv);
        let prev_hint = cur_slot.plugin_state.get("model_hint").cloned();
        store.suspended.push((active_id, cur_slot));
        if let Some((ref get, ref put)) = store.primary_state_io {
            ctx.set_state_io(Arc::clone(get), Arc::clone(put));
        }
        if let Some(primary) = store.primary.take() {
            let _ = apply_slot(ctx, primary, prev_hint.as_ref(), turns, shutting_down);
        }
        insert_partition_store(ctx, store);
        true
    }

    pub(crate) fn resume_suspended_partition(ctx: &mut Context) {
        let Some(existing) = ctx.extensions.get::<TurnPartitionStore>() else {
            return;
        };
        let mut store = (*existing).clone();
        let Some((id, mut slot)) = store.suspended.pop() else {
            return;
        };
        if store.active.is_none() {
            capture_primary_state_io(ctx, &mut store);
        }
        let prev_kv = store.active_ext_kv.take();
        let (cur_slot, turns, shutting_down) = capture_slot(ctx, prev_kv);
        let prev_hint = cur_slot.plugin_state.get("model_hint").cloned();
        match store.active.take() {
            None => store.primary = Some(cur_slot),
            Some(prev_id) => store.stash_active(prev_id, cur_slot),
        }
        if store.primary_state_io.is_some() {
            let kv = slot
                .ext_kv
                .get_or_insert_with(|| Arc::new(Mutex::new(slot.plugin_state.clone())))
                .clone();
            let (get, put) = memory_state_io(kv);
            ctx.set_state_io(get, put);
        }
        store.active_ext_kv = apply_slot(ctx, slot, prev_hint.as_ref(), turns, shutting_down);
        store.active = Some(id);
        insert_partition_store(ctx, store);
    }
}

enum ScopedEmitMode {
    Passthrough,
    Stamp(Value),
    DropScoped,
}

fn scoped_emit_mode(ctx: &Context) -> ScopedEmitMode {
    let trusted = ctx.trusted();
    let pending = TrustedConfig::pending_trace_turn_store(ctx);
    let Some(raw) = trusted
        .get(TRUSTED_TURN_STORE_KEY)
        .filter(|v| !v.is_null())
        .or(pending.as_ref())
    else {
        return ScopedEmitMode::Passthrough;
    };
    match TrustedConfig::non_default_turn_partition_with_stores(
        Some(raw),
        trusted.get(TRUSTED_STORES_KEY),
    ) {
        Ok(None) => ScopedEmitMode::Passthrough,
        Ok(Some((alias, tier, acl))) => {
            let mut wo = json!({
                "store_alias": alias,
                "origin_profile": if tier == TrustedConfig::TRUST_TIER_OWNER { "personal" } else { "shared" },
                "acl_hash": if acl == TrustedConfig::DEFAULT_ACL_HASH { "" } else { acl.as_str() },
            });
            if tier == TrustedConfig::TRUST_TIER_OWNER {
                wo["primary"] = json!(true);
            }
            if let Some(pk) = raw
                .get("partition_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                wo["partition_key"] = json!(pk);
            }
            ScopedEmitMode::Stamp(wo)
        }
        Err(_) => ScopedEmitMode::DropScoped,
    }
}

fn flush_scoped_emits(staged: &EventQueue, target: &EventQueue, mode: &ScopedEmitMode) {
    while let Some(mut ev) = staged.try_pop() {
        let is_scoped_kind = ev.kind.starts_with("trace.")
            || matches!(ev.kind.as_str(), "compaction.done" | "compaction.limit_reached");
        let has_wo = ev.meta.get(META_WAKE_ORIGIN_KEY).is_some_and(|v| !v.is_null());
        if is_scoped_kind && !has_wo {
            match mode {
                ScopedEmitMode::Passthrough => {}
                ScopedEmitMode::Stamp(wo) => {
                    if !ev.meta.is_object() {
                        ev.meta = Value::Object(Map::new());
                    }
                    ev.meta
                        .as_object_mut()
                        .expect("object")
                        .insert(META_WAKE_ORIGIN_KEY.into(), wo.clone());
                }
                ScopedEmitMode::DropScoped => continue,
            }
        }
        target.push(ev);
    }
}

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
        if let Some(parent_slot) = parent.extensions.get::<CoreModelSlot>() {
            let child_slot = child.extensions.get::<CoreModelSlot>();
            if let Some(cs) = child_slot.filter(|cs| !Arc::ptr_eq(cs, &parent_slot)) {
                // An earlier fork hook (e.g. a plugin installed before `Turn`) already replaced
                // the child's canonical `ModelSlot`; keep it and bind its `ActiveModelSlot`.
                forked_slot = cs.0.active_model_slot();
            } else if let Some(forked) = parent_slot.0.fork() {
                forked_slot = forked.active_model_slot();
                child.extensions.insert(CoreModelSlot(forked));
            }
        }
        if let Some(st) = parent.extensions.get::<TurnState>() {
            let mut next = (*st).clone();
            next.preserve_wire_tool_specs = false;
            trim_trailing_unanswered_tool_calls(&mut next.messages);
            sync_turn_transcript_snapshot(child, &next);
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
        let _ = child.extensions.remove::<CoreToolOutputDirective>();
        let _ = child.extensions.remove::<StepDecision>();
        let _ = CoreTrustedConfig::take_pending_trace_turn_store(child);
        if let Some(parts) = child.extensions.remove::<TurnPartitionStore>() {
            if let Some(ref kv) = parts.active_ext_kv {
                let snap = lock_or_recover(kv).clone();
                let (get, put) = memory_state_io(Arc::new(Mutex::new(snap)));
                child.set_state_io(get, put);
            }
        }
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
    fn with_directive(self, dir: TurnDirective) -> Self {
        push_turn_directive(self, dir)
    }

    fn with_decision(self, decision: StepDecision) -> Self {
        self.with_directive(TurnDirective::from_decision(decision))
    }

    fn with_patch(self, patch: StatePatch) -> Self {
        push_turn_patch(self, patch)
    }

    fn with_next(self, next: TurnState) -> Self {
        push_turn_next(self, next)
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
        self.extensions.insert(CoreModelSlot(Arc::new(TurnModelAdapter(model))));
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
        read_output_directive(self)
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
        if let Some(p) = self.extensions.get::<ToolParts>() {
            return p.0.clone();
        }
        read_output_parts(self)
    }

    fn set_parts(&mut self, parts: Vec<Part>) {
        let _ = self.extensions.remove::<ToolParts>();
        write_output_parts(self, parts);
    }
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

async fn commit_ordered_directive(
    ctx: &mut Context,
    mut pre_state: TurnState,
    dir: TurnDirective,
    committed: BTreeMap<String, Option<Value>>,
) -> Result<TurnDirective, String> {
    let _ = ctx.extensions.remove::<TurnDirective>();
    let _ = ctx.extensions.remove::<CoreToolOutputDirective>();
    let _ = ctx.extensions.remove::<StepDecision>();
    if dir.is_noop() && committed.is_empty() {
        return Ok(dir);
    }
    let pre_keys: std::collections::BTreeSet<String> =
        pre_state.plugin_state.keys().cloned().collect();
    let was_tainted = pre_state.tainted;
    let prev_tool_specs = pre_state.tool_specs.clone();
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
    let next_tainted = pre_state.tainted;
    let specs_changed = pre_state.preserve_wire_tool_specs || pre_state.tool_specs != prev_tool_specs;
    ctx.seq = pre_state.turns;
    ctx.shutting_down = pre_state.shutting_down;
    sync_turn_transcript_snapshot(ctx, &pre_state);
    ctx.extensions.insert(pre_state);
    sync_core_tool_auth_taint(ctx, next_tainted);
    if specs_changed {
        mark_tool_specs_explicit(ctx);
    }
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
        self.extensions
            .get::<CoreModelSlot>()
            .map(|s| Arc::new(CoreModelAdapter(Arc::clone(&s.0))) as Arc<dyn Model>)
    }

    fn set_model(&mut self, model: Arc<dyn Model>) -> &mut Self {
        install_host_hooks(self);
        self.extensions.insert(CoreModelSlot(Arc::new(TurnModelAdapter(model))));
        self
    }

    fn set_model_opt(&mut self, model: Option<Arc<dyn Model>>) -> &mut Self {
        match model {
            Some(m) => {
                self.set_model(m);
            }
            None => {
                let _ = self.extensions.remove::<CoreModelSlot>();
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
        CoreTrustedConfig::get_from(self)
    }

    fn set_trusted(&mut self, key: impl Into<String>, value: impl Into<Value>) -> &mut Self {
        ensure_tool_call_auth_gate(self);
        CoreTrustedConfig::set_on(self, key, value);
        self
    }

    fn set_trusted_map(&mut self, map: Arc<BTreeMap<String, Value>>) -> &mut Self {
        ensure_tool_call_auth_gate(self);
        CoreTrustedConfig::set_map_on(self, map);
        self
    }

    fn remove_trusted(&mut self, key: &str) -> Option<Value> {
        CoreTrustedConfig::remove_from(self, key)
    }

    fn turn_state(&self) -> TurnState {
        read_turn_state(self)
    }

    fn turn_state_arc(&self) -> Arc<TurnState> {
        if !self.extensions.contains::<TurnDirective>() {
            if let Some(st) = self.extensions.get::<TurnState>() {
                let kv_matches = !self.has_state()
                    || self.has_external_state()
                    || st.plugin_state == **self.memory_kv();
                if kv_matches
                    && (st.shutting_down || !self.shutting_down)
                    && !has_unmerged_core_tool_auth(self, &st)
                {
                    return st;
                }
            }
        }
        Arc::new(self.turn_state())
    }

    fn set_turn_state(&mut self, state: TurnState) -> &mut Self {
        install_host_hooks(self);
        write_turn_state(self, state);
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
        });
        mark_tool_specs_explicit(self);
        self
    }

    fn pinned_wire_tool_specs(&self) -> Option<Arc<Vec<Value>>> {
        self.extensions.get::<PinnedWireToolSpecs>().map(|p| Arc::clone(&p.0))
    }

    fn light_snapshot(&self, stop: &CancellationToken) -> Arc<Context> {
        light_turn_snapshot(self, stop)
    }

    fn plugin_state_get(&self, key: &str) -> Option<Value> {
        read_turn_plugin_state(self, key)
    }

    fn plugin_state_insert(&mut self, key: impl Into<String>, value: Value) -> &mut Self {
        let k = key.into();
        if k == "model_hint" {
            sync_active_model_slot_from_hint(self, Some(&value));
        }
        insert_turn_plugin_state(self, k, value);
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
            sync_turn_transcript_snapshot(self, &pre_state);
            let mut ordered = TurnDirective::default();
            let mut committed: BTreeMap<String, Option<Value>> = BTreeMap::new();
            let mut auth_ctx = self.light_snapshot(&self.cancel);
            if auth_ctx.trusted().get(TRUSTED_TURN_STORE_KEY).is_none_or(Value::is_null) {
                if let Some(pending) = TrustedConfig::pending_trace_turn_store(self) {
                    Arc::make_mut(&mut auth_ctx).set_trusted(TRUSTED_TURN_STORE_KEY, pending);
                }
            }
            let emit_mode = scoped_emit_mode(self);
            let staged_q = (!matches!(emit_mode, ScopedEmitMode::Passthrough))
                .then(EventQueue::default);
            let dispatch_q = staged_q.as_ref().unwrap_or(q);
            let res = scope_tool_auth_context(
                auth_ctx,
                self.dispatch_event_with(event, turn, dispatch_q, stop, |ev, o| {
                    let eff = effective_turn_directive(o);
                    if !eff.is_noop() {
                        ordered = TurnDirective::merge(&ordered, &eff);
                    }
                    for (k, v) in &o.state_patch {
                        committed.insert(k.clone(), v.clone());
                    }
                    on_each(ev, o);
                }),
            )
            .await;
            if let Some(ref sq) = staged_q {
                flush_scoped_emits(sq, q, &emit_mode);
            }
            let _ = res?;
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

#[cfg(test)]
mod light_snapshot_tests {
    use super::*;

    #[test]
    fn core_light_turn_snapshot_scrubs_partition_and_pending_trace_state() {
        let mut ctx = Context::new();
        ctx.set_turn_state(TurnState {
            messages: Arc::new(vec![Message::user("secret")]),
            ..Default::default()
        });
        insert_partition_store(&mut ctx, TurnPartitionStore { ever_partitioned: true, ..Default::default() });
        TrustedConfig::set_pending_trace_turn_store(&mut ctx, json!({"alias": "team-a"}));

        let snap = light_turn_snapshot(&ctx, &CancellationToken::new());
        assert!(!snap.extensions.contains::<TurnPartitionStore>());
        assert!(TrustedConfig::pending_trace_turn_store(&snap).is_none());
        assert!(snap.extensions.get::<TurnState>().unwrap().messages.is_empty());
        assert!(ctx.extensions.contains::<TurnPartitionStore>());
        assert!(TrustedConfig::pending_trace_turn_store(&ctx).is_some());
    }
}

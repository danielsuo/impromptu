//! Store agent lifecycle wiring, spec registration, and Store-routed Actor tools.

use super::review_reconcile::{InReviewReconcileConfig, InReviewReconciler};
use super::ActorBridge;
use crate::actors::{
    actor_get, actor_handles_for, actor_upsert, actor_upsert_host_spawn,
    agent_list, eval_actor_liveness, mark_actor_offline, set_working_on, strip_agent_prefix,
    touch_actor_heartbeat, Actor, ActorUpsertReq,
};
use crate::edges::{configure_swarm_store, with_swarm_watch_defaults, DEFAULT_STALE_AFTER_SECS};
use crate::process::{depth_from_env, opt_trimmed, parent_from_env};
use crate::review_gate::DEFAULT_REVIEWER_ROLE_TAG;
use crate::spawn::PROC_SCHEME;
use crate::tools::register_swarm_domain_tools;
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Func, Input, Output};
use impromptu_core::config::{
    append_system_prompt,
    config_path,
    resolve_path,
};
use impromptu_turn::ContextTurnExt;
use impromptu_store::{
    caller_for_store_ctx, ensure_store_daemon_for_target, epoch_now_ms, is_memory_target,
    is_remote_store_target, parse_store_override, parse_stores_value,
    resolve_shared_store_socket_path, store_tool_routed, watcher::STEER_EVENT_KIND, AttachedStore,
    Caller, EphemeralStore, EphemeralStoreDir, EphemeralStoreMode, RpcStoreOpener, Store,
    StoreAdapter, StoreAttachment, StoreConfig, StoreEvent, StoreOpener, StoreRouter, StoreSlot,
    StoreTarget, StoreWatcher, StoreWatcherConfig, StoreWatcherHooks, DEFAULT_STORE_ALIAS,
    DEFAULT_STORE_EVENT_KIND, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_ENV,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

/// Shared slot installed in `ctx.extensions` when a standing role has `max_forks > 0`, then bound
/// by [`ActorBridge::register`] so the wrapped `StoreWatcher` intercepts `wake.deliver` through the
/// exact same [`crate::role_fork::RoleForkCoordinator`] as `relay_wake_deliver`.
#[derive(Clone, Default)]
pub(super) struct RoleForkWatcherSlot(Arc<RwLock<Option<ActorBridge>>>);

impl RoleForkWatcherSlot {
    pub(super) fn bind(&self, bridge: ActorBridge) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Some(bridge);
    }

    fn get(&self) -> Option<ActorBridge> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Marker installed in `ctx.extensions` when a primary turn-triggering `StoreWatcher` is left
/// without a fork-intercepting [`RoleForkWatcherSlot`], so `ActorBridge::relay_wake_deliver` will
/// not spawn a self prefix fork for a wake the watcher unconditionally delivers to trunk.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct UnwrappedPrimaryWatcher;

#[derive(Clone)]
struct ForkAwareWatcherSpec {
    alias: String,
    store: Store,
    principal: String,
    cfg: StoreWatcherConfig,
    shutdown_targets: Vec<String>,
    control_kinds: Vec<String>,
    cursor: Option<Arc<DeferredWatcherCursor>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreAgentSpec {
    pub model: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone)]
pub struct WiredStore {
    pub alias: String,
    pub store: Store,
    pub path: Option<PathBuf>,
    pub principal: Option<String>,
    pub role: Option<String>,
    pub primary: bool,
    pub watcher_bg: bool,
}

#[derive(Default)]
pub struct StoreWiringOpts<'a> {
    pub cfg_path: Option<&'a Path>,
    pub store_override: Option<&'a Path>,
    pub store_overrides: &'a [String],
    pub principal: Option<&'a str>,
    pub fallback_principal: Option<&'a str>,
    pub role: Option<&'a str>,
    pub watch_targets: &'a [String],
    pub force_keep_alive_watch: bool,
    pub register_spec: Option<StoreAgentSpec>,
    pub host_shared_store: bool,
    pub auto_shared_store: bool,
    pub store_socket: Option<&'a Path>,
    /// Optional zero-setup ephemeral Store attached when no `[store]` / `--store` is configured.
    /// `:memory:` produces zero files/sockets; `TempSqlite` allocates a unique `0700` auto-temp
    /// `store.db` whose RAII cleanup guard lives in [`StoreWireResult::ephemeral_dirs`].
    pub ephemeral_when_unconfigured: Option<EphemeralStoreMode>,
}

#[derive(Default)]
pub struct StoreWireResult {
    pub watcher_bg: bool,
    pub effective_principal: Option<String>,
    pub resolved_store_path: Option<PathBuf>,
    pub resolved_role: Option<String>,
    pub resolved_model: Option<String>,
    pub store: Option<Store>,
    pub stores: Vec<WiredStore>,
    pub store_socket: Option<PathBuf>,
    /// `true` when the primary Store is a zero-setup ephemeral `:memory:` or `:temp:` Store.
    pub ephemeral: bool,
    /// RAII cleanup guards for any `:temp:` / `TempSqlite` auto-temp `store.db` directories.
    pub ephemeral_dirs: Vec<EphemeralStoreDir>,
}

pub const REPLY_BOUNDARY_PROMPT: &str =
    "Reply Boundary: internal thinking, tool calls, and turn deltas remain in Tape/TraceDb; use `store_reply` for explicit user-facing or thread replies (passing `waiting_on=[\"human:<id>\"]` whenever asking a human a question, confirmation, or decision, or `waiting_on=[]` when non-blocking) and `store_conversation` to read conversation messages.";

/// Runs ahead of default-priority `store.event` / `steer` hooks so a delivered turn-triggering
/// event is tracked even when a later policy hook denies it (keeping `agent-store-lifecycle` at
/// priority `0` so `app.shutdown` ordering against `imp.run.heartbeat_stop` stays unchanged).
const AGENT_STORE_CURSOR_PRIORITY: i32 = -100;

/// Maximum times a single uncommitted turn-triggering `StoreEvent` `seq` may be dispatched across
/// hard crashes before `agent-store-cursor` denies and advances past it to prevent crash loops.
/// Graceful shutdowns (`stopping` / `force_stop`) refund the in-flight attempt.
pub const MAX_WAKE_CRASH_ATTEMPTS: u32 = 3;
const MAX_TRACKED_WAKE_ATTEMPTS: usize = 64;
const MAX_COMPLETED_DISPATCH_IDS: usize = 256;
const WAKE_ATTEMPTS_STATE_KEY: &str = "wake-attempts";
pub const EVENT_WAKE_RETRY_EXHAUSTED: &str = "wake.retry_exhausted";

#[derive(Default)]
struct DeferredCursorState {
    /// Emitted turn-triggering `StoreEvent` seqs not yet committed by a finished turn.
    unacked: BTreeSet<u64>,
    /// Subset of `unacked` currently owned by an in-flight prefix fork (keeps `watcher_cursors`
    /// behind the fork wake until the fork records completion or emits a durable recovery wake).
    fork_held: BTreeSet<u64>,
    /// Seqs already executed in a committed trunk turn during this process lifetime (used to dedup
    /// a trailing `fork_recovery` wake whose original `seq` was already replayed directly on trunk).
    trunk_completed: BTreeSet<u64>,
    /// Subset of `unacked` dispatched into the currently active turn.
    delivered_in_turn: BTreeSet<u64>,
    /// Highest turn-triggering `seq` committed on trunk (flushed into `consumed_wake_seq` once all
    /// earlier `unacked` seqs drain).
    max_committed_turn_seq: u64,
    /// Durable `wake.deliver` seqs mirrored for direct `parent_sink` fork recovery/follow-up
    /// pushes (`fork_dispatch_id -> seq`), held unacked until that pushed turn completes.
    dispatch_seqs: BTreeMap<String, u64>,
    /// `fork_dispatch_id`s delivered into the currently active turn.
    delivered_dispatches: BTreeSet<String>,
    /// Recently completed `fork_dispatch_id`s whose mirrored `StoreEvent` may arrive afterwards.
    completed_dispatches: std::collections::VecDeque<String>,
    /// Highest `seq` passed to `cursor_advance` by `StoreWatcher`.
    staged_head: u64,
    /// Highest `seq` known to be persisted in `watcher_cursors`.
    committed: u64,
}

#[derive(Default)]
struct CommittedTurnSeqs {
    delivered: Vec<u64>,
    max_committed_seq: Option<u64>,
    max_contiguous_seq: Option<u64>,
    out_of_order: Vec<u64>,
}

/// Defers `watcher_cursors` persistence past emitted turn-triggering events until a non-stopping,
/// non-`force_stop` `turn.done`, giving watched agents at-least-once delivery across mid-turn
/// crashes and restarts without skipping queued events or replaying completed turns.
#[derive(Default)]
struct DeferredWatcherCursor {
    state: Mutex<DeferredCursorState>,
    /// Serializes `watcher_cursor_get` -> `watcher_cursor_set` across the watcher I/O thread and
    /// `turn.done` blocking tasks without blocking async `mark_delivered` / `has_unacked` calls.
    write_lock: Mutex<()>,
}

impl DeferredWatcherCursor {
    fn observe_persisted(&self, seq: u64) {
        let mut st = lock_or_recover(&self.state);
        st.committed = st.committed.max(seq);
    }

    fn has_unacked(&self) -> bool {
        let st = lock_or_recover(&self.state);
        st.unacked.iter().any(|s| !st.fork_held.contains(s))
    }

    fn has_unacked_any(&self) -> bool {
        !lock_or_recover(&self.state).unacked.is_empty()
    }

    fn has_unacked_or_completed_trunk_seq(&self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let st = lock_or_recover(&self.state);
        (st.unacked.contains(&seq) && !st.fork_held.contains(&seq))
            || st.trunk_completed.contains(&seq)
    }

    fn hold_for_fork(&self, seq: u64) {
        if seq == 0 {
            return;
        }
        let mut st = lock_or_recover(&self.state);
        if st.unacked.contains(&seq) {
            st.fork_held.insert(seq);
        }
    }

    fn persist_monotonic(&self, store: &Store, principal: &str, seq: u64) -> Result<u64, String> {
        let _guard = lock_or_recover(&self.write_lock);
        let latest = crate::edges::watcher_cursor_get(store, principal)?.unwrap_or(0);
        if seq > latest {
            crate::edges::watcher_cursor_set(store, principal, seq)?;
            Ok(seq)
        } else {
            Ok(latest)
        }
    }

    fn advance(
        &self,
        store: &Store,
        principal: &str,
        seq: u64,
        emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        let flush_target = {
            let mut st = lock_or_recover(&self.state);
            st.staged_head = st.staged_head.max(seq);
            for &s in emitted_turn_seqs {
                if s > st.committed {
                    st.unacked.insert(s);
                }
            }
            (st.unacked.is_empty() && st.staged_head > st.committed).then_some(st.staged_head)
        };
        if let Some(target) = flush_target {
            let persisted = self.persist_monotonic(store, principal, target)?;
            self.observe_persisted(persisted);
        }
        Ok(())
    }

    fn mark_delivered(&self, seq: u64) -> bool {
        let mut st = lock_or_recover(&self.state);
        if st.unacked.contains(&seq) {
            st.delivered_in_turn.insert(seq);
            true
        } else {
            false
        }
    }

    fn max_delivered_in_turn(&self) -> Option<u64> {
        lock_or_recover(&self.state).delivered_in_turn.iter().copied().max()
    }

    fn discard_turn(&self) -> Vec<u64> {
        let mut st = lock_or_recover(&self.state);
        st.delivered_dispatches.clear();
        std::mem::take(&mut st.delivered_in_turn).into_iter().collect()
    }

    /// Acknowledges a single `seq` intercepted outside the trunk's turn loop (e.g. routed to a
    /// prefix fork or deduplicated against a direct `parent_sink` push) and advances the persisted
    /// cursor up to the next still-unacked turn event.
    fn ack_seq(&self, store: &Store, principal: &str, seq: u64) -> Result<(), String> {
        let target = {
            let mut st = lock_or_recover(&self.state);
            st.unacked.remove(&seq);
            st.fork_held.remove(&seq);
            st.delivered_in_turn.remove(&seq);
            let safe = match st.unacked.first().copied() {
                Some(oldest) => oldest.saturating_sub(1),
                None => st.staged_head,
            };
            (safe > st.committed).then_some(safe)
        };
        if let Some(safe) = target {
            let persisted = self.persist_monotonic(store, principal, safe)?;
            self.observe_persisted(persisted);
            let _ = crate::activity::advance_consumed_wake_seq(store, principal, persisted);
        }
        Ok(())
    }

    fn commit_turn(&self, store: &Store, principal: &str) -> Result<CommittedTurnSeqs, String> {
        let (target, report) = {
            let mut st = lock_or_recover(&self.state);
            let mut delivered = std::mem::take(&mut st.delivered_in_turn);
            let dispatches = std::mem::take(&mut st.delivered_dispatches);
            for id in dispatches {
                if let Some(seq) = st.dispatch_seqs.remove(&id) {
                    delivered.insert(seq);
                }
                st.completed_dispatches.push_back(id);
                while st.completed_dispatches.len() > MAX_COMPLETED_DISPATCH_IDS {
                    st.completed_dispatches.pop_front();
                }
            }
            for &s in &delivered {
                st.unacked.remove(&s);
                st.fork_held.remove(&s);
                st.trunk_completed.insert(s);
                while st.trunk_completed.len() > MAX_COMPLETED_DISPATCH_IDS {
                    st.trunk_completed.pop_first();
                }
                st.max_committed_turn_seq = st.max_committed_turn_seq.max(s);
            }
            {
                let DeferredCursorState { dispatch_seqs, unacked, .. } = &mut *st;
                dispatch_seqs.retain(|_, seq| unacked.contains(seq));
            }
            let oldest = st.unacked.first().copied();
            let (safe, max_contiguous_seq, out_of_order) = match oldest {
                Some(old) => (
                    old.saturating_sub(1),
                    Some(old.saturating_sub(1)),
                    delivered.iter().copied().filter(|&s| s > old).collect(),
                ),
                None => (st.staged_head, None, Vec::new()),
            };
            let max_committed_seq =
                (st.max_committed_turn_seq > 0).then_some(st.max_committed_turn_seq);
            (
                (safe > st.committed).then_some(safe),
                CommittedTurnSeqs {
                    delivered: delivered.into_iter().collect(),
                    max_committed_seq,
                    max_contiguous_seq,
                    out_of_order,
                },
            )
        };
        if let Some(safe) = target {
            let persisted = self.persist_monotonic(store, principal, safe)?;
            self.observe_persisted(persisted);
        }
        Ok(report)
    }
}

fn wake_attempts_node_id(principal: &str) -> Option<(String, String)> {
    let bare = strip_agent_prefix(principal).trim();
    if bare.is_empty() {
        return None;
    }
    let owner = crate::actors::canonical_actor_id(bare).ok()?;
    if !owner.starts_with("agent:") {
        return None;
    }
    let id = impromptu_store::format_state_node_id(&owner, WAKE_ATTEMPTS_STATE_KEY).ok()?;
    Some((owner, id))
}

fn mutate_wake_attempts(
    store: &Store,
    principal: &str,
    mut f: impl FnMut(&mut BTreeMap<u64, u32>) -> bool,
) -> Option<BTreeMap<u64, u32>> {
    let (owner, id) = wake_attempts_node_id(principal)?;
    let existing = store.node_get(&id).ok().flatten().filter(|n| !n.deleted && n.owner == owner);
    let mut map: BTreeMap<u64, u32> = existing
        .as_ref()
        .and_then(|n| n.body.get("attempts"))
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| Some((k.parse::<u64>().ok()?, v.as_u64()? as u32)))
                .collect()
        })
        .unwrap_or_default();
    if !f(&mut map) {
        return Some(map);
    }
    while map.len() > MAX_TRACKED_WAKE_ATTEMPTS {
        if let Some(oldest) = map.keys().next().copied() {
            map.remove(&oldest);
        }
    }
    let caller = Caller::new(strip_agent_prefix(principal));
    let op = if map.is_empty() {
        if existing.is_none() {
            return Some(map);
        }
        impromptu_store::CommitOp::DeleteNode { id, actor: owner }
    } else {
        let obj: serde_json::Map<String, Value> =
            map.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        impromptu_store::CommitOp::PutNode {
            id: Some(id),
            tags: vec!["state".into()],
            owner,
            body: json!({ "attempts": obj }),
        }
    };
    let _ = store.commit_as(&caller, &[], &[op]);
    Some(map)
}

fn has_wake_attempt(store: &Store, principal: &str, seq: u64) -> bool {
    if seq == 0 {
        return false;
    }
    let Some((owner, id)) = wake_attempts_node_id(principal) else {
        return false;
    };
    store
        .node_get(&id)
        .ok()
        .flatten()
        .filter(|n| !n.deleted && n.owner == owner)
        .and_then(|n| n.body.get("attempts")?.get(seq.to_string())?.as_u64())
        .is_some_and(|n| n > 0)
}

fn record_wake_attempt(store: &Store, principal: &str, seq: u64) -> u32 {
    if seq == 0 {
        return 1;
    }
    let mut next_val = 1u32;
    let _ = mutate_wake_attempts(store, principal, |map| {
        let entry = map.entry(seq).or_insert(0);
        *entry = entry.saturating_add(1);
        next_val = *entry;
        true
    });
    next_val
}

fn clear_wake_attempts(store: &Store, principal: &str, seqs: &[u64]) {
    if seqs.is_empty() {
        return;
    }
    let _ = mutate_wake_attempts(store, principal, |map| {
        let mut changed = false;
        for s in seqs {
            changed |= map.remove(s).is_some();
        }
        changed
    });
}

fn refund_wake_attempts(store: &Store, principal: &str, seqs: &[u64]) {
    if seqs.is_empty() {
        return;
    }
    let _ = mutate_wake_attempts(store, principal, |map| {
        let mut changed = false;
        for s in seqs {
            if let Some(cur) = map.get_mut(s) {
                changed = true;
                if *cur <= 1 {
                    map.remove(s);
                } else {
                    *cur -= 1;
                }
            }
        }
        changed
    });
}

type CursorMap = BTreeMap<String, Arc<DeferredWatcherCursor>>;

fn record_delivered_store_event(cursors: &CursorMap, payload: &Value) -> Option<(String, u64)> {
    if payload.get("turn").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if !payload.get("source").and_then(Value::as_str).is_some_and(|s| s.starts_with("store:")) {
        return None;
    }
    let seq = payload.get("seq").and_then(Value::as_u64)?;
    let alias = payload
        .get("store_alias")
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))
        .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
    if let Some(cursor) = cursors.get(&alias) {
        if cursor.mark_delivered(seq) {
            return Some((alias, seq));
        }
    }
    None
}

fn is_reviewer_watcher(role: Option<&str>, watch_targets: &[String]) -> bool {
    let default_reviewer_role =
        DEFAULT_REVIEWER_ROLE_TAG.strip_prefix("role:").unwrap_or(DEFAULT_REVIEWER_ROLE_TAG);
    role.is_some_and(|r| {
        let t = r.trim();
        t.strip_prefix("role:").unwrap_or(t).eq_ignore_ascii_case(default_reviewer_role)
    }) || watch_targets
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(DEFAULT_REVIEWER_ROLE_TAG))
}

struct AgentWatcherHooks {
    deferred: Option<Arc<DeferredWatcherCursor>>,
}

impl StoreWatcherHooks for AgentWatcherHooks {
    fn cursor_get(&self, store: &Store, principal: &str) -> Result<Option<u64>, String> {
        let got = crate::edges::watcher_cursor_get(store, principal)?;
        if let (Some(ref d), Some(seq)) = (&self.deferred, got) {
            d.observe_persisted(seq);
        }
        Ok(got)
    }
    fn cursor_set(&self, store: &Store, principal: &str, seq: u64) -> Result<(), String> {
        self.cursor_advance(store, principal, seq, &[])
    }
    fn cursor_advance(
        &self,
        store: &Store,
        principal: &str,
        seq: u64,
        emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        match &self.deferred {
            Some(d) => d.advance(store, principal, seq, emitted_turn_seqs),
            None => crate::edges::watcher_cursor_set(store, principal, seq),
        }
    }
    fn on_heartbeat(&self, store: &Store, principal: &str, min_ms: i64) {
        touch_heartbeat_throttled(store, principal, min_ms);
    }
}

fn touch_heartbeat_throttled(store: &Store, principal: &str, min_ms: i64) {
    let p = strip_agent_prefix(principal);
    if p.is_empty() {
        return;
    }
    if let Ok(Some(ag)) = actor_get(store, p) {
        let seen = ag.heartbeat_ms.unwrap_or(ag.updated_at);
        if !ag.offline && epoch_now_ms().saturating_sub(seen) >= min_ms {
            touch_actor_heartbeat(store, p);
        }
    }
}

/// Upserts an agent's self Actor Node (`agent:<principal>`) with spec, model, and lineage metadata.
///
/// When running with a scoped child capability token (`STORE_AUTH_TOKEN_ENV` set), fails closed
/// without writing if the host-pre-registered actor node is absent/deleted, retired, paged out
/// (outside an active host `status:starting` page-in), or manually stopped.
pub fn register_agent_spec(
    store: &Store,
    principal: &str,
    role: Option<&str>,
    s: &StoreAgentSpec,
    model: Option<&str>,
) -> Result<(), String> {
    let is_scoped_child_token = std::env::var_os(STORE_AUTH_TOKEN_ENV).is_some();
    for _ in 0..8 {
        let ex = actor_get(store, principal)?;
        if is_scoped_child_token {
            let Some(ref existing) = ex else {
                let cid = crate::actors::canonical_actor_id(principal)
                    .unwrap_or_else(|_| principal.trim().to_string());
                return Err(format!(
                    "permission denied: scoped child actor '{cid}' is not pre-registered or was deleted"
                ));
            };
            if crate::actors::is_fenced_inactive_actor(existing) {
                return Err(format!(
                    "permission denied: scoped child actor '{}' is {} and cannot self-register",
                    existing.id,
                    crate::actors::fenced_inactive_actor_reason(existing)
                ));
            }
        }
        let redacted_args: Vec<String> = s
            .args
            .iter()
            .map(|a| impromptu_store::redact_uri_passwords_in_text(a))
            .collect();
        let mut spec = json!({ "args": redacted_args });
        if let Some(cmd) = s.command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            spec["command"] = json!(cmd);
        }
        if let Some(c) = s.cwd.as_deref() {
            spec["cwd"] = json!(c.display().to_string());
        }
        let (mut old, mut meta) =
            ex.as_ref().map_or_else(|| (vec![], json!({})), |a| (a.handles_list(), a.meta.clone()));
        old.retain(|h| !h.trim().eq_ignore_ascii_case(super::watchdog::TAG_PAGED_OUT));
        if let Some(obj) = meta.as_object_mut() {
            super::watchdog::clear_paged_out_meta_map(obj);
            let was_active =
                obj.get(crate::activity::META_ACTIVE_TURN).and_then(Value::as_bool) == Some(true);
            let prev_active_seq = obj
                .get(crate::activity::META_ACTIVE_WAKE_SEQ)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if !ex.as_ref().is_some_and(crate::role_fork::is_fork_actor) {
                crate::activity::clear_active_turn_meta(obj);
            }
            if ex.is_some() {
                let prev_consumed = obj
                    .get(crate::activity::META_CONSUMED_WAKE_SEQ)
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cursor_opt = crate::edges::watcher_cursor_get(store, principal).ok().flatten();
                let cursor_seq = cursor_opt.unwrap_or(0);
                // When a persisted watcher cursor sits behind the interrupted turn's wake `seq`
                // (or a first-boot watched agent with no cursor yet recorded an uncommitted wake
                // attempt for it), `StoreWatcher` will replay that wake on boot — do not
                // prematurely mark it consumed in `meta.consumed_wake_seq` / `last_turn_done_ms`.
                // Unwatched callers with neither cursor nor recorded attempt still clear ghosts.
                let will_replay_active = was_active
                    && prev_active_seq > 0
                    && (cursor_opt.is_some_and(|c| c < prev_active_seq)
                        || (cursor_opt.is_none()
                            && has_wake_attempt(store, principal, prev_active_seq)));
                let next_consumed = prev_consumed
                    .max(cursor_seq)
                    .max(if was_active && !will_replay_active { prev_active_seq } else { 0 });
                if next_consumed > prev_consumed {
                    obj.insert(crate::activity::META_CONSUMED_WAKE_SEQ.into(), json!(next_consumed));
                }
                if was_active && !will_replay_active {
                    let now_ms = store.now_ms();
                    let prev_done = obj
                        .get(crate::activity::META_LAST_TURN_DONE_MS)
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    if now_ms > prev_done {
                        obj.insert(crate::activity::META_LAST_TURN_DONE_MS.into(), json!(now_ms));
                    }
                }
            }
        }
        let hs = actor_handles_for(Some(principal), role, &old);
        if let Some(m) = model {
            spec["model"] = json!(m);
            meta["model"] = json!(m);
        }
        let parent = parent_from_env();
        let bare = strip_agent_prefix(principal);
        let mut endpoint_list = vec![format!("{PROC_SCHEME}://{bare}")];
        meta["pid"] = json!(std::process::id());
        if let Some(par) = parent {
            meta["parent_agent_id"] = json!(par);
            meta["depth"] = json!(depth_from_env());
        }
        if is_scoped_child_token {
            if let Some(ref existing) = ex {
                spec = existing.spec.clone();
                if let Some(obj) = meta.as_object_mut() {
                    match existing.meta.get("model").filter(|v| !v.is_null()) {
                        Some(m) => {
                            obj.insert("model".into(), m.clone());
                        }
                        None => {
                            obj.remove("model");
                        }
                    }
                }
                if !existing.endpoints.is_empty() {
                    endpoint_list = existing.endpoints.clone();
                }
            }
        }
        let caller = Caller::new(principal);
        let upserted = if is_scoped_child_token {
            let expected_version = ex.as_ref().map(|a| a.version);
            match crate::actors::actor_upsert_existing(
                store,
                &caller,
                ActorUpsertReq {
                    id: Some(principal.into()),
                    handles: hs,
                    endpoints: Some(endpoint_list),
                    spec: Some(spec),
                    meta: Some(meta),
                    expected_version,
                    ..Default::default()
                },
            ) {
                Ok(actor) => actor,
                Err(err) if err.starts_with("CAS conflict on actor ") => continue,
                Err(err) => return Err(err),
            }
        } else {
            let mut delegated_tags: Vec<String> =
                hs.iter().filter(|h| h.starts_with("role:")).cloned().collect();
            if delegated_tags.is_empty() {
                delegated_tags.push("actor".to_string());
            }
            actor_upsert_host_spawn(
                store,
                &caller,
                ActorUpsertReq {
                    id: Some(principal.into()),
                    handles: hs,
                    endpoints: Some(endpoint_list),
                    spec: Some(spec),
                    meta: Some(meta),
                    ..Default::default()
                },
                &delegated_tags,
            )?
        };
        if let Some(ref existing) = ex {
            let stale_tags: Vec<String> = existing
                .tags
                .iter()
                .filter(|t| t.trim().eq_ignore_ascii_case(super::watchdog::TAG_PAGED_OUT))
                .cloned()
                .collect();
            if !stale_tags.is_empty() {
                let _ = store.commit_as(
                    &caller,
                    &[impromptu_store::Precondition::NodeVersion {
                        id: upserted.id.clone(),
                        expected: upserted.version,
                    }],
                    &[impromptu_store::CommitOp::RemoveTags {
                        id: upserted.id,
                        tags: stale_tags,
                        actor: caller.principal.clone(),
                    }],
                );
            }
        }
        return Ok(());
    }
    Err(format!("register_agent_spec CAS contention exceeded for '{principal}'"))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StoreAgentUpsertArgs {
    #[serde(default)]
    store: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    handles: Vec<String>,
    #[serde(default)]
    endpoints: Option<Vec<String>>,
    #[serde(default)]
    working_on: Option<String>,
    #[serde(default)]
    spec: Option<Value>,
    #[serde(default)]
    meta: Option<Value>,
    #[serde(default)]
    expected_version: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StoreAgentListArgs {
    #[serde(default)]
    store: Option<String>,
    handle: Option<String>,
    idle: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetWorkingOnArgs {
    #[serde(default)]
    store: Option<String>,
    working_on: Option<String>,
}

/// Registers Store-routed Actor coordination tools (`agent_upsert`, `agent_list`, `set_working_on`).
pub fn register_agent_tools(ctx: &mut Context, tools: &StoreRouter) {
    store_tool_routed(
        ctx,
        tools,
        "agent_upsert",
        |a: &StoreAgentUpsertArgs| a.store.as_deref(),
        |s, c, a| {
            let req = ActorUpsertReq {
                id: a.id,
                tags: a.tags,
                handles: a.handles,
                endpoints: a.endpoints,
                working_on: a.working_on,
                spec: a.spec,
                meta: a.meta,
                expected_version: a.expected_version,
            };
            let is_unprivileged_scoped_child = std::env::var_os(STORE_AUTH_TOKEN_ENV).is_some()
                && impromptu_store::backend::canonical_caller_principal(&c.principal).is_ok_and(
                    |p| {
                        !impromptu_store::backend::is_human_principal(&p)
                            && !impromptu_store::backend::is_store_principal(&p)
                    },
                );
            if is_unprivileged_scoped_child {
                crate::actors::actor_upsert_existing(&s, &c, req)
            } else {
                actor_upsert(&s, &c, req)
            }
        },
    );
    if let Some(f) = ctx.funcs.iter_mut().rfind(|f| f.name == "agent_upsert") {
        if let Some(meta) = f.meta.as_object_mut() {
            meta.insert("door".into(), json!(impromptu_turn::DoorClass::OneWay.as_str()));
        }
    }
    store_tool_routed(
        ctx,
        tools,
        "agent_list",
        |a: &StoreAgentListArgs| a.store.as_deref(),
        |s, _, a| {
            let now_ms = epoch_now_ms();
            agent_list(&s, a.handle.as_deref(), a.idle)?
                .into_iter()
                .map(|row| {
                    let (online, stale, age_secs) = eval_actor_liveness(&row, 120, now_ms);
                    let turn_active = row.is_turn_active();
                    let short_id = row.short_id().to_string();
                    let handles = row.handles_list();
                    let mut val = serde_json::to_value(&row).map_err(|e| e.to_string())?;
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("id".into(), json!(short_id));
                        obj.insert("actor_id".into(), json!(row.id));
                        obj.insert("handles".into(), json!(handles));
                        obj.insert("online".into(), json!(online));
                        obj.insert("stale".into(), json!(stale));
                        obj.insert("age_secs".into(), json!(age_secs));
                        obj.insert("turn_active".into(), json!(turn_active));
                        if let Some(p) = row.meta.get("parent_agent_id").filter(|v| !v.is_null()) {
                            obj.insert("parent_agent_id".into(), p.clone());
                        }
                        if let Some(d) = row.meta.get("depth").filter(|v| !v.is_null()) {
                            obj.insert("depth".into(), d.clone());
                        }
                    }
                    Ok(val)
                })
                .collect::<Result<Vec<Value>, String>>()
        },
    );
    store_tool_routed(
        ctx,
        tools,
        "set_working_on",
        |a: &SetWorkingOnArgs| a.store.as_deref(),
        |s, c, a| set_working_on(&s, &c, a.working_on.as_deref()),
    );
}

struct AttachmentOpenCtx<'a> {
    opener: &'a RpcStoreOpener,
    opts: &'a StoreWiringOpts<'a>,
    trust_p: Option<&'a str>,
    fallback_p: Option<&'a str>,
    pre_role: Option<&'a str>,
    role: Option<&'a str>,
    ephemeral_inproc_memory: bool,
    ephemeral: &'a mut bool,
    ephemeral_dirs: &'a mut Vec<EphemeralStoreDir>,
    res_m: &'a mut Option<String>,
}

fn is_scoped_pm_watcher_principal(
    principal: Option<&str>,
    role: Option<&str>,
    existing: Option<&crate::actors::Actor>,
) -> bool {
    if existing.is_some_and(crate::task_shepherd::is_scoped_pm_shepherd_actor) {
        return true;
    }
    principal.is_some_and(crate::task_shepherd::is_pm_instance_principal)
        && role.is_some_and(|r| {
            r.trim()
                .trim_start_matches("role:")
                .eq_ignore_ascii_case(crate::task_shepherd::ROLE_PM)
        })
        && std::env::var_os("IMP_GOAL_ID").is_some()
}

/// Restricts a scoped `pm-<id>` shepherd's `StoreWatcher` targets to its own canonical principal
/// (plus any explicit non-`pm` targets), removing broad `pm` / `role:pm` / `agent:pm` fan-out.
pub(crate) fn scope_pm_watcher_targets(principal: &str, targets: &[String]) -> Vec<String> {
    let bare = strip_agent_prefix(principal.trim());
    let canon = impromptu_store::backend::canonical_caller_principal(principal)
        .unwrap_or_else(|_| format!("agent:{bare}"));
    let mut out = vec![canon.clone()];
    for raw in targets {
        let t = raw.trim();
        if t.is_empty()
            || t.eq_ignore_ascii_case(bare)
            || t.eq_ignore_ascii_case(&canon)
            || t.eq_ignore_ascii_case(crate::task_shepherd::ROLE_PM)
            || t.eq_ignore_ascii_case(crate::task_shepherd::TAG_ROLE_PM)
            || t.eq_ignore_ascii_case("agent:pm")
        {
            continue;
        }
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

struct OpenedAttachment {
    slot: StoreSlot,
    attached: AttachedStore,
    wired: WiredStore,
    cursor: Option<Arc<DeferredWatcherCursor>>,
    reconcile_in_review: bool,
    scoped_pm: bool,
}

fn wire_single_attachment(
    att: &mut StoreAttachment,
    oc: &mut AttachmentOpenCtx<'_>,
) -> Result<OpenedAttachment, String> {
    let att_p = if att.primary {
        oc.trust_p
            .map(str::to_string)
            .or_else(|| opt_trimmed(att.principal.as_deref()))
            .or_else(|| oc.fallback_p.map(str::to_string))
    } else {
        opt_trimmed(att.principal.as_deref()).or_else(|| oc.fallback_p.map(str::to_string))
    }
    .map(|s| strip_agent_prefix(&s).to_string());
    let att_r = if att.primary {
        oc.pre_role
            .map(str::to_string)
            .or_else(|| opt_trimmed(att.role.as_deref()))
            .or_else(|| oc.role.map(str::to_string))
    } else {
        opt_trimmed(att.role.as_deref()).or_else(|| oc.role.map(str::to_string))
    };
    att.principal = att_p.clone();
    att.role = att_r.clone();
    if att.primary || att.watcher_enabled() {
        att.watch_targets.extend(oc.opts.watch_targets.iter().cloned());
    }
    if oc.opts.force_keep_alive_watch && att.primary && !att.watcher_enabled() {
        att.watch = true;
        att.exclude_self = true;
    }
    let raw = opt_trimmed(att.path.as_deref())
        .ok_or_else(|| format!("store attachment '{}' requires a valid path", att.alias))?;
    let (sp, store) = if oc.ephemeral_inproc_memory && att.primary && is_memory_target(&raw) {
        let st = EphemeralStore::memory().store().clone().with_caller(att.caller());
        (None, st)
    } else if impromptu_store::is_ephemeral_temp_target(&raw) {
        if att.primary {
            *oc.ephemeral = true;
        }
        let dir = EphemeralStoreDir::allocate()?;
        let db = dir.db_path().to_path_buf();
        oc.ephemeral_dirs.push(dir);
        let st = oc.opener.open(&StoreTarget::Sqlite(db.clone()))?.with_caller(att.caller());
        (Some(db), st)
    } else {
        let (sp, target) = if is_remote_store_target(&raw) || is_memory_target(&raw) {
            (Some(PathBuf::from(&raw)), StoreTarget::parse(&raw)?)
        } else {
            let p = resolve_path(&raw)
                .ok_or_else(|| format!("store attachment '{}' requires a valid path", att.alias))?;
            (Some(p.clone()), StoreTarget::Sqlite(p))
        };
        let st = oc.opener.open(&target)?.with_caller(att.caller());
        (sp, st)
    };
    let mut is_fork_principal = crate::role_fork::is_fork_process_env();
    let mut is_scoped_pm =
        is_scoped_pm_watcher_principal(att_p.as_deref(), att_r.as_deref(), None);
    if let Some(p) = att_p.as_deref() {
        let ex = actor_get(&store, p)?;
        if ex.as_ref().is_some_and(crate::role_fork::is_fork_actor) {
            is_fork_principal = true;
        }
        if is_scoped_pm_watcher_principal(Some(p), att_r.as_deref(), ex.as_ref()) {
            is_scoped_pm = true;
        }
        if att.primary || oc.res_m.is_none() {
            let ex_m = ex.as_ref().and_then(|a| {
                opt_trimmed(a.spec["model"].as_str()).or_else(|| opt_trimmed(a.meta["model"].as_str()))
            });
            *oc.res_m = oc.res_m.take().or(ex_m);
        }
    }
    configure_swarm_store(&store);
    let mut deferred_cursor = None;
    let mut reconcile_in_review = false;
    // Ephemeral prefix forks handle only their single `-p` wake and must never start a background
    // `StoreWatcher` (even if `[store].watch = true` in shared `config.toml`).
    let watcher = (!is_fork_principal && att.watcher_enabled()).then(|| {
        let mut w = att.to_watcher_config();
        w.filter = with_swarm_watch_defaults(w.filter);
        let deferred = w.turn.then(|| Arc::new(DeferredWatcherCursor::default()));
        reconcile_in_review = w.turn
            && att_p.is_some()
            && is_reviewer_watcher(att_r.as_deref(), &att.watch_targets);
        deferred_cursor = deferred.clone();
        w.hooks = Some(Arc::new(AgentWatcherHooks { deferred }));
        w
    });
    let wbg = watcher.is_some();
    let slot = StoreSlot {
        alias: att.alias.clone(),
        store: store.clone(),
        default_caller: att.caller(),
        primary: att.primary,
    };
    let attached = AttachedStore {
        alias: att.alias.clone(),
        store: store.clone(),
        principal: att_p.clone(),
        role: att_r.clone(),
        primary: att.primary,
        watcher,
    };
    let wired = WiredStore {
        alias: att.alias.clone(),
        store,
        path: sp,
        principal: att_p,
        role: att_r,
        primary: att.primary,
        watcher_bg: wbg,
    };
    Ok(OpenedAttachment {
        slot,
        attached,
        wired,
        cursor: deferred_cursor,
        reconcile_in_review,
        scoped_pm: is_scoped_pm,
    })
}

fn resolve_socket_and_ephemeral(
    cfg: &mut StoreConfig,
    atts: &mut Vec<StoreAttachment>,
    cfg_p: Option<&Path>,
    opts: &StoreWiringOpts<'_>,
) -> Result<(Option<PathBuf>, bool, bool, Vec<EphemeralStoreDir>), String> {
    let env_sock = std::env::var(STORE_SOCKET_ENV)
        .ok()
        .and_then(|v| opt_trimmed(Some(&v)))
        .map(PathBuf::from);
    let mut store_socket = opts.store_socket.map(Path::to_path_buf).or(env_sock);
    if (opts.host_shared_store || opts.auto_shared_store) && store_socket.is_none() {
        let local_paths: Vec<PathBuf> = atts
            .iter()
            .filter(|a| a.primary)
            .chain(atts.iter().filter(|a| !a.primary))
            .filter_map(|a| opt_trimmed(a.path.as_deref()).map(PathBuf::from))
            .collect();
        store_socket = ensure_local_store_daemon(
            local_paths.iter().map(PathBuf::as_path),
            cfg_p,
            opts.host_shared_store,
        )?;
    }
    let mut ephemeral = false;
    let mut ephemeral_inproc_memory = false;
    let mut ephemeral_dirs: Vec<EphemeralStoreDir> = Vec::new();
    if atts.is_empty() {
        if let Some(mode) = opts.ephemeral_when_unconfigured {
            ephemeral = true;
            let path = match mode {
                EphemeralStoreMode::Memory => {
                    ephemeral_inproc_memory = true;
                    ":memory:".to_string()
                }
                EphemeralStoreMode::TempSqlite => {
                    let dir = EphemeralStoreDir::allocate()?;
                    let p = dir.db_path().to_string_lossy().into_owned();
                    ephemeral_dirs.push(dir);
                    p
                }
            };
            cfg.path = Some(path);
            *atts = cfg.effective_attachments()?;
        }
    }
    Ok((store_socket, ephemeral, ephemeral_inproc_memory, ephemeral_dirs))
}

/// Wires multi-store attachments, Actor registration, watcher hooks, optional `NodeWatch`,
/// Actor tools, and `turn.start` / `turn.done` / `app.shutdown` presence hooks onto `ctx`.
pub fn wire_store_agent_lifecycle(
    ctx: &mut Context,
    opts: StoreWiringOpts<'_>,
) -> Result<StoreWireResult, String> {
    let cfg_p = opts.cfg_path.map(Path::to_path_buf).or_else(|| config_path(&ctx.trusted()));
    let pre_role = req_nonempty("--role", opts.role)?;
    let mut cfg = load_role_store_config(cfg_p.as_deref(), pre_role.as_deref())?;
    let role = pre_role.clone().or_else(|| opt_trimmed(cfg.role.as_deref()));
    if let Some(ref r) = role {
        ctx.set_trusted("role", json!(r));
    }
    apply_store_cli_overrides(&mut cfg, opts.store_override, opts.store_overrides)?;
    let trust_p = req_nonempty("--principal", opts.principal)?
        .or_else(|| opt_trimmed(cfg.principal.as_deref()));
    let fallback_p = trust_p
        .clone()
        .or_else(|| opt_trimmed(opts.fallback_principal))
        .map(|s| strip_agent_prefix(&s).to_string());
    if let Some(ref p) = trust_p {
        ctx.set_trusted("principal", json!(strip_agent_prefix(p)));
    }
    let mut atts = cfg.effective_attachments()?;
    let (store_socket, mut ephemeral, ephemeral_inproc_memory, mut ephemeral_dirs) =
        resolve_socket_and_ephemeral(&mut cfg, &mut atts, cfg_p.as_deref(), &opts)?;
    if atts.is_empty() {
        return Ok(StoreWireResult {
            effective_principal: fallback_p,
            resolved_role: role,
            resolved_model: opts
                .register_spec
                .as_ref()
                .and_then(|s| opt_trimmed(s.model.as_deref())),
            store_socket,
            ..Default::default()
        });
    }

    let mut res_m = opts.register_spec.as_ref().and_then(|s| opt_trimmed(s.model.as_deref()));
    let mut slots = Vec::with_capacity(atts.len());
    let mut attached = Vec::with_capacity(atts.len());
    let mut wired = Vec::with_capacity(atts.len());
    let opener = RpcStoreOpener::from_core_config(cfg.to_core_config())
        .with_config_path(cfg_p.as_deref())
        .with_optional_store_socket(store_socket.as_deref());
    let mut open_ctx = AttachmentOpenCtx {
        opener: &opener,
        opts: &opts,
        trust_p: trust_p.as_deref(),
        fallback_p: fallback_p.as_deref(),
        pre_role: pre_role.as_deref(),
        role: role.as_deref(),
        ephemeral_inproc_memory,
        ephemeral: &mut ephemeral,
        ephemeral_dirs: &mut ephemeral_dirs,
        res_m: &mut res_m,
    };
    let mut cursor_map = CursorMap::new();
    let mut reconcile_targets: Vec<(WiredStore, String)> = Vec::new();
    let mut scoped_pm_flags = Vec::with_capacity(atts.len());
    for att in &mut atts {
        let opened = wire_single_attachment(att, &mut open_ctx)?;
        if let Some(c) = opened.cursor {
            cursor_map.insert(opened.wired.alias.clone(), c);
        }
        if opened.reconcile_in_review {
            if let Some(p) = opened.wired.principal.clone() {
                reconcile_targets.push((opened.wired.clone(), p));
            }
        }
        scoped_pm_flags.push(opened.scoped_pm);
        slots.push(opened.slot);
        attached.push(opened.attached);
        wired.push(opened.wired);
    }

    if let Some(s) = opts.register_spec.as_ref() {
        for ws in &wired {
            if let Some(p) = ws.principal.as_deref() {
                register_agent_spec(&ws.store, p, ws.role.as_deref(), s, res_m.as_deref())?;
            }
        }
    }
    let pri = wired.iter().find(|w| w.primary);
    let primary_principal = pri.and_then(|w| w.principal.clone()).or(fallback_p);
    let primary_role = pri.and_then(|w| w.role.clone()).or(role);
    if let Some(ref p) = primary_principal {
        ctx.set_trusted("principal", json!(p));
    }
    if let Some(ref r) = primary_role {
        ctx.set_trusted("role", json!(r));
    }
    let watcher_bg = wired.iter().any(|w| w.watcher_bg);
    let role_fork_cfg = crate::role_fork::RoleForkConfig::from_config_path(cfg_p.as_deref())?;
    let prebound_slot = ctx.extensions.get::<RoleForkWatcherSlot>().map(|s| (*s).clone());
    let prebound_bridge = prebound_slot.as_ref().and_then(RoleForkWatcherSlot::get);
    let any_fork_cfg = role_fork_cfg.any_enabled()
        || prebound_bridge.as_ref().is_some_and(|b| b.role_fork.config().any_enabled());
    let effective_fork_role = if primary_role.is_some() || !any_fork_cfg {
        primary_role.clone()
    } else {
        pri.and_then(|ws| {
            let p = ws.principal.as_deref()?;
            actor_get(&ws.store, p)
                .ok()
                .flatten()
                .and_then(|a| crate::role_fork::resolve_actor_role(&a))
        })
    };
    let wrap_for_fork = !crate::role_fork::is_fork_process_env()
        && (role_fork_cfg.is_enabled_for_role(effective_fork_role.as_deref())
            || prebound_bridge.as_ref().is_some_and(|b| {
                b.role_fork.config().is_enabled_for_role(effective_fork_role.as_deref())
            }));
    let mut fork_watchers: Vec<ForkAwareWatcherSpec> = Vec::new();
    let mut priority_watchers: Vec<ForkAwareWatcherSpec> = Vec::new();
    if !crate::role_fork::is_fork_process_env() {
        for ((att_cfg, att_item), &is_scoped_pm) in
            atts.iter().zip(attached.iter_mut()).zip(scoped_pm_flags.iter())
        {
            if !att_item.primary || is_scoped_pm {
                continue;
            }
            if !wrap_for_fork && !att_item.watcher.as_ref().is_some_and(|w| w.turn) {
                continue;
            }
            let Some(ref p) = att_item.principal else {
                continue;
            };
            let Some(mut wcfg) = att_item.watcher.take() else {
                continue;
            };
            let eff_targets = att_cfg.effective_watch_targets();
            if (!wcfg.filter.targets.is_empty() && !wcfg.filter.targets.iter().any(|t| t == "*"))
                || (wcfg.filter.targets.is_empty()
                    && wcfg.filter.kinds.is_empty()
                    && wcfg.filter.mentions.is_empty()
                    && wcfg.filter.tags.is_empty())
            {
                for t in &eff_targets {
                    if !wcfg.filter.targets.iter().any(|x| x == t) {
                        wcfg.filter.targets.push(t.clone());
                    }
                }
            }
            let mut shut = eff_targets;
            if let Ok(canon) = impromptu_store::backend::canonical_caller_principal(p) {
                if !shut.iter().any(|x| x == &canon) {
                    shut.push(canon);
                }
            }
            if let Some(ref r) = att_item.role {
                let rt = if r.starts_with("role:") { r.clone() } else { format!("role:{r}") };
                if !shut.iter().any(|x| x == &rt) {
                    shut.push(rt);
                }
            }
            for t in &wcfg.filter.targets {
                if !shut.iter().any(|x| x == t) {
                    shut.push(t.clone());
                }
            }
            let control_kinds = wcfg.filter.control_kinds.clone().unwrap_or_else(Vec::new);
            let cursor = cursor_map.get(&att_item.alias).cloned();
            let spec = ForkAwareWatcherSpec {
                alias: att_item.alias.clone(),
                store: att_item.store.clone(),
                principal: p.clone(),
                cfg: wcfg,
                shutdown_targets: shut,
                control_kinds,
                cursor,
            };
            if wrap_for_fork {
                fork_watchers.push(spec);
            } else {
                priority_watchers.push(spec);
            }
        }
    }
    // Scoped `pm-<id>` shepherds own a single task; detach their watcher before
    // `StoreAdapter::register` appends `eff_role` (`role:pm`) so broad `role:pm` broadcasts never
    // fan out across unrelated PM shepherds while `agent:pm-<id>` wakes and shutdowns still work.
    let mut scoped_pm_watchers: Vec<ForkAwareWatcherSpec> = Vec::new();
    for ((att_cfg, att_item), &is_scoped_pm) in
        atts.iter().zip(attached.iter_mut()).zip(scoped_pm_flags.iter())
    {
        if !is_scoped_pm {
            continue;
        }
        let Some(ref p) = att_item.principal else {
            continue;
        };
        let Some(mut wcfg) = att_item.watcher.take() else {
            continue;
        };
        if (!wcfg.filter.targets.is_empty() && !wcfg.filter.targets.iter().any(|t| t == "*"))
            || (wcfg.filter.targets.is_empty()
                && wcfg.filter.kinds.is_empty()
                && wcfg.filter.mentions.is_empty()
                && wcfg.filter.tags.is_empty())
        {
            let mut combined = wcfg.filter.targets.clone();
            combined.extend(att_cfg.watch_targets.iter().cloned());
            wcfg.filter.targets = scope_pm_watcher_targets(p, &combined);
        }
        let mut shut = scope_pm_watcher_targets(p, &wcfg.filter.targets);
        if !shut.iter().any(|x| x == p) {
            shut.push(p.clone());
        }
        let control_kinds = wcfg.filter.control_kinds.clone().unwrap_or_default();
        let cursor = cursor_map.get(&att_item.alias).cloned();
        scoped_pm_watchers.push(ForkAwareWatcherSpec {
            alias: att_item.alias.clone(),
            store: att_item.store.clone(),
            principal: p.clone(),
            cfg: wcfg,
            shutdown_targets: shut,
            control_kinds,
            cursor,
        });
    }
    let has_unwrapped_primary_watcher = !priority_watchers.is_empty()
        || attached
            .iter()
            .any(|a| a.primary && a.watcher.as_ref().is_some_and(|w| w.turn))
        || scoped_pm_watchers
            .iter()
            .any(|s| s.cfg.turn && pri.is_some_and(|w| w.alias == s.alias));
    if has_unwrapped_primary_watcher {
        ctx.extensions.insert(UnwrappedPrimaryWatcher);
        if let Some(ref bridge) = prebound_bridge {
            bridge.set_self_watcher_unwrapped(true);
        }
    }
    StoreAdapter::from_attached(attached)?.register(ctx);
    let store_tools = StoreRouter::from_stores(slots)?;
    register_agent_tools(ctx, &store_tools);
    register_swarm_domain_tools(ctx, &store_tools);
    let mut sp = ctx.system_prompt();
    if !sp.contains(REPLY_BOUNDARY_PROMPT) {
        append_system_prompt(&mut sp, REPLY_BOUNDARY_PROMPT);
        ctx.set_system_prompt(sp);
    }

    let cursors = Arc::new(cursor_map);
    let turn_active = Arc::new(AtomicBool::new(false));
    if !fork_watchers.is_empty() {
        let slot = prebound_slot.unwrap_or_else(|| {
            let s = RoleForkWatcherSlot::default();
            ctx.extensions.insert(s.clone());
            s
        });
        for spec in fork_watchers {
            let slot_c = slot.clone();
            let ta = Arc::clone(&turn_active);
            ctx.source(move |sink, stop| {
                run_fork_aware_watcher(spec.clone(), slot_c.clone(), Arc::clone(&ta), sink, stop)
            });
        }
    }
    for spec in priority_watchers.into_iter().chain(scoped_pm_watchers) {
        let slot_c = RoleForkWatcherSlot::default();
        let ta = Arc::clone(&turn_active);
        ctx.source(move |sink, stop| {
            run_fork_aware_watcher(spec.clone(), slot_c.clone(), Arc::clone(&ta), sink, stop)
        });
    }
    for (ws, principal) in reconcile_targets {
        let ta = Arc::clone(&turn_active);
        let cs = Arc::clone(&cursors);
        let reconciler = InReviewReconciler::new(
            ws.store,
            principal,
            true,
            InReviewReconcileConfig::default(),
        )
        .with_store_alias(ws.alias)
        .with_busy_predicate(move || {
            ta.load(Ordering::Acquire) || cs.values().any(|c| c.has_unacked())
        });
        ctx.source(move |sink, stop| reconciler.clone().run(sink, stop));
    }
    if !cursors.is_empty() {
        let cursor_track = Arc::clone(&cursors);
        let cursor_stores = wired.clone();
        ctx.func(
            Func::on(
                "agent-store-cursor",
                [DEFAULT_STORE_EVENT_KIND, STEER_EVENT_KIND, "external"],
                move |inp, _| {
                    let is_child =
                        inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id"));
                    let tracked = if is_child {
                        None
                    } else {
                        record_delivered_store_event(&cursor_track, &inp.event.payload)
                    };
                    let has_text = inp
                        .event
                        .payload
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    let stopping = inp.ctx().is_some_and(|c| {
                        c.cancel.is_cancelled() || c.shutting_down || c.turn_state().shutting_down
                    });
                    let check_attempt =
                        (inp.event.kind == DEFAULT_STORE_EVENT_KIND && has_text && !stopping)
                        .then_some(tracked)
                        .flatten()
                        .and_then(|(alias, seq)| {
                            let ws = cursor_stores.iter().find(|w| w.alias == alias)?;
                            let p = ws.principal.clone()?;
                            Some((ws.store.clone(), p, seq))
                        });
                    async move {
                        if let Some((st, p, seq)) = check_attempt {
                            let attempt = tokio::task::spawn_blocking(move || {
                                let n = record_wake_attempt(&st, &p, seq);
                                if n > MAX_WAKE_CRASH_ATTEMPTS {
                                    let _ = st.emit_event(
                                        &Caller::new(&p),
                                        EVENT_WAKE_RETRY_EXHAUSTED,
                                        &format!("agent:{}", strip_agent_prefix(&p)),
                                        Some(json!({
                                            "seq": seq,
                                            "attempts": n,
                                            "max_attempts": MAX_WAKE_CRASH_ATTEMPTS,
                                        })),
                                    );
                                }
                                n
                            })
                            .await
                            .unwrap_or(1);
                            if attempt > MAX_WAKE_CRASH_ATTEMPTS {
                                return Err(format!(
                                    "wake seq={seq} exceeded max crash-recovery attempts ({MAX_WAKE_CRASH_ATTEMPTS}); skipping to prevent crash loop"
                                ));
                            }
                        }
                        Ok(Output::default())
                    }
                },
            )
            .with_priority(AGENT_STORE_CURSOR_PRIORITY),
        );
    }

    if let (Some(primary), Some(p)) = (pri, primary_principal.as_ref()) {
        let _ = crate::role_fork::install_side_question_guard(ctx, primary.store.clone(), p);
    }

    let life_stores = wired.clone();
    let life_cursors = Arc::clone(&cursors);
    let life_turn_active = Arc::clone(&turn_active);
    let life_progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
    ctx.on(
        "agent-store-lifecycle",
        ["turn.start", "step.start", "tool.call", "turn.error", "turn.done", "app.shutdown"],
        move |inp, _| {
            if inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                return Box::pin(async { Ok(Output::default()) })
                    as std::pin::Pin<
                        Box<dyn std::future::Future<Output = Result<Output, String>> + Send>,
                    >;
            }
            Box::pin(handle_presence_lifecycle(
                life_stores.clone(),
                Arc::clone(&life_cursors),
                Arc::clone(&life_turn_active),
                Arc::clone(&life_progress),
                inp,
            ))
        },
    );

    if let Some(ref p) = primary_principal {
        if !ctx.trusted().contains_key("spawn_id")
            && ctx.extensions.get::<crate::checkpoint::PauseCheckpointHandle>().is_none()
        {
            let pause_stores: Vec<Store> = wired.iter().map(|ws| ws.store.clone()).collect();
            let on_pause: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                for st in &pause_stores {
                    st.cancel_reconnect();
                }
            });
            if let Some(mut ckpt_cfg) =
                crate::checkpoint::PauseCheckpointConfig::from_env(p, Some(on_pause))
            {
                if crate::checkpoint::is_detached_pool_child_env() {
                    let lease = crate::checkpoint::supervisor_lease_from_env()?;
                    let bare_self = strip_agent_prefix(p);
                    let supervisor_principal = parent_from_env()
                        .map(|s| strip_agent_prefix(&s).to_string())
                        .filter(|s| !s.is_empty() && s != bare_self);
                    let has_external_target = store_socket.is_some()
                        || (!ephemeral && supervisor_principal.is_some());
                    if has_external_target {
                        if let Some(primary) = pri {
                            let probe = build_supervisor_lease_probe(
                                primary.store.clone(),
                                store_socket.clone(),
                                supervisor_principal,
                            );
                            ckpt_cfg.supervisor_lease = Some(
                                crate::checkpoint::SupervisorLeaseConfig::new(lease, probe),
                            );
                        }
                    }
                }
                let _ = crate::checkpoint::install_pause_checkpoint(ctx, ckpt_cfg);
            }
        }
        if let Some(primary) = pri {
            if !ephemeral
                && !ctx.trusted().contains_key("spawn_id")
                && !crate::role_fork::is_fork_process_env()
                && ctx.extensions.get::<super::pre_promote::PrePromoteHandle>().is_none()
            {
                let pp_cfg = super::pre_promote::PrePromoteConfig::from_env(
                    primary.store.clone(),
                    p,
                    primary_role.as_deref(),
                );
                let _ = super::pre_promote::install_pre_promote_handler(ctx, pp_cfg);
            }
        }
    }

    Ok(StoreWireResult {
        watcher_bg,
        effective_principal: primary_principal,
        resolved_store_path: pri.and_then(|w| w.path.clone()),
        resolved_role: primary_role,
        resolved_model: res_m,
        store: pri.map(|w| w.store.clone()),
        stores: wired,
        store_socket,
        ephemeral,
        ephemeral_dirs,
    })
}

#[cfg(target_os = "linux")]
fn read_proc_starttime_ticks(pid: u32) -> Option<u64> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_comm) = raw.rsplit_once(')')?;
    let mut fields = after_comm.split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // Field 3 is `state` (consumed above); field 22 (`starttime`) is 19 fields later (index 18).
    fields.nth(18)?.parse::<u64>().ok()
}

fn is_supervisor_actor_live(
    actor: &Actor,
    now_ms: i64,
    observed_pid: &Mutex<Option<(u32, u64, u64)>>,
) -> bool {
    if crate::actors::is_retired_actor(actor)
        || crate::actors::is_paged_out_actor(actor)
        || actor.meta.get(crate::actors::META_MANUALLY_STOPPED).and_then(Value::as_bool)
            == Some(true)
    {
        return false;
    }
    let (online, _stale, _age) = eval_actor_liveness(actor, DEFAULT_STALE_AFTER_SECS, now_ms);
    if let Some(pid) = actor
        .meta
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0)
    {
        if !crate::role_pool::is_live_non_zombie_pid(pid) {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            let Some(cur_start) = read_proc_starttime_ticks(pid) else {
                return false;
            };
            let mut guard = lock_or_recover(observed_pid);
            match *guard {
                Some((prev_pid, prev_start, prev_ver)) => {
                    if (prev_pid == pid
                        && prev_start != cur_start
                        && (prev_ver == actor.version || !online))
                        || (prev_pid != pid && !online)
                    {
                        return false;
                    }
                    *guard = Some((pid, cur_start, actor.version));
                }
                None => {
                    if !online {
                        return false;
                    }
                    *guard = Some((pid, cur_start, actor.version));
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = observed_pid;
        // Live non-zombie supervisor PID (same starttime) survives transient heartbeat staleness
        // or `TAG_OFFLINE` flapping under high worker load.
        return true;
    }
    online
}

/// Builds a single-in-flight supervisor/Store liveness probe for detached pool children.
///
/// Checks `store_socket` connectability first (failing fast in `< 1ms` without entering the
/// blocking pool when the shared store daemon is down), then verifies `supervisor_principal`'s
/// Actor row (online, fresh heartbeat, live non-zombie `meta.pid`, and in-memory PID-reuse guard)
/// so an orphaned `store.db.sock` without a live supervisor still expires the lease.
fn build_supervisor_lease_probe(
    store: Store,
    store_socket: Option<PathBuf>,
    supervisor_principal: Option<String>,
) -> crate::checkpoint::SupervisorProbeFn {
    struct ClearInFlight(Arc<AtomicBool>);
    impl Drop for ClearInFlight {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    let in_flight = Arc::new(AtomicBool::new(false));
    let observed_pid: Arc<Mutex<Option<(u32, u64, u64)>>> = Arc::new(Mutex::new(None));
    Arc::new(move || {
        let store = store.clone();
        let sock = store_socket.clone();
        let sup = supervisor_principal.clone();
        let flag = Arc::clone(&in_flight);
        let obs = Arc::clone(&observed_pid);
        Box::pin(async move {
            #[cfg(unix)]
            if let Some(ref path) = sock {
                if tokio::net::UnixStream::connect(path).await.is_err() {
                    return false;
                }
            }
            #[cfg(not(unix))]
            let _ = sock;

            if flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
                return false;
            }
            let guard = ClearInFlight(flag);
            tokio::task::spawn_blocking(move || {
                let _guard = guard;
                match sup {
                    Some(ref principal) => match actor_get(&store, principal) {
                        Ok(Some(actor)) => {
                            is_supervisor_actor_live(&actor, epoch_now_ms(), &obs)
                        }
                        Ok(None) | Err(_) => false,
                    },
                    None => store.head_seq().is_ok(),
                }
            })
            .await
            .unwrap_or(false)
        })
    })
}

fn req_nonempty(flag: &str, raw: Option<&str>) -> Result<Option<String>, String> {
    raw.map(|s| opt_trimmed(Some(s)).ok_or_else(|| format!("{flag} must not be empty"))).transpose()
}

fn ensure_local_store_daemon<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    cfg_path: Option<&Path>,
    required: bool,
) -> Result<Option<PathBuf>, String> {
    let sqlite_path = paths.into_iter().find_map(|p| {
        let raw = p.to_string_lossy();
        let t = raw.trim();
        if t.is_empty() || is_remote_store_target(t) || is_memory_target(t) {
            None
        } else {
            Some(resolve_path(t).unwrap_or_else(|| p.to_path_buf()))
        }
    });
    let Some(db_path) = sqlite_path else {
        if required {
            return Err(
                "--store-listen requires a SQLite store path (pass --store <PATH> or configure [store].path / [[stores]])"
                    .into(),
            );
        }
        return Ok(None);
    };
    let sock = resolve_shared_store_socket_path(&db_path);
    match ensure_store_daemon_for_target(None, cfg_path, &sock, Some(&db_path), &[]) {
        Ok(_) => Ok(Some(sock)),
        Err(e) if required => Err(e),
        Err(_) => Ok(None),
    }
}

fn load_role_store_config(cfg_p: Option<&Path>, role: Option<&str>) -> Result<StoreConfig, String> {
    let mut cfg = StoreConfig::load_from_path(cfg_p)?;
    let (Some(p), Some(r)) = (cfg_p, opt_trimmed(role)) else {
        return Ok(cfg);
    };
    let root = impromptu_core::config::load_config_json(p)?;
    let Some((label, rc)) = crate::agent_types::resolve_effective_agent_config(&root, p, &r)?
    else {
        return Ok(cfg);
    };
    if let Some(rs) = rc.get("store").filter(|v| !v.is_null()) {
        let ov: StoreConfig = serde_json::from_value(rs.clone())
            .map_err(|e| format!("invalid [{label}.store]: {e}"))?;
        if ov.path.is_some() {
            cfg.path = ov.path;
        }
        if ov.backend.is_some() {
            cfg.backend = ov.backend;
        }
        if ov.principal.is_some() {
            cfg.principal = ov.principal;
        }
        if ov.role.is_some() {
            cfg.role = ov.role;
        }
        cfg.watch |= ov.watch;
        if !ov.watch_targets.is_empty() {
            cfg.watch_targets = ov.watch_targets;
        }
        if !ov.watch_kinds.is_empty() {
            cfg.watch_kinds = ov.watch_kinds;
        }
        if !ov.watch_mentions.is_empty() {
            cfg.watch_mentions = ov.watch_mentions;
        }
        if ov.since_seq.is_some() {
            cfg.since_seq = ov.since_seq;
        }
        if ov.turn.is_some() {
            cfg.turn = ov.turn;
        }
        for att in ov.attachments {
            upsert_attachment(&mut cfg.attachments, att);
        }
    }
    if let Some(raw_stores) = rc.get("stores").filter(|v| !v.is_null()) {
        if let Some(arr) =
            raw_stores.as_array().filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
        {
            let wanted: Vec<&str> =
                arr.iter().filter_map(|v| impromptu_store::opt_trimmed_str(v.as_str())).collect();
            let base = cfg.effective_attachments()?;
            let mut filtered = Vec::with_capacity(wanted.len());
            for alias in wanted {
                let found = base.iter().find(|a| a.alias == alias).cloned().ok_or_else(|| {
                    format!("unknown store alias '{alias}' in [{label}].stores")
                })?;
                filtered.push(found);
            }
            cfg.path = None;
            cfg.attachments = filtered;
        } else if raw_stores.as_array().is_some_and(Vec::is_empty) {
            cfg.path = None;
            cfg.attachments.clear();
        } else {
            for att in parse_stores_value(raw_stores.clone())? {
                upsert_attachment(&mut cfg.attachments, att);
            }
        }
    }
    Ok(cfg)
}

fn upsert_attachment(list: &mut Vec<StoreAttachment>, ov: StoreAttachment) {
    if let Some(dst) = list.iter_mut().find(|a| a.alias == ov.alias) {
        if ov.path.is_some() {
            dst.path = ov.path;
        }
        if ov.principal.is_some() {
            dst.principal = ov.principal;
        }
        if ov.role.is_some() {
            dst.role = ov.role;
        }
        dst.watch |= ov.watch;
        if !ov.watch_targets.is_empty() {
            dst.watch_targets = ov.watch_targets;
        }
        if !ov.watch_kinds.is_empty() {
            dst.watch_kinds = ov.watch_kinds;
        }
        if !ov.watch_mentions.is_empty() {
            dst.watch_mentions = ov.watch_mentions;
        }
        if ov.since_seq.is_some() {
            dst.since_seq = ov.since_seq;
        }
        if ov.turn.is_some() {
            dst.turn = ov.turn;
        }
        if ov.primary {
            dst.primary = true;
        }
    } else {
        list.push(ov);
    }
}

fn apply_store_cli_overrides(
    cfg: &mut StoreConfig,
    single: Option<&Path>,
    multi: &[String],
) -> Result<(), String> {
    for raw in multi {
        let mut att = parse_store_override(raw)?;
        if att.alias == DEFAULT_STORE_ALIAS && !cfg.attachments.iter().any(|a| a.primary) {
            att.primary = true;
        }
        upsert_attachment(&mut cfg.attachments, att);
    }
    if let Some(sp) = single {
        let s = sp.to_string_lossy().trim().to_string();
        if s.is_empty() {
            return Err("--store must not be empty".into());
        }
        let backend = if is_remote_store_target(&s) {
            "rpc"
        } else if is_memory_target(&s) {
            "memory"
        } else {
            "sqlite"
        }
        .to_string();
        if cfg.attachments.is_empty() {
            cfg.backend = Some(backend);
            cfg.path = Some(s);
        } else if let Some(pri) = cfg.attachments.iter_mut().find(|a| a.primary) {
            pri.path = Some(s);
        } else if opt_trimmed(cfg.path.as_deref()).is_some() {
            cfg.backend = Some(backend);
            cfg.path = Some(s);
        } else if let Some(first) = cfg.attachments.first_mut() {
            first.path = Some(s);
        }
    }
    Ok(())
}

const ACTIVE_TOOL_WRITE_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1_000);

#[derive(Default)]
struct PresenceTurnProgress {
    thinking_promoted: bool,
    phase_promoted: bool,
    last_tool: Option<String>,
    last_tool_at: Option<std::time::Instant>,
}

impl PresenceTurnProgress {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn should_record_thinking(&mut self) -> bool {
        if self.thinking_promoted || self.phase_promoted {
            return false;
        }
        self.thinking_promoted = true;
        true
    }

    fn should_record_tool(&mut self, tool: Option<&str>) -> bool {
        let now = std::time::Instant::now();
        if !self.phase_promoted {
            self.phase_promoted = true;
            self.thinking_promoted = true;
            self.last_tool = tool.map(str::to_string);
            self.last_tool_at = Some(now);
            return true;
        }
        let Some(name) = tool else {
            return false;
        };
        if self.last_tool.as_deref() == Some(name) {
            return false;
        }
        if self.last_tool_at.is_some_and(|prev| now.duration_since(prev) < ACTIVE_TOOL_WRITE_MIN_INTERVAL) {
            return false;
        }
        self.last_tool = Some(name.to_string());
        self.last_tool_at = Some(now);
        true
    }
}

async fn handle_presence_lifecycle(
    stores: Vec<WiredStore>,
    cursors: Arc<CursorMap>,
    turn_active: Arc<AtomicBool>,
    progress: Arc<Mutex<PresenceTurnProgress>>,
    inp: Input,
) -> Result<Output, String> {
    let kind = inp.event.kind.clone();
    let payload = inp.event.payload.clone();
    let mut tool_name: Option<String> = None;
    if kind == "step.start" {
        if !turn_active.load(Ordering::Acquire)
            || !lock_or_recover(&progress).should_record_thinking()
        {
            return Ok(Output::default());
        }
    } else if kind == "tool.call" {
        // Ignore background housekeeping calls (`turn == 0`, i.e. `inp.seq == 0`, e.g.
        // `workspace_gc`) so they never overwrite the host actor's interactive `active_tool`.
        if inp.seq == 0 || !turn_active.load(Ordering::Acquire) {
            return Ok(Output::default());
        }
        tool_name = payload
            .get("name")
            .and_then(Value::as_str)
            .and_then(crate::activity::sanitize_active_tool_name);
        if !lock_or_recover(&progress).should_record_tool(tool_name.as_deref()) {
            return Ok(Output::default());
        }
    } else if kind == "turn.start" {
        turn_active.store(true, Ordering::Release);
        lock_or_recover(&progress).reset();
    }
    let done_status = (kind == "turn.done")
        .then(|| payload.get("status").and_then(Value::as_str))
        .flatten();
    let force_stop = done_status == Some("preempted")
        && payload["force_stop"].as_bool() == Some(true);
    let aborted_done = matches!(done_status, Some("aborted" | "cancelled" | "preempted"));
    let errored_done = matches!(done_status, Some("error" | "failed"));
    let stopping = inp.ctx().is_some_and(|c| {
        c.cancel.is_cancelled() || c.shutting_down || c.turn_state().shutting_down
    });
    let pausing = inp
        .ctx()
        .and_then(|c| c.extensions.get::<crate::checkpoint::PauseCheckpointHandle>())
        .is_some_and(|h| h.is_pausing());
    let parked_no_wake = kind == "turn.error"
        && payload["error"]
            .as_str()
            .is_some_and(|s| s.trim_start().starts_with("[turn parked with no active wake source:"));
    let interrupted_turn =
        !parked_no_wake && (stopping || pausing || force_stop || aborted_done);
    let uncommitted_error_turn =
        !parked_no_wake && !interrupted_turn && (kind == "turn.error" || errored_done);
    if kind == "turn.done" && done_status == Some("denied") {
        if let Some(denied_pl) = payload.get("payload") {
            record_delivered_store_event(&cursors, denied_pl);
        }
    }
    let clr = kind == "app.shutdown" || force_stop;
    let clear_turn_active = kind == "turn.done" || kind == "app.shutdown";
    let reset_promoted = clear_turn_active || kind == "turn.error";
    let trusted = inp.ctx().map(|c| c.trusted().clone());
    let _ = tokio::task::spawn_blocking(move || {
        for ws in stores {
            let def = Caller::new(
                ws.principal
                    .unwrap_or_else(|| ws.store.default_caller().principal.clone()),
            );
            let p = trusted.as_ref().map_or_else(
                || def.principal.clone(),
                |t| caller_for_store_ctx(t, Some(&ws.alias), None, &def).principal,
            );
            let delivered_max = cursors.get(&ws.alias).and_then(|c| c.max_delivered_in_turn());
            let mut commit_bounds: Option<(Option<u64>, Option<u64>, Vec<u64>)> = None;
            let mut keep_unconsumed = false;
            if kind == "turn.done" || kind == "turn.error" {
                if let Some(cursor) = cursors.get(&ws.alias) {
                    // Graceful mid-turn `shutdown`, pause-checkpoint, or aborted/preempted turn
                    // refunds attempts and keeps its cursor uncommitted for restart replay;
                    // errored turns keep the attempt count (bounded by `MAX_WAKE_CRASH_ATTEMPTS`)
                    // while also leaving the failed wake uncommitted and unconsumed.
                    if interrupted_turn {
                        let discarded = cursor.discard_turn();
                        refund_wake_attempts(&ws.store, &p, &discarded);
                    } else if uncommitted_error_turn {
                        // Keep `delivered_in_turn` intact across `turn.error` in case a retry/park
                        // hook resumes and completes the same turn; discard only on terminal
                        // `turn.done` (`error`/`failed`).
                        let discarded = if kind == "turn.done" {
                            cursor.discard_turn()
                        } else {
                            Vec::new()
                        };
                        keep_unconsumed = !discarded.is_empty() || cursor.has_unacked_any();
                    } else if kind == "turn.done" {
                        match cursor.commit_turn(&ws.store, &p) {
                            Ok(report) => {
                                clear_wake_attempts(&ws.store, &p, &report.delivered);
                                commit_bounds = Some((
                                    report.max_committed_seq,
                                    report.max_contiguous_seq,
                                    report.out_of_order,
                                ));
                            }
                            Err(err) => {
                                eprintln!("[store-wiring] cursor commit failed for {p}: {err}");
                            }
                        }
                    }
                }
            } else if kind == "app.shutdown" {
                if let Some(cursor) = cursors.get(&ws.alias) {
                    let discarded = cursor.discard_turn();
                    refund_wake_attempts(&ws.store, &p, &discarded);
                }
            }
            if clr {
                mark_actor_offline(&ws.store, &p);
            } else if kind == "turn.start" {
                let _ = crate::activity::record_turn_start(&ws.store, &p, &payload, delivered_max);
            } else if kind == "step.start" {
                let _ = crate::activity::promote_turn_thinking(&ws.store, &p);
            } else if kind == "tool.call" {
                let _ = crate::activity::record_turn_tool_call(&ws.store, &p, tool_name.as_deref());
            } else if (kind == "turn.done" || kind == "turn.error")
                && (interrupted_turn || keep_unconsumed)
            {
                let _ = crate::activity::clear_interrupted_turn(&ws.store, &p);
            } else if kind == "turn.done" || kind == "turn.error" {
                let (consumed_hint, max_contig, ooo) = match commit_bounds {
                    Some((max_committed, cap, seqs)) => {
                        (delivered_max.max(max_committed), cap, seqs)
                    }
                    None => (delivered_max, None, Vec::new()),
                };
                let _ = crate::activity::record_turn_end_bounded(
                    &ws.store,
                    &p,
                    consumed_hint,
                    max_contig,
                    &ooo,
                );
            } else {
                touch_heartbeat_throttled(&ws.store, &p, 0);
            }
        }
    })
    .await;
    if reset_promoted {
        lock_or_recover(&progress).reset();
    }
    if clear_turn_active {
        turn_active.store(false, Ordering::Release);
    }
    Ok(Output::default())
}

const WAKE_PRIORITY_HUMAN: i32 = 1;
const WAKE_PRIORITY_URGENT: i32 = 2;
const CONTROL_SHUTDOWN_PRIORITY: i32 = 3;
const ORPHAN_FORK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

fn bind_trunk_wake_acker(
    spec: &ForkAwareWatcherSpec,
    slot: &RoleForkWatcherSlot,
    self_canon: &str,
    bound: &mut bool,
) {
    if *bound {
        return;
    }
    let (Some(ref cursor), Some(bridge)) = (&spec.cursor, slot.get()) else {
        return;
    };
    let c = Arc::clone(cursor);
    let st = spec.store.clone();
    let p = spec.principal.clone();
    bridge.role_fork.set_trunk_wake_acker(
        self_canon,
        Arc::new(move |seq| {
            let _ = c.ack_seq(&st, &p, seq);
        }),
    );
    *bound = true;
}

struct OrphanForkMonitor {
    store: Store,
    principal: String,
    self_canon: String,
    fork_principal: String,
    wake: StoreEvent,
    is_followup: bool,
    role_fork: crate::role_fork::RoleForkCoordinator,
    stop: CancellationToken,
}

fn spawn_orphan_fork_monitor(mon: OrphanForkMonitor) {
    let OrphanForkMonitor {
        store,
        principal,
        self_canon,
        fork_principal,
        wake,
        is_followup,
        role_fork,
        stop,
    } = mon;
    if !role_fork.claim_orphan_monitor(&self_canon, wake.seq) {
        return;
    }
    tokio::spawn(async move {
        loop {
            let st = store.clone();
            let fp = fork_principal.clone();
            let wseq = wake.seq;
            let outcome = tokio::task::spawn_blocking(move || {
                crate::role_fork::poll_orphaned_fork(&st, &fp, wseq, is_followup, epoch_now_ms())
            })
            .await
            .unwrap_or(crate::role_fork::OrphanForkPoll::Running);
            match outcome {
                crate::role_fork::OrphanForkPoll::Running => {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(ORPHAN_FORK_POLL_INTERVAL) => {}
                    }
                }
                crate::role_fork::OrphanForkPoll::Completed => {
                    let st = store.clone();
                    let p = principal.clone();
                    let sc = self_canon.clone();
                    let rf = role_fork.clone();
                    let pl = wake.payload.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if crate::activity::record_fork_consumed_wake(&st, &p, wseq, &pl).is_ok() {
                            rf.ack_trunk_wake(&sc, wseq);
                        }
                        rf.finish_orphan_monitor(&sc, wseq);
                    })
                    .await;
                    break;
                }
                crate::role_fork::OrphanForkPoll::NeedsReplay => {
                    let st = store.clone();
                    let p = principal.clone();
                    let sc = self_canon.clone();
                    let fp = fork_principal.clone();
                    let rf = role_fork.clone();
                    let src = if is_followup {
                        crate::role_fork::FORK_FOLLOWUP_SOURCE
                    } else {
                        crate::role_fork::FORK_RECOVERY_SOURCE
                    };
                    let mut pl = wake.payload.clone();
                    if let Some(obj) = pl.as_object_mut() {
                        obj.insert("source".into(), json!(src));
                        obj.insert("target".into(), json!(&self_canon));
                        if wseq > 0 {
                            obj.insert(
                                crate::role_fork::META_RECOVERED_WAKE_SEQ.into(),
                                json!(wseq),
                            );
                        }
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        let res = crate::role_fork::emit_durable_trunk_wake(
                            &st,
                            Some(fp.as_str()),
                            &p,
                            &sc,
                            pl,
                        );
                        if res.is_ok() {
                            rf.ack_trunk_wake(&sc, wseq);
                        }
                        rf.finish_orphan_monitor(&sc, wseq);
                    })
                    .await;
                    break;
                }
            }
        }
    });
}

async fn run_fork_aware_watcher(
    spec: ForkAwareWatcherSpec,
    slot: RoleForkWatcherSlot,
    turn_active: Arc<AtomicBool>,
    sink: EventQueue,
    stop: CancellationToken,
) {
    let boot_store = spec.store.clone();
    let boot_head_seq = tokio::task::spawn_blocking(move || boot_store.head_seq().unwrap_or(0))
        .await
        .unwrap_or(0);
    let raw_q = EventQueue::default();
    let filter_for_urg = spec.cfg.filter.clone();
    let ta_for_urg = Arc::clone(&turn_active);
    let watcher = StoreWatcher::new(spec.store.clone(), spec.cfg.clone())
        .with_alias(&spec.alias)
        .with_turn_active(Arc::clone(&turn_active))
        .with_urgent_predicate(move |ev, p| {
            if ev.kind == crate::attention_cap::EVENT_WAKE_DELIVER {
                // Deliver urgent `wake.deliver` as a mid-turn `interrupt` only when a live turn is
                // already running; when idle or replaying pre-boot uncommitted wakes on restart,
                // keep it as a turn-triggering `store.event` elevated to `WAKE_PRIORITY_URGENT` so
                // `StoreWatcher`'s pre-boot urgent skip and idle `interrupt` drop never swallow it.
                ev.seq > boot_head_seq
                    && ta_for_urg.load(Ordering::Acquire)
                    && crate::role_fork::is_urgent_wake_event(ev)
                    && impromptu_store::urgent_targets_principal(ev, p)
            } else {
                filter_for_urg.is_urgent_event(ev)
                    && impromptu_store::urgent_targets_principal(ev, p)
            }
        });
    let watcher_task = tokio::spawn(watcher.run(raw_q.clone(), stop.clone()));
    let self_canon = impromptu_store::backend::canonical_caller_principal(&spec.principal)
        .unwrap_or_else(|_| format!("agent:{}", spec.principal));
    let mut acker_bound = false;
    bind_trunk_wake_acker(&spec, &slot, &self_canon, &mut acker_bound);
    loop {
        let mut drained = raw_q.drain_where(|_| true);
        if !drained.is_empty() && !turn_active.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
            drained.extend(raw_q.drain_where(|_| true));
        }
        if !drained.is_empty() {
            bind_trunk_wake_acker(&spec, &slot, &self_canon, &mut acker_bound);
            let mut out_batch = Vec::with_capacity(drained.len());
            let mut pending_acks = Vec::new();
            for mut ev in drained {
                if stop.is_cancelled() {
                    break;
                }
                let seq = ev.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
                match should_suppress_for_fork(
                    &spec,
                    &slot,
                    &self_canon,
                    &ev,
                    &turn_active,
                    boot_head_seq,
                    &stop,
                )
                .await
                {
                    ForkSuppress::Deliver { priority } => {
                        if priority > ev.priority {
                            ev = ev.with_priority(priority);
                        }
                        let shutdown_ev = maybe_build_shutdown_event(
                            &ev,
                            &spec.alias,
                            &spec.principal,
                            &spec.shutdown_targets,
                            &spec.control_kinds,
                        );
                        out_batch.push(ev);
                        if let Some(sev) = shutdown_ev {
                            out_batch.push(sev);
                        }
                    }
                    ForkSuppress::DeferTurn(turn_ev) => {
                        out_batch.push(*turn_ev);
                    }
                    ForkSuppress::HoldForFork => {
                        if let (Some(ref cursor), true) = (&spec.cursor, seq > 0) {
                            cursor.hold_for_fork(seq);
                            if slot
                                .get()
                                .is_some_and(|b| b.role_fork.is_seq_settled(&self_canon, seq))
                            {
                                pending_acks.push(seq);
                            }
                        }
                    }
                    ForkSuppress::AckNow => {
                        if seq > 0 {
                            pending_acks.push(seq);
                        }
                    }
                }
            }
            if !pending_acks.is_empty() {
                if let Some(ref cursor) = spec.cursor {
                    let c = Arc::clone(cursor);
                    let st = spec.store.clone();
                    let p = spec.principal.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        for seq in pending_acks {
                            let _ = c.ack_seq(&st, &p, seq);
                        }
                    })
                    .await;
                }
            }
            if !out_batch.is_empty() {
                sink.push_all(out_batch);
            }
            continue;
        }
        if stop.is_cancelled() {
            break;
        }
        let notified = raw_q.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if raw_q.has_pending(|_| true) {
            continue;
        }
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = notified => {}
        }
    }
    let _ = watcher_task.await;
}

const EVENT_KIND_INTERRUPT: &str = "interrupt";

enum ForkSuppress {
    Deliver { priority: i32 },
    DeferTurn(Box<Event>),
    HoldForFork,
    AckNow,
}

fn build_deferred_store_turn_event(ev: &StoreEvent, raw_alias: &str, priority: i32) -> Event {
    let alias = opt_trimmed(Some(raw_alias));
    let d = ev.payload.as_str().map_or_else(|| ev.payload.to_string(), str::to_string);
    let text = match alias {
        Some(ref a) => format!(
            "[store:{a} seq={} kind={} by {} target={}] {d}",
            ev.seq, ev.kind, ev.actor, ev.target
        ),
        None => format!(
            "[store seq={} kind={} by {} target={}] {d}",
            ev.seq, ev.kind, ev.actor, ev.target
        ),
    };
    let source = alias.as_deref().map_or_else(
        || format!("store:{}", ev.target),
        |a| format!("store:{a}:{}", ev.target),
    );
    let mut pl = json!({
        "source": source,
        "text": text,
        "turn": true,
        "seq": ev.seq,
        "kind": ev.kind,
        "actor": ev.actor,
        "target": ev.target,
        "payload": ev.payload,
    });
    if let Some(ref a) = alias {
        pl["store"] = json!(a);
        pl["store_alias"] = json!(a);
    }
    let out = Event::new(DEFAULT_STORE_EVENT_KIND, pl);
    if priority > out.priority { out.with_priority(priority) } else { out }
}

async fn maybe_defer_side_question_steer(
    spec: &ForkAwareWatcherSpec,
    ev: &Event,
    sev: &StoreEvent,
    priority: i32,
) -> Option<ForkSuppress> {
    if ev.kind != STEER_EVENT_KIND {
        return None;
    }
    let st = spec.store.clone();
    let pl = sev.payload.clone();
    let is_sq = tokio::task::spawn_blocking(move || {
        crate::role_fork::side_question_thread_for_payload(&st, &pl).is_some()
    })
    .await
    .unwrap_or(false);
    is_sq.then(|| {
        ForkSuppress::DeferTurn(Box::new(build_deferred_store_turn_event(
            sev,
            &spec.alias,
            priority,
        )))
    })
}

async fn load_store_event_by_seq(store: &Store, seq: u64) -> Option<StoreEvent> {
    if seq == 0 {
        return None;
    }
    let st = store.clone();
    tokio::task::spawn_blocking(move || {
        st.events_since(seq.saturating_sub(1), Some(4))
            .ok()
            .and_then(|list| list.into_iter().find(|e| e.seq == seq))
    })
    .await
    .ok()
    .flatten()
}

fn wake_target<'a>(inner_payload: Option<&'a Value>, fallback: &'a str) -> &'a str {
    inner_payload
        .and_then(|p| p.get("target"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback)
        .trim()
}

async fn claim_trunk_or_ack(
    bridge: &ActorBridge,
    self_canon: &str,
    seq: u64,
    reason: crate::role_fork::ForkSkipReason,
    priority: i32,
) -> ForkSuppress {
    if seq == 0 {
        return ForkSuppress::Deliver { priority };
    }
    let decision = bridge.role_fork.claim_trunk_delivery(self_canon, seq, reason).await;
    if matches!(decision, crate::role_fork::WakeForkDecision::AlreadyConsumed) {
        ForkSuppress::AckNow
    } else if decision.suppresses_trunk_delivery() {
        if bridge.role_fork.is_seq_in_flight(self_canon, seq) {
            ForkSuppress::HoldForFork
        } else {
            ForkSuppress::AckNow
        }
    } else {
        ForkSuppress::Deliver { priority }
    }
}

fn tracks_mid_turn_trunk_thread(
    reason: crate::role_fork::ForkSkipReason,
    sev: &StoreEvent,
) -> bool {
    use crate::role_fork::{ForkSkipReason, FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE};
    match reason {
        ForkSkipReason::RoleDisabled => false,
        ForkSkipReason::InternalWake => matches!(
            sev.payload.get("source").and_then(Value::as_str),
            Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
        ),
        _ => true,
    }
}

/// Returns `true` on startup catch-up when `ev` is a non-urgent, non-human wake whose items are
/// all stale automated `[flywheel]` echoes or `task_*`/`task.`/`mention` wakes targeting an
/// already-terminal (or deleted) `task` node. Never returns `true` for real human/external wakes,
/// urgent wakes, fork recovery/follow-up wakes, or non-terminal task wakes (e.g. `task_approved`).
fn is_stale_automated_boot_wake(store: &Store, ev: &StoreEvent) -> bool {
    use crate::role_fork::{
        is_flywheel_source_reply_item, is_prioritized_human_wake, is_urgent_wake_event,
        node_bridged, FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE,
    };
    if ev.seq == 0
        || ev.kind != crate::attention_cap::EVENT_WAKE_DELIVER
        || is_urgent_wake_event(ev)
        || matches!(
            ev.payload.get("source").and_then(Value::as_str),
            Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
        )
        || is_prioritized_human_wake(store, ev)
    {
        return false;
    }
    let is_fw_author = |raw: &str| {
        let low = raw.trim().to_ascii_lowercase();
        matches!(low.as_str(), "flywheel" | "agent:flywheel")
    };
    let is_stale_item = |v: &Value| {
        let node = v
            .get("node_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|id| store.node_get(id).ok().flatten());
        if is_flywheel_source_reply_item(v, node.as_ref())
            || v.get("author").and_then(Value::as_str).is_some_and(is_fw_author)
        {
            return true;
        }
        let Some(ref n) = node else { return false };
        if !node_bridged(n) {
            let fw_body_author =
                n.body.get("author").and_then(Value::as_str).is_some_and(is_fw_author);
            let fw_prefix = n
                .body
                .get("body")
                .or_else(|| n.body.get("content"))
                .and_then(Value::as_str)
                .is_some_and(|b| b.trim_start().starts_with("[flywheel] "));
            if fw_body_author || fw_prefix {
                return true;
            }
        }
        let is_task_or_mention = v.get("reason").and_then(Value::as_str).is_some_and(|r| {
            let low = r.trim().to_ascii_lowercase();
            let s = low.strip_prefix("event:").unwrap_or(&low);
            s.starts_with("task_") || s.starts_with("task.") || s == "mention"
        });
        is_task_or_mention
            && n.has_tag("task")
            && (n.deleted || super::watchdog::is_terminal_node(n))
    };
    if let Some(items) =
        ev.payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty())
    {
        return items.iter().all(is_stale_item);
    }
    is_stale_item(&ev.payload)
}

async fn classify_wake_replay_and_priority(
    store: &Store,
    principal: &str,
    self_canon: &str,
    cursor: Option<&Arc<DeferredWatcherCursor>>,
    sev: &StoreEvent,
    is_boot_replay: bool,
) -> Option<i32> {
    let recovered_seq = sev
        .payload
        .get(crate::role_fork::META_RECOVERED_WAKE_SEQ)
        .and_then(Value::as_u64)
        .filter(|&s| s > 0);
    if recovered_seq
        .is_some_and(|rs| cursor.is_some_and(|c| c.has_unacked_or_completed_trunk_seq(rs)))
    {
        return None;
    }
    let st = store.clone();
    let p = principal.to_string();
    let sc = self_canon.to_string();
    let ev_c = sev.clone();
    tokio::task::spawn_blocking(move || {
        if let Ok(Some(actor)) = actor_get(&st, &p) {
            if (ev_c.seq > 0 && crate::activity::actor_fork_consumed_contains(&actor, ev_c.seq))
                || recovered_seq
                    .is_some_and(|rs| crate::activity::actor_fork_consumed_contains(&actor, rs))
            {
                return None;
            }
        }
        if is_boot_replay
            && (crate::role_fork::is_already_answered_human_wake(&st, &sc, &ev_c)
                || is_stale_automated_boot_wake(&st, &ev_c))
        {
            let _ = crate::activity::record_fork_consumed_wake(&st, &p, ev_c.seq, &ev_c.payload);
            return None;
        }
        let prio = if crate::role_fork::is_urgent_wake_event(&ev_c) {
            WAKE_PRIORITY_URGENT
        } else if crate::role_fork::is_prioritized_human_wake(&st, &ev_c) {
            WAKE_PRIORITY_HUMAN
        } else {
            0
        };
        Some(prio)
    })
    .await
    .unwrap_or(Some(0))
}

async fn should_suppress_for_fork(
    spec: &ForkAwareWatcherSpec,
    slot: &RoleForkWatcherSlot,
    self_canon: &str,
    ev: &Event,
    turn_active: &AtomicBool,
    boot_head_seq: u64,
    stop: &CancellationToken,
) -> ForkSuppress {
    use crate::role_fork::{ForkSkipReason, WakeForkDecision};

    let store = &spec.store;
    let is_interrupt = ev.kind == EVENT_KIND_INTERRUPT;
    if ev.kind != DEFAULT_STORE_EVENT_KIND && ev.kind != STEER_EVENT_KIND && !is_interrupt {
        return ForkSuppress::Deliver { priority: 0 };
    }
    let inner_kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
    let seq = ev.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
    if !is_interrupt && matches!(inner_kind, "edge.put" | "edge.deleted") {
        if load_store_event_by_seq(store, seq)
            .await
            .is_some_and(|se| crate::migrate::is_quiet_migration_edge_event(&se))
        {
            return ForkSuppress::AckNow;
        }
        return ForkSuppress::Deliver { priority: 0 };
    }
    if inner_kind != crate::attention_cap::EVENT_WAKE_DELIVER {
        return ForkSuppress::Deliver { priority: 0 };
    }
    let outer_target = wake_target(
        ev.payload.get("payload"),
        ev.payload.get("target").and_then(Value::as_str).unwrap_or(""),
    );
    let outer_targets_self = targets_principal_local(outer_target, self_canon);
    let bridge_opt = slot.get();
    if is_interrupt {
        return match (outer_targets_self, bridge_opt) {
            (true, Some(bridge)) => {
                claim_trunk_or_ack(&bridge, self_canon, seq, ForkSkipReason::Urgent, 0).await
            }
            _ => ForkSuppress::Deliver { priority: 0 },
        };
    }
    if let Some(ref bridge) = bridge_opt {
        if seq > 0 {
            if let Some(cached) = bridge.role_fork.cached_decision(self_canon, seq) {
                if matches!(cached, WakeForkDecision::AlreadyConsumed) {
                    return ForkSuppress::AckNow;
                }
                if cached.suppresses_trunk_delivery() {
                    if bridge.role_fork.is_seq_in_flight(self_canon, seq) {
                        return ForkSuppress::HoldForFork;
                    }
                    if bridge.role_fork.is_seq_settled(self_canon, seq) {
                        return ForkSuppress::AckNow;
                    }
                    // Otherwise fall through so a cached orphan-fork decision (e.g. routed first
                    // by `relay_wake_deliver` after trunk restart) still starts its monitor.
                }
            }
        }
    }
    // `StoreWatcher` omits `created_at` on `store.event` and raw `StoreEvent::payload` on mid-turn
    // `steer` previews; fall back to loading the authoritative event by `seq`.
    let mut store_ev = (ev.kind == DEFAULT_STORE_EVENT_KIND)
        .then(|| super::relay::parse_wrapped_store_event(&ev.payload))
        .flatten();
    if store_ev.is_none() || (seq > 0 && seq <= boot_head_seq) {
        if let Some(loaded) = load_store_event_by_seq(store, seq).await {
            store_ev = Some(loaded);
        }
    }
    let Some(sev) = store_ev else {
        return match (outer_targets_self, bridge_opt) {
            (true, Some(bridge)) => {
                claim_trunk_or_ack(
                    &bridge,
                    self_canon,
                    seq,
                    ForkSkipReason::ActiveThreadConflict,
                    0,
                )
                .await
            }
            _ => ForkSuppress::Deliver { priority: 0 },
        };
    };
    if !targets_principal_local(wake_target(Some(&sev.payload), &sev.target), self_canon) {
        return ForkSuppress::Deliver { priority: 0 };
    }
    let is_boot_replay = ev.kind == DEFAULT_STORE_EVENT_KIND && seq > 0 && seq <= boot_head_seq;
    let Some(priority) = classify_wake_replay_and_priority(
        store,
        &spec.principal,
        self_canon,
        spec.cursor.as_ref(),
        &sev,
        is_boot_replay,
    )
    .await
    else {
        return ForkSuppress::AckNow;
    };
    let effective_prio = if ev.kind == DEFAULT_STORE_EVENT_KIND { priority } else { 0 };
    let Some(bridge) = bridge_opt else {
        if let Some(deferred) = maybe_defer_side_question_steer(spec, ev, &sev, priority).await {
            return deferred;
        }
        return ForkSuppress::Deliver { priority: effective_prio };
    };
    match bridge.decide_self_wake(&sev).await {
        Ok(WakeForkDecision::AlreadyConsumed) => ForkSuppress::AckNow,
        Ok(decision @ (WakeForkDecision::Forked { .. } | WakeForkDecision::QueuedOnFork { .. })) => {
            let (fork_principal, is_followup) = match decision {
                WakeForkDecision::Forked { fork_principal, .. } => (fork_principal, false),
                WakeForkDecision::QueuedOnFork { fork_principal, .. } => (fork_principal, true),
                _ => unreachable!(),
            };
            if bridge.role_fork.is_seq_settled(self_canon, sev.seq) {
                return ForkSuppress::AckNow;
            }
            if !bridge.role_fork.is_tracked_fork(&fork_principal)
                && !bridge.role_fork.is_seq_in_flight(self_canon, sev.seq)
            {
                spawn_orphan_fork_monitor(OrphanForkMonitor {
                    store: store.clone(),
                    principal: spec.principal.clone(),
                    self_canon: self_canon.to_string(),
                    fork_principal,
                    wake: sev,
                    is_followup,
                    role_fork: bridge.role_fork.clone(),
                    stop: stop.clone(),
                });
            }
            ForkSuppress::HoldForFork
        }
        Ok(WakeForkDecision::DeliverToTrunk { reason }) => {
            if let Some(deferred) = maybe_defer_side_question_steer(spec, ev, &sev, priority).await {
                return deferred;
            }
            if ev.kind == STEER_EVENT_KIND && tracks_mid_turn_trunk_thread(reason, &sev) {
                let epoch = bridge.role_fork.local_turn_epoch(self_canon);
                if turn_active.load(Ordering::Acquire) {
                    let st = store.clone();
                    let pl = sev.payload.clone();
                    if let Ok(threads) = tokio::task::spawn_blocking(move || {
                        crate::role_fork::extract_turn_active_threads(&st, &pl)
                    })
                    .await
                    {
                        if turn_active.load(Ordering::Acquire) {
                            bridge.role_fork.add_local_active_threads_at(
                                self_canon, epoch, threads,
                            );
                        }
                    }
                }
            }
            ForkSuppress::Deliver { priority: effective_prio }
        }
        Err(err) => {
            eprintln!("[role_fork] watcher wake routing failed for {self_canon}: {err}");
            let res = claim_trunk_or_ack(
                &bridge,
                self_canon,
                sev.seq,
                ForkSkipReason::ActiveThreadConflict,
                effective_prio,
            )
            .await;
            if matches!(res, ForkSuppress::Deliver { .. }) {
                if let Some(deferred) =
                    maybe_defer_side_question_steer(spec, ev, &sev, priority).await
                {
                    return deferred;
                }
            }
            res
        }
    }
}

fn maybe_build_shutdown_event(
    ev: &Event,
    alias: &str,
    principal: &str,
    targets: &[String],
    control_kinds: &[String],
) -> Option<Event> {
    if ev.kind != DEFAULT_STORE_EVENT_KIND || control_kinds.is_empty() {
        return None;
    }
    let kind = opt_trimmed(ev.payload["kind"].as_str()).unwrap_or_default();
    if !control_kinds.iter().any(|k| k.eq_ignore_ascii_case(&kind)) {
        return None;
    }
    let tgt = opt_trimmed(ev.payload["target"].as_str()).unwrap_or_default();
    let actor = opt_trimmed(ev.payload["actor"].as_str()).unwrap_or_default();
    let matched = targets_principal_local(&tgt, principal)
        || (actor != principal
            && !tgt.is_empty()
            && (tgt == "*" || targets.iter().any(|t| t == &tgt || t == "*")));
    if !matched {
        return None;
    }
    let force = ev.payload["payload"]["force"].as_bool().unwrap_or(false);
    let mut pl = json!({ "force": force, "reason": format!("store shutdown by {actor}") });
    if alias != DEFAULT_STORE_ALIAS {
        pl["store"] = json!(alias);
    }
    Some(Event::new("shutdown", pl).with_priority(CONTROL_SHUTDOWN_PRIORITY))
}

fn targets_principal_local(target: &str, principal: &str) -> bool {
    let (t, p) = (target.trim(), principal.trim());
    !p.is_empty()
        && (t == p
            || t.strip_prefix("agent:") == Some(p)
            || p.strip_prefix("agent:") == Some(t))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actors::{
        mark_actor_offline, mark_actor_retired_as, META_MANUALLY_STOPPED, TAG_OFFLINE,
    };
    use impromptu_store::in_memory_store;
    use std::sync::Mutex;

    #[test]
    fn is_supervisor_actor_live_survives_offline_tag_with_live_pid_and_respects_manual_stop() {
        let store = in_memory_store();
        let caller = Caller::new("lead");
        let mut child = std::process::Command::new("sleep")
            .arg("10")
            .spawn()
            .expect("spawn live sleep process");
        let my_pid = child.id();
        let observed = Mutex::new(None);
        let actor = actor_upsert_host_spawn(
            &store,
            &caller,
            ActorUpsertReq {
                id: Some("lead".into()),
                tags: vec!["actor".into()],
                meta: Some(json!({ "pid": my_pid })),
                ..Default::default()
            },
            &["actor".into()],
        )
        .unwrap();
        assert!(is_supervisor_actor_live(&actor, 1, &observed));

        // Simulate transient offline/stale heartbeat while PID is still live.
        mark_actor_offline(&store, "lead");
        let offline_actor = actor_get(&store, "lead").unwrap().unwrap();
        assert!(offline_actor.tags.iter().any(|t| t == TAG_OFFLINE));
        assert!(
            is_supervisor_actor_live(&offline_actor, 1, &observed),
            "live supervisor PID must suppress false lease expiry on transient offline tag"
        );

        // Explicit manual stop must still report not live even with a live PID.
        actor_upsert_host_spawn(
            &store,
            &caller,
            ActorUpsertReq {
                id: Some("lead".into()),
                tags: vec!["actor".into(), TAG_OFFLINE.into()],
                meta: Some(json!({ "pid": my_pid, META_MANUALLY_STOPPED: true })),
                ..Default::default()
            },
            &["actor".into()],
        )
        .unwrap();
        let stopped = actor_get(&store, "lead").unwrap().unwrap();
        assert!(!is_supervisor_actor_live(&stopped, 1, &observed));

        // Retired non-standing supervisor must also report not live.
        let w_caller = Caller::new("worker-1");
        actor_upsert_host_spawn(
            &store,
            &w_caller,
            ActorUpsertReq {
                id: Some("worker-1".into()),
                tags: vec!["actor".into(), "ephemeral".into()],
                meta: Some(json!({ "pid": my_pid, "ephemeral": true })),
                ..Default::default()
            },
            &["actor".into()],
        )
        .unwrap();
        assert!(mark_actor_retired_as(&store, Some(&w_caller), "worker-1", Some("done")).unwrap());
        let retired = actor_get(&store, "worker-1").unwrap().unwrap();
        assert!(!is_supervisor_actor_live(&retired, 1, &observed));

        // Paged-out supervisor must also report not live even with a live PID.
        let p_caller = Caller::new("lead-paged");
        let paged = actor_upsert_host_spawn(
            &store,
            &p_caller,
            ActorUpsertReq {
                id: Some("lead-paged".into()),
                tags: vec!["actor".into(), crate::actor_bridge::watchdog::TAG_PAGED_OUT.into()],
                meta: Some(json!({ "pid": my_pid })),
                ..Default::default()
            },
            &["actor".into()],
        )
        .unwrap();
        assert!(!is_supervisor_actor_live(&paged, 1, &Mutex::new(None)));

        // Unanchored offline actor (fresh observed=None + TAG_OFFLINE) must NOT adopt live PID.
        let off_caller = Caller::new("lead-off");
        actor_upsert_host_spawn(
            &store,
            &off_caller,
            ActorUpsertReq {
                id: Some("lead-off".into()),
                tags: vec!["actor".into()],
                meta: Some(json!({ "pid": my_pid })),
                ..Default::default()
            },
            &["actor".into()],
        )
        .unwrap();
        mark_actor_offline(&store, "lead-off");
        let already_off = actor_get(&store, "lead-off").unwrap().unwrap();
        assert!(already_off.offline);
        let unanchored = Mutex::new(None);
        assert!(
            !is_supervisor_actor_live(&already_off, 1, &unanchored),
            "offline actor without prior anchor must not adopt live PID"
        );
        assert!(lock_or_recover(&unanchored).is_none());

        // Recycled PID after `mark_actor_offline` bumps `actor.version` (`prev_start != cur_start`)
        // must report not live without re-anchoring `*observed`.
        let r_caller = Caller::new("lead-recycled");
        let r_actor = actor_upsert_host_spawn(
            &store,
            &r_caller,
            ActorUpsertReq {
                id: Some("lead-recycled".into()),
                tags: vec!["actor".into()],
                meta: Some(json!({ "pid": my_pid })),
                ..Default::default()
            },
            &["actor".into()],
        )
        .unwrap();
        let recycled_obs = Mutex::new(Some((my_pid, 1, r_actor.version)));
        mark_actor_offline(&store, "lead-recycled");
        let r_offline = actor_get(&store, "lead-recycled").unwrap().unwrap();
        assert_ne!(r_offline.version, r_actor.version);
        if cfg!(target_os = "linux") {
            assert!(
                !is_supervisor_actor_live(&r_offline, 1, &recycled_obs),
                "PID reuse after mark_actor_offline must not adopt recycled PID"
            );
            assert_eq!(lock_or_recover(&recycled_obs).unwrap().1, 1);
        }

        let _ = child.kill();
        let _ = child.wait();
    }

    #[tokio::test]
    async fn store_wiring_and_escalation_keep_consumed_wake_seq_uncommitted_on_interrupted_turn() {
        use crate::activity::{META_ACTIVE_TURN, META_CONSUMED_WAKE_SEQ, META_LAST_TURN_DONE_MS};
        use crate::actor_bridge::escalation::attach_error_escalation;
        use crate::checkpoint::{install_pause_checkpoint, PauseCheckpointConfig, ShutdownReason};
        use impromptu_core::{CancellationToken, Event, EventQueue};

        let store = in_memory_store();
        let caller = Caller::new("worker-int");
        actor_upsert_host_spawn(
            &store,
            &caller,
            ActorUpsertReq {
                id: Some("worker-int".into()),
                tags: vec!["actor".into()],
                ..Default::default()
            },
            &["actor".into()],
        )
        .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        cursor.advance(&store, "worker-int", 42, &[42]).unwrap();
        cursor.mark_delivered(42);
        let mut cursors = BTreeMap::new();
        cursors.insert(DEFAULT_STORE_ALIAS.to_string(), Arc::clone(&cursor));
        let life_cursors = Arc::new(cursors);
        let life_turn_active = Arc::new(AtomicBool::new(false));
        let life_progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
        let life_stores = vec![WiredStore {
            alias: DEFAULT_STORE_ALIAS.into(),
            path: None,
            primary: true,
            store: store.clone(),
            principal: Some("worker-int".into()),
            role: Some("worker".into()),
            watcher_bg: false,
        }];

        let tmp = tempfile::TempDir::new().unwrap();
        let mut ctx = Context::new();
        let pause = install_pause_checkpoint(
            &mut ctx,
            PauseCheckpointConfig {
                principal: "worker-int".into(),
                role: "worker".into(),
                scope_kind: Some("task".into()),
                scope_id: "t-1".into(),
                trace_id: "tr-1".into(),
                session_id: None,
                workspace_id: None,
                pending_cl: None,
                checkpoint_path: tmp.path().join("pause_checkpoint.json"),
                dirty_scan_timeout: std::time::Duration::from_millis(50),
                write_checkpoint: false,
                listen_signals: false,
                supervisor_lease: None,
                on_pause: None,
            },
        );
        ctx.on(
            "agent-store-lifecycle",
            ["turn.start", "step.start", "tool.call", "turn.error", "turn.done", "app.shutdown"],
            move |inp, _| {
                Box::pin(handle_presence_lifecycle(
                    life_stores.clone(),
                    Arc::clone(&life_cursors),
                    Arc::clone(&life_turn_active),
                    Arc::clone(&life_progress),
                    inp,
                ))
            },
        );
        let _relay = attach_error_escalation(
            &mut ctx,
            Some(&store),
            Some("worker-int"),
            Some("worker"),
            Some("lead"),
        );

        let q = EventQueue::default();
        let stop = CancellationToken::new();
        ctx.dispatch_event(
            Event::new(
                "turn.start",
                json!({ "turn": 1, "payload": { "node_id": "post-1", "store_seq": 42 } }),
            ),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
        let a_start = actor_get(&store, "worker-int").unwrap().unwrap();
        assert_eq!(a_start.meta.get(META_ACTIVE_TURN).and_then(Value::as_bool), Some(true));

        // Pause-interrupt `turn.done` (completed/preempted while pausing) must clear active_turn
        // WITHOUT committing cursor or advancing `consumed_wake_seq` / `last_turn_done_ms`.
        pause.request_pause(ShutdownReason::Sigterm);
        ctx.dispatch_event(
            Event::new("turn.done", json!({ "turn": 1, "status": "completed", "steps": 1 })),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
        let a_done = actor_get(&store, "worker-int").unwrap().unwrap();
        assert!(a_done.meta.get(META_ACTIVE_TURN).is_none(), "active_turn must clear: {:?}", a_done.meta);
        assert!(
            a_done.meta.get(META_CONSUMED_WAKE_SEQ).is_none(),
            "interrupted turn.done must not advance consumed_wake_seq: {:?}",
            a_done.meta
        );
        assert!(
            a_done.meta.get(META_LAST_TURN_DONE_MS).is_none(),
            "interrupted turn.done must not stamp last_turn_done_ms: {:?}",
            a_done.meta
        );
        assert_eq!(cursor.max_delivered_in_turn(), None);
        assert_eq!(crate::edges::watcher_cursor_get(&store, "worker-int").unwrap(), None);

        // Shutdown-interrupt `turn.error` (`aborted`) must likewise keep `consumed_wake_seq` unset.
        cursor.advance(&store, "worker-int", 43, &[43]).unwrap();
        cursor.mark_delivered(43);
        ctx.dispatch_event(
            Event::new(
                "turn.start",
                json!({ "turn": 2, "payload": { "node_id": "post-2", "store_seq": 43 } }),
            ),
            3,
            &q,
            &stop,
        )
        .await
        .unwrap();
        ctx.shutting_down = true;
        ctx.dispatch_event(
            Event::new(
                "turn.error",
                json!({ "turn": 2, "status": "aborted", "error": "interrupted" }),
            ),
            4,
            &q,
            &stop,
        )
        .await
        .unwrap();
        let a_err = actor_get(&store, "worker-int").unwrap().unwrap();
        assert!(a_err.meta.get(META_ACTIVE_TURN).is_none());
        assert!(
            a_err.meta.get(META_CONSUMED_WAKE_SEQ).is_none(),
            "interrupted turn.error must not advance consumed_wake_seq: {:?}",
            a_err.meta
        );
        assert!(a_err.meta.get(META_LAST_TURN_DONE_MS).is_none());
        assert_eq!(cursor.max_delivered_in_turn(), None);
    }

    #[test]
    fn scope_pm_watcher_targets_strips_broad_pm_role_fan_out() {
        let targets = vec![
            "pm-task-7".to_string(),
            "pm".to_string(),
            "role:pm".to_string(),
            "agent:pm".to_string(),
            "agent:pm-task-7".to_string(),
            "node:task-7".to_string(),
        ];
        assert_eq!(
            scope_pm_watcher_targets("pm-task-7", &targets),
            vec!["agent:pm-task-7".to_string(), "node:task-7".to_string()]
        );

        let store = in_memory_store();
        configure_swarm_store(&store);
        let scoped = actor_upsert_host_spawn(
            &store,
            &Caller::new("pm-task-7"),
            ActorUpsertReq {
                id: Some("pm-task-7".into()),
                handles: vec!["agent:pm-task-7".into(), "role:pm".into()],
                tags: vec!["ephemeral".into(), "ephemeral_for:task-7".into(), "role:pm".into()],
                ..Default::default()
            },
            &["role:pm".into()],
        )
        .unwrap();
        assert!(is_scoped_pm_watcher_principal(Some("pm-task-7"), Some("pm"), Some(&scoped)));

        let standing = actor_upsert_host_spawn(
            &store,
            &Caller::new("pm-board"),
            ActorUpsertReq {
                id: Some("pm-board".into()),
                handles: vec!["agent:pm-board".into(), "role:program_manager".into()],
                ..Default::default()
            },
            &["role:program_manager".into()],
        )
        .unwrap();
        assert!(!is_scoped_pm_watcher_principal(
            Some("pm-board"),
            Some("program_manager"),
            Some(&standing),
        ));
    }

    #[tokio::test]
    async fn watcher_suppresses_migration_edge_events_only() {
        use impromptu_store::{CommitMeta, CommitOp, Handle};
        let store = in_memory_store();
        let human = Caller::new("human:owner");
        let slot = RoleForkWatcherSlot::default();
        let mig = store
            .commit_with_meta(
                &human,
                &[],
                &[CommitOp::PutEdge {
                    actor: human.principal.clone(),
                    src: "m-1".into(),
                    dst: Handle::Role("lead".into()),
                    kind: Some("about".into()),
                }],
                CommitMeta::with_client_op_id(format!(
                    "{}test:1",
                    crate::migrate::MIGRATION_CLIENT_OP_PREFIX
                )),
            )
            .unwrap();
        let mig_ev = Event::new(
            DEFAULT_STORE_EVENT_KIND,
            json!({ "seq": mig.events[0].seq, "kind": "edge.put", "target": "role:lead" }),
        );
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let spec = ForkAwareWatcherSpec {
            alias: "default".into(),
            store: store.clone(),
            principal: "lead".into(),
            cfg: Default::default(),
            shutdown_targets: Vec::new(),
            control_kinds: Vec::new(),
            cursor: None,
        };
        assert!(matches!(
            should_suppress_for_fork(&spec, &slot, "agent:lead", &mig_ev, &idle, 0, &stop).await,
            ForkSuppress::AckNow
        ));

        let normal = store
            .commit_as(
                &human,
                &[],
                &[CommitOp::PutEdge {
                    actor: human.principal.clone(),
                    src: "m-2".into(),
                    dst: Handle::Role("lead".into()),
                    kind: Some("about".into()),
                }],
            )
            .unwrap();
        let normal_ev = Event::new(
            DEFAULT_STORE_EVENT_KIND,
            json!({ "seq": normal.events[0].seq, "kind": "edge.put", "target": "role:lead" }),
        );
        assert!(matches!(
            should_suppress_for_fork(&spec, &slot, "agent:lead", &normal_ev, &idle, 0, &stop).await,
            ForkSuppress::Deliver { .. }
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watcher_suppresses_forked_and_queued_wakes_and_pins_trunk_fallbacks() {
        use crate::activity::{META_ACTIVE_NODE, META_ACTIVE_THREAD, META_ACTIVE_TURN};
        use crate::actor_bridge::ActorBridgeConfig;
        use crate::actors::actor_patch_meta;
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::role_fork::{
            record_actor_turn_checkpoint, RoleForkConfig, RoleForkPolicy, TurnCheckpoint,
        };
        use crate::spawn::{Spawn, SpawnConfig};
        use impromptu_core::Plugin;
        use impromptu_store::watcher::build_mid_turn_preview_event;
        use impromptu_store::{NodePutReq, STORE_PRINCIPAL};
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let tmp = tempfile::TempDir::new().unwrap();
        let gate = tmp.path().join("gate");
        std::fs::create_dir_all(&gate).unwrap();
        let bin = tmp.path().join("imp");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\nset -eu\ncat > /dev/null\nwhile [ ! -f \"{}/release\" ]; do sleep 0.02; done\n",
                gate.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let tape = tmp.path().join("state/impromptu/tapes/sess-1.jsonl");
        std::fs::create_dir_all(tape.parent().unwrap()).unwrap();
        std::fs::write(
            &tape,
            format!(
                "{}\n{}\n",
                json!({"header": {"session_id": "sess-1", "branch_id": "main"}}),
                json!({
                    "id": "sess-1:turn-1",
                    "seq": 2,
                    "ts_ms": 2,
                    "kind": "turn.done",
                    "input": {"turn": 1, "steps": 1, "status": "completed"},
                    "output": {"reply": "ok"},
                    "duration_ms": 0,
                })
            ),
        )
        .unwrap();

        let store = in_memory_store();
        configure_swarm_store(&store);
        for id in ["t0", "t1", "t_idle", "t_wf", "t_urg", "t_curg", "t_miss", "t_fail"] {
            store
                .node_put(
                    &Caller::new("human:owner"),
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec!["message".into()],
                        body: json!({"body": id, "author": "human:alice"}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        actor_upsert(
            &store,
            &Caller::new("human:owner"),
            ActorUpsertReq {
                id: Some("agent:lead".into()),
                tags: vec!["role:lead".into()],
                meta: Some(json!({"role": "lead", "session_id": "sess-1"})),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(record_actor_turn_checkpoint(
            &store,
            "lead",
            &TurnCheckpoint {
                status: Some("completed".into()),
                turn: Some(1),
                session_id: Some("sess-1".into()),
                tape_path: Some(tape.display().to_string()),
                ..Default::default()
            },
        )
        .unwrap());

        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: false,
            default_scheme: PROC_SCHEME.into(),
            imp_binary: bin,
            state_dir: Some(tmp.path().join("spawn")),
            stop_grace: Duration::from_millis(250),
            ..SpawnConfig::default()
        });
        let handle = spawn.handle();
        let fork_cfg =
            RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(4));
        let bridge = ActorBridge::new(ActorBridgeConfig::new(store.clone(), handle.clone()))
            .with_role_fork(fork_cfg.clone());
        let slot = RoleForkWatcherSlot::default();
        let mut ctx = Context::new();
        ctx.extensions.insert(slot.clone());
        spawn.register(&mut ctx).unwrap();
        bridge.register(&mut ctx).unwrap();

        let emit = |node_id: &str, urgent: bool| {
            store
                .emit_event(
                    &Caller::raw(STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "actor": "human:owner",
                        "reason": "human_post",
                        "urgent": urgent,
                        "node_id": node_id,
                        "thread_id": node_id,
                    })),
                )
                .unwrap()
        };
        // Exact `StoreWatcher` `store.event` shape (omits `created_at`).
        let as_watcher_store_event = |sev: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "source": format!("store:default:{}", sev.target),
                    "text": format!("[store:default seq={} kind={} by {} target={}] {}", sev.seq, sev.kind, sev.actor, sev.target, sev.payload),
                    "turn": true,
                    "seq": sev.seq,
                    "kind": sev.kind,
                    "actor": sev.actor,
                    "target": sev.target,
                    "payload": sev.payload,
                    "store": "default",
                    "store_alias": "default",
                }),
            )
        };

        let turn_active = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let mk_spec = |st: &Store| ForkAwareWatcherSpec {
            alias: "default".into(),
            store: st.clone(),
            principal: "lead".into(),
            cfg: Default::default(),
            shutdown_targets: Vec::new(),
            control_kinds: Vec::new(),
            cursor: None,
        };
        let spec = mk_spec(&store);

        // 1. Watcher-first `store.event` (no `created_at`) while idle pins `DeliverToTrunk` so a
        //    later `relay_wake_deliver` after trunk turns busy cannot fork the same `seq`.
        let w_idle = emit("t_idle", false);
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &as_watcher_store_event(&w_idle),
                &turn_active,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { priority: WAKE_PRIORITY_HUMAN }
        ));
        turn_active.store(true, Ordering::Release);
        actor_patch_meta(
            &store,
            &Caller::new("lead"),
            "lead",
            vec![
                (META_ACTIVE_TURN.into(), Some(json!(true))),
                (META_ACTIVE_THREAD.into(), Some(json!("t0"))),
                (META_ACTIVE_NODE.into(), Some(json!("t0"))),
            ],
            None,
        )
        .unwrap();
        assert!(
            !bridge.relay_wake_deliver(&w_idle).await.unwrap(),
            "idle-delivered store.event must not fork once trunk turns busy"
        );
        assert_eq!(bridge.role_fork().active_fork_count("lead"), 0);

        // 2. Relay-first fork: watcher's mid-turn `steer` preview is suppressed and held until fork exit.
        let w1 = emit("t1", false);
        assert!(bridge.relay_wake_deliver(&w1).await.unwrap());
        let w1_steer = build_mid_turn_preview_event(&w1, Some("default"));
        assert!(
            matches!(
                should_suppress_for_fork(&spec, &slot, "agent:lead", &w1_steer, &turn_active, 0, &stop)
                    .await,
                ForkSuppress::HoldForFork
            ),
            "forked wake must be suppressed and held on mid-turn steer preview"
        );

        // 3. Relay-first queued follow-up: both `steer` and `created_at`-less `store.event` are
        //    suppressed and held until fork exit.
        let w1_fu = emit("t1", false);
        assert!(bridge.relay_wake_deliver(&w1_fu).await.unwrap());
        let w1_fu_steer = build_mid_turn_preview_event(&w1_fu, Some("default"));
        assert!(
            matches!(
                should_suppress_for_fork(&spec, &slot, "agent:lead", &w1_fu_steer, &turn_active, 0, &stop)
                    .await,
                ForkSuppress::HoldForFork
            ),
            "queued follow-up must be suppressed and held on mid-turn steer preview"
        );
        let w1_fu2 = emit("t1", false);
        assert!(bridge.relay_wake_deliver(&w1_fu2).await.unwrap());
        assert!(
            matches!(
                should_suppress_for_fork(
                    &spec,
                    &slot,
                    "agent:lead",
                    &as_watcher_store_event(&w1_fu2),
                    &turn_active,
                    0,
                    &stop,
                )
                .await,
                ForkSuppress::HoldForFork
            ),
            "queued follow-up must be suppressed and held on store.event lacking created_at"
        );

        // 4. Watcher-first `steer`: forks once, suppresses trunk, and relay agrees without
        //    spawning a second fork.
        let w_wf = emit("t_wf", false);
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &build_mid_turn_preview_event(&w_wf, Some("default")),
                &turn_active,
                0,
                &stop,
            )
            .await,
            ForkSuppress::HoldForFork
        ));
        assert!(bridge.relay_wake_deliver(&w_wf).await.unwrap());
        assert_eq!(bridge.role_fork().active_fork_count("lead"), 2);

        // 5. Urgent and custom-urgent `interrupt` events deliver to trunk and block relay forking.
        for (nid, urgent) in [("t_urg", true), ("t_curg", false)] {
            let wu = emit(nid, urgent);
            let int_ev = Event::new(
                "interrupt",
                json!({
                    "seq": wu.seq,
                    "kind": wu.kind,
                    "target": wu.target,
                    "payload": wu.payload,
                }),
            );
            assert!(matches!(
                should_suppress_for_fork(&spec, &slot, "agent:lead", &int_ev, &turn_active, 0, &stop).await,
                ForkSuppress::Deliver { .. }
            ));
            assert!(
                !bridge.relay_wake_deliver(&wu).await.unwrap(),
                "interrupt-delivered wake '{nid}' must not also fork"
            );
        }
        assert_eq!(bridge.role_fork().active_fork_count("lead"), 2);

        // 6. Missing authoritative event on watcher lookup: already-forked `seq` still suppresses;
        //    undecided `seq` delivers to trunk and pins `seq` so relay cannot fork it later.
        let empty_store = in_memory_store();
        let empty_spec = mk_spec(&empty_store);
        assert!(matches!(
            should_suppress_for_fork(&empty_spec, &slot, "agent:lead", &w1_steer, &turn_active, 0, &stop)
                .await,
            ForkSuppress::HoldForFork
        ));
        let w_miss = emit("t_miss", false);
        assert!(matches!(
            should_suppress_for_fork(
                &empty_spec,
                &slot,
                "agent:lead",
                &build_mid_turn_preview_event(&w_miss, Some("default")),
                &turn_active,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));
        assert!(
            !bridge.relay_wake_deliver(&w_miss).await.unwrap(),
            "fallback-delivered wake must not later fork in relay"
        );
        assert_eq!(bridge.role_fork().active_fork_count("lead"), 2);

        // 7. Live-fork wakes (origin + queued follow-up) stay suppressed even after FIFO cache
        //    eviction (> 512 newer decisions).
        for seq in 10_000..10_600 {
            bridge
                .role_fork()
                .claim_trunk_delivery(
                    "agent:lead",
                    seq,
                    crate::role_fork::ForkSkipReason::InternalWake,
                )
                .await;
        }
        assert!(matches!(
            should_suppress_for_fork(&empty_spec, &slot, "agent:lead", &w1_steer, &turn_active, 0, &stop)
                .await,
            ForkSuppress::HoldForFork
        ));
        assert!(matches!(
            should_suppress_for_fork(&empty_spec, &slot, "agent:lead", &w1_fu_steer, &turn_active, 0, &stop)
                .await,
            ForkSuppress::HoldForFork
        ));

        // 8. `extract_turn_active_threads` parses both `[store:...]` and `<system-reminder>`
        //    `STORE_EVENT` `turn.start` `user_input` payloads, and `META_ACTIVE_NODES` blocks
        //    competing forks on secondary coalesced trunk threads.
        let store_ui = as_watcher_store_event(&w1).payload["text"].clone();
        assert_eq!(
            crate::role_fork::extract_turn_active_threads(&store, &json!({"user_input": store_ui})),
            BTreeSet::from(["t1".to_string()])
        );
        assert_eq!(
            crate::role_fork::extract_turn_active_threads(
                &store,
                &json!({"user_input": w1_steer.payload["text"]})
            ),
            BTreeSet::from(["t1".to_string()])
        );
        actor_patch_meta(
            &store,
            &Caller::new("lead"),
            "lead",
            vec![(crate::activity::META_ACTIVE_NODES.into(), Some(json!(["t0", "t_idle"])))],
            None,
        )
        .unwrap();
        let w_coalesced_fu = emit("t_idle", false);
        assert_eq!(
            bridge
                .role_fork()
                .route_wake(&store, &handle, "agent:lead", &w_coalesced_fu, Some(true), store.now_ms())
                .await
                .unwrap(),
            crate::role_fork::WakeForkDecision::DeliverToTrunk {
                reason: crate::role_fork::ForkSkipReason::ActiveThreadConflict,
            }
        );

        // 9. Spawn failure: relay declines, watcher still delivers `steer` to trunk.
        let fail_spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: false,
            default_scheme: PROC_SCHEME.into(),
            imp_binary: tmp.path().join("missing-imp"),
            state_dir: Some(tmp.path().join("spawn-fail")),
            stop_grace: Duration::from_millis(250),
            ..SpawnConfig::default()
        });
        let fail_handle = fail_spawn.handle();
        let fail_bridge =
            ActorBridge::new(ActorBridgeConfig::new(store.clone(), fail_handle.clone()))
                .with_role_fork(fork_cfg);
        let fail_slot = RoleForkWatcherSlot::default();
        fail_slot.bind(fail_bridge.clone());
        let w_fail = emit("t_fail", false);
        assert!(!fail_bridge.relay_wake_deliver(&w_fail).await.unwrap());
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &fail_slot,
                "agent:lead",
                &build_mid_turn_preview_event(&w_fail, Some("default")),
                &turn_active,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));

        // Mid-turn fallback wake on a `/btw` side-question branch defers to a standalone
        // turn-triggering `store.event` instead of steering into the active parent turn.
        let btw = crate::conversation::reply_in_store(
            &store,
            &Caller::new("human:owner"),
            crate::conversation::ReplyReq {
                body: "Mid-turn fallback aside?".into(),
                side_question: true,
                branch_id: Some("branch-defer-1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let w_sq = emit(&btw.message.id, false);
        let sq_steer = build_mid_turn_preview_event(&w_sq, Some("default"));
        for s in [&fail_slot, &RoleForkWatcherSlot::default()] {
            let ForkSuppress::DeferTurn(turn_ev) = should_suppress_for_fork(
                &spec,
                s,
                "agent:lead",
                &sq_steer,
                &turn_active,
                0,
                &stop,
            )
            .await
            else {
                panic!("expected DeferTurn for mid-turn /btw fallback steer");
            };
            assert_eq!(turn_ev.kind, DEFAULT_STORE_EVENT_KIND);
            assert_eq!(turn_ev.payload["turn"], true);
            assert_eq!(turn_ev.payload["seq"], w_sq.seq);
            assert_eq!(turn_ev.priority, WAKE_PRIORITY_HUMAN);
        }

        std::fs::write(gate.join("release"), "go").unwrap();
        handle.shutdown_all().await;
        fail_handle.shutdown_all().await;
    }

    #[tokio::test]
    async fn turn_zero_tool_call_ignored_and_ack_seq_advances_consumed_wake_seq() {
        let turn_active = Arc::new(AtomicBool::new(true));
        let progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
        let cursors: Arc<CursorMap> = Arc::new(BTreeMap::new());

        // Background housekeeping `tool.call` (`turn == 0`) must not promote phase or set tool.
        handle_presence_lifecycle(
            Vec::new(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new("presence", Event::new("tool.call", json!({ "name": "workspace_gc" })), 0),
        )
        .await
        .unwrap();
        {
            let p = lock_or_recover(&progress);
            assert!(!p.phase_promoted);
            assert_eq!(p.last_tool, None);
        }

        // Interactive `tool.call` (`turn == 1`) promotes and records `read_file`.
        handle_presence_lifecycle(
            Vec::new(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new("presence", Event::new("tool.call", json!({ "name": "read_file" })), 1),
        )
        .await
        .unwrap();
        {
            let mut p = lock_or_recover(&progress);
            assert!(p.phase_promoted);
            assert_eq!(p.last_tool.as_deref(), Some("read_file"));
            // Expire the throttle window and confirm `turn == 0` still cannot overwrite it.
            p.last_tool_at = None;
        }
        handle_presence_lifecycle(
            Vec::new(),
            cursors,
            turn_active,
            Arc::clone(&progress),
            Input::new("presence", Event::new("tool.call", json!({ "name": "workspace_gc" })), 0),
        )
        .await
        .unwrap();
        assert_eq!(lock_or_recover(&progress).last_tool.as_deref(), Some("read_file"));

        // `ack_seq` advances `consumed_wake_seq` only up to the contiguous unacked floor.
        let store = impromptu_store::in_memory_store();
        crate::configure_swarm_store(&store);
        crate::actors::actor_upsert(
            &store,
            &Caller::raw("human:admin"),
            crate::actors::ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let cursor = DeferredWatcherCursor::default();
        cursor.advance(&store, "agent:lead", 20, &[10, 15]).unwrap();
        cursor.ack_seq(&store, "agent:lead", 15).unwrap();
        let after_ooo = actor_get(&store, "lead").unwrap().unwrap();
        assert_eq!(
            after_ooo.meta.get(crate::activity::META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64),
            Some(9),
            "must not jump past older unacked seq 10"
        );
        cursor.ack_seq(&store, "agent:lead", 10).unwrap();
        let after_all = actor_get(&store, "lead").unwrap().unwrap();
        assert_eq!(
            after_all.meta.get(crate::activity::META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64),
            Some(20),
            "must catch up to staged_head once all unacked seqs are acked"
        );
    }
}

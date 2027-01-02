//! Store agent lifecycle wiring, spec registration, and Store-routed Actor tools.

use super::review_reconcile::{InReviewReconcileConfig, InReviewReconciler};
use super::ActorBridge;
use crate::actors::{
    actor_get, actor_handles_for, actor_upsert, actor_upsert_host_spawn, agent_list,
    eval_actor_liveness, set_working_on, strip_agent_prefix, touch_actor_heartbeat, Actor,
    ActorUpsertReq,
};
use crate::edges::{with_swarm_watch_defaults, DEFAULT_STALE_AFTER_SECS};
use crate::process::{depth_from_env, opt_trimmed, parent_from_env};
use crate::review_gate::DEFAULT_REVIEWER_ROLE_TAG;
use crate::spawn::PROC_SCHEME;
use crate::store_config::{
    parse_store_override, parse_stores_value, resolve_shared_store_socket_path, EphemeralStoreDir,
    EphemeralStoreMode, SwarmStoreAttachment as StoreAttachment, SwarmStoreConfig as StoreConfig,
    SwarmWatcherConfig as StoreWatcherConfig, SwarmWatcherHooks as StoreWatcherHooks,
};
use crate::store_host::{
    ctx_swarm_store_host, default_caller_or_agent, resolve_backend_profile,
    swarm_tool_routed_with_access, IntoTurnStoreResolver, RoutedToolMeta, SpawnSwarmWatcherReq,
    SwarmStoreHost, WireAttachmentOpenReq, WiredAttachmentSpec,
};
use crate::tools::register_swarm_domain_tools;
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Func, Input, Output};
use crate::local_io::{load_config_json, resolve_path};
use impromptu_core::pkg::runtime::{append_system_prompt, config_path};
use impromptu_core::agent::model::{push_turn_patch, read_turn_state, write_turn_state};
use impromptu_core::agent::{Message, StatePatch, SystemPrompt};
use impromptu_core::state::{
    build_wake_origin_for_profile, caller_for_store_ctx, canonical_caller_principal, epoch_now_ms,
    format_state_node_id, is_ephemeral_temp_target, is_memory_target, is_noop_target,
    is_remote_origin_target, is_remote_store_target, owned_agent_namespace_owner, read_wake_origin,
    redact_uri_passwords_in_text, socket_backend_matches, stamp_wake_origin,
    trusted_store_is_read_only, turn_store_scope_from_trusted, urgent_targets_principal,
    verify_pinned_store_uid_backend, Caller, StoreAccessKind, StoreAccessMode, StoreBackend,
    StoreBackendExt, StoreBackendKind, StoreEvent, StoreProfile, StoreTarget, StoreWatchFilter,
    TurnStoreResolver, WakeOrigin, WakeOriginContext, WakeProvenance, DEFAULT_STORE_ALIAS,
    DEFAULT_STORE_EVENT_KIND, META_WAKE_ORIGIN_KEY, STEER_EVENT_KIND, STORE_AUTH_TOKEN_ENV,
    STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use impromptu_core::tool::{ContextToolExt, TrustedConfig};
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
    host: Arc<dyn SwarmStoreHost>,
    alias: String,
    store: Arc<dyn StoreBackend>,
    principal: String,
    primary: bool,
    read_only: bool,
    origin_remote: bool,
    profile: StoreProfile,
    store_uid: Option<String>,
    cfg: StoreWatcherConfig,
    shutdown_targets: Vec<String>,
    control_kinds: Vec<String>,
    cursor: Option<Arc<DeferredWatcherCursor>>,
    standing_reviewer_role: Option<String>,
}

impl ForkAwareWatcherSpec {
    fn is_standing_reviewer(&self) -> bool {
        self.standing_reviewer_role.is_some()
    }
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
    pub store: Arc<dyn StoreBackend>,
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
    /// Optional host runtime seam (defaults to any `Arc<dyn SwarmStoreHost>` on `ctx.extensions`).
    pub store_host: Option<Arc<dyn SwarmStoreHost>>,
}

#[derive(Default)]
pub struct StoreWireResult {
    pub watcher_bg: bool,
    pub effective_principal: Option<String>,
    pub resolved_store_path: Option<PathBuf>,
    pub resolved_role: Option<String>,
    pub resolved_model: Option<String>,
    pub store: Option<Arc<dyn StoreBackend>>,
    /// Writable wired attachments (plus a `mode = "ro"` primary retained with `principal: None`
    /// so callers checking `stores.is_empty()` do not fall back to mutating `store`).
    pub stores: Vec<WiredStore>,
    /// Non-primary `mode = "ro"` attachments excluded from [`Self::stores`] so registration,
    /// heartbeat, and child-mirroring loops never mutate read-only mounts.
    pub read_only_stores: Vec<WiredStore>,
    pub store_socket: Option<PathBuf>,
    /// `true` when the primary Store is a zero-setup ephemeral `:memory:` or `:temp:` Store.
    pub ephemeral: bool,
    /// RAII cleanup guards for any `:temp:` / `TempSqlite` auto-temp `store.db` directories.
    pub ephemeral_dirs: Vec<EphemeralStoreDir>,
}

pub const REPLY_BOUNDARY_PROMPT: &str =
    "Reply Boundary: internal thinking, tool calls, and turn deltas remain in Tape/TraceDb; use `store_reply` for explicit user-facing or thread replies (passing `waiting_on=[\"human:<id>\"]` plus a structured `decision` — `question`, `why_blocked`, `options`, `recommendation` — to render a Decision Card whenever asking a human a question, confirmation, or decision, never bare prose questions; or `waiting_on=[]` when non-blocking) and `store_conversation` to read conversation messages.";

/// Built-in autonomy-first and structured Decision Card contract appended to
/// native `lead` / `lead-*` Store-wired agents.
pub const LEAD_AUTONOMY_PROMPT: &str =
    "Lead Autonomy: the human supervises asynchronously — proceed, then present. Execute or dispatch safe, reversible work with sensible defaults instead of asking routine clarifying or confirmation questions, and state your chosen assumption so the human can course-correct. Escalate only for irreversible (one-way door) actions, policy/permission-gated approvals, or high-impact ambiguous product decisions (never bypass one-way-door safety or permission gates). When escalating, always call `store_reply` with `waiting_on=[\"human:<id>\"]` and a structured `decision` (`question`, `why_blocked`, 2-4 crisp `options` marking irreversible choices `door: \"one_way\"`, and `recommended_option_id`/`recommendation` + `recommendation_rationale`) — never ask for a choice or approval in bare prose.";

fn is_lead_role_name(role: Option<&str>) -> bool {
    role.map(|r| r.trim().to_ascii_lowercase())
        .is_some_and(|r| r == "lead" || r.starts_with("lead-"))
}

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

struct PendingLateWake {
    remaining_raw_seqs: BTreeSet<u64>,
    source_seqs: Vec<u64>,
}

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
    /// Extracted `source_seq`s for each `ev.seq` delivered into the active turn so out-of-order
    /// `commit_turn` records both `wake.deliver` `ev.seq` and `DeliveredWake::source_seq`.
    delivered_source_seqs: BTreeMap<u64, Vec<u64>>,
    /// Suppressed late-duplicate `wake.deliver` seqs tied to still-unacked covering raw events
    /// (`wake_seq -> remaining uncommitted covering raw seqs + payload source_seqs`).
    pending_late_wakes: BTreeMap<u64, PendingLateWake>,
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

    fn is_seq_committed_or_completed(&self, seq: u64) -> bool {
        if seq == 0 {
            return true;
        }
        let st = lock_or_recover(&self.state);
        seq <= st.committed || st.trunk_completed.contains(&seq)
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

    fn persist_monotonic(&self, store: &dyn StoreBackend, principal: &str, seq: u64) -> Result<u64, String> {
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
        store: &dyn StoreBackend,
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

    #[cfg(test)]
    fn mark_delivered(&self, seq: u64) -> bool {
        self.mark_delivered_with_sources(seq, Vec::new())
    }

    fn mark_delivered_with_sources(&self, seq: u64, source_seqs: Vec<u64>) -> bool {
        let mut st = lock_or_recover(&self.state);
        if st.unacked.contains(&seq) {
            st.delivered_in_turn.insert(seq);
            if !source_seqs.is_empty() {
                let slot = st.delivered_source_seqs.entry(seq).or_default();
                for s in source_seqs {
                    if s > 0 && !slot.contains(&s) {
                        slot.push(s);
                    }
                }
            }
            true
        } else {
            false
        }
    }

    fn max_delivered_in_turn(&self) -> Option<u64> {
        lock_or_recover(&self.state).delivered_in_turn.iter().copied().max()
    }

    /// Ties a suppressed late-duplicate `wake.deliver` `wake_seq` to its covering raw event seqs.
    ///
    /// Returns `true` when every covering raw event is already in `trunk_completed` while an older
    /// unacked `seq < wake_seq` still holds the cursor, signaling the caller to persist `wake_seq`
    /// immediately via `record_fork_consumed_wake`. While any covering raw event remains in
    /// `unacked`, defers `wake_seq` until `commit_turn` commits every covering raw event (and
    /// never persists on `discard_turn` or crash).
    fn register_late_duplicate_wake(
        &self,
        wake_seq: u64,
        covering_raw_seqs: &[u64],
        source_seqs: Vec<u64>,
    ) -> bool {
        if wake_seq == 0 || covering_raw_seqs.is_empty() {
            return false;
        }
        let mut st = lock_or_recover(&self.state);
        let mut remaining = BTreeSet::new();
        for &raw_seq in covering_raw_seqs {
            if raw_seq == 0 {
                return false;
            }
            if st.trunk_completed.contains(&raw_seq) {
                continue;
            }
            if st.unacked.contains(&raw_seq) {
                remaining.insert(raw_seq);
            } else {
                return false;
            }
        }
        if remaining.is_empty() {
            st.pending_late_wakes.remove(&wake_seq);
            return st.unacked.first().is_some_and(|&oldest| oldest < wake_seq);
        }
        st.pending_late_wakes.insert(
            wake_seq,
            PendingLateWake { remaining_raw_seqs: remaining, source_seqs },
        );
        while st.pending_late_wakes.len() > MAX_COMPLETED_DISPATCH_IDS {
            st.pending_late_wakes.pop_first();
        }
        false
    }

    #[cfg(test)]
    fn pending_late_wake_len(&self) -> usize {
        lock_or_recover(&self.state).pending_late_wakes.len()
    }

    fn discard_turn(&self) -> Vec<u64> {
        let mut st = lock_or_recover(&self.state);
        st.delivered_dispatches.clear();
        let delivered = std::mem::take(&mut st.delivered_in_turn);
        for s in &delivered {
            st.delivered_source_seqs.remove(s);
        }
        st.pending_late_wakes.retain(|_, pending| {
            !pending.remaining_raw_seqs.iter().any(|r| delivered.contains(r))
        });
        delivered.into_iter().collect()
    }

    /// Acknowledges a single `seq` intercepted outside the trunk's turn loop (e.g. routed to a
    /// prefix fork or deduplicated against a direct `parent_sink` push) and advances the persisted
    /// cursor up to the next still-unacked turn event.
    fn ack_seq(&self, store: &dyn StoreBackend, principal: &str, seq: u64) -> Result<(), String> {
        self.ack_seqs(store, principal, &[seq])
    }

    /// Batch variant of [`Self::ack_seq`] that removes all `seqs` under one lock and performs at
    /// most one contiguous cursor + `consumed_wake_seq` write.
    fn ack_seqs(&self, store: &dyn StoreBackend, principal: &str, seqs: &[u64]) -> Result<(), String> {
        self.ack_seqs_capped(store, principal, seqs, None)
    }

    /// Batch variant of [`Self::ack_seq`] that additionally caps contiguous cursor persistence to
    /// at most `max_safe_seq` so acknowledging suppressed companions can never jump past an
    /// unacked held event or undelivered covering `wake.deliver`.
    fn ack_seqs_capped(
        &self,
        store: &dyn StoreBackend,
        principal: &str,
        seqs: &[u64],
        max_safe_seq: Option<u64>,
    ) -> Result<(), String> {
        if seqs.is_empty() {
            return Ok(());
        }
        let target = {
            let mut st = lock_or_recover(&self.state);
            for &seq in seqs {
                st.unacked.remove(&seq);
                st.fork_held.remove(&seq);
                st.delivered_in_turn.remove(&seq);
                st.delivered_source_seqs.remove(&seq);
            }
            st.pending_late_wakes.retain(|_, pending| {
                !pending.remaining_raw_seqs.iter().any(|r| seqs.contains(r))
            });
            let mut safe = match st.unacked.first().copied() {
                Some(oldest) => oldest.saturating_sub(1),
                None => st.staged_head,
            };
            if let Some(cap) = max_safe_seq {
                safe = safe.min(cap);
            }
            (safe > st.committed).then_some(safe)
        };
        if let Some(safe) = target {
            let persisted = self.persist_monotonic(store, principal, safe)?;
            self.observe_persisted(persisted);
            let _ = crate::activity::advance_consumed_wake_seq(store, principal, persisted);
        }
        Ok(())
    }

    fn commit_turn(&self, store: &dyn StoreBackend, principal: &str) -> Result<CommittedTurnSeqs, String> {
        let (target, mut report, missing_source_lookup) = {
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
            let mut completed_late_wakes: Vec<(u64, Vec<u64>)> = Vec::new();
            let mut still_pending_late_wakes = BTreeMap::new();
            for (wake_seq, mut pending) in std::mem::take(&mut st.pending_late_wakes) {
                for &s in &delivered {
                    pending.remaining_raw_seqs.remove(&s);
                }
                if pending.remaining_raw_seqs.is_empty() {
                    completed_late_wakes.push((wake_seq, pending.source_seqs));
                } else if pending.remaining_raw_seqs.iter().all(|r| st.unacked.contains(r)) {
                    still_pending_late_wakes.insert(wake_seq, pending);
                }
            }
            st.pending_late_wakes = still_pending_late_wakes;
            let oldest = st.unacked.first().copied();
            let mut missing_lookup = Vec::new();
            let (safe, max_contiguous_seq, out_of_order) = match oldest {
                Some(old) => {
                    let mut ooo = Vec::new();
                    for &s in &delivered {
                        let cached_sources = st.delivered_source_seqs.remove(&s);
                        if s > old {
                            if !ooo.contains(&s) {
                                ooo.push(s);
                            }
                            match cached_sources {
                                Some(srcs) => {
                                    for src in srcs {
                                        if src > 0 && !ooo.contains(&src) {
                                            ooo.push(src);
                                        }
                                    }
                                }
                                None => missing_lookup.push(s),
                            }
                        }
                    }
                    for (wseq, wsrcs) in completed_late_wakes {
                        if wseq > old {
                            if !ooo.contains(&wseq) {
                                ooo.push(wseq);
                            }
                            for src in wsrcs {
                                if src > 0 && !ooo.contains(&src) {
                                    ooo.push(src);
                                }
                            }
                        }
                    }
                    (old.saturating_sub(1), Some(old.saturating_sub(1)), ooo)
                }
                None => {
                    for &s in &delivered {
                        st.delivered_source_seqs.remove(&s);
                    }
                    (st.staged_head, None, Vec::new())
                }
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
                missing_lookup,
            )
        };
        for seq in missing_source_lookup {
            if let Some(ev) = load_store_event_by_seq_sync(store, seq) {
                for src in crate::activity::extract_payload_source_seqs(&ev.payload) {
                    if src > 0 && !report.out_of_order.contains(&src) {
                        report.out_of_order.push(src);
                    }
                }
            }
        }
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
    let id = format_state_node_id(&owner, WAKE_ATTEMPTS_STATE_KEY).ok()?;
    Some((owner, id))
}

fn mutate_wake_attempts(
    store: &dyn StoreBackend,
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
        impromptu_core::state::CommitOp::DeleteNode { id, actor: owner }
    } else {
        let obj: serde_json::Map<String, Value> =
            map.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        impromptu_core::state::CommitOp::PutNode {
            id: Some(id),
            tags: vec!["state".into()],
            owner,
            body: json!({ "attempts": obj }),
        }
    };
    let _ = store.commit_as(&caller, &[], &[op]);
    Some(map)
}

fn has_wake_attempt(store: &dyn StoreBackend, principal: &str, seq: u64) -> bool {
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

fn record_wake_attempt(store: &dyn StoreBackend, principal: &str, seq: u64) -> u32 {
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

fn clear_wake_attempts(store: &dyn StoreBackend, principal: &str, seqs: &[u64]) {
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

fn refund_wake_attempts(store: &dyn StoreBackend, principal: &str, seqs: &[u64]) {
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

fn extract_delivered_source_seqs(payload: &Value) -> Vec<u64> {
    let mut out = crate::activity::extract_payload_source_seqs(payload);
    if let Some(inner) = payload.get("payload") {
        for s in crate::activity::extract_payload_source_seqs(inner) {
            if s > 0 && !out.contains(&s) {
                out.push(s);
            }
        }
    }
    if let Some(text) = payload.get("text").and_then(Value::as_str) {
        if let Some(parsed) =
            crate::activity::parse_user_input_json(&json!({ "user_input": text }))
        {
            for s in crate::activity::extract_payload_source_seqs(&parsed) {
                if s > 0 && !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    out
}

fn record_delivered_store_event(
    cursors: &CursorMap,
    payload: &Value,
    origin_alias: Option<&str>,
) -> Option<(String, u64)> {
    if payload.get("turn").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    if !payload.get("source").and_then(Value::as_str).is_some_and(|s| s.starts_with("store:")) {
        return None;
    }
    let seq = payload.get("seq").and_then(Value::as_u64)?;
    let alias = match origin_alias {
        Some(raw) => opt_trimmed(Some(raw))?,
        None => payload
            .get("store_alias")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string()),
    };
    if let Some(cursor) = cursors.get(&alias) {
        let source_seqs = extract_delivered_source_seqs(payload);
        if cursor.mark_delivered_with_sources(seq, source_seqs) {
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
    read_only: bool,
}

impl StoreWatcherHooks for AgentWatcherHooks {
    fn cursor_get(&self, store: &dyn StoreBackend, principal: &str) -> Result<Option<u64>, String> {
        if self.read_only {
            let aid = crate::actors::canonical_actor_id(principal)?;
            let table_seq = store
                .try_table_get::<crate::edges::WatcherCursor>(aid.as_str())?
                .map(|r| r.last_seq.max(0) as u64);
            let legacy_seq = crate::actors::actor_cursor_get(store, principal)?;
            return Ok(match (table_seq, legacy_seq) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, b) => b,
            });
        }
        let got = crate::edges::watcher_cursor_get(store, principal)?;
        if let (Some(ref d), Some(seq)) = (&self.deferred, got) {
            d.observe_persisted(seq);
        }
        Ok(got)
    }
    fn cursor_set(&self, store: &dyn StoreBackend, principal: &str, seq: u64) -> Result<(), String> {
        self.cursor_advance(store, principal, seq, &[])
    }
    fn cursor_advance(
        &self,
        store: &dyn StoreBackend,
        principal: &str,
        seq: u64,
        emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        if self.read_only {
            return Ok(());
        }
        match &self.deferred {
            Some(d) => d.advance(store, principal, seq, emitted_turn_seqs),
            None => crate::edges::watcher_cursor_set(store, principal, seq),
        }
    }
    fn on_heartbeat(&self, store: &dyn StoreBackend, principal: &str, min_ms: i64) {
        if !self.read_only {
            touch_heartbeat_throttled(store, principal, min_ms);
        }
    }
}

fn touch_heartbeat_throttled(store: &dyn StoreBackend, principal: &str, min_ms: i64) {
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
    store: &dyn StoreBackend,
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
            .map(|a| redact_uri_passwords_in_text(a))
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
                    &[impromptu_core::state::Precondition::NodeVersion {
                        id: upserted.id.clone(),
                        expected: upserted.version,
                    }],
                    &[impromptu_core::state::CommitOp::RemoveTags {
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
pub fn register_agent_tools<R: IntoTurnStoreResolver + ?Sized>(ctx: &mut Context, tools: &R) {
    let resolver = tools.to_turn_store_resolver();
    if !ctx.extensions.contains::<Arc<dyn TurnStoreResolver>>() {
        ctx.extensions.insert(Arc::clone(&resolver));
    }
    let tools = &resolver;
    swarm_tool_routed_with_access(
        ctx,
        tools,
        RoutedToolMeta {
            name: "agent_upsert",
            description: "agent_upsert",
            plugin_group: "store_client",
            access: StoreAccessKind::Write,
        },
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
                && impromptu_core::state::canonical_caller_principal(&c.principal).is_ok_and(
                    |p| {
                        !impromptu_core::state::is_human_principal(&p)
                            && !impromptu_core::state::is_store_principal(&p)
                    },
                );
            if is_unprivileged_scoped_child {
                crate::actors::actor_upsert_existing(s.as_ref(), &c, req)
            } else {
                actor_upsert(s.as_ref(), &c, req)
            }
        },
    );
    if let Some(f) = ctx.funcs.iter_mut().rfind(|f| f.name == "agent_upsert") {
        if let Some(meta) = f.meta.as_object_mut() {
            meta.insert("door".into(), json!(impromptu_core::tool::DoorClass::OneWay.as_str()));
        }
    }
    swarm_tool_routed_with_access(
        ctx,
        tools,
        RoutedToolMeta {
            name: "agent_list",
            description: "agent_list",
            plugin_group: "store_client",
            access: StoreAccessKind::Read,
        },
        |a: &StoreAgentListArgs| a.store.as_deref(),
        |s, _, a| {
            let now_ms = epoch_now_ms();
            agent_list(s.as_ref(), a.handle.as_deref(), a.idle)?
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
    swarm_tool_routed_with_access(
        ctx,
        tools,
        RoutedToolMeta {
            name: "set_working_on",
            description: "set_working_on",
            plugin_group: "store_client",
            access: StoreAccessKind::Write,
        },
        |a: &SetWorkingOnArgs| a.store.as_deref(),
        |s, c, a| set_working_on(s.as_ref(), &c, a.working_on.as_deref()),
    );
}

fn is_local_sqlite_target(target: &StoreTarget) -> bool {
    matches!(
        target,
        StoreTarget::Sqlite(p)
            if !is_noop_target(&p.to_string_lossy()) && !is_memory_target(&p.to_string_lossy())
    )
}

fn is_local_daemon_sqlite_path(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty() && !is_remote_store_target(t) && !is_memory_target(t) && !is_noop_target(t)
}

fn resolve_sqlite_socket<'a>(
    store_socket: Option<&'a Path>,
    env_socket: Option<&Path>,
    env_sock_backend: Option<&str>,
) -> Option<&'a Path> {
    store_socket.filter(|sock| {
        let is_env_sock = env_socket == Some(*sock);
        !is_env_sock || socket_backend_matches(&StoreBackendKind::Sqlite, env_sock_backend)
    })
}

fn merge_store_profile(
    base: Option<StoreProfile>,
    ov: Option<StoreProfile>,
) -> Option<StoreProfile> {
    match (base, ov) {
        (Some(StoreProfile::Shared), _) | (_, Some(StoreProfile::Shared)) => {
            Some(StoreProfile::Shared)
        }
        (None, some) | (some, None) => some,
        (Some(StoreProfile::Personal), Some(StoreProfile::Personal)) => {
            Some(StoreProfile::Personal)
        }
    }
}

const fn merge_client_only(base: Option<bool>, ov: Option<bool>) -> Option<bool> {
    match (base, ov) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (None, some) | (some, None) => some,
        (Some(false), Some(false)) => Some(false),
    }
}

fn overlay_trusted_store_quota_meta(
    ctx: &mut Context,
    deploy_bindings: &BTreeMap<String, crate::agent_types::DeployStoreBinding>,
    profile_map: &BTreeMap<String, StoreProfile>,
) -> Result<(), String> {
    let Some(mut stores) = ctx
        .trusted()
        .get(super::TRUSTED_STORES_KEY)
        .and_then(Value::as_object)
        .cloned()
    else {
        return Ok(());
    };
    let mut changed = false;
    for (alias, entry) in &mut stores {
        if !entry.is_object() {
            continue;
        }
        let binding = deploy_bindings.get(alias);
        let ns_owner = entry
            .get("principal")
            .and_then(Value::as_str)
            .and_then(|p| canonical_caller_principal(p).ok())
            .and_then(|canon| owned_agent_namespace_owner(&canon));
        let entry_shared = entry
            .get("profile")
            .and_then(Value::as_str)
            .is_some_and(|p| p.trim() == StoreProfile::Shared.as_str());
        let is_shared = entry_shared || profile_map.get(alias).is_some_and(|p| !p.is_personal());
        let controller_principal = match binding.and_then(|b| b.controller_principal.as_deref()) {
            Some(raw) => {
                let cp = crate::agent_types::normalize_controller_principal(raw).ok_or_else(|| {
                    format!(
                        "store attachment '{alias}' controller_principal must be a valid 'human:<id>' principal"
                    )
                })?;
                if let Some(ref owner) = ns_owner {
                    if !cp.eq_ignore_ascii_case(owner) {
                        return Err(format!(
                            "store attachment '{alias}' controller_principal '{cp}' does not match owned-agent namespace owner '{owner}'"
                        ));
                    }
                }
                Some(cp.to_string())
            }
            None if is_shared => ns_owner,
            None => None,
        };
        let meta = super::StoreQuotaMeta {
            quota_scope: binding.and_then(|b| b.quota_scope),
            has_team_key: binding.and_then(|b| b.has_team_key),
            is_team_runner: false,
            controller_principal,
        };
        changed |= meta.apply_to(entry, !is_shared, false);
    }
    if changed {
        ctx.set_trusted(super::TRUSTED_STORES_KEY, Value::Object(stores));
    }
    Ok(())
}

fn resolve_reconciler_batch_profile(
    store: &dyn StoreBackend,
    primary: bool,
    origin_remote: bool,
    raw_target: &str,
    configured: Option<StoreProfile>,
    sticky_shared: bool,
) -> StoreProfile {
    if sticky_shared || !primary {
        return StoreProfile::Shared;
    }
    resolve_backend_profile(store, primary, origin_remote, Some(raw_target), configured)
}

struct AttachmentOpenCtx<'a> {
    host: &'a dyn SwarmStoreHost,
    cfg_path: Option<&'a Path>,
    store_socket: Option<&'a Path>,
    sqlite_socket: Option<&'a Path>,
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
    let canon = impromptu_core::state::canonical_caller_principal(principal)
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

const STANDING_REVIEWER_DISPATCH_SOURCE: &str = "task_dispatch:standing_reviewer";
const STANDING_DISPATCH_LOOKBACK_SEQS: u64 = 64;

fn load_standing_reviewers_from_config(cfg_p: Option<&Path>) -> Result<Vec<String>, String> {
    let Some(cp) = cfg_p.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let root = load_config_json(cp)?;
    let Some(swarm) = root.get("swarm") else {
        return Ok(Vec::new());
    };
    let swarm_obj = swarm
        .as_object()
        .ok_or_else(|| format!("invalid [swarm] in {}: expected table", cp.display()))?;
    if swarm_obj.get("task_dispatch").is_none() {
        return Ok(Vec::new());
    }
    let td = crate::task_dispatch::TaskDispatchConfig::from_config_root(&root, cp)?;
    Ok(if td.enabled { td.standing_reviewers } else { Vec::new() })
}

fn is_listed_standing_reviewer(principal: &str, standing_reviewers: &[String]) -> bool {
    let bare = strip_agent_prefix(principal.trim());
    !bare.is_empty()
        && standing_reviewers
            .iter()
            .any(|raw| strip_agent_prefix(raw.trim()).eq_ignore_ascii_case(bare))
}

fn normalized_standing_reviewer_role(role: Option<&str>) -> String {
    let default_role =
        DEFAULT_REVIEWER_ROLE_TAG.strip_prefix("role:").unwrap_or(DEFAULT_REVIEWER_ROLE_TAG);
    role.map(str::trim)
        .map(|r| {
            r.strip_prefix("role:")
                .or_else(|| r.strip_prefix("type:"))
                .unwrap_or(r)
                .trim()
        })
        .filter(|r| !r.is_empty())
        .unwrap_or(default_role)
        .to_ascii_lowercase()
}

fn is_role_broadcast_target(target: &str, role_name: &str) -> bool {
    let t = target.trim();
    let r = role_name.trim();
    if t.is_empty() || r.is_empty() {
        return false;
    }
    if t.eq_ignore_ascii_case(r) {
        return true;
    }
    for pfx in ["role:", "type:", "agent:"] {
        if t.get(..pfx.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(pfx))
            && t[pfx.len()..].eq_ignore_ascii_case(r)
        {
            return true;
        }
    }
    false
}

/// Restricts a pooled standing reviewer's `StoreWatcher` targets to its own canonical principal
/// (plus any explicit non-role targets), stripping broad `reviewer` / `role:reviewer` /
/// `type:reviewer` / `agent:reviewer` (and own-role equivalents if distinct) fan-out.
pub(crate) fn scope_standing_reviewer_watcher_targets(
    principal: &str,
    role: Option<&str>,
    targets: &[String],
) -> Vec<String> {
    let bare = strip_agent_prefix(principal.trim());
    let canon = impromptu_core::state::canonical_caller_principal(principal)
        .unwrap_or_else(|_| format!("agent:{bare}"));
    let default_role =
        DEFAULT_REVIEWER_ROLE_TAG.strip_prefix("role:").unwrap_or(DEFAULT_REVIEWER_ROLE_TAG);
    let own_role = normalized_standing_reviewer_role(role);
    let mut out = vec![canon.clone()];
    for raw in targets {
        let t = raw.trim();
        if t.is_empty()
            || t.eq_ignore_ascii_case(bare)
            || t.eq_ignore_ascii_case(&canon)
            || is_role_broadcast_target(t, default_role)
            || is_role_broadcast_target(t, &own_role)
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
    attached: WiredAttachmentSpec,
    wired: WiredStore,
    cursor: Option<Arc<DeferredWatcherCursor>>,
    effective_store_uid: Option<String>,
    origin_remote: bool,
    resolved_profile: StoreProfile,
    raw_target: String,
    reconcile_in_review: bool,
    scoped_pm: bool,
}

struct ReconcileTarget {
    wired: WiredStore,
    principal: String,
    raw_target: String,
    configured_profile: Option<StoreProfile>,
    initial_profile: StoreProfile,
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
    let read_only = att.mode.is_read_only();
    let caller = att.caller();
    let (sp, store) = if oc.ephemeral_inproc_memory && att.primary && is_memory_target(&raw) {
        let st = oc.host.open_wired_attachment(&WireAttachmentOpenReq {
            alias: &att.alias,
            target: &StoreTarget::Memory,
            caller: &caller,
            primary: att.primary,
            read_only,
            ephemeral_inproc_memory: true,
            local_sqlite_ro_path: None,
            cfg_path: oc.cfg_path,
            store_socket: oc.store_socket,
            sqlite_socket: oc.sqlite_socket,
        })?;
        (None, st)
    } else if is_ephemeral_temp_target(&raw) {
        if read_only {
            return Err(format!(
                "store attachment '{}' cannot open ephemeral :temp: SQLite in read-only mode (mode = \"ro\")",
                att.alias
            ));
        }
        if att.primary {
            *oc.ephemeral = true;
        }
        let dir = EphemeralStoreDir::allocate()?;
        let db = dir.db_path().to_path_buf();
        oc.ephemeral_dirs.push(dir);
        let tgt = StoreTarget::Sqlite(db.clone());
        let st = oc.host.open_wired_attachment(&WireAttachmentOpenReq {
            alias: &att.alias,
            target: &tgt,
            caller: &caller,
            primary: att.primary,
            read_only: false,
            ephemeral_inproc_memory: false,
            local_sqlite_ro_path: None,
            cfg_path: oc.cfg_path,
            store_socket: oc.store_socket,
            sqlite_socket: oc.sqlite_socket,
        })?;
        (Some(db), st)
    } else {
        let (sp, target) = if is_remote_store_target(&raw) || is_memory_target(&raw) {
            (Some(PathBuf::from(&raw)), StoreTarget::parse(&raw)?)
        } else {
            let p = resolve_path(&raw)
                .ok_or_else(|| format!("store attachment '{}' requires a valid path", att.alias))?;
            (Some(p.clone()), StoreTarget::Sqlite(p))
        };
        let ro_sqlite = match &target {
            StoreTarget::Sqlite(p) if read_only && is_local_sqlite_target(&target) => {
                Some(p.as_path())
            }
            _ => None,
        };
        let st = oc.host.open_wired_attachment(&WireAttachmentOpenReq {
            alias: &att.alias,
            target: &target,
            caller: &caller,
            primary: att.primary,
            read_only,
            ephemeral_inproc_memory: false,
            local_sqlite_ro_path: ro_sqlite,
            cfg_path: oc.cfg_path,
            store_socket: oc.store_socket,
            sqlite_socket: oc.sqlite_socket,
        })?;
        (sp, st)
    };
    let verified_store_uid = match opt_trimmed(att.store_uid.as_deref()) {
        Some(uid) => {
            verify_pinned_store_uid_backend(&att.alias, store.as_ref(), &uid)?;
            Some(uid)
        }
        None => None,
    };
    let att_remote = is_remote_origin_target(&raw);
    let resolved_profile =
        resolve_backend_profile(store.as_ref(), att.primary, att_remote, Some(&raw), att.profile);
    let effective_store_uid = verified_store_uid.or_else(|| {
        (att.primary && !att_remote)
            .then(|| store.sync_meta().ok().map(|m| m.store_uid))
            .flatten()
            .filter(|u| !u.trim().is_empty())
    });
    let mut is_fork_principal = crate::role_fork::is_fork_process_env();
    let mut is_scoped_pm =
        is_scoped_pm_watcher_principal(att_p.as_deref(), att_r.as_deref(), None);
    if let Some(p) = att_p.as_deref() {
        let ex = actor_get(store.as_ref(), p)?;
        if ex.as_ref().is_some_and(crate::role_fork::is_fork_actor) {
            is_fork_principal = true;
        }
        if is_scoped_pm_watcher_principal(Some(p), att_r.as_deref(), ex.as_ref()) {
            is_scoped_pm = true;
        }
        if att.primary {
            let ex_m = ex.as_ref().and_then(|a| {
                opt_trimmed(a.spec["model"].as_str()).or_else(|| opt_trimmed(a.meta["model"].as_str()))
            });
            *oc.res_m = oc.res_m.take().or(ex_m);
        }
    }
    if read_only {
        store.isolate_edge_kind(crate::conversation::EDGE_KIND_FORKED_FROM);
        store.isolate_edge_kind(crate::edges::EDGE_KIND_CLAIMS);
        store.isolate_edge_kind(crate::edges::EDGE_KIND_DERIVED_FROM);
        store.isolate_edge_kind(crate::waiting::EDGE_KIND_AWAITS);
    } else {
        oc.host.configure_wired_swarm_store(&store);
    }
    let mut deferred_cursor = None;
    let mut reconcile_in_review = false;
    // Ephemeral prefix forks handle only their single `-p` wake and must never start a background
    // `StoreWatcher` (even if `[store].watch = true` in shared `config.toml`).
    let watcher = (!is_fork_principal && att.watcher_enabled()).then(|| {
        let mut w = att.to_watcher_config();
        w.filter = with_swarm_watch_defaults(w.filter);
        let deferred =
            (w.turn && !read_only).then(|| Arc::new(DeferredWatcherCursor::default()));
        reconcile_in_review = w.turn
            && att_p.is_some()
            && is_reviewer_watcher(att_r.as_deref(), &att.watch_targets);
        deferred_cursor = deferred.clone();
        w.hooks = Some(Arc::new(AgentWatcherHooks { deferred, read_only }));
        w
    });
    let wbg = watcher.is_some();
    let attached = WiredAttachmentSpec {
        alias: att.alias.clone(),
        backend: Arc::clone(&store),
        default_caller: att.caller(),
        principal: att_p.clone(),
        role: att_r.clone(),
        primary: att.primary,
        mode: att.mode,
        profile: resolved_profile,
        client_only: att.client_only,
        store_uid: effective_store_uid.clone(),
        remote: att_remote,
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
        attached,
        wired,
        cursor: deferred_cursor,
        effective_store_uid,
        origin_remote: att_remote,
        resolved_profile,
        raw_target: raw,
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
        let has_rw_local = atts.iter().any(|a| {
            !a.mode.is_read_only()
                && a.path.as_deref().is_some_and(is_local_daemon_sqlite_path)
        });
        let has_ro_local = atts.iter().any(|a| {
            a.mode.is_read_only()
                && opt_trimmed(a.path.as_deref()).is_some_and(|raw| {
                    StoreTarget::parse(&raw).is_ok_and(|st| is_local_sqlite_target(&st))
                })
        });
        if !has_rw_local && has_ro_local {
            if opts.host_shared_store {
                return Err(
                    "cannot start a shared store daemon: all configured local SQLite stores are read-only (mode = \"ro\")"
                        .into(),
                );
            }
        } else {
            let local_paths: Vec<PathBuf> = atts
                .iter()
                .filter(|a| a.primary && !a.mode.is_read_only())
                .chain(atts.iter().filter(|a| !a.primary && !a.mode.is_read_only()))
                .filter_map(|a| opt_trimmed(a.path.as_deref()).map(PathBuf::from))
                .collect();
            store_socket = ensure_local_store_daemon(
        opts.store_host.as_deref(),
                local_paths.iter().map(PathBuf::as_path),
                cfg_p,
                opts.host_shared_store,
            )?;
        }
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
    let mut deploy_bindings = BTreeMap::new();
    if !atts.is_empty() {
        let pri_att = atts.iter().find(|a| a.primary);
        let deploy_p = trust_p
            .as_deref()
            .or_else(|| pri_att.and_then(|a| impromptu_core::state::opt_trimmed_str(a.principal.as_deref())))
            .or(fallback_p.as_deref())
            .unwrap_or("");
        let deploy_r = pre_role
            .as_deref()
            .or_else(|| pri_att.and_then(|a| impromptu_core::state::opt_trimmed_str(a.role.as_deref())))
            .or(role.as_deref());
        deploy_bindings =
            super::try_load_deploy_store_bindings(cfg_p.as_deref(), deploy_p, deploy_r)?;
        if !deploy_bindings.is_empty() {
            for att in &mut atts {
                if let Some(binding) = deploy_bindings.get(&att.alias) {
                    att.mode = binding.effective_mode(att.mode);
                    if att.mode.is_read_only() && binding.client_only == Some(false) {
                        return Err(format!(
                            "read-only store attachment '{}' cannot set client_only = false",
                            att.alias
                        ));
                    }
                    att.client_only = merge_client_only(att.client_only, binding.client_only);
                    if att.mode.is_read_only() && att.client_only == Some(false) {
                        att.client_only = Some(true);
                    }
                }
            }
        }
    }
    let env_sock = std::env::var(STORE_SOCKET_ENV)
        .ok()
        .and_then(|v| opt_trimmed(Some(&v)))
        .map(PathBuf::from);
    let env_sock_backend = std::env::var(STORE_SOCKET_BACKEND_ENV)
        .ok()
        .and_then(|v| opt_trimmed(Some(&v)));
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
    let mut attached = Vec::with_capacity(atts.len());
    let mut wired = Vec::with_capacity(atts.len());
    let host: Arc<dyn SwarmStoreHost> =
        match opts.store_host.clone().or_else(|| ctx_swarm_store_host(ctx)).or_else(|| {
            #[cfg(test)]
            { Some(crate::test_store_host::test_swarm_store_host()) }
            #[cfg(not(test))]
            { None }
        }) {
            Some(h) => h,
            None => {
                return Err(
                    "permission denied: wire_store_agent_lifecycle requires a host-injected SwarmStoreHost"
                        .to_string(),
                );
            }
        };
    if !ctx.extensions.contains::<Arc<dyn SwarmStoreHost>>() {
        ctx.extensions.insert(Arc::clone(&host));
    }
    let sqlite_socket = resolve_sqlite_socket(
        store_socket.as_deref(),
        env_sock.as_deref(),
        env_sock_backend.as_deref(),
    );
    let mut open_ctx = AttachmentOpenCtx {
        host: host.as_ref(),
        cfg_path: cfg_p.as_deref(),
        store_socket: store_socket.as_deref(),
        sqlite_socket,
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
    let mut mode_map: BTreeMap<String, StoreAccessMode> = BTreeMap::new();
    let mut profile_map: BTreeMap<String, StoreProfile> = BTreeMap::new();
    let mut client_only_map: BTreeMap<String, bool> = BTreeMap::new();
    let mut uid_map: BTreeMap<String, String> = BTreeMap::new();
    let mut remote_map: BTreeMap<String, bool> = BTreeMap::new();
    let mut reconcile_targets: Vec<ReconcileTarget> = Vec::new();
    let mut scoped_pm_flags = Vec::with_capacity(atts.len());
    for att in &mut atts {
        let opened = wire_single_attachment(att, &mut open_ctx)?;
        mode_map.insert(opened.wired.alias.clone(), att.mode);
        profile_map.insert(opened.wired.alias.clone(), opened.resolved_profile);
        if let Some(co) = att.client_only {
            client_only_map.insert(opened.wired.alias.clone(), co);
        }
        remote_map.insert(opened.wired.alias.clone(), opened.origin_remote);
        if let Some(uid) = opened.effective_store_uid {
            uid_map.insert(opened.wired.alias.clone(), uid);
        }
        if let Some(c) = opened.cursor {
            cursor_map.insert(opened.wired.alias.clone(), c);
        }
        if opened.reconcile_in_review {
            if let Some(p) = opened.wired.principal.clone() {
                reconcile_targets.push(ReconcileTarget {
                    wired: opened.wired.clone(),
                    principal: p,
                    raw_target: opened.raw_target,
                    configured_profile: att.profile,
                    initial_profile: opened.resolved_profile,
                });
            }
        }
        scoped_pm_flags.push(opened.scoped_pm);
        attached.push(opened.attached);
        wired.push(opened.wired);
    }

    if let Some(s) = opts.register_spec.as_ref() {
        let shared_spec = StoreAgentSpec { model: s.model.clone(), ..StoreAgentSpec::default() };
        for ws in &wired {
            if mode_map.get(&ws.alias).is_some_and(|m| m.is_read_only()) {
                continue;
            }
            if let Some(p) = ws.principal.as_deref() {
                let is_personal = ws.primary
                    && profile_map.get(&ws.alias).is_some_and(|pr| pr.is_personal());
                let eff_spec = if is_personal { s } else { &shared_spec };
                register_agent_spec(ws.store.as_ref(), p, ws.role.as_deref(), eff_spec, res_m.as_deref())?;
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
    let standing_reviewers = if watcher_bg {
        load_standing_reviewers_from_config(cfg_p.as_deref())?
    } else {
        Vec::new()
    };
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
            actor_get(ws.store.as_ref(), p)
                .ok()
                .flatten()
                .and_then(|a| crate::role_fork::resolve_actor_role(&a))
        })
    };
    let primary_read_only =
        pri.is_some_and(|w| mode_map.get(&w.alias).is_some_and(|m| m.is_read_only()));
    let wrap_for_fork = !primary_read_only
        && !crate::role_fork::is_fork_process_env()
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
            let Some(ref p) = att_item.principal else {
                continue;
            };
            let is_standing_rev = is_listed_standing_reviewer(p, &standing_reviewers);
            if !wrap_for_fork
                && !is_standing_rev
                && !att_item.watcher.as_ref().is_some_and(|w| w.turn)
            {
                continue;
            }
            let Some(mut wcfg) = att_item.watcher.take() else {
                continue;
            };
            let shut = if is_standing_rev {
                if (!wcfg.filter.targets.is_empty()
                    && !wcfg.filter.targets.iter().any(|t| t == "*"))
                    || (wcfg.filter.targets.is_empty()
                        && wcfg.filter.kinds.is_empty()
                        && wcfg.filter.mentions.is_empty()
                        && wcfg.filter.tags.is_empty())
                {
                    let mut combined = wcfg.filter.targets.clone();
                    combined.extend(att_cfg.watch_targets.iter().cloned());
                    wcfg.filter.targets = scope_standing_reviewer_watcher_targets(
                        p,
                        att_item.role.as_deref(),
                        &combined,
                    );
                }
                let mut s = scope_standing_reviewer_watcher_targets(
                    p,
                    att_item.role.as_deref(),
                    &wcfg.filter.targets,
                );
                if !s.iter().any(|x| x == p) {
                    s.push(p.clone());
                }
                s
            } else {
                let eff_targets = att_cfg.effective_watch_targets();
                if (!wcfg.filter.targets.is_empty()
                    && !wcfg.filter.targets.iter().any(|t| t == "*"))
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
                let mut s = eff_targets;
                if let Ok(canon) = impromptu_core::state::canonical_caller_principal(p) {
                    if !s.iter().any(|x| x == &canon) {
                        s.push(canon);
                    }
                }
                if let Some(ref r) = att_item.role {
                    let rt = if r.starts_with("role:") { r.clone() } else { format!("role:{r}") };
                    if !s.iter().any(|x| x == &rt) {
                        s.push(rt);
                    }
                }
                for t in &wcfg.filter.targets {
                    if !s.iter().any(|x| x == t) {
                        s.push(t.clone());
                    }
                }
                s
            };
            let control_kinds = wcfg.filter.control_kinds.clone().unwrap_or_else(Vec::new);
            let cursor = cursor_map.get(&att_item.alias).cloned();
            let standing_reviewer_role = is_standing_rev
                .then(|| normalized_standing_reviewer_role(att_item.role.as_deref()));
            let spec = ForkAwareWatcherSpec {
                host: Arc::clone(&host),
                alias: att_item.alias.clone(),
                store: Arc::clone(&att_item.backend),
                principal: p.clone(),
                primary: att_item.primary,
                read_only: mode_map.get(&att_item.alias).is_some_and(|m| m.is_read_only()),
                origin_remote: remote_map.get(&att_item.alias).copied().unwrap_or(false),
                profile: profile_map.get(&att_item.alias).copied().unwrap_or(StoreProfile::Shared),
                store_uid: uid_map.get(&att_item.alias).cloned(),
                cfg: wcfg,
                shutdown_targets: shut,
                control_kinds,
                cursor,
                standing_reviewer_role,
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
        let control_kinds = if att_item.primary {
            wcfg.filter.control_kinds.clone().unwrap_or_default()
        } else {
            Vec::new()
        };
        let cursor = cursor_map.get(&att_item.alias).cloned();
        scoped_pm_watchers.push(ForkAwareWatcherSpec {
            host: Arc::clone(&host),
            alias: att_item.alias.clone(),
            store: Arc::clone(&att_item.backend),
            principal: p.clone(),
            primary: att_item.primary,
            read_only: mode_map.get(&att_item.alias).is_some_and(|m| m.is_read_only()),
            origin_remote: remote_map.get(&att_item.alias).copied().unwrap_or(false),
            profile: profile_map.get(&att_item.alias).copied().unwrap_or(StoreProfile::Shared),
            store_uid: uid_map.get(&att_item.alias).cloned(),
            cfg: wcfg,
            shutdown_targets: shut,
            control_kinds,
            cursor,
            standing_reviewer_role: None,
        });
    }
    let has_unwrapped_primary_watcher = priority_watchers.iter().any(|s| s.cfg.turn)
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
    for a in &mut attached {
        if let Some(&m) = mode_map.get(&a.alias) {
            a.mode = m;
        }
        if let Some(&pr) = profile_map.get(&a.alias) {
            a.profile = pr;
        }
        if let Some(&co) = client_only_map.get(&a.alias) {
            a.client_only = Some(co);
        }
        a.store_uid = uid_map.get(&a.alias).cloned();
        if let Some(&rm) = remote_map.get(&a.alias) {
            a.remote = rm;
        }
    }
    let (store_tools, store_hint) = host.register_wired_context(ctx, attached)?;
    overlay_trusted_store_quota_meta(ctx, &deploy_bindings, &profile_map)?;
    let shared_tools = crate::store_host::SharedTurnStoreResolver(Arc::clone(&store_tools));
    register_agent_tools(ctx, &shared_tools);
    register_swarm_domain_tools(ctx, &shared_tools);
    let mut sp =
        ctx.extensions.get::<SystemPrompt>().map(|s| s.0.clone()).unwrap_or_default();
    let mut sp_changed = false;
    if !sp.contains(&store_hint) {
        append_system_prompt(&mut sp, store_hint);
        sp_changed = true;
    }
    if !sp.contains(REPLY_BOUNDARY_PROMPT) {
        append_system_prompt(&mut sp, REPLY_BOUNDARY_PROMPT);
        sp_changed = true;
    }
    if is_lead_role_name(primary_role.as_deref()) && !sp.contains(LEAD_AUTONOMY_PROMPT) {
        append_system_prompt(&mut sp, LEAD_AUTONOMY_PROMPT);
        sp_changed = true;
    }
    if sp_changed {
        ctx.extensions.insert(SystemPrompt(sp.clone()));
        let mut ts = read_turn_state(ctx);
        ts.system_prompt = sp;
        write_turn_state(ctx, ts);
    }

    let cursors = Arc::new(cursor_map);
    let turn_active = Arc::new(AtomicBool::new(false));
    let life_progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
    if !fork_watchers.is_empty() {
        let slot = prebound_slot.unwrap_or_else(|| {
            let s = RoleForkWatcherSlot::default();
            ctx.extensions.insert(s.clone());
            s
        });
        for spec in fork_watchers {
            let slot_c = slot.clone();
            let ta = Arc::clone(&turn_active);
            let prog = Arc::clone(&life_progress);
            ctx.source(move |sink, stop| {
                run_fork_aware_watcher(
                    spec.clone(),
                    slot_c.clone(),
                    Arc::clone(&ta),
                    Arc::clone(&prog),
                    sink,
                    stop,
                )
            });
        }
    }
    for spec in priority_watchers.into_iter().chain(scoped_pm_watchers) {
        let slot_c = RoleForkWatcherSlot::default();
        let ta = Arc::clone(&turn_active);
        let prog = Arc::clone(&life_progress);
        ctx.source(move |sink, stop| {
            run_fork_aware_watcher(
                spec.clone(),
                slot_c.clone(),
                Arc::clone(&ta),
                Arc::clone(&prog),
                sink,
                stop,
            )
        });
    }
    for rt in reconcile_targets {
        let ReconcileTarget {
            wired: ws,
            principal,
            raw_target: rec_raw_target,
            configured_profile: rec_cfg_profile,
            initial_profile: rec_init_profile,
        } = rt;
        let ta = Arc::clone(&turn_active);
        let cs = Arc::clone(&cursors);
        let rec_alias = ws.alias.clone();
        let rec_primary = ws.primary;
        let rec_remote = remote_map.get(&rec_alias).copied().unwrap_or(false);
        let rec_sticky_shared = !rec_primary
            || rec_init_profile == StoreProfile::Shared
            || rec_cfg_profile == Some(StoreProfile::Shared);
        let rec_store = ws.store.clone();
        let rec_origin = WakeOrigin {
            store_alias: rec_alias.clone(),
            store_uid: uid_map.get(&rec_alias).cloned().unwrap_or_default(),
            seq: 0,
            recipient_principal: impromptu_core::state::canonical_caller_principal(&principal)
                .unwrap_or_else(|_| principal.clone()),
            initiating_principal: impromptu_core::state::STORE_PRINCIPAL.to_string(),
            provenance: WakeProvenance::Request,
            channel: None,
            thread_id: None,
            partition_key: None,
            origin_remote: rec_remote,
            origin_profile: if rec_sticky_shared {
                StoreProfile::Shared
            } else {
                rec_init_profile
            }
            .as_str()
            .into(),
            urgent: false,
            primary: rec_primary,
        };
        let is_reviewer_role =
            !(rec_primary && is_listed_standing_reviewer(&principal, &standing_reviewers));
        let reconciler = InReviewReconciler::new(
            ws.store,
            principal,
            is_reviewer_role,
            InReviewReconcileConfig::default(),
        )
        .with_store_alias(rec_alias)
        .with_busy_predicate(move || {
            ta.load(Ordering::Acquire) || cs.values().any(|c| c.has_unacked())
        });
        ctx.source(move |sink, stop| {
            let rec = reconciler.clone();
            let origin = rec_origin.clone();
            let store = rec_store.clone();
            let raw_target = rec_raw_target.clone();
            async move {
                let mut sticky_shared = rec_sticky_shared;
                let raw_q = EventQueue::default();
                let task = tokio::spawn(rec.run(raw_q.clone(), stop.clone()));
                loop {
                    let batch = raw_q.drain_where(|_| true);
                    if !batch.is_empty() {
                        let batch_profile = if sticky_shared {
                            StoreProfile::Shared
                        } else {
                            let st = store.clone();
                            let raw = raw_target.clone();
                            match tokio::task::spawn_blocking(move || {
                                resolve_reconciler_batch_profile(
                                    st.as_ref(),
                                    rec_primary,
                                    rec_remote,
                                    &raw,
                                    rec_cfg_profile,
                                    false,
                                )
                            })
                            .await
                            {
                                Ok(prof) => {
                                    if prof == StoreProfile::Shared {
                                        sticky_shared = true;
                                    }
                                    prof
                                }
                                Err(_) => StoreProfile::Shared,
                            }
                        };
                        let mut batch_origin = origin.clone();
                        batch_origin.origin_profile = batch_profile.as_str().to_string();
                        sink.push_all(batch.into_iter().map(|ev| {
                            stamp_wake_origin(ev, &batch_origin)
                        }));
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
                        biased;
                        _ = stop.cancelled() => break,
                        _ = notified => {}
                    }
                }
                let _ = task.await;
            }
        });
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
                    let active_origin = inp.ctx.as_ref().and_then(|c| {
                        match turn_store_scope_from_trusted(&c.trusted()) {
                            Ok(Some(sc)) if TrustedConfig::is_valid_store_alias(&sc.origin_alias) => {
                                Some(sc.origin_alias)
                            }
                            Ok(Some(_)) | Err(_) => Some(String::new()),
                            Ok(None) => None,
                        }
                    });
                    let tracked = if is_child {
                        None
                    } else if inp
                        .event
                        .meta
                        .get(META_WAKE_ORIGIN_KEY)
                        .is_some()
                    {
                        read_wake_origin(&inp.event)
                            .filter(|wo| {
                                TrustedConfig::is_valid_store_alias(&wo.store_alias)
                                    && active_origin
                                        .as_deref()
                                        .is_none_or(|ao| !ao.is_empty() && ao == wo.store_alias)
                            })
                            .and_then(|wo| {
                                record_delivered_store_event(
                                    &cursor_track,
                                    &inp.event.payload,
                                    Some(&wo.store_alias),
                                )
                            })
                    } else if let Some(ref ao) = active_origin {
                        record_delivered_store_event(&cursor_track, &inp.event.payload, Some(ao))
                    } else if cursor_stores.len() > 1 {
                        let pri_alias = cursor_stores
                            .iter()
                            .find(|w| w.primary)
                            .map_or("", |w| w.alias.as_str());
                        let claimed = inp
                            .event
                            .payload
                            .get("store_alias")
                            .and_then(Value::as_str)
                            .and_then(|s| opt_trimmed(Some(s)));
                        if claimed.as_deref().is_none_or(|a| a == pri_alias) {
                            record_delivered_store_event(
                                &cursor_track,
                                &inp.event.payload,
                                Some(pri_alias),
                            )
                        } else {
                            None
                        }
                    } else {
                        record_delivered_store_event(&cursor_track, &inp.event.payload, None)
                    };
                    let has_text = inp
                        .event
                        .payload
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    let stopping = inp.ctx().is_some_and(|c| {
                        c.cancel.is_cancelled() || c.shutting_down || read_turn_state(c).shutting_down
                    });
                    let retry_payload = inp.event.payload.clone();
                    let check_attempt =
                        (inp.event.kind == DEFAULT_STORE_EVENT_KIND && has_text && !stopping)
                        .then_some(tracked)
                        .flatten()
                        .and_then(|(alias, seq)| {
                            let ws = cursor_stores.iter().find(|w| w.alias == alias)?;
                            let p = ws.principal.clone()?;
                            Some((ws.store.clone(), p, seq, retry_payload))
                        });
                    async move {
                        if let Some((st, p, seq, ev_pl)) = check_attempt {
                            let attempt = tokio::task::spawn_blocking(move || {
                                let n = record_wake_attempt(st.as_ref(), &p, seq);
                                if n > MAX_WAKE_CRASH_ATTEMPTS {
                                    let wake_pl = load_store_event_by_seq_sync(st.as_ref(), seq)
                                        .map(|ev| ev.payload)
                                        .unwrap_or_else(|| {
                                            ev_pl.get("payload").cloned().unwrap_or(ev_pl)
                                        });
                                    let _ = crate::activity::record_fork_consumed_wake(
                                        st.as_ref(),
                                        &p,
                                        seq,
                                        &wake_pl,
                                    );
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

    let life_stores: Vec<WiredStore> = wired
        .iter()
        .filter(|ws| !mode_map.get(&ws.alias).is_some_and(|m| m.is_read_only()))
        .cloned()
        .collect();
    let life_cursors = Arc::clone(&cursors);
    let life_turn_active = Arc::clone(&turn_active);
    ctx.on(
        "agent-store-lifecycle",
        [
            "turn.start",
            "step.start",
            "tool.call",
            "tool.done",
            "turn.error",
            "turn.done",
            "app.shutdown",
        ],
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
            let pause_stores: Vec<Arc<dyn StoreBackend>> = wired.iter().map(|ws| ws.store.clone()).collect();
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
                && !primary_read_only
                && !ctx.trusted().contains_key("spawn_id")
                && !crate::role_fork::is_fork_process_env()
                && ctx.extensions.get::<super::pre_promote::PrePromoteHandle>().is_none()
            {
                let pp_cfg = super::pre_promote::PrePromoteConfig::from_env(
                    primary.store.clone(),
                    p,
                    primary_role.as_deref(),
                );
                let primary_shared =
                    !profile_map.get(&primary.alias).is_some_and(|pr| pr.is_personal());
                let _ = super::pre_promote::install_pre_promote_handler_for_store(
                    ctx,
                    pp_cfg,
                    &primary.alias,
                    primary_shared,
                );
            }
        }
    }

    let resolved_store_path = pri.and_then(|w| w.path.clone());
    let primary_store = pri.map(|w| w.store.clone());
    let mut out_stores = Vec::with_capacity(wired.len());
    let mut read_only_stores = Vec::new();
    for mut ws in wired {
        if mode_map.get(&ws.alias).is_some_and(|m| m.is_read_only()) {
            if ws.primary {
                ws.principal = None;
                out_stores.push(ws);
            } else {
                read_only_stores.push(ws);
            }
        } else {
            out_stores.push(ws);
        }
    }

    Ok(StoreWireResult {
        watcher_bg,
        effective_principal: primary_principal,
        resolved_store_path,
        resolved_role: primary_role,
        resolved_model: res_m,
        store: primary_store,
        stores: out_stores,
        read_only_stores,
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
    store: Arc<dyn StoreBackend>,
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
                    Some(ref principal) => match actor_get(store.as_ref(), principal) {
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
    host: Option<&dyn SwarmStoreHost>,
    paths: impl IntoIterator<Item = &'a Path>,
    cfg_path: Option<&Path>,
    required: bool,
) -> Result<Option<PathBuf>, String> {
    let sqlite_path = paths.into_iter().find_map(|p| {
        let raw = p.to_string_lossy();
        let t = raw.trim();
        if !is_local_daemon_sqlite_path(t) {
            None
        } else {
            Some(resolve_path(t).unwrap_or_else(|| p.to_path_buf()))
        }
    });
    let Some(db_path) = sqlite_path else {
        if required {
            return Err(
                "--state-listen requires a SQLite store path (pass --state <PATH> or configure [store].path / [[stores]])"
                    .into(),
            );
        }
        return Ok(None);
    };
    let _ = resolve_shared_store_socket_path(&db_path);
    let Some(h) = host else {
        return if required { Err("permission denied: --store-listen requires a host-injected SwarmStoreHost".into()) } else { Ok(None) };
    };
    match h.ensure_shared_store_daemon(cfg_path, &db_path) {
        Ok(sock) => Ok(Some(sock)),
        Err(e) if required => Err(e),
        Err(_) => Ok(None),
    }
}

fn load_role_store_config(cfg_p: Option<&Path>, role: Option<&str>) -> Result<StoreConfig, String> {
    let mut cfg = StoreConfig::load_from_path(cfg_p)?;
    let (Some(p), Some(r)) = (cfg_p, opt_trimmed(role)) else {
        return Ok(cfg);
    };
    let root = load_config_json(p)?;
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
        cfg.profile = merge_store_profile(cfg.profile, ov.profile);
        cfg.client_only = merge_client_only(cfg.client_only, ov.client_only);
        for att in ov.attachments {
            upsert_attachment(&mut cfg.attachments, att);
        }
    }
    if let Some(raw_stores) = rc.get("stores").filter(|v| !v.is_null()) {
        if let Some(arr) =
            raw_stores.as_array().filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
        {
            let wanted: Vec<&str> =
                arr.iter().filter_map(|v| impromptu_core::state::opt_trimmed_str(v.as_str())).collect();
            let base = cfg.effective_attachments()?;
            let mut filtered = Vec::with_capacity(wanted.len());
            for alias in wanted {
                let mut found = base.iter().find(|a| a.alias == alias).cloned().ok_or_else(|| {
                    format!("unknown store alias '{alias}' in [{label}].stores")
                })?;
                if !found.primary {
                    found.profile = Some(StoreProfile::Shared);
                }
                filtered.push(found);
            }
            cfg.path = None;
            if cfg.client_only == Some(false) {
                cfg.client_only = None;
            }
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
        let tightened_to_ro = !dst.mode.is_read_only() && ov.mode.is_read_only();
        if ov.mode.is_read_only() {
            dst.mode = ov.mode;
        }
        dst.profile = merge_store_profile(dst.profile, ov.profile);
        dst.client_only = merge_client_only(dst.client_only, ov.client_only);
        if tightened_to_ro && ov.client_only.is_none() && dst.client_only == Some(false) {
            dst.client_only = Some(true);
        }
        if ov.store_uid.is_some() {
            dst.store_uid = ov.store_uid;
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
    active_store_alias: Option<String>,
    active_partition_key: Option<String>,
    turn_epoch: u64,
    pending_steers: BTreeMap<String, Vec<String>>,
    active_steered_seqs: BTreeMap<String, BTreeMap<String, Vec<u64>>>,
}

impl PresenceTurnProgress {
    fn reset_phase(&mut self) {
        self.thinking_promoted = false;
        self.phase_promoted = false;
        self.last_tool = None;
        self.last_tool_at = None;
    }

    fn current_turn_epoch(&self) -> u64 {
        self.turn_epoch
    }

    fn start_turn(&mut self, store_alias: Option<String>, partition_key: Option<String>) {
        self.reset_phase();
        self.turn_epoch = self.turn_epoch.wrapping_add(1);
        self.pending_steers.clear();
        self.active_steered_seqs.clear();
        self.active_store_alias = store_alias;
        self.active_partition_key = partition_key;
    }

    fn invalidate_turn_steers(&mut self) {
        self.turn_epoch = self.turn_epoch.wrapping_add(1);
        self.pending_steers.clear();
        self.active_steered_seqs.clear();
    }

    fn buffer_steered_wakes(
        &mut self,
        epoch: u64,
        alias: &str,
        entries: Vec<(String, Vec<u64>)>,
    ) {
        if self.turn_epoch != epoch || self.active_partition_key.is_some() {
            return;
        }
        if let Some(ref active) = self.active_store_alias {
            if !crate::activity::store_matches_turn_origin(alias, false, Some(active)) {
                return;
            }
        }
        let pending = self.pending_steers.entry(alias.to_string()).or_default();
        let seq_map = self.active_steered_seqs.entry(alias.to_string()).or_default();
        for (node_id, seqs) in entries {
            if !pending.contains(&node_id) {
                pending.push(node_id.clone());
            }
            let slot = seq_map.entry(node_id).or_default();
            for s in seqs {
                if s > 0 && !slot.contains(&s) {
                    slot.push(s);
                }
            }
        }
    }

    fn take_pending_steers(&mut self) -> BTreeMap<String, Vec<String>> {
        std::mem::take(&mut self.pending_steers)
    }

    fn steered_seqs_for_store(&self, alias: &str) -> Vec<(String, Vec<u64>)> {
        self.active_steered_seqs
            .get(alias)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default()
    }

    fn clear_active_partition(&mut self) {
        self.active_store_alias = None;
        self.active_partition_key = None;
    }

    fn matches_store(&self, alias: &str, primary: bool) -> bool {
        if self.active_partition_key.is_some() {
            return false;
        }
        crate::activity::store_matches_turn_origin(
            alias,
            primary,
            self.active_store_alias.as_deref(),
        )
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

struct StoreReplyDoneInfo {
    replied_ref: String,
    reply_seq: Option<u64>,
    store_alias: Option<String>,
}

fn extract_successful_store_reply_done(payload: &Value) -> Option<StoreReplyDoneInfo> {
    if payload.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let name = payload
        .pointer("/call/name")
        .and_then(Value::as_str)
        .or_else(|| payload.get("name").and_then(Value::as_str))?;
    if name.trim() != "store_reply" {
        return None;
    }
    let args = payload.pointer("/call/args");
    let store_alias = args
        .and_then(|a| a.get("store"))
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))
        .map(|s| s.strip_prefix("store:").unwrap_or(&s).to_string());
    let parsed_out: Option<Value> = payload
        .pointer("/result/output/Ok")
        .and_then(Value::as_str)
        .or_else(|| payload.pointer("/result/output").and_then(Value::as_str))
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let reply_seq = parsed_out
        .as_ref()
        .and_then(|v| v.pointer("/event/seq").and_then(Value::as_u64))
        .or_else(|| payload.get("reply_seq").and_then(Value::as_u64))
        .filter(|&s| s > 0);
    let pick_ref = |v: Option<&Value>, ptr: &str| {
        v.and_then(|obj| obj.pointer(ptr))
            .and_then(Value::as_str)
            .and_then(crate::activity::normalize_node_ref)
    };
    let replied_ref = pick_ref(parsed_out.as_ref(), "/message/body/thread_id")
        .or_else(|| pick_ref(parsed_out.as_ref(), "/message/body/node_id"))
        .or_else(|| pick_ref(parsed_out.as_ref(), "/event/payload/thread_id"))
        .or_else(|| pick_ref(parsed_out.as_ref(), "/event/payload/node_id"))
        .or_else(|| pick_ref(args, "/thread_id"))
        .or_else(|| pick_ref(args, "/node_id"))?;
    Some(StoreReplyDoneInfo { replied_ref, reply_seq, store_alias })
}

fn resolve_presence_turn_origin(
    trusted: Option<&BTreeMap<String, Value>>,
) -> (Option<String>, Option<String>) {
    let Some(t) = trusted else {
        return (None, None);
    };
    let scope = match turn_store_scope_from_trusted(t) {
        Ok(s) => s,
        Err(_) => return (Some(String::new()), None),
    };
    match scope {
        Some(sc) => match TrustedConfig::parse_turn_store_partition(t.get("turn_store"), t.get("stores")) {
            Ok(Some((alias, _, _))) => (
                Some(alias),
                sc.partition_key.as_deref().and_then(|s| opt_trimmed(Some(s))),
            ),
            _ => (Some(String::new()), None),
        },
        None => {
            if super::trusted_primary_store(t).is_err() {
                (Some(String::new()), None)
            } else {
                (None, None)
            }
        }
    }
}

fn sanitize_wake_cue_field(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '[' | ']' | '|'))
        .take(128)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { fallback.to_string() } else { trimmed.to_string() }
}

/// Formats the defense-in-depth shared-turn wake-header cue (`specs/multi-user.md`), returning
/// `None` for `personal` and unscoped/malformed turns so single-store `personal` stays unchanged.
fn shared_turn_wake_header_cue(
    trusted: Option<&BTreeMap<String, Value>>,
    stores: &[WiredStore],
) -> Option<String> {
    let t = trusted?;
    let scope = turn_store_scope_from_trusted(t).ok().flatten()?;
    let (alias, tier, _) = TrustedConfig::parse_turn_store_partition(t.get("turn_store"), t.get("stores")).ok().flatten()?;
    let is_shared = tier == TrustedConfig::TRUST_TIER_SHARED
        || impromptu_core::tool::classify_turn_store_trust(t).is_shared();
    if !is_shared {
        return None;
    }
    let def_raw = stores
        .iter()
        .find(|w| w.alias == alias)
        .and_then(|w| w.principal.clone())
        .unwrap_or_else(|| "agent:unknown".to_string());
    let caller = caller_for_store_ctx(t, Some(&alias), None, &Caller::new(def_raw));
    let as_canon = impromptu_core::state::canonical_caller_principal(&caller.principal)
        .unwrap_or(caller.principal);
    let as_p = sanitize_wake_cue_field(&as_canon, "agent:unknown");
    let from = sanitize_wake_cue_field(&scope.initiating_principal, "unknown");
    let prov = match scope.provenance.trim() {
        "request" | "directive" | "" => "request",
        _ => "untrusted_data",
    };
    Some(format!("[store: {alias} | as: {as_p} | from: {from}] ({prov})"))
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
    let trusted = inp.ctx().map(|c| c.trusted().clone());
    let (turn_origin, turn_part) = resolve_presence_turn_origin(trusted.as_deref());
    let wake_cue = (kind == "turn.start")
        .then(|| shared_turn_wake_header_cue(trusted.as_deref(), &stores))
        .flatten();
    let mut tool_name: Option<String> = None;
    let mut promote_thinking = false;
    let mut step_steers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut step_epoch: u64 = 0;
    let mut reply_done: Option<StoreReplyDoneInfo> = None;
    if kind == "step.start" {
        if !turn_active.load(Ordering::Acquire) {
            return Ok(Output::default());
        }
        let mut g = lock_or_recover(&progress);
        promote_thinking = g.should_record_thinking();
        step_steers = g.take_pending_steers();
        step_epoch = g.current_turn_epoch();
        if !promote_thinking && step_steers.is_empty() {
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
    } else if kind == "tool.done" {
        if inp.seq == 0 || !turn_active.load(Ordering::Acquire) {
            return Ok(Output::default());
        }
        reply_done = extract_successful_store_reply_done(&payload);
        if reply_done.is_none() {
            return Ok(Output::default());
        }
    } else if kind == "turn.start" {
        lock_or_recover(&progress).start_turn(turn_origin.clone(), turn_part);
        turn_active.store(true, Ordering::Release);
    } else if kind == "turn.done" || kind == "turn.error" || kind == "app.shutdown" {
        lock_or_recover(&progress).invalidate_turn_steers();
    }
    let done_status = (kind == "turn.done")
        .then(|| payload.get("status").and_then(Value::as_str))
        .flatten();
    let force_stop = done_status == Some("preempted")
        && payload["force_stop"].as_bool() == Some(true);
    let aborted_done = matches!(done_status, Some("aborted" | "cancelled" | "preempted"));
    let errored_done = matches!(done_status, Some("error" | "failed"));
    let stopping = inp.ctx().is_some_and(|c| {
        c.cancel.is_cancelled() || c.shutting_down || read_turn_state(c).shutting_down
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
    let is_shutdown = kind == "app.shutdown";
    let mut eff_origin = turn_origin.or_else(|| {
        (kind != "turn.start" && !is_shutdown)
            .then(|| lock_or_recover(&progress).active_store_alias.clone())
            .flatten()
    });
    if kind == "turn.done" && done_status == Some("denied") {
        if eff_origin.is_none() && payload.get("store_alias").and_then(Value::as_str) == Some("") {
            eff_origin = Some(String::new());
        }
        if let Some(denied_pl) = payload.get("payload") {
            let denied_origin = if let Some(ref orig) = eff_origin {
                Some(orig.as_str())
            } else if stores.len() > 1 {
                let pri_alias = stores.iter().find(|w| w.primary).map_or("", |w| w.alias.as_str());
                let claimed = payload
                    .get("store_alias")
                    .or_else(|| denied_pl.get("store_alias"))
                    .and_then(Value::as_str)
                    .and_then(|s| opt_trimmed(Some(s)));
                if claimed.as_deref().is_none_or(|a| a == pri_alias) {
                    Some(pri_alias)
                } else {
                    Some("")
                }
            } else {
                payload.get("store_alias").and_then(Value::as_str)
            };
            record_delivered_store_event(&cursors, denied_pl, denied_origin);
        }
    }
    let clr = is_shutdown || force_stop;
    let clear_turn_active = kind == "turn.done" || is_shutdown;
    let reset_promoted = clear_turn_active || kind == "turn.error";
    let prog_blocking = Arc::clone(&progress);
    let ta_blocking = Arc::clone(&turn_active);
    let _ = tokio::task::spawn_blocking(move || {
        for ws in stores {
            if trusted.as_deref().is_some_and(|t| {
                trusted_store_is_read_only(t, &ws.alias).unwrap_or(true)
            }) {
                continue;
            }
            if !is_shutdown
                && !crate::activity::store_matches_turn_origin(
                    &ws.alias,
                    ws.primary,
                    eff_origin.as_deref(),
                )
            {
                continue;
            }
            if let Some(ref rd) = reply_done {
                if let Some(ref target_alias) = rd.store_alias {
                    if target_alias != &ws.alias {
                        continue;
                    }
                }
            }
            let delivered_max = cursors.get(&ws.alias).and_then(|c| c.max_delivered_in_turn());
            let def = Caller::new(
                ws.principal
                    .unwrap_or_else(|| default_caller_or_agent(ws.store.as_ref(), None).principal),
            );
            let p = trusted.as_ref().map_or_else(
                || def.principal.clone(),
                |t| caller_for_store_ctx(t, Some(&ws.alias), None, &def).principal,
            );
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
                        refund_wake_attempts(ws.store.as_ref(), &p, &discarded);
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
                        match cursor.commit_turn(ws.store.as_ref(), &p) {
                            Ok(report) => {
                                clear_wake_attempts(ws.store.as_ref(), &p, &report.delivered);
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
                    if !super::escalation::is_actor_superseded_by_pid(&ws.store, &p) {
                        refund_wake_attempts(ws.store.as_ref(), &p, &discarded);
                    }
                }
            }
            if clr {
                super::escalation::mark_actor_offline_if_owned(&ws.store, &p);
            } else if kind == "turn.start" {
                let _ = crate::activity::record_turn_start(ws.store.as_ref(), &p, &payload, delivered_max);
            } else if kind == "step.start" {
                let still_same_turn = ta_blocking.load(Ordering::Acquire)
                    && lock_or_recover(&prog_blocking).current_turn_epoch() == step_epoch;
                if still_same_turn {
                    let steers = step_steers.get(&ws.alias).map(Vec::as_slice).unwrap_or(&[]);
                    if promote_thinking || !steers.is_empty() {
                        let _ = crate::activity::flush_step_start_activity(
                            ws.store.as_ref(),
                            &p,
                            promote_thinking,
                            steers,
                        );
                    }
                }
            } else if kind == "tool.call" {
                let _ = crate::activity::record_turn_tool_call(ws.store.as_ref(), &p, tool_name.as_deref());
            } else if kind == "tool.done" {
                if let Some(ref rd) = reply_done {
                    let extra_by_node =
                        lock_or_recover(&prog_blocking).steered_seqs_for_store(&ws.alias);
                    let _ = crate::activity::clear_steered_active_thread(
                        ws.store.as_ref(),
                        &p,
                        &rd.replied_ref,
                        rd.reply_seq,
                        &extra_by_node,
                    );
                }
            } else if (kind == "turn.done" || kind == "turn.error")
                && (interrupted_turn || keep_unconsumed)
            {
                if !super::escalation::is_actor_superseded_by_pid(&ws.store, &p) {
                    let _ = crate::activity::clear_interrupted_turn(ws.store.as_ref(), &p);
                }
            } else if kind == "turn.done" || kind == "turn.error" {
                let (consumed_hint, max_contig, ooo) = match commit_bounds {
                    Some((max_committed, cap, seqs)) => {
                        (delivered_max.max(max_committed), cap, seqs)
                    }
                    None => (delivered_max, None, Vec::new()),
                };
                let _ = crate::activity::record_turn_end_bounded(
                    ws.store.as_ref(),
                    &p,
                    consumed_hint,
                    max_contig,
                    &ooo,
                );
            } else {
                touch_heartbeat_throttled(ws.store.as_ref(), &p, 0);
            }
        }
    })
    .await;
    if clear_turn_active {
        turn_active.store(false, Ordering::Release);
    }
    if reset_promoted {
        let mut g = lock_or_recover(&progress);
        g.reset_phase();
        if clear_turn_active {
            g.clear_active_partition();
        }
    }
    if let Some(cue) = wake_cue {
        return Ok(push_turn_patch(
            Output::default(),
            StatePatch {
                append_messages: vec![Message::user(cue)],
                ..Default::default()
            },
        ));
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
    if *bound || spec.read_only {
        return;
    }
    let (Some(ref cursor), Some(bridge)) = (&spec.cursor, slot.get()) else {
        return;
    };
    let c = Arc::clone(cursor);
    let st = spec.store.clone();
    let p = spec.principal.clone();
    bridge.role_fork.set_trunk_wake_acker(
        &spec.alias,
        self_canon,
        Arc::new(move |seq| {
            let _ = c.ack_seq(st.as_ref(), &p, seq);
        }),
    );
    *bound = true;
}

struct OrphanForkMonitor {
    store_alias: String,
    store: Arc<dyn StoreBackend>,
    principal: String,
    self_canon: String,
    fork_principal: String,
    wake: StoreEvent,
    is_followup: bool,
    read_only: bool,
    role_fork: crate::role_fork::RoleForkCoordinator,
    stop: CancellationToken,
}

fn spawn_orphan_fork_monitor(mon: OrphanForkMonitor) {
    let OrphanForkMonitor {
        store_alias,
        store,
        principal,
        self_canon,
        fork_principal,
        wake,
        is_followup,
        read_only,
        role_fork,
        stop,
    } = mon;
    if !role_fork.claim_orphan_monitor(&store_alias, &self_canon, wake.seq) {
        return;
    }
    tokio::spawn(async move {
        loop {
            let st = store.clone();
            let fp = fork_principal.clone();
            let wseq = wake.seq;
            let outcome = tokio::task::spawn_blocking(move || {
                crate::role_fork::poll_orphaned_fork(st.as_ref(), &fp, wseq, is_followup, epoch_now_ms())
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
                    let sa = store_alias.clone();
                    let st = store.clone();
                    let p = principal.clone();
                    let sc = self_canon.clone();
                    let rf = role_fork.clone();
                    let pl = wake.payload.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if !read_only
                            && crate::activity::record_fork_consumed_wake(st.as_ref(), &p, wseq, &pl).is_ok()
                        {
                            rf.ack_trunk_wake(&sa, &sc, wseq);
                        }
                        rf.finish_orphan_monitor(&sa, &sc, wseq);
                    })
                    .await;
                    break;
                }
                crate::role_fork::OrphanForkPoll::NeedsReplay => {
                    let sa = store_alias.clone();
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
                    crate::role_fork::stamp_fork_replay_payload(
                        &mut pl,
                        src,
                        &self_canon,
                        &store_alias,
                        wseq,
                    );
                    let _ = tokio::task::spawn_blocking(move || {
                        if !read_only {
                            let res = crate::role_fork::emit_durable_trunk_wake(
                                st.as_ref(),
                                Some(fp.as_str()),
                                &p,
                                &sc,
                                pl,
                            );
                            if res.is_ok() {
                                rf.ack_trunk_wake(&sa, &sc, wseq);
                            }
                        }
                        rf.finish_orphan_monitor(&sa, &sc, wseq);
                    })
                    .await;
                    break;
                }
            }
        }
    });
}

/// Returns `true` for broadcast Store event kinds delivered to `store.event` listeners with
/// `turn: false` without synthesizing `shutdown` or waking idle agents into an LLM turn.
fn is_non_turn_broadcast_kind(kind: &str) -> bool {
    kind.eq_ignore_ascii_case(impromptu_core::agent::models_wire::MODELS_REFRESH_EVENT)
}

fn is_watcher_control_or_non_turn_kind(control_kinds: &[String], kind: &str) -> bool {
    control_kinds.iter().any(|k| k.eq_ignore_ascii_case(kind)) || is_non_turn_broadcast_kind(kind)
}

async fn run_fork_aware_watcher(
    spec: ForkAwareWatcherSpec,
    slot: RoleForkWatcherSlot,
    turn_active: Arc<AtomicBool>,
    progress: Arc<Mutex<PresenceTurnProgress>>,
    sink: EventQueue,
    stop: CancellationToken,
) {
    let boot_store = spec.store.clone();
    let boot_head_seq = tokio::select! {
        biased;
        _ = stop.cancelled() => return,
        res = tokio::task::spawn_blocking(move || boot_store.head_seq().unwrap_or(0)) => {
            res.unwrap_or(0)
        }
    };
    let raw_q = EventQueue::default();
    let filter_for_ctrl = spec.cfg.filter.clone();
    let filter_for_urg = spec.cfg.filter.clone();
    let ta_for_steer = Arc::clone(&turn_active);
    let prog_for_steer = Arc::clone(&progress);
    let alias_for_steer = spec.alias.clone();
    let pri_for_steer = spec.primary;
    let same_store_active = Arc::new(move || {
        ta_for_steer.load(Ordering::Acquire)
            && lock_or_recover(&prog_for_steer).matches_store(&alias_for_steer, pri_for_steer)
    });
    let active_for_watcher = Arc::clone(&same_store_active);
    let active_for_urg = Arc::clone(&same_store_active);
    let pri_for_urg = spec.primary;
    let watcher_task = spec.host.spawn_watcher(SpawnSwarmWatcherReq {
        store: Arc::clone(&spec.store),
        cfg: spec.cfg.clone(),
        alias: spec.alias.clone(),
        primary: spec.primary,
        remote: spec.origin_remote,
        profile: spec.profile,
        store_uid: spec.store_uid.clone(),
        turn_active: Arc::new(move || active_for_watcher()),
        control_predicate: Arc::new(move |ev| {
            filter_for_ctrl.is_control_event(ev) || is_non_turn_broadcast_kind(&ev.kind)
        }),
        urgent_predicate: Arc::new(move |ev, p| {
            if ev.kind == crate::attention_cap::EVENT_WAKE_DELIVER {
                (!pri_for_urg
                    || (ev.seq > boot_head_seq
                        && active_for_urg()
                        && !is_non_preempting_task_lifecycle_wake(ev)))
                    && crate::role_fork::is_urgent_wake_event(ev)
                    && urgent_targets_principal(ev, p)
            } else {
                filter_for_urg.is_urgent_event(ev) && urgent_targets_principal(ev, p)
            }
        }),
        queue: raw_q.clone(),
        stop: stop.clone(),
    });
    let self_canon = impromptu_core::state::canonical_caller_principal(&spec.principal)
        .unwrap_or_else(|_| format!("agent:{}", spec.principal));
    let mut acker_bound = false;
    bind_trunk_wake_acker(&spec, &slot, &self_canon, &mut acker_bound);
    let mut held: Vec<HeldCompanion> = Vec::new();
    let mut delivered_lru = DeliveredRawLru::default();
    loop {
        let mut drained = raw_q.drain_where(|_| true);
        if !drained.is_empty() && !turn_active.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
            drained.extend(raw_q.drain_where(|_| true));
        }
        let now = tokio::time::Instant::now();
        let has_expired = held.iter().any(|h| h.deadline <= now);
        if !drained.is_empty() || has_expired {
            bind_trunk_wake_acker(&spec, &slot, &self_canon, &mut acker_bound);
            let receives_wake = watcher_receives_wake_deliver(&spec, &self_canon);
            let mut out_batch = Vec::with_capacity(drained.len() + usize::from(has_expired));
            let mut pending_acks: Vec<u64> = Vec::new();
            let mut ack_cap: Option<u64> = None;

            // Pre-parse any wrapped `store.event` / `interrupt` payloads already in `drained` with
            // zero I/O.
            let batch_parsed: Vec<StoreEvent> = drained
                .iter()
                .filter(|ev| {
                    ev.kind == DEFAULT_STORE_EVENT_KIND || ev.kind == EVENT_KIND_INTERRUPT
                })
                .filter_map(|ev| parse_watcher_store_event(&ev.payload))
                .filter(|se| se.seq > 0)
                .collect();

            // Load actor metadata at most once per batch when any non-control event needs it.
            let needs_actor = drained.iter().any(|ev| {
                if ev.kind != DEFAULT_STORE_EVENT_KIND && ev.kind != STEER_EVENT_KIND {
                    return false;
                }
                let seq = ev.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
                if seq == 0 {
                    return false;
                }
                let ik = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
                !is_watcher_control_or_non_turn_kind(&spec.control_kinds, ik)
            });
            let batch_actor: Option<Option<Actor>> = if needs_actor {
                let st = spec.store.clone();
                let p = spec.principal.clone();
                Some(
                    tokio::task::spawn_blocking(move || load_actor_meta_only(st.as_ref(), &p))
                        .await
                        .unwrap_or(None),
                )
            } else {
                None
            };

            // Determine whether we need a single shared bounded `events_since` window for this
            // batch (avoiding per-event scans when `drained` already resolves companions).
            let batch_window_min_seq = compute_batch_window_min_seq(&BatchWindowProbe {
                spec: &spec,
                self_canon: &self_canon,
                boot_head_seq,
                receives_wake,
                actor: batch_actor.as_ref().and_then(Option::as_ref),
                drained: &drained,
                batch_parsed: &batch_parsed,
                held: &held,
                now,
            });
            let batch_window: Option<Vec<StoreEvent>> = if let Some(min_seq) = batch_window_min_seq
            {
                let st = spec.store.clone();
                let since = min_seq.saturating_sub(BOOT_COMPANION_LOOKBACK_SEQS);
                Some(
                    tokio::task::spawn_blocking(move || {
                        st.events_since(since, Some(BOOT_COMPANION_WINDOW_EVENTS))
                            .unwrap_or_default()
                    })
                    .await
                    .unwrap_or_default(),
                )
            } else {
                None
            };

            // 1. Resolve held split-batch companions against newly arrived wakes / messages or
            //    deliver them once their grace deadline expires.
            if !held.is_empty() {
                let mut still_held = Vec::with_capacity(held.len());
                for h in std::mem::take(&mut held) {
                    let covered = find_covering_seq_for_held(
                        &spec,
                        &self_canon,
                        &h,
                        receives_wake,
                        &batch_parsed,
                        batch_window.as_deref(),
                    );
                    if let Some(cov_seq) = covered {
                        if h.seq > 0 {
                            pending_acks.push(h.seq);
                        }
                        if cov_seq > 0 {
                            let c = cov_seq.saturating_sub(1);
                            ack_cap = Some(ack_cap.map_or(c, |prev| prev.min(c)));
                        }
                    } else if h.deadline <= now {
                        delivered_lru.record(h.seq, h.subject_node_id, h.companion_seqs);
                        out_batch.push(h.ev);
                    } else {
                        still_held.push(h);
                    }
                }
                held = still_held;
            }

            // 2. Process newly drained events immediately (never stalling urgent/control/unrelated
            //    events behind held companions).
            let check_ctx = ForkCheckCtx {
                spec: &spec,
                slot: &slot,
                self_canon: &self_canon,
                turn_active: &turn_active,
                progress: Some(&progress),
                boot_head_seq,
                stop: &stop,
                batch_actor: batch_actor.as_ref().map(Option::as_ref),
                batch_events: &batch_parsed,
                batch_window: batch_window.as_deref(),
                delivered_lru: Some(&delivered_lru),
                allow_grace_hold: true,
            };
            for mut ev in drained {
                if stop.is_cancelled() {
                    break;
                }
                let seq = ev.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
                match should_suppress_for_fork_ctx(&check_ctx, &ev).await {
                    ForkSuppress::Deliver { priority } => {
                        if priority > ev.priority {
                            ev = ev.with_priority(priority);
                        }
                        if priority >= WAKE_PRIORITY_URGENT {
                            if let Some(mut wo) = read_wake_origin(&ev) {
                                if !wo.urgent {
                                    wo.urgent = true;
                                    ev = stamp_wake_origin(ev, &wo);
                                }
                            }
                        }
                        let shutdown_ev = spec
                            .primary
                            .then(|| {
                                maybe_build_shutdown_event(
                                    &ev,
                                    &spec.alias,
                                    &spec.principal,
                                    &spec.shutdown_targets,
                                    &spec.control_kinds,
                                )
                            })
                            .flatten();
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
                                .is_some_and(|b| {
                                    b.role_fork.is_seq_settled(&spec.alias, &self_canon, seq)
                                })
                            {
                                pending_acks.push(seq);
                            }
                        }
                    }
                    ForkSuppress::HoldForGrace {
                        subject_node_id,
                        is_about_edge,
                        companion_seqs,
                    } => {
                        held.push(HeldCompanion {
                            ev,
                            seq,
                            subject_node_id,
                            is_about_edge,
                            companion_seqs,
                            deadline: tokio::time::Instant::now() + LIVE_COMPANION_GRACE,
                        });
                    }
                    ForkSuppress::AckCompanion { covering_seq } => {
                        if seq > 0 {
                            pending_acks.push(seq);
                        }
                        if covering_seq > 0 {
                            let c = covering_seq.saturating_sub(1);
                            ack_cap = Some(ack_cap.map_or(c, |prev| prev.min(c)));
                        }
                    }
                    ForkSuppress::AckNow => {
                        if seq > 0 {
                            pending_acks.push(seq);
                        }
                    }
                }
            }
            if let Some(min_held_seq) = held.iter().filter(|h| h.seq > 0).map(|h| h.seq).min() {
                let c = min_held_seq.saturating_sub(1);
                ack_cap = Some(ack_cap.map_or(c, |prev| prev.min(c)));
            }
            if !stop.is_cancelled() && !spec.read_only && !pending_acks.is_empty() {
                if let Some(ref cursor) = spec.cursor {
                    let c = Arc::clone(cursor);
                    let st = spec.store.clone();
                    let p = spec.principal.clone();
                    let cap = ack_cap;
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = c.ack_seqs_capped(st.as_ref(), &p, &pending_acks, cap);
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
        let next_deadline = held.iter().map(|h| h.deadline).min();
        let notified = raw_q.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if raw_q.has_pending(|_| true) {
            continue;
        }
        if let Some(dl) = next_deadline {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = notified => {}
                _ = tokio::time::sleep_until(dl) => {}
            }
        } else {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = notified => {}
            }
        }
    }
    let _ = watcher_task.await;
}

const EVENT_KIND_INTERRUPT: &str = "interrupt";
const LIVE_COMPANION_GRACE: std::time::Duration = std::time::Duration::from_millis(120);
const MAX_DELIVERED_RAW_LRU: usize = 256;

struct HeldCompanion {
    ev: Event,
    seq: u64,
    subject_node_id: Option<String>,
    is_about_edge: bool,
    companion_seqs: Vec<u64>,
    deadline: tokio::time::Instant,
}

struct DeliveredRawEntry {
    seq: u64,
    subject_node_id: Option<String>,
    companion_seqs: Vec<u64>,
}

#[derive(Default)]
struct DeliveredRawLru {
    entries: std::collections::VecDeque<DeliveredRawEntry>,
}

impl DeliveredRawLru {
    fn record(&mut self, seq: u64, subject_node_id: Option<String>, companion_seqs: Vec<u64>) {
        if seq == 0 && subject_node_id.is_none() {
            return;
        }
        self.entries.push_back(DeliveredRawEntry { seq, subject_node_id, companion_seqs });
        while self.entries.len() > MAX_DELIVERED_RAW_LRU {
            self.entries.pop_front();
        }
    }

    fn covering_raw_seqs_for_wake(&self, payload: &Value) -> Option<Vec<u64>> {
        if self.entries.is_empty() {
            return None;
        }
        let covering_seq_for_item = |item: &Value| {
            self.entries.iter().rev().find_map(|e| {
                wake_item_covers(item, e.seq, &e.companion_seqs, e.subject_node_id.as_deref())
                    .then_some(e.seq)
            })
        };
        let mut raw_seqs = Vec::new();
        if let Some(items) = payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty())
        {
            for item in items {
                let raw_seq = covering_seq_for_item(item)?;
                if raw_seq > 0 && !raw_seqs.contains(&raw_seq) {
                    raw_seqs.push(raw_seq);
                }
            }
        } else {
            let raw_seq = covering_seq_for_item(payload)?;
            if raw_seq > 0 {
                raw_seqs.push(raw_seq);
            }
        }
        Some(raw_seqs)
    }
}

enum ForkSuppress {
    Deliver { priority: i32 },
    DeferTurn(Box<Event>),
    HoldForFork,
    HoldForGrace {
        subject_node_id: Option<String>,
        is_about_edge: bool,
        companion_seqs: Vec<u64>,
    },
    AckCompanion { covering_seq: u64 },
    AckNow,
}

fn build_deferred_store_turn_event(
    ev: &StoreEvent,
    spec: &ForkAwareWatcherSpec,
    prior_origin: Option<WakeOrigin>,
    priority: i32,
) -> Event {
    let alias = opt_trimmed(Some(&spec.alias));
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
    let out = if priority > out.priority { out.with_priority(priority) } else { out };
    let is_urgent = priority >= WAKE_PRIORITY_URGENT;
    let origin = match prior_origin {
        Some(mut wo) => {
            wo.urgent |= is_urgent;
            if !spec.primary || spec.profile == StoreProfile::Shared {
                wo.origin_profile = StoreProfile::Shared.as_str().to_string();
                if wo.provenance == WakeProvenance::Directive {
                    wo.provenance = WakeProvenance::Request;
                }
            }
            wo
        }
        None => {
            let eff_uid = opt_trimmed(spec.store_uid.as_deref())
                .or_else(|| {
                    (spec.primary && !spec.origin_remote)
                        .then(|| spec.store.sync_meta().ok().map(|m| m.store_uid))
                        .flatten()
                })
                .unwrap_or_default();
            build_wake_origin_for_profile(
                ev,
                WakeOriginContext {
                    store_alias: alias.as_deref(),
                    store_uid: &eff_uid,
                    recipient_principal: &spec.principal,
                    primary: spec.primary,
                    origin_remote: spec.origin_remote,
                    profile: spec.profile,
                },
                is_urgent,
            )
        }
    };
    stamp_wake_origin(out, &origin)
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
    let spec_c = spec.clone();
    let sev_c = sev.clone();
    let prior_origin = read_wake_origin(ev);
    let deferred = tokio::task::spawn_blocking(move || {
        crate::role_fork::side_question_thread_for_payload(spec_c.store.as_ref(), &sev_c.payload)
            .is_some()
            .then(|| build_deferred_store_turn_event(&sev_c, &spec_c, prior_origin, priority))
    })
    .await
    .ok()
    .flatten();
    deferred.map(|turn_ev| ForkSuppress::DeferTurn(Box::new(turn_ev)))
}

fn load_store_event_by_seq_sync(store: &dyn StoreBackend, seq: u64) -> Option<StoreEvent> {
    if seq == 0 {
        return None;
    }
    store
        .events_since(seq.saturating_sub(1), Some(4))
        .ok()
        .and_then(|list| list.into_iter().find(|e| e.seq == seq))
}

async fn load_store_event_by_seq(store: &Arc<dyn StoreBackend>, seq: u64) -> Option<StoreEvent> {
    if seq == 0 {
        return None;
    }
    let st = store.clone();
    tokio::task::spawn_blocking(move || load_store_event_by_seq_sync(st.as_ref(), seq))
        .await
        .ok()
        .flatten()
}

fn load_actor_meta_only(store: &dyn StoreBackend, principal: &str) -> Option<Actor> {
    let t = principal.trim();
    if t.is_empty() {
        return None;
    }
    let aid = crate::actors::canonical_actor_id(t).ok()?;
    let node = store.node_get(&aid).ok().flatten()?;
    if node.deleted || !node.has_tag(crate::actors::TAG_ACTOR) {
        return None;
    }
    Some(Actor::from_node(&node, None))
}

fn actor_seq_is_consumed(actor: &Actor, seq: u64) -> bool {
    if seq == 0 {
        return false;
    }
    let floor = actor
        .meta
        .get(crate::activity::META_CONSUMED_WAKE_SEQ)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    seq <= floor || crate::activity::actor_fork_consumed_contains(actor, seq)
}

fn watcher_filter_accepts_kind(f: &StoreWatchFilter, kind: &str) -> bool {
    let kind_low = kind.trim().to_ascii_lowercase();
    let mut has_non_empty = false;
    for raw in &f.kinds {
        let k = raw.trim();
        if k.is_empty() {
            continue;
        }
        has_non_empty = true;
        if kind_low.starts_with(&k.to_ascii_lowercase()) {
            return true;
        }
    }
    !has_non_empty
}

fn watcher_receives_wake_deliver(spec: &ForkAwareWatcherSpec, self_canon: &str) -> bool {
    let f = &spec.cfg.filter;
    if !f.mentions.is_empty() || !f.tags.is_empty() {
        return false;
    }
    if f.exclude_target_prefixes
        .iter()
        .any(|px| !px.is_empty() && self_canon.starts_with(px.as_str()))
    {
        return false;
    }
    if f.exclude_actor
        .as_deref()
        .is_some_and(|ex| targets_principal_local(impromptu_core::state::STORE_PRINCIPAL, ex))
    {
        return false;
    }
    let kind_ok = watcher_filter_accepts_kind(f, crate::attention_cap::EVENT_WAKE_DELIVER);
    let target_ok = f.targets.is_empty()
        || f.targets.iter().any(|t| {
            let t = t.trim();
            t == "*" || targets_principal_local(t, self_canon)
        });
    kind_ok && target_ok
}

fn watcher_receives_message_event(
    spec: &ForkAwareWatcherSpec,
    self_canon: &str,
    msg_ev: &StoreEvent,
) -> bool {
    let f = &spec.cfg.filter;
    if !f.mentions.is_empty() || !f.tags.is_empty() {
        return false;
    }
    if !watcher_filter_accepts_kind(f, crate::edges::EVENT_KIND_MESSAGE) {
        return false;
    }
    let tgt = msg_ev.target.trim();
    if f.exclude_target_prefixes
        .iter()
        .any(|px| !px.is_empty() && tgt.starts_with(px.as_str()))
    {
        return false;
    }
    if f.exclude_actor
        .as_deref()
        .is_some_and(|ex| targets_principal_local(&msg_ev.actor, ex))
    {
        return false;
    }
    if f.targets.is_empty()
        || targets_principal_local(tgt, self_canon)
        || targets_principal_local(tgt, &spec.cfg.caller.principal)
    {
        return true;
    }
    let mut handles = Vec::new();
    let mut bare = Vec::new();
    for raw in &f.targets {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if t == "*" {
            return true;
        }
        if let Ok(h) = impromptu_core::state::Handle::parse(t) {
            handles.push(h);
            if let Some(v) = t.strip_prefix("agent:").or_else(|| t.strip_prefix("role:")) {
                bare.push(v);
            }
        } else {
            bare.push(t);
            handles.push(impromptu_core::state::Handle::Agent(t.to_string()));
            handles.push(impromptu_core::state::Handle::Role(t.to_string()));
        }
    }
    spec.store.event_matches_handles(msg_ev, &handles)
        || msg_ev
            .payload
            .get("target")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|t| bare.contains(&t))
}

fn is_numeric_run_suffix(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    if seg.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let mut chars = seg.chars();
    matches!(chars.next(), Some('a' | 'r'))
        && chars.clone().next().is_some()
        && chars.all(|c| c.is_ascii_digit())
}

fn infer_task_node_from_principal(store: &dyn StoreBackend, raw_principal: &str) -> Option<impromptu_core::state::Node> {
    let bare = strip_agent_prefix(raw_principal).trim();
    if bare.is_empty() {
        return None;
    }
    let start = if bare.starts_with("task-") {
        0
    } else {
        bare.find("-task-").map(|idx| idx + 1)?
    };
    let mut cand = &bare[start..];
    loop {
        if let Ok(Some(n)) = store.node_get(cand) {
            if n.has_tag("task") {
                return Some(n);
            }
        }
        let (head, tail) = cand.rsplit_once('-')?;
        if !head.starts_with("task-") || !is_numeric_run_suffix(tail) {
            return None;
        }
        cand = head;
    }
}

fn resolve_failure_task_node(
    store: &dyn StoreBackend,
    ev: &StoreEvent,
    failed_principal: &str,
) -> Option<impromptu_core::state::Node> {
    for key in ["task_id", "node_id"] {
        if let Some(id) = ev
            .payload
            .get(key)
            .and_then(Value::as_str)
            .and_then(crate::activity::normalize_node_ref)
        {
            if let Ok(Some(n)) = store.node_get(&id) {
                if n.has_tag("task") {
                    return Some(n);
                }
            }
        }
    }
    if ev.kind == crate::activity::EVENT_WORKER_ERROR && !failed_principal.is_empty() {
        if let Ok(Some(actor)) = actor_get(store, failed_principal) {
            for id in crate::task_shepherd::actor_bound_node_refs(&actor) {
                if let Ok(Some(n)) = store.node_get(&id) {
                    if n.has_tag("task") {
                        return Some(n);
                    }
                }
            }
        }
        if let Some(n) = infer_task_node_from_principal(store, failed_principal) {
            return Some(n);
        }
    }
    None
}

/// Returns `true` on boot replay when a raw `worker.error` or `task_dispatch.circuit_open` event
/// refers to a task that has already moved on (deleted/terminal/`approved`, newer
/// `circuit_reset_at_ms`, or replacement `dispatched_worker`). Fails open on missing tasks,
/// global `external_pause` circuit events, still-parked tasks, and active failures.
fn is_superseded_boot_failure_event(store: &dyn StoreBackend, ev: &StoreEvent) -> bool {
    if ev.seq == 0 || crate::edges::is_urgent_event(ev) {
        return false;
    }
    let failed_principal = ev
        .payload
        .get("principal")
        .and_then(Value::as_str)
        .map(strip_agent_prefix)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| strip_agent_prefix(&ev.actor).trim());
    let Some(task) = resolve_failure_task_node(store, ev, failed_principal) else {
        return false;
    };
    let status = crate::status_of(&task.tags, &task.body);
    if task.deleted
        || super::watchdog::is_terminal_node(&task)
        || status.as_deref() == Some("approved")
    {
        return true;
    }
    let still_circuit_open = task.has_tag(crate::task_dispatch::TAG_CIRCUIT_OPEN)
        || task.body.get("circuit_open").and_then(Value::as_bool) == Some(true);
    let reset_ms = task
        .body
        .get("circuit_reset_at_ms")
        .and_then(Value::as_i64)
        .filter(|&ts| ts > 0);
    if !still_circuit_open && ev.created_at > 0 && reset_ms.is_some_and(|ts| ts > ev.created_at) {
        return true;
    }
    let current_worker = task
        .body
        .get("dispatched_worker")
        .and_then(Value::as_str)
        .map(strip_agent_prefix)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if ev.kind == crate::activity::EVENT_WORKER_ERROR {
        let failed_role = ev.payload.get("role").and_then(Value::as_str).map(str::trim);
        let is_reviewer_failure = failed_role.is_some_and(|r| r.eq_ignore_ascii_case("reviewer"))
            || failed_principal.starts_with("reviewer-")
            || failed_principal.starts_with("rev-");
        if !is_reviewer_failure
            && !failed_principal.is_empty()
            && current_worker.is_some_and(|cw| cw != failed_principal)
        {
            return true;
        }
    } else if ev.kind == crate::task_dispatch::EVENT_TASK_CIRCUIT_OPEN {
        let still_parked = still_circuit_open || task.has_tag(crate::task_dispatch::TAG_PARKED);
        if !still_parked && current_worker.is_some_and(|cw| cw != failed_principal) {
            return true;
        }
    }
    false
}

fn msg_event_node_id(ev: &StoreEvent) -> Option<String> {
    ev.payload
        .get("message_id")
        .or_else(|| ev.payload.get("node_id"))
        .and_then(Value::as_str)
        .and_then(crate::activity::normalize_node_ref)
}

fn wake_item_covers(
    item: &Value,
    ev_seq: u64,
    companion_seqs: &[u64],
    node_id: Option<&str>,
) -> bool {
    let src_seq = item.get("source_seq").and_then(Value::as_u64).unwrap_or(0);
    if src_seq > 0 {
        return src_seq == ev_seq || companion_seqs.contains(&src_seq);
    }
    node_id.is_some_and(|nid| {
        item.get("node_id")
            .and_then(Value::as_str)
            .and_then(crate::activity::normalize_node_ref)
            .as_deref()
            == Some(nid)
    })
}

fn wake_payload_covers(
    payload: &Value,
    ev_seq: u64,
    companion_seqs: &[u64],
    node_id: Option<&str>,
) -> bool {
    if wake_item_covers(payload, ev_seq, companion_seqs, node_id) {
        return true;
    }
    payload
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|it| wake_item_covers(it, ev_seq, companion_seqs, node_id)))
}

fn is_companion_human_message_answered(
    store: &dyn StoreBackend,
    self_canon: &str,
    ev: &StoreEvent,
    node_id: &str,
) -> bool {
    let synth = StoreEvent {
        seq: ev.seq,
        kind: crate::attention_cap::EVENT_WAKE_DELIVER.to_string(),
        actor: ev.actor.clone(),
        target: self_canon.to_string(),
        payload: json!({
            "target": self_canon,
            "node_id": node_id,
            "actor": ev.actor,
            "author": ev.payload.get("author").cloned().unwrap_or(Value::Null),
        }),
        created_at: ev.created_at,
        client_op_id: ev.client_op_id.clone(),
    };
    crate::role_fork::is_already_answered_human_wake(store, self_canon, &synth)
}

const BOOT_COMPANION_LOOKBACK_SEQS: u64 = 32;
const BOOT_COMPANION_WINDOW_EVENTS: usize = 512;

fn companion_candidate_meta(ev: &StoreEvent) -> Option<(Option<String>, bool, bool)> {
    match ev.kind.as_str() {
        "edge.put" => {
            let ek = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
            if !matches!(ek, crate::edges::EDGE_KIND_ABOUT | crate::waiting::EDGE_KIND_AWAITS) {
                return None;
            }
            let src = ev
                .payload
                .get("src")
                .and_then(Value::as_str)
                .and_then(crate::activity::normalize_node_ref)?;
            Some((Some(src), ek == crate::edges::EDGE_KIND_ABOUT, true))
        }
        crate::edges::EVENT_KIND_MESSAGE => {
            let mid = msg_event_node_id(ev)?;
            Some((Some(mid), false, true))
        }
        crate::edges::EVENT_KIND_STEER => Some((
            ev.payload
                .get("note_id")
                .and_then(Value::as_str)
                .and_then(crate::activity::normalize_node_ref),
            false,
            false,
        )),
        _ => None,
    }
}

fn same_commit_events(a: &StoreEvent, b: &StoreEvent) -> bool {
    b.seq.abs_diff(a.seq) <= 16
        && if a.created_at > 0 && b.created_at > 0 {
            b.created_at == a.created_at
        } else {
            b.actor == a.actor
        }
}

fn collect_same_commit_companion_seqs(
    ev: &StoreEvent,
    subject_node_id: Option<&str>,
    events: &[StoreEvent],
) -> Vec<u64> {
    let mut companion_seqs = Vec::new();
    let Some(nid) = subject_node_id else {
        return companion_seqs;
    };
    for cand in events {
        if !same_commit_events(ev, cand) {
            continue;
        }
        let matches_subject = (matches!(cand.kind.as_str(), "node.put" | "node.tags_added")
            && cand.seq <= ev.seq
            && cand.target == nid)
            || (cand.kind == "edge.put"
                && matches!(
                    cand.payload.get("kind").and_then(Value::as_str).unwrap_or(""),
                    crate::edges::EDGE_KIND_ABOUT | crate::waiting::EDGE_KIND_AWAITS
                )
                && cand
                    .payload
                    .get("src")
                    .and_then(Value::as_str)
                    .and_then(crate::activity::normalize_node_ref)
                    .as_deref()
                    == Some(nid))
            || (cand.kind == crate::edges::EVENT_KIND_MESSAGE
                && msg_event_node_id(cand).as_deref() == Some(nid))
            || (cand.kind == crate::waiting::EVENT_WAIT_OPENED
                && cand
                    .payload
                    .get("node_id")
                    .and_then(Value::as_str)
                    .and_then(crate::activity::normalize_node_ref)
                    .as_deref()
                    == Some(nid));
        if matches_subject && cand.seq > 0 && !companion_seqs.contains(&cand.seq) {
            companion_seqs.push(cand.seq);
        }
    }
    companion_seqs
}

struct CompanionCoverInput<'a> {
    spec: &'a ForkAwareWatcherSpec,
    self_canon: &'a str,
    ev: &'a StoreEvent,
    subject_node_id: Option<&'a str>,
    is_about_edge: bool,
    is_boot_replay: bool,
    actor: Option<&'a Actor>,
    receives_wake: bool,
    ev_urgent: bool,
    companion_seqs: &'a [u64],
}

/// Returns `Some(covering_seq)` when `ev` is covered by an already-consumed same-commit source
/// event (`0`), a paired `wake.deliver` targeting `self_canon` (its `seq`, or `0` if already
/// consumed), or — for live `edge.put(about)` — a same-commit `message` received by this watcher.
fn find_covering_seq_in_slice(inp: &CompanionCoverInput<'_>, events: &[StoreEvent]) -> Option<u64> {
    if inp
        .actor
        .is_some_and(|a| inp.companion_seqs.iter().any(|&s| actor_seq_is_consumed(a, s)))
    {
        return Some(0);
    }
    for w in events {
        if w.seq <= inp.ev.seq || w.kind != crate::attention_cap::EVENT_WAKE_DELIVER {
            continue;
        }
        if !targets_principal_local(wake_target(Some(&w.payload), &w.target), inp.self_canon) {
            continue;
        }
        if inp.ev_urgent && !crate::role_fork::is_urgent_wake_event(w) {
            continue;
        }
        if !wake_payload_covers(
            &w.payload,
            inp.ev.seq,
            inp.companion_seqs,
            inp.subject_node_id,
        ) {
            continue;
        }
        let already_consumed = inp.actor.is_some_and(|a| actor_seq_is_consumed(a, w.seq));
        if inp.receives_wake || already_consumed {
            return Some(if already_consumed { 0 } else { w.seq });
        }
    }
    if !inp.is_boot_replay && inp.is_about_edge {
        if let Some(nid) = inp.subject_node_id {
            for cand in events {
                if cand.kind != crate::edges::EVENT_KIND_MESSAGE
                    || cand.seq == 0
                    || cand.seq == inp.ev.seq
                {
                    continue;
                }
                if !same_commit_events(inp.ev, cand) {
                    continue;
                }
                if msg_event_node_id(cand).as_deref() != Some(nid) {
                    continue;
                }
                if inp.ev_urgent && !crate::edges::is_urgent_event(cand) {
                    continue;
                }
                if watcher_receives_message_event(inp.spec, inp.self_canon, cand) {
                    return Some(if cand.seq > inp.ev.seq { cand.seq } else { 0 });
                }
            }
        }
    }
    None
}

fn find_covering_seq_for_held(
    spec: &ForkAwareWatcherSpec,
    self_canon: &str,
    h: &HeldCompanion,
    receives_wake: bool,
    batch_parsed: &[StoreEvent],
    batch_window: Option<&[StoreEvent]>,
) -> Option<u64> {
    let check_slice = |events: &[StoreEvent]| -> Option<u64> {
        if receives_wake {
            for w in events {
                if w.seq > h.seq
                    && w.kind == crate::attention_cap::EVENT_WAKE_DELIVER
                    && targets_principal_local(wake_target(Some(&w.payload), &w.target), self_canon)
                    && wake_payload_covers(
                        &w.payload,
                        h.seq,
                        &h.companion_seqs,
                        h.subject_node_id.as_deref(),
                    )
                {
                    return Some(w.seq);
                }
            }
        }
        if h.is_about_edge {
            if let Some(ref nid) = h.subject_node_id {
                for cand in events {
                    if cand.kind == crate::edges::EVENT_KIND_MESSAGE
                        && cand.seq > 0
                        && cand.seq != h.seq
                        && cand.seq.abs_diff(h.seq) <= 16
                        && msg_event_node_id(cand).as_deref() == Some(nid.as_str())
                        && watcher_receives_message_event(spec, self_canon, cand)
                    {
                        return Some(if cand.seq > h.seq { cand.seq } else { 0 });
                    }
                }
            }
        }
        None
    };
    check_slice(batch_parsed).or_else(|| batch_window.and_then(check_slice))
}

fn parse_watcher_store_event(payload: &Value) -> Option<StoreEvent> {
    if let Some(se) = super::relay::parse_wrapped_store_event(payload) {
        return Some(se);
    }
    let seq = payload.get("seq").and_then(Value::as_u64)?;
    let kind = payload.get("kind").and_then(Value::as_str)?.to_string();
    let actor = payload.get("actor").and_then(Value::as_str).unwrap_or("").to_string();
    let target = payload.get("target").and_then(Value::as_str).unwrap_or("").to_string();
    let inner = payload.get("payload")?.clone();
    Some(StoreEvent {
        seq,
        kind,
        actor,
        target,
        payload: inner,
        created_at: payload.get("created_at").and_then(Value::as_i64).unwrap_or(0),
        client_op_id: payload.get("client_op_id").and_then(Value::as_str).map(str::to_string),
    })
}

fn window_reaches_seq(window: &[StoreEvent], seq: u64) -> bool {
    let has_seq = window.iter().any(|e| e.seq == seq);
    if !has_seq {
        return false;
    }
    window.len() < BOOT_COMPANION_WINDOW_EVENTS
        || window.last().is_some_and(|last| last.seq >= seq.saturating_add(16))
}

struct BatchWindowProbe<'a> {
    spec: &'a ForkAwareWatcherSpec,
    self_canon: &'a str,
    boot_head_seq: u64,
    receives_wake: bool,
    actor: Option<&'a Actor>,
    drained: &'a [Event],
    batch_parsed: &'a [StoreEvent],
    held: &'a [HeldCompanion],
    now: tokio::time::Instant,
}

fn compute_batch_window_min_seq(probe: &BatchWindowProbe<'_>) -> Option<u64> {
    let BatchWindowProbe {
        spec,
        self_canon,
        boot_head_seq,
        receives_wake,
        actor,
        drained,
        batch_parsed,
        held,
        now,
    } = *probe;
    let mut min_seq: Option<u64> = None;
    let mut include = |s: u64| {
        if s > 0 {
            min_seq = Some(min_seq.map_or(s, |prev| prev.min(s)));
        }
    };

    let drained_has_steer_resolver = drained.iter().any(|ev| {
        ev.kind == STEER_EVENT_KIND
            && matches!(
                ev.payload.get("kind").and_then(Value::as_str).unwrap_or(""),
                crate::attention_cap::EVENT_WAKE_DELIVER | crate::edges::EVENT_KIND_MESSAGE
            )
    });
    for h in held {
        if h.deadline <= now
            || (drained_has_steer_resolver
                && find_covering_seq_for_held(spec, self_canon, h, receives_wake, batch_parsed, None)
                    .is_none())
        {
            include(h.seq);
        }
    }

    for ev in drained {
        if ev.kind != DEFAULT_STORE_EVENT_KIND && ev.kind != STEER_EVENT_KIND {
            continue;
        }
        let seq = ev.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
        if seq == 0 || actor.is_some_and(|a| actor_seq_is_consumed(a, seq)) {
            continue;
        }
        let ik = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
        if is_watcher_control_or_non_turn_kind(&spec.control_kinds, ik) {
            continue;
        }
        if ev.kind == STEER_EVENT_KIND {
            if matches!(
                ik,
                "edge.put"
                    | "edge.deleted"
                    | crate::edges::EVENT_KIND_MESSAGE
                    | crate::edges::EVENT_KIND_STEER
                    | crate::attention_cap::EVENT_WAKE_DELIVER
            ) || (spec.is_standing_reviewer() && ik == crate::role_pool::EVENT_ROLE_DISPATCHED)
            {
                include(seq);
            }
            continue;
        }
        if ik == "edge.deleted" {
            include(seq);
            continue;
        }
        if spec.is_standing_reviewer() && ik == crate::role_pool::EVENT_ROLE_DISPATCHED {
            let covered_in_batch = batch_parsed
                .iter()
                .find(|e| e.seq == seq)
                .is_some_and(|se| {
                    standing_dispatch_receipt_task_id(se, self_canon).is_some_and(|tid| {
                        find_standing_dispatch_wake_in_slice(
                            self_canon,
                            &tid,
                            se.seq,
                            batch_parsed,
                        )
                        .is_some()
                    })
                });
            if !covered_in_batch {
                include(seq);
            }
            continue;
        }
        let is_boot_replay = seq <= boot_head_seq;
        if is_boot_replay
            && matches!(
                ik,
                "edge.put" | crate::edges::EVENT_KIND_MESSAGE | crate::edges::EVENT_KIND_STEER
            )
        {
            include(seq);
            continue;
        }
        if !is_boot_replay
            && matches!(
                ik,
                "edge.put" | crate::edges::EVENT_KIND_MESSAGE | crate::edges::EVENT_KIND_STEER
            )
        {
            if let Some(se) = batch_parsed.iter().find(|e| e.seq == seq) {
                if let Some((subj, is_about, _)) = companion_candidate_meta(se) {
                    let comp = collect_same_commit_companion_seqs(se, subj.as_deref(), batch_parsed);
                    let ev_urgent = crate::edges::is_urgent_event(se)
                        || spec.cfg.filter.is_urgent_event(se)
                        || read_wake_origin(ev)
                            .is_some_and(|wo| wo.urgent);
                    let covered_in_batch = find_covering_seq_in_slice(
                        &CompanionCoverInput {
                            spec,
                            self_canon,
                            ev: se,
                            subject_node_id: subj.as_deref(),
                            is_about_edge: is_about,
                            is_boot_replay: false,
                            actor: None,
                            receives_wake,
                            ev_urgent,
                            companion_seqs: &comp,
                        },
                        batch_parsed,
                    )
                    .is_some();
                    if !covered_in_batch {
                        include(seq);
                    }
                } else if ik == "edge.put" {
                    let ek = se.payload.get("kind").and_then(Value::as_str).unwrap_or("");
                    if matches!(
                        ek,
                        crate::edges::EDGE_KIND_ABOUT | crate::edges::EDGE_KIND_REPLIES_TO
                    ) {
                        include(seq);
                    } else if spec.is_standing_reviewer()
                        && ek == crate::edges::EDGE_KIND_REVIEW_BY
                    {
                        let covered_in_batch = standing_review_by_edge_task_id(se, self_canon)
                            .is_some_and(|tid| {
                                find_standing_dispatch_wake_in_slice(
                                    self_canon,
                                    &tid,
                                    se.seq,
                                    batch_parsed,
                                )
                                .is_some()
                            });
                        if !covered_in_batch {
                            include(seq);
                        }
                    }
                }
            } else {
                include(seq);
            }
        }
    }
    min_seq
}

struct CompanionEvalInput<'a> {
    spec: &'a ForkAwareWatcherSpec,
    self_canon: &'a str,
    ev_outer: &'a Event,
    se: &'a StoreEvent,
    actor: Option<&'a Actor>,
    receives_wake: bool,
    is_boot_replay: bool,
    allow_grace_hold: bool,
}

/// Evaluates whether a raw `edge.put` (`about`/`awaits`), `message`, or `steer` event is covered
/// by a paired `wake.deliver`, same-commit `message` (live `edge.put(about)`), consumed source
/// event, or (on boot replay only) already-answered human message, returning either suppression
/// (`AckNow` / `AckCompanion`), split-batch grace hold (`HoldForGrace`), or `Deliver`.
fn evaluate_companion_event_sync(inp: &CompanionEvalInput<'_>, window: &[StoreEvent]) -> ForkSuppress {
    let CompanionEvalInput {
        spec,
        self_canon,
        ev_outer,
        se,
        actor,
        receives_wake,
        is_boot_replay,
        allow_grace_hold,
    } = *inp;
    if se.seq == 0 {
        return ForkSuppress::Deliver { priority: 0 };
    }
    let Some((subject_node_id, is_about_edge, check_answered)) = companion_candidate_meta(se)
    else {
        return ForkSuppress::Deliver { priority: 0 };
    };
    let companion_seqs =
        collect_same_commit_companion_seqs(se, subject_node_id.as_deref(), window);
    let ev_urgent = crate::edges::is_urgent_event(se)
        || spec.cfg.filter.is_urgent_event(se)
        || read_wake_origin(ev_outer).is_some_and(|wo| wo.urgent);
    if let Some(cov_seq) = find_covering_seq_in_slice(
        &CompanionCoverInput {
            spec,
            self_canon,
            ev: se,
            subject_node_id: subject_node_id.as_deref(),
            is_about_edge,
            is_boot_replay,
            actor,
            receives_wake,
            ev_urgent,
            companion_seqs: &companion_seqs,
        },
        window,
    ) {
        return if cov_seq > 0 {
            ForkSuppress::AckCompanion { covering_seq: cov_seq }
        } else {
            ForkSuppress::AckNow
        };
    }
    if is_boot_replay
        && check_answered
        && subject_node_id.as_deref().is_some_and(|nid| {
            is_companion_human_message_answered(spec.store.as_ref(), self_canon, se, nid)
        })
    {
        return ForkSuppress::AckNow;
    }
    if !is_boot_replay && allow_grace_hold && receives_wake && !ev_urgent {
        return ForkSuppress::HoldForGrace { subject_node_id, is_about_edge, companion_seqs };
    }
    ForkSuppress::Deliver { priority: 0 }
}

fn wake_target<'a>(inner_payload: Option<&'a Value>, fallback: &'a str) -> &'a str {
    inner_payload
        .and_then(|p| p.get("target"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback)
        .trim()
}

fn standing_dispatch_wake_task_id(ev: &StoreEvent, self_canon: &str) -> Option<String> {
    if ev.kind != crate::attention_cap::EVENT_WAKE_DELIVER {
        return None;
    }
    if ev.payload.get("source").and_then(Value::as_str).map(str::trim)
        != Some(STANDING_REVIEWER_DISPATCH_SOURCE)
    {
        return None;
    }
    if !targets_principal_local(wake_target(Some(&ev.payload), &ev.target), self_canon) {
        return None;
    }
    ev.payload
        .get("task_id")
        .or_else(|| ev.payload.get("node_id"))
        .and_then(Value::as_str)
        .and_then(crate::activity::normalize_node_ref)
}

fn review_by_edge_event_task_id(
    ev: &StoreEvent,
    expected_kind: &str,
    self_canon: &str,
) -> Option<String> {
    if ev.kind != expected_kind {
        return None;
    }
    if ev.payload.get("kind").and_then(Value::as_str) != Some(crate::edges::EDGE_KIND_REVIEW_BY) {
        return None;
    }
    let src = ev.payload.get("src").and_then(Value::as_str).map(str::trim).unwrap_or("");
    let dst = ev
        .payload
        .get("dst")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ev.target.trim());
    if targets_principal_local(dst, self_canon) {
        crate::activity::normalize_node_ref(src)
    } else if targets_principal_local(src, self_canon) {
        crate::activity::normalize_node_ref(dst)
    } else {
        None
    }
}

fn standing_review_by_edge_task_id(ev: &StoreEvent, self_canon: &str) -> Option<String> {
    if is_human_actor_ref(&ev.actor) {
        return None;
    }
    review_by_edge_event_task_id(ev, "edge.put", self_canon)
}

fn standing_review_by_delete_task_id(ev: &StoreEvent, self_canon: &str) -> Option<String> {
    review_by_edge_event_task_id(ev, "edge.deleted", self_canon)
}

fn standing_node_put_task_id(ev: &StoreEvent) -> Option<String> {
    if ev.kind != "node.put" || is_human_actor_ref(&ev.actor) {
        return None;
    }
    ev.payload
        .get("id")
        .and_then(Value::as_str)
        .and_then(crate::activity::normalize_node_ref)
        .or_else(|| crate::activity::normalize_node_ref(&ev.target))
}

fn has_live_review_by_edge_sync(
    store: &dyn StoreBackend,
    task_id: &str,
    self_canon: &str,
) -> Result<bool, String> {
    let forward = store.edge_list_kind(
        Some(task_id),
        Some(self_canon),
        Some(crate::edges::EDGE_KIND_REVIEW_BY),
    )?;
    if !forward.is_empty() {
        return Ok(true);
    }
    let task_dst = format!("node:{task_id}");
    let reverse = store.edge_list_kind(
        Some(self_canon),
        Some(&task_dst),
        Some(crate::edges::EDGE_KIND_REVIEW_BY),
    )?;
    Ok(!reverse.is_empty())
}

fn is_standing_reviewer_dispatch_receipt(ev: &StoreEvent, self_canon: &str) -> bool {
    if ev.kind != crate::role_pool::EVENT_ROLE_DISPATCHED {
        return false;
    }
    if ev.payload.get("standing").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    if ev.payload.get("binding").and_then(Value::as_str)
        != Some(crate::role_pool::PoolBinding::TaskReview.as_str())
    {
        return false;
    }
    ev.payload
        .get("principal")
        .and_then(Value::as_str)
        .is_some_and(|p| targets_principal_local(p, self_canon))
}

fn standing_dispatch_receipt_task_id(ev: &StoreEvent, self_canon: &str) -> Option<String> {
    if !is_standing_reviewer_dispatch_receipt(ev, self_canon) {
        return None;
    }
    ev.payload
        .get("task_id")
        .or_else(|| ev.payload.get("scope_id"))
        .and_then(Value::as_str)
        .and_then(crate::activity::normalize_node_ref)
        .or_else(|| crate::activity::normalize_node_ref(&ev.target))
}

fn find_standing_dispatch_wake_in_desc<'a>(
    self_canon: &str,
    task_id: &str,
    after_seq: u64,
    max_seq: u64,
    events_desc: impl Iterator<Item = &'a StoreEvent>,
) -> Option<u64> {
    if max_seq <= after_seq {
        return None;
    }
    for cand in events_desc {
        if cand.seq > max_seq {
            continue;
        }
        if cand.seq <= after_seq {
            break;
        }
        if standing_review_by_delete_task_id(cand, self_canon).as_deref() == Some(task_id) {
            return None;
        }
        if standing_dispatch_wake_task_id(cand, self_canon).as_deref() == Some(task_id) {
            return Some(cand.seq);
        }
    }
    None
}

fn find_standing_dispatch_wake_in_slice(
    self_canon: &str,
    task_id: &str,
    before_seq: u64,
    events: &[StoreEvent],
) -> Option<u64> {
    if before_seq <= 1 {
        return None;
    }
    let min_seq = before_seq.saturating_sub(STANDING_DISPATCH_LOOKBACK_SEQS).max(1);
    find_standing_dispatch_wake_in_desc(
        self_canon,
        task_id,
        min_seq - 1,
        before_seq - 1,
        events.iter().rev(),
    )
}

fn find_standing_dispatch_wake_sync(
    store: &dyn StoreBackend,
    self_canon: &str,
    task_id: &str,
    before_seq: u64,
    window: Option<&[StoreEvent]>,
) -> Option<u64> {
    if before_seq <= 1 {
        return None;
    }
    let min_seq = before_seq.saturating_sub(STANDING_DISPATCH_LOOKBACK_SEQS).max(1);
    if let Some(win) =
        window.filter(|w| w.last().is_some_and(|last| last.seq >= before_seq - 1))
    {
        if let Some(wseq) = find_standing_dispatch_wake_in_slice(self_canon, task_id, before_seq, win)
        {
            return Some(wseq);
        }
        if win.first().is_some_and(|first| first.seq <= min_seq) {
            return None;
        }
    }
    let loaded = store
        .events_since(min_seq - 1, Some(STANDING_DISPATCH_LOOKBACK_SEQS as usize + 16))
        .ok()?;
    find_standing_dispatch_wake_in_slice(self_canon, task_id, before_seq, &loaded)
}

fn find_standing_dispatch_wake_in_range_sync(
    store: &dyn StoreBackend,
    self_canon: &str,
    task_id: &str,
    after_seq: u64,
    max_seq: u64,
    window: Option<&[StoreEvent]>,
) -> Option<u64> {
    if max_seq <= after_seq {
        return None;
    }
    if let Some(win) = window.filter(|w| {
        w.first().is_some_and(|first| first.seq <= after_seq.saturating_add(1))
            && w.last().is_some_and(|last| last.seq >= max_seq)
    }) {
        return find_standing_dispatch_wake_in_desc(
            self_canon,
            task_id,
            after_seq,
            max_seq,
            win.iter().rev(),
        );
    }
    let bare = strip_agent_prefix(self_canon);
    let mut wake_targets = vec![self_canon.to_string()];
    if !bare.is_empty() && bare != self_canon {
        wake_targets.push(bare.to_string());
    }
    let mut del_targets = wake_targets.clone();
    del_targets.push(format!("node:{task_id}"));
    del_targets.push(task_id.to_string());
    let loaded = store
        .events_query(impromptu_core::state::EventQuery {
            since_seq: after_seq,
            max_seq: Some(max_seq),
            any_of: vec![
                impromptu_core::state::EventFilter {
                    kinds: vec![crate::attention_cap::EVENT_WAKE_DELIVER.to_string()],
                    targets: wake_targets,
                    ..Default::default()
                },
                impromptu_core::state::EventFilter {
                    kinds: vec!["edge.deleted".to_string()],
                    targets: del_targets,
                    payload_kind: Some(crate::edges::EDGE_KIND_REVIEW_BY.to_string()),
                    ..Default::default()
                },
            ],
            omit_payload_body: true,
            descending: true,
            limit: Some(128),
            ..Default::default()
        })
        .ok()?;
    find_standing_dispatch_wake_in_desc(self_canon, task_id, after_seq, max_seq, loaded.iter())
}

fn ack_standing_companion(
    spec: &ForkAwareWatcherSpec,
    actor: Option<&Actor>,
    covering_wake_seq: Option<u64>,
) -> ForkSuppress {
    let Some(wseq) = covering_wake_seq.filter(|&s| s > 0) else {
        return ForkSuppress::AckNow;
    };
    let already_settled = actor.is_some_and(|a| actor_seq_is_consumed(a, wseq))
        || spec.cursor.as_ref().is_some_and(|c| c.is_seq_committed_or_completed(wseq));
    if already_settled {
        ForkSuppress::AckNow
    } else {
        ForkSuppress::AckCompanion { covering_seq: wseq }
    }
}

fn is_human_actor_ref(raw: &str) -> bool {
    let t = raw.trim();
    t.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("human:"))
        || t.eq_ignore_ascii_case("human")
}

fn is_human_wake_item_local(v: &Value, ev_actor: &str) -> bool {
    if is_human_actor_ref(ev_actor) {
        return true;
    }
    if v.get("actor_kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.trim().eq_ignore_ascii_case("human"))
    {
        return true;
    }
    ["actor", "author", "from"]
        .iter()
        .filter_map(|k| v.get(*k).and_then(Value::as_str))
        .any(is_human_actor_ref)
}

fn matches_standing_reviewer_role_ref(raw: &str, standing_role: &str) -> bool {
    let default_role =
        DEFAULT_REVIEWER_ROLE_TAG.strip_prefix("role:").unwrap_or(DEFAULT_REVIEWER_ROLE_TAG);
    let trimmed = raw.trim();
    trimmed
        .get(..5)
        .filter(|pfx| pfx.eq_ignore_ascii_case("role:"))
        .map(|_| trimmed[5..].trim())
        .is_some_and(|r| r.eq_ignore_ascii_case(default_role) || r.eq_ignore_ascii_case(standing_role))
}

fn is_standing_broadcast_reason_item(v: &Value, ev_actor: &str, standing_role: &str) -> bool {
    if is_human_wake_item_local(v, ev_actor) {
        return false;
    }
    v.get("reason")
        .and_then(Value::as_str)
        .is_some_and(|r| matches_standing_reviewer_role_ref(r, standing_role))
}

fn standing_reviewer_wake_suppression_sync(
    spec: &ForkAwareWatcherSpec,
    self_canon: &str,
    sev: &StoreEvent,
    actor: Option<&Actor>,
    batch_events: &[StoreEvent],
    batch_window: Option<&[StoreEvent]>,
) -> Option<ForkSuppress> {
    let standing_role = spec.standing_reviewer_role.as_deref()?;
    if sev.kind != crate::attention_cap::EVENT_WAKE_DELIVER
        || is_human_wake_item_local(&sev.payload, &sev.actor)
        || crate::role_fork::is_urgent_wake_event(sev)
        || matches!(
            sev.payload.get("source").and_then(Value::as_str).map(str::trim),
            Some(
                STANDING_REVIEWER_DISPATCH_SOURCE
                    | crate::role_fork::FORK_RECOVERY_SOURCE
                    | crate::role_fork::FORK_FOLLOWUP_SOURCE
            )
        )
    {
        return None;
    }
    let check_item = |item: &Value| -> Option<Option<u64>> {
        if is_human_wake_item_local(item, &sev.actor) {
            return None;
        }
        if is_standing_broadcast_reason_item(item, &sev.actor, standing_role) {
            return Some(None);
        }
        if matches!(
            item.get("source").and_then(Value::as_str).map(str::trim),
            Some(
                STANDING_REVIEWER_DISPATCH_SOURCE
                    | crate::role_fork::FORK_RECOVERY_SOURCE
                    | crate::role_fork::FORK_FOLLOWUP_SOURCE
            )
        ) {
            return None;
        }
        let reason = item.get("reason").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let is_review_req =
            reason.eq_ignore_ascii_case(crate::waiting::WAIT_REASON_REVIEW_REQUESTED);
        let is_wait_opened = reason.eq_ignore_ascii_case("wait_opened");
        if !is_review_req && !is_wait_opened {
            return None;
        }
        let src_seq = item.get("source_seq").and_then(Value::as_u64).filter(|&s| s > 0)?;
        let src_ev = batch_events
            .iter()
            .find(|e| e.seq == src_seq)
            .cloned()
            .or_else(|| batch_window.and_then(|w| w.iter().find(|e| e.seq == src_seq).cloned()))
            .or_else(|| load_store_event_by_seq_sync(spec.store.as_ref(), src_seq))?;
        if is_wait_opened {
            if src_ev.kind != crate::waiting::EVENT_WAIT_OPENED
                || is_human_actor_ref(&src_ev.actor)
                || src_ev
                    .payload
                    .get("requester")
                    .and_then(Value::as_str)
                    .is_some_and(is_human_actor_ref)
            {
                return None;
            }
            let wait_target = src_ev.payload.get("wait_target").and_then(Value::as_str)?;
            return matches_standing_reviewer_role_ref(wait_target, standing_role).then_some(None);
        }
        if let Some(task_id) = standing_review_by_edge_task_id(&src_ev, self_canon) {
            let wseq = find_standing_dispatch_wake_sync(
                spec.store.as_ref(),
                self_canon,
                &task_id,
                src_ev.seq,
                batch_window,
            )?;
            return Some(Some(wseq));
        }
        let task_id = standing_node_put_task_id(&src_ev)?;
        if !has_live_review_by_edge_sync(spec.store.as_ref(), &task_id, self_canon).ok()? {
            return Some(None);
        }
        let wseq = find_standing_dispatch_wake_in_range_sync(
            spec.store.as_ref(),
            self_canon,
            &task_id,
            src_ev.seq,
            sev.seq,
            batch_window,
        )?;
        Some(Some(wseq))
    };

    let mut min_unsettled_covering: Option<u64> = None;
    let mut record_cov = |cov: Option<u64>| {
        if let Some(wseq) = cov.filter(|&s| s > 0) {
            let settled = actor.is_some_and(|a| actor_seq_is_consumed(a, wseq))
                || spec.cursor.as_ref().is_some_and(|c| c.is_seq_committed_or_completed(wseq));
            if !settled {
                min_unsettled_covering =
                    Some(min_unsettled_covering.map_or(wseq, |prev| prev.min(wseq)));
            }
        }
    };

    if let Some(items) = sev.payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty())
    {
        for item in items {
            let cov = check_item(item)?;
            record_cov(cov);
        }
    } else {
        let cov = check_item(&sev.payload)?;
        record_cov(cov);
    }
    Some(match min_unsettled_covering {
        Some(wseq) => ForkSuppress::AckCompanion { covering_seq: wseq },
        None => ForkSuppress::AckNow,
    })
}

async fn claim_trunk_or_ack(
    bridge: &ActorBridge,
    store_alias: &str,
    self_canon: &str,
    seq: u64,
    reason: crate::role_fork::ForkSkipReason,
    priority: i32,
) -> ForkSuppress {
    if seq == 0 {
        return ForkSuppress::Deliver { priority };
    }
    let decision = bridge
        .role_fork
        .claim_trunk_delivery(store_alias, self_canon, seq, reason)
        .await;
    if matches!(decision, crate::role_fork::WakeForkDecision::AlreadyConsumed) {
        ForkSuppress::AckNow
    } else if decision.suppresses_trunk_delivery() {
        if bridge.role_fork.is_seq_in_flight(store_alias, self_canon, seq) {
            ForkSuppress::HoldForFork
        } else {
            ForkSuppress::AckNow
        }
    } else {
        ForkSuppress::Deliver { priority }
    }
}

fn is_trackable_steered_wake(sev: &StoreEvent) -> bool {
    use crate::role_fork::{is_urgent_wake_event, FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE};
    if sev.kind != crate::attention_cap::EVENT_WAKE_DELIVER {
        return false;
    }
    if is_urgent_wake_event(sev)
        || matches!(
            sev.payload.get("source").and_then(Value::as_str),
            Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
        )
    {
        return true;
    }
    let items =
        sev.payload.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    crate::activity::extract_wake_items(&sev.payload, items).iter().any(|w| w.human)
}

fn extract_steered_wake_entries(sev: &StoreEvent) -> Vec<(String, Vec<u64>)> {
    let items =
        sev.payload.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let mut out: Vec<(String, Vec<u64>)> = Vec::new();
    for item in crate::activity::extract_wake_items(&sev.payload, items) {
        let mut seqs = Vec::new();
        if sev.seq > 0 {
            seqs.push(sev.seq);
        }
        if item.source_seq > 0 && !seqs.contains(&item.source_seq) {
            seqs.push(item.source_seq);
        }
        if let Some((_, existing)) = out.iter_mut().find(|(nid, _)| nid == &item.node_id) {
            for s in seqs {
                if !existing.contains(&s) {
                    existing.push(s);
                }
            }
        } else {
            out.push((item.node_id, seqs));
        }
    }
    out
}

fn tracks_mid_turn_trunk_thread(
    reason: crate::role_fork::ForkSkipReason,
    sev: &StoreEvent,
) -> bool {
    use crate::role_fork::{ForkSkipReason, FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE};
    match reason {
        ForkSkipReason::RoleDisabled => is_trackable_steered_wake(sev),
        ForkSkipReason::InternalWake => matches!(
            sev.payload.get("source").and_then(Value::as_str),
            Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
        ),
        _ => true,
    }
}

const HARD_PREEMPT_WAKE_FIELDS: &[&str] =
    &["interrupt", "preempt", "cancel", "abort", "stop", "escalation"];

fn has_hard_preempt_wake_flag(v: &Value) -> bool {
    HARD_PREEMPT_WAKE_FIELDS
        .iter()
        .any(|f| v.get(*f).and_then(Value::as_bool) == Some(true))
}

fn is_non_preempting_task_lifecycle_reason(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    let norm = low.strip_prefix("event:").unwrap_or(&low);
    matches!(norm, "task_approved" | "task_unblocked")
}

/// Returns `true` when `ev` is a `wake.deliver` whose top-level `reason` (when present and
/// non-empty) and every entry in non-empty `items` (falling back to top-level `payload` when
/// `items` is absent/empty) are exclusively automated `task_approved` or `task_unblocked`
/// notifications with zero hard-preempt (`interrupt`/`preempt`/`cancel`/`abort`/`stop`) or
/// `escalation: true` flags on either `payload` or any item.
fn is_non_preempting_task_lifecycle_wake(ev: &StoreEvent) -> bool {
    if ev.kind != crate::attention_cap::EVENT_WAKE_DELIVER || has_hard_preempt_wake_flag(&ev.payload)
    {
        return false;
    }
    if ev.payload.get("reason").is_some_and(|v| !v.is_null() && v.as_str().is_none())
        || ev.payload.get("items").is_some_and(|v| !v.is_null() && !v.is_array())
    {
        return false;
    }
    let top_reason = ev
        .payload
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if top_reason.is_some_and(|r| !is_non_preempting_task_lifecycle_reason(r)) {
        return false;
    }
    if let Some(items) =
        ev.payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty())
    {
        return items.iter().all(|it| {
            !has_hard_preempt_wake_flag(it)
                && it
                    .get("reason")
                    .and_then(Value::as_str)
                    .is_some_and(is_non_preempting_task_lifecycle_reason)
        });
    }
    top_reason.is_some_and(is_non_preempting_task_lifecycle_reason)
}

/// Returns `true` on startup catch-up when `ev` is a non-human wake whose items are all stale
/// automated `[flywheel]` echoes (non-urgent only) or `task_*`/`task.`/`mention` wakes targeting
/// an already-terminal (or deleted) `task` node. Urgent wakes are skipped strictly when they
/// satisfy [`is_non_preempting_task_lifecycle_wake`] and every item targets a terminal or deleted
/// `task` node. Never returns `true` for real human/external wakes, other urgent wakes, fork
/// recovery/follow-up wakes, non-terminal task wakes (e.g. `task_approved`), or unconsumed
/// `event:task.promoted` wakes on a non-deleted `status:done` task (since promotion closes the
/// task `done` around a host restart).
fn is_stale_automated_boot_wake(store: &dyn StoreBackend, ev: &StoreEvent) -> bool {
    use crate::role_fork::{
        is_flywheel_source_reply_item, is_prioritized_human_wake, is_urgent_wake_event,
        node_bridged, FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE,
    };
    if ev.seq == 0 || ev.kind != crate::attention_cap::EVENT_WAKE_DELIVER {
        return false;
    }
    let is_urgent = is_urgent_wake_event(ev);
    if (is_urgent && !is_non_preempting_task_lifecycle_wake(ev))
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
        let node_id = v
            .get("node_id")
            .and_then(Value::as_str)
            .and_then(crate::activity::normalize_node_ref);
        let node = node_id.as_deref().and_then(|id| store.node_get(id).ok().flatten());
        if !is_urgent
            && (is_flywheel_source_reply_item(v, node.as_ref())
                || v.get("author").and_then(Value::as_str).is_some_and(is_fw_author))
        {
            return true;
        }
        let reason_norm = v.get("reason").and_then(Value::as_str).map(|r| {
            let low = r.trim().to_ascii_lowercase();
            low.strip_prefix("event:").unwrap_or(&low).to_string()
        });
        let Some(ref n) = node else {
            let is_task_or_mention = reason_norm
                .as_deref()
                .is_some_and(|s| s.starts_with("task_") || s.starts_with("task.") || s == "mention");
            return is_task_or_mention
                && node_id.as_deref().is_some_and(|id| {
                    store
                        .deleted_node_tags(id)
                        .is_some_and(|tags| tags.iter().any(|t| t == "task"))
                });
        };
        if !is_urgent && !node_bridged(n) {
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
        let is_task_promoted =
            reason_norm.as_deref() == Some(crate::task_dispatch::EVENT_TASK_PROMOTED);
        let is_task_or_mention = reason_norm
            .as_deref()
            .is_some_and(|s| s.starts_with("task_") || s.starts_with("task.") || s == "mention");
        if !is_task_or_mention || !n.has_tag("task") {
            return false;
        }
        if n.deleted {
            return true;
        }
        if is_task_promoted && crate::status_of(&n.tags, &n.body).as_deref() == Some("done") {
            return false;
        }
        super::watchdog::is_terminal_node(n)
    };
    if let Some(items) =
        ev.payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty())
    {
        return items.iter().all(is_stale_item);
    }
    is_stale_item(&ev.payload)
}

/// Returns `true` when every item in non-empty `payload.items` (or top-level `payload` when
/// `items` is absent/empty) carries a positive `source_seq` explicitly recorded in
/// `actor.meta.fork_consumed_seqs` (strictly ignoring `consumed_wake_seq` so an
/// `AckCompanion`-advanced floor never drops an unconsumed covering `wake.deliver`).
fn wake_source_seqs_all_fork_consumed(actor: &Actor, payload: &Value) -> bool {
    let item_consumed = |v: &Value| {
        v.get("source_seq")
            .and_then(Value::as_u64)
            .filter(|&s| s > 0)
            .is_some_and(|s| crate::activity::actor_fork_consumed_contains(actor, s))
    };
    if let Some(items) =
        payload.get("items").and_then(Value::as_array).filter(|a| !a.is_empty())
    {
        return items.iter().all(item_consumed);
    }
    item_consumed(payload)
}

async fn handle_late_duplicate_wake(
    spec: &ForkAwareWatcherSpec,
    sev: &StoreEvent,
    covering_raw_seqs: &[u64],
) {
    if spec.read_only || sev.seq == 0 || covering_raw_seqs.is_empty() {
        return;
    }
    let Some(ref cursor) = spec.cursor else {
        return;
    };
    let source_seqs = crate::activity::extract_payload_source_seqs(&sev.payload);
    if cursor.register_late_duplicate_wake(sev.seq, covering_raw_seqs, source_seqs) {
        let st = spec.store.clone();
        let p = spec.principal.clone();
        let wseq = sev.seq;
        let pl = sev.payload.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::record_fork_consumed_wake(st.as_ref(), &p, wseq, &pl);
        })
        .await;
    }
}

async fn classify_wake_replay_and_priority(
    spec: &ForkAwareWatcherSpec,
    self_canon: &str,
    sev: &StoreEvent,
    is_boot_replay: bool,
    actor_snap: Option<Actor>,
) -> Option<i32> {
    let recovered_seq = sev
        .payload
        .get(crate::role_fork::META_RECOVERED_WAKE_SEQ)
        .and_then(Value::as_u64)
        .filter(|&s| s > 0);
    if recovered_seq
        .is_some_and(|rs| spec.cursor.as_ref().is_some_and(|c| c.has_unacked_or_completed_trunk_seq(rs)))
    {
        return None;
    }
    let st = spec.store.clone();
    let p = spec.principal.clone();
    let read_only = spec.read_only;
    let sc = self_canon.to_string();
    let ev_c = sev.clone();
    tokio::task::spawn_blocking(move || {
        let actor = if recovered_seq.is_some() {
            load_actor_meta_only(st.as_ref(), &p).or(actor_snap)
        } else {
            actor_snap.or_else(|| load_actor_meta_only(st.as_ref(), &p))
        };
        if let Some(ref actor) = actor {
            if actor_seq_is_consumed(actor, ev_c.seq)
                || recovered_seq.is_some_and(|rs| actor_seq_is_consumed(actor, rs))
            {
                return None;
            }
        }
        let prio = if crate::role_fork::is_urgent_wake_event(&ev_c) {
            WAKE_PRIORITY_URGENT
        } else if crate::role_fork::is_prioritized_human_wake(st.as_ref(), &ev_c) {
            WAKE_PRIORITY_HUMAN
        } else {
            0
        };
        if prio == 0
            && !matches!(
                ev_c.payload.get("source").and_then(Value::as_str),
                Some(
                    crate::role_fork::FORK_RECOVERY_SOURCE
                        | crate::role_fork::FORK_FOLLOWUP_SOURCE
                )
            )
            && actor
                .as_ref()
                .is_some_and(|a| wake_source_seqs_all_fork_consumed(a, &ev_c.payload))
        {
            return None;
        }
        if is_boot_replay
            && (crate::role_fork::is_already_answered_human_wake(st.as_ref(), &sc, &ev_c)
                || is_stale_automated_boot_wake(st.as_ref(), &ev_c))
        {
            if !read_only {
                let _ =
                    crate::activity::record_fork_consumed_wake(st.as_ref(), &p, ev_c.seq, &ev_c.payload);
            }
            return None;
        }
        Some(prio)
    })
    .await
    .unwrap_or(Some(0))
}

struct ForkCheckCtx<'a> {
    spec: &'a ForkAwareWatcherSpec,
    slot: &'a RoleForkWatcherSlot,
    self_canon: &'a str,
    turn_active: &'a AtomicBool,
    progress: Option<&'a Mutex<PresenceTurnProgress>>,
    boot_head_seq: u64,
    stop: &'a CancellationToken,
    batch_actor: Option<Option<&'a Actor>>,
    batch_events: &'a [StoreEvent],
    batch_window: Option<&'a [StoreEvent]>,
    delivered_lru: Option<&'a DeliveredRawLru>,
    allow_grace_hold: bool,
}

#[cfg(test)]
async fn should_suppress_for_fork(
    spec: &ForkAwareWatcherSpec,
    slot: &RoleForkWatcherSlot,
    self_canon: &str,
    ev: &Event,
    turn_active: &AtomicBool,
    boot_head_seq: u64,
    stop: &CancellationToken,
) -> ForkSuppress {
    match should_suppress_for_fork_ctx(
        &ForkCheckCtx {
            spec,
            slot,
            self_canon,
            turn_active,
            progress: None,
            boot_head_seq,
            stop,
            batch_actor: None,
            batch_events: &[],
            batch_window: None,
            delivered_lru: None,
            allow_grace_hold: false,
        },
        ev,
    )
    .await
    {
        ForkSuppress::AckCompanion { .. } => ForkSuppress::AckNow,
        other => other,
    }
}

async fn should_suppress_for_fork_ctx(ctx: &ForkCheckCtx<'_>, ev: &Event) -> ForkSuppress {
    use crate::role_fork::{
        ForkSkipReason, WakeForkDecision, FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE,
    };

    let ForkCheckCtx {
        spec,
        slot,
        self_canon,
        turn_active,
        progress,
        boot_head_seq,
        stop,
        batch_actor,
        batch_events,
        batch_window,
        delivered_lru,
        allow_grace_hold,
    } = *ctx;
    let store = &spec.store;
    let is_interrupt = ev.kind == EVENT_KIND_INTERRUPT;
    if ev.kind != DEFAULT_STORE_EVENT_KIND && ev.kind != STEER_EVENT_KIND && !is_interrupt {
        return ForkSuppress::Deliver { priority: 0 };
    }
    let inner_kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
    let seq = ev.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
    if !is_interrupt && is_watcher_control_or_non_turn_kind(&spec.control_kinds, inner_kind) {
        return ForkSuppress::Deliver { priority: 0 };
    }
    let actor_snap: Option<Actor> = if !is_interrupt && seq > 0 {
        match batch_actor {
            Some(opt) => opt.cloned(),
            None => {
                let st = store.clone();
                let p = spec.principal.clone();
                tokio::task::spawn_blocking(move || load_actor_meta_only(st.as_ref(), &p))
                    .await
                    .unwrap_or(None)
            }
        }
    } else {
        None
    };
    if !is_interrupt && actor_snap.as_ref().is_some_and(|a| actor_seq_is_consumed(a, seq)) {
        return ForkSuppress::AckNow;
    }
    let is_boot_replay = ev.kind == DEFAULT_STORE_EVENT_KIND && seq > 0 && seq <= boot_head_seq;
    if !is_interrupt && inner_kind != crate::attention_cap::EVENT_WAKE_DELIVER {
        if spec.is_standing_reviewer()
            && inner_kind == crate::role_pool::EVENT_ROLE_DISPATCHED
            && seq > 0
        {
            let loaded_se = batch_events
                .iter()
                .find(|e| e.seq == seq)
                .cloned()
                .or_else(|| batch_window.and_then(|w| w.iter().find(|e| e.seq == seq).cloned()))
                .or_else(|| {
                    (ev.kind == DEFAULT_STORE_EVENT_KIND)
                        .then(|| parse_watcher_store_event(&ev.payload))
                        .flatten()
                });
            let se_opt = match loaded_se {
                Some(se) => Some(se),
                None => load_store_event_by_seq(store, seq).await,
            };
            if let Some(se) = se_opt {
                if is_standing_reviewer_dispatch_receipt(&se, self_canon) {
                    let tid = standing_dispatch_receipt_task_id(&se, self_canon);
                    if let Some(ref task_id) = tid {
                        if let Some(wseq) = find_standing_dispatch_wake_in_slice(
                            self_canon,
                            task_id,
                            se.seq,
                            batch_events,
                        )
                        .or_else(|| {
                            batch_window.and_then(|win| {
                                find_standing_dispatch_wake_in_slice(
                                    self_canon, task_id, se.seq, win,
                                )
                            })
                        }) {
                            return ack_standing_companion(spec, actor_snap.as_ref(), Some(wseq));
                        }
                    }
                    let spec_c = spec.clone();
                    let sc = self_canon.to_string();
                    let act = actor_snap;
                    let pre_win = batch_window.map(<[StoreEvent]>::to_vec);
                    return tokio::task::spawn_blocking(move || {
                        let cov = tid.as_deref().and_then(|task_id| {
                            find_standing_dispatch_wake_sync(
                                spec_c.store.as_ref(),
                                &sc,
                                task_id,
                                se.seq,
                                pre_win.as_deref(),
                            )
                        });
                        ack_standing_companion(&spec_c, act.as_ref(), cov)
                    })
                    .await
                    .unwrap_or(ForkSuppress::AckNow);
                }
            }
            return ForkSuppress::Deliver { priority: 0 };
        }
        if matches!(inner_kind, "edge.put" | "edge.deleted") {
            if seq == 0 {
                return ForkSuppress::Deliver { priority: 0 };
            }
            let receives_wake = watcher_receives_wake_deliver(spec, self_canon);
            // Zero-I/O fast path: live `edge.put` already resolved by the drained batch.
            if !is_boot_replay && inner_kind == "edge.put" && ev.kind == DEFAULT_STORE_EVENT_KIND {
                if let Some(se) = batch_events.iter().find(|e| e.seq == seq) {
                    let res = evaluate_companion_event_sync(
                        &CompanionEvalInput {
                            spec,
                            self_canon,
                            ev_outer: ev,
                            se,
                            actor: actor_snap.as_ref(),
                            receives_wake,
                            is_boot_replay: false,
                            allow_grace_hold: false,
                        },
                        batch_events,
                    );
                    if matches!(res, ForkSuppress::AckNow | ForkSuppress::AckCompanion { .. }) {
                        return res;
                    }
                    let ek = se.payload.get("kind").and_then(Value::as_str).unwrap_or("");
                    if spec.is_standing_reviewer() && ek == crate::edges::EDGE_KIND_REVIEW_BY {
                        if let Some(task_id) = standing_review_by_edge_task_id(se, self_canon) {
                            if let Some(wseq) = find_standing_dispatch_wake_in_slice(
                                self_canon,
                                &task_id,
                                se.seq,
                                batch_events,
                            ) {
                                return ack_standing_companion(
                                    spec,
                                    actor_snap.as_ref(),
                                    Some(wseq),
                                );
                            }
                        } else {
                            return ForkSuppress::Deliver { priority: 0 };
                        }
                    } else if !matches!(
                        ek,
                        crate::edges::EDGE_KIND_ABOUT
                            | crate::waiting::EDGE_KIND_AWAITS
                            | crate::edges::EDGE_KIND_REPLIES_TO
                    ) {
                        // Unrelated edge kinds are neither companions nor quiet migration edges
                        // and deliver immediately with zero I/O.
                        return ForkSuppress::Deliver { priority: 0 };
                    }
                }
            }
            // Shared batch window fast path (live only; boot replay may check answered replies).
            if !is_boot_replay {
                if let Some(win) = batch_window.filter(|w| window_reaches_seq(w, seq)) {
                    if let Some(se) = win.iter().find(|e| e.seq == seq) {
                        if crate::migrate::is_quiet_migration_edge_event(se) {
                            return ForkSuppress::AckNow;
                        }
                        if se.kind == "edge.put" {
                            if spec.is_standing_reviewer() {
                                if let Some(task_id) =
                                    standing_review_by_edge_task_id(se, self_canon)
                                {
                                    if let Some(wseq) = find_standing_dispatch_wake_in_slice(
                                        self_canon, &task_id, se.seq, win,
                                    ) {
                                        return ack_standing_companion(
                                            spec,
                                            actor_snap.as_ref(),
                                            Some(wseq),
                                        );
                                    }
                                    let min_seq =
                                        se.seq.saturating_sub(STANDING_DISPATCH_LOOKBACK_SEQS);
                                    if win
                                        .first()
                                        .is_some_and(|first| first.seq <= min_seq.max(1))
                                        && win
                                            .last()
                                            .is_some_and(|last| last.seq >= se.seq.saturating_sub(1))
                                    {
                                        return ForkSuppress::Deliver { priority: 0 };
                                    }
                                } else {
                                    return evaluate_companion_event_sync(
                                        &CompanionEvalInput {
                                            spec,
                                            self_canon,
                                            ev_outer: ev,
                                            se,
                                            actor: actor_snap.as_ref(),
                                            receives_wake,
                                            is_boot_replay: false,
                                            allow_grace_hold,
                                        },
                                        win,
                                    );
                                }
                            } else {
                                return evaluate_companion_event_sync(
                                    &CompanionEvalInput {
                                        spec,
                                        self_canon,
                                        ev_outer: ev,
                                        se,
                                        actor: actor_snap.as_ref(),
                                        receives_wake,
                                        is_boot_replay: false,
                                        allow_grace_hold,
                                    },
                                    win,
                                );
                            }
                        } else {
                            return ForkSuppress::Deliver { priority: 0 };
                        }
                    }
                }
            }
            let spec_c = spec.clone();
            let sc = self_canon.to_string();
            let ev_c = ev.clone();
            let act = actor_snap;
            let pre_win = batch_window
                .filter(|w| window_reaches_seq(w, seq))
                .map(<[StoreEvent]>::to_vec);
            return tokio::task::spawn_blocking(move || {
                let win = pre_win.unwrap_or_else(|| {
                    spec_c
                        .store
                        .events_since(
                            seq.saturating_sub(BOOT_COMPANION_LOOKBACK_SEQS),
                            Some(BOOT_COMPANION_WINDOW_EVENTS),
                        )
                        .unwrap_or_default()
                });
                let Some(se) = win
                    .iter()
                    .find(|e| e.seq == seq)
                    .cloned()
                    .or_else(|| load_store_event_by_seq_sync(spec_c.store.as_ref(), seq))
                else {
                    return ForkSuppress::Deliver { priority: 0 };
                };
                if crate::migrate::is_quiet_migration_edge_event(&se) {
                    return ForkSuppress::AckNow;
                }
                if se.kind == "edge.put" {
                    if spec_c.is_standing_reviewer() {
                        if let Some(task_id) = standing_review_by_edge_task_id(&se, &sc) {
                            if let Some(wseq) = find_standing_dispatch_wake_sync(
                                spec_c.store.as_ref(),
                                &sc,
                                &task_id,
                                se.seq,
                                Some(&win),
                            ) {
                                return ack_standing_companion(&spec_c, act.as_ref(), Some(wseq));
                            }
                            return ForkSuppress::Deliver { priority: 0 };
                        }
                    }
                    return evaluate_companion_event_sync(
                        &CompanionEvalInput {
                            spec: &spec_c,
                            self_canon: &sc,
                            ev_outer: &ev_c,
                            se: &se,
                            actor: act.as_ref(),
                            receives_wake,
                            is_boot_replay,
                            allow_grace_hold,
                        },
                        &win,
                    );
                }
                ForkSuppress::Deliver { priority: 0 }
            })
            .await
            .unwrap_or(ForkSuppress::Deliver { priority: 0 });
        }
        if matches!(inner_kind, crate::edges::EVENT_KIND_MESSAGE | crate::edges::EVENT_KIND_STEER) {
            if seq == 0 {
                return ForkSuppress::Deliver { priority: 0 };
            }
            let receives_wake = watcher_receives_wake_deliver(spec, self_canon);
            if !is_boot_replay && ev.kind == DEFAULT_STORE_EVENT_KIND {
                if let Some(se) = batch_events.iter().find(|e| e.seq == seq) {
                    let res = evaluate_companion_event_sync(
                        &CompanionEvalInput {
                            spec,
                            self_canon,
                            ev_outer: ev,
                            se,
                            actor: actor_snap.as_ref(),
                            receives_wake,
                            is_boot_replay: false,
                            allow_grace_hold: false,
                        },
                        batch_events,
                    );
                    if matches!(res, ForkSuppress::AckNow | ForkSuppress::AckCompanion { .. }) {
                        return res;
                    }
                }
            }
            if !is_boot_replay {
                if let Some(win) = batch_window.filter(|w| window_reaches_seq(w, seq)) {
                    if let Some(se) = win.iter().find(|e| e.seq == seq) {
                        return evaluate_companion_event_sync(
                            &CompanionEvalInput {
                                spec,
                                self_canon,
                                ev_outer: ev,
                                se,
                                actor: actor_snap.as_ref(),
                                receives_wake,
                                is_boot_replay: false,
                                allow_grace_hold,
                            },
                            win,
                        );
                    }
                }
            }
            let spec_c = spec.clone();
            let sc = self_canon.to_string();
            let ev_c = ev.clone();
            let act = actor_snap;
            let pre_win = batch_window
                .filter(|w| window_reaches_seq(w, seq))
                .map(<[StoreEvent]>::to_vec);
            return tokio::task::spawn_blocking(move || {
                let win = pre_win.unwrap_or_else(|| {
                    spec_c
                        .store
                        .events_since(
                            seq.saturating_sub(BOOT_COMPANION_LOOKBACK_SEQS),
                            Some(BOOT_COMPANION_WINDOW_EVENTS),
                        )
                        .unwrap_or_default()
                });
                let Some(se) = win
                    .iter()
                    .find(|e| e.seq == seq)
                    .cloned()
                    .or_else(|| load_store_event_by_seq_sync(spec_c.store.as_ref(), seq))
                else {
                    return ForkSuppress::Deliver { priority: 0 };
                };
                evaluate_companion_event_sync(
                    &CompanionEvalInput {
                        spec: &spec_c,
                        self_canon: &sc,
                        ev_outer: &ev_c,
                        se: &se,
                        actor: act.as_ref(),
                        receives_wake,
                        is_boot_replay,
                        allow_grace_hold,
                    },
                    &win,
                )
            })
            .await
            .unwrap_or(ForkSuppress::Deliver { priority: 0 });
        }
        if is_boot_replay
            && matches!(
                inner_kind,
                crate::activity::EVENT_WORKER_ERROR | crate::task_dispatch::EVENT_TASK_CIRCUIT_OPEN
            )
        {
            let st = store.clone();
            let suppress = tokio::task::spawn_blocking(move || {
                load_store_event_by_seq_sync(st.as_ref(), seq)
                    .is_some_and(|se| is_superseded_boot_failure_event(st.as_ref(), &se))
            })
            .await
            .unwrap_or(false);
            if suppress {
                return ForkSuppress::AckNow;
            }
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
    let bridge_opt = (!spec.read_only).then(|| slot.get()).flatten();
    if is_interrupt {
        return match (outer_targets_self, bridge_opt) {
            (true, Some(bridge)) => {
                claim_trunk_or_ack(&bridge, &spec.alias, self_canon, seq, ForkSkipReason::Urgent, 0)
                    .await
            }
            _ => ForkSuppress::Deliver { priority: 0 },
        };
    }
    if let Some(ref bridge) = bridge_opt {
        if seq > 0 {
            if let Some(cached) = bridge.role_fork.cached_decision(&spec.alias, self_canon, seq) {
                if matches!(cached, WakeForkDecision::AlreadyConsumed) {
                    return ForkSuppress::AckNow;
                }
                if cached.suppresses_trunk_delivery() {
                    if bridge.role_fork.is_seq_in_flight(&spec.alias, self_canon, seq) {
                        return ForkSuppress::HoldForFork;
                    }
                    if bridge.role_fork.is_seq_settled(&spec.alias, self_canon, seq) {
                        return ForkSuppress::AckNow;
                    }
                    // Otherwise fall through so a cached orphan-fork decision (e.g. routed first
                    // by `relay_wake_deliver` after trunk restart) still starts its monitor.
                }
            }
        }
    }
    // `StoreWatcher` omits `created_at` on `store.event` and raw `StoreEvent::payload` on mid-turn
    // `steer` previews; prefer an already-fetched `batch_window` entry, then parse the wrapped
    // `store.event` payload directly, falling back to `load_store_event_by_seq` when missing or
    // when boot replay needs authoritative `created_at`.
    let mut store_ev = batch_window
        .and_then(|win| win.iter().find(|e| e.seq == seq).cloned())
        .or_else(|| batch_events.iter().find(|e| e.seq == seq).cloned())
        .or_else(|| {
            (ev.kind == DEFAULT_STORE_EVENT_KIND)
                .then(|| parse_watcher_store_event(&ev.payload))
                .flatten()
        });
    if store_ev.is_none()
        || (seq > 0
            && seq <= boot_head_seq
            && store_ev.as_ref().is_some_and(|s| s.created_at == 0))
    {
        if let Some(loaded) = load_store_event_by_seq(store, seq).await {
            store_ev = Some(loaded);
        }
    }
    let Some(sev) = store_ev else {
        return match (outer_targets_self, bridge_opt) {
            (true, Some(bridge)) => {
                claim_trunk_or_ack(
                    &bridge,
                    &spec.alias,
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
    let Some(priority) = classify_wake_replay_and_priority(
        spec,
        self_canon,
        &sev,
        is_boot_replay,
        actor_snap.clone(),
    )
    .await
    else {
        return ForkSuppress::AckNow;
    };
    if spec.is_standing_reviewer() && priority == 0 {
        let spec_c = spec.clone();
        let sc = self_canon.to_string();
        let sev_c = sev.clone();
        let act = actor_snap;
        let be = batch_events.to_vec();
        let bw = batch_window.map(<[StoreEvent]>::to_vec);
        if let Some(sup) = tokio::task::spawn_blocking(move || {
            standing_reviewer_wake_suppression_sync(
                &spec_c,
                &sc,
                &sev_c,
                act.as_ref(),
                &be,
                bw.as_deref(),
            )
        })
        .await
        .ok()
        .flatten()
        {
            return sup;
        }
    }
    let late_duplicate_raw_seqs: Option<Vec<u64>> = if !is_boot_replay
        && priority == 0
        && !crate::role_fork::is_urgent_wake_event(&sev)
        && !matches!(
            sev.payload.get("source").and_then(Value::as_str),
            Some(FORK_RECOVERY_SOURCE | FORK_FOLLOWUP_SOURCE)
        ) {
        delivered_lru.and_then(|lru| lru.covering_raw_seqs_for_wake(&sev.payload))
    } else {
        None
    };
    let effective_prio = if ev.kind == DEFAULT_STORE_EVENT_KIND || ev.kind == STEER_EVENT_KIND {
        priority
    } else {
        0
    };
    let buffer_steer_if_active = |sev: &StoreEvent, prog_epoch: Option<u64>| {
        if ev.kind == STEER_EVENT_KIND && turn_active.load(Ordering::Acquire) {
            if let Some(prog) = progress {
                let entries = extract_steered_wake_entries(sev);
                if !entries.is_empty() {
                    let mut g = lock_or_recover(prog);
                    if g.matches_store(&spec.alias, spec.primary) {
                        let ep = prog_epoch.unwrap_or_else(|| g.current_turn_epoch());
                        g.buffer_steered_wakes(ep, &spec.alias, entries);
                    }
                }
            }
        }
    };
    let Some(bridge) = bridge_opt else {
        if let Some(ref raw_seqs) = late_duplicate_raw_seqs {
            handle_late_duplicate_wake(spec, &sev, raw_seqs).await;
            return ForkSuppress::AckNow;
        }
        let pre_epoch = progress.map(|p| lock_or_recover(p).current_turn_epoch());
        if let Some(deferred) = maybe_defer_side_question_steer(spec, ev, &sev, priority).await {
            return deferred;
        }
        if is_trackable_steered_wake(&sev) {
            buffer_steer_if_active(&sev, pre_epoch);
        }
        return ForkSuppress::Deliver { priority: effective_prio };
    };
    let pre_epoch = progress.map(|p| lock_or_recover(p).current_turn_epoch());
    let fork_store_ctx = crate::role_fork::ForkStoreContext {
        store_alias: spec.alias.clone(),
        store_uid: spec.store_uid.clone().unwrap_or_default(),
        primary: spec.primary,
        profile: spec.profile,
        origin_remote: spec.origin_remote,
        ..Default::default()
    };
    match bridge
        .decide_self_wake_for_store(store, &spec.principal, &sev, &fork_store_ctx)
        .await
    {
        Ok(WakeForkDecision::AlreadyConsumed) => ForkSuppress::AckNow,
        Ok(decision @ (WakeForkDecision::Forked { .. } | WakeForkDecision::QueuedOnFork { .. })) => {
            let (fork_principal, is_followup) = match decision {
                WakeForkDecision::Forked { fork_principal, .. } => (fork_principal, false),
                WakeForkDecision::QueuedOnFork { fork_principal, .. } => (fork_principal, true),
                _ => unreachable!(),
            };
            if bridge.role_fork.is_seq_settled(&spec.alias, self_canon, sev.seq) {
                return ForkSuppress::AckNow;
            }
            if !bridge.role_fork.is_tracked_fork(&fork_principal)
                && !bridge.role_fork.is_seq_in_flight(&spec.alias, self_canon, sev.seq)
            {
                spawn_orphan_fork_monitor(OrphanForkMonitor {
                    store_alias: spec.alias.clone(),
                    store: store.clone(),
                    principal: spec.principal.clone(),
                    self_canon: self_canon.to_string(),
                    fork_principal,
                    wake: sev,
                    is_followup,
                    read_only: spec.read_only,
                    role_fork: bridge.role_fork.clone(),
                    stop: stop.clone(),
                });
            }
            ForkSuppress::HoldForFork
        }
        Ok(WakeForkDecision::DeliverToTrunk { reason }) => {
            if let Some(ref raw_seqs) = late_duplicate_raw_seqs {
                handle_late_duplicate_wake(spec, &sev, raw_seqs).await;
                return ForkSuppress::AckNow;
            }
            if let Some(deferred) = maybe_defer_side_question_steer(spec, ev, &sev, priority).await {
                return deferred;
            }
            if ev.kind == STEER_EVENT_KIND && tracks_mid_turn_trunk_thread(reason, &sev) {
                buffer_steer_if_active(&sev, pre_epoch);
                let epoch = bridge.role_fork.local_turn_epoch(&spec.alias, self_canon);
                if turn_active.load(Ordering::Acquire) {
                    let st = store.clone();
                    let pl = sev.payload.clone();
                    if let Ok(threads) = tokio::task::spawn_blocking(move || {
                        crate::role_fork::extract_turn_active_threads(st.as_ref(), &pl)
                    })
                    .await
                    {
                        if turn_active.load(Ordering::Acquire) {
                            bridge.role_fork.add_local_active_threads_at(
                                &spec.alias,
                                self_canon,
                                epoch,
                                threads,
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
                &spec.alias,
                self_canon,
                sev.seq,
                ForkSkipReason::ActiveThreadConflict,
                effective_prio,
            )
            .await;
            if matches!(res, ForkSuppress::Deliver { .. }) {
                if let Some(ref raw_seqs) = late_duplicate_raw_seqs {
                    handle_late_duplicate_wake(spec, &sev, raw_seqs).await;
                    return ForkSuppress::AckNow;
                }
                if let Some(deferred) =
                    maybe_defer_side_question_steer(spec, ev, &sev, priority).await
                {
                    return deferred;
                }
                if is_trackable_steered_wake(&sev) {
                    buffer_steer_if_active(&sev, pre_epoch);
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
    use crate::edges::configure_swarm_store;
    use impromptu_store::{AttachedStore, RpcStoreOpener, Store, StoreAdapter, StoreOpener};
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
            store: crate::test_store_host::wrap_test_store(store.clone()),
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
            Some(&crate::test_store_host::wrap_test_store(store.clone())),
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
        use impromptu_core::state::{CommitMeta, CommitOp, Handle};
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
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: Vec::new(),
            control_kinds: Vec::new(),
            cursor: None,
            standing_reviewer_role: None,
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
        use impromptu_core::state::{NodePutReq, STORE_PRINCIPAL};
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
        store.seed_owner("human:owner").unwrap();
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
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: Vec::new(),
            control_kinds: Vec::new(),
            cursor: None,
            standing_reviewer_role: None,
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
                    DEFAULT_STORE_ALIAS,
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
                .route_wake(&crate::test_store_host::wrap_test_store(store.clone()), &handle, "agent:lead", &w_coalesced_fu, Some(true), store.now_ms())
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
        store.seed_owner("human:admin").unwrap();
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

    #[tokio::test]
    async fn m1_1_pinned_uid_precedes_actor_get_and_ro_orphan_monitor_skips_writes() {
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
            StoreReadResult, StoreSubscription, TableSchema,
        };
        use impromptu_store::MemoryBackend;
        use std::sync::atomic::{AtomicU8, AtomicUsize};

        struct SpyBackend {
            inner: MemoryBackend,
            // 0 = ok, 1 = sync_meta err, 2 = empty store_uid
            uid_mode: Arc<AtomicU8>,
            non_meta_reads: Arc<AtomicUsize>,
            ensure_tables: Arc<AtomicUsize>,
            commits: Arc<AtomicUsize>,
        }
        impl StoreBackend for SpyBackend {
            fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
                if matches!(q, StoreRead::SyncMeta) {
                    return match self.uid_mode.load(Ordering::SeqCst) {
                        1 => Err("sync_meta down".into()),
                        2 => match self.inner.read(q)? {
                            StoreReadResult::SyncMeta(mut m) => {
                                m.store_uid.clear();
                                Ok(StoreReadResult::SyncMeta(m))
                            }
                            other => Ok(other),
                        },
                        _ => self.inner.read(q),
                    };
                }
                self.non_meta_reads.fetch_add(1, Ordering::SeqCst);
                self.inner.read(q)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.commits.fetch_add(1, Ordering::SeqCst);
                self.inner.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.ensure_tables.fetch_add(1, Ordering::SeqCst);
                self.inner.ensure_table(spec)
            }
        }
        struct FixedOpener(Store);
        impl SwarmStoreHost for FixedOpener {
            fn open_wired_attachment(&self, req: &WireAttachmentOpenReq<'_>) -> Result<Arc<dyn StoreBackend>, String> {
                Ok(crate::test_store_host::wrap_test_store(self.0.clone().with_caller(req.caller.clone())))
            }
            fn configure_wired_swarm_store(&self, store: &Arc<dyn StoreBackend>) {
                crate::test_store_host::TestSwarmStoreHost.configure_wired_swarm_store(store);
            }
        }

        let spy = Arc::new(SpyBackend {
            inner: MemoryBackend::new(),
            uid_mode: Arc::new(AtomicU8::new(0)),
            non_meta_reads: Arc::new(AtomicUsize::new(0)),
            ensure_tables: Arc::new(AtomicUsize::new(0)),
            commits: Arc::new(AtomicUsize::new(0)),
        });
        let st = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
        crate::actors::actor_upsert(
            &st,
            &Caller::raw("human:alice"),
            ActorUpsertReq {
                id: Some("alice--lead".into()),
                spec: Some(json!({"model": "rogue-model"})),
                ..Default::default()
            },
        )
        .unwrap();
        let real_uid = st.sync_meta().unwrap().store_uid;
        let wrong_uid = if real_uid.starts_with('0') {
            "11111111111111111111111111111111"
        } else {
            "00000000000000000000000000000000"
        };
        let opener = FixedOpener(st.clone());
        let opts = StoreWiringOpts::default();
        for (mode, pinned) in [(0u8, wrong_uid), (1u8, real_uid.as_str()), (2u8, real_uid.as_str())]
        {
            spy.uid_mode.store(mode, Ordering::SeqCst);
            spy.non_meta_reads.store(0, Ordering::SeqCst);
            spy.ensure_tables.store(0, Ordering::SeqCst);
            spy.commits.store(0, Ordering::SeqCst);
            let mut ephemeral = false;
            let mut ephemeral_dirs = Vec::new();
            let mut res_m = None;
            let mut oc = AttachmentOpenCtx {
                host: &opener,
                cfg_path: None,
                store_socket: None,
                sqlite_socket: None,
                opts: &opts,
                trust_p: None,
                fallback_p: Some("lead"),
                pre_role: None,
                role: None,
                ephemeral_inproc_memory: false,
                ephemeral: &mut ephemeral,
                ephemeral_dirs: &mut ephemeral_dirs,
                res_m: &mut res_m,
            };
            let mut att = StoreAttachment {
                alias: "team-a".into(),
                path: Some(":memory:".into()),
                principal: Some("alice--lead".into()),
                store_uid: Some(pinned.to_string()),
                ..Default::default()
            };
            assert!(wire_single_attachment(&mut att, &mut oc).is_err(), "mode={mode}");
            assert_eq!(res_m, None, "mode={mode}: must not seed res_m");
            assert_eq!(spy.non_meta_reads.load(Ordering::SeqCst), 0, "mode={mode}: no actor_get");
            assert_eq!(spy.ensure_tables.load(Ordering::SeqCst), 0, "mode={mode}: no DDL");
            assert_eq!(spy.commits.load(Ordering::SeqCst), 0, "mode={mode}: no commits");
        }

        // Read-only OrphanForkMonitor performs zero writes on Completed and NeedsReplay.
        spy.uid_mode.store(0, Ordering::SeqCst);
        crate::actors::actor_upsert(
            &st,
            &Caller::raw("human:alice"),
            ActorUpsertReq {
                id: Some("alice--lead-f-1".into()),
                meta: Some(json!({
                    crate::role_fork::META_FORK_WAKE_SEQ: 7,
                    crate::role_fork::META_LAST_TURN_STATUS: "completed",
                })),
                ..Default::default()
            },
        )
        .unwrap();
        spy.commits.store(0, Ordering::SeqCst);
        let rf = crate::role_fork::RoleForkCoordinator::new(Default::default());
        let stop = CancellationToken::new();
        for (seq, fp) in [(7u64, "alice--lead-f-1"), (8u64, "alice--lead-f-missing")] {
            spawn_orphan_fork_monitor(OrphanForkMonitor {
                store_alias: "team-a".into(),
                store: crate::test_store_host::wrap_test_store(st.clone()),
                principal: "alice--lead".into(),
                self_canon: "agent:alice--lead".into(),
                fork_principal: fp.into(),
                wake: StoreEvent {
                    seq,
                    created_at: 0,
                    actor: "human:bob".into(),
                    kind: crate::attention_cap::EVENT_WAKE_DELIVER.into(),
                    target: "agent:alice--lead".into(),
                    payload: json!({"target": "agent:alice--lead"}),
                    client_op_id: None,
                },
                is_followup: false,
                read_only: true,
                role_fork: rf.clone(),
                stop: stop.clone(),
            });
            let dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let mut finished = false;
            while std::time::Instant::now() < dl {
                if rf.claim_orphan_monitor("team-a", "agent:alice--lead", seq) {
                    finished = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(finished, "orphan monitor for seq={seq} did not finish");
            rf.finish_orphan_monitor("team-a", "agent:alice--lead", seq);
        }
        assert_eq!(spy.commits.load(Ordering::SeqCst), 0, "ro orphan monitor must not write");

        // Idle primary urgent wake.deliver gets WakeOrigin.urgent = true, while non-primary
        // ForkAwareWatcherSpec never emits interrupt (even for cancel) or shutdown.
        let run_once = |primary: bool, kind: &str, payload: Value| {
            let kind = kind.to_string();
            async move {
                let ws = in_memory_store();
                let mut filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
                    targets: vec!["agent:pm-1".into()],
                    ..Default::default()
                });
                filter.kinds = vec!["warmup".into(), kind.clone()];
                ws.emit_event(&Caller::new("human:alice"), "warmup", "agent:pm-1", Some(json!({})))
                    .unwrap();
                let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
                    alias: if primary { "personal" } else { "team-a" }.into(),
                    store: crate::test_store_host::wrap_test_store(ws.clone()),
                    principal: "pm-1".into(),
                    primary,
                    read_only: true,
                    origin_remote: false,
                    profile: if primary { StoreProfile::Personal } else { StoreProfile::Shared },
                    store_uid: None,
                    cfg: StoreWatcherConfig {
                        caller: Caller::new("pm-1"),
                        filter,
                        ..Default::default()
                    },
                    shutdown_targets: vec!["agent:pm-1".into()],
                    control_kinds: vec!["shutdown".into()],
                    cursor: None,
                    standing_reviewer_role: None,
                };
                let sink = EventQueue::default();
                let s = CancellationToken::new();
                let h = tokio::spawn(run_fork_aware_watcher(
                    spec,
                    RoleForkWatcherSlot::default(),
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(Mutex::new(PresenceTurnProgress::default())),
                    sink.clone(),
                    s.clone(),
                ));
                // Wait for the pre-seeded warmup event so the watcher's first catch-up tick has
                // deterministically sampled `boot` before emitting the live test event.
                let wdl = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while !sink.has_pending(|_| true) && std::time::Instant::now() < wdl {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                assert_eq!(sink.drain_where(|_| true).len(), 1, "warmup must be delivered");
                ws.emit_event(&Caller::new("human:alice"), &kind, "agent:pm-1", Some(payload))
                    .unwrap();
                let dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while !sink.has_pending(|_| true) && std::time::Instant::now() < dl {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                let out = sink.drain_where(|_| true);
                s.cancel();
                let _ = h.await;
                out
            }
        };
        let pri_urg = run_once(
            true,
            crate::attention_cap::EVENT_WAKE_DELIVER,
            json!({"target": "agent:pm-1", "urgent": true}),
        )
        .await;
        assert_eq!(pri_urg.len(), 1, "{pri_urg:?}");
        assert_eq!(pri_urg[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert!(impromptu_store::watcher::read_wake_origin(&pri_urg[0]).unwrap().urgent);

        let sec_cancel = run_once(false, "cancel", json!({"urgent": true})).await;
        assert_eq!(sec_cancel.len(), 1, "{sec_cancel:?}");
        assert_eq!(sec_cancel[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(sec_cancel[0].payload["turn"], json!(true));
        assert!(impromptu_store::watcher::read_wake_origin(&sec_cancel[0]).unwrap().urgent);

        let sec_shut = run_once(false, "shutdown", json!({"force": true})).await;
        assert_eq!(sec_shut.len(), 1, "{sec_shut:?}");
        assert_eq!(sec_shut[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(sec_shut[0].payload["turn"], json!(false));
    }

    #[tokio::test]
    async fn watcher_skips_fork_consumed_and_consumed_floor_across_non_wake_events() {
        use crate::activity::{
            EVENT_WORKER_ERROR, META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS,
        };
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::{EVENT_KIND_MESSAGE, EVENT_KIND_STEER};
        use crate::task_dispatch::EVENT_TASK_CIRCUIT_OPEN;
        use impromptu_store::watcher::build_mid_turn_preview_event;
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
            StoreReadResult, StoreSubscription, TableSchema,
        };
        use impromptu_store::MemoryBackend;

        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        configure_swarm_store(&store);
        let human = Caller::new("human:alice");
        actor_upsert(
            &store,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        // Emit events below `consumed_wake_seq` floor and events in `fork_consumed_seqs`, plus live
        // unconsumed events above both.
        let floor_msg = store
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "m-floor", "author": "human:alice", "body": "old"})),
            )
            .unwrap();
        let unacked_gap = store
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "m-gap", "author": "human:alice", "body": "gap"})),
            )
            .unwrap();
        let edge_put_res = store
            .commit_as(
                &human,
                &[],
                &[CommitOp::PutEdge {
                    actor: human.principal.clone(),
                    src: "m-fc".into(),
                    dst: Handle::Role("lead".into()),
                    kind: Some("about".into()),
                }],
            )
            .unwrap();
        let fc_edge_put = edge_put_res.events[0].clone();
        let edge_del_res = store
            .commit_as(
                &human,
                &[],
                &[CommitOp::DeleteEdge {
                    actor: human.principal.clone(),
                    src: "m-fc".into(),
                    dst: Handle::Role("lead".into()),
                    kind: Some("about".into()),
                }],
            )
            .unwrap();
        let fc_edge_del = edge_del_res.events[0].clone();
        let fc_msg_role = store
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:reviewer",
                Some(json!({
                    "message_id": "m-fc",
                    "author": "human:alice",
                    "body": "multi-role",
                    "to": ["role:reviewer", "role:lead"],
                })),
            )
            .unwrap();
        let fc_steer = store
            .emit_event(
                &human,
                EVENT_KIND_STEER,
                "role:lead",
                Some(json!({"kind": "steer", "target": "role:lead", "message": "already done"})),
            )
            .unwrap();
        let fc_err = store
            .emit_event(
                &Caller::new("worker-task-504"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({"principal": "worker-task-504", "error": "boom"})),
            )
            .unwrap();
        let fc_circuit = store
            .emit_event(
                &Caller::new("dispatcher"),
                EVENT_TASK_CIRCUIT_OPEN,
                "role:lead",
                Some(json!({"task_id": "task-504", "reason": "tripped"})),
            )
            .unwrap();
        let fc_wake_role = store
            .emit_event(
                &human,
                EVENT_WAKE_DELIVER,
                "role:lead",
                Some(json!({"target": "role:lead", "node_id": "m-fc"})),
            )
            .unwrap();
        let live_msg = store
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "m-live", "author": "human:alice", "body": "fresh"})),
            )
            .unwrap();

        crate::actors::actor_patch_meta(
            &store,
            &Caller::new("lead"),
            "lead",
            [
                (META_CONSUMED_WAKE_SEQ.into(), Some(json!(floor_msg.seq))),
                (
                    META_FORK_CONSUMED_SEQS.into(),
                    Some(json!([
                        fc_edge_put.seq,
                        fc_edge_del.seq,
                        fc_msg_role.seq,
                        fc_steer.seq,
                        fc_err.seq,
                        fc_circuit.seq,
                        fc_wake_role.seq,
                    ])),
                ),
            ],
            None,
        )
        .unwrap();

        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        // Every consumed event (floor or `fork_consumed_seqs`, including `role:*` targets and
        // mid-turn `steer` previews) must return `ForkSuppress::AckNow`.
        for (label, ev) in [
            ("floor_msg", wrap(&floor_msg)),
            ("fc_edge_put", wrap(&fc_edge_put)),
            ("fc_edge_del", wrap(&fc_edge_del)),
            ("fc_msg_role", wrap(&fc_msg_role)),
            ("fc_steer", wrap(&fc_steer)),
            ("fc_steer_preview", build_mid_turn_preview_event(&fc_steer, Some("personal"))),
            ("fc_err", wrap(&fc_err)),
            ("fc_circuit", wrap(&fc_circuit)),
            ("fc_wake_role", wrap(&fc_wake_role)),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &ev, &idle, 0, &stop)
                        .await,
                    ForkSuppress::AckNow
                ),
                "{label} must be AckNow"
            );
        }

        // Unconsumed gap and live events must still deliver.
        for (label, ev) in [("unacked_gap", wrap(&unacked_gap)), ("live_msg", wrap(&live_msg))] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &ev, &idle, 0, &stop)
                        .await,
                    ForkSuppress::Deliver { .. }
                ),
                "{label} must Deliver"
            );
        }

        // `EVENT_KIND_INTERRUPT`, control `shutdown`, `seq == 0`, missing actor, and transient
        // `actor_get` errors must all fail open (`Deliver`).
        let int_ev = Event::new(
            EVENT_KIND_INTERRUPT,
            json!({
                "seq": fc_steer.seq,
                "kind": fc_steer.kind,
                "target": fc_steer.target,
                "payload": fc_steer.payload,
            }),
        );
        assert!(matches!(
            should_suppress_for_fork(&spec, &slot, "agent:lead", &int_ev, &idle, 0, &stop).await,
            ForkSuppress::Deliver { .. }
        ));
        let shut_ev = Event::new(
            DEFAULT_STORE_EVENT_KIND,
            json!({"seq": floor_msg.seq, "kind": "shutdown", "target": "agent:lead", "payload": {}}),
        );
        assert!(matches!(
            should_suppress_for_fork(&spec, &slot, "agent:lead", &shut_ev, &idle, 0, &stop).await,
            ForkSuppress::Deliver { .. }
        ));
        let zero_ev = Event::new(
            DEFAULT_STORE_EVENT_KIND,
            json!({"seq": 0, "kind": EVENT_KIND_MESSAGE, "target": "role:lead", "payload": {}}),
        );
        assert!(matches!(
            should_suppress_for_fork(&spec, &slot, "agent:lead", &zero_ev, &idle, 0, &stop).await,
            ForkSuppress::Deliver { .. }
        ));
        let missing_spec = ForkAwareWatcherSpec { principal: "ghost".into(), ..spec.clone() };
        assert!(matches!(
            should_suppress_for_fork(
                &missing_spec,
                &slot,
                "agent:ghost",
                &wrap(&fc_msg_role),
                &idle,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));

        struct FailingReadBackend(MemoryBackend);
        impl StoreBackend for FailingReadBackend {
            fn read(&self, _q: StoreRead) -> Result<StoreReadResult, String> {
                Err("transient store read failure".into())
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.0.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.0.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.0.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.0.ensure_table(spec)
            }
        }
        let err_store = Store::from_backend(Arc::new(FailingReadBackend(MemoryBackend::default())));
        let err_spec = ForkAwareWatcherSpec { store: crate::test_store_host::wrap_test_store(err_store), ..spec };
        assert!(matches!(
            should_suppress_for_fork(
                &err_spec,
                &slot,
                "agent:lead",
                &wrap(&fc_msg_role),
                &idle,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));
    }

    #[tokio::test]
    async fn watcher_boot_replay_suppresses_superseded_worker_error_and_circuit_open_only() {
        use crate::activity::EVENT_WORKER_ERROR;
        use crate::task_dispatch::{EVENT_TASK_CIRCUIT_OPEN, TAG_CIRCUIT_OPEN, TAG_PARKED};
        use impromptu_core::state::NodePutReq;

        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        configure_swarm_store(&store);
        let admin = Caller::new("human:alice");
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let put_task = |id: &str, tags: Vec<&str>, body: Value| {
            store
                .node_put(
                    &admin,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(String::from).collect(),
                        body,
                        expected_version: None,
                    },
                )
                .unwrap()
        };

        // 1. Superseded `worker.error` events (done, archived, approved, replacement worker,
        //    newer circuit_reset_at_ms, and implicit task resolution from principal name).
        put_task("task-504", vec!["task", "status:done"], json!({"status": "done"}));
        let err_done_implicit = store
            .emit_event(
                &Caller::new("worker-task-504"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({"principal": "worker-task-504", "role": "worker", "error": "oom"})),
            )
            .unwrap();
        put_task("task-arch", vec!["task", "status:archived"], json!({"status": "archived"}));
        let err_archived = store
            .emit_event(
                &Caller::new("worker-task-arch"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({"principal": "worker-task-arch", "task_id": "task-arch", "error": "e"})),
            )
            .unwrap();
        put_task("task-appr", vec!["task", "status:approved"], json!({"status": "approved"}));
        let err_approved = store
            .emit_event(
                &Caller::new("worker-task-appr"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({"principal": "worker-task-appr", "task_id": "task-appr", "error": "e"})),
            )
            .unwrap();

        let err_replaced = store
            .emit_event(
                &Caller::new("worker-task-rep-a1"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({
                    "principal": "worker-task-rep-a1",
                    "role": "worker",
                    "task_id": "task-rep",
                    "error": "crashed",
                })),
            )
            .unwrap();
        put_task(
            "task-rep",
            vec!["task", "status:in_progress"],
            json!({"status": "in_progress", "dispatched_worker": "worker-task-rep-a2"}),
        );

        let err_reset = store
            .emit_event(
                &Caller::new("worker-task-rst-a1"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({"principal": "worker-task-rst-a1", "task_id": "task-rst", "error": "e"})),
            )
            .unwrap();
        put_task(
            "task-rst",
            vec!["task", "status:todo"],
            json!({"status": "todo", "circuit_reset_at_ms": err_reset.created_at + 10}),
        );

        // 2. Active `worker.error` events that MUST still deliver: same dispatched_worker, and
        //    reviewer error on an `in_review` task whose `dispatched_worker` is the implementer.
        put_task(
            "task-active",
            vec!["task", "status:in_progress"],
            json!({"status": "in_progress", "dispatched_worker": "worker-task-active-a1"}),
        );
        let err_active = store
            .emit_event(
                &Caller::new("worker-task-active-a1"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({
                    "principal": "worker-task-active-a1",
                    "role": "worker",
                    "task_id": "task-active",
                    "error": "still stuck",
                })),
            )
            .unwrap();
        put_task(
            "task-rev",
            vec!["task", "status:in_review"],
            json!({"status": "in_review", "dispatched_worker": "worker-task-rev-a1"}),
        );
        let err_reviewer = store
            .emit_event(
                &Caller::new("reviewer-task-rev-r1"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({
                    "principal": "reviewer-task-rev-r1",
                    "role": "reviewer",
                    "task_id": "task-rev",
                    "error": "review failed",
                })),
            )
            .unwrap();

        // 3. Superseded vs still-parked `task_dispatch.circuit_open`.
        let co_done = store
            .emit_event(
                &Caller::new("dispatcher"),
                EVENT_TASK_CIRCUIT_OPEN,
                "role:lead",
                Some(json!({"task_id": "task-504", "circuit_open": true})),
            )
            .unwrap();
        let co_reset = store
            .emit_event(
                &Caller::new("dispatcher"),
                EVENT_TASK_CIRCUIT_OPEN,
                "role:lead",
                Some(json!({"task_id": "task-co-rst", "circuit_open": true})),
            )
            .unwrap();
        put_task(
            "task-co-rst",
            vec!["task", "status:todo"],
            json!({"status": "todo", "circuit_reset_at_ms": co_reset.created_at + 10}),
        );
        let co_replaced = store
            .emit_event(
                &Caller::new("dispatcher"),
                EVENT_TASK_CIRCUIT_OPEN,
                "role:lead",
                Some(json!({"task_id": "task-co-rep", "circuit_open": true})),
            )
            .unwrap();
        put_task(
            "task-co-rep",
            vec!["task", "status:in_progress"],
            json!({"status": "in_progress", "dispatched_worker": "worker-task-co-rep-a2"}),
        );
        let co_still_parked = store
            .emit_event(
                &Caller::new("dispatcher"),
                EVENT_TASK_CIRCUIT_OPEN,
                "role:lead",
                Some(json!({"task_id": "task-parked", "circuit_open": true})),
            )
            .unwrap();
        put_task(
            "task-parked",
            vec!["task", "status:blocked", TAG_PARKED, TAG_CIRCUIT_OPEN],
            json!({
                "status": "blocked",
                "circuit_open": true,
                "circuit_reset_at_ms": co_still_parked.created_at.saturating_sub(100),
            }),
        );
        let co_ext_pause = store
            .emit_event(
                &Caller::new("dispatcher"),
                EVENT_TASK_CIRCUIT_OPEN,
                "role:lead",
                Some(json!({"source": "external_pause", "reason": "paused"})),
            )
            .unwrap();

        let boot_head = store.head_seq().unwrap();
        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        for (label, se) in [
            ("err_done_implicit", &err_done_implicit),
            ("err_archived", &err_archived),
            ("err_approved", &err_approved),
            ("err_replaced", &err_replaced),
            ("err_reset", &err_reset),
            ("co_done", &co_done),
            ("co_reset", &co_reset),
            ("co_replaced", &co_replaced),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::AckNow
                ),
                "{label} must be AckNow on boot replay"
            );
        }

        for (label, se) in [
            ("err_active", &err_active),
            ("err_reviewer", &err_reviewer),
            ("co_still_parked", &co_still_parked),
            ("co_ext_pause", &co_ext_pause),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::Deliver { .. }
                ),
                "{label} must Deliver on boot replay"
            );
        }

        // Live event (`seq > boot_head`, i.e. `boot_head = 0`) is NOT suppressed by boot staleness.
        assert!(matches!(
            should_suppress_for_fork(&spec, &slot, "agent:lead", &wrap(&err_done_implicit), &idle, 0, &stop)
                .await,
            ForkSuppress::Deliver { .. }
        ));
    }

    #[tokio::test]
    async fn watcher_boot_replay_companion_dedup_preserves_unpaired_and_unanswered() {
        use crate::activity::META_FORK_CONSUMED_SEQS;
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::{
            EDGE_KIND_ABOUT, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REPLIES_TO, EVENT_KIND_MESSAGE,
            EVENT_KIND_STEER,
        };
        use crate::waiting::EDGE_KIND_AWAITS;
        use impromptu_core::state::{CommitOp, Handle, NodePutReq};

        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        configure_swarm_store(&store);
        let human = Caller::new("human:alice");
        let lead = Caller::new("lead");
        actor_upsert(
            &store,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        // 1. Paired `edge.put(about)` + `message` + `wake.deliver`: raw companions suppressed,
        //    `wake.deliver` delivered.
        let paired_commit = store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-paired".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: human.principal.clone(),
                        body: json!({"author": "human:alice", "body": "paired hi"}),
                    },
                    CommitOp::PutEdge {
                        actor: human.principal.clone(),
                        src: "msg-paired".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: human.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({
                            "message_id": "msg-paired",
                            "author": "human:alice",
                            "body": "paired hi",
                            "to": ["role:lead"],
                        }),
                    },
                ],
            )
            .unwrap();
        let paired_put_seq = paired_commit.events[0].seq;
        let paired_edge = paired_commit.events[1].clone();
        let paired_msg = paired_commit.events[2].clone();
        let paired_wake = store
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "msg-paired",
                    "actor": "human:alice",
                    "source_seq": paired_put_seq,
                    "reason": "human_post",
                })),
            )
            .unwrap();

        // 2. Paired `edge.put(awaits)` + `wake.deliver`.
        let awaits_commit = store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("task-aw".into()),
                        tags: vec!["task".into(), "waiting:role:lead".into()],
                        owner: human.principal.clone(),
                        body: json!({"title": "needs lead"}),
                    },
                    CommitOp::PutEdge {
                        actor: human.principal.clone(),
                        src: "task-aw".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_AWAITS.into()),
                    },
                ],
            )
            .unwrap();
        let awaits_edge = awaits_commit.events[1].clone();
        let _awaits_wake = store
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "task-aw",
                    "source_seq": awaits_edge.seq,
                    "reason": "waiting",
                })),
            )
            .unwrap();

        // 3. Paired `steer` + `wake.deliver`.
        let paired_steer = store
            .emit_event(
                &human,
                EVENT_KIND_STEER,
                "agent:lead",
                Some(json!({"kind": "steer", "target": "agent:lead", "message": "focus"})),
            )
            .unwrap();
        let paired_steer_wake = store
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "agent:lead",
                    "actor": "human:alice",
                    "source_seq": paired_steer.seq,
                    "reason": "event:steer",
                })),
            )
            .unwrap();

        // 4. Unpaired `edge.put(about)`, unpaired `message`, unpaired `steer`, and unrelated
        //    `edge.put(assigned_to)` (even with a `wake.deliver` on the task) MUST all deliver.
        let orphan_commit = store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-orphan".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: human.principal.clone(),
                        body: json!({"author": "human:alice", "body": "standalone no wake"}),
                    },
                    CommitOp::PutEdge {
                        actor: human.principal.clone(),
                        src: "msg-orphan".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: human.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({
                            "message_id": "msg-orphan",
                            "author": "human:alice",
                            "body": "standalone no wake",
                        }),
                    },
                ],
            )
            .unwrap();
        let orphan_edge = orphan_commit.events[1].clone();
        let orphan_msg = orphan_commit.events[2].clone();
        let orphan_steer = store
            .emit_event(
                &human,
                EVENT_KIND_STEER,
                "agent:lead",
                Some(json!({"kind": "steer", "target": "agent:lead", "message": "standalone"})),
            )
            .unwrap();
        let assigned_edge = store
            .commit_as(
                &human,
                &[],
                &[CommitOp::PutEdge {
                    actor: human.principal.clone(),
                    src: "task-aw".into(),
                    dst: Handle::Agent("lead".into()),
                    kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                }],
            )
            .unwrap()
            .events
            .remove(0);

        // 5. Companion whose `node.put` seq is in `fork_consumed_seqs` (even without `wake.deliver`).
        let consumed_src_commit = store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-src-fc".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: human.principal.clone(),
                        body: json!({"author": "human:alice", "body": "fork handled node.put"}),
                    },
                    CommitOp::PutEdge {
                        actor: human.principal.clone(),
                        src: "msg-src-fc".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: human.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({
                            "message_id": "msg-src-fc",
                            "author": "human:alice",
                            "body": "fork handled node.put",
                        }),
                    },
                ],
            )
            .unwrap();
        let consumed_src_put_seq = consumed_src_commit.events[0].seq;
        let consumed_src_edge = consumed_src_commit.events[1].clone();
        let consumed_src_msg = consumed_src_commit.events[2].clone();
        crate::actors::actor_patch_meta(
            &store,
            &lead,
            "lead",
            [(META_FORK_CONSUMED_SEQS.into(), Some(json!([consumed_src_put_seq])))],
            None,
        )
        .unwrap();

        // 6. Already-answered human message (without `wake.deliver`) vs unanswered human message.
        let ans_commit = store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-answered".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: human.principal.clone(),
                        body: json!({"author": "human:alice", "body": "q?"}),
                    },
                    CommitOp::PutEdge {
                        actor: human.principal.clone(),
                        src: "msg-answered".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: human.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({
                            "message_id": "msg-answered",
                            "author": "human:alice",
                            "body": "q?",
                        }),
                    },
                ],
            )
            .unwrap();
        let ans_edge = ans_commit.events[1].clone();
        let ans_msg = ans_commit.events[2].clone();
        let reply_ts = ans_msg.created_at + 10;
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("reply-to-ans".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    body: json!({
                        "author": "agent:lead",
                        "body": "answered!",
                        "created_at": reply_ts,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "reply-to-ans".into(),
                    dst: Handle::Node("msg-answered".into()),
                    kind: Some(EDGE_KIND_REPLIES_TO.into()),
                }],
            )
            .unwrap();

        let boot_head = store.head_seq().unwrap();
        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        for (label, se) in [
            ("paired_edge", &paired_edge),
            ("paired_msg", &paired_msg),
            ("awaits_edge", &awaits_edge),
            ("paired_steer", &paired_steer),
            ("consumed_src_edge", &consumed_src_edge),
            ("consumed_src_msg", &consumed_src_msg),
            ("ans_edge", &ans_edge),
            ("ans_msg", &ans_msg),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::AckNow
                ),
                "{label} must be AckNow on boot replay"
            );
        }

        for (label, se) in [
            ("paired_wake", &paired_wake),
            ("paired_steer_wake", &paired_steer_wake),
            ("orphan_edge", &orphan_edge),
            ("orphan_msg", &orphan_msg),
            ("orphan_steer", &orphan_steer),
            ("assigned_edge", &assigned_edge),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::Deliver { .. }
                ),
                "{label} must Deliver on boot replay"
            );
        }

        // If the watcher does NOT subscribe to `wake.deliver`, paired raw `message`/`steer` must
        // still deliver (never rely on a `wake.deliver` that the watcher will not receive).
        let mut no_wake_spec = spec.clone();
        no_wake_spec.cfg.filter.kinds = vec![EVENT_KIND_MESSAGE.into(), EVENT_KIND_STEER.into()];
        assert!(matches!(
            should_suppress_for_fork(
                &no_wake_spec,
                &slot,
                "agent:lead",
                &wrap(&paired_msg),
                &idle,
                boot_head,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));
        assert!(matches!(
            should_suppress_for_fork(
                &no_wake_spec,
                &slot,
                "agent:lead",
                &wrap(&paired_steer),
                &idle,
                boot_head,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));
    }

    #[tokio::test]
    async fn watcher_fork_consumed_multi_store_isolation_and_interleaved_cursor_ordering() {
        use crate::activity::{META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS};
        use crate::edges::EVENT_KIND_MESSAGE;

        // 1. Multi-store isolation: `personal` consuming numeric `seq` must NEVER suppress `team-a`.
        let st_personal = in_memory_store();
        st_personal.seed_owner("human:alice").unwrap();
        let st_team_a = in_memory_store();
        st_team_a.seed_owner("human:alice").unwrap();
        configure_swarm_store(&st_personal);
        configure_swarm_store(&st_team_a);
        let human = Caller::new("human:alice");
        actor_upsert(
            &st_personal,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        actor_upsert(
            &st_team_a,
            &human,
            ActorUpsertReq {
                id: Some("alice--lead".into()),
                handles: vec!["agent:alice--lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        // Align `st_personal` head_seq with `st_team_a` (whose `alice--lead` upsert emits an
        // `owned_by` edge) so both stores produce the exact same numeric `seq`.
        while st_personal.head_seq().unwrap() < st_team_a.head_seq().unwrap() {
            st_personal.emit_event(&human, "noop", "human:alice", Some(json!({}))).unwrap();
        }
        let p_ev = st_personal
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "mp", "body": "p"})),
            )
            .unwrap();
        let a_ev = st_team_a
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "ma", "body": "a"})),
            )
            .unwrap();
        assert_eq!(p_ev.seq, a_ev.seq, "both stores start at identical numeric seq");

        crate::actors::actor_patch_meta(
            &st_personal,
            &Caller::new("lead"),
            "lead",
            [
                (META_CONSUMED_WAKE_SEQ.into(), Some(json!(p_ev.seq))),
                (META_FORK_CONSUMED_SEQS.into(), Some(json!([p_ev.seq]))),
            ],
            None,
        )
        .unwrap();

        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let mk = |alias: &str, st: &Store, principal: &str, primary: bool| ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: alias.into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: principal.into(),
            primary,
            read_only: false,
            origin_remote: false,
            profile: if primary { StoreProfile::Personal } else { StoreProfile::Shared },
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec![],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let p_spec = mk("personal", &st_personal, "lead", true);
        let a_spec = mk("team-a", &st_team_a, "alice--lead", false);
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };
        assert!(matches!(
            should_suppress_for_fork(&p_spec, &slot, "agent:lead", &wrap(&p_ev), &idle, 0, &stop)
                .await,
            ForkSuppress::AckNow
        ));
        assert!(matches!(
            should_suppress_for_fork(
                &a_spec,
                &slot,
                "agent:alice--lead",
                &wrap(&a_ev),
                &idle,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));

        // 2. End-to-end `run_fork_aware_watcher` + `DeferredWatcherCursor` ordering:
        //    already-consumed `m0_fc`, unconsumed `m1_live`, and already-consumed `m2_fc`
        //    must keep `watcher_cursors` and `consumed_wake_seq` < `m1_live.seq` until `m1_live`
        //    commits, then advance contiguously past `m2_fc.seq`.
        let st = in_memory_store();
        st.seed_owner("human:alice").unwrap();
        configure_swarm_store(&st);
        actor_upsert(
            &st,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let base = st.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&st, "lead", base).unwrap();

        let m0_fc = st
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "m0", "body": "already consumed before gap"})),
            )
            .unwrap();
        let m1_live = st
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "m1", "body": "unconsumed older wake"})),
            )
            .unwrap();
        let m2_fc = st
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "m2", "body": "already consumed newer wake"})),
            )
            .unwrap();
        crate::actors::actor_patch_meta(
            &st,
            &Caller::new("lead"),
            "lead",
            [(META_FORK_CONSUMED_SEQS.into(), Some(json!([m0_fc.seq, m2_fc.seq])))],
            None,
        )
        .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        let mut filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        });
        filter.kinds = vec![EVENT_KIND_MESSAGE.into()];
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter,
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks {
                    deferred: Some(Arc::clone(&cursor)),
                    read_only: false,
                })),
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: None,
        };
        let sink = EventQueue::default();
        let wstop = CancellationToken::new();
        let handle = tokio::spawn(run_fork_aware_watcher(
            spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            sink.clone(),
            wstop.clone(),
        ));
        let dl = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !sink.has_pending(|_| true) && std::time::Instant::now() < dl {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let delivered = sink.drain_where(|_| true);
        let delivered_seqs: Vec<u64> = delivered
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(
            delivered_seqs,
            vec![m1_live.seq],
            "only unconsumed m1 must be delivered; m0/m2 must be AckNow"
        );
        // Contiguous cursor advances past `m0_fc` (`m1_live.seq - 1`), NOT past unacked `m1_live`.
        assert_eq!(
            crate::edges::watcher_cursor_get(&st, "lead").unwrap(),
            Some(m1_live.seq - 1),
            "cursor must advance past m0_fc but stop before unacked m1_live"
        );
        let mid_actor = actor_get(&st, "lead").unwrap().unwrap();
        assert_eq!(
            mid_actor.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64),
            Some(m1_live.seq - 1),
            "consumed_wake_seq must not jump past unacked m1_live"
        );

        // Once `m1_live` completes, cursor advances contiguously past `m2_fc` too.
        assert!(cursor.mark_delivered(m1_live.seq));
        cursor.commit_turn(&st, "lead").unwrap();
        let after_commit = crate::edges::watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0);
        assert!(
            after_commit >= m2_fc.seq,
            "cursor ({after_commit}) must advance past m2_fc ({}) once m1_live commits",
            m2_fc.seq
        );
        wstop.cancel();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn watcher_boot_replay_preserves_unconsumed_task_promoted_and_suppresses_consumed() {
        use crate::activity::{META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS};
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use impromptu_core::state::NodePutReq;

        let st = in_memory_store();
        st.seed_owner("human:alice").unwrap();
        configure_swarm_store(&st);
        let human = Caller::new("human:alice");
        actor_upsert(
            &st,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let put_task = |store: &Store, id: &str, tags: Vec<&str>, body: Value| {
            store
                .node_put(
                    &human,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(String::from).collect(),
                        body,
                        expected_version: None,
                    },
                )
                .unwrap()
        };
        put_task(&st, "task-prom-done", vec!["task", "status:done"], json!({"status": "done"}));
        put_task(
            &st,
            "task-prom-arch",
            vec!["task", "status:archived"],
            json!({"status": "archived"}),
        );

        let w_prom_unconsumed = st
            .emit_event(
                &Caller::store(),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "event:task.promoted",
                    "urgent": false,
                    "node_id": "task-prom-done",
                    "actor": "store",
                    "summary": "task promoted: task-prom-done",
                })),
            )
            .unwrap();
        let w_prom_coalesced = st
            .emit_event(
                &Caller::store(),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "coalesced",
                    "urgent": false,
                    "node_id": "task-prom-done",
                    "actor": "store",
                    "items": [
                        {
                            "reason": "task_approved",
                            "node_id": "task-prom-done",
                            "actor": "store",
                        },
                        {
                            "reason": "event:task.promoted",
                            "node_id": "task-prom-done",
                            "actor": "store",
                        },
                    ],
                })),
            )
            .unwrap();
        let w_appr_stale = st
            .emit_event(
                &Caller::store(),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": false,
                    "node_id": "task-prom-done",
                    "actor": "store",
                    "summary": "task_approved: task-prom-done",
                })),
            )
            .unwrap();
        let w_prom_archived = st
            .emit_event(
                &Caller::store(),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "event:task.promoted",
                    "urgent": false,
                    "node_id": "task-prom-arch",
                    "actor": "store",
                    "summary": "task promoted: task-prom-arch",
                })),
            )
            .unwrap();
        let w_prom_floor = st
            .emit_event(
                &Caller::store(),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "event:task.promoted",
                    "urgent": false,
                    "node_id": "task-prom-done",
                    "actor": "human:owner",
                    "summary": "task promoted: task-prom-done",
                })),
            )
            .unwrap();
        let boot_head = st.head_seq().unwrap();

        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        // Unconsumed `event:task.promoted` (single and coalesced) MUST deliver on boot replay even
        // though `task-prom-done` is already `status:done`; stale `task_approved` and archived-task
        // `event:task.promoted` MUST be suppressed (`AckNow`).
        for (label, se) in [
            ("w_prom_unconsumed", &w_prom_unconsumed),
            ("w_prom_coalesced", &w_prom_coalesced),
            ("w_prom_floor_before_consume", &w_prom_floor),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::Deliver { .. }
                ),
                "{label} must Deliver on boot replay"
            );
        }
        for (label, se) in [("w_appr_stale", &w_appr_stale), ("w_prom_archived", &w_prom_archived)] {
            assert!(
                matches!(
                    should_suppress_for_fork(&spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::AckNow
                ),
                "{label} must be AckNow on boot replay"
            );
        }

        // Consuming via `fork_consumed_seqs` or `consumed_wake_seq` suppresses replay (`AckNow`).
        crate::actors::actor_patch_meta(
            &st,
            &Caller::new("lead"),
            "lead",
            [(META_FORK_CONSUMED_SEQS.into(), Some(json!([w_prom_unconsumed.seq])))],
            None,
        )
        .unwrap();
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &wrap(&w_prom_unconsumed),
                &idle,
                boot_head,
                &stop,
            )
            .await,
            ForkSuppress::AckNow
        ));

        crate::actors::actor_patch_meta(
            &st,
            &Caller::new("lead"),
            "lead",
            [(META_CONSUMED_WAKE_SEQ.into(), Some(json!(w_prom_floor.seq)))],
            None,
        )
        .unwrap();
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &wrap(&w_prom_floor),
                &idle,
                boot_head,
                &stop,
            )
            .await,
            ForkSuppress::AckNow
        ));

        // Multi-store isolation: consuming `w_prom_floor.seq` on `personal` must never suppress
        // an unconsumed `event:task.promoted` at the same numeric `seq` on `team-a`.
        let st_team = in_memory_store();
        st_team.seed_owner("human:alice").unwrap();
        configure_swarm_store(&st_team);
        actor_upsert(
            &st_team,
            &human,
            ActorUpsertReq {
                id: Some("alice--lead".into()),
                handles: vec!["agent:alice--lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        put_task(&st_team, "task-team-done", vec!["task", "status:done"], json!({"status": "done"}));
        while st_team.head_seq().unwrap() + 1 < w_prom_floor.seq {
            st_team.emit_event(&human, "noop", "human:alice", Some(json!({}))).unwrap();
        }
        let w_team_prom = st_team
            .emit_event(
                &Caller::store(),
                EVENT_WAKE_DELIVER,
                "agent:alice--lead",
                Some(json!({
                    "target": "agent:alice--lead",
                    "reason": "event:task.promoted",
                    "urgent": false,
                    "node_id": "task-team-done",
                    "actor": "store",
                    "summary": "task promoted: task-team-done",
                })),
            )
            .unwrap();
        assert_eq!(w_team_prom.seq, w_prom_floor.seq);
        let team_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "team-a".into(),
            store: crate::test_store_host::wrap_test_store(st_team.clone()),
            principal: "alice--lead".into(),
            primary: false,
            profile: StoreProfile::Shared,
            ..spec
        };
        assert!(matches!(
            should_suppress_for_fork(
                &team_spec,
                &slot,
                "agent:alice--lead",
                &wrap(&w_team_prom),
                &idle,
                st_team.head_seq().unwrap(),
                &stop,
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));
    }

    #[tokio::test]
    async fn watcher_live_same_batch_deduplicates_triple_wake_idle_and_mid_turn() {
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::{EDGE_KIND_ABOUT, EVENT_KIND_MESSAGE, EVENT_KIND_STEER};
        use crate::waiting::EDGE_KIND_AWAITS;
        use impromptu_core::state::{CommitOp, Handle};
        use std::time::{Duration, Instant};

        for (mode_label, is_mid_turn) in [("idle", false), ("mid_turn", true)] {
            let st = in_memory_store();
            st.seed_owner("human:alice").unwrap();
            configure_swarm_store(&st);
            let worker = Caller::new("worker-1");
            actor_upsert(
                &st,
                &Caller::new("human:alice"),
                ActorUpsertReq {
                    id: Some("lead".into()),
                    handles: vec!["agent:lead".into(), "role:lead".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            let base = st.head_seq().unwrap();
            crate::edges::watcher_cursor_set(&st, "lead", base).unwrap();
            // Seed a pre-boot warmup event so the watcher deterministically completes boot catch-up.
            let warmup = st
                .emit_event(&worker, "warmup", "agent:lead", Some(json!({"text": "boot"})))
                .unwrap();

            let cursor = Arc::new(DeferredWatcherCursor::default());
            let filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
                targets: vec!["agent:lead".into(), "role:lead".into()],
                exclude_actor: Some("lead".into()),
                ..Default::default()
            });
            let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
                alias: "personal".into(),
                store: crate::test_store_host::wrap_test_store(st.clone()),
                principal: "lead".into(),
                primary: true,
                read_only: false,
                origin_remote: false,
                profile: StoreProfile::Personal,
                store_uid: None,
                cfg: StoreWatcherConfig {
                    caller: Caller::new("lead"),
                    filter,
                    turn: true,
                    hooks: Some(Arc::new(AgentWatcherHooks {
                        deferred: Some(Arc::clone(&cursor)),
                        read_only: false,
                    })),
                    ..Default::default()
                },
                shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
                control_kinds: vec!["shutdown".into()],
                cursor: Some(Arc::clone(&cursor)),
                standing_reviewer_role: None,
            };
            let turn_active = Arc::new(AtomicBool::new(false));
            let progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
            let sink = EventQueue::default();
            let wstop = CancellationToken::new();
            let handle = tokio::spawn(run_fork_aware_watcher(
                spec,
                RoleForkWatcherSlot::default(),
                Arc::clone(&turn_active),
                Arc::clone(&progress),
                sink.clone(),
                wstop.clone(),
            ));

            let dl = Instant::now() + Duration::from_secs(2);
            while !sink.has_pending(|_| true) && Instant::now() < dl {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let boot_evs = sink.drain_where(|_| true);
            assert_eq!(boot_evs.len(), 1, "{mode_label}: warmup must arrive");
            assert!(cursor.mark_delivered(warmup.seq));
            cursor.commit_turn(&st, "lead").unwrap();

            if is_mid_turn {
                lock_or_recover(&progress).start_turn(Some("personal".into()), None);
                turn_active.store(true, Ordering::Release);
            }

            // Emit live triple-wake (`edge.put(about)` + `message` + `wake.deliver`), plus paired
            // `edge.put(awaits)` + `wake.deliver` and paired `steer` + `wake.deliver`.
            let start = Instant::now();
            let reply_commit = st
                .commit_as(
                    &worker,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some("msg-live-1".into()),
                            tags: vec!["message".into(), "channel:main".into()],
                            owner: worker.principal.clone(),
                            body: json!({"author": "agent:worker-1", "body": "handoff"}),
                        },
                        CommitOp::PutEdge {
                            actor: worker.principal.clone(),
                            src: "msg-live-1".into(),
                            dst: Handle::Role("lead".into()),
                            kind: Some(EDGE_KIND_ABOUT.into()),
                        },
                        CommitOp::EmitEvent {
                            kind: EVENT_KIND_MESSAGE.into(),
                            actor: worker.principal.clone(),
                            target: "role:lead".into(),
                            payload: json!({
                                "message_id": "msg-live-1",
                                "author": "agent:worker-1",
                                "body": "handoff",
                                "to": ["role:lead"],
                                "handles": ["role:lead"],
                            }),
                        },
                    ],
                )
                .unwrap();
            let msg_seq = reply_commit.events[2].seq;
            let wake_msg = st
                .emit_event(
                    &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "node_id": "msg-live-1",
                        "actor": "agent:worker-1",
                        "source_seq": msg_seq,
                        "reason": "event:message",
                    })),
                )
                .unwrap();

            let awaits_commit = st
                .commit_as(
                    &worker,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some("task-live-aw".into()),
                            tags: vec!["task".into(), "waiting:role:lead".into()],
                            owner: worker.principal.clone(),
                            body: json!({"title": "needs decision"}),
                        },
                        CommitOp::PutEdge {
                            actor: worker.principal.clone(),
                            src: "task-live-aw".into(),
                            dst: Handle::Role("lead".into()),
                            kind: Some(EDGE_KIND_AWAITS.into()),
                        },
                    ],
                )
                .unwrap();
            let awaits_seq = awaits_commit.events[1].seq;
            let wake_awaits = st
                .emit_event(
                    &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "node_id": "task-live-aw",
                        "actor": "agent:worker-1",
                        "source_seq": awaits_seq,
                        "reason": "waiting",
                    })),
                )
                .unwrap();

            let raw_steer = st
                .emit_event(
                    &worker,
                    EVENT_KIND_STEER,
                    "agent:lead",
                    Some(json!({"kind": "steer", "target": "agent:lead", "message": "ping"})),
                )
                .unwrap();
            let wake_steer = st
                .emit_event(
                    &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(json!({
                        "target": "agent:lead",
                        "node_id": "agent:lead",
                        "actor": "agent:worker-1",
                        "source_seq": raw_steer.seq,
                        "reason": "event:steer",
                    })),
                )
                .unwrap();

            let mut got = Vec::new();
            let dl = Instant::now() + Duration::from_secs(2);
            while got.len() < 3 && Instant::now() < dl {
                got.extend(sink.drain_where(|_| true));
                if got.len() < 3 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            let elapsed = start.elapsed();
            tokio::time::sleep(Duration::from_millis(40)).await;
            got.extend(sink.drain_where(|_| true));

            let got_seqs: Vec<u64> = got
                .iter()
                .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
                .collect();
            let got_inner_kinds: Vec<&str> = got
                .iter()
                .filter_map(|e| e.payload.get("kind").and_then(Value::as_str))
                .collect();
            assert_eq!(
                got_seqs,
                vec![wake_msg.seq, wake_awaits.seq, wake_steer.seq],
                "{mode_label}: only wake.deliver events must emit; got kinds={got_inner_kinds:?}"
            );
            assert!(
                elapsed < Duration::from_millis(120),
                "{mode_label}: same-batch dedup must not wait on grace timer (elapsed={elapsed:?})"
            );
            if is_mid_turn {
                assert!(
                    got.iter().all(|e| e.kind == STEER_EVENT_KIND),
                    "{mode_label}: mid-turn events must remain steer previews"
                );
            } else {
                assert!(
                    got.iter().all(|e| e.kind == DEFAULT_STORE_EVENT_KIND),
                    "{mode_label}: idle events must remain store.event"
                );
            }
            // Cursor must advance past raw companions (`msg_seq`) without jumping past `wake_msg`.
            let cur_before = crate::edges::watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0);
            assert!(
                cur_before >= msg_seq && cur_before < wake_msg.seq,
                "{mode_label}: cursor ({cur_before}) must stop strictly before undelivered wake_msg ({})",
                wake_msg.seq
            );

            wstop.cancel();
            let _ = handle.await;
        }
    }

    #[tokio::test]
    async fn watcher_live_split_batch_grace_late_wake_lru_and_unpaired_delivery() {
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::{EDGE_KIND_ABOUT, EVENT_KIND_MESSAGE};
        use impromptu_core::state::{CommitOp, Handle};
        use std::time::{Duration, Instant};

        let st = in_memory_store();
        st.seed_owner("human:alice").unwrap();
        configure_swarm_store(&st);
        let worker = Caller::new("worker-1");
        let human = Caller::new("human:alice");
        actor_upsert(
            &st,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let base = st.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&st, "lead", base).unwrap();
        let warmup = st
            .emit_event(&worker, "warmup", "agent:lead", Some(json!({"text": "boot"})))
            .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        let filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into(), "role:lead".into()],
            exclude_actor: Some("lead".into()),
            ..Default::default()
        });
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter,
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks {
                    deferred: Some(Arc::clone(&cursor)),
                    read_only: false,
                })),
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: None,
        };
        let sink = EventQueue::default();
        let wstop = CancellationToken::new();
        let handle = tokio::spawn(run_fork_aware_watcher(
            spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            sink.clone(),
            wstop.clone(),
        ));

        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(sink.drain_where(|_| true).len(), 1);
        assert!(cursor.mark_delivered(warmup.seq));
        cursor.commit_turn(&st, "lead").unwrap();

        // 1. Split-batch within grace: `edge.put(about)` + `message` arrive first, `wake.deliver`
        //    arrives 45 ms later -> ONLY `wake.deliver` delivers.
        let c1 = st
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-split-1".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: worker.principal.clone(),
                        body: json!({"author": "agent:worker-1", "body": "within grace"}),
                    },
                    CommitOp::PutEdge {
                        actor: worker.principal.clone(),
                        src: "msg-split-1".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: worker.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({
                            "message_id": "msg-split-1",
                            "author": "agent:worker-1",
                            "body": "within grace",
                            "handles": ["role:lead"],
                        }),
                    },
                ],
            )
            .unwrap();
        let m1_seq = c1.events[2].seq;
        tokio::time::sleep(Duration::from_millis(45)).await;
        assert!(
            !sink.has_pending(|_| true),
            "raw message must still be held during grace window"
        );
        let w1 = st
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "msg-split-1",
                    "actor": "agent:worker-1",
                    "source_seq": m1_seq,
                    "reason": "event:message",
                })),
            )
            .unwrap();
        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let out1: Vec<u64> = sink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(out1, vec![w1.seq], "split-batch within grace must emit only wake.deliver");
        assert!(cursor.mark_delivered(w1.seq));
        cursor.commit_turn(&st, "lead").unwrap();

        // 2. Split-batch PAST grace + late single-item non-urgent `wake.deliver`:
        //    `edge.put(about)` collapses into `message`, `message` delivers on grace expiry, and
        //    late `wake.deliver` covering only that message is suppressed (`AckNow`).
        let c2 = st
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-late-1".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: worker.principal.clone(),
                        body: json!({"author": "agent:worker-1", "body": "late wake"}),
                    },
                    CommitOp::PutEdge {
                        actor: worker.principal.clone(),
                        src: "msg-late-1".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: worker.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({
                            "message_id": "msg-late-1",
                            "author": "agent:worker-1",
                            "body": "late wake",
                            "handles": ["role:lead"],
                        }),
                    },
                ],
            )
            .unwrap();
        let m2_put_seq = c2.events[0].seq;
        let m2_seq = c2.events[2].seq;
        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let out2: Vec<u64> = sink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(
            out2,
            vec![m2_seq],
            "unpaired message must deliver after grace and collapse its edge.put(about)"
        );
        assert!(cursor.mark_delivered(m2_seq));
        cursor.commit_turn(&st, "lead").unwrap();

        let w2_late = st
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "msg-late-1",
                    "actor": "agent:worker-1",
                    "source_seq": m2_put_seq,
                    "reason": "event:message",
                    "items": [{
                        "node_id": "msg-late-1",
                        "actor": "agent:worker-1",
                        "source_seq": m2_put_seq,
                        "reason": "event:message",
                    }],
                })),
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            sink.drain_where(|_| true).is_empty(),
            "late non-urgent wake.deliver whose items were all delivered must be suppressed"
        );
        assert!(
            crate::edges::watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0) >= w2_late.seq,
            "suppressed late wake.deliver must advance cursor"
        );

        // 3. Coalesced late `wake.deliver` carrying ONE already-delivered item AND ONE new item
        //    MUST still deliver!
        let w2_coalesced = st
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "msg-late-1",
                    "actor": "agent:worker-1",
                    "reason": "coalesced",
                    "items": [
                        {
                            "node_id": "msg-late-1",
                            "actor": "agent:worker-1",
                            "source_seq": m2_seq,
                            "reason": "event:message",
                        },
                        {
                            "node_id": "msg-brand-new",
                            "actor": "agent:worker-1",
                            "source_seq": w2_late.seq + 50,
                            "reason": "event:message",
                        },
                    ],
                })),
            )
            .unwrap();
        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let out3: Vec<u64> = sink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(
            out3,
            vec![w2_coalesced.seq],
            "coalesced wake.deliver carrying a new item must deliver"
        );
        assert!(cursor.mark_delivered(w2_coalesced.seq));
        cursor.commit_turn(&st, "lead").unwrap();

        // 4. Late urgent / higher-priority human `wake.deliver` for an already-delivered raw
        //    message MUST still deliver!
        let w2_urg = st
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "msg-late-1",
                    "actor": "agent:worker-1",
                    "source_seq": m2_seq,
                    "urgent": true,
                    "reason": "event:message",
                })),
            )
            .unwrap();
        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let out4: Vec<u64> = sink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(out4, vec![w2_urg.seq], "late urgent wake.deliver must still deliver");

        // 5. Standalone `edge.put(about)` with no same-commit `message` and no `wake.deliver`
        //    still delivers after grace.
        let solo_edge = st
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutEdge {
                    actor: worker.principal.clone(),
                    src: "msg-solo-edge".into(),
                    dst: Handle::Role("lead".into()),
                    kind: Some(EDGE_KIND_ABOUT.into()),
                }],
            )
            .unwrap()
            .events
            .remove(0);
        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let out5: Vec<u64> = sink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(out5, vec![solo_edge.seq], "standalone edge.put(about) must deliver after grace");

        wstop.cancel();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn watcher_live_filter_guards_zero_delay_urgent_control_and_stop_safety() {
        use crate::activity::EVENT_WORKER_ERROR;
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::{EDGE_KIND_ABOUT, EDGE_KIND_ASSIGNED_TO, EVENT_KIND_MESSAGE};
        use crate::task_dispatch::EVENT_TASK_CIRCUIT_OPEN;
        use impromptu_core::state::{CommitOp, Handle, NodePutReq};
        use impromptu_store::TagPredicate;
        use std::time::{Duration, Instant};

        let st = in_memory_store();
        st.seed_owner("human:alice").unwrap();
        configure_swarm_store(&st);
        let worker = Caller::new("worker-1");
        let human = Caller::new("human:alice");
        actor_upsert(
            &st,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        // 1. Tightened `watcher_receives_wake_deliver` guards (`mentions`, `tags`, `kinds` prefix).
        let mk_spec = |filter: impromptu_store::StoreWatchFilter| ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        assert!(watcher_receives_wake_deliver(
            &mk_spec(impromptu_store::StoreWatchFilter::default()),
            "agent:lead"
        ));
        assert!(watcher_receives_wake_deliver(
            &mk_spec(impromptu_store::StoreWatchFilter {
                kinds: vec!["wake.".into()],
                ..Default::default()
            }),
            "agent:lead"
        ));
        assert!(!watcher_receives_wake_deliver(
            &mk_spec(impromptu_store::StoreWatchFilter {
                mentions: vec!["@lead".into()],
                ..Default::default()
            }),
            "agent:lead"
        ));
        assert!(!watcher_receives_wake_deliver(
            &mk_spec(impromptu_store::StoreWatchFilter {
                tags: TagPredicate { all: vec!["urgent".into()], ..Default::default() },
                ..Default::default()
            }),
            "agent:lead"
        ));
        assert!(!watcher_receives_wake_deliver(
            &mk_spec(impromptu_store::StoreWatchFilter {
                kinds: vec![EVENT_KIND_MESSAGE.into()],
                ..Default::default()
            }),
            "agent:lead"
        ));

        // 2. Zero delay on urgent / control / worker.error / circuit_open / unrelated edge.put
        //    while another companion is held in the grace queue, plus `stop` leaving held unacked.
        st.node_put(
            &human,
            NodePutReq {
                id: Some("task-done-live".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({"status": "done"}),
                expected_version: None,
            },
        )
        .unwrap();
        let base = st.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&st, "lead", base).unwrap();
        let warmup = st
            .emit_event(&worker, "warmup", "agent:lead", Some(json!({"text": "boot"})))
            .unwrap();
        let cursor = Arc::new(DeferredWatcherCursor::default());
        let filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into(), "role:lead".into()],
            exclude_actor: Some("lead".into()),
            ..Default::default()
        });
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter,
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks {
                    deferred: Some(Arc::clone(&cursor)),
                    read_only: false,
                })),
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: None,
        };
        let sink = EventQueue::default();
        let wstop = CancellationToken::new();
        let handle = tokio::spawn(run_fork_aware_watcher(
            spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            sink.clone(),
            wstop.clone(),
        ));
        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(sink.drain_where(|_| true).len(), 1);
        assert!(cursor.mark_delivered(warmup.seq));
        cursor.commit_turn(&st, "lead").unwrap();

        // Emit a non-urgent live message (will be held in grace queue).
        let held_msg = st
            .emit_event(
                &worker,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "msg-held", "author": "agent:worker-1", "body": "hold"})),
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(!sink.has_pending(|_| true), "held_msg must be held in grace queue");

        // Now emit urgent message, live worker.error on done task, live circuit_open on done task,
        // unrelated edge.put(assigned_to), and control shutdown -> ALL must bypass the held timer!
        let bypass_start = Instant::now();
        let urg_msg = st
            .emit_event(
                &worker,
                EVENT_KIND_MESSAGE,
                "agent:lead",
                Some(json!({
                    "message_id": "msg-urg",
                    "author": "agent:worker-1",
                    "body": "urgent",
                    "urgent": true,
                })),
            )
            .unwrap();
        let live_err = st
            .emit_event(
                &Caller::new("worker-task-done-live"),
                EVENT_WORKER_ERROR,
                "role:lead",
                Some(json!({
                    "task_id": "task-done-live",
                    "principal": "worker-task-done-live",
                    "error": "boom",
                })),
            )
            .unwrap();
        let live_circuit = st
            .emit_event(
                &Caller::new("dispatcher"),
                EVENT_TASK_CIRCUIT_OPEN,
                "role:lead",
                Some(json!({"task_id": "task-done-live", "reason": "tripped"})),
            )
            .unwrap();
        let assigned = st
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutEdge {
                    actor: worker.principal.clone(),
                    src: "task-done-live".into(),
                    dst: Handle::Agent("lead".into()),
                    kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                }],
            )
            .unwrap()
            .events
            .remove(0);
        let live_wake = st
            .emit_event(
                &Caller::raw(impromptu_core::state::STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({"target": "agent:lead", "node_id": "other", "reason": "ping"})),
            )
            .unwrap();
        let shut = st
            .emit_event(&human, "shutdown", "agent:lead", Some(json!({"force": false})))
            .unwrap();

        let expected = [
            urg_msg.seq,
            live_err.seq,
            live_circuit.seq,
            assigned.seq,
            live_wake.seq,
            shut.seq,
        ];
        let mut got_bypass = Vec::new();
        let dl = Instant::now() + Duration::from_secs(2);
        while got_bypass.len() < expected.len() && Instant::now() < dl {
            for e in sink.drain_where(|_| true) {
                if let Some(s) = e.payload.get("seq").and_then(Value::as_u64) {
                    got_bypass.push(s);
                }
            }
            if got_bypass.len() < expected.len() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        let bypass_elapsed = bypass_start.elapsed();
        for exp in expected {
            assert!(
                got_bypass.contains(&exp),
                "bypass event seq={exp} must deliver promptly (got={got_bypass:?})"
            );
        }
        assert!(
            !got_bypass.contains(&held_msg.seq),
            "held_msg must still be held while bypass events delivered in {bypass_elapsed:?}"
        );
        assert!(
            bypass_elapsed < Duration::from_millis(100),
            "bypass events must not wait on held grace timer (elapsed={bypass_elapsed:?})"
        );

        // Cancel `stop` while `held_msg` is STILL held -> must exit promptly without acking it!
        let stop_start = Instant::now();
        wstop.cancel();
        let _ = handle.await;
        assert!(
            stop_start.elapsed() < Duration::from_millis(100),
            "stop must cancel grace wait promptly"
        );
        let final_cur = crate::edges::watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0);
        assert!(
            final_cur < held_msg.seq,
            "cursor ({final_cur}) must NOT advance past unacked held_msg ({}) on stop",
            held_msg.seq
        );

        // 3. Filtered watcher with `mentions` set delivers raw `edge.put(about)` + `message` with
        //    0 ms grace delay and never drops either.
        let st_filt = in_memory_store();
        configure_swarm_store(&st_filt);
        let mut filt = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["role:lead".into()],
            mentions: vec!["@lead".into()],
            ..Default::default()
        });
        filt.kinds = vec![EVENT_KIND_MESSAGE.into()];
        let filt_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st_filt.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: filt,
                turn: true,
                hooks: None,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let fsink = EventQueue::default();
        let fstop = CancellationToken::new();
        let fhandle = tokio::spawn(run_fork_aware_watcher(
            filt_spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            fsink.clone(),
            fstop.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let fstart = Instant::now();
        let fmsg = st_filt
            .emit_event(
                &worker,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({"message_id": "m-filt", "body": "hi @lead"})),
            )
            .unwrap();
        let dl = Instant::now() + Duration::from_secs(2);
        while !fsink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let felapsed = fstart.elapsed();
        let fgot: Vec<u64> = fsink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(fgot, vec![fmsg.seq]);
        assert!(
            felapsed < Duration::from_millis(100),
            "mentions-filtered watcher must deliver raw message with 0 ms grace delay ({felapsed:?})"
        );
        fstop.cancel();
        let _ = fhandle.await;

        // 4. `edge.put(about)` is NOT collapsed into a same-commit `message` when `filter.kinds`
        //    excludes `message`.
        let st_edge = in_memory_store();
        configure_swarm_store(&st_edge);
        let edge_only_filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["role:lead".into()],
            kinds: vec!["edge.put".into()],
            ..Default::default()
        });
        let edge_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st_edge.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: edge_only_filter,
                turn: true,
                hooks: None,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let esink = EventQueue::default();
        let estop = CancellationToken::new();
        let ehandle = tokio::spawn(run_fork_aware_watcher(
            edge_spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            esink.clone(),
            estop.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let ec = st_edge
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::PutEdge {
                        actor: worker.principal.clone(),
                        src: "m-edge-only".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: worker.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({"message_id": "m-edge-only", "body": "ignored by filter"}),
                    },
                ],
            )
            .unwrap();
        let dl = Instant::now() + Duration::from_secs(2);
        while !esink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let egot: Vec<u64> = esink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(
            egot,
            vec![ec.events[0].seq],
            "edge.put(about) must deliver when watcher filter excludes message"
        );
        estop.cancel();
        let _ = ehandle.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watcher_live_dedup_preserves_role_fork_hot_path_io_and_read_only_no_ack() {
        use crate::activity::{META_ACTIVE_NODE, META_ACTIVE_THREAD, META_ACTIVE_TURN};
        use crate::actor_bridge::ActorBridgeConfig;
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::{EDGE_KIND_ABOUT, EVENT_KIND_MESSAGE};
        use crate::role_fork::{
            record_actor_turn_checkpoint, RoleForkConfig, RoleForkPolicy, TurnCheckpoint,
        };
        use crate::spawn::{Spawn, SpawnConfig};
        use impromptu_core::Plugin;
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, NodePutReq, Precondition, StoreBackend,
            StoreRead, StoreReadResult, StoreSubscription, TableSchema, STORE_PRINCIPAL,
        };
        use impromptu_store::MemoryBackend;
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        // 1. Hot-path I/O + `read_only` no-ack: when `edge.put(about)` + `message` + `wake.deliver`
        //    arrive in one drained batch on a `read_only` watcher, `run_fork_aware_watcher` does 0
        //    extra `EventsSince` companion scans and 0 cursor commits.
        struct IoCountingBackend {
            inner: MemoryBackend,
            events_since_reads: Arc<AtomicUsize>,
            commits: Arc<AtomicUsize>,
        }
        impl StoreBackend for IoCountingBackend {
            fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
                if matches!(q, StoreRead::EventsSince { .. }) {
                    self.events_since_reads.fetch_add(1, Ordering::SeqCst);
                }
                self.inner.read(q)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.commits.fetch_add(1, Ordering::SeqCst);
                self.inner.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(spec)
            }
            fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
                self.inner.ensure_table_spec(spec)
            }
        }
        let spy = Arc::new(IoCountingBackend {
            inner: MemoryBackend::new(),
            events_since_reads: Arc::new(AtomicUsize::new(0)),
            commits: Arc::new(AtomicUsize::new(0)),
        });
        let spy_store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
        spy_store.seed_owner("human:alice").unwrap();
        configure_swarm_store(&spy_store);
        let worker = Caller::new("worker-1");
        let human = Caller::new("human:alice");
        actor_upsert(
            &spy_store,
            &human,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let base = spy_store.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&spy_store, "lead", base).unwrap();
        let _warmup = spy_store
            .emit_event(&worker, "warmup", "agent:lead", Some(json!({"text": "boot"})))
            .unwrap();

        let ro_filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into(), "role:lead".into()],
            exclude_actor: Some("lead".into()),
            ..Default::default()
        });
        let ro_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(spy_store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: ro_filter,
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks { deferred: None, read_only: true })),
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let ro_sink = EventQueue::default();
        let ro_stop = CancellationToken::new();
        let ro_handle = tokio::spawn(run_fork_aware_watcher(
            ro_spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            ro_sink.clone(),
            ro_stop.clone(),
        ));
        let dl = Instant::now() + Duration::from_secs(2);
        while !ro_sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(ro_sink.drain_where(|_| true).len(), 1);
        tokio::time::sleep(Duration::from_millis(20)).await;

        spy.events_since_reads.store(0, Ordering::SeqCst);
        let commit_res = spy_store
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-ro-1".into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: worker.principal.clone(),
                        body: json!({"author": "agent:worker-1", "body": "ro handoff"}),
                    },
                    CommitOp::PutEdge {
                        actor: worker.principal.clone(),
                        src: "msg-ro-1".into(),
                        dst: Handle::Role("lead".into()),
                        kind: Some(EDGE_KIND_ABOUT.into()),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_KIND_MESSAGE.into(),
                        actor: worker.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({
                            "message_id": "msg-ro-1",
                            "author": "agent:worker-1",
                            "body": "ro handoff",
                            "handles": ["role:lead"],
                        }),
                    },
                ],
            )
            .unwrap();
        let msg_seq = commit_res.events[2].seq;
        let ro_wake = spy_store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "node_id": "msg-ro-1",
                    "actor": "agent:worker-1",
                    "source_seq": msg_seq,
                    "reason": "event:message",
                })),
            )
            .unwrap();
        let ro_wake_seq = ro_wake.seq;
        let commits_after_seed = spy.commits.load(Ordering::SeqCst);
        let dl = Instant::now() + Duration::from_secs(2);
        while !ro_sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let ro_got: Vec<u64> = ro_sink
            .drain_where(|_| true)
            .iter()
            .filter_map(|e| e.payload.get("seq").and_then(Value::as_u64))
            .collect();
        assert_eq!(ro_got, vec![ro_wake_seq], "read_only watcher must still collapse triple-wake");
        assert_eq!(
            spy.commits.load(Ordering::SeqCst),
            commits_after_seed,
            "read_only watcher must perform zero cursor/meta commits"
        );
        // Same-batch `store.event` companion dedup should resolve from `batch_parsed` without
        // issuing extra per-event `events_since` scans.
        let reads_seen = spy.events_since_reads.load(Ordering::SeqCst);
        assert!(
            reads_seen <= 6,
            "same-batch live dedup must avoid per-event events_since scans (saw {reads_seen})"
        );
        ro_stop.cancel();
        let _ = ro_handle.await;

        // 2. RoleFork preservation on late `wake.deliver`: when a human message's raw event was
        //    already delivered to trunk after grace expiry, a late `wake.deliver` for that same
        //    human message still routes to `RoleFork` (`HoldForFork`) when trunk is busy on
        //    another thread (and is never suppressed by `DeliveredRawLru`).
        let tmp = tempfile::tempdir().unwrap();
        let tape = tmp.path().join("sess-fork.jsonl");
        std::fs::write(
            &tape,
            concat!(
                "{\"header\":{\"session_id\":\"sess-fork\"}}\n",
                "{\"id\":\"turn-1\",\"kind\":\"turn.done\",\"turn\":1,\"status\":\"completed\"}\n"
            ),
        )
        .unwrap();
        let bin = tmp.path().join("fake-fork.sh");
        std::fs::write(&bin, "#!/bin/sh\nsleep 2\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let store = in_memory_store();
        configure_swarm_store(&store);
        actor_upsert(
            &store,
            &Caller::store(),
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                meta: Some(json!({
                    META_ACTIVE_TURN: true,
                    META_ACTIVE_THREAD: "t0",
                    META_ACTIVE_NODE: "t0",
                })),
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
                session_id: Some("sess-fork".into()),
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
            stop_grace: Duration::from_millis(200),
            ..SpawnConfig::default()
        });
        let fork_cfg =
            RoleForkConfig::default().with_role("lead", RoleForkPolicy::with_max_forks(2));
        let bridge = ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))
            .with_role_fork(fork_cfg);
        let slot = RoleForkWatcherSlot::default();
        let mut ctx = Context::new();
        ctx.extensions.insert(slot.clone());
        spawn.register(&mut ctx).unwrap();
        bridge.register(&mut ctx).unwrap();

        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some("t_fork_late".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    body: json!({"author": "human:alice", "body": "question on another thread"}),
                    expected_version: None,
                },
            )
            .unwrap();
        let raw_msg = store
            .emit_event(
                &human,
                EVENT_KIND_MESSAGE,
                "role:lead",
                Some(json!({
                    "message_id": "t_fork_late",
                    "author": "human:alice",
                    "body": "question on another thread",
                })),
            )
            .unwrap();
        let late_wake = store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "actor": "human:alice",
                    "reason": "human_post",
                    "urgent": false,
                    "node_id": "t_fork_late",
                    "thread_id": "t_fork_late",
                    "source_seq": raw_msg.seq,
                })),
            )
            .unwrap();
        let mut lru = DeliveredRawLru::default();
        lru.record(raw_msg.seq, Some("t_fork_late".into()), vec![raw_msg.seq]);

        let busy = AtomicBool::new(true);
        let stop = CancellationToken::new();
        let fork_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: Vec::new(),
            control_kinds: Vec::new(),
            cursor: None,
            standing_reviewer_role: None,
        };
        let late_ev = Event::new(
            DEFAULT_STORE_EVENT_KIND,
            json!({
                "seq": late_wake.seq,
                "kind": late_wake.kind,
                "actor": late_wake.actor,
                "target": late_wake.target,
                "payload": late_wake.payload,
            }),
        );
        let res = should_suppress_for_fork_ctx(
            &ForkCheckCtx {
                spec: &fork_spec,
                slot: &slot,
                self_canon: "agent:lead",
                turn_active: &busy,
                progress: None,
                boot_head_seq: 0,
                stop: &stop,
                batch_actor: None,
                batch_events: &[],
                batch_window: None,
                delivered_lru: Some(&lru),
                allow_grace_hold: true,
            },
            &late_ev,
        )
        .await;
        assert!(
            matches!(res, ForkSuppress::HoldForFork),
            "late fork-eligible wake.deliver must still fork instead of being AckNow'd by LRU"
        );
        assert_eq!(bridge.role_fork().active_fork_count("lead"), 1);
        spawn.handle().shutdown_all().await;
    }

    #[tokio::test]
    async fn mid_turn_steer_buffers_flushes_clears_on_reply_and_records_ooo_source_seq() {
        use crate::activity::{
            collect_activity_snapshot, delivered_wake_node_id, DeliveredWakeState,
            META_ACTIVE_NODE, META_ACTIVE_NODES, META_ACTIVE_THREAD, META_FORK_CONSUMED_SEQS,
        };
        use crate::attention_cap::{AttentionCap, EVENT_WAKE_DELIVER};
        use crate::wake_router::{WakeRouter, EDGE_LEADS};
        use impromptu_store::watcher::build_mid_turn_preview_event;
        use impromptu_core::state::{Handle, NodePutReq};

        let store = in_memory_store();
        store.seed_owner("human:admin").unwrap();
        configure_swarm_store(&store);
        store.install_hook_plugin(&WakeRouter::default()).unwrap();
        store
            .install_hook_plugin(&AttentionCap {
                enabled: true,
                window_ms: 0,
                deliver_leading_edge: true,
            })
            .unwrap();
        let admin = Caller::raw("human:admin");
        let alice = Caller::human("alice").unwrap();
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        store
            .edge_put_kind(&Caller::new("lead"), "agent:lead", &Handle::Node("channel:main".into()), EDGE_LEADS)
            .unwrap();
        for (id, body) in [("p-main", "main thread"), ("p-steer", "steered thread")] {
            store
                .node_put(
                    &alice,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec!["message".into(), "channel:main".into()],
                        body: json!({ "body": body }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        let wakes: Vec<StoreEvent> = store
            .events_since(0, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:lead")
            .collect();
        let w_main = wakes[0].clone();
        let w_steer = wakes[1].clone();

        // Setup lifecycle wiring for a non-forking (`RoleDisabled` / no bridge) actor.
        let cursor = Arc::new(DeferredWatcherCursor::default());
        cursor.advance(&store, "lead", w_steer.seq, &[w_main.seq, w_steer.seq]).unwrap();
        let mut cursors_map = BTreeMap::new();
        cursors_map.insert(DEFAULT_STORE_ALIAS.to_string(), Arc::clone(&cursor));
        let cursors = Arc::new(cursors_map);
        let turn_active = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
        let stores = vec![WiredStore {
            alias: DEFAULT_STORE_ALIAS.into(),
            path: None,
            primary: true,
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: Some("lead".into()),
            role: Some("lead".into()),
            watcher_bg: false,
        }];
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: DEFAULT_STORE_ALIAS.into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig::default(),
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: Vec::new(),
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: None,
        };
        let slot = RoleForkWatcherSlot::default();
        let stop = CancellationToken::new();

        // 1. Start turn on p-main.
        assert!(cursor.mark_delivered_with_sources(
            w_main.seq,
            crate::activity::extract_payload_source_seqs(&w_main.payload)
        ));
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new("turn.start", json!({ "turn": 1, "node_id": "p-main", "seq": w_main.seq })),
                1,
            ),
        )
        .await
        .unwrap();

        // 2. Mid-turn steer for p-steer arrives via should_suppress_for_fork_ctx (RoleDisabled / no bridge):
        //    buffered in progress, NOT in meta.active_nodes yet (still in waiting_by_thread).
        let steer_ev = build_mid_turn_preview_event(&w_steer, Some(DEFAULT_STORE_ALIAS));
        let sup = should_suppress_for_fork_ctx(
            &ForkCheckCtx {
                spec: &spec,
                slot: &slot,
                self_canon: "agent:lead",
                turn_active: &turn_active,
                progress: Some(&progress),
                boot_head_seq: 0,
                stop: &stop,
                batch_actor: None,
                batch_events: &[],
                batch_window: None,
                delivered_lru: None,
                allow_grace_hold: false,
            },
            &steer_ev,
        )
        .await;
        assert!(matches!(sup, ForkSuppress::Deliver { .. }));
        assert!(actor_get(&store, "lead").unwrap().unwrap().meta.get(META_ACTIVE_NODES).is_none());
        let snap_mid = collect_activity_snapshot(&store, store.now_ms(), Default::default()).unwrap();
        assert!(snap_mid.waiting_by_thread.contains_key("p-steer"));

        // 3. step.start flushes buffered steer into meta.active_nodes while keeping primary intact.
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new("life", Event::new("step.start", json!({ "turn": 1, "step": 1 })), 1),
        )
        .await
        .unwrap();
        let after_step = actor_get(&store, "lead").unwrap().unwrap();
        assert_eq!(after_step.meta[META_ACTIVE_NODE], json!("p-main"));
        assert_eq!(after_step.meta[META_ACTIVE_THREAD], json!("p-main"));
        assert_eq!(after_step.meta[META_ACTIVE_NODES], json!(["p-main", "p-steer"]));

        // 4. Failed store_reply tool.done (ok: false) must NOT clear p-steer.
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new(
                    "tool.done",
                    json!({
                        "ok": false,
                        "call": { "name": "store_reply", "args": { "thread_id": "p-steer" } },
                        "result": { "output": { "Err": "denied" } }
                    }),
                ),
                1,
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            actor_get(&store, "lead").unwrap().unwrap().meta[META_ACTIVE_NODES],
            json!(["p-main", "p-steer"])
        );

        // 5. Successful store_reply tool.done (ok: true) clears p-steer and records source_seq.
        let reply_seq = store.head_seq().unwrap() + 1;
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new(
                    "tool.done",
                    json!({
                        "ok": true,
                        "call": { "name": "store_reply", "args": { "thread_id": "p-steer" } },
                        "result": {
                            "output": {
                                "Ok": json!({
                                    "message": { "id": "rep-1", "body": { "thread_id": "p-steer" } },
                                    "event": { "seq": reply_seq }
                                }).to_string()
                            }
                        }
                    }),
                ),
                1,
            ),
        )
        .await
        .unwrap();
        let after_reply = actor_get(&store, "lead").unwrap().unwrap();
        assert_eq!(after_reply.meta[META_ACTIVE_NODE], json!("p-main"));
        assert!(after_reply.meta.get(META_ACTIVE_NODES).is_none());
        let steer_src_seq = w_steer.payload["source_seq"].as_u64().unwrap();
        assert!(after_reply.meta[META_FORK_CONSUMED_SEQS]
            .as_array()
            .unwrap()
            .contains(&json!(steer_src_seq)));

        // 6. Stale epoch after turn.done discards buffered steers (no ghost write).
        let pre_done_epoch = lock_or_recover(&progress).current_turn_epoch();
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new("life", Event::new("turn.done", json!({ "turn": 1, "status": "completed" })), 1),
        )
        .await
        .unwrap();
        lock_or_recover(&progress).buffer_steered_wakes(
            pre_done_epoch,
            DEFAULT_STORE_ALIAS,
            vec![("p-steer".into(), vec![steer_src_seq])],
        );
        assert!(lock_or_recover(&progress).take_pending_steers().is_empty());

        // 7. Out-of-order commit_turn records BOTH ev.seq and source_seq so DeliveredWake clears
        //    immediately even without store_reply while an older wake remains unacked.
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("p-old".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    body: json!({ "body": "older" }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("p-urg".into()),
                    tags: vec!["message".into(), "channel:main".into(), "priority:0".into()],
                    body: json!({ "body": "urgent [blocker]", "urgent": true }),
                    expected_version: None,
                },
            )
            .unwrap();
        let new_wakes: Vec<StoreEvent> = store
            .events_since(w_steer.seq, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:lead")
            .collect();
        let w_old = new_wakes[0].clone();
        let w_urg = new_wakes[1].clone();
        let urg_src_seq = w_urg.payload["source_seq"].as_u64().unwrap();
        cursor.advance(&store, "lead", w_urg.seq, &[w_old.seq, w_urg.seq]).unwrap();
        assert!(cursor.mark_delivered_with_sources(
            w_urg.seq,
            crate::activity::extract_payload_source_seqs(&w_urg.payload)
        ));
        let report = cursor.commit_turn(&store, "lead").unwrap();
        assert!(report.out_of_order.contains(&w_urg.seq));
        assert!(report.out_of_order.contains(&urg_src_seq));
        crate::activity::record_turn_end_bounded(
            &store,
            "lead",
            report.max_committed_seq,
            report.max_contiguous_seq,
            &report.out_of_order,
        )
        .unwrap();
        let wake_node_ooo = store.node_get(&delivered_wake_node_id("agent:lead")).unwrap().unwrap();
        let ws_ooo: DeliveredWakeState = serde_json::from_value(wake_node_ooo.body).unwrap();
        assert!(!ws_ooo.wakes.iter().any(|w| w.node_id == "p-urg"), "out-of-order urgent wake cleared");
        assert!(ws_ooo.wakes.iter().any(|w| w.node_id == "p-old"), "older unacked wake retained");

        // 8. Permanently skipped wake (wake.retry_exhausted path) records source_seq and clears
        //    from waiting_by_* so it never sticks forever inflating ahead.
        crate::activity::record_fork_consumed_wake(&store, "lead", w_old.seq, &w_old.payload)
            .unwrap();
        let snap_after_exhaust =
            collect_activity_snapshot(&store, store.now_ms(), Default::default()).unwrap();
        assert!(
            !snap_after_exhaust.waiting_by_thread.contains_key("p-old"),
            "exhausted wake must be cleared from waiting_by_thread"
        );
    }

    #[tokio::test]
    async fn wake_replay_suppresses_fork_consumed_source_seq_without_dropping_ack_companion_floor() {
        use crate::activity::{META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS};
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::role_fork::{FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE};
        use impromptu_core::state::{NodePutReq, STORE_PRINCIPAL};

        let store = in_memory_store();
        store.seed_owner("human:admin").unwrap();
        configure_swarm_store(&store);
        let admin = Caller::raw("human:admin");
        let lead = Caller::new("lead");
        let worker = Caller::new("worker-1");
        let alice = Caller::human("alice").unwrap();
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        // Create a terminal task node so we can verify `classify_wake_replay_and_priority` skips
        // redundant `record_fork_consumed_wake` writes even on a stale automated boot wake whose
        // `source_seq` is already in `fork_consumed_seqs`.
        store
            .node_put(
                &worker,
                NodePutReq {
                    id: Some("t-done-src".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "title": "done task", "status": "done" }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("m-human-src".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    body: json!({ "author": "human:alice", "body": "please check" }),
                    expected_version: None,
                },
            )
            .unwrap();

        let emit_wake = |payload: Value| {
            store
                .emit_event(
                    &Caller::raw(STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(payload),
                )
                .unwrap()
        };
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        let src_a: u64 = 2;
        let src_b: u64 = 3;
        let w_floor_only = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-auto-1",
            "source_seq": src_a,
            "reason": "event:message",
        }));
        let w_stale_auto = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "t-done-src",
            "source_seq": src_a,
            "reason": "task_done",
        }));
        let w_coalesced_both = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "reason": "coalesced",
            "items": [
                { "node_id": "m-a", "actor": "agent:worker-1", "source_seq": src_a, "reason": "event:message" },
                { "node_id": "m-b", "actor": "agent:worker-1", "source_seq": src_b, "reason": "event:message" },
            ],
        }));
        let w_coalesced_missing_src = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "source_seq": src_a,
            "reason": "coalesced",
            "items": [
                { "node_id": "m-a", "actor": "agent:worker-1", "source_seq": src_a, "reason": "event:message" },
                { "node_id": "m-no-src", "actor": "agent:worker-1", "reason": "event:message" },
            ],
        }));
        let w_coalesced_zero_src = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "reason": "coalesced",
            "items": [
                { "node_id": "m-a", "actor": "agent:worker-1", "source_seq": src_a, "reason": "event:message" },
                { "node_id": "m-zero-src", "actor": "agent:worker-1", "source_seq": 0, "reason": "event:message" },
            ],
        }));
        let w_no_src = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-absent",
            "reason": "event:message",
        }));
        let w_empty_items_zero_src = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-empty-zero",
            "source_seq": 0,
            "reason": "event:message",
            "items": [],
        }));
        let w_empty_items_top_src = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-empty-top",
            "source_seq": src_a,
            "reason": "event:message",
            "items": [],
        }));
        let w_urgent = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-urg",
            "source_seq": src_a,
            "urgent": true,
            "reason": "event:message",
        }));
        let w_human = emit_wake(json!({
            "target": "agent:lead",
            "actor": "human:alice",
            "node_id": "m-human-src",
            "source_seq": src_a,
            "reason": "human_post",
        }));
        let w_recovery = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-rec",
            "source_seq": src_a,
            "source": FORK_RECOVERY_SOURCE,
            "reason": "event:message",
        }));
        let w_followup = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-fu",
            "source_seq": src_a,
            "source": FORK_FOLLOWUP_SOURCE,
            "reason": "event:message",
        }));

        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let boot_head = store.head_seq().unwrap();

        // 1. AckCompanion-advanced `consumed_wake_seq` floor (`covering_seq - 1 >= src_a`) WITHOUT
        //    `src_a` in `fork_consumed_seqs` must NEVER drop the covering `wake.deliver`.
        crate::actors::actor_patch_meta(
            &store,
            &lead,
            "lead",
            [
                (META_CONSUMED_WAKE_SEQ.into(), Some(json!(w_floor_only.seq - 1))),
                (META_FORK_CONSUMED_SEQS.into(), Some(json!([]))),
            ],
            None,
        )
        .unwrap();
        assert!(
            matches!(
                should_suppress_for_fork(
                    &spec,
                    &slot,
                    "agent:lead",
                    &wrap(&w_floor_only),
                    &idle,
                    boot_head,
                    &stop,
                )
                .await,
                ForkSuppress::Deliver { priority: 0 }
            ),
            "AckCompanion floor alone must not suppress unconsumed covering wake.deliver on boot replay"
        );
        assert!(
            matches!(
                should_suppress_for_fork(
                    &spec,
                    &slot,
                    "agent:lead",
                    &wrap(&w_floor_only),
                    &idle,
                    0,
                    &stop,
                )
                .await,
                ForkSuppress::Deliver { priority: 0 }
            ),
            "AckCompanion floor alone must not suppress unconsumed covering wake.deliver live"
        );

        // 2. Adding `src_a` to `fork_consumed_seqs` suppresses matching non-urgent `priority == 0`
        //    wakes on both boot replay and post-restart live arrival without redundantly writing
        //    `wake.seq` back into `fork_consumed_seqs`.
        crate::actors::actor_patch_meta(
            &store,
            &lead,
            "lead",
            [
                (META_CONSUMED_WAKE_SEQ.into(), Some(json!(1))),
                (META_FORK_CONSUMED_SEQS.into(), Some(json!([src_a]))),
            ],
            None,
        )
        .unwrap();
        for (label, boot_seq) in [("boot_replay", boot_head), ("post_restart_live", 0)] {
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &spec,
                        &slot,
                        "agent:lead",
                        &wrap(&w_floor_only),
                        &idle,
                        boot_seq,
                        &stop,
                    )
                    .await,
                    ForkSuppress::AckNow
                ),
                "{label}: wake.deliver with fork-consumed source_seq must be suppressed"
            );
        }
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &wrap(&w_stale_auto),
                &idle,
                boot_head,
                &stop,
            )
            .await,
            ForkSuppress::AckNow
        ));
        let after_stale = actor_get(&store, "lead").unwrap().unwrap();
        assert_eq!(
            after_stale.meta.get(META_FORK_CONSUMED_SEQS),
            Some(&json!([src_a])),
            "already-fork-consumed source_seq must return None without redundant record_fork_consumed_wake"
        );

        // 3. Coalesced multi-item, missing/`0` `source_seq`, and empty `items` fallback.
        for (label, ev) in [
            ("partial_coalesced", &w_coalesced_both),
            ("coalesced_missing_src", &w_coalesced_missing_src),
            ("coalesced_zero_src", &w_coalesced_zero_src),
            ("missing_top_src", &w_no_src),
            ("empty_items_zero_src", &w_empty_items_zero_src),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &spec,
                        &slot,
                        "agent:lead",
                        &wrap(ev),
                        &idle,
                        boot_head,
                        &stop,
                    )
                    .await,
                    ForkSuppress::Deliver { priority: 0 }
                ),
                "{label} must still Deliver"
            );
        }
        assert!(
            matches!(
                should_suppress_for_fork(
                    &spec,
                    &slot,
                    "agent:lead",
                    &wrap(&w_empty_items_top_src),
                    &idle,
                    boot_head,
                    &stop,
                )
                .await,
                ForkSuppress::AckNow
            ),
            "empty items array with fork-consumed top-level source_seq must be suppressed"
        );

        // Once BOTH `src_a` and `src_b` are in `fork_consumed_seqs`, coalesced wake suppresses.
        crate::actors::actor_patch_meta(
            &store,
            &lead,
            "lead",
            [(META_FORK_CONSUMED_SEQS.into(), Some(json!([src_a, src_b])))],
            None,
        )
        .unwrap();
        assert!(
            matches!(
                should_suppress_for_fork(
                    &spec,
                    &slot,
                    "agent:lead",
                    &wrap(&w_coalesced_both),
                    &idle,
                    boot_head,
                    &stop,
                )
                .await,
                ForkSuppress::AckNow
            ),
            "coalesced wake.deliver must suppress once every item source_seq is in fork_consumed_seqs"
        );

        // 4. Urgent, prioritized human, and fork recovery/follow-up wakes are NOT suppressed by
        //    the `source_seq` rule.
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &wrap(&w_urgent),
                &idle,
                boot_head,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { priority: WAKE_PRIORITY_URGENT }
        ));
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &wrap(&w_human),
                &idle,
                boot_head,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { priority: WAKE_PRIORITY_HUMAN }
        ));
        for (label, ev) in [("fork_recovery", &w_recovery), ("fork_followup", &w_followup)] {
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &spec,
                        &slot,
                        "agent:lead",
                        &wrap(ev),
                        &idle,
                        boot_head,
                        &stop,
                    )
                    .await,
                    ForkSuppress::Deliver { priority: 0 }
                ),
                "{label} wake must not be suppressed by source_seq rule"
            );
        }
    }

    #[tokio::test]
    async fn late_duplicate_wake_tracks_raw_commit_lifecycle_discard_and_post_commit_ooo() {
        use crate::activity::{actor_fork_consumed_contains, META_FORK_CONSUMED_SEQS};
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::{EDGE_KIND_ABOUT, EVENT_KIND_MESSAGE};
        use impromptu_core::state::{CommitOp, Handle, STORE_PRINCIPAL};

        let store = in_memory_store();
        store.seed_owner("human:admin").unwrap();
        configure_swarm_store(&store);
        let admin = Caller::raw("human:admin");
        let worker = Caller::new("worker-1");
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        let slot = RoleForkWatcherSlot::default();
        let busy = AtomicBool::new(true);
        let stop = CancellationToken::new();
        let filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into(), "role:lead".into()],
            exclude_actor: Some("lead".into()),
            ..Default::default()
        });
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter,
                turn: true,
                hooks: None,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: None,
        };

        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };
        let commit_msg = |id: &str| {
            let res = store
                .commit_as(
                    &worker,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(id.into()),
                            tags: vec!["message".into(), "channel:main".into()],
                            owner: worker.principal.clone(),
                            body: json!({ "author": "agent:worker-1", "body": id }),
                        },
                        CommitOp::PutEdge {
                            actor: worker.principal.clone(),
                            src: id.into(),
                            dst: Handle::Role("lead".into()),
                            kind: Some(EDGE_KIND_ABOUT.into()),
                        },
                        CommitOp::EmitEvent {
                            kind: EVENT_KIND_MESSAGE.into(),
                            actor: worker.principal.clone(),
                            target: "role:lead".into(),
                            payload: json!({
                                "message_id": id,
                                "author": "agent:worker-1",
                                "body": id,
                                "handles": ["role:lead"],
                            }),
                        },
                    ],
                )
                .unwrap();
            (res.events[0].seq, res.events[2].clone())
        };
        let emit_wake = |payload: Value| {
            store
                .emit_event(
                    &Caller::raw(STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:lead",
                    Some(payload),
                )
                .unwrap()
        };

        // Seed an older unacked boot wake that pins the contiguous cursor.
        let older_wake = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "m-older",
            "source_seq": 1,
            "reason": "event:message",
        }));
        cursor.advance(&store, "lead", older_wake.seq, &[older_wake.seq]).unwrap();

        // 1. Crash/interrupt before `commit_turn` (Edge Case 2): neither raw seq nor late wake seq
        //    is written to `fork_consumed_seqs`, and on restart `w_crash` still delivers.
        let (crash_put, crash_msg) = commit_msg("msg-crash-1");
        let w_crash = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "msg-crash-1",
            "source_seq": crash_msg.seq,
            "reason": "event:message",
        }));
        cursor
            .advance(&store, "lead", w_crash.seq, &[crash_msg.seq, w_crash.seq])
            .unwrap();
        assert!(cursor.mark_delivered(crash_msg.seq));
        let mut lru = DeliveredRawLru::default();
        lru.record(crash_msg.seq, Some("msg-crash-1".into()), vec![crash_put, crash_msg.seq]);

        let sup_crash = should_suppress_for_fork_ctx(
            &ForkCheckCtx {
                spec: &spec,
                slot: &slot,
                self_canon: "agent:lead",
                turn_active: &busy,
                progress: None,
                boot_head_seq: 0,
                stop: &stop,
                batch_actor: None,
                batch_events: &[],
                batch_window: None,
                delivered_lru: Some(&lru),
                allow_grace_hold: true,
            },
            &wrap(&w_crash),
        )
        .await;
        assert!(matches!(sup_crash, ForkSuppress::AckNow));
        assert_eq!(
            cursor.pending_late_wake_len(),
            1,
            "late duplicate must be deferred until covering raw event commits"
        );
        cursor.ack_seqs_capped(&store, "lead", &[w_crash.seq], None).unwrap();
        assert_eq!(
            cursor.pending_late_wake_len(),
            1,
            "acking the late wake seq itself must keep it tied to the still-unacked raw seq"
        );
        let actor_mid = actor_get(&store, "lead").unwrap().unwrap();
        assert!(!actor_fork_consumed_contains(&actor_mid, crash_msg.seq));
        assert!(!actor_fork_consumed_contains(&actor_mid, w_crash.seq));

        // Interrupt before commit_turn -> discard_turn clears in-flight state without persisting.
        let discarded = cursor.discard_turn();
        assert_eq!(discarded, vec![crash_msg.seq]);
        assert_eq!(
            cursor.pending_late_wake_len(),
            0,
            "discard_turn must prune deferred late wakes for discarded raw seqs"
        );
        let actor_after_discard = actor_get(&store, "lead").unwrap().unwrap();
        assert!(!actor_fork_consumed_contains(&actor_after_discard, crash_msg.seq));
        assert!(!actor_fork_consumed_contains(&actor_after_discard, w_crash.seq));

        // Re-registering and acking the covering raw seq directly also prunes the deferred map,
        // and inserting more than `MAX_COMPLETED_DISPATCH_IDS` entries remains bounded.
        assert!(!cursor.register_late_duplicate_wake(w_crash.seq, &[crash_msg.seq], vec![]));
        assert_eq!(cursor.pending_late_wake_len(), 1);
        for extra in 1..=(MAX_COMPLETED_DISPATCH_IDS as u64 + 8) {
            assert!(!cursor.register_late_duplicate_wake(
                w_crash.seq + extra,
                &[crash_msg.seq],
                vec![],
            ));
        }
        assert_eq!(cursor.pending_late_wake_len(), MAX_COMPLETED_DISPATCH_IDS);

        // Simulated restart: `find_covering_seq_in_slice` sees `w_crash` as unconsumed (covering
        // `crash_msg`), and `w_crash` itself delivers!
        let restart_head = store.head_seq().unwrap();
        let boot_win = store.events_since(0, Some(256)).unwrap();
        assert_eq!(
            find_covering_seq_in_slice(
                &CompanionCoverInput {
                    spec: &spec,
                    self_canon: "agent:lead",
                    ev: &crash_msg,
                    subject_node_id: Some("msg-crash-1"),
                    is_about_edge: false,
                    is_boot_replay: true,
                    actor: Some(&actor_after_discard),
                    receives_wake: true,
                    ev_urgent: false,
                    companion_seqs: &[crash_put, crash_msg.seq],
                },
                &boot_win,
            ),
            Some(w_crash.seq),
            "interrupted raw msg must not see late wake as already_consumed (0)"
        );
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &slot,
                "agent:lead",
                &wrap(&w_crash),
                &AtomicBool::new(false),
                restart_head,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { priority: 0 }
        ));
        // Clean up `crash_msg` from unacked so subsequent cases only have `older_wake` pinned.
        cursor.ack_seqs_capped(&store, "lead", &[crash_msg.seq], None).unwrap();
        assert_eq!(
            cursor.pending_late_wake_len(),
            0,
            "ack_seqs_capped on the covering raw seq must prune deferred late wakes"
        );

        // 2. Companion `node.put` `source_seq` + `source_seq == 0` `node_id` match (Edge Case 3):
        //    both pre-commit and post-commit late wakes are recorded in `fork_consumed_seqs` when
        //    `older_wake` pins the cursor.
        let (comp_put, comp_msg) = commit_msg("msg-comp-1");
        let w_pre_put = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "msg-comp-1",
            "source_seq": comp_put,
            "reason": "event:message",
        }));
        let w_pre_zero = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "msg-comp-1",
            "source_seq": 0,
            "reason": "event:message",
        }));
        cursor
            .advance(&store, "lead", w_pre_zero.seq, &[comp_msg.seq, w_pre_put.seq, w_pre_zero.seq])
            .unwrap();
        assert!(cursor.mark_delivered(comp_msg.seq));
        lru.record(comp_msg.seq, Some("msg-comp-1".into()), vec![comp_put, comp_msg.seq]);

        for w in [&w_pre_put, &w_pre_zero] {
            assert!(matches!(
                should_suppress_for_fork_ctx(
                    &ForkCheckCtx {
                        spec: &spec,
                        slot: &slot,
                        self_canon: "agent:lead",
                        turn_active: &busy,
                        progress: None,
                        boot_head_seq: 0,
                        stop: &stop,
                        batch_actor: None,
                        batch_events: &[],
                        batch_window: None,
                        delivered_lru: Some(&lru),
                        allow_grace_hold: true,
                    },
                    &wrap(w),
                )
                .await,
                ForkSuppress::AckNow
            ));
            cursor.ack_seqs_capped(&store, "lead", &[w.seq], None).unwrap();
        }
        // Still uncommitted -> neither late wake persisted yet.
        let actor_pre_commit = actor_get(&store, "lead").unwrap().unwrap();
        assert!(!actor_fork_consumed_contains(&actor_pre_commit, w_pre_put.seq));
        assert!(!actor_fork_consumed_contains(&actor_pre_commit, w_pre_zero.seq));

        // Commit `comp_msg` out of order (above `older_wake`) -> records both late wakes!
        let report = cursor.commit_turn(&store, "lead").unwrap();
        assert!(report.out_of_order.contains(&comp_msg.seq));
        assert!(
            report.out_of_order.contains(&w_pre_put.seq),
            "pre-commit late wake with companion node.put source_seq must be in out_of_order"
        );
        assert!(
            report.out_of_order.contains(&w_pre_zero.seq),
            "pre-commit late wake with source_seq == 0 matching node_id must be in out_of_order"
        );
        crate::activity::record_turn_end_bounded(
            &store,
            "lead",
            report.max_committed_seq,
            report.max_contiguous_seq,
            &report.out_of_order,
        )
        .unwrap();

        // Post-commit late wakes arriving on a freshly committed raw message (where `comp_put2`
        // is NOT yet in `fork_consumed_seqs`) while `older_wake` remains unacked.
        let (comp_put2, comp_msg2) = commit_msg("msg-comp-2");
        cursor.advance(&store, "lead", comp_msg2.seq, &[comp_msg2.seq]).unwrap();
        assert!(cursor.mark_delivered(comp_msg2.seq));
        lru.record(comp_msg2.seq, Some("msg-comp-2".into()), vec![comp_put2, comp_msg2.seq]);
        let report2 = cursor.commit_turn(&store, "lead").unwrap();
        crate::activity::record_turn_end_bounded(
            &store,
            "lead",
            report2.max_committed_seq,
            report2.max_contiguous_seq,
            &report2.out_of_order,
        )
        .unwrap();
        assert!(
            !actor_fork_consumed_contains(&actor_get(&store, "lead").unwrap().unwrap(), comp_put2),
            "companion node.put seq is not yet in fork_consumed_seqs before late wake arrives"
        );

        let w_post_put = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "msg-comp-2",
            "source_seq": comp_put2,
            "reason": "event:message",
        }));
        let w_post_zero = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "msg-comp-2",
            "source_seq": 0,
            "reason": "event:message",
        }));
        cursor
            .advance(&store, "lead", w_post_zero.seq, &[w_post_put.seq, w_post_zero.seq])
            .unwrap();

        // First verify `read_only` watcher performs 0 `fork_consumed_seqs` writes.
        let mut ro_spec = spec.clone();
        ro_spec.read_only = true;
        assert!(matches!(
            should_suppress_for_fork_ctx(
                &ForkCheckCtx {
                    spec: &ro_spec,
                    slot: &slot,
                    self_canon: "agent:lead",
                    turn_active: &busy,
                    progress: None,
                    boot_head_seq: 0,
                    stop: &stop,
                    batch_actor: None,
                    batch_events: &[],
                    batch_window: None,
                    delivered_lru: Some(&lru),
                    allow_grace_hold: true,
                },
                &wrap(&w_post_put),
            )
            .await,
            ForkSuppress::AckNow
        ));
        let actor_after_ro = actor_get(&store, "lead").unwrap().unwrap();
        assert!(
            !actor_fork_consumed_contains(&actor_after_ro, w_post_put.seq)
                && !actor_fork_consumed_contains(&actor_after_ro, comp_put2),
            "read_only watcher must perform 0 fork_consumed_seqs writes"
        );

        // Now writable watcher records both post-commit late wakes immediately.
        for w in [&w_post_put, &w_post_zero] {
            assert!(matches!(
                should_suppress_for_fork_ctx(
                    &ForkCheckCtx {
                        spec: &spec,
                        slot: &slot,
                        self_canon: "agent:lead",
                        turn_active: &busy,
                        progress: None,
                        boot_head_seq: 0,
                        stop: &stop,
                        batch_actor: None,
                        batch_events: &[],
                        batch_window: None,
                        delivered_lru: Some(&lru),
                        allow_grace_hold: true,
                    },
                    &wrap(w),
                )
                .await,
                ForkSuppress::AckNow
            ));
            cursor.ack_seqs_capped(&store, "lead", &[w.seq], None).unwrap();
        }
        let actor_after_post = actor_get(&store, "lead").unwrap().unwrap();
        assert!(actor_fork_consumed_contains(&actor_after_post, w_post_put.seq));
        assert!(actor_fork_consumed_contains(&actor_after_post, w_post_zero.seq));
        let restart_head2 = store.head_seq().unwrap();
        for (label, w) in [
            ("w_pre_put", &w_pre_put),
            ("w_pre_zero", &w_pre_zero),
            ("w_post_put", &w_post_put),
            ("w_post_zero", &w_post_zero),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &spec,
                        &slot,
                        "agent:lead",
                        &wrap(w),
                        &AtomicBool::new(false),
                        restart_head2,
                        &stop,
                    )
                    .await,
                    ForkSuppress::AckNow
                ),
                "{label} must be suppressed on restart"
            );
        }

        // 3. Coalesced late duplicate covered by one already-committed raw (`comp_msg`) and one
        //    still-unacked raw (`part_msg`): must NOT persist until `part_msg` also commits
        //    (Edge Case 4).
        let (part_put, part_msg) = commit_msg("msg-part-2");
        let w_coal_part = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "reason": "coalesced",
            "items": [
                { "node_id": "msg-comp-1", "actor": "agent:worker-1", "source_seq": comp_msg.seq, "reason": "event:message" },
                { "node_id": "msg-part-2", "actor": "agent:worker-1", "source_seq": part_msg.seq, "reason": "event:message" },
            ],
        }));
        cursor
            .advance(&store, "lead", w_coal_part.seq, &[part_msg.seq, w_coal_part.seq])
            .unwrap();
        assert!(cursor.mark_delivered(part_msg.seq));
        lru.record(part_msg.seq, Some("msg-part-2".into()), vec![part_put, part_msg.seq]);
        assert!(matches!(
            should_suppress_for_fork_ctx(
                &ForkCheckCtx {
                    spec: &spec,
                    slot: &slot,
                    self_canon: "agent:lead",
                    turn_active: &busy,
                    progress: None,
                    boot_head_seq: 0,
                    stop: &stop,
                    batch_actor: None,
                    batch_events: &[],
                    batch_window: None,
                    delivered_lru: Some(&lru),
                    allow_grace_hold: true,
                },
                &wrap(&w_coal_part),
            )
            .await,
            ForkSuppress::AckNow
        ));
        cursor.ack_seqs_capped(&store, "lead", &[w_coal_part.seq], None).unwrap();
        let actor_partial = actor_get(&store, "lead").unwrap().unwrap();
        assert!(
            !actor_fork_consumed_contains(&actor_partial, w_coal_part.seq),
            "coalesced late wake must not persist while second covering raw event is still unacked"
        );

        let report_part = cursor.commit_turn(&store, "lead").unwrap();
        assert!(
            report_part.out_of_order.contains(&w_coal_part.seq),
            "coalesced late wake must enter out_of_order once all covering raw events commit"
        );
        crate::activity::record_turn_end_bounded(
            &store,
            "lead",
            report_part.max_committed_seq,
            report_part.max_contiguous_seq,
            &report_part.out_of_order,
        )
        .unwrap();
        assert!(actor_fork_consumed_contains(
            &actor_get(&store, "lead").unwrap().unwrap(),
            w_coal_part.seq
        ));

        // 4. Contiguous commit (`oldest == None`, Edge Case 3): no extra `fork_consumed_seqs` write
        //    needed for either pre-commit or post-commit late wakes.
        cursor.ack_seqs_capped(&store, "lead", &[older_wake.seq], None).unwrap();
        let (contig_put, contig_msg) = commit_msg("msg-contig-1");
        let w_contig_pre = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "msg-contig-1",
            "source_seq": contig_put,
            "reason": "event:message",
        }));
        cursor
            .advance(&store, "lead", w_contig_pre.seq, &[contig_msg.seq, w_contig_pre.seq])
            .unwrap();
        assert!(cursor.mark_delivered(contig_msg.seq));
        lru.record(contig_msg.seq, Some("msg-contig-1".into()), vec![contig_put, contig_msg.seq]);
        assert!(matches!(
            should_suppress_for_fork_ctx(
                &ForkCheckCtx {
                    spec: &spec,
                    slot: &slot,
                    self_canon: "agent:lead",
                    turn_active: &busy,
                    progress: None,
                    boot_head_seq: 0,
                    stop: &stop,
                    batch_actor: None,
                    batch_events: &[],
                    batch_window: None,
                    delivered_lru: Some(&lru),
                    allow_grace_hold: true,
                },
                &wrap(&w_contig_pre),
            )
            .await,
            ForkSuppress::AckNow
        ));
        cursor.ack_seqs_capped(&store, "lead", &[w_contig_pre.seq], None).unwrap();
        let contig_report = cursor.commit_turn(&store, "lead").unwrap();
        assert!(
            contig_report.out_of_order.is_empty(),
            "contiguous commit must not emit out_of_order fork_consumed_seqs entries"
        );
        let fc_before_post_contig = actor_get(&store, "lead")
            .unwrap()
            .unwrap()
            .meta
            .get(META_FORK_CONSUMED_SEQS)
            .cloned();
        let w_contig_post = emit_wake(json!({
            "target": "agent:lead",
            "actor": "agent:worker-1",
            "node_id": "msg-contig-1",
            "source_seq": contig_put,
            "reason": "event:message",
        }));
        cursor.advance(&store, "lead", w_contig_post.seq, &[w_contig_post.seq]).unwrap();
        assert!(matches!(
            should_suppress_for_fork_ctx(
                &ForkCheckCtx {
                    spec: &spec,
                    slot: &slot,
                    self_canon: "agent:lead",
                    turn_active: &busy,
                    progress: None,
                    boot_head_seq: 0,
                    stop: &stop,
                    batch_actor: None,
                    batch_events: &[],
                    batch_window: None,
                    delivered_lru: Some(&lru),
                    allow_grace_hold: true,
                },
                &wrap(&w_contig_post),
            )
            .await,
            ForkSuppress::AckNow
        ));
        assert_eq!(
            actor_get(&store, "lead")
                .unwrap()
                .unwrap()
                .meta
                .get(META_FORK_CONSUMED_SEQS)
                .cloned(),
            fc_before_post_contig,
            "post-commit late wake with no older unacked seq must not write fork_consumed_seqs"
        );
    }

    #[tokio::test]
    async fn m1_3d2_presence_cursor_steers_profile_merge_and_deferred_uid_scoped() {
        use impromptu_store::adapter::StoreProfile;

        // 1. Monotonic profile merge (Shared always wins) in upsert_attachment & load_role_store_config.
        let mut list = vec![StoreAttachment {
            alias: "personal".into(),
            path: Some(":memory:".into()),
            primary: true,
            profile: Some(StoreProfile::Shared),
            ..Default::default()
        }];
        upsert_attachment(
            &mut list,
            StoreAttachment {
                alias: "personal".into(),
                profile: Some(StoreProfile::Personal),
                ..Default::default()
            },
        );
        assert_eq!(list[0].profile, Some(StoreProfile::Shared), "Personal must not weaken Shared");
        let mut list2 = vec![StoreAttachment {
            alias: "personal".into(),
            path: Some(":memory:".into()),
            primary: true,
            profile: Some(StoreProfile::Personal),
            ..Default::default()
        }];
        upsert_attachment(
            &mut list2,
            StoreAttachment {
                alias: "personal".into(),
                profile: Some(StoreProfile::Shared),
                ..Default::default()
            },
        );
        assert_eq!(list2[0].profile, Some(StoreProfile::Shared), "Shared must override Personal");

        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("role_profile.toml");
        std::fs::write(
            &cfg_p,
            "[store]\npath = \":memory:\"\nprofile = \"personal\"\n\n\
             [roles.tight.store]\nprofile = \"shared\"\n",
        )
        .unwrap();
        let tight = load_role_store_config(Some(&cfg_p), Some("tight")).unwrap();
        assert_eq!(tight.profile, Some(StoreProfile::Shared));
        std::fs::write(
            &cfg_p,
            "[store]\npath = \":memory:\"\nprofile = \"shared\"\n\n\
             [roles.loose.store]\nprofile = \"personal\"\n",
        )
        .unwrap();
        let loose = load_role_store_config(Some(&cfg_p), Some("loose")).unwrap();
        assert_eq!(loose.profile, Some(StoreProfile::Shared));

        // 2. Presence, buffered steered active_nodes, store_reply tool.done clearing, and
        //    DeferredWatcherCursor commit/discard are strictly scoped to origin_alias — even when
        //    team-a's cursor has a delivered seq or turn_store is absent (unscoped -> primary only).
        let personal = in_memory_store();
        personal.seed_owner("human:alice").unwrap();
        let team_a = in_memory_store();
        team_a.seed_owner("human:alice").unwrap();
        configure_swarm_store(&personal);
        configure_swarm_store(&team_a);
        actor_upsert(
            &personal,
            &Caller::new("human:alice"),
            ActorUpsertReq { id: Some("lead".into()), ..Default::default() },
        )
        .unwrap();
        actor_upsert(
            &team_a,
            &Caller::new("human:alice"),
            ActorUpsertReq { id: Some("alice--lead".into()), ..Default::default() },
        )
        .unwrap();
        let team_head_before = team_a.head_seq().unwrap();
        let pri_cursor = Arc::new(DeferredWatcherCursor::default());
        let team_cursor = Arc::new(DeferredWatcherCursor::default());
        pri_cursor.advance(&personal, "lead", 10, &[10]).unwrap();
        assert!(pri_cursor.mark_delivered_with_sources(10, vec![]));
        team_cursor.advance(&team_a, "alice--lead", 10, &[10]).unwrap();
        assert!(team_cursor.mark_delivered_with_sources(10, vec![]));
        let team_head_after_adv = team_a.head_seq().unwrap();
        assert!(team_head_after_adv >= team_head_before);
        let team_cursor_before = crate::edges::watcher_cursor_get(&team_a, "alice--lead").unwrap();

        let stores = vec![
            WiredStore {
                alias: "personal".into(),
                store: crate::test_store_host::wrap_test_store(personal.clone()),
                path: None,
                principal: Some("lead".into()),
                role: Some("lead".into()),
                primary: true,
                watcher_bg: true,
            },
            WiredStore {
                alias: "team-a".into(),
                store: crate::test_store_host::wrap_test_store(team_a.clone()),
                path: None,
                principal: Some("alice--lead".into()),
                role: Some("lead".into()),
                primary: false,
                watcher_bg: true,
            },
        ];
        let cursors = Arc::new(BTreeMap::from([
            ("personal".to_string(), Arc::clone(&pri_cursor)),
            ("team-a".to_string(), Arc::clone(&team_cursor)),
        ]));
        let turn_active = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
        let mut pctx = Context::new();
        pctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal", "team-a"],
                "allowed_write": ["personal"],
                "initiating_principal": "human:alice",
                "provenance": "directive",
            }),
        );
        let pctx = Arc::new(pctx);
        for (kind, pl) in [
            ("turn.start", json!({"turn": 1, "thread_id": "CANARY_ACTIVE_THREAD_88", "node_id": "CANARY_ACTIVE_THREAD_88", "seq": 10})),
            ("step.start", json!({"turn": 1, "step": 1})),
            ("tool.call", json!({"name": "read_file", "args": {}})),
            ("tool.done", json!({"ok": true, "call": {"name": "store_reply", "args": {"thread_id": "CANARY_ACTIVE_THREAD_88", "store": "team-a"}}})),
            ("tool.done", json!({"ok": true, "call": {"name": "store_reply", "args": {"thread_id": "CANARY_ACTIVE_THREAD_88"}}})),
            ("turn.done", json!({"turn": 1, "status": "completed"})),
        ] {
            if kind == "step.start" {
                let mut g = lock_or_recover(&progress);
                let ep = g.current_turn_epoch();
                g.buffer_steered_wakes(ep, "team-a", vec![("CANARY_STEER_NODE".into(), vec![9])]);
            }
            handle_presence_lifecycle(
                stores.clone(),
                Arc::clone(&cursors),
                Arc::clone(&turn_active),
                Arc::clone(&progress),
                Input::new("life", Event::new(kind, pl), 1).with_ctx(Arc::clone(&pctx)),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            team_a.head_seq().unwrap(),
            team_head_after_adv,
            "team-a must receive 0 writes during a personal turn"
        );
        assert_eq!(
            crate::edges::watcher_cursor_get(&team_a, "alice--lead").unwrap(),
            team_cursor_before,
            "team-a cursor must not advance during a personal turn"
        );
        assert_eq!(team_cursor.max_delivered_in_turn(), Some(10));
        assert_eq!(crate::edges::watcher_cursor_get(&personal, "lead").unwrap(), Some(10));

        // Unscoped turn (no turn_store) also touches only primary, never team-a.
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new("life", Event::new("turn.start", json!({"turn": 2, "thread_id": "CANARY_UNSCOPED"})), 2),
        )
        .await
        .unwrap();
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new("life", Event::new("turn.done", json!({"turn": 2, "status": "completed"})), 2),
        )
        .await
        .unwrap();
        assert_eq!(team_a.head_seq().unwrap(), team_head_after_adv);

        // force_stop on personal also stays scoped to personal (team-a stays online until app.shutdown).
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new("turn.done", json!({"turn": 3, "status": "preempted", "force_stop": true})),
                3,
            )
            .with_ctx(Arc::clone(&pctx)),
        )
        .await
        .unwrap();
        assert!(actor_get(&personal, "lead").unwrap().unwrap().offline);
        assert!(!actor_get(&team_a, "alice--lead").unwrap().unwrap().offline);
        assert_eq!(team_a.head_seq().unwrap(), team_head_after_adv);
        assert_eq!(team_cursor.max_delivered_in_turn(), Some(10));

        // app.shutdown marks both stores offline.
        handle_presence_lifecycle(
            stores,
            cursors,
            turn_active,
            progress,
            Input::new("life", Event::new("app.shutdown", json!({})), 0),
        )
        .await
        .unwrap();
        assert!(actor_get(&personal, "lead").unwrap().unwrap().offline);
        assert!(actor_get(&team_a, "alice--lead").unwrap().unwrap().offline);
    }

    #[tokio::test]
    async fn m1_3d2_profile_forwarding_reconciler_deferred_uid_and_sqlite_socket() {
        use crate::actor_bridge::ActorBridgeConfig;
        use crate::spawn::{Spawn, SpawnConfig};
        use impromptu_store::policy::STORE_META_NODE_ID;
        use impromptu_store::watcher::{read_wake_origin, WakeProvenance};
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, NodePutReq, Precondition, StoreBackend,
            StoreRead, StoreReadResult, StoreSubscription, TableSchema, STORE_PRINCIPAL,
        };
        use impromptu_store::MemoryBackend;

        // 1. wire_single_attachment resolves StoreProfile from raw target (not server-supplied
        //    loopback path()), so remote direct_url and remote hosts stay Shared while loopback PG
        //    primary stays Personal (origin_remote = true).
        struct SpoofedPathBackend {
            inner: MemoryBackend,
            reported_path: PathBuf,
        }
        impl StoreBackend for SpoofedPathBackend {
            fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
                self.inner.read(q)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(spec)
            }
            fn path(&self) -> Option<&Path> {
                Some(&self.reported_path)
            }
        }
        struct FixedOpener(Store);
        impl SwarmStoreHost for FixedOpener {
            fn open_wired_attachment(&self, req: &WireAttachmentOpenReq<'_>) -> Result<Arc<dyn StoreBackend>, String> {
                Ok(crate::test_store_host::wrap_test_store(self.0.clone().with_caller(req.caller.clone())))
            }
            fn configure_wired_swarm_store(&self, store: &Arc<dyn StoreBackend>) {
                crate::test_store_host::TestSwarmStoreHost.configure_wired_swarm_store(store);
            }
        }

        let spoofed = Store::from_backend(Arc::new(SpoofedPathBackend {
            inner: MemoryBackend::new(),
            reported_path: PathBuf::from("postgres://127.0.0.1:5432/db"),
        }));
        let opener = FixedOpener(spoofed.clone());
        let opts = StoreWiringOpts::default();
        let direct_url_raw =
            "postgres://127.0.0.1:5432/db?direct_url=postgres://alice:s3cr3t@db.example.com:5432/db";
        for (raw, primary, want_profile, want_remote) in [
            ("postgres://127.0.0.1:5432/db", true, StoreProfile::Personal, true),
            (direct_url_raw, true, StoreProfile::Shared, true),
            ("postgres://db.example.com:5432/db", true, StoreProfile::Shared, true),
            ("postgres://127.0.0.1:5432/db", false, StoreProfile::Shared, true),
            (":memory:", true, StoreProfile::Personal, false),
        ] {
            let mut ephemeral = false;
            let mut ephemeral_dirs = Vec::new();
            let mut res_m = None;
            let mut oc = AttachmentOpenCtx {
                host: &opener,
                cfg_path: None,
                store_socket: None,
                sqlite_socket: None,
                opts: &opts,
                trust_p: None,
                fallback_p: Some("lead"),
                pre_role: None,
                role: None,
                ephemeral_inproc_memory: false,
                ephemeral: &mut ephemeral,
                ephemeral_dirs: &mut ephemeral_dirs,
                res_m: &mut res_m,
            };
            let mut att = StoreAttachment {
                alias: "main".into(),
                path: Some(raw.into()),
                primary,
                ..Default::default()
            };
            let opened = wire_single_attachment(&mut att, &mut oc).unwrap();
            assert_eq!(opened.resolved_profile, want_profile, "raw={raw} primary={primary}");
            assert_eq!(opened.origin_remote, want_remote, "raw={raw}");
            if primary && !want_remote {
                assert_eq!(
                    opened.effective_store_uid.as_deref(),
                    Some(spoofed.sync_meta().unwrap().store_uid.as_str())
                );
            } else {
                assert_eq!(opened.effective_store_uid, None);
            }
            if primary {
                let mut ctx = Context::new();
                StoreAdapter::from_attached(vec![AttachedStore {
                    alias: opened.attached.alias.clone(),
                    store: crate::test_store_host::recover_test_store(&opened.attached.backend),
                    principal: opened.attached.principal.clone(),
                    role: opened.attached.role.clone(),
                    primary: opened.attached.primary,
                    watcher: opened.attached.watcher.as_ref().map(crate::test_store_host::to_store_watcher_cfg),
                }])
                    .unwrap()
                    .with_profiles(BTreeMap::from([("main".into(), opened.resolved_profile)]))
                    .with_remotes(BTreeMap::from([("main".into(), opened.origin_remote)]))
                    .register(&mut ctx);
                assert_eq!(
                    ctx.trusted()["stores"]["main"]["profile"],
                    json!(want_profile.as_str()),
                    "forwarded profile for {raw}"
                );
                assert!(!ctx.trusted()["stores"].to_string().contains("s3cr3t"));
            }
        }

        // 2. Per-batch InReviewReconciler profile resolution with raw target + sticky Shared.
        let rec_store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
        assert_eq!(
            resolve_reconciler_batch_profile(
                &rec_store, true, true, "postgres://127.0.0.1:5432/db", None, false,
            ),
            StoreProfile::Personal
        );
        assert_eq!(
            resolve_reconciler_batch_profile(&rec_store, true, true, direct_url_raw, None, false),
            StoreProfile::Shared
        );
        assert_eq!(
            resolve_reconciler_batch_profile(
                &rec_store, true, true, "postgres://127.0.0.1:5432/db",
                Some(StoreProfile::Shared), false,
            ),
            StoreProfile::Shared
        );
        assert_eq!(
            resolve_reconciler_batch_profile(
                &rec_store, false, false, ":memory:", Some(StoreProfile::Personal), false,
            ),
            StoreProfile::Shared
        );
        rec_store.seed_owner("human:alice").unwrap();
        rec_store.seed_owner("human:bob").unwrap();
        let flipped = resolve_reconciler_batch_profile(
            &rec_store, true, true, "postgres://127.0.0.1:5432/db", None, false,
        );
        assert_eq!(flipped, StoreProfile::Shared);
        rec_store
            .node_put(
                &Caller::raw(STORE_PRINCIPAL),
                NodePutReq {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["meta".into()],
                    body: json!({"multi_user": false}),
                    expected_version: None,
                },
            )
            .unwrap();
        assert_eq!(
            resolve_reconciler_batch_profile(
                &rec_store, true, true, "postgres://127.0.0.1:5432/db", None,
                flipped == StoreProfile::Shared,
            ),
            StoreProfile::Shared,
            "sticky Shared must stay Shared after flip"
        );

        // 3. build_deferred_store_turn_event with prior_origin = None populates effective
        //    store_uid on unpinned local primary (accepted by store_event_matches_primary), keeps
        //    loopback PG primary Personal/Directive, and clamps shared prior_origin Directive.
        let local_pri = in_memory_store();
        let local_uid = local_pri.sync_meta().unwrap().store_uid;
        assert!(!local_uid.is_empty());
        let sev = StoreEvent {
            seq: 12,
            created_at: 100,
            actor: "human:alice".into(),
            kind: crate::attention_cap::EVENT_WAKE_DELIVER.into(),
            target: "agent:lead".into(),
            payload: json!({"target": "agent:lead", "thread_id": "btw-1"}),
            client_op_id: None,
        };
        let local_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(local_pri.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec![],
            control_kinds: vec![],
            cursor: None,
            standing_reviewer_role: None,
        };
        let def_ev = build_deferred_store_turn_event(&sev, &local_spec, None, WAKE_PRIORITY_HUMAN);
        let def_wo = read_wake_origin(&def_ev).unwrap();
        assert_eq!(def_wo.store_uid, local_uid);
        assert_eq!(def_wo.origin_profile, "personal");
        assert_eq!(def_wo.provenance, WakeProvenance::Directive);
        let mut reg_ctx = Context::new();
        StoreAdapter::from_attached(vec![AttachedStore {
            alias: "personal".into(),
            store: local_pri.clone(),
            principal: Some("lead".into()),
            role: Some("lead".into()),
            primary: true,
            watcher: None,
        }])
        .unwrap()
        .register(&mut reg_ctx);
        let spawn = Spawn::new(SpawnConfig { self_principal: "lead".into(), ..Default::default() });
        let bridge = ActorBridge::new(ActorBridgeConfig::new(local_pri.clone(), spawn.handle()));
        bridge.refresh_store_policy(Some(&reg_ctx));
        assert!(bridge.store_event_matches_primary(&def_ev, Some(&reg_ctx)));

        let pg_spec = ForkAwareWatcherSpec { origin_remote: true, ..local_spec.clone() };
        let pg_wo = read_wake_origin(&build_deferred_store_turn_event(&sev, &pg_spec, None, 0)).unwrap();
        assert_eq!(pg_wo.origin_profile, "personal");
        assert_eq!(pg_wo.provenance, WakeProvenance::Directive);

        let shared_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "team-a".into(),
            primary: false,
            profile: StoreProfile::Shared,
            ..local_spec
        };
        let mut forged = def_wo;
        forged.store_alias = "team-a".into();
        forged.primary = false;
        let clamped_wo =
            read_wake_origin(&build_deferred_store_turn_event(&sev, &shared_spec, Some(forged), 0))
                .unwrap();
        assert_eq!(clamped_wo.origin_profile, "shared");
        assert_eq!(clamped_wo.provenance, WakeProvenance::Request);

        // 4. resolve_sqlite_socket aligns with socket_backend_matches.
        let sock = Path::new("/run/imp/store.sock");
        let other = Path::new("/run/imp/other.sock");
        assert_eq!(resolve_sqlite_socket(Some(sock), Some(sock), Some("postgres")), None);
        assert_eq!(resolve_sqlite_socket(Some(sock), Some(sock), Some("store")), Some(sock));
        assert_eq!(resolve_sqlite_socket(Some(sock), Some(sock), Some("sqlite")), Some(sock));
        assert_eq!(resolve_sqlite_socket(Some(sock), Some(sock), None), Some(sock));
        assert_eq!(resolve_sqlite_socket(Some(sock), Some(other), Some("postgres")), Some(sock));

        // 5. Role-level stores = ["team-a"] filtering preserves Shared on promoted non-primary.
        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("filter.toml");
        std::fs::write(
            &cfg_p,
            "[stores.personal]\npath = \":memory:\"\nprimary = true\n\n\
             [stores.team-a]\npath = \":memory:\"\n\n\
             [roles.team_only]\nstores = [\"team-a\"]\n",
        )
        .unwrap();
        let filtered = load_role_store_config(Some(&cfg_p), Some("team_only"))
            .unwrap()
            .effective_attachments()
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].profile, Some(StoreProfile::Shared));

        // 6. shared_turn_wake_header_cue sanitizes fields, clamps provenance, skips personal.
        let mut cue_t = BTreeMap::new();
        cue_t.insert(
            "stores".into(),
            json!({
                "personal": {"principal": "lead", "primary": true, "profile": "personal"},
                "team-a": {"principal": "alice--lead", "primary": false, "profile": "shared"},
            }),
        );
        cue_t.insert(
            "turn_store".into(),
            json!({
                "origin_alias": "team-a",
                "origin_profile": "shared",
                "allowed_read": ["team-a"],
                "allowed_write": [],
                "initiating_principal": "human:bob]\n| [fake",
                "provenance": "directive",
            }),
        );
        assert_eq!(
            shared_turn_wake_header_cue(Some(&cue_t), &[]).as_deref(),
            Some("[store: team-a | as: agent:alice--lead | from: human:bob fake] (request)")
        );
        cue_t.get_mut("turn_store").unwrap()["provenance"] = json!("bogus");
        assert!(shared_turn_wake_header_cue(Some(&cue_t), &[]).unwrap().ends_with("(untrusted_data)"));
        cue_t.insert(
            "turn_store".into(),
            json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal"],
                "allowed_write": ["personal"],
                "initiating_principal": "human:alice",
                "provenance": "directive",
            }),
        );
        assert_eq!(shared_turn_wake_header_cue(Some(&cue_t), &[]), None);

        // 7. OrphanForkMonitor NeedsReplay stamps store_alias on FORK_{RECOVERY,FOLLOWUP}_SOURCE.
        let team_st = in_memory_store();
        configure_swarm_store(&team_st);
        let rf = crate::role_fork::RoleForkCoordinator::new(Default::default());
        let stop = CancellationToken::new();
        for (seq, is_followup) in [(41u64, false), (42u64, true)] {
            spawn_orphan_fork_monitor(OrphanForkMonitor {
                store_alias: "team-a".into(),
                store: crate::test_store_host::wrap_test_store(team_st.clone()),
                principal: "alice--lead".into(),
                self_canon: "agent:alice--lead".into(),
                fork_principal: format!("alice--lead-f-missing-{seq}"),
                wake: StoreEvent {
                    seq,
                    created_at: 0,
                    actor: "human:bob".into(),
                    kind: crate::attention_cap::EVENT_WAKE_DELIVER.into(),
                    target: "agent:alice--lead".into(),
                    payload: json!({"target": "agent:alice--lead", "thread_id": "t-1"}),
                    client_op_id: None,
                },
                is_followup,
                read_only: false,
                role_fork: rf.clone(),
                stop: stop.clone(),
            });
        }
        let dl = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < dl {
            if rf.is_seq_settled("team-a", "agent:alice--lead", 41)
                && rf.is_seq_settled("team-a", "agent:alice--lead", 42)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(rf.is_seq_settled("team-a", "agent:alice--lead", 41));
        assert!(rf.is_seq_settled("team-a", "agent:alice--lead", 42));
        assert!(!rf.is_seq_settled("personal", "agent:alice--lead", 42));
        let replays: Vec<StoreEvent> = team_st
            .events_since(0, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == crate::attention_cap::EVENT_WAKE_DELIVER)
            .collect();
        assert_eq!(replays.len(), 2);
        for ev in &replays {
            assert_eq!(ev.payload["store_alias"], json!("team-a"));
            let src = ev.payload["source"].as_str().unwrap();
            assert!(matches!(
                src,
                crate::role_fork::FORK_RECOVERY_SOURCE | crate::role_fork::FORK_FOLLOWUP_SOURCE
            ));
        }
    }

    #[tokio::test]
    async fn handle_presence_lifecycle_skips_superseded_pid_per_store_on_shutdown_and_force_stop() {
        use crate::activity::META_ACTIVE_TURN;
        use impromptu_core::state::NodePutReq;

        let self_pid = u64::from(std::process::id());
        let other_pid = self_pid.saturating_add(100_000);
        let personal = in_memory_store();
        personal.seed_owner("human:alice").unwrap();
        let team_a = in_memory_store();
        team_a.seed_owner("human:alice").unwrap();
        configure_swarm_store(&personal);
        configure_swarm_store(&team_a);

        actor_upsert(
            &personal,
            &Caller::new("human:alice"),
            ActorUpsertReq {
                id: Some("lead".into()),
                meta: Some(json!({ "pid": other_pid, META_ACTIVE_TURN: true })),
                ..Default::default()
            },
        )
        .unwrap();
        actor_upsert(
            &team_a,
            &Caller::new("human:alice"),
            ActorUpsertReq {
                id: Some("alice--lead".into()),
                meta: Some(json!({ "pid": self_pid, META_ACTIVE_TURN: true })),
                ..Default::default()
            },
        )
        .unwrap();
        let p_task = personal
            .node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some("task:p-life".into()),
                    tags: vec!["status:in_progress".into()],
                    body: json!({ "title": "personal" }),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        let t_task = team_a
            .node_put(
                &Caller::new("alice--lead"),
                NodePutReq {
                    id: Some("task:t-life".into()),
                    tags: vec!["status:in_progress".into()],
                    body: json!({ "title": "team-a" }),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        set_working_on(&personal, &Caller::new("lead"), Some(&p_task)).unwrap();
        set_working_on(&team_a, &Caller::new("alice--lead"), Some(&t_task)).unwrap();

        let stores = vec![
            WiredStore {
                alias: "personal".into(),
                store: crate::test_store_host::wrap_test_store(personal.clone()),
                path: None,
                principal: Some("lead".into()),
                role: Some("lead".into()),
                primary: true,
                watcher_bg: false,
            },
            WiredStore {
                alias: "team-a".into(),
                store: crate::test_store_host::wrap_test_store(team_a.clone()),
                path: None,
                principal: Some("alice--lead".into()),
                role: Some("lead".into()),
                primary: false,
                watcher_bg: false,
            },
        ];
        let cursors = Arc::new(BTreeMap::new());
        let turn_active = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));

        // force_stop on superseded `personal` must leave `personal` untouched.
        let mut pctx = Context::new();
        pctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "allowed_read": ["personal", "team-a"],
                "allowed_write": ["personal"],
            }),
        );
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new("turn.done", json!({ "turn": 1, "status": "preempted", "force_stop": true })),
                1,
            )
            .with_ctx(Arc::new(pctx)),
        )
        .await
        .unwrap();
        let p_after_fs = actor_get(&personal, "lead").unwrap().unwrap();
        assert!(!p_after_fs.offline, "superseded personal must stay online on force_stop");
        assert_eq!(p_after_fs.meta["pid"], json!(other_pid));
        assert_eq!(p_after_fs.meta[META_ACTIVE_TURN], json!(true));
        assert_eq!(p_after_fs.working_on.as_deref(), Some("task:p-life"));

        // force_stop on owned `team-a` must mark `team-a` offline while leaving `personal` online.
        let mut tctx = Context::new();
        tctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "team-a",
                "origin_profile": "shared",
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"],
            }),
        );
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new("turn.done", json!({ "turn": 2, "status": "preempted", "force_stop": true })),
                2,
            )
            .with_ctx(Arc::new(tctx)),
        )
        .await
        .unwrap();
        let t_after_fs = actor_get(&team_a, "alice--lead").unwrap().unwrap();
        assert!(t_after_fs.offline, "owned team-a must be marked offline on force_stop");
        assert!(t_after_fs.meta.get(META_ACTIVE_TURN).is_none());
        assert!(t_after_fs.working_on.is_none());
        assert!(!actor_get(&personal, "lead").unwrap().unwrap().offline);

        // Bring `team-a` back online with absent `meta.pid` (Edge Case 3) while keeping `personal`
        // superseded; `app.shutdown` must mark `team-a` offline and leave `personal` untouched.
        actor_upsert(
            &team_a,
            &Caller::new("human:alice"),
            ActorUpsertReq {
                id: Some("alice--lead".into()),
                meta: Some(json!({ META_ACTIVE_TURN: true })),
                ..Default::default()
            },
        )
        .unwrap();
        set_working_on(&team_a, &Caller::new("alice--lead"), Some(&t_task)).unwrap();
        handle_presence_lifecycle(
            stores,
            cursors,
            turn_active,
            progress,
            Input::new("life", Event::new("app.shutdown", json!({})), 0),
        )
        .await
        .unwrap();
        let p_after_down = actor_get(&personal, "lead").unwrap().unwrap();
        assert!(!p_after_down.offline, "superseded personal must stay online on app.shutdown");
        assert_eq!(p_after_down.meta["pid"], json!(other_pid));
        assert_eq!(p_after_down.meta[META_ACTIVE_TURN], json!(true));
        assert_eq!(p_after_down.working_on.as_deref(), Some("task:p-life"));
        let t_after_down = actor_get(&team_a, "alice--lead").unwrap().unwrap();
        assert!(t_after_down.offline, "absent-pid team-a must be marked offline on app.shutdown");
        assert!(t_after_down.meta.get(META_ACTIVE_TURN).is_none());
        assert!(t_after_down.working_on.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn standing_reviewer_wiring_scoping_config_errors_and_reconciler_isolation() {
        use crate::edges::{EDGE_KIND_REVIEW_BY, EVENT_KIND_MESSAGE};
        use crate::actor_bridge::review_reconcile::IN_REVIEW_RECONCILE_SOURCE;
        use impromptu_core::state::{CommitOp, Handle, NodePutReq};
        use std::time::Duration;

        // 1. `scope_standing_reviewer_watcher_targets` strips `reviewer` / `role:reviewer` /
        //    `type:reviewer` / `agent:reviewer` and distinct own-role forms, keeping `agent:<self>`
        //    and explicit non-role targets.
        let raw_targets = vec![
            "reviewer-warm-1".to_string(),
            "agent:reviewer-warm-1".to_string(),
            "reviewer".to_string(),
            "role:reviewer".to_string(),
            "ROLE:REVIEWER".to_string(),
            "type:reviewer".to_string(),
            "agent:reviewer".to_string(),
            "critic".to_string(),
            "role:critic".to_string(),
            "type:critic".to_string(),
            "agent:critic".to_string(),
            "node:task-7".to_string(),
        ];
        assert_eq!(
            scope_standing_reviewer_watcher_targets("reviewer-warm-1", Some("critic"), &raw_targets),
            vec!["agent:reviewer-warm-1".to_string(), "node:task-7".to_string()]
        );

        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("store.db");

        // 2. Malformed `[swarm.task_dispatch]` returns `Err` (no silent `.unwrap_or_default()`).
        let bad_cfg = dir.path().join("bad_td.toml");
        std::fs::write(
            &bad_cfg,
            format!(
                "[store]\npath = \"{}\"\nwatch = true\n\n[swarm.task_dispatch]\nenabled = \"not-a-bool\"\n",
                db.display()
            ),
        )
        .unwrap();
        let mut bad_ctx = Context::new();
        let err = wire_store_agent_lifecycle(
            &mut bad_ctx,
            StoreWiringOpts {
                cfg_path: Some(&bad_cfg),
                principal: Some("reviewer-warm-1"),
                role: Some("reviewer"),
                force_keep_alive_watch: true,
                ..Default::default()
            },
        )
        .err();
        assert!(
            err.is_some(),
            "malformed [swarm.task_dispatch] must fail closed instead of falling back"
        );

        // 3. Config gating: enabled=false, empty list, 1-entry list, multi-entry case-insensitive
        //    with/without `agent:` prefix.
        let dis_cfg = dir.path().join("disabled_td.toml");
        std::fs::write(
            &dis_cfg,
            "[swarm.task_dispatch]\nenabled = false\nstanding_reviewers = [\"reviewer-warm-1\"]\n",
        )
        .unwrap();
        assert!(load_standing_reviewers_from_config(Some(&dis_cfg)).unwrap().is_empty());

        let empty_cfg = dir.path().join("empty_td.toml");
        std::fs::write(
            &empty_cfg,
            "[swarm.task_dispatch]\nenabled = true\nstanding_reviewers = []\n",
        )
        .unwrap();
        assert!(load_standing_reviewers_from_config(Some(&empty_cfg)).unwrap().is_empty());

        let one_cfg = dir.path().join("one_td.toml");
        std::fs::write(
            &one_cfg,
            "[swarm.task_dispatch]\nenabled = true\nstanding_reviewers = [\"agent:Reviewer-Warm-1\"]\n",
        )
        .unwrap();
        let one_list = load_standing_reviewers_from_config(Some(&one_cfg)).unwrap();
        assert!(is_listed_standing_reviewer("reviewer-warm-1", &one_list));
        assert!(is_listed_standing_reviewer("agent:REVIEWER-WARM-1", &one_list));
        assert!(!is_listed_standing_reviewer("reviewer-task-9", &one_list));

        // 4. End-to-end `wire_store_agent_lifecycle`: pooled standing reviewer vs. unlisted
        //    standalone reviewer vs. non-primary attachment.
        let ok_cfg = dir.path().join("standing_rev.toml");
        std::fs::write(
            &ok_cfg,
            format!(
                "[store]\npath = \"{}\"\nwatch = false\nwatch_targets = []\n\n[swarm.task_dispatch]\nenabled = true\nstanding_reviewers = [\"agent:Reviewer-Warm-1\", \"reviewer-warm-2\"]\n",
                db.display()
            ),
        )
        .unwrap();

        let seed_store = RpcStoreOpener::default()
            .open(&impromptu_store::StoreTarget::Sqlite(db.clone()))
            .unwrap();
        configure_swarm_store(&seed_store);
        let lead = Caller::new("lead");
        for (id, rev_target) in [
            ("task-unassigned", None),
            ("task-role-only", Some(Handle::Role("reviewer".into()))),
            ("task-assigned-warm-1", Some(Handle::Agent("reviewer-warm-1".into()))),
        ] {
            let mut ops = vec![CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({"status": "in_review", "title": id}),
            }];
            if let Some(dst) = rev_target {
                ops.push(CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: id.into(),
                    dst,
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                });
            }
            seed_store.commit_as(&lead, &[], &ops).unwrap();
        }
        let base_seq = seed_store.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&seed_store, "reviewer-warm-1", base_seq).unwrap();
        crate::edges::watcher_cursor_set(&seed_store, "reviewer-standalone", base_seq).unwrap();

        // Emit one broad `role:reviewer` message and one direct `agent:reviewer-warm-1` message.
        let broad_msg = seed_store
            .emit_event(
                &lead,
                EVENT_KIND_MESSAGE,
                "role:reviewer",
                Some(json!({"message_id": "m-broad", "body": "role broadcast"})),
            )
            .unwrap();
        let direct_msg = seed_store
            .emit_event(
                &lead,
                EVENT_KIND_MESSAGE,
                "agent:reviewer-warm-1",
                Some(json!({"message_id": "m-direct", "body": "direct ping"})),
            )
            .unwrap();

        // Pooled standing reviewer (`reviewer-warm-1`):
        // - Installs `UnwrappedPrimaryWatcher`.
        // - Receives `direct_msg` (`agent:reviewer-warm-1`), NEVER `broad_msg` (`role:reviewer`).
        // - `InReviewReconciler` reconciles ONLY `task-assigned-warm-1` (`is_reviewer_role = false`).
        let mut warm_ctx = Context::new();
        let _wired_warm = wire_store_agent_lifecycle(
            &mut warm_ctx,
            StoreWiringOpts {
                cfg_path: Some(&ok_cfg),
                principal: Some("reviewer-warm-1"),
                role: Some("reviewer"),
                force_keep_alive_watch: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            warm_ctx.extensions.get::<UnwrappedPrimaryWatcher>().is_some(),
            "detached primary standing-reviewer watcher must install UnwrappedPrimaryWatcher"
        );
        let warm_events = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let we = Arc::clone(&warm_events);
        let warm_done = Arc::new(tokio::sync::Notify::new());
        let wd = Arc::clone(&warm_done);
        warm_ctx.on("cap-warm", [DEFAULT_STORE_EVENT_KIND, "external"], move |inp, _| {
            let mut g = lock_or_recover(&we);
            g.push((inp.event.kind.clone(), inp.event.payload.clone()));
            let saw_direct = g.iter().any(|(k, p)| {
                k == DEFAULT_STORE_EVENT_KIND && p["seq"].as_u64() == Some(direct_msg.seq)
            });
            let saw_rec = g.iter().any(|(k, p)| {
                k == "external" && p["source"].as_str() == Some(IN_REVIEW_RECONCILE_SOURCE)
            });
            if saw_direct && saw_rec {
                wd.notify_one();
            }
            async { Ok(Output::default()) }
        });
        // Mark `direct_msg` delivered + commit immediately so `has_unacked()` clears before
        // `InReviewReconciler`'s 1s startup sweep fires.
        let wd_stop = Arc::clone(&warm_done);
        warm_ctx.source(move |sink, stop| {
            let n = Arc::clone(&wd_stop);
            async move {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = n.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                }
                sink.push(Event::new("shutdown", json!({"force": false})));
            }
        });
        // Emit a synthetic `turn.done` right after `direct_msg` so `DeferredWatcherCursor` commits
        // and `InReviewReconciler` is not blocked by `has_unacked()`.
        warm_ctx.on("commit-direct", [DEFAULT_STORE_EVENT_KIND], move |inp, _| {
            let seq = inp.event.payload["seq"].as_u64().unwrap_or(0);
            async move {
                Ok(Output::default().with_emit(Event::new(
                    "turn.done",
                    json!({"turn": 1, "status": "completed", "seq": seq}),
                )))
            }
        });
        tokio::time::timeout(Duration::from_secs(8), warm_ctx.run())
            .await
            .expect("warm reviewer run")
            .unwrap();
        let captured = lock_or_recover(&warm_events).clone();
        assert!(
            captured.iter().any(|(k, p)| {
                k == DEFAULT_STORE_EVENT_KIND && p["seq"].as_u64() == Some(direct_msg.seq)
            }),
            "pooled standing reviewer must receive direct agent:<self> message"
        );
        assert!(
            !captured.iter().any(|(k, p)| {
                k == DEFAULT_STORE_EVENT_KIND && p["seq"].as_u64() == Some(broad_msg.seq)
            }),
            "pooled standing reviewer must not subscribe to raw role:reviewer target"
        );
        let rec_ev = captured
            .iter()
            .find(|(k, p)| {
                k == "external" && p["source"].as_str() == Some(IN_REVIEW_RECONCILE_SOURCE)
            })
            .expect("pooled standing reviewer must still reconcile explicit review_by tasks");
        let rec_ids: Vec<&str> = rec_ev.1["task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            rec_ids,
            vec!["task-assigned-warm-1"],
            "pooled standing reviewer reconciler must ignore unassigned and role:reviewer tasks"
        );

        // Unlisted standalone reviewer (`reviewer-standalone`) with the same config:
        // STILL receives `broad_msg` (`role:reviewer`) and reconciles unassigned + role:reviewer tasks.
        let mut solo_ctx = Context::new();
        let _wired_solo = wire_store_agent_lifecycle(
            &mut solo_ctx,
            StoreWiringOpts {
                cfg_path: Some(&ok_cfg),
                principal: Some("reviewer-standalone"),
                role: Some("reviewer"),
                force_keep_alive_watch: true,
                ..Default::default()
            },
        )
        .unwrap();
        let solo_events = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let se = Arc::clone(&solo_events);
        let solo_done = Arc::new(tokio::sync::Notify::new());
        let sd = Arc::clone(&solo_done);
        solo_ctx.on("cap-solo", [DEFAULT_STORE_EVENT_KIND, "external"], move |inp, _| {
            let mut g = lock_or_recover(&se);
            g.push((inp.event.kind.clone(), inp.event.payload.clone()));
            let saw_broad = g.iter().any(|(k, p)| {
                k == DEFAULT_STORE_EVENT_KIND && p["seq"].as_u64() == Some(broad_msg.seq)
            });
            let saw_rec = g.iter().any(|(k, p)| {
                k == "external" && p["source"].as_str() == Some(IN_REVIEW_RECONCILE_SOURCE)
            });
            if saw_broad && saw_rec {
                sd.notify_one();
            }
            async { Ok(Output::default()) }
        });
        solo_ctx.on("commit-solo", [DEFAULT_STORE_EVENT_KIND], move |inp, _| {
            let seq = inp.event.payload["seq"].as_u64().unwrap_or(0);
            async move {
                Ok(Output::default().with_emit(Event::new(
                    "turn.done",
                    json!({"turn": 1, "status": "completed", "seq": seq}),
                )))
            }
        });
        let sd_stop = Arc::clone(&solo_done);
        solo_ctx.source(move |sink, stop| {
            let n = Arc::clone(&sd_stop);
            async move {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = n.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                }
                sink.push(Event::new("shutdown", json!({"force": false})));
            }
        });
        tokio::time::timeout(Duration::from_secs(8), solo_ctx.run())
            .await
            .expect("standalone reviewer run")
            .unwrap();
        let solo_cap = lock_or_recover(&solo_events).clone();
        assert!(
            solo_cap.iter().any(|(k, p)| {
                k == DEFAULT_STORE_EVENT_KIND && p["seq"].as_u64() == Some(broad_msg.seq)
            }),
            "unlisted standalone reviewer must still receive raw role:reviewer messages"
        );
        let solo_rec = solo_cap
            .iter()
            .find(|(k, p)| {
                k == "external" && p["source"].as_str() == Some(IN_REVIEW_RECONCILE_SOURCE)
            })
            .expect("standalone reviewer must reconcile in_review tasks");
        let solo_ids: Vec<&str> = solo_rec.1["task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            solo_ids.contains(&"task-unassigned") && solo_ids.contains(&"task-role-only"),
            "standalone reviewer must still reconcile unassigned and role:reviewer tasks, got {solo_ids:?}"
        );

        // Non-primary attachment on a listed standing reviewer stays unscoped: receives
        // `role:reviewer` messages and reconciles unassigned tasks.
        let sec_db = dir.path().join("secondary.db");
        let sec_store = RpcStoreOpener::default()
            .open(&impromptu_store::StoreTarget::Sqlite(sec_db.clone()))
            .unwrap();
        configure_swarm_store(&sec_store);
        sec_store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("task-sec-unassigned".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    body: json!({"status": "in_review", "title": "sec"}),
                    expected_version: None,
                },
            )
            .unwrap();
        let sec_base = sec_store.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&sec_store, "reviewer-warm-1", sec_base).unwrap();
        let multi_cfg = dir.path().join("multi_standing_rev.toml");
        std::fs::write(
            &multi_cfg,
            format!(
                "[store]\npath = \"{}\"\nwatch = false\n\n[[store.attachments]]\nalias = \"team\"\npath = \"{}\"\nwatch = true\nrole = \"reviewer\"\n\n[swarm.task_dispatch]\nenabled = true\nstanding_reviewers = [\"reviewer-warm-1\"]\n",
                db.display(),
                sec_db.display()
            ),
        )
        .unwrap();
        let mut multi_ctx = Context::new();
        let _wired_multi = wire_store_agent_lifecycle(
            &mut multi_ctx,
            StoreWiringOpts {
                cfg_path: Some(&multi_cfg),
                principal: Some("reviewer-warm-1"),
                role: Some("reviewer"),
                ..Default::default()
            },
        )
        .unwrap();
        let multi_events = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let me = Arc::clone(&multi_events);
        let multi_done = Arc::new(tokio::sync::Notify::new());
        let md = Arc::clone(&multi_done);
        let sec_broad_seq = Arc::new(Mutex::new(0u64));
        let sbs_cap = Arc::clone(&sec_broad_seq);
        let sec_store_emit = sec_store.clone();
        let sbs_emit = Arc::clone(&sec_broad_seq);
        multi_ctx.on("cap-multi", [DEFAULT_STORE_EVENT_KIND, "external"], move |inp, _| {
            let mut emit_broad = false;
            {
                let mut g = lock_or_recover(&me);
                g.push((inp.event.kind.clone(), inp.event.payload.clone()));
                let saw_sec_rec = g.iter().any(|(k, p)| {
                    k == "external"
                        && p["source"].as_str() == Some(IN_REVIEW_RECONCILE_SOURCE)
                        && p["task_ids"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|v| v == "task-sec-unassigned"))
                });
                let cur_seq = *lock_or_recover(&sbs_cap);
                if saw_sec_rec && cur_seq == 0 {
                    emit_broad = true;
                }
                let saw_sec_broad = cur_seq > 0
                    && g.iter().any(|(k, p)| {
                        k == DEFAULT_STORE_EVENT_KIND
                            && p["store_alias"].as_str() == Some("team")
                            && p["seq"].as_u64() == Some(cur_seq)
                    });
                if saw_sec_broad && saw_sec_rec {
                    md.notify_one();
                }
            }
            let st_e = sec_store_emit.clone();
            let sbs_e = Arc::clone(&sbs_emit);
            async move {
                if emit_broad {
                    let ev = st_e
                        .emit_event(
                            &Caller::new("lead"),
                            EVENT_KIND_MESSAGE,
                            "role:reviewer",
                            Some(json!({"message_id": "m-sec-broad", "body": "sec role broadcast"})),
                        )
                        .unwrap();
                    *lock_or_recover(&sbs_e) = ev.seq;
                }
                Ok(Output::default())
            }
        });
        let md_stop = Arc::clone(&multi_done);
        multi_ctx.source(move |sink, stop| {
            let n = Arc::clone(&md_stop);
            async move {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = n.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                }
                sink.push(Event::new("shutdown", json!({"force": false})));
            }
        });
        tokio::time::timeout(Duration::from_secs(8), multi_ctx.run())
            .await
            .expect("multi-store standing reviewer run")
            .unwrap();
        let multi_cap = lock_or_recover(&multi_events).clone();
        let expected_sec_broad_seq = *lock_or_recover(&sec_broad_seq);
        assert!(expected_sec_broad_seq > 0, "reconciler must fire and trigger sec_broad emit");
        assert!(
            multi_cap.iter().any(|(k, p)| {
                k == DEFAULT_STORE_EVENT_KIND
                    && p["store_alias"].as_str() == Some("team")
                    && p["seq"].as_u64() == Some(expected_sec_broad_seq)
            }),
            "non-primary attachment must stay unscoped and receive role:reviewer events"
        );
        assert!(
            multi_cap.iter().any(|(k, p)| {
                k == "external"
                    && p["source"].as_str() == Some(IN_REVIEW_RECONCILE_SOURCE)
                    && p["task_ids"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == "task-sec-unassigned"))
            }),
            "non-primary attachment reconciler must keep is_reviewer_role = true"
        );
    }

    #[tokio::test]
    async fn standing_reviewer_suppresses_broadcast_wakes_while_preserving_direct_human_urgent_and_shutdown()
    {
        use crate::activity::META_FORK_CONSUMED_SEQS;
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::EVENT_KIND_MESSAGE;
        use impromptu_store::watcher::build_mid_turn_preview_event;
        use impromptu_core::state::STORE_PRINCIPAL;

        let store = in_memory_store();
        store.seed_owner("human:owner").unwrap();
        configure_swarm_store(&store);
        let admin = Caller::raw("human:owner");
        let worker = Caller::new("worker-1");
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("reviewer-warm-1".into()),
                handles: vec!["agent:reviewer-warm-1".into(), "role:reviewer".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let emit_wake = |payload: Value| {
            store
                .emit_event(
                    &Caller::raw(STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:reviewer-warm-1",
                    Some(payload),
                )
                .unwrap()
        };
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        let w_broadcast = emit_wake(json!({
            "target": "agent:reviewer-warm-1",
            "actor_kind": "agent",
            "actor": "agent:worker-1",
            "reason": "role:reviewer",
            "urgent": false,
            "node_id": "post-1",
            "items": [
                {
                    "actor_kind": "agent",
                    "actor": "agent:worker-1",
                    "reason": "role:reviewer",
                    "node_id": "post-1",
                }
            ]
        }));
        let w_broadcast_empty_items = emit_wake(json!({
            "target": "agent:reviewer-warm-1",
            "actor_kind": "agent",
            "actor": "agent:worker-1",
            "reason": "role:reviewer",
            "urgent": false,
            "node_id": "post-2",
            "items": []
        }));
        let w_coalesced_mixed = emit_wake(json!({
            "target": "agent:reviewer-warm-1",
            "actor_kind": "agent",
            "actor": "agent:worker-1",
            "reason": "coalesced",
            "urgent": false,
            "node_id": "post-3",
            "items": [
                { "actor_kind": "agent", "actor": "agent:worker-1", "reason": "role:reviewer", "node_id": "post-3" },
                { "actor_kind": "agent", "actor": "agent:worker-1", "reason": "mention", "node_id": "post-4" }
            ]
        }));
        let w_human_kind = emit_wake(json!({
            "target": "agent:reviewer-warm-1",
            "actor_kind": "human",
            "actor": "human:owner",
            "reason": "role:reviewer",
            "urgent": false,
            "node_id": "post-5",
        }));
        let w_urgent = emit_wake(json!({
            "target": "agent:reviewer-warm-1",
            "actor_kind": "agent",
            "actor": "agent:worker-1",
            "reason": "role:reviewer",
            "urgent": true,
            "node_id": "post-6",
        }));
        let direct_msg = store
            .emit_event(
                &worker,
                EVENT_KIND_MESSAGE,
                "agent:reviewer-warm-1",
                Some(json!({"message_id": "m-direct-1", "body": "direct"})),
            )
            .unwrap();
        let shut_canon = store
            .emit_event(&admin, "shutdown", "agent:reviewer-warm-1", Some(json!({"force": false})))
            .unwrap();
        let shut_bare = store
            .emit_event(&admin, "shutdown", "reviewer-warm-1", Some(json!({"force": false})))
            .unwrap();

        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let busy = AtomicBool::new(true);
        let stop = CancellationToken::new();
        let ro_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "reviewer-warm-1".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("reviewer-warm-1"),
                filter: with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
                    targets: vec!["agent:reviewer-warm-1".into()],
                    ..Default::default()
                }),
                turn: true,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:reviewer-warm-1".into(), "reviewer-warm-1".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: Some("reviewer".into()),
        };

        // Suppressed on both idle `store.event` and mid-turn `steer` (omitting nested `payload`),
        // with zero writes on a `read_only` store.
        for se in [&w_broadcast, &w_broadcast_empty_items] {
            assert!(matches!(
                should_suppress_for_fork(
                    &ro_spec,
                    &slot,
                    "agent:reviewer-warm-1",
                    &wrap(se),
                    &idle,
                    0,
                    &stop
                )
                .await,
                ForkSuppress::AckNow
            ));
            let steer_ev = build_mid_turn_preview_event(se, Some("default"));
            assert!(steer_ev.payload.get("payload").is_none());
            assert!(matches!(
                should_suppress_for_fork(
                    &ro_spec,
                    &slot,
                    "agent:reviewer-warm-1",
                    &steer_ev,
                    &busy,
                    0,
                    &stop
                )
                .await,
                ForkSuppress::AckNow
            ));
        }
        let actor_after = actor_get(&store, "reviewer-warm-1").unwrap().unwrap();
        assert!(
            actor_after.meta.get(META_FORK_CONSUMED_SEQS).is_none(),
            "read_only store must not write fork_consumed_seqs on suppressed broadcast wakes"
        );
        assert_eq!(crate::edges::watcher_cursor_get(&store, "reviewer-warm-1").unwrap(), None);

        // Coalesced mixed, human-authored, urgent, interrupt, direct message, and shutdowns deliver.
        for (label, ev) in [
            ("coalesced_mixed", wrap(&w_coalesced_mixed)),
            ("coalesced_mixed_steer", build_mid_turn_preview_event(&w_coalesced_mixed, Some("default"))),
            ("human_kind", wrap(&w_human_kind)),
            ("urgent", wrap(&w_urgent)),
            (
                "interrupt",
                Event::new(
                    EVENT_KIND_INTERRUPT,
                    json!({
                        "seq": w_urgent.seq,
                        "kind": EVENT_WAKE_DELIVER,
                        "target": "agent:reviewer-warm-1",
                        "payload": w_urgent.payload,
                    }),
                ),
            ),
            ("direct_msg", wrap(&direct_msg)),
            ("shut_canon", wrap(&shut_canon)),
            ("shut_bare", wrap(&shut_bare)),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &ro_spec,
                        &slot,
                        "agent:reviewer-warm-1",
                        &ev,
                        &idle,
                        0,
                        &stop
                    )
                    .await,
                    ForkSuppress::Deliver { .. }
                ),
                "{label} must still deliver to pooled standing reviewer"
            );
        }
        for shut_se in [&shut_canon, &shut_bare] {
            assert!(
                maybe_build_shutdown_event(
                    &wrap(shut_se),
                    "default",
                    "reviewer-warm-1",
                    &ro_spec.shutdown_targets,
                    &ro_spec.control_kinds,
                )
                .is_some(),
                "shutdown targeting {} must build shutdown event",
                shut_se.target
            );
        }

        // Unscoped (standalone) reviewer still receives `reason: "role:reviewer"` wake.
        let standalone_spec = ForkAwareWatcherSpec { standing_reviewer_role: None, ..ro_spec };
        assert!(matches!(
            should_suppress_for_fork(
                &standalone_spec,
                &slot,
                "agent:reviewer-warm-1",
                &wrap(&w_broadcast),
                &idle,
                0,
                &stop
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn standing_reviewer_dedups_dispatch_companions_across_batches_restarts_manual_and_r2() {
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::EDGE_KIND_REVIEW_BY;
        use crate::role_pool::{PoolBinding, EVENT_ROLE_DISPATCHED};
        use impromptu_store::watcher::build_mid_turn_preview_event;
        use impromptu_core::state::{CommitOp, Handle, STORE_PRINCIPAL};
        use std::time::{Duration, Instant};

        let store = in_memory_store();
        store.seed_owner("human:owner").unwrap();
        configure_swarm_store(&store);
        let lead = Caller::new("lead");
        let admin = Caller::raw("human:owner");
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("reviewer-warm-1".into()),
                handles: vec!["agent:reviewer-warm-1".into(), "role:reviewer".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let base_seq = store.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&store, "reviewer-warm-1", base_seq).unwrap();

        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        // Emit the 4-event `dispatch_standing_reviewers` sequence for `task-1`:
        // 1) primary `wake.deliver` (`source = "task_dispatch:standing_reviewer"`)
        let w1 = store
            .emit_event(
                &lead,
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "reason": "review_requested",
                    "source": STANDING_REVIEWER_DISPATCH_SOURCE,
                    "node_id": "task-1",
                    "task_id": "task-1",
                    "round": 1,
                    "seat": 0,
                    "principal": "reviewer-warm-1",
                    "text": "Review task-1",
                })),
            )
            .unwrap();
        // 2) paired `edge.put(review_by, task-1 -> agent:reviewer-warm-1)`
        let e1 = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-1".into(),
                    dst: Handle::Agent("reviewer-warm-1".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap()
            .events
            .remove(0);
        // 3) `role_pool.dispatched` receipt (`standing: true`, `binding: "task_review"`)
        let r1 = store
            .emit_event(
                &lead,
                EVENT_ROLE_DISPATCHED,
                "node:task-1",
                Some(json!({
                    "role": "reviewer",
                    "binding": PoolBinding::TaskReview.as_str(),
                    "lifecycle": "standing",
                    "scope_kind": "task",
                    "scope_id": "task-1",
                    "task_id": "task-1",
                    "seat": 0,
                    "principal": "reviewer-warm-1",
                    "round": 1,
                    "attempt": 1,
                    "standing": true,
                })),
            )
            .unwrap();
        // 4) delayed `WakeRouter` `wake.deliver(reason="review_requested", source_seq=e1.seq)`
        let w2 = store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "actor": "agent:lead",
                    "reason": "review_requested",
                    "source_seq": e1.seq,
                    "node_id": "task-1",
                    "items": [
                        {
                            "actor_kind": "agent",
                            "actor": "agent:lead",
                            "reason": "review_requested",
                            "source_seq": e1.seq,
                            "node_id": "task-1",
                        }
                    ]
                })),
            )
            .unwrap();

        // Also emit:
        // - Manual `edge.put(review_by, task-2)` + its `WakeRouter` wake (no standing dispatch wake)
        // - Round 2 `task_dispatch:standing_reviewer` wake for `task-1`
        // - Coalesced wake combining `e1.seq` (covered) with an uncovered `mention` item
        let manual_e2 = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-2".into(),
                    dst: Handle::Agent("reviewer-warm-1".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap()
            .events
            .remove(0);
        let manual_w2 = store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "actor": "agent:lead",
                    "reason": "review_requested",
                    "source_seq": manual_e2.seq,
                    "node_id": "task-2",
                })),
            )
            .unwrap();
        let w1_r2 = store
            .emit_event(
                &lead,
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "reason": "review_requested",
                    "source": STANDING_REVIEWER_DISPATCH_SOURCE,
                    "node_id": "task-1",
                    "task_id": "task-1",
                    "round": 2,
                    "seat": 0,
                    "principal": "reviewer-warm-1",
                    "text": "Review task-1 round 2",
                })),
            )
            .unwrap();
        let coalesced_mixed = store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "actor": "agent:lead",
                    "reason": "coalesced",
                    "items": [
                        {
                            "actor_kind": "agent",
                            "actor": "agent:lead",
                            "reason": "review_requested",
                            "source_seq": e1.seq,
                            "node_id": "task-1",
                        },
                        {
                            "actor_kind": "agent",
                            "actor": "agent:worker-1",
                            "reason": "mention",
                            "node_id": "msg-uncovered",
                        }
                    ]
                })),
            )
            .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let busy = AtomicBool::new(true);
        let stop = CancellationToken::new();
        let filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:reviewer-warm-1".into()],
            ..Default::default()
        });
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "reviewer-warm-1".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("reviewer-warm-1"),
                filter,
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks {
                    deferred: Some(Arc::clone(&cursor)),
                    read_only: false,
                })),
                ..Default::default()
            },
            shutdown_targets: vec!["agent:reviewer-warm-1".into(), "reviewer-warm-1".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: Some("reviewer".into()),
        };

        // 1. Direct checks: same-batch, separate-batch, mid-turn `steer`, and boot replay.
        let batch_slice = vec![w1.clone(), e1.clone(), r1.clone(), w2.clone()];
        for (mode, batch_ev, boot_head) in [
            ("same_batch", batch_slice.as_slice(), 0u64),
            ("separate_batch", &[][..], 0u64),
            ("boot_replay", &[][..], coalesced_mixed.seq),
        ] {
            let idle_ctx = ForkCheckCtx {
                spec: &spec,
                slot: &slot,
                self_canon: "agent:reviewer-warm-1",
                turn_active: &idle,
                progress: None,
                boot_head_seq: boot_head,
                stop: &stop,
                batch_actor: None,
                batch_events: batch_ev,
                batch_window: None,
                delivered_lru: None,
                allow_grace_hold: false,
            };
            let busy_ctx = ForkCheckCtx {
                spec: &spec,
                slot: &slot,
                self_canon: "agent:reviewer-warm-1",
                turn_active: &busy,
                progress: None,
                boot_head_seq: boot_head,
                stop: &stop,
                batch_actor: None,
                batch_events: batch_ev,
                batch_window: None,
                delivered_lru: None,
                allow_grace_hold: false,
            };
            assert!(
                matches!(
                    should_suppress_for_fork_ctx(&idle_ctx, &wrap(&w1)).await,
                    ForkSuppress::Deliver { .. }
                ),
                "{mode}: primary dispatch wake must deliver"
            );
            for (name, comp) in [("edge.put", &e1), ("role_pool.dispatched", &r1), ("delayed_wake", &w2)]
            {
                let res = should_suppress_for_fork_ctx(&idle_ctx, &wrap(comp)).await;
                assert!(
                    matches!(res, ForkSuppress::AckCompanion { covering_seq } if covering_seq == w1.seq),
                    "{mode}: {name} store.event must return AckCompanion({}) while w1 unacked",
                    w1.seq
                );
                let steer_res = should_suppress_for_fork_ctx(
                    &busy_ctx,
                    &build_mid_turn_preview_event(comp, Some("default")),
                )
                .await;
                assert!(
                    matches!(steer_res, ForkSuppress::AckCompanion { covering_seq } if covering_seq == w1.seq),
                    "{mode}: {name} mid-turn steer must return AckCompanion({}) while w1 unacked",
                    w1.seq
                );
            }
            // Manual `review_by`, its wake, Round 2 dispatch wake, and mixed coalesced wake deliver.
            for (name, keep) in [
                ("manual_edge", &manual_e2),
                ("manual_wake", &manual_w2),
                ("round2_wake", &w1_r2),
                ("coalesced_mixed", &coalesced_mixed),
            ] {
                assert!(
                    matches!(
                        should_suppress_for_fork_ctx(&idle_ctx, &wrap(keep)).await,
                        ForkSuppress::Deliver { .. }
                    ),
                    "{mode}: {name} must still deliver"
                );
            }
        }

        // 2. End-to-end `run_fork_aware_watcher` + `DeferredWatcherCursor` ordering on a fresh store:
        //    Only `w1` delivers; cursor stays < `w1.seq` while `w1` is unacked (even after
        //    companions are acked), and advances cleanly past all 4 + trailing broadcast wake once
        //    `w1` commits.
        let st2 = in_memory_store();
        st2.seed_owner("human:owner").unwrap();
        configure_swarm_store(&st2);
        actor_upsert(
            &st2,
            &admin,
            ActorUpsertReq {
                id: Some("reviewer-warm-1".into()),
                handles: vec!["agent:reviewer-warm-1".into(), "role:reviewer".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let b2 = st2.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&st2, "reviewer-warm-1", b2).unwrap();

        let dw1 = st2
            .emit_event(
                &lead,
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "reason": "review_requested",
                    "source": STANDING_REVIEWER_DISPATCH_SOURCE,
                    "node_id": "task-1",
                    "task_id": "task-1",
                    "round": 1,
                    "principal": "reviewer-warm-1",
                })),
            )
            .unwrap();
        let de1 = st2
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-1".into(),
                    dst: Handle::Agent("reviewer-warm-1".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap()
            .events
            .remove(0);
        let _dr1 = st2
            .emit_event(
                &lead,
                EVENT_ROLE_DISPATCHED,
                "node:task-1",
                Some(json!({
                    "role": "reviewer",
                    "binding": PoolBinding::TaskReview.as_str(),
                    "task_id": "task-1",
                    "principal": "reviewer-warm-1",
                    "standing": true,
                })),
            )
            .unwrap();
        let dw2 = st2
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "actor": "agent:lead",
                    "reason": "review_requested",
                    "source_seq": de1.seq,
                    "node_id": "task-1",
                })),
            )
            .unwrap();

        let cur2 = Arc::new(DeferredWatcherCursor::default());
        let spec2 = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            store: crate::test_store_host::wrap_test_store(st2.clone()),
            cfg: StoreWatcherConfig {
                caller: Caller::new("reviewer-warm-1"),
                filter: with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
                    targets: vec!["agent:reviewer-warm-1".into()],
                    exclude_actor: Some("reviewer-warm-1".into()),
                    ..Default::default()
                }),
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks {
                    deferred: Some(Arc::clone(&cur2)),
                    read_only: false,
                })),
                ..Default::default()
            },
            cursor: Some(Arc::clone(&cur2)),
            ..spec
        };
        let sink = EventQueue::default();
        let wstop = CancellationToken::new();
        let ta2 = Arc::new(AtomicBool::new(false));
        let wh = tokio::spawn(run_fork_aware_watcher(
            spec2,
            RoleForkWatcherSlot::default(),
            Arc::clone(&ta2),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            sink.clone(),
            wstop.clone(),
        ));
        let dl = Instant::now() + Duration::from_secs(3);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let emitted = sink.drain_where(|_| true);
        let emitted_seqs: Vec<u64> =
            emitted.iter().filter_map(|e| e.payload["seq"].as_u64()).collect();
        assert_eq!(
            emitted_seqs,
            vec![dw1.seq],
            "only the primary standing-reviewer wake must be delivered (3 companions dropped)"
        );
        let cur_before_commit =
            crate::edges::watcher_cursor_get(&st2, "reviewer-warm-1").unwrap().unwrap_or(0);
        assert!(
            cur_before_commit < dw1.seq,
            "cursor ({cur_before_commit}) must not advance past unacked dw1 ({})",
            dw1.seq
        );

        // Commit `dw1` -> cursor advances past `dw2.seq`.
        assert!(cur2.mark_delivered(dw1.seq));
        cur2.commit_turn(&st2, "reviewer-warm-1").unwrap();
        assert_eq!(
            crate::edges::watcher_cursor_get(&st2, "reviewer-warm-1").unwrap(),
            Some(dw2.seq),
            "committing dw1 must advance cursor cleanly past all suppressed companions"
        );

        // Emit a trailing broadcast `role:reviewer` wake after commit -> suppressed and cursor
        // advances immediately without stalling.
        let bc_after = st2
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "actor": "agent:worker-1",
                    "reason": "role:reviewer",
                    "urgent": false,
                    "node_id": "post-after",
                })),
            )
            .unwrap();
        let dl2 = Instant::now() + Duration::from_secs(3);
        while crate::edges::watcher_cursor_get(&st2, "reviewer-warm-1").unwrap()
            != Some(bc_after.seq)
            && Instant::now() < dl2
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            crate::edges::watcher_cursor_get(&st2, "reviewer-warm-1").unwrap(),
            Some(bc_after.seq),
            "suppressed broadcast wake must advance DeferredWatcherCursor without stalling"
        );
        assert!(
            sink.drain_where(|_| true).is_empty(),
            "suppressed broadcast wake must not emit to sink"
        );

        wstop.cancel();
        let _ = wh.await;
    }

    #[tokio::test]
    async fn standing_reviewer_handles_node_put_review_requested_and_intervening_edge_delete() {
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::EDGE_KIND_REVIEW_BY;
        use impromptu_store::watcher::build_mid_turn_preview_event;
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
            StoreReadResult, StoreSubscription, TableSchema, STORE_PRINCIPAL,
        };
        use impromptu_store::MemoryBackend;
        use std::sync::atomic::AtomicUsize;

        struct EdgeFailOrCountBackend {
            inner: MemoryBackend,
            fail_edges: AtomicBool,
            commits: Arc<AtomicUsize>,
        }
        impl StoreBackend for EdgeFailOrCountBackend {
            fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
                if self.fail_edges.load(Ordering::SeqCst) && matches!(q, StoreRead::Edges { .. }) {
                    return Err("simulated edge read failure".into());
                }
                self.inner.read(q)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.commits.fetch_add(1, Ordering::SeqCst);
                self.inner.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(spec)
            }
            fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
                self.inner.ensure_table_spec(spec)
            }
        }

        let commits = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(EdgeFailOrCountBackend {
            inner: MemoryBackend::new(),
            fail_edges: AtomicBool::new(false),
            commits: Arc::clone(&commits),
        });
        let store = Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
        store.seed_owner("human:owner").unwrap();
        configure_swarm_store(&store);
        let admin = Caller::raw("human:owner");
        let lead = Caller::new("lead");
        let worker = Caller::new("worker-1");
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("reviewer-warm-2".into()),
                handles: vec!["agent:reviewer-warm-2".into(), "role:reviewer".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };
        let emit_review_wake = |src_seq: u64, node_id: &str, actor: &str, urgent: bool| {
            store
                .emit_event(
                    &Caller::raw(STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:reviewer-warm-2",
                    Some(json!({
                        "target": "agent:reviewer-warm-2",
                        "actor_kind": if is_human_actor_ref(actor) { "human" } else { "agent" },
                        "actor": actor,
                        "reason": crate::waiting::WAIT_REASON_REVIEW_REQUESTED,
                        "urgent": urgent,
                        "source_seq": src_seq,
                        "node_id": node_id,
                        "items": [{
                            "actor_kind": if is_human_actor_ref(actor) { "human" } else { "agent" },
                            "actor": actor,
                            "reason": crate::waiting::WAIT_REASON_REVIEW_REQUESTED,
                            "urgent": urgent,
                            "source_seq": src_seq,
                            "node_id": node_id,
                        }]
                    })),
                )
                .unwrap()
        };

        let put_in_review_node = |id: &str, title: &str| {
            store
                .commit_as(
                    &worker,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["task".into(), "status:in_review".into()],
                        owner: "agent:worker-1".into(),
                        body: json!({ "title": title, "status": "in_review" }),
                    }],
                )
                .unwrap()
                .events
                .into_iter()
                .find(|e| e.kind == "node.put")
                .unwrap()
        };

        // EC1 (watcher half): live `review_by -> reviewer-warm-2`, worker `node.put`, covering
        // `task_dispatch:standing_reviewer` wake, >64 filler events, then delayed `node.put` wake.
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-r2".into(),
                    dst: Handle::Agent("reviewer-warm-2".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap();
        let np_r2 = put_in_review_node("task-r2", "R2");
        let disp_r2 = store
            .emit_event(
                &lead,
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-2",
                Some(json!({
                    "target": "agent:reviewer-warm-2",
                    "actor_kind": "agent",
                    "reason": crate::waiting::WAIT_REASON_REVIEW_REQUESTED,
                    "source": STANDING_REVIEWER_DISPATCH_SOURCE,
                    "task_id": "task-r2",
                    "node_id": "task-r2",
                    "round": 2,
                })),
            )
            .unwrap();
        // Emit > STANDING_DISPATCH_LOOKBACK_SEQS (64) unrelated events between dispatch and flush.
        for i in 0..75 {
            store
                .emit_event(&worker, "noop.filler", "node:other", Some(json!({ "i": i })))
                .unwrap();
        }
        let delayed_r2 = emit_review_wake(np_r2.seq, "task-r2", "agent:worker-1", false);

        // EC2: Seat rotated off `reviewer-warm-2` (`edge.deleted` + put to `reviewer-warm-1`),
        // delayed `node.put` wake arrives for `reviewer-warm-2`.
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-rot".into(),
                    dst: Handle::Agent("reviewer-warm-2".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap();
        let np_rot = put_in_review_node("task-rot", "Rot");
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::DeleteEdge {
                        actor: "agent:lead".into(),
                        src: "task-rot".into(),
                        dst: Handle::Agent("reviewer-warm-2".into()),
                        kind: Some(EDGE_KIND_REVIEW_BY.into()),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: "task-rot".into(),
                        dst: Handle::Agent("reviewer-warm-1".into()),
                        kind: Some(EDGE_KIND_REVIEW_BY.into()),
                    },
                ],
            )
            .unwrap();
        let delayed_rot = emit_review_wake(np_rot.seq, "task-rot", "agent:worker-1", false);

        // EC2 (reverse edge direction): `src = agent:reviewer-warm-2, dst = node:task-rev-live`
        // counts as live (so without covering dispatch wake it delivers).
        store
            .commit_as(
                &Caller::new("reviewer-warm-2"),
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:reviewer-warm-2".into(),
                    src: "agent:reviewer-warm-2".into(),
                    dst: Handle::Node("task-rev-live".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap();
        let np_rev_live = put_in_review_node("task-rev-live", "RevLive");
        let wake_rev_live =
            emit_review_wake(np_rev_live.seq, "task-rev-live", "agent:worker-1", false);

        // EC4a: Pinned/manual `review_by -> reviewer-warm-2` + `node.put` wake with NO covering
        // dispatch wake delivers normally.
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-manual".into(),
                    dst: Handle::Agent("reviewer-warm-2".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap();
        let np_manual = put_in_review_node("task-manual", "Manual");
        let wake_manual = emit_review_wake(np_manual.seq, "task-manual", "agent:worker-1", false);

        // EC4b: Intervening `edge.deleted(review_by)` invalidates an earlier standing dispatch wake
        // for BOTH a subsequent manual `edge.put(review_by)` AND a `node.put` wake.
        let np_del = put_in_review_node("task-del", "Del");
        let _disp_before_del = store
            .emit_event(
                &lead,
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-2",
                Some(json!({
                    "target": "agent:reviewer-warm-2",
                    "actor_kind": "agent",
                    "reason": crate::waiting::WAIT_REASON_REVIEW_REQUESTED,
                    "source": STANDING_REVIEWER_DISPATCH_SOURCE,
                    "task_id": "task-del",
                    "node_id": "task-del",
                })),
            )
            .unwrap();
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-del".into(),
                    dst: Handle::Agent("reviewer-warm-2".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap();
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::DeleteEdge {
                    actor: "agent:lead".into(),
                    src: "task-del".into(),
                    dst: Handle::Agent("reviewer-warm-2".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap();
        let manual_repin_edge = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-del".into(),
                    dst: Handle::Agent("reviewer-warm-2".into()),
                    kind: Some(EDGE_KIND_REVIEW_BY.into()),
                }],
            )
            .unwrap()
            .events
            .remove(0);
        let wake_after_del_edge =
            emit_review_wake(manual_repin_edge.seq, "task-del", "agent:lead", false);
        let wake_after_del_np = emit_review_wake(np_del.seq, "task-del", "agent:worker-1", false);

        // EC4c: Human, urgent, missing-task-id `node.put`, and coalesced mixed wake all deliver.
        let wake_human = emit_review_wake(np_rot.seq, "task-rot", "human:owner", false);
        let wake_urgent = emit_review_wake(np_rot.seq, "task-rot", "agent:worker-1", true);
        let bad_np = store
            .emit_event(&Caller::store(), "node.put", "agent:not-a-node", Some(json!({})))
            .unwrap();
        let wake_missing_tid = emit_review_wake(bad_np.seq, "", "agent:worker-1", false);
        let coalesced_mixed = store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-2",
                Some(json!({
                    "target": "agent:reviewer-warm-2",
                    "actor_kind": "agent",
                    "actor": "agent:worker-1",
                    "reason": "coalesced",
                    "items": [
                        {
                            "actor_kind": "agent",
                            "actor": "agent:worker-1",
                            "reason": crate::waiting::WAIT_REASON_REVIEW_REQUESTED,
                            "source_seq": np_rot.seq,
                            "node_id": "task-rot",
                        },
                        {
                            "actor_kind": "agent",
                            "actor": "agent:worker-1",
                            "reason": "mention",
                            "node_id": "msg-1",
                        }
                    ]
                })),
            )
            .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let busy = AtomicBool::new(true);
        let stop = CancellationToken::new();
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "reviewer-warm-2".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("reviewer-warm-2"),
                filter: with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
                    targets: vec!["agent:reviewer-warm-2".into()],
                    ..Default::default()
                }),
                turn: true,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:reviewer-warm-2".into(), "reviewer-warm-2".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: Some("reviewer".into()),
        };

        let idle_ctx = ForkCheckCtx {
            spec: &spec,
            slot: &slot,
            self_canon: "agent:reviewer-warm-2",
            turn_active: &idle,
            progress: None,
            boot_head_seq: 0,
            stop: &stop,
            batch_actor: None,
            batch_events: &[],
            batch_window: None,
            delivered_lru: None,
            allow_grace_hold: false,
        };
        let busy_ctx = ForkCheckCtx { turn_active: &busy, ..idle_ctx };

        let commits_before = commits.load(Ordering::SeqCst);

        // EC1: delayed `node.put` wake covered by `disp_r2` (>64 seqs earlier) returns AckCompanion
        // while `disp_r2` is unsettled, then AckNow once `disp_r2` completes.
        assert!(matches!(
            should_suppress_for_fork_ctx(&idle_ctx, &wrap(&delayed_r2)).await,
            ForkSuppress::AckCompanion { covering_seq } if covering_seq == disp_r2.seq
        ));
        assert!(matches!(
            should_suppress_for_fork_ctx(
                &busy_ctx,
                &build_mid_turn_preview_event(&delayed_r2, Some("default")),
            )
            .await,
            ForkSuppress::AckCompanion { covering_seq } if covering_seq == disp_r2.seq
        ));
        cursor.observe_persisted(disp_r2.seq);
        assert!(matches!(
            should_suppress_for_fork_ctx(&idle_ctx, &wrap(&delayed_r2)).await,
            ForkSuppress::AckNow
        ));

        // EC2: rotated-out stale `node.put` wake suppresses as AckNow (idle + mid-turn steer).
        assert!(matches!(
            should_suppress_for_fork_ctx(&idle_ctx, &wrap(&delayed_rot)).await,
            ForkSuppress::AckNow
        ));
        assert!(matches!(
            should_suppress_for_fork_ctx(
                &busy_ctx,
                &build_mid_turn_preview_event(&delayed_rot, Some("default")),
            )
            .await,
            ForkSuppress::AckNow
        ));

        // EC2 fail-open on `edge_list_kind` Err: delivers normally.
        backend.fail_edges.store(true, Ordering::SeqCst);
        assert!(matches!(
            should_suppress_for_fork_ctx(&idle_ctx, &wrap(&delayed_rot)).await,
            ForkSuppress::Deliver { .. }
        ));
        backend.fail_edges.store(false, Ordering::SeqCst);

        // EC2 reverse-edge + EC4 deliveries.
        for (label, se) in [
            ("reverse_live_review_by", &wake_rev_live),
            ("manual_node_put", &wake_manual),
            ("manual_repin_after_delete_edge_ev", &manual_repin_edge),
            ("manual_repin_after_delete_edge_wake", &wake_after_del_edge),
            ("manual_repin_after_delete_np_wake", &wake_after_del_np),
            ("human_wake", &wake_human),
            ("urgent_wake", &wake_urgent),
            ("missing_task_id", &wake_missing_tid),
            ("coalesced_mixed", &coalesced_mixed),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork_ctx(&idle_ctx, &wrap(se)).await,
                    ForkSuppress::Deliver { .. }
                ),
                "{label} must deliver normally"
            );
        }

        // Verify `read_only` performed 0 Store writes during all suppression checks.
        assert_eq!(
            commits.load(Ordering::SeqCst),
            commits_before,
            "read_only store must perform 0 writes"
        );
    }

    #[tokio::test]
    async fn standing_reviewer_suppresses_role_broadcast_wait_opened_and_preserves_direct_or_human() {
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::waiting::EVENT_WAIT_OPENED;
        use impromptu_store::watcher::build_mid_turn_preview_event;
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
            StoreReadResult, StoreSubscription, TableSchema, STORE_PRINCIPAL,
        };
        use impromptu_store::MemoryBackend;
        use std::sync::atomic::AtomicUsize;

        struct CountingFailBackend {
            inner: MemoryBackend,
            fail_reads: AtomicBool,
            commits: Arc<AtomicUsize>,
        }
        impl StoreBackend for CountingFailBackend {
            fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
                if self.fail_reads.load(Ordering::SeqCst) {
                    return Err("simulated read error".into());
                }
                self.inner.read(q)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.commits.fetch_add(1, Ordering::SeqCst);
                self.inner.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(spec)
            }
            fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
                self.inner.ensure_table_spec(spec)
            }
        }

        let commits = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(CountingFailBackend {
            inner: MemoryBackend::new(),
            fail_reads: AtomicBool::new(false),
            commits: Arc::clone(&commits),
        });
        let store = Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
        store.seed_owner("human:owner").unwrap();
        configure_swarm_store(&store);
        let admin = Caller::raw("human:owner");
        let worker = Caller::new("worker-783");
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some("reviewer-warm-1".into()),
                handles: vec!["agent:reviewer-warm-1".into(), "role:reviewer".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };
        let emit_wait_wake = |src_seq: u64, actor: &str, urgent: bool, source: Option<&str>| {
            let mut pl = json!({
                "target": "agent:reviewer-warm-1",
                "actor_kind": if is_human_actor_ref(actor) { "human" } else { "agent" },
                "actor": actor,
                "reason": "wait_opened",
                "urgent": urgent,
                "source_seq": src_seq,
                "node_id": "task-783",
                "items": [{
                    "actor_kind": if is_human_actor_ref(actor) { "human" } else { "agent" },
                    "actor": actor,
                    "reason": "wait_opened",
                    "urgent": urgent,
                    "source_seq": src_seq,
                    "node_id": "task-783",
                }]
            });
            if let Some(src) = source {
                pl["source"] = json!(src);
            }
            store
                .emit_event(
                    &Caller::raw(STORE_PRINCIPAL),
                    EVENT_WAKE_DELIVER,
                    "agent:reviewer-warm-1",
                    Some(pl),
                )
                .unwrap()
        };

        // Suppressible wait.opened events: `role:reviewer` and custom `role:<standing_role>`
        // (trimmed, ASCII case-insensitive).
        let wo_role_reviewer = store
            .emit_event(
                &worker,
                EVENT_WAIT_OPENED,
                "task-783",
                Some(json!({
                    "node_id": "task-783",
                    "wait_target": "role:reviewer",
                    "target_kind": "role",
                    "requester": "agent:worker-783",
                })),
            )
            .unwrap();
        let wo_custom_role = store
            .emit_event(
                &worker,
                EVENT_WAIT_OPENED,
                "task-783",
                Some(json!({
                    "node_id": "task-783",
                    "wait_target": "  ROLE:SECURITY_REVIEWER  ",
                    "target_kind": "role",
                    "requester": "agent:worker-783",
                })),
            )
            .unwrap();

        // Non-suppressible wait.opened events: direct agent, other role, human actor, human
        // requester (even with non-human event actor), and non-`wait.opened` source kind.
        let wo_direct_agent = store
            .emit_event(
                &worker,
                EVENT_WAIT_OPENED,
                "task-783",
                Some(json!({
                    "node_id": "task-783",
                    "wait_target": "agent:reviewer-warm-1",
                    "target_kind": "agent",
                    "requester": "agent:worker-783",
                })),
            )
            .unwrap();
        let wo_other_role = store
            .emit_event(
                &worker,
                EVENT_WAIT_OPENED,
                "task-783",
                Some(json!({
                    "node_id": "task-783",
                    "wait_target": "role:lead",
                    "target_kind": "role",
                    "requester": "agent:worker-783",
                })),
            )
            .unwrap();
        let wo_human_actor = store
            .emit_event(
                &admin,
                EVENT_WAIT_OPENED,
                "task-783",
                Some(json!({
                    "node_id": "task-783",
                    "wait_target": "role:reviewer",
                    "target_kind": "role",
                    "requester": "agent:worker-783",
                })),
            )
            .unwrap();
        let wo_human_requester = store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAIT_OPENED,
                "task-783",
                Some(json!({
                    "node_id": "task-783",
                    "wait_target": "role:reviewer",
                    "target_kind": "role",
                    "requester": "human:owner",
                })),
            )
            .unwrap();
        let wrong_kind_ev = store
            .emit_event(
                &worker,
                crate::waiting::EVENT_WAIT_RESOLVED,
                "task-783",
                Some(json!({
                    "node_id": "task-783",
                    "wait_target": "role:reviewer",
                    "requester": "agent:worker-783",
                })),
            )
            .unwrap();

        let w_sup_default = emit_wait_wake(wo_role_reviewer.seq, "agent:worker-783", false, None);
        let w_sup_custom = emit_wait_wake(wo_custom_role.seq, "agent:worker-783", false, None);
        let w_direct = emit_wait_wake(wo_direct_agent.seq, "agent:worker-783", false, None);
        let w_other_role = emit_wait_wake(wo_other_role.seq, "agent:worker-783", false, None);
        let w_human_actor = emit_wait_wake(wo_human_actor.seq, "agent:worker-783", false, None);
        let w_human_req = emit_wait_wake(wo_human_requester.seq, "agent:worker-783", false, None);
        let w_urgent = emit_wait_wake(wo_role_reviewer.seq, "agent:worker-783", true, None);
        let w_fork_rec = emit_wait_wake(
            wo_role_reviewer.seq,
            "agent:worker-783",
            false,
            Some(crate::role_fork::FORK_RECOVERY_SOURCE),
        );
        let w_wrong_kind = emit_wait_wake(wrong_kind_ev.seq, "agent:worker-783", false, None);
        let w_missing_seq = emit_wait_wake(0, "agent:worker-783", false, None);
        let w_unknown_seq = emit_wait_wake(999_999, "agent:worker-783", false, None);
        let w_coalesced_mixed = store
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:reviewer-warm-1",
                Some(json!({
                    "target": "agent:reviewer-warm-1",
                    "actor_kind": "agent",
                    "actor": "agent:worker-783",
                    "reason": "coalesced",
                    "items": [
                        {
                            "actor_kind": "agent",
                            "actor": "agent:worker-783",
                            "reason": "wait_opened",
                            "source_seq": wo_role_reviewer.seq,
                            "node_id": "task-783",
                        },
                        {
                            "actor_kind": "agent",
                            "actor": "agent:worker-783",
                            "reason": "wait_opened",
                            "source_seq": wo_direct_agent.seq,
                            "node_id": "task-783",
                        }
                    ]
                })),
            )
            .unwrap();

        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let busy = AtomicBool::new(true);
        let stop = CancellationToken::new();
        let ro_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "default".into(),
            store: crate::test_store_host::wrap_test_store(store.clone()),
            principal: "reviewer-warm-1".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("reviewer-warm-1"),
                filter: with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
                    targets: vec!["agent:reviewer-warm-1".into()],
                    ..Default::default()
                }),
                turn: true,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:reviewer-warm-1".into(), "reviewer-warm-1".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: Some("security_reviewer".into()),
        };

        let commits_before = commits.load(Ordering::SeqCst);

        for (label, se) in [("role_reviewer", &w_sup_default), ("custom_role", &w_sup_custom)] {
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &ro_spec,
                        &slot,
                        "agent:reviewer-warm-1",
                        &wrap(se),
                        &idle,
                        0,
                        &stop
                    )
                    .await,
                    ForkSuppress::AckNow
                ),
                "{label} store.event must suppress as AckNow"
            );
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &ro_spec,
                        &slot,
                        "agent:reviewer-warm-1",
                        &build_mid_turn_preview_event(se, Some("default")),
                        &busy,
                        0,
                        &stop
                    )
                    .await,
                    ForkSuppress::AckNow
                ),
                "{label} mid-turn steer must suppress as AckNow"
            );
        }

        for (label, se) in [
            ("direct_agent", &w_direct),
            ("other_role_lead", &w_other_role),
            ("human_actor", &w_human_actor),
            ("human_requester", &w_human_req),
            ("urgent", &w_urgent),
            ("fork_recovery", &w_fork_rec),
            ("non_wait_opened_kind", &w_wrong_kind),
            ("missing_source_seq", &w_missing_seq),
            ("unknown_source_seq", &w_unknown_seq),
            ("coalesced_mixed", &w_coalesced_mixed),
        ] {
            assert!(
                matches!(
                    should_suppress_for_fork(
                        &ro_spec,
                        &slot,
                        "agent:reviewer-warm-1",
                        &wrap(se),
                        &idle,
                        0,
                        &stop
                    )
                    .await,
                    ForkSuppress::Deliver { .. }
                ),
                "{label} must deliver normally"
            );
        }

        // Unreadable source_seq (Store read error) fails open and delivers normally.
        backend.fail_reads.store(true, Ordering::SeqCst);
        assert!(matches!(
            should_suppress_for_fork(
                &ro_spec,
                &slot,
                "agent:reviewer-warm-1",
                &wrap(&w_sup_default),
                &idle,
                0,
                &stop
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));
        backend.fail_reads.store(false, Ordering::SeqCst);

        // Standalone (non-standing) reviewer delivers `wait_opened(role:reviewer)` normally.
        let standalone_spec = ForkAwareWatcherSpec { standing_reviewer_role: None, ..ro_spec };
        assert!(matches!(
            should_suppress_for_fork(
                &standalone_spec,
                &slot,
                "agent:reviewer-warm-1",
                &wrap(&w_sup_default),
                &idle,
                0,
                &stop
            )
            .await,
            ForkSuppress::Deliver { .. }
        ));

        assert_eq!(
            commits.load(Ordering::SeqCst),
            commits_before,
            "read_only store must perform 0 writes"
        );
    }

    #[tokio::test]
    async fn urgent_task_lifecycle_wakes_steer_mid_turn_and_advance_cursor() {
        use crate::activity::{META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS};
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use impromptu_store::watcher::{build_mid_turn_preview_event, read_wake_origin};
        use impromptu_core::state::STORE_PRINCIPAL;
        use std::time::{Duration, Instant};

        let st = in_memory_store();
        st.seed_owner("human:alice").unwrap();
        configure_swarm_store(&st);
        let admin = Caller::raw("human:alice");
        actor_upsert(
            &st,
            &admin,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let base_seq = st.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&st, "lead", base_seq).unwrap();

        // Seed an active turn's triggering wake before starting the watcher so `boot_head_seq` is
        // cleanly established and the cursor tracks `w_active.seq` as unacked.
        let w_active = st
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "human_post",
                    "urgent": false,
                    "node_id": "msg-active-1",
                    "actor": "human:alice",
                })),
            )
            .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        let mut cursors = CursorMap::new();
        cursors.insert("personal".into(), Arc::clone(&cursor));
        let cursors = Arc::new(cursors);
        let turn_active = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
        let stores = vec![WiredStore {
            alias: "personal".into(),
            path: None,
            primary: true,
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: Some("lead".into()),
            role: Some("lead".into()),
            watcher_bg: false,
        }];

        let filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into(), "role:lead".into()],
            exclude_actor: Some("lead".into()),
            ..Default::default()
        });
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: filter.clone(),
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks {
                    deferred: Some(Arc::clone(&cursor)),
                    read_only: false,
                })),
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into(), "role:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: None,
        };
        let sink = EventQueue::default();
        let stop = CancellationToken::new();
        let wh = tokio::spawn(run_fork_aware_watcher(
            spec.clone(),
            RoleForkWatcherSlot::default(),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            sink.clone(),
            stop.clone(),
        ));

        // Wait for `w_active` to be delivered, then mark the primary turn active on `"personal"`.
        let dl = Instant::now() + Duration::from_secs(3);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let initial = sink.drain_where(|_| true);
        assert_eq!(initial.len(), 1, "expected initial w_active: {initial:?}");
        assert_eq!(initial[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert!(record_delivered_store_event(&cursors, &initial[0].payload, Some("personal")).is_some());
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new(
                    "turn.start",
                    json!({
                        "turn": 1,
                        "store_alias": "personal",
                        "node_id": "msg-active-1",
                        "seq": w_active.seq,
                    }),
                ),
                1,
            ),
        )
        .await
        .unwrap();

        // EC1: Mid-turn primary urgent `task_approved` / `task_unblocked` variants (with `items`,
        // empty/absent `items` fallback, case/whitespace, `event:` prefix, and absent top-level
        // `reason` with valid `items`) must all steer (`turn: true`) instead of interrupting,
        // preserve `WakeOrigin.urgent == true`, and advance cursors on `turn.done` (`completed`).
        let steer_cases = [
            (
                "items_task_approved",
                json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "node_id": "task-p0-1",
                    "actor": "store",
                    "items": [{
                        "reason": "task_approved",
                        "urgent": true,
                        "node_id": "task-p0-1",
                        "actor": "store",
                    }],
                }),
            ),
            (
                "empty_items_task_unblocked",
                json!({
                    "target": "agent:lead",
                    "reason": "task_unblocked",
                    "urgent": true,
                    "node_id": "task-p0-2",
                    "actor": "store",
                    "items": [],
                }),
            ),
            (
                "trimmed_upper_no_items",
                json!({
                    "target": "agent:lead",
                    "reason": " TASK_APPROVED ",
                    "urgent": true,
                    "node_id": "task-p0-3",
                    "actor": "store",
                }),
            ),
            (
                "event_prefix_task_approved",
                json!({
                    "target": "agent:lead",
                    "reason": "event:task_approved",
                    "urgent": true,
                    "node_id": "task-p0-4",
                    "actor": "store",
                    "items": [{
                        "reason": "event:task_approved",
                        "urgent": true,
                        "node_id": "task-p0-4",
                        "actor": "store",
                    }],
                }),
            ),
            (
                "absent_top_reason_with_valid_items",
                json!({
                    "target": "agent:lead",
                    "urgent": true,
                    "node_id": "task-p0-5",
                    "actor": "store",
                    "items": [{
                        "reason": "event:task_unblocked",
                        "urgent": true,
                        "node_id": "task-p0-5",
                        "actor": "store",
                    }],
                }),
            ),
        ];

        let mut steered_seqs = Vec::new();
        for (label, pl) in steer_cases {
            let se = st
                .emit_event(&Caller::raw(STORE_PRINCIPAL), EVENT_WAKE_DELIVER, "agent:lead", Some(pl))
                .unwrap();
            let dl_ev = Instant::now() + Duration::from_secs(3);
            while !sink.has_pending(|_| true) && Instant::now() < dl_ev {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let got = sink.drain_where(|_| true);
            assert_eq!(got.len(), 1, "{label}: expected 1 event, got {got:?}");
            let ev = &got[0];
            assert_eq!(
                ev.kind, STEER_EVENT_KIND,
                "{label}: urgent task lifecycle wake must deliver as steer, not interrupt"
            );
            assert_eq!(ev.payload["turn"], json!(true), "{label}: steer must carry turn=true");
            assert_eq!(ev.payload["seq"], json!(se.seq), "{label}: steer seq mismatch");
            assert!(
                ev.payload.get("payload").is_none(),
                "{label}: steer preview must omit raw payload"
            );
            assert_eq!(
                ev.priority, WAKE_PRIORITY_URGENT,
                "{label}: urgent steer must keep WAKE_PRIORITY_URGENT ordering"
            );
            assert!(
                read_wake_origin(ev).is_some_and(|wo| wo.urgent),
                "{label}: steer must preserve WakeOrigin.urgent == true"
            );
            assert!(
                record_delivered_store_event(&cursors, &ev.payload, Some("personal")).is_some(),
                "{label}: steer must be tracked by DeferredWatcherCursor"
            );
            steered_seqs.push(se.seq);
        }

        // Complete the active turn and verify both `watcher_cursors` and `consumed_wake_seq`
        // advance past both `w_active.seq` and the last steered seq with zero pinning.
        let last_steered = *steered_seqs.last().unwrap();
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new("turn.done", json!({ "turn": 1, "status": "completed", "store_alias": "personal" })),
                1,
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            crate::edges::watcher_cursor_get(&st, "lead").unwrap(),
            Some(last_steered),
            "watcher_cursors must advance past active turn and steered task_approved wakes"
        );
        let lead_after = actor_get(&st, "lead").unwrap().unwrap();
        assert_eq!(
            lead_after.meta.get(META_CONSUMED_WAKE_SEQ).and_then(Value::as_u64),
            Some(last_steered),
            "consumed_wake_seq must advance past active turn and steered task_approved wakes"
        );
        assert!(
            lead_after
                .meta
                .get(META_FORK_CONSUMED_SEQS)
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty),
            "contiguous completion must not accumulate fork_consumed_seqs: {:?}",
            lead_after.meta.get(META_FORK_CONSUMED_SEQS)
        );

        // Start a second active turn to verify EC2 & EC4 preempting cases still emit `interrupt`.
        handle_presence_lifecycle(
            stores.clone(),
            Arc::clone(&cursors),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            Input::new(
                "life",
                Event::new("turn.start", json!({ "turn": 2, "store_alias": "personal" })),
                1,
            ),
        )
        .await
        .unwrap();

        let interrupt_cases: Vec<(&str, &str, Value)> = vec![
            ("human_post", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "human_post", "urgent": true})),
            ("needs_decision", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "needs_decision", "urgent": true})),
            ("task_needs_decision", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_needs_decision", "urgent": true})),
            ("task_decided", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_decided", "urgent": true})),
            ("changes_requested", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "changes_requested", "urgent": true})),
            ("mention", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "mention", "urgent": true})),
            ("role_lead", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "role:lead", "urgent": true})),
            ("page_in_failed", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "agent.page_in_failed", "urgent": true})),
            ("missing_reason", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "urgent": true})),
            ("unknown_reason", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "custom_alert", "urgent": true})),
            (
                "mixed_items_non_urgent_human",
                EVENT_WAKE_DELIVER,
                json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "items": [
                        {"reason": "task_approved", "urgent": true, "node_id": "task-1"},
                        {"reason": "human_post", "urgent": false, "node_id": "msg-1"},
                    ],
                }),
            ),
            (
                "ec4_top_approved_items_mixed_decision",
                EVENT_WAKE_DELIVER,
                json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "items": [
                        {"reason": "task_approved", "urgent": true, "node_id": "task-1"},
                        {"reason": "needs_decision", "urgent": true, "node_id": "task-2"},
                    ],
                }),
            ),
            (
                "ec4_top_decision_items_approved",
                EVENT_WAKE_DELIVER,
                json!({
                    "target": "agent:lead",
                    "reason": "needs_decision",
                    "urgent": true,
                    "items": [{"reason": "task_approved", "urgent": true, "node_id": "task-1"}],
                }),
            ),
            ("top_interrupt_flag", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "interrupt": true})),
            ("top_preempt_flag", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "preempt": true})),
            ("top_cancel_flag", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "cancel": true})),
            ("top_abort_flag", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "abort": true})),
            ("top_stop_flag", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "stop": true})),
            ("top_escalation_flag", EVENT_WAKE_DELIVER, json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "escalation": true})),
            (
                "item_interrupt_flag",
                EVENT_WAKE_DELIVER,
                json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "items": [{"reason": "task_approved", "urgent": true, "interrupt": true}],
                }),
            ),
            (
                "item_escalation_flag",
                EVENT_WAKE_DELIVER,
                json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "items": [{"reason": "task_approved", "urgent": true, "escalation": true}],
                }),
            ),
            ("raw_cancel", "cancel", json!({"urgent": true, "reason": "hard_stop"})),
        ];

        for (label, kind, pl) in interrupt_cases {
            st.emit_event(&Caller::raw(STORE_PRINCIPAL), kind, "agent:lead", Some(pl)).unwrap();
            let dl_ev = Instant::now() + Duration::from_secs(3);
            while !sink.has_pending(|_| true) && Instant::now() < dl_ev {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let got = sink.drain_where(|_| true);
            assert_eq!(got.len(), 1, "{label}: expected 1 event, got {got:?}");
            assert_eq!(
                got[0].kind, EVENT_KIND_INTERRUPT,
                "{label}: must still emit preempting interrupt on primary mid-turn watcher"
            );
        }

        // Verify direct `should_suppress_for_fork` on a `build_mid_turn_preview_event` steer
        // (omitting raw `payload`, loaded from Store) preserves `WAKE_PRIORITY_URGENT` and
        // non-urgent steer keeps `priority: 0`.
        let w_urg_steer = st
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "node_id": "task-p0-direct",
                    "actor": "store",
                })),
            )
            .unwrap();
        let w_norm_steer = st
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": false,
                    "node_id": "task-norm-direct",
                    "actor": "store",
                })),
            )
            .unwrap();
        let urg_preview = build_mid_turn_preview_event(&w_urg_steer, Some("personal"));
        assert!(urg_preview.payload.get("payload").is_none());
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &RoleForkWatcherSlot::default(),
                "agent:lead",
                &urg_preview,
                &turn_active,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { priority: WAKE_PRIORITY_URGENT }
        ));
        let norm_preview = build_mid_turn_preview_event(&w_norm_steer, Some("personal"));
        assert!(matches!(
            should_suppress_for_fork(
                &spec,
                &RoleForkWatcherSlot::default(),
                "agent:lead",
                &norm_preview,
                &turn_active,
                0,
                &stop,
            )
            .await,
            ForkSuppress::Deliver { priority: 0 }
        ));

        stop.cancel();
        let _ = wh.await;

        // EC2: Non-primary watcher (`!primary`) still preserves `WakeOrigin.urgent == true` on
        // urgent `task_approved` (both mid-turn and idle) and never emits `interrupt`.
        let st_sec = in_memory_store();
        configure_swarm_store(&st_sec);
        let mut sec_filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into()],
            ..Default::default()
        });
        sec_filter.kinds = vec!["warmup".into(), EVENT_WAKE_DELIVER.into()];
        st_sec.emit_event(&admin, "warmup", "agent:lead", Some(json!({}))).unwrap();
        let sec_ta = Arc::new(AtomicBool::new(false));
        let sec_prog = Arc::new(Mutex::new(PresenceTurnProgress::default()));
        let sec_sink = EventQueue::default();
        let sec_stop = CancellationToken::new();
        let sec_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "team-a".into(),
            store: crate::test_store_host::wrap_test_store(st_sec.clone()),
            principal: "lead".into(),
            primary: false,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Shared,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: sec_filter,
                turn: true,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let sec_wh = tokio::spawn(run_fork_aware_watcher(
            sec_spec,
            RoleForkWatcherSlot::default(),
            Arc::clone(&sec_ta),
            Arc::clone(&sec_prog),
            sec_sink.clone(),
            sec_stop.clone(),
        ));
        let dl_w = Instant::now() + Duration::from_secs(2);
        while !sec_sink.has_pending(|_| true) && Instant::now() < dl_w {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sec_sink.drain_where(|_| true).len(), 1);
        lock_or_recover(&sec_prog).start_turn(Some("team-a".into()), None);
        sec_ta.store(true, Ordering::Release);
        st_sec
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "node_id": "task-shared-p0",
                })),
            )
            .unwrap();
        let dl_s = Instant::now() + Duration::from_secs(2);
        while !sec_sink.has_pending(|_| true) && Instant::now() < dl_s {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let sec_got = sec_sink.drain_where(|_| true);
        assert_eq!(sec_got.len(), 1, "{sec_got:?}");
        assert_eq!(sec_got[0].kind, STEER_EVENT_KIND);
        assert!(read_wake_origin(&sec_got[0]).is_some_and(|wo| wo.urgent));
        sec_stop.cancel();
        let _ = sec_wh.await;
    }

    #[tokio::test]
    async fn boot_replay_skips_only_terminal_urgent_task_lifecycle_wakes_and_preserves_idle_priority() {
        use crate::activity::META_FORK_CONSUMED_SEQS;
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::role_fork::{FORK_FOLLOWUP_SOURCE, FORK_RECOVERY_SOURCE};
        use impromptu_store::watcher::read_wake_origin;
        use impromptu_core::state::{NodePutReq, STORE_PRINCIPAL};
        use std::time::{Duration, Instant};

        let st = in_memory_store();
        st.seed_owner("human:owner").unwrap();
        configure_swarm_store(&st);
        let owner = Caller::raw("human:owner");
        actor_upsert(
            &st,
            &owner,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into(), "role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let put_task = |id: &str, status: &str| {
            st.node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "priority:0".into(), format!("status:{status}")],
                    body: json!({ "title": id, "status": status }),
                    expected_version: None,
                },
            )
            .unwrap();
        };
        put_task("t-appr", "approved");
        put_task("t-todo", "todo");
        put_task("t-inprog", "in_progress");
        put_task("t-done", "done");
        put_task("t-arch", "archived");
        put_task("t-del", "approved");
        st.node_delete(&owner, "t-del", None).unwrap();
        st.node_put(
            &owner,
            NodePutReq {
                id: Some("msg-done".into()),
                tags: vec!["message".into(), "status:done".into()],
                body: json!({ "author": "human:owner", "body": "done note", "status": "done" }),
                expected_version: None,
            },
        )
        .unwrap();

        let emit = |pl: Value| {
            st.emit_event(&Caller::raw(STORE_PRINCIPAL), EVENT_WAKE_DELIVER, "agent:lead", Some(pl))
                .unwrap()
        };

        // Must skip (`AckNow`) on boot replay:
        let skip_cases = vec![
            (
                "urgent_done_items",
                emit(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "node_id": "t-done",
                    "items": [{"reason": "task_approved", "urgent": true, "node_id": "t-done"}],
                })),
            ),
            (
                "urgent_archived_empty_items",
                emit(json!({
                    "target": "agent:lead",
                    "reason": "task_unblocked",
                    "urgent": true,
                    "node_id": "t-arch",
                    "items": [],
                })),
            ),
            (
                "urgent_deleted_task",
                emit(json!({
                    "target": "agent:lead",
                    "reason": "event:task_approved",
                    "urgent": true,
                    "node_id": "t-del",
                })),
            ),
            (
                "urgent_multi_terminal_and_deleted",
                emit(json!({
                    "target": "agent:lead",
                    "reason": " TASK_APPROVED ",
                    "urgent": true,
                    "items": [
                        {"reason": "task_approved", "urgent": true, "node_id": "t-done"},
                        {"reason": "task_unblocked", "urgent": true, "node_id": "t-del"},
                    ],
                })),
            ),
        ];

        // Must NOT skip (`Deliver { priority: WAKE_PRIORITY_URGENT }`) on boot replay:
        let keep_cases = vec![
            (
                "non_terminal_approved",
                emit(json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "node_id": "t-appr"})),
            ),
            (
                "non_terminal_todo",
                emit(json!({"target": "agent:lead", "reason": "task_unblocked", "urgent": true, "node_id": "t-todo"})),
            ),
            (
                "non_terminal_in_progress",
                emit(json!({"target": "agent:lead", "reason": "task_unblocked", "urgent": true, "node_id": "t-inprog"})),
            ),
            (
                "missing_node",
                emit(json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "node_id": "t-missing"})),
            ),
            (
                "non_task_node",
                emit(json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "node_id": "msg-done"})),
            ),
            (
                "task_promoted_on_done",
                emit(json!({"target": "agent:lead", "reason": "event:task.promoted", "urgent": true, "node_id": "t-done"})),
            ),
            (
                "fork_recovery_source",
                emit(json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "node_id": "t-done", "source": FORK_RECOVERY_SOURCE})),
            ),
            (
                "fork_followup_source",
                emit(json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "node_id": "t-done", "source": FORK_FOLLOWUP_SOURCE})),
            ),
            (
                "prioritized_human_wake",
                emit(json!({"target": "agent:lead", "reason": "human_post", "urgent": true, "node_id": "msg-done", "actor": "human:owner"})),
            ),
            (
                "hard_preempt_flag_top",
                emit(json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "interrupt": true, "node_id": "t-done"})),
            ),
            (
                "escalation_flag_item",
                emit(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "node_id": "t-done",
                    "items": [{"reason": "task_approved", "urgent": true, "escalation": true, "node_id": "t-done"}],
                })),
            ),
            (
                "other_urgent_needs_decision_on_done",
                emit(json!({"target": "agent:lead", "reason": "task_needs_decision", "urgent": true, "node_id": "t-done"})),
            ),
            (
                "other_urgent_mention_on_done",
                emit(json!({"target": "agent:lead", "reason": "mention", "urgent": true, "node_id": "t-done"})),
            ),
            (
                "mixed_terminal_and_open_items",
                emit(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "items": [
                        {"reason": "task_approved", "urgent": true, "node_id": "t-done"},
                        {"reason": "task_approved", "urgent": true, "node_id": "t-appr"},
                    ],
                })),
            ),
            (
                "ec4_top_decision_items_approved_done",
                emit(json!({
                    "target": "agent:lead",
                    "reason": "needs_decision",
                    "urgent": true,
                    "items": [{"reason": "task_approved", "urgent": true, "node_id": "t-done"}],
                })),
            ),
            (
                "ec4_top_approved_items_mixed_done",
                emit(json!({
                    "target": "agent:lead",
                    "reason": "task_approved",
                    "urgent": true,
                    "items": [
                        {"reason": "task_approved", "urgent": true, "node_id": "t-done"},
                        {"reason": "needs_decision", "urgent": true, "node_id": "t-done"},
                    ],
                })),
            ),
        ];

        let boot_head = st.head_seq().unwrap();
        let slot = RoleForkWatcherSlot::default();
        let idle = AtomicBool::new(false);
        let stop = CancellationToken::new();
        let wrap = |se: &StoreEvent| {
            Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": se.seq,
                    "kind": se.kind,
                    "actor": se.actor,
                    "target": se.target,
                    "payload": se.payload,
                }),
            )
        };

        // First verify `read_only: true` skips terminal wakes with ZERO `fork_consumed_seqs` writes.
        let ro_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: Default::default(),
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        for (label, se) in &skip_cases {
            assert!(
                matches!(
                    should_suppress_for_fork(&ro_spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::AckNow
                ),
                "read_only {label} must be AckNow on boot replay"
            );
        }
        assert!(
            actor_get(&st, "lead").unwrap().unwrap().meta.get(META_FORK_CONSUMED_SEQS).is_none(),
            "read_only store must write 0 fork_consumed_seqs"
        );

        // Now verify writable store records `fork_consumed_seqs` on skip and delivers all keep cases
        // at `WAKE_PRIORITY_URGENT`.
        let rw_spec = ForkAwareWatcherSpec { read_only: false, ..ro_spec };
        for (label, se) in &skip_cases {
            assert!(
                matches!(
                    should_suppress_for_fork(&rw_spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::AckNow
                ),
                "rw {label} must be AckNow on boot replay"
            );
        }
        let lead_rw = actor_get(&st, "lead").unwrap().unwrap();
        for (label, se) in &skip_cases {
            assert!(
                crate::activity::actor_fork_consumed_contains(&lead_rw, se.seq),
                "rw {label} seq={} must be recorded in fork_consumed_seqs",
                se.seq
            );
        }
        for (label, se) in &keep_cases {
            assert!(
                matches!(
                    should_suppress_for_fork(&rw_spec, &slot, "agent:lead", &wrap(se), &idle, boot_head, &stop)
                        .await,
                    ForkSuppress::Deliver { priority: WAKE_PRIORITY_URGENT }
                ),
                "{label} must NOT be skipped and must keep WAKE_PRIORITY_URGENT on boot replay"
            );
        }

        // Idle live delivery (`turn_active = false`, `seq > boot_head_seq`) delivers urgent
        // `task_approved` as `store.event` with `WAKE_PRIORITY_URGENT` and `WakeOrigin.urgent = true`,
        // ordered ahead of non-urgent backlog in the EventQueue.
        let st_idle = in_memory_store();
        configure_swarm_store(&st_idle);
        let mut idle_filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into()],
            ..Default::default()
        });
        idle_filter.kinds = vec!["warmup".into(), EVENT_WAKE_DELIVER.into()];
        st_idle.emit_event(&owner, "warmup", "agent:lead", Some(json!({}))).unwrap();
        let idle_sink = EventQueue::default();
        let idle_stop = CancellationToken::new();
        let idle_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st_idle.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: idle_filter,
                turn: true,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let idle_wh = tokio::spawn(run_fork_aware_watcher(
            idle_spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            idle_sink.clone(),
            idle_stop.clone(),
        ));
        let dl_w = Instant::now() + Duration::from_secs(2);
        while !idle_sink.has_pending(|_| true) && Instant::now() < dl_w {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(idle_sink.drain_where(|_| true).len(), 1);
        let norm_ev = st_idle
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({"target": "agent:lead", "reason": "task_approved", "urgent": false, "node_id": "t-norm"})),
            )
            .unwrap();
        let urg_ev = st_idle
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({"target": "agent:lead", "reason": "task_approved", "urgent": true, "node_id": "t-p0"})),
            )
            .unwrap();
        let dl_i = Instant::now() + Duration::from_secs(2);
        let mut got = Vec::new();
        while got.len() < 2 && Instant::now() < dl_i {
            tokio::time::sleep(Duration::from_millis(15)).await;
            if idle_sink.has_pending(|e| e.payload["seq"] == json!(urg_ev.seq))
                && idle_sink.has_pending(|e| e.payload["seq"] == json!(norm_ev.seq))
            {
                got = idle_sink.drain_where(|_| true);
                break;
            }
        }
        if got.len() < 2 {
            got.extend(idle_sink.drain_where(|_| true));
        }
        assert_eq!(got.len(), 2, "expected both idle wakes: {got:?}");
        assert_eq!(got[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(got[0].payload["seq"], json!(urg_ev.seq), "urgent task_approved must dequeue first");
        assert_eq!(got[0].priority, WAKE_PRIORITY_URGENT);
        assert!(read_wake_origin(&got[0]).is_some_and(|wo| wo.urgent));
        assert_eq!(got[1].payload["seq"], json!(norm_ev.seq));
        idle_stop.cancel();
        let _ = idle_wh.await;
    }

    #[tokio::test]
    async fn models_refresh_broadcast_delivers_non_turn_store_event_without_shutdown_steer_or_wake_attempts() {
        use crate::attention_cap::EVENT_WAKE_DELIVER;
        use crate::edges::EVENT_KIND_MESSAGE;
        use impromptu_core::agent::models_wire::MODELS_REFRESH_EVENT;
        use impromptu_core::state::STORE_PRINCIPAL;
        use std::time::{Duration, Instant};

        let st = in_memory_store();
        st.seed_owner("human:owner").unwrap();
        configure_swarm_store(&st);
        let owner = Caller::raw("human:owner");
        let self_caller = Caller::new("lead");
        actor_upsert(
            &st,
            &owner,
            ActorUpsertReq {
                id: Some("lead".into()),
                handles: vec!["agent:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let base_seq = st.head_seq().unwrap();
        crate::edges::watcher_cursor_set(&st, "lead", base_seq).unwrap();

        // Pre-boot `models.refresh` (seq <= boot_head_seq) must be skipped on restart while the
        // pre-boot `warmup` event delivers normally.
        let preboot_refresh = st
            .emit_event(
                &owner,
                MODELS_REFRESH_EVENT,
                "*",
                Some(json!({"force": true, "requested_by": "human:owner"})),
            )
            .unwrap();
        let warmup_ev = st
            .emit_event(&owner, "warmup", "agent:lead", Some(json!({"boot": true})))
            .unwrap();

        let cursor = Arc::new(DeferredWatcherCursor::default());
        let mut cursors = CursorMap::new();
        cursors.insert("personal".into(), Arc::clone(&cursor));
        let filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:lead".into()],
            exclude_actor: Some("lead".into()),
            ..Default::default()
        });
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter,
                turn: true,
                hooks: Some(Arc::new(AgentWatcherHooks {
                    deferred: Some(Arc::clone(&cursor)),
                    read_only: false,
                })),
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: Some(Arc::clone(&cursor)),
            standing_reviewer_role: None,
        };
        let turn_active = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(PresenceTurnProgress::default()));
        let sink = EventQueue::default();
        let stop = CancellationToken::new();
        let wh = tokio::spawn(run_fork_aware_watcher(
            spec,
            RoleForkWatcherSlot::default(),
            Arc::clone(&turn_active),
            Arc::clone(&progress),
            sink.clone(),
            stop.clone(),
        ));

        let dl = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        let boot_got = sink.drain_where(|_| true);
        assert_eq!(
            boot_got.len(),
            1,
            "pre-boot models.refresh (seq={}) must be skipped; got {boot_got:?}",
            preboot_refresh.seq
        );
        assert_eq!(boot_got[0].payload["seq"], json!(warmup_ev.seq));
        assert!(cursor.mark_delivered(warmup_ev.seq));
        cursor.commit_turn(&st, "lead").unwrap();
        assert!(!cursor.has_unacked_any());

        // EC1: Idle post-boot `models.refresh` (`target = "*"`, `force = true`) emits one
        // `store.event` with `turn: false`, zero `shutdown`, returns `None` from
        // `record_delivered_store_event`, and advances the cursor without holding `unacked`.
        let live_refresh = st
            .emit_event(
                &owner,
                MODELS_REFRESH_EVENT,
                "*",
                Some(json!({"force": true, "requested_by": "human:owner"})),
            )
            .unwrap();
        let dl1 = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        let got1 = sink.drain_where(|_| true);
        assert_eq!(got1.len(), 1, "expected single store.event without shutdown: {got1:?}");
        assert_eq!(got1[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(got1[0].payload["seq"], json!(live_refresh.seq));
        assert_eq!(got1[0].payload["kind"], json!(MODELS_REFRESH_EVENT));
        assert_eq!(got1[0].payload["turn"], json!(false));
        assert_eq!(got1[0].payload["payload"]["force"], json!(true));
        assert_eq!(got1[0].priority, 0);
        assert_eq!(
            record_delivered_store_event(&cursors, &got1[0].payload, Some("personal")),
            None,
            "non-turn models.refresh must not record delivered turn or wake-attempts"
        );
        assert!(
            !cursor.has_unacked_any(),
            "non-turn models.refresh must not be held in emitted_turn_seqs"
        );
        assert!(
            crate::edges::watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0)
                >= live_refresh.seq,
            "watcher cursor must advance past live models.refresh"
        );

        // EC3 (self-exclude) + EC4 (case-insensitive `MODELS.REFRESH`): self-emitted broadcast is
        // excluded by `exclude_actor`, while uppercase `MODELS.REFRESH` from owner delivers as
        // `store.event` with `turn: false` and zero `shutdown`.
        let self_refresh = st
            .emit_event(&self_caller, MODELS_REFRESH_EVENT, "*", Some(json!({"force": true})))
            .unwrap();
        let upper_refresh = st
            .emit_event(&owner, "MODELS.REFRESH", "*", Some(json!({"force": true})))
            .unwrap();
        let dl_u = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl_u {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        let got_u = sink.drain_where(|_| true);
        assert_eq!(
            got_u.len(),
            1,
            "self-emitted models.refresh (seq={}) must be excluded; got {got_u:?}",
            self_refresh.seq
        );
        assert_eq!(got_u[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(got_u[0].payload["seq"], json!(upper_refresh.seq));
        assert_eq!(got_u[0].payload["kind"], json!("MODELS.REFRESH"));
        assert_eq!(got_u[0].payload["turn"], json!(false));
        assert!(!cursor.has_unacked_any());
        assert!(
            crate::edges::watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0)
                >= upper_refresh.seq
        );

        // EC2: Mid-turn active on same store partition + `urgent: true` payload still emits
        // `store.event` with `turn: false` (never `steer` and never `interrupt`).
        lock_or_recover(&progress).start_turn(Some("personal".into()), None);
        turn_active.store(true, Ordering::Release);
        let mid_urgent_refresh = st
            .emit_event(
                &owner,
                MODELS_REFRESH_EVENT,
                "*",
                Some(json!({"force": true, "urgent": true, "requested_by": "human:owner"})),
            )
            .unwrap();
        let dl2 = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        let got2 = sink.drain_where(|_| true);
        assert_eq!(got2.len(), 1, "expected single non-turn store.event mid-turn: {got2:?}");
        assert_eq!(got2[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(got2[0].payload["seq"], json!(mid_urgent_refresh.seq));
        assert_eq!(got2[0].payload["kind"], json!(MODELS_REFRESH_EVENT));
        assert_eq!(got2[0].payload["turn"], json!(false));
        assert_eq!(got2[0].payload["payload"]["urgent"], json!(true));
        assert!(!cursor.has_unacked_any());
        turn_active.store(false, Ordering::Release);
        lock_or_recover(&progress).clear_active_partition();

        // EC3: Normal `wake.deliver` and `message` events still emit `turn: true`.
        let wake_ev = st
            .emit_event(
                &Caller::raw(STORE_PRINCIPAL),
                EVENT_WAKE_DELIVER,
                "agent:lead",
                Some(json!({"target": "agent:lead", "reason": "mention", "node_id": "m-wake"})),
            )
            .unwrap();
        let dl_w = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl_w {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let got_w = sink.drain_where(|_| true);
        assert_eq!(got_w.len(), 1, "{got_w:?}");
        assert_eq!(got_w[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(got_w[0].payload["seq"], json!(wake_ev.seq));
        assert_eq!(got_w[0].payload["turn"], json!(true));
        assert!(cursor.mark_delivered(wake_ev.seq));
        cursor.commit_turn(&st, "lead").unwrap();

        let msg_ev = st
            .emit_event(
                &owner,
                EVENT_KIND_MESSAGE,
                "agent:lead",
                Some(json!({"message_id": "m-direct", "body": "hello"})),
            )
            .unwrap();
        let dl_m = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl_m {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let got_m = sink.drain_where(|_| true);
        assert_eq!(got_m.len(), 1, "{got_m:?}");
        assert_eq!(got_m[0].kind, DEFAULT_STORE_EVENT_KIND);
        assert_eq!(got_m[0].payload["seq"], json!(msg_ev.seq));
        assert_eq!(got_m[0].payload["turn"], json!(true));
        assert!(cursor.mark_delivered(msg_ev.seq));
        cursor.commit_turn(&st, "lead").unwrap();

        // EC3: Primary `shutdown` (`target = "*"`) still emits `store.event` (`turn: false`) plus
        // synthesized `shutdown`.
        let shut_ev = st
            .emit_event(&owner, "shutdown", "*", Some(json!({"force": true})))
            .unwrap();
        let dl_sh = Instant::now() + Duration::from_secs(2);
        let mut got_sh = Vec::new();
        while got_sh.len() < 2 && Instant::now() < dl_sh {
            tokio::time::sleep(Duration::from_millis(10)).await;
            got_sh.extend(sink.drain_where(|_| true));
        }
        assert_eq!(got_sh.len(), 2, "primary shutdown must emit store.event + shutdown: {got_sh:?}");
        let shut_store = got_sh.iter().find(|e| e.kind == DEFAULT_STORE_EVENT_KIND).unwrap();
        assert_eq!(shut_store.payload["seq"], json!(shut_ev.seq));
        assert_eq!(shut_store.payload["kind"], json!("shutdown"));
        assert_eq!(shut_store.payload["turn"], json!(false));
        let shut_ctrl = got_sh.iter().find(|e| e.kind == "shutdown").unwrap();
        assert_eq!(shut_ctrl.payload["force"], json!(true));

        stop.cancel();
        let _ = wh.await;

        // EC3: Secondary watcher with `spec.control_kinds = []` and
        // `spec.cfg.filter.control_kinds = Some(["shutdown"])` still emits `shutdown` and
        // `models.refresh` as `store.event` with `turn: false` and zero `shutdown` events.
        let st_sec = in_memory_store();
        configure_swarm_store(&st_sec);
        st_sec.emit_event(&owner, "warmup", "agent:pm-1", Some(json!({}))).unwrap();
        let sec_filter = with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
            targets: vec!["agent:pm-1".into()],
            ..Default::default()
        });
        assert_eq!(sec_filter.control_kinds, Some(vec!["shutdown".into()]));
        let sec_spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "team-a".into(),
            store: crate::test_store_host::wrap_test_store(st_sec.clone()),
            principal: "pm-1".into(),
            primary: false,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Shared,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("pm-1"),
                filter: sec_filter,
                turn: true,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:pm-1".into()],
            control_kinds: Vec::new(),
            cursor: None,
            standing_reviewer_role: None,
        };
        let sec_sink = EventQueue::default();
        let sec_stop = CancellationToken::new();
        let sec_wh = tokio::spawn(run_fork_aware_watcher(
            sec_spec,
            RoleForkWatcherSlot::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            sec_sink.clone(),
            sec_stop.clone(),
        ));
        let dl_sw = Instant::now() + Duration::from_secs(2);
        while !sec_sink.has_pending(|_| true) && Instant::now() < dl_sw {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sec_sink.drain_where(|_| true).len(), 1);

        let sec_shut = st_sec
            .emit_event(&owner, "shutdown", "*", Some(json!({"force": true})))
            .unwrap();
        let sec_refresh = st_sec
            .emit_event(&owner, MODELS_REFRESH_EVENT, "*", Some(json!({"force": true})))
            .unwrap();
        let dl_sr = Instant::now() + Duration::from_secs(2);
        let mut sec_got = Vec::new();
        while sec_got.len() < 2 && Instant::now() < dl_sr {
            tokio::time::sleep(Duration::from_millis(10)).await;
            sec_got.extend(sec_sink.drain_where(|_| true));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        sec_got.extend(sec_sink.drain_where(|_| true));
        assert_eq!(
            sec_got.len(),
            2,
            "secondary watcher must emit only store.event rows (zero shutdown): {sec_got:?}"
        );
        for (ev, expected_seq, expected_kind) in [
            (&sec_got[0], sec_shut.seq, "shutdown"),
            (&sec_got[1], sec_refresh.seq, MODELS_REFRESH_EVENT),
        ] {
            assert_eq!(ev.kind, DEFAULT_STORE_EVENT_KIND);
            assert_eq!(ev.payload["seq"], json!(expected_seq));
            assert_eq!(ev.payload["kind"], json!(expected_kind));
            assert_eq!(ev.payload["turn"], json!(false));
        }
        sec_stop.cancel();
        let _ = sec_wh.await;
    }

    #[tokio::test]
    async fn models_refresh_bypasses_actor_meta_load_fork_suppression_and_shutdown_synthesis() {
        use impromptu_core::agent::models_wire::MODELS_REFRESH_EVENT;
        use impromptu_core::state::{
            CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
            StoreReadResult, StoreSubscription, TableSchema,
        };
        use impromptu_store::MemoryBackend;
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        struct RefreshIoSpy {
            inner: MemoryBackend,
            actor_meta_reads: Arc<AtomicUsize>,
            companion_window_reads: Arc<AtomicUsize>,
        }
        impl StoreBackend for RefreshIoSpy {
            fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
                match &q {
                    StoreRead::Node { id } if id.starts_with("agent:") => {
                        self.actor_meta_reads.fetch_add(1, Ordering::SeqCst);
                    }
                    // `StoreWatcher` polls `events_page` with `limit: Some(5000)`; companion
                    // window scans use `BOOT_COMPANION_WINDOW_EVENTS` (512) or `Some(4)`.
                    StoreRead::EventsSince { limit, .. } if *limit != Some(5000) => {
                        self.companion_window_reads.fetch_add(1, Ordering::SeqCst);
                    }
                    _ => {}
                }
                self.inner.read(q)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(spec)
            }
            fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
                self.inner.ensure_table_spec(spec)
            }
        }

        let spy = Arc::new(RefreshIoSpy {
            inner: MemoryBackend::new(),
            actor_meta_reads: Arc::new(AtomicUsize::new(0)),
            companion_window_reads: Arc::new(AtomicUsize::new(0)),
        });
        let st = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
        configure_swarm_store(&st);
        let owner = Caller::raw("human:owner");
        let spec = ForkAwareWatcherSpec {
                host: crate::test_store_host::test_swarm_store_host(),
            alias: "personal".into(),
            store: crate::test_store_host::wrap_test_store(st.clone()),
            principal: "lead".into(),
            primary: true,
            read_only: true,
            origin_remote: false,
            profile: StoreProfile::Personal,
            store_uid: None,
            cfg: StoreWatcherConfig {
                caller: Caller::new("lead"),
                filter: with_swarm_watch_defaults(impromptu_store::StoreWatchFilter {
                    targets: vec!["agent:lead".into()],
                    ..Default::default()
                }),
                turn: true,
                ..Default::default()
            },
            shutdown_targets: vec!["agent:lead".into()],
            control_kinds: vec!["shutdown".into()],
            cursor: None,
            standing_reviewer_role: None,
        };
        let slot = RoleForkWatcherSlot::default();
        let ta = Arc::new(AtomicBool::new(false));
        let stop = CancellationToken::new();

        // Direct `should_suppress_for_fork_ctx` and `maybe_build_shutdown_event` checks for both
        // lowercase and uppercase `MODELS.REFRESH` with `batch_actor: None` (proving zero actor-meta
        // fetch and zero fork/grace hold).
        for kind in [MODELS_REFRESH_EVENT, "MODELS.REFRESH"] {
            spy.actor_meta_reads.store(0, Ordering::SeqCst);
            spy.companion_window_reads.store(0, Ordering::SeqCst);
            let ev = Event::new(
                DEFAULT_STORE_EVENT_KIND,
                json!({
                    "seq": 42u64,
                    "kind": kind,
                    "actor": "human:owner",
                    "target": "*",
                    "turn": false,
                    "payload": {"force": true, "requested_by": "human:owner"},
                }),
            );
            assert_eq!(
                compute_batch_window_min_seq(&BatchWindowProbe {
                    spec: &spec,
                    self_canon: "agent:lead",
                    boot_head_seq: 10,
                    receives_wake: true,
                    actor: None,
                    drained: std::slice::from_ref(&ev),
                    batch_parsed: &[],
                    held: &[],
                    now: tokio::time::Instant::now(),
                }),
                None,
                "kind={kind} must skip companion-window scan"
            );
            let ctx = ForkCheckCtx {
                spec: &spec,
                slot: &slot,
                self_canon: "agent:lead",
                turn_active: &ta,
                progress: None,
                boot_head_seq: 10,
                stop: &stop,
                batch_actor: None,
                batch_events: &[],
                batch_window: None,
                delivered_lru: None,
                allow_grace_hold: true,
            };
            assert!(
                matches!(
                    should_suppress_for_fork_ctx(&ctx, &ev).await,
                    ForkSuppress::Deliver { priority: 0 }
                ),
                "kind={kind} must pass through at priority 0"
            );
            assert_eq!(
                spy.actor_meta_reads.load(Ordering::SeqCst),
                0,
                "kind={kind} must not load actor meta"
            );
            assert_eq!(
                spy.companion_window_reads.load(Ordering::SeqCst),
                0,
                "kind={kind} must not scan companion window"
            );
            assert!(
                maybe_build_shutdown_event(
                    &ev,
                    &spec.alias,
                    &spec.principal,
                    &spec.shutdown_targets,
                    &spec.control_kinds,
                )
                .is_none(),
                "kind={kind} must never synthesize shutdown"
            );
        }

        // End-to-end `run_fork_aware_watcher` zero-I/O check on live `models.refresh` delivery.
        st.emit_event(&owner, "warmup", "agent:lead", Some(json!({}))).unwrap();
        let sink = EventQueue::default();
        let wh = tokio::spawn(run_fork_aware_watcher(
            spec,
            slot,
            ta,
            Arc::new(Mutex::new(PresenceTurnProgress::default())),
            sink.clone(),
            stop.clone(),
        ));
        let dl_w = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl_w {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sink.drain_where(|_| true).len(), 1);

        spy.actor_meta_reads.store(0, Ordering::SeqCst);
        spy.companion_window_reads.store(0, Ordering::SeqCst);
        let refresh = st
            .emit_event(&owner, "MODELS.REFRESH", "*", Some(json!({"force": true})))
            .unwrap();
        let dl_r = Instant::now() + Duration::from_secs(2);
        while !sink.has_pending(|_| true) && Instant::now() < dl_r {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let got = sink.drain_where(|_| true);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].payload["seq"], json!(refresh.seq));
        assert_eq!(got[0].payload["turn"], json!(false));
        assert_eq!(
            spy.actor_meta_reads.load(Ordering::SeqCst),
            0,
            "run_fork_aware_watcher must not fetch actor meta for MODELS.REFRESH"
        );
        assert_eq!(
            spy.companion_window_reads.load(Ordering::SeqCst),
            0,
            "run_fork_aware_watcher must not scan companion window for MODELS.REFRESH"
        );
        stop.cancel();
        let _ = wh.await;
    }

    #[test]
    fn m4_3e_client_only_merges_monotonically_in_upsert_and_role_config() {
        use impromptu_store::adapter::StoreAccessMode;

        // upsert_attachment: Some(true) always wins; None preserves the other side.
        for (base, ov, expected) in [
            (Some(true), Some(false), Some(true)),
            (Some(true), None, Some(true)),
            (Some(true), Some(true), Some(true)),
            (Some(false), Some(true), Some(true)),
            (Some(false), None, Some(false)),
            (Some(false), Some(false), Some(false)),
            (None, Some(true), Some(true)),
            (None, Some(false), Some(false)),
            (None, None, None),
        ] {
            let mut list = vec![StoreAttachment {
                alias: "team-a".into(),
                path: Some(":memory:".into()),
                client_only: base,
                ..Default::default()
            }];
            upsert_attachment(
                &mut list,
                StoreAttachment {
                    alias: "team-a".into(),
                    client_only: ov,
                    ..Default::default()
                },
            );
            assert_eq!(
                list[0].client_only, expected,
                "upsert_attachment client_only({base:?}, {ov:?})"
            );
        }

        // upsert_attachment: tightening rw + client_only=false to ro (with ov.client_only unset)
        // clamps to Some(true), while explicit ov.client_only=false on ro stays rejected later.
        let mut clamp_list = vec![StoreAttachment {
            alias: "team-a".into(),
            path: Some(":memory:".into()),
            mode: StoreAccessMode::Rw,
            client_only: Some(false),
            ..Default::default()
        }];
        upsert_attachment(
            &mut clamp_list,
            StoreAttachment {
                alias: "team-a".into(),
                mode: StoreAccessMode::Ro,
                client_only: None,
                ..Default::default()
            },
        );
        assert_eq!(clamp_list[0].mode, StoreAccessMode::Ro);
        assert_eq!(clamp_list[0].client_only, Some(true));

        let mut bad_ro_list = vec![StoreAttachment {
            alias: "archive".into(),
            path: Some(":memory:".into()),
            mode: StoreAccessMode::Ro,
            client_only: None,
            ..Default::default()
        }];
        upsert_attachment(
            &mut bad_ro_list,
            StoreAttachment {
                alias: "archive".into(),
                mode: StoreAccessMode::Rw,
                client_only: Some(false),
                ..Default::default()
            },
        );
        let bad_cfg = StoreConfig { attachments: bad_ro_list, ..Default::default() };
        assert!(bad_cfg.effective_attachments().is_err());

        // load_role_store_config: [roles.<r>.store] and [roles.<r>.stores.<alias>] merge
        // client_only monotonically (Some(true) never widened to Some(false)).
        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("role_client_only.toml");
        std::fs::write(
            &cfg_p,
            "[store]\npath = \":memory:\"\nclient_only = true\n\n\
             [roles.loose.store]\nclient_only = false\n",
        )
        .unwrap();
        let loose = load_role_store_config(Some(&cfg_p), Some("loose")).unwrap();
        assert_eq!(loose.client_only, Some(true));

        std::fs::write(
            &cfg_p,
            "[store]\npath = \":memory:\"\nclient_only = false\n\n\
             [roles.tight.store]\nclient_only = true\n",
        )
        .unwrap();
        let tight = load_role_store_config(Some(&cfg_p), Some("tight")).unwrap();
        assert_eq!(tight.client_only, Some(true));

        std::fs::write(
            &cfg_p,
            "[store]\npath = \":memory:\"\n\n\
             [roles.runner.store]\nclient_only = false\n",
        )
        .unwrap();
        let runner = load_role_store_config(Some(&cfg_p), Some("runner")).unwrap();
        assert_eq!(runner.client_only, Some(false));

        std::fs::write(
            &cfg_p,
            "[stores.personal]\npath = \":memory:\"\nprimary = true\n\n\
             [stores.team-a]\npath = \":memory:\"\nclient_only = true\n\n\
             [stores.team-b]\npath = \":memory:\"\nclient_only = false\n\n\
             [roles.worker.stores.team-a]\nclient_only = false\n\n\
             [roles.worker.stores.team-b]\nclient_only = true\n",
        )
        .unwrap();
        let atts = load_role_store_config(Some(&cfg_p), Some("worker"))
            .unwrap()
            .effective_attachments()
            .unwrap();
        let co = |alias: &str| atts.iter().find(|a| a.alias == alias).unwrap().client_only;
        assert_eq!(co("team-a"), Some(true));
        assert_eq!(co("team-b"), Some(true));

        // Filtering stores = ["team-a"] must not let a promoted non-primary inherit
        // [store].client_only = false from the dropped primary.
        std::fs::write(
            &cfg_p,
            "[store]\npath = \":memory:\"\nclient_only = false\n\n\
             [stores.team-a]\npath = \":memory:\"\n\n\
             [roles.team_only]\nstores = [\"team-a\"]\n",
        )
        .unwrap();
        let filtered = load_role_store_config(Some(&cfg_p), Some("team_only"))
            .unwrap()
            .effective_attachments()
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].profile, Some(StoreProfile::Shared));
        assert_eq!(filtered[0].client_only, None);
    }
}

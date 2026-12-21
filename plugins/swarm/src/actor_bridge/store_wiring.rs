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
use crate::task_dag::NodeWatch;
use crate::tools::register_swarm_domain_tools;
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Func, Input, Output};
use impromptu_core::config::{
    append_system_prompt,
    config_path,
    match_role_entry,
    resolve_path,
    try_load_config_section,
};
use impromptu_turn::ContextTurnExt;
use impromptu_store::{
    caller_for_store_ctx, ensure_store_daemon, epoch_now_ms, is_memory_target,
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
    "Reply Boundary: internal thinking, tool calls, and turn deltas remain in Tape/TraceDb; use `store_reply` for explicit user-facing or thread replies and `store_conversation` to read conversation messages.";

/// Runs ahead of default-priority `store.event` / `steer` hooks so a delivered turn-triggering
/// event is tracked even when a later policy hook denies it (keeping `agent-store-lifecycle` at
/// priority `0` so `app.shutdown` ordering against `imp.run.heartbeat_stop` stays unchanged).
const AGENT_STORE_CURSOR_PRIORITY: i32 = -100;

#[derive(Default)]
struct DeferredCursorState {
    /// Emitted turn-triggering `StoreEvent` seqs not yet committed by a finished turn.
    unacked: BTreeSet<u64>,
    /// Subset of `unacked` dispatched into the currently active turn.
    delivered_in_turn: BTreeSet<u64>,
    /// Highest `seq` passed to `cursor_advance` by `StoreWatcher`.
    staged_head: u64,
    /// Highest `seq` known to be persisted in `watcher_cursors`.
    committed: u64,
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
        !lock_or_recover(&self.state).unacked.is_empty()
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

    fn mark_delivered(&self, seq: u64) {
        let mut st = lock_or_recover(&self.state);
        if st.unacked.contains(&seq) {
            st.delivered_in_turn.insert(seq);
        }
    }

    fn max_delivered_in_turn(&self) -> Option<u64> {
        lock_or_recover(&self.state).delivered_in_turn.iter().copied().max()
    }

    fn discard_turn(&self) {
        lock_or_recover(&self.state).delivered_in_turn.clear();
    }

    /// Acknowledges a single `seq` intercepted outside the trunk's turn loop (e.g. routed to a
    /// prefix fork or deduplicated against a direct `parent_sink` push) and advances the persisted
    /// cursor up to the next still-unacked turn event.
    fn ack_seq(&self, store: &Store, principal: &str, seq: u64) -> Result<(), String> {
        let target = {
            let mut st = lock_or_recover(&self.state);
            st.unacked.remove(&seq);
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
        }
        Ok(())
    }

    fn commit_turn(&self, store: &Store, principal: &str) -> Result<(), String> {
        let target = {
            let mut st = lock_or_recover(&self.state);
            let delivered = std::mem::take(&mut st.delivered_in_turn);
            for s in delivered {
                st.unacked.remove(&s);
            }
            let safe = match st.unacked.first().copied() {
                Some(oldest) => oldest.saturating_sub(1),
                None => st.staged_head,
            };
            (safe > st.committed).then_some(safe)
        };
        if let Some(safe) = target {
            let persisted = self.persist_monotonic(store, principal, safe)?;
            self.observe_persisted(persisted);
        }
        Ok(())
    }
}

type CursorMap = BTreeMap<String, Arc<DeferredWatcherCursor>>;

fn record_delivered_store_event(cursors: &CursorMap, payload: &Value) {
    if payload.get("turn").and_then(Value::as_bool) != Some(true) {
        return;
    }
    if !payload.get("source").and_then(Value::as_str).is_some_and(|s| s.starts_with("store:")) {
        return;
    }
    let Some(seq) = payload.get("seq").and_then(Value::as_u64) else {
        return;
    };
    let alias = payload
        .get("store_alias")
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))
        .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
    if let Some(cursor) = cursors.get(&alias) {
        cursor.mark_delivered(seq);
    }
}

fn is_reviewer_watcher(role: Option<&str>, watch_targets: &[String]) -> bool {
    role.is_some_and(|r| r.trim().eq_ignore_ascii_case("reviewer"))
        || watch_targets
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
pub fn register_agent_spec(
    store: &Store,
    principal: &str,
    role: Option<&str>,
    s: &StoreAgentSpec,
    model: Option<&str>,
) -> Result<(), String> {
    let ex = actor_get(store, principal)?;
    let is_scoped_child_token = std::env::var_os(STORE_AUTH_TOKEN_ENV).is_some();
    let mut spec = json!({ "args": s.args });
    if let Some(cmd) = s.command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        spec["command"] = json!(cmd);
    }
    if let Some(c) = s.cwd.as_deref() {
        spec["cwd"] = json!(c.display().to_string());
    }
    let (mut old, mut meta) = ex.as_ref().map_or_else(|| (vec![], json!({})), |a| (a.handles_list(), a.meta.clone()));
    old.retain(|h| !h.trim().eq_ignore_ascii_case(super::watchdog::TAG_PAGED_OUT));
    if let Some(obj) = meta.as_object_mut() {
        super::watchdog::clear_paged_out_meta_map(obj);
        let was_active =
            obj.get(crate::activity::META_ACTIVE_TURN).and_then(Value::as_bool) == Some(true);
        let prev_active_seq =
            obj.get(crate::activity::META_ACTIVE_WAKE_SEQ).and_then(Value::as_u64).unwrap_or(0);
        if !ex.as_ref().is_some_and(crate::role_fork::is_fork_actor) {
            crate::activity::clear_active_turn_meta(obj);
        }
        if ex.is_some() {
            let prev_consumed = obj
                .get(crate::activity::META_CONSUMED_WAKE_SEQ)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cursor_seq =
                crate::edges::watcher_cursor_get(store, principal).ok().flatten().unwrap_or(0);
            let next_consumed =
                prev_consumed.max(cursor_seq).max(if was_active { prev_active_seq } else { 0 });
            if next_consumed > prev_consumed {
                obj.insert(crate::activity::META_CONSUMED_WAKE_SEQ.into(), json!(next_consumed));
            }
            if was_active {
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
    let delegated_tags: Vec<String> = if is_scoped_child_token {
        Vec::new()
    } else {
        let mut dt: Vec<String> = hs.iter().filter(|h| h.starts_with("role:")).cloned().collect();
        if dt.is_empty() {
            dt.push("actor".to_string());
        }
        dt
    };
    let caller = Caller::new(principal);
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
    )?;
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
                &[],
                &[impromptu_store::CommitOp::RemoveTags {
                    id: existing.id.clone(),
                    tags: stale_tags,
                    actor: caller.principal.clone(),
                }],
            );
        }
    }
    Ok(())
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
            actor_upsert(
                &s,
                &c,
                ActorUpsertReq {
                    id: a.id,
                    tags: a.tags,
                    handles: a.handles,
                    endpoints: a.endpoints,
                    working_on: a.working_on,
                    spec: a.spec,
                    meta: a.meta,
                    expected_version: a.expected_version,
                },
            )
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

struct OpenedAttachment {
    slot: StoreSlot,
    attached: AttachedStore,
    wired: WiredStore,
    cursor: Option<Arc<DeferredWatcherCursor>>,
    reconcile_in_review: bool,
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
    if let Some(p) = att_p.as_deref() {
        let ex = actor_get(&store, p)?;
        if ex.as_ref().is_some_and(crate::role_fork::is_fork_actor) {
            is_fork_principal = true;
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
    Ok(OpenedAttachment { slot, attached, wired, cursor: deferred_cursor, reconcile_in_review })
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
    let attach_nw =
        resolve_node_watch_from_file(cfg_p.as_deref(), primary_role.as_deref(), watcher_bg)?;
    let role_fork_cfg = crate::role_fork::RoleForkConfig::from_config_path(cfg_p.as_deref())?;
    let mut fork_watchers: Vec<ForkAwareWatcherSpec> = Vec::new();
    if role_fork_cfg.is_enabled_for_role(primary_role.as_deref())
        && !crate::role_fork::is_fork_process_env()
    {
        for (att_cfg, att_item) in atts.iter().zip(attached.iter_mut()) {
            if !att_item.primary {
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
            fork_watchers.push(ForkAwareWatcherSpec {
                alias: att_item.alias.clone(),
                store: att_item.store.clone(),
                principal: p.clone(),
                cfg: wcfg,
                shutdown_targets: shut,
                control_kinds,
                cursor,
            });
        }
    }
    StoreAdapter::from_attached(attached)?.register(ctx);
    if attach_nw {
        for ws in wired.iter().filter(|w| w.watcher_bg) {
            NodeWatch::with_defaults(ws.store.clone())
                .with_store_alias(ws.alias.clone())
                .register(ctx)?;
        }
    }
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
        let slot = RoleForkWatcherSlot::default();
        ctx.extensions.insert(slot.clone());
        for spec in fork_watchers {
            let slot_c = slot.clone();
            let ta = Arc::clone(&turn_active);
            ctx.source(move |sink, stop| {
                run_fork_aware_watcher(spec.clone(), slot_c.clone(), Arc::clone(&ta), sink, stop)
            });
        }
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
        ctx.func(
            Func::on(
                "agent-store-cursor",
                [DEFAULT_STORE_EVENT_KIND, STEER_EVENT_KIND],
                move |inp, _| {
                    if !inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                        record_delivered_store_event(&cursor_track, &inp.event.payload);
                    }
                    async { Ok(Output::default()) }
                },
            )
            .with_priority(AGENT_STORE_CURSOR_PRIORITY),
        );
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
    let (online, _stale, _age) = eval_actor_liveness(actor, DEFAULT_STALE_AFTER_SECS, now_ms);
    if !online {
        return false;
    }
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
            if let Some((prev_pid, prev_start, prev_ver)) = *guard {
                if prev_pid == pid && prev_ver == actor.version && prev_start != cur_start {
                    return false;
                }
            }
            *guard = Some((pid, cur_start, actor.version));
        }
        #[cfg(not(target_os = "linux"))]
        let _ = observed_pid;
    }
    true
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
    match ensure_store_daemon(None, cfg_path, &sock) {
        Ok(_) => Ok(Some(sock)),
        Err(e) if required => Err(e),
        Err(_) => Ok(None),
    }
}

fn resolve_node_watch_from_file(
    cfg_path: Option<&Path>,
    role: Option<&str>,
    watcher_bg: bool,
) -> Result<bool, String> {
    if !watcher_bg {
        return Ok(false);
    }
    let norm_role = opt_trimmed(role);
    let default_on = norm_role.as_deref().is_some_and(|r| r.eq_ignore_ascii_case("lead"));
    let Some(p) = cfg_path.filter(|p| p.exists()) else {
        return Ok(default_on);
    };
    let parse_bool = |v: Option<&Value>, label: &str| -> Result<Option<bool>, String> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(other) => Err(format!("invalid {label}: expected boolean, got {other}")),
        }
    };
    if let Some(ref r) = norm_role {
        let roles: BTreeMap<String, Value> = try_load_config_section(p, "roles")?;
        if let Some(rc) = match_role_entry(&roles, Some(r)) {
            if let Some(flag) = parse_bool(rc.get("node_watch"), &format!("[roles.{r}].node_watch"))? {
                return Ok(flag);
            }
        }
    }
    let store_sec: Value = try_load_config_section(p, "store")?;
    if let Some(flag) = parse_bool(store_sec.get("node_watch"), "[store].node_watch")? {
        return Ok(flag);
    }
    Ok(default_on)
}

fn load_role_store_config(cfg_p: Option<&Path>, role: Option<&str>) -> Result<StoreConfig, String> {
    let mut cfg = StoreConfig::load_from_path(cfg_p)?;
    let (Some(p), Some(r)) = (cfg_p, opt_trimmed(role)) else {
        return Ok(cfg);
    };
    let roles: BTreeMap<String, Value> = try_load_config_section(p, "roles")?;
    let Some(rc) = match_role_entry(&roles, Some(&r)) else {
        return Ok(cfg);
    };
    if let Some(rs) = rc.get("store").filter(|v| !v.is_null()) {
        let ov: StoreConfig = serde_json::from_value(rs.clone())
            .map_err(|e| format!("invalid [roles.{r}.store]: {e}"))?;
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
                    format!("unknown store alias '{alias}' in [roles.{r}].stores")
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
        if !turn_active.load(Ordering::Acquire) {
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
    let force_stop = kind == "turn.done"
        && payload["status"] == "preempted"
        && payload["force_stop"].as_bool() == Some(true);
    let stopping = inp.ctx().is_some_and(|c| {
        c.cancel.is_cancelled() || c.shutting_down || c.turn_state().shutting_down
    });
    if kind == "turn.done" && payload["status"] == "denied" {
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
            if kind == "turn.done" {
                if let Some(cursor) = cursors.get(&ws.alias) {
                    // Graceful mid-turn `shutdown` emits `turn.done` with `status = "completed"`
                    // after setting `shutting_down = true`; keep its cursor uncommitted so the
                    // interrupted event replays on restart.
                    if stopping || force_stop {
                        cursor.discard_turn();
                    } else if let Err(err) = cursor.commit_turn(&ws.store, &p) {
                        eprintln!("[store-wiring] cursor commit failed for {p}: {err}");
                    }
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
            } else if kind == "turn.done" || kind == "turn.error" {
                let _ = crate::activity::record_turn_end(&ws.store, &p, delivered_max);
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

async fn run_fork_aware_watcher(
    spec: ForkAwareWatcherSpec,
    slot: RoleForkWatcherSlot,
    turn_active: Arc<AtomicBool>,
    sink: EventQueue,
    stop: CancellationToken,
) {
    let raw_q = EventQueue::default();
    let watcher = StoreWatcher::new(spec.store.clone(), spec.cfg)
        .with_alias(&spec.alias)
        .with_turn_active(turn_active);
    let watcher_task = tokio::spawn(watcher.run(raw_q.clone(), stop.clone()));
    let self_canon = impromptu_store::backend::canonical_caller_principal(&spec.principal)
        .unwrap_or_else(|_| format!("agent:{}", spec.principal));
    loop {
        while let Some(ev) = raw_q.try_pop() {
            if stop.is_cancelled() {
                break;
            }
            if should_suppress_for_fork(&spec.store, &slot, &self_canon, &ev).await {
                if let (Some(ref cursor), Some(seq)) =
                    (&spec.cursor, ev.payload.get("seq").and_then(Value::as_u64))
                {
                    let c = Arc::clone(cursor);
                    let st = spec.store.clone();
                    let p = spec.principal.clone();
                    let _ = tokio::task::spawn_blocking(move || c.ack_seq(&st, &p, seq)).await;
                }
                continue;
            }
            let shutdown_ev = maybe_build_shutdown_event(
                &ev,
                &spec.alias,
                &spec.principal,
                &spec.shutdown_targets,
                &spec.control_kinds,
            );
            sink.push(ev);
            if let Some(sev) = shutdown_ev {
                sink.push(sev);
            }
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

async fn should_suppress_for_fork(
    store: &Store,
    slot: &RoleForkWatcherSlot,
    self_canon: &str,
    ev: &Event,
) -> bool {
    if ev.kind != DEFAULT_STORE_EVENT_KIND && ev.kind != STEER_EVENT_KIND {
        return false;
    }
    let inner_kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
    if inner_kind != crate::attention_cap::EVENT_WAKE_DELIVER {
        return false;
    }
    let Some(bridge) = slot.get() else {
        return false;
    };
    let seq = ev.payload.get("seq").and_then(Value::as_u64).unwrap_or(0);
    let store_ev: Option<StoreEvent> = if ev.kind == DEFAULT_STORE_EVENT_KIND {
        super::relay::parse_wrapped_store_event(&ev.payload)
    } else if seq > 0 {
        // Mid-turn `steer` previews omit raw `StoreEvent::payload`; load the authoritative event.
        let st = store.clone();
        tokio::task::spawn_blocking(move || {
            st.events_since(seq.saturating_sub(1), Some(4))
                .ok()
                .and_then(|list| list.into_iter().find(|e| e.seq == seq))
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    let Some(sev) = store_ev else {
        return false;
    };
    let target = sev
        .payload
        .get("target")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(sev.target.as_str())
        .trim();
    if target != self_canon {
        return false;
    }
    if sev
        .payload
        .get(crate::role_fork::PAYLOAD_FORK_DISPATCH_ID)
        .and_then(Value::as_str)
        .is_some_and(|id| bridge.role_fork().was_dispatch_pushed(id))
    {
        return true;
    }
    match bridge.decide_self_wake(&sev).await {
        Ok(decision) => decision.suppresses_trunk_delivery(),
        Err(err) => {
            eprintln!("[role_fork] watcher wake routing failed for {self_canon}: {err}");
            false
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
    Some(Event::new("shutdown", pl).with_priority(1))
}

fn targets_principal_local(target: &str, principal: &str) -> bool {
    let (t, p) = (target.trim(), principal.trim());
    !p.is_empty()
        && (t == p
            || t.strip_prefix("agent:") == Some(p)
            || p.strip_prefix("agent:") == Some(t))
}

//! Store agent lifecycle wiring, spec registration, and Store-routed Actor tools.

use super::review_reconcile::{InReviewReconcileConfig, InReviewReconciler};
use crate::actors::{
    actor_get, actor_handles_for, actor_patch_meta, actor_upsert, actor_upsert_host_spawn,
    agent_list, eval_actor_liveness, mark_actor_offline, set_working_on, strip_agent_prefix,
    touch_actor_heartbeat, ActorUpsertReq,
};
use crate::edges::{configure_swarm_store, with_swarm_watch_defaults};
use crate::process::{depth_from_env, opt_trimmed, parent_from_env};
use crate::review_gate::DEFAULT_REVIEWER_ROLE_TAG;
use crate::spawn::PROC_SCHEME;
use crate::task_dag::NodeWatch;
use crate::tools::register_swarm_domain_tools;
use impromptu_core::{lock_or_recover, Context, Func, Input, Output};
use impromptu_host::config::{
    append_system_prompt, config_path, match_role_entry, resolve_path, try_load_config_section,
};
use impromptu_host::ContextTurnExt;
use impromptu_store::{
    caller_for_store_ctx, ensure_store_daemon, epoch_now_ms, is_memory_target,
    is_remote_store_target, parse_store_override, parse_stores_value,
    resolve_shared_store_socket_path, store_tool_routed, watcher::STEER_EVENT_KIND, AttachedStore,
    Caller, EphemeralStore, EphemeralStoreDir, EphemeralStoreMode, RpcStoreOpener, Store,
    StoreAdapter, StoreAttachment, StoreConfig, StoreOpener, StoreRouter, StoreSlot, StoreTarget,
    StoreWatcherHooks, DEFAULT_STORE_ALIAS, DEFAULT_STORE_EVENT_KIND, STORE_AUTH_TOKEN_ENV,
    STORE_SOCKET_ENV,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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

    fn discard_turn(&self) {
        lock_or_recover(&self.state).delivered_in_turn.clear();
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
    let (old, mut meta) = ex.as_ref().map_or_else(|| (vec![], json!({})), |a| (a.handles_list(), a.meta.clone()));
    if let Some(obj) = meta.as_object_mut() {
        obj.remove("active_turn");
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
    actor_upsert_host_spawn(
        store,
        &Caller::new(principal),
        ActorUpsertReq {
            id: Some(principal.into()),
            handles: hs,
            endpoints: Some(endpoint_list),
            spec: Some(spec),
            meta: Some(meta),
            ..Default::default()
        },
        &delegated_tags,
    )
    .map(|_| ())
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
            meta.insert("door".into(), json!(impromptu_host::DoorClass::OneWay.as_str()));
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
    if let Some(p) = att_p.as_deref() {
        let ex = actor_get(&store, p)?;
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
    let watcher = att.watcher_enabled().then(|| {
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
    append_system_prompt(&mut sp, REPLY_BOUNDARY_PROMPT);
    ctx.set_system_prompt(sp);

    let cursors = Arc::new(cursor_map);
    let turn_active = Arc::new(AtomicBool::new(false));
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
    ctx.on(
        "agent-store-lifecycle",
        ["turn.start", "turn.done", "app.shutdown"],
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
                inp,
            ))
        },
    );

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

async fn handle_presence_lifecycle(
    stores: Vec<WiredStore>,
    cursors: Arc<CursorMap>,
    turn_active: Arc<AtomicBool>,
    inp: Input,
) -> Result<Output, String> {
    let kind = inp.event.kind.clone();
    let payload = inp.event.payload.clone();
    if kind == "turn.start" {
        turn_active.store(true, Ordering::Release);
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
            } else if kind == "turn.start" || kind == "turn.done" {
                let clean = strip_agent_prefix(&p);
                if !clean.is_empty() {
                    let active = (kind == "turn.start").then(|| json!(true));
                    let prev_turn_ms = actor_get(&ws.store, clean)
                        .ok()
                        .flatten()
                        .and_then(|a| {
                            a.meta.get(super::watchdog::META_LAST_TURN_MS).and_then(Value::as_i64)
                        })
                        .unwrap_or(0);
                    let last_turn_ms = epoch_now_ms().max(prev_turn_ms);
                    let _ = actor_patch_meta(
                        &ws.store,
                        &Caller::new(clean),
                        clean,
                        [
                            ("active_turn".into(), active),
                            (super::watchdog::META_LAST_TURN_MS.into(), Some(json!(last_turn_ms))),
                        ],
                        None,
                    );
                }
            } else {
                touch_heartbeat_throttled(&ws.store, &p, 0);
            }
        }
    })
    .await;
    if clear_turn_active {
        turn_active.store(false, Ordering::Release);
    }
    Ok(Output::default())
}

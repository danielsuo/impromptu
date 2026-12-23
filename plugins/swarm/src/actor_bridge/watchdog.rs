//! Opt-in capacity, stall, closed-card retirement & idle page-out watchdog
//! (`SwarmCapacityWatchdog` & `CapacityWatchdogConfig`).

use super::{ActorBridge, WakeStamp};
use crate::actors::{
    actor_delete, actor_get, actor_patch_meta, agent_list, canonical_actor_id,
    eval_actor_liveness, strip_agent_prefix, Actor, META_LIFECYCLE, META_MANUALLY_STOPPED,
    META_RETIRED, TAG_OFFLINE, TAG_RETIRED,
};
use crate::edges::{
    watcher_cursor_get, watcher_cursor_set, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_CLAIMS,
    EDGE_KIND_WORKING_ON,
};
use crate::path_locks::{LockIndex, STATE_LOCKS_INDEX};
use crate::spawn::{
    parse_target_uri, AgentStartArgs, AgentStopArgs, ChildSpec, ParsedTargetUri, SpawnHandle,
};
use crate::store_util::{has_tag, status_of, statuses_of};
use crate::task_dispatch::{is_task_user_stopped, TAG_LOCK, TAG_TASK};
use crate::edges::workflow::read_task_actor_edges;
use impromptu_core::{Context, EventQueue};
use impromptu_core::config::try_load_config;
use impromptu_turn::{ContextToolExt, FuncToolExt, ToolCall};
use impromptu_store::{
    epoch_now_ms, format_state_node_id, opt_trimmed_str, parse_actor_state_node_id, Caller,
    CommitError, CommitOp, Handle, Node, NodeQuery, Store, StoreEvent, STORE_PRINCIPAL,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Default continuous idle duration (minutes) before an idle agent is paged out (`0` disables).
pub const DEFAULT_PAGE_OUT_IDLE_MINS: u64 = 30;
/// Actor `meta` boolean flag set while an agent is paged out due to idleness.
pub const META_PAGED_OUT: &str = "paged_out";
/// Actor `meta` epoch-ms timestamp recording when the agent was paged out.
pub const META_PAGED_OUT_AT_MS: &str = "paged_out_at_ms";
/// Actor `meta` string reason recording why the agent was paged out.
pub const META_PAGED_OUT_REASON: &str = "paged_out_reason";
/// Actor `meta` monotonic epoch-ms timestamp stamped on `turn.start` / `turn.done` (distinct from
/// periodic heartbeats so short turns between sweeps reset idle timers without blocking page-out).
pub const META_LAST_TURN_MS: &str = "last_turn_ms";
/// Store event emitted when an idle agent is gracefully paged out.
pub const EVENT_AGENT_PAGED_OUT: &str = "agent.paged_out";
/// Store event emitted when a paged-out agent is transparently re-paged in on `wake.deliver`.
pub const EVENT_AGENT_PAGED_IN: &str = "agent.paged_in";
/// Store event emitted to `escalation_target` when automatic page-in retries are exhausted.
pub const EVENT_AGENT_PAGE_IN_FAILED: &str = "agent.page_in_failed";
/// Store event emitted when an ephemeral agent is retired by the watchdog.
pub const EVENT_AGENT_RETIRED: &str = "agent.retired";
/// Store event emitted by `ActorBridge` when a control or wake-relay event fails.
pub(crate) const EVENT_AGENT_ERROR: &str = "agent.error";
/// Default maximum automatic page-in attempts before alerting `escalation_target`.
pub const DEFAULT_PAGE_IN_MAX_ATTEMPTS: u32 = 3;
/// Default base exponential-backoff delay (ms) between failed page-in retries.
pub const DEFAULT_PAGE_IN_BACKOFF_MS: u64 = 1_000;
/// Maximum exponential-backoff delay (ms) between failed page-in retries.
pub const MAX_PAGE_IN_BACKOFF_MS: u64 = 60_000;

pub(super) const TAG_PAGED_OUT: &str = "paged_out";
pub(super) const MAX_PENDING_PAGE_IN_WAKES: usize = 32;
const DEFAULT_ESCALATION_TARGET: &str = "role:lead";

const TAG_STATE: &str = "state";
const TAG_ACTOR: &str = "actor";
const TAG_SANDBOX_DEV: &str = "sandbox:dev";
const TAG_PREFIX_EPHEMERAL_FOR: &str = "ephemeral_for:";
const TOOL_WORKSPACE_DIFF: &str = "workspace_diff";
const TOOL_WORKSPACE_GC: &str = "workspace_gc";
pub(crate) const REASON_IDLE_PAGE_OUT: &str = "idle_page_out";
const REASON_CLOSED_CARD_RETIRED: &str = "ephemeral_closed_card_retired";
const REASON_IDLE_RETIRED: &str = "ephemeral_idle_retired";
const GIT_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PageInOutcome {
    Started,
    Deferred,
    NotApplicable,
}

struct PageInFailure<'a> {
    canonical: &'a str,
    bare: &'a str,
    ev: &'a StoreEvent,
    attempts: u32,
    pending_seqs: Vec<u64>,
    error: &'a str,
    escalation_override: Option<&'a str>,
}

const PAGE_IN_CURSOR_SOURCE_LOOKBACK: u64 = 64;

pub(super) fn wake_source_seq(ev: &StoreEvent) -> Option<u64> {
    let direct = ev.payload.get("source_seq").and_then(Value::as_u64).filter(|&s| s > 0);
    let items_min = ev
        .payload
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|it| it.get("source_seq").and_then(Value::as_u64))
        .filter(|&s| s > 0)
        .min();
    direct.into_iter().chain(items_min).min()
}

fn seed_missing_page_in_cursor(
    store: &Store,
    bare: &str,
    wake_seq: u64,
    source_seq: u64,
) -> Result<(), String> {
    if wake_seq == 0 || watcher_cursor_get(store, bare)?.is_some() {
        return Ok(());
    }
    let mut seed = wake_seq - 1;
    // When the triggering `source_seq` sits just before `wake_seq` with no intervening `shutdown`
    // event, seed before `source_seq` (matching a normal pre-wake cursor) so `register_agent_spec`
    // copying `watcher_cursor` into `meta.consumed_wake_seq` does not hide pending `looking…`
    // activity before the respawned child starts its first turn.
    if source_seq > 0
        && source_seq < wake_seq
        && wake_seq - source_seq <= PAGE_IN_CURSOR_SOURCE_LOOKBACK
    {
        let candidate = source_seq - 1;
        let span = usize::try_from(wake_seq - candidate).unwrap_or(usize::MAX);
        let has_shutdown = store
            .events_since(candidate, Some(span))?
            .iter()
            .any(|e| e.seq < wake_seq && e.kind == "shutdown");
        if !has_shutdown {
            seed = candidate;
        }
    }
    watcher_cursor_set(store, bare, seed)
}

pub(super) fn page_in_backoff_ms(base: Duration, attempts: u32) -> i64 {
    let base_ms = u64::try_from(base.as_millis()).unwrap_or(MAX_PAGE_IN_BACKOFF_MS);
    if base_ms == 0 {
        return 0;
    }
    let shift = attempts.saturating_sub(1).min(16);
    let scaled = base_ms.saturating_mul(1u64 << shift);
    i64::try_from(scaled.min(MAX_PAGE_IN_BACKOFF_MS)).unwrap_or(i64::MAX)
}

struct RuntimeGuardOpts {
    check_os_children: bool,
    check_workspace_dirty: bool,
}

struct WatchdogApplyOpts {
    delete_retired: bool,
    page_out_idle_secs: u64,
    ephemeral_idle_grace_secs: u64,
    wake_snapshot: Option<BTreeMap<String, WakeStamp>>,
}

impl WatchdogApplyOpts {
    fn from_config(
        cfg: &CapacityWatchdogConfig,
        delete_retired: bool,
        wake_snapshot: Option<BTreeMap<String, WakeStamp>>,
    ) -> Self {
        Self {
            delete_retired,
            page_out_idle_secs: cfg.page_out_idle_mins.saturating_mul(60),
            ephemeral_idle_grace_secs: cfg.ephemeral_idle_grace_secs,
            wake_snapshot,
        }
    }
}

pub(super) fn context_has_workspace_tools(ctx: &Context) -> bool {
    ctx.funcs.iter().any(|f| {
        f.is_tool() && matches!(f.name.as_str(), TOOL_WORKSPACE_DIFF | TOOL_WORKSPACE_GC)
    })
}

impl ActorBridge {
    pub(super) fn spawn_watchdog_loop(
        &self,
        wd_cfg: CapacityWatchdogConfig,
        stop: CancellationToken,
    ) {
        let interval = Duration::from_secs(wd_cfg.sweep_interval_secs.max(1));
        let bridge = self.clone();
        tokio::spawn(async move {
            let wd = Arc::new(Mutex::new(SwarmCapacityWatchdog::new(wd_cfg)));
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(interval) => {}
                }
                let now_ms = epoch_now_ms();
                if let Err(err) = bridge.run_watchdog_sweep_shared(&wd, now_ms).await {
                    eprintln!("[watchdog] sweep failed: {err}");
                }
            }
        });
    }

    async fn run_watchdog_sweep_shared(
        &self,
        wd: &Arc<Mutex<SwarmCapacityWatchdog>>,
        now_ms: i64,
    ) -> Result<WatchdogActionReport, String> {
        let escalation_target = {
            let g = wd.lock().unwrap_or_else(|e| e.into_inner());
            g.cfg.escalation_target.clone()
        };
        let _ = self.retry_pending_page_ins_with_target(now_ms, Some(&escalation_target)).await;
        let self_p = self.cfg.spawn.config().self_principal;
        let caller = Caller::new(&self_p);
        let wake_snapshot = self.wake_snapshot();
        let (wd_c, st_c, cal_c) = (Arc::clone(wd), self.cfg.store.clone(), caller);
        let (rep, opts) = tokio::task::spawn_blocking(move || {
            let mut g = wd_c.lock().unwrap_or_else(|e| e.into_inner());
            let opts = WatchdogApplyOpts::from_config(
                &g.cfg,
                g.cfg.delete_retired_ephemeral,
                Some(wake_snapshot),
            );
            g.sweep(&st_c, &cal_c, now_ms).map(|r| (r, opts))
        })
        .await
        .map_err(|e| e.to_string())??;
        let action_rep = self.apply_watchdog_report_with_opts(rep, &opts, now_ms).await;
        if !action_rep.paged_out.is_empty() {
            wd.lock().unwrap_or_else(|e| e.into_inner()).record_paged_out(&action_rep.paged_out);
        }
        Ok(action_rep)
    }

    /// Runs a single deterministic watchdog sweep at `now_ms` and applies eligible retirements
    /// (closed-card + unbound idle ephemeral), safe idle page-outs, and due page-in retries.
    pub async fn run_watchdog_sweep_once(
        &self,
        wd: &mut SwarmCapacityWatchdog,
        now_ms: i64,
    ) -> Result<WatchdogActionReport, String> {
        let escalation_target = wd.cfg.escalation_target.clone();
        let _ = self.retry_pending_page_ins_with_target(now_ms, Some(&escalation_target)).await;
        let self_p = self.cfg.spawn.config().self_principal;
        let caller = Caller::new(&self_p);
        let opts = WatchdogApplyOpts::from_config(
            &wd.cfg,
            wd.cfg.delete_retired_ephemeral,
            Some(self.wake_snapshot()),
        );
        let mut wd_owned = std::mem::take(wd);
        let st_c = self.cfg.store.clone();
        let (wd_back, res) = tokio::task::spawn_blocking(move || {
            let r = wd_owned.sweep(&st_c, &caller, now_ms);
            (wd_owned, r)
        })
        .await
        .map_err(|e| e.to_string())?;
        *wd = wd_back;
        let rep = res?;
        let action_rep = self.apply_watchdog_report_with_opts(rep, &opts, now_ms).await;
        wd.record_paged_out(&action_rep.paged_out);
        Ok(action_rep)
    }

    /// Applies the retirement and idle page-out candidates from a [`CapacitySweepReport`],
    /// re-checking live locks, Store/OS child processes, and workspace dirtiness under the
    /// bridge's paging lock before stopping, pruning state, or calling `workspace_gc`.
    pub async fn apply_watchdog_report(
        &self,
        sweep: CapacitySweepReport,
        delete_retired: bool,
        now_ms: i64,
    ) -> WatchdogActionReport {
        let default_cfg = CapacityWatchdogConfig::default();
        let cfg = self.watchdog.as_ref().unwrap_or(&default_cfg);
        let opts = WatchdogApplyOpts::from_config(cfg, delete_retired, None);
        self.apply_watchdog_report_with_opts(sweep, &opts, now_ms).await
    }

    async fn apply_watchdog_report_with_opts(
        &self,
        sweep: CapacitySweepReport,
        opts: &WatchdogApplyOpts,
        now_ms: i64,
    ) -> WatchdogActionReport {
        let closed_set: HashSet<String> = sweep.closed_card_retired.iter().cloned().collect();
        let retire_list = sweep.retired_workers.clone();
        let page_out_list = sweep.paged_out_workers.clone();
        let mut out = WatchdogActionReport {
            skipped: sweep.skipped_workers.clone(),
            sweep,
            ..Default::default()
        };
        for p in retire_list {
            let is_closed_card = closed_set.contains(&p);
            self.retire_worker(&p, is_closed_card, opts, now_ms, &mut out).await;
        }
        for p in page_out_list {
            self.page_out_worker(&p, opts, now_ms, &mut out).await;
        }
        out
    }

    fn has_wake_since(
        &self,
        canonical: &str,
        wake_snapshot: Option<&BTreeMap<String, WakeStamp>>,
    ) -> bool {
        let (Some(stamp), Some(snap)) = (self.last_wake(canonical), wake_snapshot) else {
            return false;
        };
        let prev = snap.get(canonical).copied().unwrap_or_default();
        stamp.count > prev.count || stamp.seq > prev.seq
    }

    fn is_recently_active(
        &self,
        canonical: &str,
        actor: &Actor,
        wake_snapshot: Option<&BTreeMap<String, WakeStamp>>,
        now_ms: i64,
        idle_secs: u64,
    ) -> bool {
        if self.has_wake_since(canonical, wake_snapshot) {
            return true;
        }
        if idle_secs == 0 {
            return false;
        }
        if let Some(stamp) = self.last_wake(canonical) {
            if elapsed_secs(stamp.at_ms, now_ms) < idle_secs {
                return true;
            }
        }
        let last_turn = [actor_last_turn_ms(actor), self.local_last_turn_ms(canonical)]
            .into_iter()
            .flatten()
            .max();
        last_turn.is_some_and(|lt| elapsed_secs(lt, now_ms) < idle_secs)
    }

    /// Retries any queued `wake.deliver` page-ins whose exponential-backoff deadline has elapsed
    /// at `now_ms`. Returns the number of actors whose queued wakes were relayed.
    pub async fn retry_pending_page_ins(&self, now_ms: i64) -> usize {
        self.retry_pending_page_ins_with_target(now_ms, None).await
    }

    async fn retry_pending_page_ins_with_target(
        &self,
        now_ms: i64,
        escalation_target: Option<&str>,
    ) -> usize {
        let due = self.due_page_in_retries(now_ms);
        let mut delivered = 0usize;
        for (canonical, ev) in due {
            match self.relay_wake_deliver_at(&ev, now_ms, true, escalation_target).await {
                Ok(true) => delivered += 1,
                Ok(false) => {}
                Err(err) => {
                    eprintln!("[watchdog] page-in retry for '{canonical}' failed: {err}");
                }
            }
        }
        delivered
    }

    fn resolve_escalation_target(&self, override_target: Option<&str>) -> String {
        override_target
            .and_then(|s| opt_trimmed_str(Some(s)))
            .or_else(|| {
                self.watchdog
                    .as_ref()
                    .and_then(|w| opt_trimmed_str(Some(w.escalation_target.as_str())))
            })
            .unwrap_or(DEFAULT_ESCALATION_TARGET)
            .to_string()
    }

    async fn emit_page_in_failed(&self, failure: PageInFailure<'_>) {
        let PageInFailure {
            canonical,
            bare,
            ev,
            attempts,
            pending_seqs,
            error: err,
            escalation_override,
        } = failure;
        let fallback_target = self.resolve_escalation_target(escalation_override);
        let max_attempts = self.page_in_max_attempts;
        let mut payload = json!({
            "actor_id": canonical,
            "principal": bare,
            "attempts": attempts,
            "max_attempts": max_attempts,
            "error": err,
            "wake_seq": ev.seq,
            "pending_wake_seqs": pending_seqs,
            "urgent": true,
            "text": format!(
                "[escalation] Failed to page in @{bare} ({canonical}) after {attempts} attempt(s) for wake seq {}: {err}",
                ev.seq
            ),
        });
        let hint_node_id = ["node_id", "thread_id"]
            .into_iter()
            .find_map(|k| opt_trimmed_str(ev.payload.get(k).and_then(Value::as_str)))
            .map(str::to_string);
        if let Some(ref node_id) = hint_node_id {
            payload["node_id"] = json!(node_id);
        }
        let st = self.cfg.store.clone();
        let caller = Caller::new(&self.cfg.spawn.config().self_principal);
        let target_log = fallback_target.clone();
        let bare_log = bare.to_string();
        let bare_for_route = bare.to_string();
        let res = tokio::task::spawn_blocking(move || {
            let target = if crate::goal_pm::is_lead_target_sync(&st, &fallback_target) {
                let actor = actor_get(&st, &bare_for_route).ok().flatten();
                crate::goal_pm::resolve_active_pm_for_actor_sync(
                    &st,
                    &bare_for_route,
                    actor.as_ref(),
                    hint_node_id.as_deref(),
                )
                .map(|(s, _)| s.pm_id)
                .unwrap_or(fallback_target)
            } else {
                fallback_target
            };
            st.emit_event(&caller, EVENT_AGENT_PAGE_IN_FAILED, &target, Some(payload))
        })
        .await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(emit_err)) => eprintln!(
                "[watchdog] failed to emit {EVENT_AGENT_PAGE_IN_FAILED} for '{bare_log}' to '{target_log}': {emit_err}"
            ),
            Err(join_err) => eprintln!(
                "[watchdog] failed to join {EVENT_AGENT_PAGE_IN_FAILED} emit for '{bare_log}': {join_err}"
            ),
        }
    }

    /// Re-pages in `canonical` if it is currently stopped, satisfies
    /// [`is_paged_out_wakeable_actor`], and is owned by this supervisor. Caller must hold
    /// `self.paging_lock`. Seeds a missing `watcher_cursors` row before the triggering wake
    /// (`source_seq - 1` when within [`PAGE_IN_CURSOR_SOURCE_LOOKBACK`] with no intervening
    /// `shutdown`, else `earliest_wake_seq - 1`) before starting so `proc://` children never jump
    /// past the triggering `wake.deliver`. On start
    /// failure, queues `ev` for bounded exponential-backoff retry and emits
    /// [`EVENT_AGENT_PAGE_IN_FAILED`] to `escalation_target` once exhausted.
    pub(super) async fn maybe_page_in_actor_locked(
        &self,
        agent_id: &str,
        canonical: &str,
        ev: &StoreEvent,
        now_ms: i64,
        is_retry: bool,
        escalation_override: Option<&str>,
    ) -> Result<PageInOutcome, String> {
        let bare = strip_agent_prefix(agent_id).to_string();
        let self_p = self.cfg.spawn.config().self_principal;
        if bare.is_empty() || bare == strip_agent_prefix(&self_p) {
            return Ok(PageInOutcome::NotApplicable);
        }
        if self.cfg.spawn.is_running(&bare) {
            return Ok(PageInOutcome::NotApplicable);
        }
        let st = self.cfg.store.clone();
        let cid = canonical.to_string();
        let Some(actor) = tokio::task::spawn_blocking(move || actor_get(&st, &cid))
            .await
            .map_err(|e| e.to_string())??
        else {
            return Ok(PageInOutcome::NotApplicable);
        };
        if !is_paged_out_wakeable_actor(&actor)
            || !is_owned_by_supervisor(&actor, &self.cfg.spawn, &self_p)
        {
            return Ok(PageInOutcome::NotApplicable);
        }
        if self.should_defer_page_in(canonical, ev, now_ms, is_retry) {
            return Ok(PageInOutcome::Deferred);
        }

        let earliest_seq = self
            .earliest_pending_page_in_seq(canonical)
            .map_or(ev.seq, |s| if ev.seq == 0 { s } else { s.min(ev.seq) });
        let earliest_source_seq = self
            .earliest_pending_page_in_source_seq(canonical)
            .into_iter()
            .chain(wake_source_seq(ev))
            .min()
            .unwrap_or(0);
        let start_res: Result<(), String> = async {
            if earliest_seq > 0 {
                let st_cur = self.cfg.store.clone();
                let bare_cur = bare.clone();
                tokio::task::spawn_blocking(move || {
                    seed_missing_page_in_cursor(&st_cur, &bare_cur, earliest_seq, earliest_source_seq)
                })
                .await
                .map_err(|e| e.to_string())??;
            }
            self.cfg
                .spawn
                .tool_start(AgentStartArgs { principal: bare.clone(), ..Default::default() })
                .await
                .map(|_| ())
        }
        .await;
        if let Err(err) = start_res {
            if let Some((attempts, pending_seqs)) =
                self.record_page_in_failure(canonical, ev, now_ms)
            {
                self.emit_page_in_failed(PageInFailure {
                    canonical,
                    bare: &bare,
                    ev,
                    attempts,
                    pending_seqs,
                    error: &err,
                    escalation_override,
                })
                .await;
            }
            return Err(err);
        }

        let st_patch = self.cfg.store.clone();
        let bare_patch = bare.clone();
        let cid_emit = canonical.to_string();
        let self_caller = Caller::new(&self_p);
        tokio::task::spawn_blocking(move || {
            clear_paged_out_meta(&st_patch, &bare_patch)?;
            let _ = st_patch.emit_event(
                &self_caller,
                EVENT_AGENT_PAGED_IN,
                &cid_emit,
                Some(json!({ "principal": bare_patch, "reason": "wake.deliver" })),
            );
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(PageInOutcome::Started)
    }

    pub(super) async fn clear_paged_out_if_set(&self, canonical: &str) {
        let st = self.cfg.store.clone();
        let bare = strip_agent_prefix(canonical).to_string();
        if bare.is_empty() {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(Some(actor)) = actor_get(&st, &bare) {
                if is_paged_out_actor(&actor) {
                    let _ = clear_paged_out_meta(&st, &bare);
                }
            }
        })
        .await;
    }

    fn running_pid(&self, bare: &str, actor: &Actor) -> Option<u32> {
        self.cfg
            .spawn
            .list(None, false)
            .into_iter()
            .find(|c| c.running && c.principal == bare)
            .and_then(|c| c.pid)
            .or_else(|| {
                (!actor.offline)
                    .then(|| actor.meta.get("pid").and_then(Value::as_u64))
                    .flatten()
                    .and_then(|v| u32::try_from(v).ok())
            })
    }

    fn workspace_tool_ctx(&self, tool_name: &str) -> Option<Context> {
        let has_tool = |ctx: &Context| ctx.funcs.iter().any(|f| f.is_tool() && f.name == tool_name);
        if let Some(ctx) = self.tool_ctx.read().unwrap_or_else(|e| e.into_inner()).clone() {
            if has_tool(&ctx) {
                return Some(ctx);
            }
        }
        // `SpawnHandle::sync_context` runs after all plugins (including `workspace`) finish
        // installing, so fall back to it when `ActorBridge` was attached before `workspace`.
        self.cfg.spawn.base_context().filter(has_tool)
    }

    async fn invoke_workspace_tool(
        &self,
        mut ws_ctx: Context,
        tool_name: &str,
        call_id: String,
        args: Value,
    ) -> Result<String, String> {
        let queue = EventQueue::default();
        let shutdown = self.cfg.spawn.config().shutdown;
        let call = ToolCall { id: call_id, name: tool_name.into(), args, signature: None };
        let res = ws_ctx
            .invoke_tool_checked(call, 0, 0, &queue, &shutdown)
            .await
            .map_err(|_| format!("{tool_name} cancelled: supervisor is shutting down"))?;
        res.output
    }

    async fn is_workspace_dirty(&self, bare: &str, actor: &Actor, saved: Option<&ChildSpec>) -> bool {
        if is_meta_workspace_dirty(actor)
            || saved.is_some_and(|s| {
                s.meta.get("workspace_dirty").and_then(Value::as_bool) == Some(true)
            })
        {
            return true;
        }
        let ws = extract_workspace_ref(actor, saved, false);
        if let Some(ref ws_id) = ws.id {
            if let Some(ws_ctx) = self.workspace_tool_ctx(TOOL_WORKSPACE_DIFF) {
                match self
                    .invoke_workspace_tool(
                        ws_ctx,
                        TOOL_WORKSPACE_DIFF,
                        format!("watchdog-diff-{bare}"),
                        json!({ "id": ws_id, "stat_only": true }),
                    )
                    .await
                {
                    Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                        Ok(val) => {
                            let dirty = val.get("dirty").and_then(Value::as_bool).unwrap_or(true);
                            let changed = val
                                .get("changed_files")
                                .and_then(Value::as_array)
                                .is_some_and(|a| !a.is_empty());
                            if dirty || changed {
                                return true;
                            }
                        }
                        Err(err) => {
                            eprintln!(
                                "[watchdog] invalid {TOOL_WORKSPACE_DIFF} payload for '{ws_id}': {err}"
                            );
                            return true;
                        }
                    },
                    Err(err) if is_workspace_not_found_err(&err) => {}
                    Err(err) => {
                        eprintln!("[watchdog] {TOOL_WORKSPACE_DIFF} failed for '{ws_id}': {err}");
                        return true;
                    }
                }
            }
        }
        if let Some(path) = ws.path {
            let differs_from_cwd =
                ws.id.is_some() || std::env::current_dir().ok().as_deref() != Some(path.as_path());
            if differs_from_cwd && path.join(".git").exists() {
                return is_git_worktree_dirty(&path).await;
            }
        }
        false
    }

    async fn check_runtime_guards(
        &self,
        bare: &str,
        actor: &Actor,
        bound_tasks: &[String],
        saved: Option<&ChildSpec>,
        now_ms: i64,
        guard_opts: RuntimeGuardOpts,
    ) -> Option<WatchdogSkipReason> {
        let st = self.cfg.store.clone();
        let bare_s = bare.to_string();
        let tasks_s = bound_tasks.to_vec();
        let store_guard = tokio::task::spawn_blocking(move || -> Result<Option<WatchdogSkipReason>, String> {
            let agents = agent_list(&st, None, None)?;
            if live_store_parents(&agents).contains(&bare_s) {
                return Ok(Some(WatchdogSkipReason::LiveChild));
            }
            let lock_nodes = st.node_query(NodeQuery {
                tags: vec![TAG_LOCK.into()],
                ..Default::default()
            })?;
            let locks = collect_active_locks(&st, &lock_nodes, now_ms)?;
            if locks.blocks(&bare_s, &tasks_s) {
                return Ok(Some(WatchdogSkipReason::ActivePathLock));
            }
            Ok(None)
        })
        .await;
        match store_guard {
            Ok(Ok(Some(reason))) => return Some(reason),
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                eprintln!("[watchdog] lock/child guard failed for '{bare}': {err}");
                return Some(WatchdogSkipReason::ActivePathLock);
            }
            Err(err) => {
                eprintln!("[watchdog] lock/child guard join failed for '{bare}': {err}");
                return Some(WatchdogSkipReason::ActivePathLock);
            }
        }
        if guard_opts.check_os_children {
            if let Some(pid) = self.running_pid(bare, actor) {
                let has_children =
                    tokio::task::spawn_blocking(move || has_live_child_processes(pid))
                        .await
                        .unwrap_or(true);
                if has_children {
                    return Some(WatchdogSkipReason::LiveChild);
                }
            }
        }
        if guard_opts.check_workspace_dirty && self.is_workspace_dirty(bare, actor, saved).await {
            return Some(WatchdogSkipReason::DirtyWorkspace);
        }
        None
    }

    async fn retire_worker(
        &self,
        principal: &str,
        is_closed_card: bool,
        opts: &WatchdogApplyOpts,
        now_ms: i64,
        out: &mut WatchdogActionReport,
    ) {
        let delete_retired = opts.delete_retired;
        let bare = strip_agent_prefix(principal).to_string();
        let sh = &self.cfg.spawn;
        let self_p = sh.config().self_principal;
        if bare.is_empty() || bare == strip_agent_prefix(&self_p) {
            return;
        }
        let _guard = self.paging_lock.lock().await;
        let canonical = canonical_actor_id(&bare).unwrap_or_else(|_| format!("agent:{bare}"));
        let st = self.cfg.store.clone();
        let bare_q = bare.clone();
        let cid_q = canonical.clone();
        let fetched = tokio::task::spawn_blocking(
            move || -> Result<Option<(Actor, bool, bool)>, String> {
                let Some(actor) = actor_get(&st, &bare_q)? else {
                    return Ok(None);
                };
                let bound = ephemeral_for_tasks(&actor);
                let all_done = if bound.is_empty() {
                    true
                } else {
                    let mut ok = true;
                    let worker_paged_out = is_paged_out_actor(&actor);
                    for tid in &bound {
                        let task_node = st.node_get(tid)?;
                        if !is_bound_task_retirable(
                            task_node.as_ref(),
                            &bare_q,
                            actor.offline,
                            worker_paged_out,
                        ) {
                            ok = false;
                            break;
                        }
                    }
                    ok
                };
                let has_other_open_task = st
                    .node_query(NodeQuery { tags: vec![TAG_TASK.into()], ..Default::default() })?
                    .iter()
                    .any(|n| {
                        !n.deleted
                            && !is_terminal_node(n)
                            && strip_agent_prefix(&n.owner) == bare_q
                            && !bound.iter().any(|tid| tid == &n.id)
                    });
                let mut has_open_work = has_other_open_task || (!bound.is_empty() && !all_done);
                if !has_open_work && !is_closed_card && bound.is_empty() {
                    for owner in [cid_q, bare_q] {
                        if st
                            .node_query(NodeQuery { owner: Some(owner), ..Default::default() })?
                            .iter()
                            .any(|n| !n.deleted && !is_infra_node(n) && !is_terminal_node(n))
                        {
                            has_open_work = true;
                            break;
                        }
                    }
                }
                Ok(Some((actor, all_done, has_open_work)))
            },
        )
        .await;
        let Some((actor, all_done, has_open_work)) = (match fetched {
            Ok(Ok(v)) => v,
            Ok(Err(err)) => {
                eprintln!("[watchdog] retire lookup failed for '{bare}': {err}");
                return;
            }
            Err(_) => return,
        }) else {
            return;
        };
        if !is_owned_by_supervisor(&actor, sh, &self_p) {
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::Retire, WatchdogSkipReason::NotOwned));
            return;
        }
        if !is_ephemeral_agent(&actor) {
            return;
        }
        if crate::role_fork::is_fork_actor(&actor) {
            let st_f = self.cfg.store.clone();
            let actor_f = actor.clone();
            let bare_f = bare.clone();
            let pending_fork = tokio::task::spawn_blocking(move || {
                let trunk = crate::role_fork::fork_parent_of_actor(&actor_f);
                let live_pid = actor_f
                    .meta
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok())
                    .is_some_and(|pid| {
                        crate::role_fork::is_live_detached_fork_pid(
                            pid,
                            Some(&bare_f),
                            trunk.as_deref(),
                        )
                    });
                live_pid || crate::role_fork::has_fork_inflight(&st_f, &actor_f)
            })
            .await
            .unwrap_or(true);
            if pending_fork {
                out.skipped.push(WatchdogSkip::new(
                    &bare,
                    WatchdogActionKind::Retire,
                    WatchdogSkipReason::Busy,
                ));
                return;
            }
        }
        if !delete_retired && crate::actors::is_retired_actor(&actor) {
            return;
        }
        let bound = ephemeral_for_tasks(&actor);
        let closed = is_closed_card || !bound.is_empty();
        if !bound.is_empty() && !all_done {
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::Retire, WatchdogSkipReason::TaskNotDone));
            return;
        }
        let quiescent = actor.offline
            || (!actor.is_turn_active()
                && actor.working_on.is_none()
                && self.local_turn_active(&canonical) != Some(true));
        let recently_active = if closed {
            !actor.offline && self.has_wake_since(&canonical, opts.wake_snapshot.as_ref())
        } else {
            self.is_recently_active(
                &canonical,
                &actor,
                opts.wake_snapshot.as_ref(),
                now_ms,
                opts.ephemeral_idle_grace_secs,
            )
        };
        if !quiescent || has_open_work || recently_active {
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::Retire, WatchdogSkipReason::Busy));
            return;
        }
        let saved = sh.saved_spec(&bare);
        let is_running = sh.is_running(&bare);
        let already_offline = actor.offline && !is_paged_out_actor(&actor) && !is_running;
        if let Some(reason) = self
            .check_runtime_guards(
                &bare,
                &actor,
                &bound,
                saved.as_ref(),
                now_ms,
                RuntimeGuardOpts {
                    check_os_children: false,
                    check_workspace_dirty: !already_offline,
                },
            )
            .await
        {
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::Retire, reason));
            return;
        }

        let stop_reason = if closed { REASON_CLOSED_CARD_RETIRED } else { REASON_IDLE_RETIRED };
        let ws = extract_workspace_ref(&actor, saved.as_ref(), closed);
        let needs_ws_gc = closed
            && ws.is_dev
            && ws.id.is_some()
            && self.workspace_tool_ctx(TOOL_WORKSPACE_GC).is_some();

        if is_running {
            // Stop with delete=false first when GC is pending so a dirty/unmerged refusal keeps
            // the Actor node and its workspace_id discoverable instead of orphaning work.
            let stop_res = sh
                .tool_stop(AgentStopArgs {
                    principal: bare.clone(),
                    delete: Some(delete_retired && !needs_ws_gc),
                    reason: Some(stop_reason.into()),
                })
                .await;
            if let Err(err) = stop_res {
                eprintln!("[watchdog] failed to stop '{bare}' for retirement: {err}");
                out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::Retire, WatchdogSkipReason::StopFailed));
                return;
            }
        }

        let mut cleaned_ws: Option<String> = None;
        let mut skipped_dirty_ws: Option<String> = None;
        let mut skipped_in_use_ws: Option<String> = None;
        if let (true, Some(ws_id), Some(ws_ctx)) =
            (closed && ws.is_dev, ws.id.as_deref(), self.workspace_tool_ctx(TOOL_WORKSPACE_GC))
        {
            let st_ws = self.cfg.store.clone();
            let sh_ws = sh.clone();
            let bare_ws = bare.clone();
            let bound_ws = bound.clone();
            let ws_id_owned = ws_id.to_string();
            let ws_in_use = match tokio::task::spawn_blocking(move || {
                workspace_still_referenced(&st_ws, &sh_ws, &bare_ws, &bound_ws, &ws_id_owned)
            })
            .await
            {
                Ok(Ok(in_use)) => in_use,
                Ok(Err(err)) => {
                    eprintln!("[watchdog] workspace reuse check failed for '{ws_id}': {err}");
                    out.skipped.push(WatchdogSkip::new(
                        &bare,
                        WatchdogActionKind::Retire,
                        WatchdogSkipReason::WorkspaceGcFailed,
                    ));
                    return;
                }
                Err(err) => {
                    eprintln!("[watchdog] workspace reuse check panicked for '{ws_id}': {err}");
                    out.skipped.push(WatchdogSkip::new(
                        &bare,
                        WatchdogActionKind::Retire,
                        WatchdogSkipReason::WorkspaceGcFailed,
                    ));
                    return;
                }
            };
            if ws_in_use {
                // Keep the workspace intact for the active/paged-out retry worker or non-terminal
                // task referencing it, while still retiring this superseded ephemeral actor.
                skipped_in_use_ws = Some(ws_id.to_string());
            } else {
                match self
                    .invoke_workspace_tool(
                        ws_ctx,
                        TOOL_WORKSPACE_GC,
                        format!("watchdog-gc-{bare}"),
                        json!({ "id": ws_id, "force": false }),
                    )
                    .await
                {
                    Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                        Ok(val) => {
                            let skipped_dirty = val
                                .get("skipped_dirty")
                                .and_then(Value::as_array)
                                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(ws_id)));
                            if skipped_dirty {
                                if already_offline {
                                    // Leave dirty workspace intact on disk (force=false), but still
                                    // retire the already-exited ephemeral actor so it does not linger.
                                    skipped_dirty_ws = Some(ws_id.to_string());
                                } else {
                                    out.skipped.push(WatchdogSkip::new(
                                        &bare,
                                        WatchdogActionKind::Retire,
                                        WatchdogSkipReason::DirtyWorkspace,
                                    ));
                                    return;
                                }
                            }
                            let removed = val
                                .get("removed")
                                .and_then(Value::as_array)
                                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(ws_id)));
                            if removed {
                                cleaned_ws = Some(ws_id.to_string());
                            }
                        }
                        Err(err) => {
                            eprintln!(
                                "[watchdog] invalid {TOOL_WORKSPACE_GC} payload for '{ws_id}': {err}"
                            );
                            out.skipped.push(WatchdogSkip::new(
                                &bare,
                                WatchdogActionKind::Retire,
                                WatchdogSkipReason::WorkspaceGcFailed,
                            ));
                            return;
                        }
                    },
                    Err(err) if is_workspace_not_found_err(&err) => {}
                    Err(err) if is_workspace_dirty_err(&err) => {
                        if already_offline {
                            skipped_dirty_ws = Some(ws_id.to_string());
                        } else {
                            out.skipped.push(WatchdogSkip::new(
                                &bare,
                                WatchdogActionKind::Retire,
                                WatchdogSkipReason::DirtyWorkspace,
                            ));
                            return;
                        }
                    }
                    Err(err) => {
                        eprintln!("[watchdog] {TOOL_WORKSPACE_GC} failed for '{ws_id}': {err}");
                        out.skipped.push(WatchdogSkip::new(
                            &bare,
                            WatchdogActionKind::Retire,
                            WatchdogSkipReason::WorkspaceGcFailed,
                        ));
                        return;
                    }
                }
            }
        }

        if delete_retired && sh.saved_spec(&bare).is_some() {
            let _ = sh
                .tool_stop(AgentStopArgs {
                    principal: bare.clone(),
                    delete: Some(true),
                    reason: Some(stop_reason.into()),
                })
                .await;
        }

        let st_d = self.cfg.store.clone();
        let extra_d = self.cfg.extra_stores.clone();
        let bare_d = bare.clone();
        let cid_d = canonical.clone();
        let self_caller = Caller::new(&self_p);
        let cleaned_for_ev = cleaned_ws.clone();
        let skipped_dirty_for_ev = skipped_dirty_ws.clone();
        let skipped_in_use_for_ev = skipped_in_use_ws.clone();
        let prune_state = delete_retired || closed;
        let (pruned, delete_failed) = tokio::task::spawn_blocking(move || {
            let pruned = if prune_state {
                match prune_agent_state_nodes(&st_d, &bare_d) {
                    Ok(ids) => ids,
                    Err(err) => {
                        eprintln!("[watchdog] failed to prune state for '{bare_d}': {err}");
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            };
            let mut delete_failed = false;
            if delete_retired {
                if let Err(err) = actor_delete(&st_d, &Caller::new(&bare_d), &bare_d) {
                    eprintln!("[watchdog] failed to delete retired actor '{bare_d}': {err}");
                    delete_failed = true;
                }
                for ex in &extra_d {
                    if let Err(err) = actor_delete(ex, &Caller::new(&bare_d), &bare_d) {
                        eprintln!(
                            "[watchdog] failed to delete retired actor '{bare_d}' from extra store: {err}"
                        );
                    }
                }
            } else {
                let _ = crate::actors::mark_actor_retired_as(
                    &st_d,
                    Some(&Caller::new(&bare_d)),
                    &bare_d,
                    Some(stop_reason),
                );
                for ex in &extra_d {
                    let _ = crate::actors::mark_actor_retired_as(
                        ex,
                        Some(&Caller::new(&bare_d)),
                        &bare_d,
                        Some(stop_reason),
                    );
                }
            }
            if !delete_failed {
                let mut ev_payload = json!({
                    "principal": bare_d,
                    "reason": stop_reason,
                    "pruned_state_nodes": pruned.len(),
                    "cleaned_workspace": cleaned_for_ev,
                });
                if let Some(ref dirty_ws) = skipped_dirty_for_ev {
                    ev_payload["skipped_dirty_workspace"] = json!(dirty_ws);
                }
                if let Some(ref in_use_ws) = skipped_in_use_for_ev {
                    ev_payload["skipped_in_use_workspace"] = json!(in_use_ws);
                }
                let _ =
                    st_d.emit_event(&self_caller, EVENT_AGENT_RETIRED, &cid_d, Some(ev_payload));
            }
            (pruned, delete_failed)
        })
        .await
        .unwrap_or_else(|_| (Vec::new(), true));

        if let Some(ws_id) = cleaned_ws {
            out.cleaned_workspaces.push(ws_id);
        }
        out.pruned_state_nodes.extend(pruned);
        if !delete_failed {
            out.retired.push(bare);
        }
    }

    async fn page_out_worker(
        &self,
        principal: &str,
        opts: &WatchdogApplyOpts,
        now_ms: i64,
        out: &mut WatchdogActionReport,
    ) {
        let bare = strip_agent_prefix(principal).to_string();
        let sh = &self.cfg.spawn;
        let self_p = sh.config().self_principal;
        if bare.is_empty() || bare == strip_agent_prefix(&self_p) || opts.page_out_idle_secs == 0 {
            return;
        }
        let _guard = self.paging_lock.lock().await;
        if !sh.is_running(&bare) {
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::PageOut, WatchdogSkipReason::NotRunning));
            return;
        }
        let st = self.cfg.store.clone();
        let bare_q = bare.clone();
        let Some(actor) = tokio::task::spawn_blocking(move || actor_get(&st, &bare_q))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
        else {
            return;
        };
        let canonical = canonical_actor_id(&bare).unwrap_or_else(|_| format!("agent:{bare}"));
        if actor.offline || is_paged_out_actor(&actor) || is_page_out_exempt(&actor) {
            return;
        }
        if actor.is_turn_active()
            || actor.working_on.is_some()
            || self.local_turn_active(&canonical) == Some(true)
            || self.is_recently_active(
                &canonical,
                &actor,
                opts.wake_snapshot.as_ref(),
                now_ms,
                opts.page_out_idle_secs,
            )
        {
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::PageOut, WatchdogSkipReason::Busy));
            return;
        }
        let saved = sh.saved_spec(&bare);
        if let Some(reason) = self
            .check_runtime_guards(
                &bare,
                &actor,
                &[],
                saved.as_ref(),
                now_ms,
                RuntimeGuardOpts { check_os_children: true, check_workspace_dirty: true },
            )
            .await
        {
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::PageOut, reason));
            return;
        }

        // Stamp `meta.paged_out` BEFORE `tool_stop` so there is no window where `after_exit` has
        // already applied `TAG_OFFLINE` without `meta.paged_out == true` (which would cause a
        // concurrent `WakeRouter` / `ReviewGate` hook to drop a wake). Revert if `tool_stop` fails.
        let st_pre = self.cfg.store.clone();
        let bare_pre = bare.clone();
        let pre_res = tokio::task::spawn_blocking(move || {
            actor_patch_meta(
                &st_pre,
                &Caller::new(&bare_pre),
                &bare_pre,
                [
                    (META_PAGED_OUT.into(), Some(json!(true))),
                    (META_PAGED_OUT_AT_MS.into(), Some(json!(now_ms))),
                    (META_PAGED_OUT_REASON.into(), Some(json!(REASON_IDLE_PAGE_OUT))),
                ],
                None,
            )
            .map(|_| ())
        })
        .await;
        match pre_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                eprintln!("[watchdog] failed to mark '{bare}' paged out before stop: {err}");
                out.skipped.push(WatchdogSkip::new(
                    &bare,
                    WatchdogActionKind::PageOut,
                    WatchdogSkipReason::StopFailed,
                ));
                return;
            }
            Err(err) => {
                eprintln!("[watchdog] failed joining paged-out mark for '{bare}': {err}");
                out.skipped.push(WatchdogSkip::new(
                    &bare,
                    WatchdogActionKind::PageOut,
                    WatchdogSkipReason::StopFailed,
                ));
                return;
            }
        }

        // `tool_stop(delete: false)` preserves `saved_spec` and drains gracefully without
        // emitting a durable Store `shutdown` event (see `request_graceful_stop`):
        // cooperative cancel / stdin EOF -> SIGTERM + stop_grace -> SIGKILL.
        if let Err(err) = sh
            .tool_stop(AgentStopArgs {
                principal: bare.clone(),
                delete: Some(false),
                reason: Some(REASON_IDLE_PAGE_OUT.into()),
            })
            .await
        {
            eprintln!("[watchdog] failed to page out '{bare}': {err}");
            let st_rev = self.cfg.store.clone();
            let bare_rev = bare.clone();
            let _ = tokio::task::spawn_blocking(move || clear_paged_out_meta(&st_rev, &bare_rev))
                .await;
            out.skipped.push(WatchdogSkip::new(&bare, WatchdogActionKind::PageOut, WatchdogSkipReason::StopFailed));
            return;
        }

        let st_p = self.cfg.store.clone();
        let bare_p = bare.clone();
        let cid_p = canonical.clone();
        let self_caller = Caller::new(&self_p);
        let emit_res = tokio::task::spawn_blocking(move || {
            st_p.emit_event(
                &self_caller,
                EVENT_AGENT_PAGED_OUT,
                &cid_p,
                Some(json!({
                    "principal": bare_p,
                    "reason": REASON_IDLE_PAGE_OUT,
                    "paged_out_at_ms": now_ms,
                })),
            )
            .map(|_| ())
        })
        .await;
        if let Ok(Err(err)) = emit_res {
            eprintln!("[watchdog] failed to emit {EVENT_AGENT_PAGED_OUT} for '{bare}': {err}");
        }
        out.paged_out.push(bare);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CapacityWatchdogConfig {
    pub enabled: bool,
    pub sweep_interval_secs: u64,
    pub agent_stale_secs: u64,
    pub stall_checkpoint_secs: u64,
    pub stall_escalate_secs: u64,
    pub nudge_cooldown_secs: u64,
    pub ephemeral_idle_grace_secs: u64,
    /// Continuous idle minutes before an eligible agent is gracefully paged out (`0` disables).
    pub page_out_idle_mins: u64,
    pub escalation_target: String,
    pub delete_retired_ephemeral: bool,
}

impl Default for CapacityWatchdogConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            sweep_interval_secs: 30,
            agent_stale_secs: 90,
            stall_checkpoint_secs: 300,
            stall_escalate_secs: 600,
            nudge_cooldown_secs: 180,
            ephemeral_idle_grace_secs: 120,
            page_out_idle_mins: DEFAULT_PAGE_OUT_IDLE_MINS,
            escalation_target: DEFAULT_ESCALATION_TARGET.into(),
            delete_retired_ephemeral: true,
        }
    }
}

impl CapacityWatchdogConfig {
    /// Validates `[swarm.watchdog]` invariants strictly at config load time.
    pub fn validate(&self) -> Result<(), String> {
        if self.sweep_interval_secs == 0 {
            return Err("swarm.watchdog.sweep_interval_secs must be >= 1".into());
        }
        if self.agent_stale_secs == 0 {
            return Err("swarm.watchdog.agent_stale_secs must be >= 1".into());
        }
        if self.stall_checkpoint_secs == 0 {
            return Err("swarm.watchdog.stall_checkpoint_secs must be >= 1".into());
        }
        if self.stall_escalate_secs < self.stall_checkpoint_secs {
            return Err(
                "swarm.watchdog.stall_escalate_secs must be >= stall_checkpoint_secs".into(),
            );
        }
        if self.nudge_cooldown_secs == 0 {
            return Err("swarm.watchdog.nudge_cooldown_secs must be >= 1".into());
        }
        if self.escalation_target.trim().is_empty() {
            return Err("swarm.watchdog.escalation_target must not be empty".into());
        }
        Ok(())
    }

    /// Loads and strictly validates `[swarm.watchdog]` from `config_path` (if present).
    pub fn from_config_path(config_path: Option<&Path>) -> Result<Self, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok(Self::default());
        };
        let root: Value = try_load_config(cp)?;
        let Some(wd) = root.get("swarm").and_then(|s| s.get("watchdog")) else {
            return Ok(Self::default());
        };
        let parsed: Self = serde_json::from_value(wd.clone())
            .map_err(|e| format!("invalid [swarm.watchdog] in {}: {e}", cp.display()))?;
        parsed
            .validate()
            .map_err(|e| format!("invalid [swarm.watchdog] in {}: {e}", cp.display()))?;
        Ok(parsed)
    }

    /// Returns `Some(enabled)` when `[swarm.watchdog].enabled` is explicitly configured in
    /// `config_path`, or `None` when omitted (allowing `task_dispatch` wiring to auto-enable).
    pub fn explicit_enabled_from_config_path(
        config_path: Option<&Path>,
    ) -> Result<Option<bool>, String> {
        let Some(cp) = config_path.filter(|p| p.exists()) else {
            return Ok(None);
        };
        let root: Value = try_load_config(cp)?;
        let Some(en) = root.get("swarm").and_then(|s| s.get("watchdog")).and_then(|w| w.get("enabled"))
        else {
            return Ok(None);
        };
        en.as_bool()
            .map(Some)
            .ok_or_else(|| format!("invalid [swarm.watchdog].enabled in {}: expected boolean", cp.display()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NudgeKind {
    Checkpoint,
    Escalate,
}

impl NudgeKind {
    pub fn event_kind(self) -> &'static str {
        match self {
            Self::Checkpoint => "nudge.checkpoint",
            Self::Escalate => "nudge.escalate",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NudgeAction {
    pub node_id: String,
    pub owner: String,
    pub kind: NudgeKind,
    pub age_secs: u64,
    pub target: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapacityEntry {
    pub principal: String,
    pub online: bool,
    pub stale: bool,
    pub active_turn: bool,
    pub idle: bool,
    pub ephemeral: bool,
    pub last_seen_age_secs: u64,
    pub working_on: Option<String>,
    pub lease_age_secs: Option<u64>,
    pub open_node_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogActionKind {
    Retire,
    PageOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogSkipReason {
    TaskNotDone,
    LiveChild,
    ActivePathLock,
    DirtyWorkspace,
    WorkspaceGcFailed,
    StopFailed,
    Busy,
    NotOwned,
    NotRunning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogSkip {
    pub principal: String,
    pub action: WatchdogActionKind,
    pub reason: WatchdogSkipReason,
}

impl WatchdogSkip {
    fn new(principal: &str, action: WatchdogActionKind, reason: WatchdogSkipReason) -> Self {
        Self { principal: principal.to_string(), action, reason }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapacitySweepReport {
    pub swept_at_ms: i64,
    pub agents: Vec<AgentCapacityEntry>,
    pub nudges: Vec<NudgeAction>,
    pub retired_workers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_card_retired: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paged_out_workers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_workers: Vec<WatchdogSkip>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogActionReport {
    pub sweep: CapacitySweepReport,
    pub retired: Vec<String>,
    pub pruned_state_nodes: Vec<String>,
    pub cleaned_workspaces: Vec<String>,
    pub paged_out: Vec<String>,
    pub skipped: Vec<WatchdogSkip>,
}

fn collect_agent_tags(row: &Actor) -> Vec<String> {
    let mut tags = row.tags.clone();
    tags.extend(row.handles_list());
    for val in [row.meta.get("tags"), row.spec.get("tags")] {
        if let Some(arr) = val.and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str().and_then(|v| impromptu_store::opt_trimmed_str(Some(v))) {
                    tags.push(s.to_string());
                }
            }
        }
    }
    tags
}

/// Returns `true` when `row` is an ephemeral worker (`ephemeral`, `ephemeral_for:*`, or legacy
/// `w-<task_id>-a<N>` principal) and NOT protected as a standing/service/role/user-created agent.
pub fn is_ephemeral_agent(row: &Actor) -> bool {
    crate::actors::is_ephemeral_actor(row)
}

/// Extracts deduplicated task IDs from `ephemeral_for:<task>` tags/handles on `row`
/// (falling back to `meta.ephemeral_for` / `meta.task_id` for legacy task-bound ephemeral nodes).
pub fn ephemeral_for_tasks(row: &Actor) -> Vec<String> {
    let mut out = BTreeSet::new();
    for tag in collect_agent_tags(row) {
        let trimmed = tag.trim();
        let prefix_len = TAG_PREFIX_EPHEMERAL_FOR.len();
        if let (Some(head), Some(tail)) = (trimmed.get(..prefix_len), trimmed.get(prefix_len..)) {
            if head.eq_ignore_ascii_case(TAG_PREFIX_EPHEMERAL_FOR) {
                if let Some(tid) = opt_trimmed_str(Some(tail)) {
                    out.insert(tid.to_string());
                }
            }
        }
    }
    if out.is_empty() {
        for key in ["ephemeral_for", "task_id"] {
            if let Some(tid) = opt_trimmed_str(row.meta.get(key).and_then(Value::as_str)) {
                out.insert(tid.to_string());
            }
        }
    }
    out.into_iter().collect()
}

/// Returns `true` when `row` is intentionally paged out (`meta.paged_out`, `status=paged_out`, or
/// `paged_out` tag).
pub fn is_paged_out_actor(row: &Actor) -> bool {
    crate::actors::is_paged_out_actor(row)
}

/// Returns `true` when `row` carries any explicit retirement marker (`meta.retired`,
/// `meta.lifecycle=retired`, `meta.status=retired`, or `retired` tag), intentionally ignoring
/// `is_protected_standing_actor` so retired standing actors are never woken or respawned.
fn has_retired_marker(row: &Actor) -> bool {
    row.meta.get(META_RETIRED).and_then(Value::as_bool) == Some(true)
        || row
            .meta
            .get(META_LIFECYCLE)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
        || row
            .meta
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
        || collect_agent_tags(row)
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case(TAG_RETIRED))
}

fn is_manually_stopped_actor(row: &Actor) -> bool {
    row.meta.get(META_MANUALLY_STOPPED).and_then(Value::as_bool) == Some(true)
}

fn is_spawnable_target_uri(raw: &str) -> bool {
    match parse_target_uri(raw) {
        Ok(
            ParsedTargetUri::Inproc { .. }
            | ParsedTargetUri::Proc { .. }
            | ParsedTargetUri::Stdio { .. },
        ) => true,
        Ok(ParsedTargetUri::Other { scheme, .. }) => !matches!(
            scheme.as_str(),
            "http" | "https" | "ws" | "wss" | "ui" | "human" | "store"
        ),
        Ok(ParsedTargetUri::Agent { .. } | ParsedTargetUri::Unix { .. }) | Err(_) => false,
    }
}

/// Returns `true` when `row.spec` carries enough valid, spawnable metadata for `ActorBridge` to
/// respawn the agent on demand (rejecting empty specs, `{"args": []}`, invalid URIs, logical
/// `agent://` handles, and zero-supervision external endpoints).
fn has_respawn_spec(row: &Actor) -> bool {
    let Some(spec) = row.spec.as_object() else {
        return false;
    };
    if let Some(ep) = row.endpoints.iter().find_map(|e| opt_trimmed_str(Some(e))) {
        if !is_spawnable_target_uri(ep) {
            return false;
        }
    }
    if let Some(target_val) = spec.get("target").filter(|v| !v.is_null()) {
        return target_val.as_str().is_some_and(is_spawnable_target_uri);
    }
    let has_non_empty_str = |key: &str| {
        spec.get(key).and_then(Value::as_str).and_then(|s| opt_trimmed_str(Some(s))).is_some()
    };
    let has_non_empty_str_list = |key: &str| {
        spec.get(key).and_then(Value::as_array).is_some_and(|arr| {
            arr.iter()
                .any(|v| v.as_str().and_then(|s| opt_trimmed_str(Some(s))).is_some())
        })
    };
    has_non_empty_str("role")
        || has_non_empty_str("model")
        || has_non_empty_str("command")
        || has_non_empty_str_list("cmd")
        || has_non_empty_str_list("args")
        || spec.get("inproc").is_some_and(Value::is_object)
}

/// Returns `true` when `row` is an intentionally paged-out agent eligible for automatic
/// demand page-in (agent-only, not retired, not manually stopped, valid respawn `spec`).
pub fn is_paged_out_wakeable_actor(row: &Actor) -> bool {
    row.is_agent()
        && !row.is_human()
        && is_paged_out_actor(row)
        && !has_retired_marker(row)
        && !is_manually_stopped_actor(row)
        && has_respawn_spec(row)
}

/// Returns `true` when a Store actor [`Node`] is eligible to receive wakes and reviewer
/// assignments: either online (not tagged `offline`, not retired, and not manually stopped) or an
/// idle-paged-out agent satisfying [`is_paged_out_wakeable_actor`].
pub fn is_actor_node_wakeable(node: &Node) -> bool {
    if node.deleted || !has_tag(&node.tags, TAG_ACTOR) {
        return false;
    }
    let actor = Actor::from_node(node, None);
    if !has_tag(&node.tags, TAG_OFFLINE) {
        return !has_retired_marker(&actor) && !is_manually_stopped_actor(&actor);
    }
    is_paged_out_wakeable_actor(&actor)
}

fn actor_last_turn_ms(row: &Actor) -> Option<i64> {
    row.meta.get(META_LAST_TURN_MS).and_then(Value::as_i64).filter(|&v| v > 0)
}

fn is_page_out_exempt(row: &Actor) -> bool {
    collect_agent_tags(row).iter().any(|t| {
        matches!(
            t.trim().to_ascii_lowercase().as_str(),
            "service" | "role:service" | "no-page-out" | "no_page_out"
        )
    })
}

fn is_meta_workspace_dirty(row: &Actor) -> bool {
    row.meta.get("workspace_dirty").and_then(Value::as_bool) == Some(true)
        || row.spec.get("workspace_dirty").and_then(Value::as_bool) == Some(true)
}

pub(crate) fn is_owned_by_supervisor(row: &Actor, spawn: &SpawnHandle, self_principal: &str) -> bool {
    let bare = row.short_id();
    let self_bare = strip_agent_prefix(self_principal);
    if bare.is_empty() || bare == self_bare {
        return false;
    }
    spawn.is_running(bare)
        || spawn.saved_spec(bare).is_some()
        || row.parent_actor_id().is_some_and(|par| strip_agent_prefix(&par) == self_bare)
}

pub(super) fn clear_paged_out_meta_map(obj: &mut serde_json::Map<String, Value>) -> bool {
    let mut changed = false;
    for key in [META_PAGED_OUT, META_PAGED_OUT_AT_MS, META_PAGED_OUT_REASON] {
        changed |= obj.remove(key).is_some();
    }
    if obj
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(TAG_PAGED_OUT))
    {
        obj.remove("status");
        changed = true;
    }
    changed
}

/// Removes `tags` from actor node `cid` with `actor` matched to `caller.principal` so default
/// `ProtectedWrites` accepts the commit (and remote RPC stores, which forbid `store`, succeed for
/// agent-sourced tags). On `PermissionDenied`, falls back to [`Caller::store`] so trusted
/// in-process hosts also clear `store`-sourced lifecycle tags.
pub(crate) fn remove_actor_tags_host(
    store: &Store,
    caller: &Caller,
    cid: &str,
    tags: Vec<String>,
) -> Result<(), String> {
    if tags.is_empty() {
        return Ok(());
    }
    let res = store.commit_as(
        caller,
        &[],
        &[CommitOp::RemoveTags {
            id: cid.to_string(),
            tags: tags.clone(),
            actor: caller.principal.clone(),
        }],
    );
    match res {
        Ok(_) => Ok(()),
        Err(CommitError::PermissionDenied(_)) => store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::RemoveTags {
                    id: cid.to_string(),
                    tags,
                    actor: STORE_PRINCIPAL.to_string(),
                }],
            )
            .map(|_| ())
            .map_err(|e| e.to_string()),
        Err(err) => Err(err.to_string()),
    }
}

pub(crate) fn clear_paged_out_meta(store: &Store, bare: &str) -> Result<(), String> {
    let existing = actor_get(store, bare)?;
    let mut patch: Vec<(String, Option<Value>)> = vec![
        (META_PAGED_OUT.into(), None),
        (META_PAGED_OUT_AT_MS.into(), None),
        (META_PAGED_OUT_REASON.into(), None),
    ];
    if existing.as_ref().is_some_and(|a| {
        a.meta
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(TAG_PAGED_OUT))
    }) {
        patch.push(("status".into(), None));
    }
    let caller = Caller::new(bare);
    let _ = actor_patch_meta(store, &caller, bare, patch, None)?;
    if let Some(actor) = existing {
        let stale_tags: Vec<String> = actor
            .tags
            .into_iter()
            .filter(|t| t.trim().eq_ignore_ascii_case(TAG_PAGED_OUT))
            .collect();
        if !stale_tags.is_empty() {
            let cid = canonical_actor_id(bare)?;
            remove_actor_tags_host(store, &caller, &cid, stale_tags)?;
        }
    }
    Ok(())
}

struct WorkspaceRef {
    id: Option<String>,
    path: Option<PathBuf>,
    is_dev: bool,
}

/// Returns `true` if `ws_id` is still referenced by a non-terminal bound task (awaiting/running a
/// retry that reuses the workspace) or by another non-retired actor that is online, paged out, or
/// still running under `sh`.
fn workspace_still_referenced(
    store: &Store,
    sh: &SpawnHandle,
    retiring_bare: &str,
    bound_tasks: &[String],
    ws_id: &str,
) -> Result<bool, String> {
    for tid in bound_tasks {
        if let Some(node) = store.node_get(tid)? {
            if !node.deleted
                && !is_terminal_node(&node)
                && opt_trimmed_str(node.body.get("workspace_id").and_then(Value::as_str))
                    == Some(ws_id)
            {
                return Ok(true);
            }
        }
    }
    for other in agent_list(store, None, None)? {
        let other_bare = strip_agent_prefix(&other.id);
        if other_bare == retiring_bare || crate::actors::is_retired_actor(&other) {
            continue;
        }
        if other.offline && !is_paged_out_actor(&other) && !sh.is_running(other_bare) {
            continue;
        }
        let saved = sh.saved_spec(other_bare);
        if extract_workspace_ref(&other, saved.as_ref(), true).id.as_deref() == Some(ws_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn extract_workspace_ref(
    actor: &Actor,
    saved: Option<&ChildSpec>,
    is_closed_card: bool,
) -> WorkspaceRef {
    let str_field = |vals: &[Option<&Value>]| -> Option<String> {
        vals.iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .find_map(|s| opt_trimmed_str(Some(s)))
            .map(str::to_string)
    };
    let id = str_field(&[
        actor.meta.get("workspace_id"),
        actor.spec.get("workspace_id"),
        actor.spec.get("meta").and_then(|m| m.get("workspace_id")),
        saved.and_then(|s| s.meta.get("workspace_id")),
    ]);
    let path = str_field(&[
        actor.meta.get("workspace_path"),
        actor.spec.get("cwd"),
        actor.meta.get("cwd"),
    ])
    .map(PathBuf::from)
    .or_else(|| saved.and_then(|s| s.cwd.clone()));
    let tier = str_field(&[
        actor.meta.get("sandbox_tier"),
        actor.spec.get("sandbox_tier"),
        actor.spec.get("meta").and_then(|m| m.get("sandbox_tier")),
        saved.and_then(|s| s.meta.get("sandbox_tier")),
    ])
    .map(|s| s.to_ascii_lowercase());
    let has_dev_tag = collect_agent_tags(actor)
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(TAG_SANDBOX_DEV));
    let is_dev = match tier.as_deref() {
        Some("dev") => true,
        Some(_) => false,
        None => has_dev_tag || is_closed_card,
    };
    WorkspaceRef { id, path, is_dev }
}

pub(crate) fn is_workspace_not_found_err(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("not found") || low.contains("unknown workspace")
}

pub(crate) fn is_workspace_dirty_err(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("dirty") || low.contains("unmerged") || low.contains("uncommitted")
}

async fn is_git_worktree_dirty(path: &Path) -> bool {
    let fut = tokio::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(GIT_STATUS_TIMEOUT, fut).await {
        Ok(Ok(out)) => !out.status.success() || !String::from_utf8_lossy(&out.stdout).trim().is_empty(),
        _ => true,
    }
}

/// Deletes all active `state:agent:<principal>:*` nodes owned by `principal` and returns their IDs.
pub fn prune_agent_state_nodes(store: &Store, principal: &str) -> Result<Vec<String>, String> {
    let bare = strip_agent_prefix(principal);
    let canonical = canonical_actor_id(bare)?;
    let mut ids = BTreeSet::new();
    for query in [
        NodeQuery { tags: vec![TAG_STATE.into()], ..Default::default() },
        NodeQuery { owner: Some(canonical.clone()), ..Default::default() },
    ] {
        for n in store.node_query(query)? {
            if n.deleted {
                continue;
            }
            if parse_actor_state_node_id(&n.id)
                .is_some_and(|(actor, key)| actor == canonical && !key.is_empty())
            {
                ids.insert(n.id);
            }
        }
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let caller = Caller::new(bare);
    let ops: Vec<CommitOp> = ids
        .iter()
        .map(|id| CommitOp::DeleteNode { id: id.clone(), actor: caller.principal.clone() })
        .collect();
    store.commit_as(&caller, &[], &ops).map_err(|e| e.to_string())?;
    Ok(ids.into_iter().collect())
}

#[derive(Default)]
pub(crate) struct ActiveLocks {
    principals: HashSet<String>,
    /// Task IDs covered by an active lock whose holder principal is unknown/unattributed.
    /// Locks with an explicit `holder` only block that holder so a live retry attempt (`-a2`)
    /// holding the task lock never prevents reaping a superseded offline attempt (`-a1`).
    unattributed_tasks: HashSet<String>,
}

impl ActiveLocks {
    pub(crate) fn blocks(&self, bare_principal: &str, bound_tasks: &[String]) -> bool {
        self.principals.contains(bare_principal)
            || bound_tasks.iter().any(|tid| self.unattributed_tasks.contains(tid))
    }
}

pub(crate) fn collect_active_locks(
    store: &Store,
    nodes: &[Node],
    now_ms: i64,
) -> Result<ActiveLocks, String> {
    let mut out = ActiveLocks::default();
    let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX)?;
    if let Some(n) = store.node_get(&locks_sid)? {
        if !n.deleted && !n.body.is_null() {
            let idx: LockIndex = serde_json::from_value(n.body)
                .map_err(|e| format!("corrupt {STATE_LOCKS_INDEX}: {e}"))?;
            for lease in idx.leases {
                if lease.expires_at_ms > 0 && lease.expires_at_ms <= now_ms {
                    continue;
                }
                let holder = strip_agent_prefix(&lease.holder);
                if !holder.is_empty() {
                    out.principals.insert(holder.to_string());
                } else if let Some(tid) = opt_trimmed_str(lease.task_id.as_deref()) {
                    out.unattributed_tasks.insert(tid.to_string());
                }
            }
        }
    }
    let mut live_lock_has_holder: HashMap<&str, bool> = HashMap::new();
    for n in nodes {
        if n.deleted || !n.has_tag(TAG_LOCK) {
            continue;
        }
        let expired = n
            .body
            .get("expires_at_ms")
            .and_then(Value::as_i64)
            .is_some_and(|exp| exp > 0 && exp <= now_ms);
        if expired {
            continue;
        }
        let mut has_holder = false;
        for key in ["holder", "worker", "worker_id"] {
            if let Some(raw) = n.body.get(key).and_then(Value::as_str) {
                let bare = strip_agent_prefix(raw);
                if !bare.is_empty() {
                    out.principals.insert(bare.to_string());
                    has_holder = true;
                }
            }
        }
        live_lock_has_holder.insert(n.id.as_str(), has_holder);
        if !has_holder {
            if let Some(tid) = opt_trimmed_str(n.body.get("task_id").and_then(Value::as_str)) {
                out.unattributed_tasks.insert(tid.to_string());
            }
        }
    }
    if !live_lock_has_holder.is_empty() {
        for edge in store.edge_list_kind(None, None, Some(EDGE_KIND_CLAIMS))? {
            let dst = edge.dst.strip_prefix("node:").unwrap_or(&edge.dst);
            let Some(&has_holder) = live_lock_has_holder.get(dst) else {
                continue;
            };
            let src = edge.src.trim();
            if let Some(tid) = src.strip_prefix("node:") {
                if !has_holder && !tid.is_empty() {
                    out.unattributed_tasks.insert(tid.to_string());
                }
            } else if src.starts_with("agent:") || !src.starts_with("human:") {
                let bare = strip_agent_prefix(src);
                if !bare.is_empty() {
                    out.principals.insert(bare.to_string());
                }
                if !has_holder && !src.starts_with("agent:") && !src.is_empty() {
                    out.unattributed_tasks.insert(src.to_string());
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn live_store_parents(agents: &[Actor]) -> HashSet<String> {
    let mut parents = HashSet::new();
    for a in agents {
        if a.offline {
            continue;
        }
        if let Some(par) = a.parent_actor_id() {
            let bare = strip_agent_prefix(&par);
            if !bare.is_empty() {
                parents.insert(bare.to_string());
            }
        }
    }
    parents
}

pub use crate::process::has_live_child_processes;

fn node_status_str(node: &Node) -> Option<&str> {
    node.body
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn is_bound_task_retirable(
    task_node: Option<&Node>,
    worker_bare: &str,
    worker_offline: bool,
    worker_paged_out: bool,
) -> bool {
    let Some(node) = task_node.filter(|n| !n.deleted) else {
        return worker_offline && !worker_paged_out;
    };
    let statuses = statuses_of(&node.tags, &node.body);
    if statuses.len() == 1
        && statuses.iter().all(|s| {
            matches!(
                s.as_str(),
                "done" | "shipped" | "closed" | "archived" | "cancelled" | "canceled"
            )
        })
    {
        return true;
    }
    if !worker_offline || worker_paged_out {
        return false;
    }
    let dispatched = node
        .body
        .get("dispatched_worker")
        .and_then(Value::as_str)
        .map(strip_agent_prefix)
        .filter(|dw| !dw.is_empty());
    let dispatched_other = dispatched.is_some_and(|dw| dw != worker_bare);
    if !dispatched_other && is_task_user_stopped(node) {
        return false;
    }
    let is_todo = statuses.len() == 1 && statuses.contains("todo");
    let is_blocked = statuses.len() == 1 && statuses.contains("blocked");
    dispatched_other || is_todo || is_blocked
}

pub(crate) fn is_infra_node(node: &Node) -> bool {
    node.has_tag(TAG_ACTOR)
        || node.has_tag(TAG_STATE)
        || node.has_tag(TAG_LOCK)
        || node.has_tag("post")
        || node.has_tag("message")
        || node.id.starts_with("state:")
}

pub(crate) fn is_terminal_node(node: &Node) -> bool {
    status_of(&node.tags, &node.body).is_some_and(|s| {
        matches!(
            s.as_str(),
            "done" | "shipped" | "closed" | "archived" | "cancelled" | "canceled"
        )
    })
}

/// Resolves the active worker agent assigned to `node` (`assigned_to` -> `body.dispatched_worker`
/// -> `working_on`), ignoring creator `node.owner`/`body.owner`, `human:*`, and retired/offline actors.
fn resolve_active_stall_assignee(
    store: &Store,
    node: &Node,
    inactive: &HashSet<String>,
) -> Result<Option<String>, String> {
    let active = |raw: &str| match Handle::parse(&canonical_actor_id(raw.trim().trim_start_matches('@').trim()).ok()?).ok()? {
        Handle::Agent(bare) if !bare.is_empty() && !inactive.contains(&bare) => Some(bare),
        _ => None,
    };
    let edge_hit = |kind: &str| -> Result<Option<String>, String> {
        Ok(read_task_actor_edges(store, &node.id, kind).map_err(|e| e.to_string())?.actors.iter().find_map(|a| active(a)))
    };
    if let Some(b) = edge_hit(EDGE_KIND_ASSIGNED_TO)? {
        return Ok(Some(b));
    }
    if let Some(b) = node.body.get("dispatched_worker").and_then(Value::as_str).and_then(active) {
        return Ok(Some(b));
    }
    edge_hit(EDGE_KIND_WORKING_ON)
}

fn collect_inactive_agents(agents: &[Actor]) -> HashSet<String> {
    agents
        .iter()
        .filter(|r| crate::actors::is_retired_actor(r) || (r.offline && !is_paged_out_actor(r)))
        .map(|r| strip_agent_prefix(&r.id).to_string())
        .filter(|b| !b.is_empty())
        .collect()
}

fn is_parked_or_waiting_node(node: &Node) -> bool {
    node.body
        .get("parked_reason")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        || node
            .body
            .get("waiting_on")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || node_status_str(node).is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "blocked" | "waiting" | "parked"
            )
        })
}

fn elapsed_secs(from_ms: i64, now_ms: i64) -> u64 {
    if from_ms <= 0 || now_ms <= from_ms {
        0
    } else {
        (now_ms - from_ms) as u64 / 1000
    }
}

struct SweepContext<'a> {
    self_bare: &'a str,
    nodes_by_id: &'a HashMap<&'a str, &'a Node>,
    open_counts: &'a HashMap<String, usize>,
    open_task_ids: &'a HashMap<String, Vec<String>>,
    locks: &'a ActiveLocks,
    live_parents: &'a HashSet<String>,
    now_ms: i64,
}

#[derive(Default)]
struct AgentDecision {
    retired: bool,
    closed_card: bool,
    page_out: bool,
    skips: Vec<WatchdogSkip>,
}

/// Periodic opt-in watchdog over `Store` agent liveness (`AgentSnapshot`), `working_on` lease
/// age, cooldown-gated `checkpoint` -> `escalate` nudges, closed-card ephemeral retirement, and
/// safe idle page-out.
#[derive(Debug, Clone, Default)]
pub struct SwarmCapacityWatchdog {
    pub cfg: CapacityWatchdogConfig,
    last_nudges: HashMap<String, (NudgeKind, i64)>,
    hydrated_seq: u64,
    idle_since: HashMap<String, i64>,
    page_idle_since: HashMap<String, i64>,
}

impl SwarmCapacityWatchdog {
    pub fn new(cfg: CapacityWatchdogConfig) -> Self {
        Self {
            cfg,
            last_nudges: HashMap::new(),
            hydrated_seq: 0,
            idle_since: HashMap::new(),
            page_idle_since: HashMap::new(),
        }
    }

    /// Resets tracked idle-page-out timers for principals that were just paged out so a subsequent
    /// page-in starts a fresh idle window across multi-cycle page-out/page-in loops.
    fn record_paged_out(&mut self, principals: &[String]) {
        for p in principals {
            self.page_idle_since.remove(strip_agent_prefix(p));
        }
    }

    fn hydrate_recent_nudges(&mut self, store: &Store, now_ms: i64) {
        let cooldown_ms = (self.cfg.nudge_cooldown_secs.max(1) as i64).saturating_mul(1_000);
        let cutoff = now_ms.saturating_sub(cooldown_ms);
        self.last_nudges.retain(|_, (_, ts)| *ts >= cutoff);
        while let Ok(batch) = store.events_since(self.hydrated_seq, Some(200)) {
            let count = batch.len();
            for ev in batch {
                self.hydrated_seq = self.hydrated_seq.max(ev.seq);
                let ev_ts = ev
                    .payload
                    .get("swept_at_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(ev.created_at);
                if ev_ts < cutoff {
                    continue;
                }
                let kind = match ev.kind.as_str() {
                    "nudge.checkpoint" => NudgeKind::Checkpoint,
                    "nudge.escalate" => NudgeKind::Escalate,
                    _ => continue,
                };
                if let Some(nid) = ev.payload.get("node_id").and_then(Value::as_str) {
                    let prev_ts = self.last_nudges.get(nid).map_or(i64::MIN, |(_, t)| *t);
                    if ev_ts >= prev_ts {
                        self.last_nudges.insert(nid.to_string(), (kind, ev_ts));
                    }
                }
            }
            if count < 200 {
                break;
            }
        }
    }

    fn evaluate_agent_capacity(
        &mut self,
        row: &Actor,
        sctx: &SweepContext<'_>,
        active_idle_ephemeral: &mut HashSet<String>,
        active_idle_pageable: &mut HashSet<String>,
    ) -> (AgentCapacityEntry, AgentDecision) {
        let principal = row.short_id().to_string();
        let (online, stale, age_secs) =
            eval_actor_liveness(row, self.cfg.agent_stale_secs, sctx.now_ms);
        let active_turn = row.is_turn_active();
        let ephemeral = is_ephemeral_agent(row);
        let open_node_count = sctx.open_counts.get(&principal).copied().unwrap_or(0);
        let open_task_ids = sctx.open_task_ids.get(&principal);
        let lease_age_secs = row.working_on.as_deref().map(|nid| {
            let ref_ts = sctx.nodes_by_id.get(nid).map_or(row.updated_at, |n| n.updated_at);
            elapsed_secs(ref_ts, sctx.now_ms)
        });
        let idle = !row.offline && row.working_on.is_none() && !active_turn;
        let entry = AgentCapacityEntry {
            principal: principal.clone(),
            online,
            stale,
            active_turn,
            idle,
            ephemeral,
            last_seen_age_secs: age_secs,
            working_on: row.working_on.clone(),
            lease_age_secs,
            open_node_count,
        };
        let mut decision = AgentDecision::default();
        let store_skip = |bound: &[String], skip_dirty: bool| -> Option<WatchdogSkipReason> {
            if sctx.live_parents.contains(&principal) {
                Some(WatchdogSkipReason::LiveChild)
            } else if sctx.locks.blocks(&principal, bound) {
                Some(WatchdogSkipReason::ActivePathLock)
            } else if !skip_dirty && is_meta_workspace_dirty(row) {
                Some(WatchdogSkipReason::DirtyWorkspace)
            } else {
                None
            }
        };

        if ephemeral && (self.cfg.delete_retired_ephemeral || !crate::actors::is_retired_actor(row)) {
            let bound_tasks = ephemeral_for_tasks(row);
            let worker_paged_out = is_paged_out_actor(row);
            let already_offline = row.offline && !worker_paged_out;
            if !bound_tasks.is_empty() {
                let all_done = bound_tasks.iter().all(|tid| {
                    is_bound_task_retirable(
                        sctx.nodes_by_id.get(tid.as_str()).copied(),
                        &principal,
                        row.offline,
                        worker_paged_out,
                    )
                });
                let quiescent = row.offline || (row.working_on.is_none() && !active_turn);
                let has_other_open_task = open_task_ids.is_some_and(|ids| {
                    ids.iter().any(|id| !bound_tasks.iter().any(|tid| tid == id))
                });
                if all_done && quiescent && !has_other_open_task {
                    if let Some(reason) = store_skip(&bound_tasks, already_offline) {
                        decision.skips.push(WatchdogSkip::new(
                            &principal,
                            WatchdogActionKind::Retire,
                            reason,
                        ));
                    } else {
                        decision.retired = true;
                        decision.closed_card = true;
                    }
                } else if (!all_done || has_other_open_task) && quiescent {
                    decision.skips.push(WatchdogSkip::new(
                        &principal,
                        WatchdogActionKind::Retire,
                        WatchdogSkipReason::TaskNotDone,
                    ));
                }
            } else if already_offline && open_node_count == 0 {
                if let Some(reason) = store_skip(&[], true) {
                    decision.skips.push(WatchdogSkip::new(
                        &principal,
                        WatchdogActionKind::Retire,
                        reason,
                    ));
                } else {
                    decision.retired = true;
                }
            } else if idle && open_node_count == 0 {
                active_idle_ephemeral.insert(principal.clone());
                let since_entry = self.idle_since.entry(principal.clone()).or_insert(sctx.now_ms);
                if let Some(lt) = actor_last_turn_ms(row) {
                    *since_entry = (*since_entry).max(lt);
                }
                let since_ms = *since_entry;
                if elapsed_secs(since_ms, sctx.now_ms) >= self.cfg.ephemeral_idle_grace_secs {
                    if let Some(reason) = store_skip(&[], false) {
                        decision.skips.push(WatchdogSkip::new(
                            &principal,
                            WatchdogActionKind::Retire,
                            reason,
                        ));
                    } else {
                        decision.retired = true;
                    }
                }
            }
        }

        if !decision.retired
            && self.cfg.page_out_idle_mins > 0
            && idle
            && principal != sctx.self_bare
            && !is_paged_out_actor(row)
            && !is_page_out_exempt(row)
        {
            active_idle_pageable.insert(principal.clone());
            let since_entry = self.page_idle_since.entry(principal.clone()).or_insert(sctx.now_ms);
            if let Some(lt) = actor_last_turn_ms(row) {
                *since_entry = (*since_entry).max(lt);
            }
            let since_ms = *since_entry;
            let threshold_secs = self.cfg.page_out_idle_mins.saturating_mul(60);
            if elapsed_secs(since_ms, sctx.now_ms) >= threshold_secs {
                if let Some(reason) = store_skip(&[], false) {
                    decision.skips.push(WatchdogSkip::new(
                        &principal,
                        WatchdogActionKind::PageOut,
                        reason,
                    ));
                } else {
                    decision.page_out = true;
                }
            }
        }

        (entry, decision)
    }

    fn maybe_emit_stall_nudge(
        &mut self,
        store: &Store,
        caller: &Caller,
        node: &Node,
        inactive_agents: &HashSet<String>,
        now_ms: i64,
    ) -> Result<Option<NudgeAction>, String> {
        if node.deleted || is_infra_node(node) || is_parked_or_waiting_node(node) {
            return Ok(None);
        }
        if !node_status_str(node).is_some_and(|s| s.eq_ignore_ascii_case("in_progress")) {
            return Ok(None);
        }
        let checkpoint_secs = self.cfg.stall_checkpoint_secs.max(1);
        let escalate_secs = self.cfg.stall_escalate_secs.max(checkpoint_secs);
        let cooldown_ms = (self.cfg.nudge_cooldown_secs.max(1) as i64).saturating_mul(1_000);

        let age_secs = elapsed_secs(node.updated_at, now_ms);
        if age_secs < checkpoint_secs {
            return Ok(None);
        }
        if let Some((_, last_ts)) = self.last_nudges.get(&node.id) {
            if now_ms.saturating_sub(*last_ts) < cooldown_ms {
                return Ok(None);
            }
        }
        let Some(assignee) = resolve_active_stall_assignee(store, node, inactive_agents)? else {
            return Ok(None);
        };
        let desired_kind = if age_secs >= escalate_secs {
            NudgeKind::Escalate
        } else {
            NudgeKind::Checkpoint
        };
        let raw_target = match desired_kind {
            NudgeKind::Checkpoint => format!("agent:{assignee}"),
            NudgeKind::Escalate => self.cfg.escalation_target.clone(),
        };
        let target = crate::goal_pm::resolve_active_pm_for_node_sync(store, &node.id, true)
            .ok()
            .flatten()
            .map(|s| s.pm_id)
            .unwrap_or(raw_target);
        let title = node
            .body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(node.id.as_str());
        let message = match desired_kind {
            NudgeKind::Checkpoint => format!(
                "[checkpoint] Node '{}' ({title}) assigned to @{assignee} has been in_progress for {age_secs}s without updates; post progress or flag a blocker.",
                node.id
            ),
            NudgeKind::Escalate => format!(
                "[escalate] Node '{}' ({title}) assigned to @{assignee} stalled for {age_secs}s (>={escalate_secs}s); escalating to {target}.",
                node.id
            ),
        };
        store.emit_event(
            caller,
            desired_kind.event_kind(),
            &target,
            Some(json!({
                "node_id": node.id,
                "owner": assignee,
                "age_secs": age_secs,
                "swept_at_ms": now_ms,
                "kind": desired_kind,
                "text": message,
            })),
        )?;
        self.last_nudges.insert(node.id.clone(), (desired_kind, now_ms));
        Ok(Some(NudgeAction {
            node_id: node.id.clone(),
            owner: assignee,
            kind: desired_kind,
            age_secs,
            target,
            message,
        }))
    }

    pub fn sweep(
        &mut self,
        store: &Store,
        caller: &Caller,
        now_ms: i64,
    ) -> Result<CapacitySweepReport, String> {
        let agents = agent_list(store, None, None)?;
        let nodes = store.node_query(NodeQuery::default())?;
        self.hydrate_recent_nudges(store, now_ms);

        let mut nodes_by_id: HashMap<&str, &Node> = HashMap::new();
        let mut open_counts: HashMap<String, usize> = HashMap::new();
        let mut open_task_ids: HashMap<String, Vec<String>> = HashMap::new();
        for n in &nodes {
            if n.deleted {
                continue;
            }
            nodes_by_id.insert(n.id.as_str(), n);
            if !is_infra_node(n) && !is_terminal_node(n) {
                let owner = strip_agent_prefix(&n.owner).to_string();
                if !owner.is_empty() {
                    *open_counts.entry(owner.clone()).or_insert(0) += 1;
                    if n.has_tag(TAG_TASK) {
                        open_task_ids.entry(owner).or_default().push(n.id.clone());
                    }
                }
            }
        }
        let locks = collect_active_locks(store, &nodes, now_ms)?;
        let live_parents = live_store_parents(&agents);
        let sctx = SweepContext {
            self_bare: strip_agent_prefix(&caller.principal),
            nodes_by_id: &nodes_by_id,
            open_counts: &open_counts,
            open_task_ids: &open_task_ids,
            locks: &locks,
            live_parents: &live_parents,
            now_ms,
        };

        let mut report = CapacitySweepReport { swept_at_ms: now_ms, ..Default::default() };
        let mut active_idle_ephemeral = HashSet::new();
        let mut active_idle_pageable = HashSet::new();
        for row in &agents {
            let (entry, decision) = self.evaluate_agent_capacity(
                row,
                &sctx,
                &mut active_idle_ephemeral,
                &mut active_idle_pageable,
            );
            let principal = entry.principal.clone();
            report.agents.push(entry);
            if decision.retired {
                report.retired_workers.push(principal.clone());
                if decision.closed_card {
                    report.closed_card_retired.push(principal.clone());
                }
            }
            if decision.page_out {
                report.paged_out_workers.push(principal);
            }
            report.skipped_workers.extend(decision.skips);
        }
        self.idle_since.retain(|principal, _| active_idle_ephemeral.contains(principal));
        self.page_idle_since.retain(|principal, _| active_idle_pageable.contains(principal));

        let inactive_agents = collect_inactive_agents(&agents);
        for node in &nodes {
            if let Some(nudge) =
                self.maybe_emit_stall_nudge(store, caller, node, &inactive_agents, now_ms)?
            {
                report.nudges.push(nudge);
            }
        }
        Ok(report)
    }
}

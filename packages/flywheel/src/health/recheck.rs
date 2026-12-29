//! Debounced (`60s`), concurrency-bounded post-fix health suite recheck scheduler (`OD-8`) and
//! promotion path-relevance persistence.
//!
//! When a task spawned from an `Accepted` `health:<suite_id>` triage binding promotes, schedules
//! a targeted re-run of `suite_id` after [`POST_FIX_RECHECK_DEBOUNCE_MS`] (`60s`), coalescing
//! multiple promotions of the same suite within the debounce window and bounding concurrent
//! suite executions via a shared semaphore + per-suite single-flight lock.

use super::policy::{
    extract_task_paths, MAX_CONCURRENT_POST_FIX_RECHECKS, POST_FIX_RECHECK_DEBOUNCE_MS,
};
use super::{
    commit_snapshot_cas, load_snapshot_node, run_health_suites_with_trigger, suite_matches_paths,
    HealthRunReport, HealthRunReq, HealthRunTrigger,
};
use crate::config::FlywheelConfig;
use crate::triage::{load_all_bindings, load_binding_node, TriageState};
use impromptu_core::state::{Caller, StoreBackend, StoreBackendExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio_util::sync::CancellationToken;

/// Snapshot of a pending debounced post-fix recheck for observability and deterministic tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPostFixRecheck {
    pub suite_id: String,
    pub due_at_ms: i64,
    pub latest_rev: u64,
    pub task_ids: Vec<String>,
    pub coalesced_count: usize,
}

struct PendingEntry {
    generation: u64,
    due_at_ms: i64,
    latest_rev: u64,
    task_ids: BTreeSet<String>,
    coalesced_count: usize,
    timer_cancel: CancellationToken,
}

struct SchedulerInner {
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    config: Arc<RwLock<FlywheelConfig>>,
    debounce: Duration,
    semaphore: Arc<Semaphore>,
    pending: Mutex<BTreeMap<String, PendingEntry>>,
    suite_locks: Mutex<BTreeMap<String, Arc<AsyncMutex<()>>>>,
    stop: CancellationToken,
}

/// Debounced, concurrency-bounded targeted suite re-runner for post-fix health verification.
#[derive(Clone)]
pub struct PostFixRecheckScheduler {
    inner: Arc<SchedulerInner>,
}

impl PostFixRecheckScheduler {
    /// Creates a scheduler with the canonical `60s` debounce and bounded concurrency (`2`).
    pub fn new(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller: Caller,
        config: Arc<RwLock<FlywheelConfig>>,
    ) -> Self {
        Self::with_options(
            store,
            caller,
            config,
            Duration::from_millis(POST_FIX_RECHECK_DEBOUNCE_MS as u64),
            MAX_CONCURRENT_POST_FIX_RECHECKS,
        )
    }

    /// Creates a scheduler with custom debounce duration and concurrency cap (`>= 1`).
    pub fn with_options(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller: Caller,
        config: Arc<RwLock<FlywheelConfig>>,
        debounce: Duration,
        max_concurrent: usize,
    ) -> Self {
        Self {
            inner: Arc::new(SchedulerInner {
                store: store.into(),
                caller,
                config,
                debounce,
                semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
                pending: Mutex::new(BTreeMap::new()),
                suite_locks: Mutex::new(BTreeMap::new()),
                stop: CancellationToken::new(),
            }),
        }
    }

    /// Cancels all pending debounced recheck timers.
    pub fn cancel(&self) {
        self.inner.stop.cancel();
        let mut guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        for entry in guard.values() {
            entry.timer_cancel.cancel();
        }
        guard.clear();
    }

    /// Returns currently queued debounced suite rechecks ordered by `suite_id`.
    pub fn pending(&self) -> Vec<PendingPostFixRecheck> {
        let guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .map(|(sid, e)| PendingPostFixRecheck {
                suite_id: sid.clone(),
                due_at_ms: e.due_at_ms,
                latest_rev: e.latest_rev,
                task_ids: e.task_ids.iter().cloned().collect(),
                coalesced_count: e.coalesced_count,
            })
            .collect()
    }

    /// Persists matching-path `last_relevant_rev` metadata and schedules debounced targeted
    /// re-runs for any enabled health suites whose `Accepted` triage fix task was in `task_ids`.
    /// Returns the sorted list of scheduled `suite_id`s.
    pub fn notify_tasks_promoted(
        &self,
        task_ids: &[String],
        promoted_rev: u64,
        now_ms: i64,
    ) -> Vec<String> {
        if task_ids.is_empty() || self.inner.stop.is_cancelled() {
            return Vec::new();
        }
        let cfg = self
            .inner
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !cfg.enabled || !cfg.health.enabled || cfg.health.suites.is_empty() {
            return Vec::new();
        }

        record_promotion_health_relevance(
            self.inner.store.as_ref(),
            &self.inner.caller,
            &cfg,
            task_ids,
            promoted_rev,
            now_ms,
        );

        let suites_to_tasks = resolve_promoted_fix_health_suites(self.inner.store.as_ref(), &cfg, task_ids);
        let mut scheduled = Vec::with_capacity(suites_to_tasks.len());
        for (suite_id, matched_tasks) in suites_to_tasks {
            self.schedule_suite(suite_id.clone(), &matched_tasks, promoted_rev, now_ms);
            scheduled.push(suite_id);
        }
        scheduled
    }

    /// Enqueues or coalesces a debounced re-run for `suite_id`, resetting its `debounce` timer.
    pub fn schedule_suite(
        &self,
        suite_id: String,
        task_ids: &[String],
        promoted_rev: u64,
        now_ms: i64,
    ) {
        if self.inner.stop.is_cancelled() {
            return;
        }
        let debounce_ms = self.inner.debounce.as_millis().min(i64::MAX as u128) as i64;
        let due_at_ms = now_ms.saturating_add(debounce_ms);
        let timer_cancel = self.inner.stop.child_token();
        let generation = {
            let mut guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            match guard.get_mut(&suite_id) {
                Some(existing) => {
                    existing.timer_cancel.cancel();
                    existing.generation = existing.generation.wrapping_add(1);
                    existing.due_at_ms = due_at_ms;
                    existing.latest_rev = existing.latest_rev.max(promoted_rev);
                    for tid in task_ids {
                        if !tid.trim().is_empty() {
                            existing.task_ids.insert(tid.trim().to_string());
                        }
                    }
                    existing.coalesced_count = existing.coalesced_count.saturating_add(1);
                    existing.timer_cancel = timer_cancel.clone();
                    existing.generation
                }
                None => {
                    let mut set = BTreeSet::new();
                    for tid in task_ids {
                        if !tid.trim().is_empty() {
                            set.insert(tid.trim().to_string());
                        }
                    }
                    guard.insert(
                        suite_id.clone(),
                        PendingEntry {
                            generation: 1,
                            due_at_ms,
                            latest_rev: promoted_rev,
                            task_ids: set,
                            coalesced_count: 1,
                            timer_cancel: timer_cancel.clone(),
                        },
                    );
                    1
                }
            }
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let inner = Arc::clone(&self.inner);
            let delay = inner.debounce;
            let scheduled_at = tokio::time::Instant::now();
            handle.spawn(async move {
                tokio::select! {
                    biased;
                    _ = timer_cancel.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
                if !claim_pending_generation(&inner, &suite_id, generation) {
                    return;
                }
                let elapsed_ms = scheduled_at.elapsed().as_millis().min(i64::MAX as u128) as i64;
                let run_ts = now_ms.saturating_add(elapsed_ms).max(due_at_ms);
                let _ = execute_bounded_suite_recheck(&inner, &suite_id, run_ts).await;
            });
        }
    }

    /// Executes all pending suite rechecks whose `due_at_ms <= now_ms` with bounded concurrency,
    /// leaving still-debouncing (`due_at_ms > now_ms`) suites queued.
    pub async fn run_due(&self, now_ms: i64) -> Result<HealthRunReport, String> {
        let due_suites: Vec<String> = {
            let mut guard = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            let ready: Vec<String> = guard
                .iter()
                .filter(|(_, e)| e.due_at_ms <= now_ms)
                .map(|(sid, _)| sid.clone())
                .collect();
            for sid in &ready {
                if let Some(entry) = guard.remove(sid) {
                    entry.timer_cancel.cancel();
                }
            }
            ready
        };
        if due_suites.is_empty() {
            return Ok(HealthRunReport::default());
        }
        let mut set = tokio::task::JoinSet::new();
        for sid in due_suites {
            let inner = Arc::clone(&self.inner);
            set.spawn(async move { execute_bounded_suite_recheck(&inner, &sid, now_ms).await });
        }
        let mut merged = HealthRunReport::default();
        let mut first_err: Option<String> = None;
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(Ok(rep)) => {
                    merged.suites_run += rep.suites_run;
                    merged.triage_emitted += rep.triage_emitted;
                    merged.triage_resolved += rep.triage_resolved;
                    merged.failures += rep.failures;
                    merged.results.extend(rep.results);
                }
                Ok(Err(e)) if first_err.is_none() => first_err = Some(e),
                Ok(Err(_)) => {}
                Err(e) if first_err.is_none() => {
                    first_err = Some(format!("post-fix health recheck task failed: {e}"));
                }
                Err(_) => {}
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        merged.results.sort_by(|a, b| a.suite_id.cmp(&b.suite_id));
        Ok(merged)
    }
}

fn claim_pending_generation(inner: &SchedulerInner, suite_id: &str, generation: u64) -> bool {
    let mut guard = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .get(suite_id)
        .is_some_and(|e| e.generation == generation)
    {
        guard.remove(suite_id);
        true
    } else {
        false
    }
}

fn suite_lock_for(inner: &SchedulerInner, suite_id: &str) -> Arc<AsyncMutex<()>> {
    let mut guard = inner.suite_locks.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(suite_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
    )
}

async fn execute_bounded_suite_recheck(
    inner: &SchedulerInner,
    suite_id: &str,
    now_ms: i64,
) -> Result<HealthRunReport, String> {
    if inner.stop.is_cancelled() {
        return Ok(HealthRunReport::default());
    }
    let suite_lock = suite_lock_for(inner, suite_id);
    let _suite_guard = tokio::select! {
        biased;
        _ = inner.stop.cancelled() => return Ok(HealthRunReport::default()),
        g = suite_lock.lock() => g,
    };
    let _permit = tokio::select! {
        biased;
        _ = inner.stop.cancelled() => return Ok(HealthRunReport::default()),
        p = Arc::clone(&inner.semaphore).acquire_owned() => {
            p.map_err(|_| "post-fix health recheck semaphore closed".to_string())?
        }
    };
    if inner.stop.is_cancelled() {
        return Ok(HealthRunReport::default());
    }
    let cfg = inner
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if !cfg.enabled
        || !cfg.health.enabled
        || !cfg
            .health
            .suites
            .iter()
            .any(|s| s.enabled && s.id == suite_id)
    {
        return Ok(HealthRunReport::default());
    }
    let req = HealthRunReq {
        suite_id: Some(suite_id.to_string()),
        only_due: false,
        force: false,
        ..Default::default()
    };
    run_health_suites_with_trigger(
        Arc::clone(&inner.store),
        &inner.caller,
        &cfg,
        &req,
        now_ms,
        Some(HealthRunTrigger::PostFixRecheck),
    )
    .await
}

/// Maps enabled health `suite_id`s to promoted task IDs spawned from their `Accepted` triage
/// bindings. Unrelated tasks (and unaccepted bindings) are ignored.
pub fn resolve_promoted_fix_health_suites(
    store: &dyn StoreBackend,
    config: &FlywheelConfig,
    task_ids: &[String],
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if !config.enabled || !config.health.enabled || task_ids.is_empty() {
        return BTreeMap::new();
    }
    let enabled_suites: BTreeSet<&str> = config
        .health
        .suites
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.id.as_str())
        .collect();
    if enabled_suites.is_empty() {
        return BTreeMap::new();
    }

    let wanted: BTreeSet<&str> = task_ids
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if wanted.is_empty() {
        return BTreeMap::new();
    }

    // 1. Direct task -> `body.binding_id` -> `Accepted` `health:<suite_id>` binding.
    for &tid in &wanted {
        let Ok(Some(node)) = store.node_get(tid) else {
            continue;
        };
        if node.deleted {
            continue;
        }
        if let Some(bid) = node
            .body
            .get("binding_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(Some((_, binding))) = load_binding_node(store, bid) {
                if matches!(binding.triage_state, TriageState::Accepted { .. }) {
                    if let Some(sid) = binding.source_name.strip_prefix("health:") {
                        if enabled_suites.contains(sid) {
                            out.entry(sid.to_string())
                                .or_default()
                                .insert(tid.to_string());
                        }
                    }
                }
            }
        }
    }

    // 2. Reverse binding -> `execution_id` lookup for accepted health bindings whose task node
    //    omitted `body.binding_id`.
    if let Ok(bindings) = load_all_bindings(store) {
        for (_, binding) in bindings {
            if !matches!(binding.triage_state, TriageState::Accepted { .. }) {
                continue;
            }
            let Some(sid) = binding.source_name.strip_prefix("health:") else {
                continue;
            };
            if !enabled_suites.contains(sid) {
                continue;
            }
            if let Some(eid) = binding
                .execution_id
                .as_deref()
                .map(str::trim)
                .filter(|s| wanted.contains(s))
            {
                out.entry(sid.to_string())
                    .or_default()
                    .insert(eid.to_string());
            }
        }
    }

    out.into_iter()
        .map(|(sid, tids)| (sid, tids.into_iter().collect()))
        .collect()
}

/// Stamps `last_relevant_rev` and `last_relevant_at_ms` on existing `flywheel_health_snapshot`
/// nodes whose configured `trigger_paths` match any path changed by `task_ids` at `promoted_rev`.
pub fn record_promotion_health_relevance(
    store: &dyn StoreBackend,
    caller: &Caller,
    config: &FlywheelConfig,
    task_ids: &[String],
    promoted_rev: u64,
    now_ms: i64,
) {
    if promoted_rev == 0 || task_ids.is_empty() || !config.enabled || !config.health.enabled {
        return;
    }
    let mut paths_set = BTreeSet::new();
    for tid in task_ids {
        let tid = tid.trim();
        if tid.is_empty() {
            continue;
        }
        if let Ok(Some(node)) = store.node_get(tid) {
            if !node.deleted {
                for p in extract_task_paths(&node.body, &node.tags) {
                    paths_set.insert(p);
                }
            }
        }
    }
    if paths_set.is_empty() {
        return;
    }
    let paths: Vec<String> = paths_set.into_iter().collect();
    for suite in &config.health.suites {
        if !suite.enabled || suite.trigger_paths.is_empty() {
            continue;
        }
        if !suite_matches_paths(suite, &paths) {
            continue;
        }
        for _ in 0..3 {
            let Ok(Some((node, mut snap))) = load_snapshot_node(store, &suite.id) else {
                break;
            };
            let advances = match snap.last_relevant_rev {
                None => true,
                Some(prev_rev) if promoted_rev > prev_rev => true,
                Some(prev_rev)
                    if promoted_rev == prev_rev && snap.last_relevant_at_ms.is_none() =>
                {
                    true
                }
                Some(_) => false,
            };
            if !advances {
                break;
            }
            snap.last_relevant_rev = Some(promoted_rev);
            snap.last_relevant_at_ms = Some(now_ms);
            if commit_snapshot_cas(store, caller, &snap, Some(node.version), None).is_ok() {
                break;
            }
        }
    }
}

//! Source stall watchdogs, bounded fallback cache, and cursor reconciliation for `impromptu_net`.

use crate::client::NetEventsConfig;
use crate::contract::{
    NetWatchdogEventPayload, EVENT_EXTERNAL, SOURCE_LISTENER, SOURCE_WATCHDOG,
    WATCHDOG_EVENT_RECOVERED, WATCHDOG_EVENT_STALLED,
};
use impromptu_core::Event;
use impromptu_turn::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

pub const DEFAULT_STALL_THRESHOLD_MS: u64 = 120_000;
pub const DEFAULT_RECONCILE_INTERVAL_MS: u64 = 30_000;
pub const DEFAULT_FALLBACK_CACHE_CAP: usize = 256;

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Canonical source identifier extraction (`source_id` first, then `source`, fallback `"listener"`).
pub fn extract_source_id(payload: &Value) -> &str {
    payload["source_id"]
        .as_str()
        .or_else(|| payload["source"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(SOURCE_LISTENER)
}

/// Extracts string or numeric `cursor` from an ingress event payload.
pub fn extract_cursor(payload: &Value) -> Option<String> {
    match &payload["cursor"] {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Extracts idempotency key from `idempotency_key` / `event_id` or derives `<source_id>:<cursor>`.
pub fn extract_idempotency_key(
    payload: &Value,
    source_id: &str,
    cursor: Option<&str>,
) -> Option<String> {
    payload["idempotency_key"]
        .as_str()
        .or_else(|| payload["event_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| cursor.map(|c| format!("{source_id}:{c}")))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SourceWatchdogConfig {
    pub stall_threshold_ms: u64,
    pub reconcile_interval_ms: u64,
    pub fallback_cache_cap: usize,
}

impl Default for SourceWatchdogConfig {
    fn default() -> Self {
        Self {
            stall_threshold_ms: DEFAULT_STALL_THRESHOLD_MS,
            reconcile_interval_ms: DEFAULT_RECONCILE_INTERVAL_MS,
            fallback_cache_cap: DEFAULT_FALLBACK_CACHE_CAP,
        }
    }
}

impl SourceWatchdogConfig {
    pub fn from_net_config(cfg: &NetEventsConfig) -> Self {
        let mut out = Self::default();
        if let Some(v) = cfg.stall_threshold_ms {
            out.stall_threshold_ms = v;
        }
        if let Some(v) = cfg.reconcile_interval_ms {
            out.reconcile_interval_ms = v;
        }
        if let Some(v) = cfg.fallback_cache_cap {
            out.fallback_cache_cap = v;
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceStreamState {
    pub source_id: String,
    pub cursor: Option<String>,
    pub last_heartbeat_ms: u64,
    pub last_event_ms: Option<u64>,
    pub last_reconcile_ms: Option<u64>,
    pub stalled: bool,
    pub stall_count: u64,
    pub reconcile_count: u64,
    pub reopen_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogTransition {
    Stalled {
        state: SourceStreamState,
        age_ms: u64,
    },
    Recovered {
        state: SourceStreamState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CachePushOutcome {
    Cached,
    Deduplicated,
    Disabled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FallbackCacheStats {
    pub len: usize,
    pub capacity: usize,
    pub seen_keys_len: usize,
    pub evicted_total: u64,
    pub deduplicated_total: u64,
}

#[derive(Debug, Clone)]
pub struct CachedEvent {
    pub idempotency_key: Option<String>,
    pub source_id: String,
    pub cursor: Option<String>,
    pub event: Event,
    pub cached_ms: u64,
}

/// Fixed-capacity FIFO fallback buffer maintaining `seen_keys` in strict lockstep with evictions
/// and drains so memory stays bounded (`seen_keys.len() <= entries.len() <= cap`) over time.
#[derive(Debug)]
pub struct BoundedFallbackCache {
    cap: usize,
    entries: VecDeque<CachedEvent>,
    seen_keys: HashSet<String>,
    evicted_total: u64,
    deduplicated_total: u64,
}

impl BoundedFallbackCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            entries: VecDeque::with_capacity(cap.min(256)),
            seen_keys: HashSet::with_capacity(cap.min(256)),
            evicted_total: 0,
            deduplicated_total: 0,
        }
    }

    pub fn push(&mut self, mut item: CachedEvent) -> CachePushOutcome {
        if self.cap == 0 {
            return CachePushOutcome::Disabled;
        }
        item.idempotency_key = item
            .idempotency_key
            .and_then(|k| (!k.trim().is_empty()).then_some(k));
        if let Some(key) = item.idempotency_key.as_deref() {
            if self.seen_keys.contains(key) {
                self.deduplicated_total += 1;
                return CachePushOutcome::Deduplicated;
            }
        }
        if self.entries.len() >= self.cap {
            if let Some(evicted) = self.entries.pop_front() {
                if let Some(evicted_key) = evicted.idempotency_key.as_deref() {
                    self.seen_keys.remove(evicted_key);
                }
                self.evicted_total += 1;
            }
        }
        if let Some(key) = item.idempotency_key.as_ref() {
            self.seen_keys.insert(key.clone());
        }
        self.entries.push_back(item);
        CachePushOutcome::Cached
    }

    pub fn drain_for_source(
        &mut self,
        source_id: &str,
        acked_cursor: Option<&str>,
    ) -> Vec<CachedEvent> {
        let mut kept = VecDeque::with_capacity(self.entries.len());
        let mut out = Vec::new();
        while let Some(item) = self.entries.pop_front() {
            if item.source_id != source_id {
                kept.push_back(item);
                continue;
            }
            if let Some(key) = item.idempotency_key.as_deref() {
                self.seen_keys.remove(key);
            }
            if cursor_is_stale(item.cursor.as_deref(), acked_cursor) {
                self.deduplicated_total += 1;
                continue;
            }
            out.push(item);
        }
        self.entries = kept;
        out
    }

    pub fn stats(&self) -> FallbackCacheStats {
        FallbackCacheStats {
            len: self.entries.len(),
            capacity: self.cap,
            seen_keys_len: self.seen_keys.len(),
            evicted_total: self.evicted_total,
            deduplicated_total: self.deduplicated_total,
        }
    }
}

fn parse_u64_cursor(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

pub fn cursor_is_newer(prev: Option<&str>, next: &str) -> bool {
    let next_t = next.trim();
    if next_t.is_empty() {
        return false;
    }
    let Some(prev_t) = prev.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    match (parse_u64_cursor(prev_t), parse_u64_cursor(next_t)) {
        (Some(p), Some(n)) => n > p,
        _ => next_t != prev_t,
    }
}

pub fn cursor_is_stale(item_cursor: Option<&str>, acked_cursor: Option<&str>) -> bool {
    let Some(item_t) = item_cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(acked_t) = acked_cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    match (parse_u64_cursor(item_t), parse_u64_cursor(acked_t)) {
        (Some(i), Some(a)) => i <= a,
        _ => item_t == acked_t,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogTickReport {
    pub newly_stalled: Vec<WatchdogTransition>,
    pub needs_reconcile: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ReconcileResult {
    pub state: SourceStreamState,
    pub replayed: Vec<CachedEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchdogSnapshot {
    pub now_ms: u64,
    pub config: SourceWatchdogConfig,
    pub sources: Vec<SourceStreamState>,
    pub cache: FallbackCacheStats,
}

#[derive(Debug)]
struct WatchdogInner {
    cfg: SourceWatchdogConfig,
    sources: BTreeMap<String, SourceStreamState>,
    cache: BoundedFallbackCache,
}

/// Thread-safe watchdog tracking per-source heartbeats, stall transitions, bounded fallback
/// buffering, and cursor reconciliation.
#[derive(Debug, Clone)]
pub struct SourceWatchdog {
    inner: Arc<Mutex<WatchdogInner>>,
}

impl Default for SourceWatchdog {
    fn default() -> Self {
        Self::new(SourceWatchdogConfig::default())
    }
}

impl SourceWatchdog {
    pub fn new(cfg: SourceWatchdogConfig) -> Self {
        let cap = cfg.fallback_cache_cap;
        Self {
            inner: Arc::new(Mutex::new(WatchdogInner {
                cfg,
                sources: BTreeMap::new(),
                cache: BoundedFallbackCache::new(cap),
            })),
        }
    }

    pub fn config(&self) -> SourceWatchdogConfig {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cfg
            .clone()
    }

    pub fn register_or_heartbeat(
        &self,
        source_id: &str,
        cursor: Option<&str>,
        had_event: bool,
        now_ms: u64,
    ) -> Option<WatchdogTransition> {
        let id = source_id.trim();
        if id.is_empty() {
            return None;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = guard
            .sources
            .entry(id.to_string())
            .or_insert_with(|| SourceStreamState {
                source_id: id.to_string(),
                cursor: None,
                last_heartbeat_ms: now_ms,
                last_event_ms: None,
                last_reconcile_ms: None,
                stalled: false,
                stall_count: 0,
                reconcile_count: 0,
                reopen_count: 0,
            });
        entry.last_heartbeat_ms = entry.last_heartbeat_ms.max(now_ms);
        if had_event {
            entry.last_event_ms = Some(entry.last_event_ms.unwrap_or(0).max(now_ms));
        }
        if let Some(cur) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
            if cursor_is_newer(entry.cursor.as_deref(), cur) {
                entry.cursor = Some(cur.to_string());
            }
        }
        if entry.stalled {
            entry.stalled = false;
            return Some(WatchdogTransition::Recovered {
                state: entry.clone(),
            });
        }
        None
    }

    pub fn check_stalls(&self, now_ms: u64) -> WatchdogTickReport {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let stall_ms = guard.cfg.stall_threshold_ms;
        let rec_ms = guard.cfg.reconcile_interval_ms;
        let mut report = WatchdogTickReport::default();
        for st in guard.sources.values_mut() {
            let hb_age = now_ms.saturating_sub(st.last_heartbeat_ms);
            let mut just_stalled = false;
            if stall_ms > 0 && hb_age >= stall_ms && !st.stalled {
                st.stalled = true;
                st.stall_count += 1;
                just_stalled = true;
                report.newly_stalled.push(WatchdogTransition::Stalled {
                    state: st.clone(),
                    age_ms: hb_age,
                });
            }
            let rec_anchor = st.last_reconcile_ms.unwrap_or(st.last_heartbeat_ms);
            let rec_age = now_ms.saturating_sub(rec_anchor);
            if just_stalled || (rec_ms > 0 && rec_age >= rec_ms) {
                report.needs_reconcile.push(st.source_id.clone());
            }
        }
        report
    }

    pub fn reconcile_source(
        &self,
        source_id: &str,
        cursor: Option<&str>,
        reopen: bool,
        now_ms: u64,
    ) -> ReconcileResult {
        let id = source_id.trim();
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let (effective_cursor, state) = {
            let entry = guard
                .sources
                .entry(id.to_string())
                .or_insert_with(|| SourceStreamState {
                    source_id: id.to_string(),
                    cursor: None,
                    last_heartbeat_ms: now_ms,
                    last_event_ms: None,
                    last_reconcile_ms: None,
                    stalled: false,
                    stall_count: 0,
                    reconcile_count: 0,
                    reopen_count: 0,
                });
            entry.last_reconcile_ms = Some(now_ms);
            entry.reconcile_count += 1;
            if reopen {
                entry.reopen_count += 1;
                entry.stalled = false;
                entry.last_heartbeat_ms = entry.last_heartbeat_ms.max(now_ms);
            }
            if let Some(cur) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
                if cursor_is_newer(entry.cursor.as_deref(), cur) {
                    entry.cursor = Some(cur.to_string());
                }
            }
            (entry.cursor.clone(), entry.clone())
        };
        let replayed = guard
            .cache
            .drain_for_source(id, effective_cursor.as_deref());
        ReconcileResult { state, replayed }
    }

    pub fn buffer_fallback(
        &self,
        source_id: &str,
        cursor: Option<String>,
        idempotency_key: Option<String>,
        event: Event,
        now_ms: u64,
    ) -> CachePushOutcome {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.cache.push(CachedEvent {
            idempotency_key,
            source_id: source_id.trim().to_string(),
            cursor,
            event,
            cached_ms: now_ms,
        })
    }

    pub fn snapshot(&self, now_ms: u64) -> WatchdogSnapshot {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        WatchdogSnapshot {
            now_ms,
            config: guard.cfg.clone(),
            sources: guard.sources.values().cloned().collect(),
            cache: guard.cache.stats(),
        }
    }
}

/// Builds a non-turn (`turn: false`) [`EVENT_EXTERNAL`] event for watchdog stall/recovery notices.
pub fn watchdog_transition_event(transition: &WatchdogTransition) -> Event {
    let payload = match transition {
        WatchdogTransition::Stalled { state, age_ms } => NetWatchdogEventPayload {
            source: SOURCE_WATCHDOG.into(),
            event: WATCHDOG_EVENT_STALLED.into(),
            source_id: state.source_id.clone(),
            cursor: state.cursor.clone(),
            age_ms: Some(*age_ms),
            stall_count: state.stall_count,
            reconcile_count: None,
            turn: false,
        },
        WatchdogTransition::Recovered { state } => NetWatchdogEventPayload {
            source: SOURCE_WATCHDOG.into(),
            event: WATCHDOG_EVENT_RECOVERED.into(),
            source_id: state.source_id.clone(),
            cursor: state.cursor.clone(),
            age_ms: None,
            stall_count: state.stall_count,
            reconcile_count: Some(state.reconcile_count),
            turn: false,
        },
    };
    Event::new(
        EVENT_EXTERNAL,
        serde_json::to_value(payload).unwrap_or_else(|_| json!({})),
    )
}

/// Runs a periodic watchdog loop emitting stall notifications and triggering `on_reconcile`
/// whenever a stream exceeds `reconcile_interval_ms` or enters a stalled state.
pub fn spawn_source_watchdog_loop<Emit, Reconcile, Fut>(
    watchdog: SourceWatchdog,
    poll_interval: Duration,
    mut on_emit: Emit,
    mut on_reconcile: Reconcile,
    stop: CancellationToken,
) -> tokio::task::JoinHandle<()>
where
    Emit: FnMut(Event) + Send + 'static,
    Reconcile: FnMut(String) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let step = poll_interval.max(Duration::from_millis(25));
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(step);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = ticker.tick() => {
                    let report = watchdog.check_stalls(now_epoch_ms());
                    for tr in &report.newly_stalled {
                        on_emit(watchdog_transition_event(tr));
                    }
                    for source_id in report.needs_reconcile {
                        if stop.is_cancelled() {
                            break;
                        }
                        on_reconcile(source_id).await;
                    }
                }
            }
        }
    })
}

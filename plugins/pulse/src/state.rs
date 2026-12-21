//! Pure deterministic pulse state transitions and optional CAS-guarded `Store`
//! persistence (with an in-memory fallback when no `Store` is attached).

use crate::contract::{
    storage_key, DedupKey, DismissAction, PulseBatchPayload, PulseConfig, PulseCounts,
    PulseDismissResp, PulseItem, PulseReport, PulseTier, SignalOutcome, SignalResult, SourceId,
    SourceRunOutcome, SourceState, SourceStatus, Suppression, ValidatedCollect, EVENT_PULSE_DIGEST,
    EVENT_PULSE_URGENT, MAX_PENDING_ITEMS, MAX_SEEN_ITEMS, STATE_NODE_TAG, STATE_SCHEMA_VERSION,
    URGENT_EVENT_PRIORITY,
};
use impromptu_core::{err_if, lock_or_recover, Event};
use impromptu_store::{Caller, CommitError, CommitOp, Precondition, Store, OMITTED_ACTOR};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

const MAX_CAS_RETRIES: usize = 8;

/// Highest tier already surfaced for a `(source, dedup_key)` pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenEntry {
    pub tier: PulseTier,
    pub seen_at_ms: u64,
}

fn default_schema_version() -> u32 {
    STATE_SCHEMA_VERSION
}

/// Durable snapshot stored in `pulse:state` (or held in memory).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PulseState {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub sources: BTreeMap<SourceId, SourceState>,
    /// Keyed by [`storage_key`] (`"<source>:<dedup_key>"`).
    #[serde(default)]
    pub suppressions: BTreeMap<String, Suppression>,
    /// FIFO queue of batched `digest` items awaiting the next committing run.
    #[serde(default)]
    pub pending: Vec<PulseItem>,
    /// Bounded map of recently emitted `(source, dedup_key)` items.
    #[serde(default)]
    pub seen: BTreeMap<String, SeenEntry>,
}

impl Default for PulseState {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            sources: BTreeMap::new(),
            suppressions: BTreeMap::new(),
            pending: Vec::new(),
            seen: BTreeMap::new(),
        }
    }
}

impl PulseState {
    pub fn prune_expired_suppressions(&mut self, now_ms: u64) {
        self.suppressions.retain(|_, s| s.is_active(now_ms));
    }

    pub fn is_suppressed(&self, key: &str, now_ms: u64) -> bool {
        self.suppressions
            .get(key)
            .is_some_and(|s| s.is_active(now_ms))
    }

    pub fn is_seen(&self, key: &str, tier: PulseTier) -> bool {
        self.seen.get(key).is_some_and(|entry| entry.tier >= tier)
    }

    fn record_seen(&mut self, key: String, tier: PulseTier, now_ms: u64) {
        let next_tier = self.seen.get(&key).map_or(tier, |prev| prev.tier.max(tier));
        self.seen.insert(
            key,
            SeenEntry {
                tier: next_tier,
                seen_at_ms: now_ms,
            },
        );
    }

    fn prune_seen(&mut self) {
        if self.seen.len() <= MAX_SEEN_ITEMS {
            return;
        }
        let excess = self.seen.len() - MAX_SEEN_ITEMS;
        let mut order: Vec<(u64, String)> = self
            .seen
            .iter()
            .map(|(k, v)| (v.seen_at_ms, k.clone()))
            .collect();
        order.sort();
        for (_, key) in order.into_iter().take(excess) {
            self.seen.remove(&key);
        }
    }
}

/// Raw outcome of polling one pull contributor, ready for [`apply_run`].
#[derive(Clone, Debug)]
pub struct PulledSource {
    pub source: SourceId,
    pub duration_ms: u64,
    pub result: Result<ValidatedCollect, (SourceStatus, String)>,
}

/// Parameters controlling pure [`apply_run`] evaluation.
pub struct RunApplyInput<'a> {
    pub now_ms: u64,
    pub dry_run: bool,
    pub config: &'a PulseConfig,
    pub min_tier: PulseTier,
    /// Optional explicit source subset from the request (`None` = all allowed).
    pub source_filter: Option<&'a BTreeSet<SourceId>>,
    pub pulled: &'a [PulledSource],
}

fn is_selected(
    source: &SourceId,
    config: &PulseConfig,
    filter: Option<&BTreeSet<SourceId>>,
) -> bool {
    config.allows_source(source) && filter.is_none_or(|set| set.contains(source))
}

fn batch_event(kind: &str, tier: PulseTier, now_ms: u64, items: &[PulseItem]) -> Event {
    let payload = PulseBatchPayload {
        emitted_at_ms: now_ms,
        tier,
        count: items.len(),
        items: items.to_vec(),
    };
    let val = serde_json::to_value(payload).expect("PulseBatchPayload serializes cleanly");
    let ev = Event::new(kind, val);
    if tier == PulseTier::Urgent {
        ev.with_priority(URGENT_EVENT_PRIORITY)
    } else {
        ev
    }
}

/// Pure transition for ingesting one validated `pulse.signal` item.
pub fn apply_signal(
    state: &mut PulseState,
    config: &PulseConfig,
    item: PulseItem,
    now_ms: u64,
) -> (SignalResult, Option<Event>) {
    let source = item.source.clone();
    let dedup_key = item.dedup_key.clone();
    let make = |outcome, evicted_pending| SignalResult {
        source: source.clone(),
        dedup_key: dedup_key.clone(),
        outcome,
        evicted_pending,
    };

    if !config.allows_source(&item.source) {
        return (make(SignalOutcome::Filtered, false), None);
    }

    state.prune_expired_suppressions(now_ms);
    let key = item.key();
    if state.is_suppressed(&key, now_ms) {
        return (make(SignalOutcome::Suppressed, false), None);
    }
    if item.tier == PulseTier::Silent {
        return (make(SignalOutcome::Silent, false), None);
    }
    if item.tier < config.min_tier {
        return (make(SignalOutcome::Filtered, false), None);
    }
    if state.is_seen(&key, item.tier) {
        return (make(SignalOutcome::Duplicate, false), None);
    }

    match item.tier {
        PulseTier::Urgent => {
            state.pending.retain(|p| p.key() != key);
            state.record_seen(key, PulseTier::Urgent, now_ms);
            state.prune_seen();
            let ev = batch_event(EVENT_PULSE_URGENT, PulseTier::Urgent, now_ms, &[item]);
            (make(SignalOutcome::UrgentEmitted, false), Some(ev))
        }
        PulseTier::Digest => {
            if state
                .pending
                .iter()
                .any(|p| p.key() == key && p.tier >= item.tier)
            {
                return (make(SignalOutcome::Duplicate, false), None);
            }
            let mut evicted = false;
            if state.pending.len() >= MAX_PENDING_ITEMS {
                let drop_n = state.pending.len() - MAX_PENDING_ITEMS + 1;
                state.pending.drain(..drop_n);
                evicted = true;
            }
            state.pending.push(item);
            (make(SignalOutcome::Queued, evicted), None)
        }
        PulseTier::Silent => unreachable!("handled above"),
    }
}

/// Pure transition for `pulse_dismiss` (dismiss, snooze, or clear).
pub fn apply_dismiss(
    state: &mut PulseState,
    source: SourceId,
    dedup_key: DedupKey,
    action: DismissAction,
    now_ms: u64,
) -> PulseDismissResp {
    state.prune_expired_suppressions(now_ms);
    let key = storage_key(&source, &dedup_key);
    match action {
        DismissAction::Clear => {
            let cleared = state.suppressions.remove(&key).is_some();
            state.seen.remove(&key);
            PulseDismissResp {
                source,
                dedup_key,
                suppressed: false,
                cleared,
                removed_pending: false,
                until_ms: None,
            }
        }
        DismissAction::Suppress { until_ms, reason } => {
            let before = state.pending.len();
            state.pending.retain(|p| p.key() != key);
            let removed_pending = state.pending.len() != before;
            if until_ms.is_some() {
                // Allow a snoozed item to resurface once its snooze window ends.
                state.seen.remove(&key);
            }
            state.suppressions.insert(
                key,
                Suppression {
                    source: source.clone(),
                    dedup_key: dedup_key.clone(),
                    created_at_ms: now_ms,
                    until_ms,
                    reason,
                },
            );
            PulseDismissResp {
                source,
                dedup_key,
                suppressed: true,
                cleared: false,
                removed_pending,
                until_ms,
            }
        }
    }
}

/// Pure transition applying polled source results and queued pending signals.
///
/// Callers pass a cloned `PulseState` for `dry_run` so persisted state is never
/// modified.
pub fn apply_run(state: &mut PulseState, input: RunApplyInput<'_>) -> (PulseReport, Vec<Event>) {
    let now_ms = input.now_ms;
    state.prune_expired_suppressions(now_ms);

    let mut counts = PulseCounts {
        polled_sources: input.pulled.len(),
        ..PulseCounts::default()
    };
    let mut source_outcomes = Vec::with_capacity(input.pulled.len());
    let mut pulled_items = Vec::new();

    for entry in input.pulled {
        let st = state.sources.entry(entry.source.clone()).or_default();
        st.last_duration_ms = Some(entry.duration_ms);
        match &entry.result {
            Ok(validated) => {
                st.status = SourceStatus::Ok;
                st.since_ms = Some(st.since_ms.map_or(now_ms, |prev| prev.max(now_ms)));
                match &validated.cursor {
                    Some(c) if c.is_empty() => st.cursor = None,
                    Some(c) => st.cursor = Some(c.clone()),
                    None => {}
                }
                st.next_hint_ms = validated.next_hint_ms;
                st.last_ok_ms = Some(now_ms);
                st.last_error = None;
                st.last_item_count = Some(validated.items.len());
                st.consecutive_failures = 0;
                counts.pulled += validated.items.len();
                pulled_items.extend(validated.items.iter().cloned());
                source_outcomes.push(SourceRunOutcome {
                    source: entry.source.clone(),
                    status: SourceStatus::Ok,
                    duration_ms: entry.duration_ms,
                    item_count: validated.items.len(),
                    cursor: st.cursor.clone(),
                    next_hint_ms: st.next_hint_ms,
                    error: None,
                });
            }
            Err((status, err)) => {
                st.status = *status;
                st.last_error_ms = Some(now_ms);
                st.last_error = Some(err.clone());
                st.consecutive_failures = st.consecutive_failures.saturating_add(1);
                counts.failed_sources += 1;
                source_outcomes.push(SourceRunOutcome {
                    source: entry.source.clone(),
                    status: *status,
                    duration_ms: entry.duration_ms,
                    item_count: 0,
                    cursor: st.cursor.clone(),
                    next_hint_ms: st.next_hint_ms,
                    error: Some(err.clone()),
                });
            }
        }
    }

    let mut remaining_pending = Vec::new();
    let mut selected_pending = Vec::new();
    for item in std::mem::take(&mut state.pending) {
        if is_selected(&item.source, input.config, input.source_filter) {
            counts.from_pending += 1;
            selected_pending.push(item);
        } else {
            remaining_pending.push(item);
        }
    }

    let mut accepted: Vec<PulseItem> = Vec::new();
    let mut accepted_idx: BTreeMap<String, usize> = BTreeMap::new();
    let mut silent: Vec<PulseItem> = Vec::new();
    let mut silent_keys: BTreeSet<String> = BTreeSet::new();

    let candidates = selected_pending.into_iter().chain(pulled_items);

    for item in candidates {
        let key = item.key();
        if state.is_suppressed(&key, now_ms) {
            counts.suppressed += 1;
            continue;
        }
        if item.tier == PulseTier::Silent {
            if accepted_idx.contains_key(&key) || !silent_keys.insert(key) {
                counts.deduplicated += 1;
            } else {
                counts.silent += 1;
                if input.min_tier == PulseTier::Silent {
                    silent.push(item);
                }
            }
            continue;
        }
        if item.tier < input.min_tier {
            counts.filtered += 1;
            if item.tier >= input.config.min_tier
                && !state.is_seen(&key, item.tier)
                && !remaining_pending
                    .iter()
                    .any(|p| p.key() == key && p.tier >= item.tier)
            {
                // Preserve digest items across a stricter one-off run override so
                // advancing a source cursor does not silently drop them.
                remaining_pending.push(item);
            }
            continue;
        }
        if state.is_seen(&key, item.tier) {
            counts.deduplicated += 1;
            continue;
        }
        if silent_keys.remove(&key) {
            counts.silent = counts.silent.saturating_sub(1);
            counts.deduplicated += 1;
            silent.retain(|s| s.key() != key);
        }
        if let Some(&idx) = accepted_idx.get(&key) {
            counts.deduplicated += 1;
            if item.tier > accepted[idx].tier {
                accepted[idx] = item;
            }
        } else {
            accepted_idx.insert(key, accepted.len());
            accepted.push(item);
        }
    }

    let mut urgent = Vec::new();
    let mut digest = Vec::new();
    for item in accepted {
        state.record_seen(item.key(), item.tier, now_ms);
        match item.tier {
            PulseTier::Urgent => urgent.push(item),
            PulseTier::Digest => digest.push(item),
            PulseTier::Silent => unreachable!("silent items handled separately"),
        }
    }
    remaining_pending.retain(|p| !state.is_seen(&p.key(), p.tier));
    if remaining_pending.len() > MAX_PENDING_ITEMS {
        let drop_n = remaining_pending.len() - MAX_PENDING_ITEMS;
        remaining_pending.drain(..drop_n);
    }
    state.pending = remaining_pending;
    state.prune_seen();

    counts.urgent = urgent.len();
    counts.digest = digest.len();
    let quiet = urgent.is_empty() && digest.is_empty();

    let mut events = Vec::new();
    if !input.dry_run {
        if !urgent.is_empty() {
            events.push(batch_event(
                EVENT_PULSE_URGENT,
                PulseTier::Urgent,
                now_ms,
                &urgent,
            ));
        }
        if !digest.is_empty() {
            events.push(batch_event(
                EVENT_PULSE_DIGEST,
                PulseTier::Digest,
                now_ms,
                &digest,
            ));
        }
    }
    let emitted_events = events.iter().map(|e| e.kind.clone()).collect();

    let report = PulseReport {
        ran_at_ms: now_ms,
        dry_run: input.dry_run,
        quiet,
        min_tier: input.min_tier,
        urgent,
        digest,
        silent,
        sources: source_outcomes,
        counts,
        emitted_events,
    };
    (report, events)
}

/// Optional `Store`-backed or pure in-memory persistence for [`PulseState`].
#[derive(Clone)]
pub(crate) enum StateBackend {
    Memory(Arc<Mutex<PulseState>>),
    Store {
        store: Arc<Store>,
        node_id: String,
        caller: Caller,
    },
}

impl StateBackend {
    pub(crate) fn memory() -> Self {
        Self::Memory(Arc::new(Mutex::new(PulseState::default())))
    }

    pub(crate) fn store(store: Arc<Store>, node_id: String, caller: Caller) -> Self {
        Self::Store {
            store,
            node_id,
            caller,
        }
    }

    pub(crate) fn is_persistent(&self) -> bool {
        matches!(self, Self::Store { .. })
    }

    pub(crate) fn load(&self) -> Result<PulseState, String> {
        match self {
            Self::Memory(m) => Ok(lock_or_recover(m).clone()),
            Self::Store { store, node_id, .. } => Ok(load_store_state(store, node_id)?.0),
        }
    }

    /// Atomically applies a pure mutation `f`, skipping `Store` writes when the
    /// resulting [`PulseState`] is unchanged and retrying on CAS conflicts.
    pub(crate) async fn mutate<R, F>(&self, mut f: F) -> Result<R, String>
    where
        F: FnMut(&mut PulseState) -> R,
    {
        match self {
            Self::Memory(m) => {
                let mut guard = lock_or_recover(m);
                Ok(f(&mut guard))
            }
            Self::Store {
                store,
                node_id,
                caller,
            } => {
                for attempt in 0..MAX_CAS_RETRIES {
                    let (current, version) = load_store_state(store, node_id)?;
                    let mut next = current.clone();
                    let out = f(&mut next);
                    if next == current {
                        return Ok(out);
                    }
                    let body = serde_json::to_value(&next)
                        .map_err(|e| format!("failed to serialize pulse state: {e}"))?;
                    let pre = [Precondition::NodeVersion {
                        id: node_id.clone(),
                        expected: version,
                    }];
                    let ops = [CommitOp::PutNode {
                        id: Some(node_id.clone()),
                        tags: vec![STATE_NODE_TAG.to_string()],
                        owner: OMITTED_ACTOR.to_string(),
                        body,
                    }];
                    match store.commit_async_as(caller, &pre, &ops).await {
                        Ok(_) => return Ok(out),
                        Err(CommitError::PreconditionFailed(_))
                            if attempt + 1 < MAX_CAS_RETRIES =>
                        {
                            continue;
                        }
                        Err(e) => {
                            return Err(format!(
                                "failed to persist pulse state node '{node_id}': {e}"
                            ));
                        }
                    }
                }
                Err(format!(
                    "failed to persist pulse state node '{node_id}': exceeded {MAX_CAS_RETRIES} CAS retries"
                ))
            }
        }
    }
}

fn load_store_state(store: &Store, node_id: &str) -> Result<(PulseState, u64), String> {
    let Some(node) = store.node_get(node_id)? else {
        return Ok((PulseState::default(), 0));
    };
    if node.deleted {
        return Ok((PulseState::default(), 0));
    }
    err_if(
        !node.has_tag(STATE_NODE_TAG),
        format!("pulse state node '{node_id}' lacks required tag '{STATE_NODE_TAG}'"),
    )?;
    let state: PulseState = serde_json::from_value(node.body)
        .map_err(|e| format!("invalid pulse state in node '{node_id}': {e}"))?;
    err_if(
        state.schema_version != STATE_SCHEMA_VERSION,
        format!(
            "unsupported pulse state schema_version {} in node '{node_id}' (expected {STATE_SCHEMA_VERSION})",
            state.schema_version
        ),
    )?;
    Ok((state, node.version))
}

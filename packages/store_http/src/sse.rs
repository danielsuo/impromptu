//! Bounded shared SSE event ring, single-tailer fanout hub, batched per-viewer
//! ACL filtering, `Last-Event-ID` resume, and `resync` gap recovery.

use crate::auth::{
    check_auth_backend_active, identity_revocation_token, is_store_member_active_async,
    AuthContext, AuthenticatedIdentity,
};
use crate::config::{ApiError, DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use crate::handlers::QueryRequest;
use crate::rev_index::{write_rev_checkpoint_atomic, RevIndex, RevScope};
use crate::scopes::{
    check_scoped_store_live, event_touches_scope_descriptor, retain_events_in_scope,
    MAX_SCOPE_EXPIRY_SLEEP_MS,
};
use crate::server::{run_blocking, AppState};
use axum::extract::{Extension, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use impromptu_core::lock_or_recover;
use impromptu_core::protocol::topic_matches_subscription;
use impromptu_core::rpc::RpcError;
use impromptu_core::state::{
    Handle, StoreBackend, StoreEvent, StoreRead, StoreReadResult, StoreSyncMeta, WatchFilter,
    MAX_WATCH_FILTER_ENTRIES,
};
use impromptu_core::types::AgentId;
use impromptu_store::{
    event_matches_handles_isolated, ReadAuthorizer, SessionReadPolicy, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

const SSE_REPLAY_BATCH_CAP: usize = 256;
const SSE_CHANNEL_CAPACITY: usize = 128;
const MAX_SEEN_ACL_EVENT_SEQS: usize = 1_024;
pub(crate) const LAST_EVENT_ID_HEADER: &str = "last-event-id";

/// Deterministic reason emitted on an SSE `event: resync` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResyncReason {
    StoreChanged,
    SchemaChanged,
    CursorAhead,
    GapExceeded,
    AclChanged,
}

impl ResyncReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StoreChanged => "store_changed",
            Self::SchemaChanged => "schema_changed",
            Self::CursorAhead => "cursor_ahead",
            Self::GapExceeded => "gap_exceeded",
            Self::AclChanged => "acl_changed",
        }
    }
}

/// Classifies whether a subscriber's resume cursor requires an explicit
/// `event: resync` instead of incremental replay.
pub fn classify_resync_reason(
    meta: &StoreSyncMeta,
    requested_since: u64,
    expected_uid: Option<&str>,
    expected_schema: Option<u64>,
    max_gap: u64,
) -> Option<ResyncReason> {
    if expected_uid.is_some_and(|u| u != meta.store_uid) {
        Some(ResyncReason::StoreChanged)
    } else if expected_schema.is_some_and(|v| v != meta.schema_version) {
        Some(ResyncReason::SchemaChanged)
    } else if requested_since > meta.head_seq {
        Some(ResyncReason::CursorAhead)
    } else if requested_since < meta.events_floor_seq
        || meta.head_seq.saturating_sub(requested_since) > max_gap
    {
        Some(ResyncReason::GapExceeded)
    } else {
        None
    }
}

/// Outcome of slicing events strictly after `since_seq` from [`SseEventRing`].
#[derive(Debug, Clone, PartialEq)]
pub enum RingSlice {
    /// Every event in `(since_seq, head_seq]` is present in ascending `seq`
    /// order (up to the requested batch limit).
    Hit {
        events: Vec<StoreEvent>,
        /// Highest contiguous sequence covered by this slice (equals `head_seq`
        /// when all remaining events fit in `limit`).
        covered_through: u64,
        meta: StoreSyncMeta,
    },
    /// `since_seq` fell behind the oldest sequence retained by the ring.
    Behind {
        oldest_covered_after: u64,
        meta: StoreSyncMeta,
    },
    /// `since_seq` is ahead of the ring's `head_seq`.
    Ahead { meta: StoreSyncMeta },
    /// The ring has not yet completed its initial backend catch-up.
    Uninitialized,
}

/// Bounded in-memory event ring buffer shared across all SSE subscribers for a
/// single Store scope so `K` live clients share one backend catch-up drain.
#[derive(Debug)]
pub struct SseEventRing {
    capacity: usize,
    events: VecDeque<StoreEvent>,
    meta: Option<StoreSyncMeta>,
    /// Smallest `since_seq` for which `(since_seq, meta.head_seq]` is held
    /// contiguously in `events`.
    oldest_covered_after: u64,
}

impl SseEventRing {
    /// Creates an empty ring retaining at most `capacity` (clamped `>= 1`)
    /// events.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            events: VecDeque::new(),
            meta: None,
            oldest_covered_after: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn meta(&self) -> Option<&StoreSyncMeta> {
        self.meta.as_ref()
    }

    pub fn oldest_covered_after(&self) -> u64 {
        self.oldest_covered_after
    }

    /// Replaces the ring window with a freshly drained contiguous segment
    /// `(start_after, meta.head_seq]`.
    pub fn reset_window(&mut self, start_after: u64, meta: StoreSyncMeta, events: Vec<StoreEvent>) {
        self.events.clear();
        self.oldest_covered_after = start_after.max(meta.events_floor_seq);
        self.meta = Some(meta.clone());
        self.push_contiguous(meta, events);
    }

    /// Appends events strictly advancing past the current ring tail, evicting
    /// the oldest entries when `len > capacity` or `seq <= events_floor_seq`.
    pub fn push_contiguous(&mut self, meta: StoreSyncMeta, events: Vec<StoreEvent>) {
        let reset = self.meta.as_ref().is_some_and(|prev| {
            prev.store_uid != meta.store_uid
                || prev.schema_version != meta.schema_version
                || meta.head_seq < prev.head_seq
        });
        if reset {
            self.events.clear();
            self.oldest_covered_after = meta.head_seq;
        }
        let mut last_seq = self
            .events
            .back()
            .map(|e| e.seq)
            .unwrap_or(self.oldest_covered_after);
        for ev in events {
            if ev.seq <= last_seq || ev.seq <= meta.events_floor_seq {
                continue;
            }
            if ev.seq > last_seq.saturating_add(1) {
                // Non-contiguous gap: never pretend missing sequences exist.
                self.events.clear();
                self.oldest_covered_after = ev.seq.saturating_sub(1);
            }
            last_seq = ev.seq;
            self.events.push_back(ev);
        }
        while self.events.len() > self.capacity {
            if let Some(evicted) = self.events.pop_front() {
                self.oldest_covered_after = self.oldest_covered_after.max(evicted.seq);
            }
        }
        if meta.head_seq > last_seq {
            // Caller reported a head past the last pushed event; clamp window
            // so a missing tail triggers `Behind` rather than a silent skip.
            self.events.clear();
            self.oldest_covered_after = meta.head_seq;
        }
        self.meta = Some(meta.clone());
        self.advance_floor(meta.events_floor_seq);
    }

    /// Advances the compacted floor, evicting pruned events immediately.
    pub fn advance_floor(&mut self, floor_seq: u64) {
        while self.events.front().is_some_and(|e| e.seq <= floor_seq) {
            self.events.pop_front();
        }
        self.oldest_covered_after = self.oldest_covered_after.max(floor_seq);
        if let Some(meta) = self.meta.as_mut() {
            meta.events_floor_seq = meta.events_floor_seq.max(floor_seq);
        }
    }

    /// Returns up to `limit` events strictly after `since_seq`.
    pub fn slice_since(&self, since_seq: u64, limit: usize) -> RingSlice {
        let Some(meta) = self.meta.clone() else {
            return RingSlice::Uninitialized;
        };
        if since_seq > meta.head_seq {
            return RingSlice::Ahead { meta };
        }
        if since_seq < self.oldest_covered_after || since_seq < meta.events_floor_seq {
            return RingSlice::Behind {
                oldest_covered_after: self.oldest_covered_after.max(meta.events_floor_seq),
                meta,
            };
        }
        if since_seq == meta.head_seq {
            return RingSlice::Hit {
                events: Vec::new(),
                covered_through: meta.head_seq,
                meta,
            };
        }
        let cap = limit.max(1);
        let mut out = Vec::new();
        for ev in &self.events {
            if ev.seq > since_seq {
                out.push(ev.clone());
                if out.len() >= cap {
                    break;
                }
            }
        }
        let covered_through = out.last().map_or(meta.head_seq, |e| e.seq);
        RingSlice::Hit {
            events: out,
            covered_through,
            meta,
        }
    }
}

/// Shared SSE fanout hub coordinating one serialized backend catch-up into
/// [`SseEventRing`] and [`RevIndex`] plus a `watch` generation counter waking
/// all subscribers.
pub(crate) struct SseHub {
    ring: Mutex<SseEventRing>,
    rev_index: Mutex<RevIndex>,
    checkpoint_flush_lock: Mutex<()>,
    catchup_gate: AsyncMutex<()>,
    gen_tx: watch::Sender<u64>,
    scope_epoch_tx: watch::Sender<u64>,
    acl_epoch_tx: watch::Sender<u64>,
    acl_epoch: AtomicU64,
    acl_floor_seq: AtomicU64,
    seen_acl_event_seqs: Mutex<BTreeSet<u64>>,
    tailer_started: AtomicBool,
    #[cfg(test)]
    acl_subscribe_count: AtomicU64,
    capacity: usize,
    max_gap: u64,
}

impl SseHub {
    #[cfg(test)]
    pub(crate) fn new(capacity: usize, max_gap: u64) -> Self {
        Self::with_rev_state(
            capacity,
            max_gap,
            1,
            Vec::new(),
            0,
            RevIndex::with_limits(crate::rev_index::RevIndexLimits::default()),
        )
    }

    pub(crate) fn with_rev_state(
        capacity: usize,
        max_gap: u64,
        acl_epoch: u64,
        seen_acl_seqs: Vec<u64>,
        acl_floor_seq: u64,
        rev_index: RevIndex,
    ) -> Self {
        let initial_acl_epoch = acl_epoch.max(1);
        let (gen_tx, _) = watch::channel(0u64);
        let (scope_epoch_tx, _) = watch::channel(0u64);
        let (acl_epoch_tx, _) = watch::channel(initial_acl_epoch);
        let mut seen = BTreeSet::new();
        for seq in seen_acl_seqs {
            if seq > 0 {
                seen.insert(seq);
            }
        }
        while seen.len() > MAX_SEEN_ACL_EVENT_SEQS {
            seen.pop_first();
        }
        Self {
            ring: Mutex::new(SseEventRing::new(capacity)),
            rev_index: Mutex::new(rev_index),
            checkpoint_flush_lock: Mutex::new(()),
            catchup_gate: AsyncMutex::new(()),
            gen_tx,
            scope_epoch_tx,
            acl_epoch_tx,
            acl_epoch: AtomicU64::new(initial_acl_epoch),
            #[cfg(test)]
            acl_subscribe_count: AtomicU64::new(0),
            acl_floor_seq: AtomicU64::new(acl_floor_seq),
            seen_acl_event_seqs: Mutex::new(seen),
            tailer_started: AtomicBool::new(false),
            capacity: capacity.max(1),
            max_gap: max_gap.max(1),
        }
    }

    /// Returns `(is_caught_up, acl_epoch)` loading `acl_epoch` while holding
    /// `self.rev_index` so any caller observing `caught_up == true` is
    /// guaranteed to see the `acl_epoch` advanced before `rev_index` caught up.
    pub(crate) fn is_rev_caught_up(&self, meta: &StoreSyncMeta) -> (bool, u64) {
        let idx = lock_or_recover(&self.rev_index);
        let caught_up = idx.is_caught_up(meta);
        let acl_epoch = self.acl_epoch.load(Ordering::Acquire);
        (caught_up, acl_epoch)
    }

    /// Computes `(RevScope, acl_epoch)` atomically with respect to `catchup`
    /// ordering by loading `acl_epoch` while holding `self.rev_index`.
    pub(crate) fn read_scope(
        &self,
        read: &StoreRead,
        table_revs: &BTreeMap<String, u64>,
        meta: &StoreSyncMeta,
    ) -> (RevScope, u64) {
        let idx = lock_or_recover(&self.rev_index);
        let scope = idx.read_scope(read, table_revs, meta);
        let acl_epoch = self.acl_epoch.load(Ordering::Acquire);
        (scope, acl_epoch)
    }

    /// Computes `(RevScope, acl_epoch)` atomically with respect to `catchup`
    /// ordering by loading `acl_epoch` while holding `self.rev_index`.
    pub(crate) fn query_scope(
        &self,
        req: &QueryRequest,
        tree_key: Option<&str>,
        meta: &StoreSyncMeta,
    ) -> (RevScope, u64) {
        let idx = lock_or_recover(&self.rev_index);
        let scope = idx.query_scope(req, tree_key, meta);
        let acl_epoch = self.acl_epoch.load(Ordering::Acquire);
        (scope, acl_epoch)
    }

    pub(crate) fn record_tree_members(
        &self,
        tree_key: &str,
        members: Vec<String>,
        complete: bool,
        meta: &StoreSyncMeta,
    ) {
        lock_or_recover(&self.rev_index).record_tree_members(tree_key, members, complete, meta);
    }

    pub(crate) fn forget_tree_members(&self, tree_key: &str) {
        lock_or_recover(&self.rev_index).forget_tree_members(tree_key);
    }

    pub(crate) fn max_tree_members(&self) -> usize {
        lock_or_recover(&self.rev_index).max_tree_members()
    }

    /// Serializes checkpoint snapshots and atomic writes so concurrent
    /// `invalidate_acl` or shutdown flushes cannot persist an older
    /// `acl_epoch` over a newer one.
    pub(crate) fn flush_checkpoint(&self, dir: &Path, rev_epoch: &str) -> Result<PathBuf, String> {
        let _flush_guard = lock_or_recover(&self.checkpoint_flush_lock);
        let (rev_index, acl_epoch) = {
            let idx = lock_or_recover(&self.rev_index);
            (idx.clone(), self.acl_epoch.load(Ordering::Acquire))
        };
        write_rev_checkpoint_atomic(dir, rev_epoch, acl_epoch, &rev_index)
    }

    pub(crate) fn acl_epoch(&self) -> u64 {
        self.acl_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn bump_acl_epoch(&self) -> u64 {
        let next = self.acl_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.notify_acl_epoch(next);
        self.bump_gen();
        next
    }

    fn notify_acl_epoch(&self, next: u64) {
        self.acl_epoch_tx.send_if_modified(|cur| {
            if next > *cur {
                *cur = next;
                true
            } else {
                false
            }
        });
    }

    /// Bumps the ACL epoch at most once per recently committed event sequence
    /// so a commit handler and the shared SSE tailer do not emit duplicate
    /// resyncs, while still bumping when concurrent writers complete
    /// `on_event` out of sequence order (for example `seq = 11` before `10`).
    #[cfg(test)]
    pub(crate) fn record_acl_event(&self, seq: u64) -> bool {
        self.record_acl_events(std::slice::from_ref(&seq))
    }

    pub(crate) fn record_acl_events(&self, seqs: &[u64]) -> bool {
        if seqs.is_empty() {
            return false;
        }
        let inserted_any = {
            let mut seen = lock_or_recover(&self.seen_acl_event_seqs);
            let mut any = false;
            for &seq in seqs {
                if seq > 0 && seen.insert(seq) {
                    any = true;
                }
            }
            while seen.len() > MAX_SEEN_ACL_EVENT_SEQS {
                seen.pop_first();
            }
            any
        };
        if inserted_any {
            self.bump_acl_epoch();
        }
        inserted_any
    }

    pub(crate) fn subscribe_gen(&self) -> watch::Receiver<u64> {
        self.gen_tx.subscribe()
    }

    pub(crate) fn subscribe_scope_epoch(&self) -> watch::Receiver<u64> {
        self.scope_epoch_tx.subscribe()
    }

    pub(crate) fn subscribe_acl_epoch(&self) -> watch::Receiver<u64> {
        #[cfg(test)]
        self.acl_subscribe_count.fetch_add(1, Ordering::AcqRel);
        self.acl_epoch_tx.subscribe()
    }

    /// Wakes all open `ScopeToken`-bound SSE streams to immediately re-verify
    /// live per-scope epochs and tear down if revoked.
    pub(crate) fn notify_scope_epoch_change(&self) {
        self.scope_epoch_tx.send_modify(|g| *g = g.wrapping_add(1));
    }

    fn bump_gen(&self) {
        self.gen_tx.send_modify(|g| *g = g.saturating_add(1));
    }

    pub(crate) fn slice_since(&self, since_seq: u64, limit: usize) -> RingSlice {
        lock_or_recover(&self.ring).slice_since(since_seq, limit)
    }

    pub(crate) fn advance_floor(&self, floor_seq: u64) {
        lock_or_recover(&self.ring).advance_floor(floor_seq);
        self.bump_gen();
    }

    /// Starts the single background tailer task (idempotent) that subscribes to
    /// `store.subscribe_all()` and runs a safety-net catch-up poll.
    pub(crate) fn ensure_tailer(
        self: &Arc<Self>,
        store: Store,
        authorizer: Option<Arc<dyn ReadAuthorizer>>,
        poll_interval: Duration,
        shutdown: CancellationToken,
    ) {
        if self.tailer_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let hub = Arc::clone(self);
        let tailer_shutdown = shutdown.clone();
        let tailer = async move {
            let mut sub = store.subscribe_all().ok();
            let mut poll = tokio::time::interval(poll_interval);
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    notif = async {
                        match sub.as_mut() {
                            Some(s) => s.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if notif.is_none() {
                            sub = None;
                        }
                        if let Some(s) = sub.as_mut() {
                            while s.try_recv().is_some() {}
                        }
                        let _ = hub.catchup(&store, authorizer.as_ref()).await;
                    }
                    _ = poll.tick() => {
                        if sub.is_none() {
                            sub = store.subscribe_all().ok();
                        }
                        let _ = hub.catchup(&store, authorizer.as_ref()).await;
                    }
                }
            }
        };
        tokio::spawn(async move {
            let _ = tailer_shutdown.run_until_cancelled(tailer).await;
        });
    }

    /// Drains any new events from `store` into the shared ring once (serialized
    /// across concurrent callers) and notifies subscribers when state advances.
    pub(crate) async fn catchup(
        &self,
        store: &Store,
        authorizer: Option<&Arc<dyn ReadAuthorizer>>,
    ) -> Result<StoreSyncMeta, ApiError> {
        let _guard = self.catchup_gate.lock().await;
        let prev_meta = lock_or_recover(&self.ring).meta().cloned();
        let backend = Arc::clone(store.backend());
        let capacity = self.capacity;
        let drained =
            run_blocking(move || drain_ring_delta(backend.as_ref(), prev_meta, capacity)).await?;

        let prev_ring_meta = lock_or_recover(&self.ring).meta().cloned();
        let (rev_reset, rev_will_skip) = {
            let idx = lock_or_recover(&self.rev_index);
            if idx.is_initialized() {
                let reset = idx.store_uid() != drained.meta.store_uid
                    || idx.schema_version() != drained.meta.schema_version
                    || drained.meta.head_seq < idx.as_of_seq();
                let skip = reset
                    || idx.as_of_seq() < drained.meta.events_floor_seq
                    || drained.reset_start_after.is_some_and(|s| s > idx.as_of_seq());
                (reset, skip)
            } else {
                (false, drained.reset_start_after > Some(0))
            }
        };
        let seq_reset = rev_reset
            || prev_ring_meta.as_ref().is_some_and(|prev| {
                prev.store_uid != drained.meta.store_uid
                    || prev.schema_version != drained.meta.schema_version
                    || drained.meta.head_seq < prev.head_seq
            });
        if seq_reset {
            self.acl_floor_seq.store(0, Ordering::Release);
            lock_or_recover(&self.seen_acl_event_seqs).clear();
        }
        let acl_floor = self.acl_floor_seq.load(Ordering::Acquire);
        let mut acl_seqs = Vec::new();
        if let Some(authz) = authorizer {
            if seq_reset || rev_will_skip {
                authz.invalidate_all();
            }
            for ev in &drained.events {
                if ev.seq > acl_floor && authz.on_event(ev) {
                    acl_seqs.push(ev.seq);
                }
            }
        }
        // Advance `acl_epoch` BEFORE `rev_index.as_of_seq` becomes visible at
        // `drained.meta.head_seq` so any reader observing `is_rev_caught_up`
        // is guaranteed to observe the updated `acl_epoch`.
        let mut bumped = self.record_acl_events(&acl_seqs);
        let mut skipped_acl_epoch = None;
        let rev_skipped = {
            let mut idx = lock_or_recover(&self.rev_index);
            let skipped =
                idx.apply_catchup(&drained.meta, drained.reset_start_after, &drained.events);
            if skipped && authorizer.is_some() && !bumped {
                skipped_acl_epoch = Some(self.acl_epoch.fetch_add(1, Ordering::AcqRel) + 1);
                bumped = true;
            }
            skipped
        };
        let scope_desc_changed = seq_reset
            || rev_skipped
            || drained.events.iter().any(event_touches_scope_descriptor);
        if scope_desc_changed {
            self.notify_scope_epoch_change();
        }
        if let Some(next) = skipped_acl_epoch {
            self.notify_acl_epoch(next);
        }
        if rev_skipped && bumped {
            self.bump_gen();
        }
        let changed = {
            let mut ring = lock_or_recover(&self.ring);
            let before = ring.meta().cloned();
            let has_events = !drained.events.is_empty();
            if let Some(start_after) = drained.reset_start_after {
                ring.reset_window(start_after, drained.meta.clone(), drained.events);
            } else {
                ring.push_contiguous(drained.meta.clone(), drained.events);
            }
            has_events || before.as_ref() != Some(&drained.meta)
        };
        if !bumped && changed {
            self.bump_gen();
        }
        Ok(drained.meta)
    }
}

struct DrainedDelta {
    meta: StoreSyncMeta,
    reset_start_after: Option<u64>,
    events: Vec<StoreEvent>,
}

fn read_snapshot_events(
    backend: &dyn StoreBackend,
    since_seq: u64,
    limit: usize,
) -> Result<(StoreSyncMeta, Vec<StoreEvent>), ApiError> {
    let req = StoreRead::Snapshot {
        reads: vec![
            StoreRead::SyncMeta,
            StoreRead::EventsSince {
                since_seq,
                limit: Some(limit),
            },
        ],
    };
    match backend.read(req).map_err(|_| ApiError::internal())? {
        StoreReadResult::Snapshot(snap) => {
            let mut iter = snap.results.into_iter();
            let meta = match iter.next() {
                Some(StoreReadResult::SyncMeta(m)) => m,
                _ => StoreSyncMeta {
                    store_uid: snap.store_uid,
                    schema_version: snap.schema_version,
                    head_seq: snap.seq,
                    events_floor_seq: snap.events_floor_seq,
                },
            };
            let events = match iter.next() {
                Some(StoreReadResult::Events(evs)) => evs,
                _ => return Err(ApiError::internal()),
            };
            Ok((meta, events))
        }
        _ => Err(ApiError::internal()),
    }
}

fn drain_ring_delta(
    backend: &dyn StoreBackend,
    prev_meta: Option<StoreSyncMeta>,
    capacity: usize,
) -> Result<DrainedDelta, ApiError> {
    let initial_meta = match backend
        .read(StoreRead::SyncMeta)
        .map_err(|_| ApiError::internal())?
    {
        StoreReadResult::SyncMeta(m) => m,
        _ => return Err(ApiError::internal()),
    };
    let cap_u64 = capacity as u64;
    let window_start = initial_meta
        .head_seq
        .saturating_sub(cap_u64)
        .max(initial_meta.events_floor_seq);
    let (mut cursor, reset_start_after) = match &prev_meta {
        Some(prev)
            if prev.store_uid == initial_meta.store_uid
                && prev.schema_version == initial_meta.schema_version
                && prev.head_seq <= initial_meta.head_seq
                && prev.head_seq >= initial_meta.events_floor_seq
                && initial_meta.head_seq.saturating_sub(prev.head_seq) <= cap_u64 =>
        {
            (prev.head_seq, None)
        }
        _ => (window_start, Some(window_start)),
    };

    if cursor == initial_meta.head_seq {
        return Ok(DrainedDelta {
            meta: initial_meta,
            reset_start_after,
            events: Vec::new(),
        });
    }

    let mut collected = Vec::new();
    let mut latest_meta = initial_meta;
    let mut reset = reset_start_after;
    while cursor < latest_meta.head_seq {
        let (snap_meta, batch) = read_snapshot_events(backend, cursor, SSE_REPLAY_BATCH_CAP)?;
        if snap_meta.store_uid != latest_meta.store_uid
            || snap_meta.schema_version != latest_meta.schema_version
            || snap_meta.head_seq < cursor
            || cursor < snap_meta.events_floor_seq
            || snap_meta.head_seq.saturating_sub(cursor) > cap_u64
        {
            let new_start = snap_meta
                .head_seq
                .saturating_sub(cap_u64)
                .max(snap_meta.events_floor_seq);
            collected.clear();
            cursor = new_start;
            reset = Some(new_start);
            latest_meta = snap_meta;
            continue;
        }
        latest_meta = snap_meta;
        let Some(last) = batch.last() else {
            break;
        };
        let next_cursor = last.seq;
        if next_cursor <= cursor {
            break;
        }
        cursor = next_cursor;
        collected.extend(batch);
    }
    Ok(DrainedDelta {
        meta: latest_meta,
        reset_start_after: reset,
        events: collected,
    })
}

enum FilteredBatch {
    Events(Vec<StoreEvent>),
    AclChanged,
}

/// Filters a batch of events for one subscriber using only public
/// [`SessionReadPolicy`] APIs with batched node prefetching (via
/// `filter_read_result`) to avoid per-event N+1 backend reads.
///
/// Every event (matched and unmatched) is forwarded to `observe_event` in exact
/// ascending `seq` order. If any event invalidates cached ACL state, the
/// visibility cache is cleared and [`FilteredBatch::AclChanged`] is returned so
/// the subscriber receives `event: resync` (`reason: "acl_changed"`).
fn filter_watch_batch(
    policy: &SessionReadPolicy,
    backend: &dyn StoreBackend,
    events: Vec<StoreEvent>,
    handles: &[Handle],
    topics: &[String],
    filter: Option<&WatchFilter>,
    cache: &mut HashMap<String, bool>,
) -> Result<FilteredBatch, RpcError> {
    if events.is_empty() {
        return Ok(FilteredBatch::Events(Vec::new()));
    }
    let mut acl_changed = false;
    for ev in &events {
        if policy.observe_event(ev) {
            acl_changed = true;
        }
    }
    if acl_changed {
        cache.clear();
        return Ok(FilteredBatch::AclChanged);
    }
    let isolated = if !handles.is_empty() || filter.is_some() {
        backend.isolated_edge_kinds()
    } else {
        Vec::new()
    };
    let matched: Vec<StoreEvent> = events
        .into_iter()
        .filter(|ev| {
            let handle_ok =
                handles.is_empty() || event_matches_handles_isolated(ev, handles, &isolated);
            let topic_ok = topics.is_empty()
                || topics
                    .iter()
                    .any(|t| topic_matches_subscription(t, ev.target.trim()));
            let filter_ok =
                filter.is_none_or(|f| f.matches_event_with_backend(backend, ev, &isolated));
            handle_ok && topic_ok && filter_ok
        })
        .collect();
    if matched.is_empty() {
        return Ok(FilteredBatch::Events(Vec::new()));
    }
    let req = StoreRead::EventsSince {
        since_seq: 0,
        limit: None,
    };
    match policy.filter_read_result(backend, &req, StoreReadResult::Events(matched), cache)? {
        StoreReadResult::Events(visible) => Ok(FilteredBatch::Events(visible)),
        _ => Ok(FilteredBatch::Events(Vec::new())),
    }
}

/// Strictly parses a `Last-Event-ID` header value as an unsigned decimal `u64`.
pub fn parse_last_event_id(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Last-Event-ID must be a non-negative ASCII integer".into());
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| "Last-Event-ID overflows u64".into())
}

fn parse_strict_u64(label: &str, raw: &str) -> Result<u64, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ApiError::bad_request(format!(
            "invalid {label}: expected non-negative integer"
        )));
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| ApiError::bad_request(format!("invalid {label}: integer overflow")))
}

fn percent_decode(raw: &str) -> Result<String, ApiError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(ApiError::bad_request("invalid percent-encoding in query"));
                }
                let hi = (bytes[i + 1] as char)
                    .to_digit(16)
                    .ok_or_else(|| ApiError::bad_request("invalid percent-encoding in query"))?;
                let lo = (bytes[i + 2] as char)
                    .to_digit(16)
                    .ok_or_else(|| ApiError::bad_request("invalid percent-encoding in query"))?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| ApiError::bad_request("invalid UTF-8 in query"))
}

struct SseQueryParams {
    requested_since: Option<u64>,
    expected_uid: Option<String>,
    expected_schema: Option<u64>,
    handles: Vec<Handle>,
    topics: Vec<String>,
    filter: Option<WatchFilter>,
}

const MAX_SSE_TOPIC_LEN: usize = 256;

fn is_valid_sse_namespace(ns: &str) -> bool {
    let b = ns.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && !ns.ends_with('.')
        && !ns.contains("..")
        && ns != "inbox"
        && ns != "channel"
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn is_valid_channel_topic_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && !id.ends_with(':')
        && !id.ends_with('.')
        && !id.contains("::")
        && !id.contains("..")
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'))
}

/// Validates a `GET /api/v1/events?topic=...` filter fail-closed (`inbox:<ns>:<agent_id>`,
/// `channel:<id>`, or bounded `<ns>.*` namespace wildcard).
pub(crate) fn validate_sse_topic(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SSE_TOPIC_LEN
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("topic must be a non-empty bounded identifier without whitespace".into());
    }
    if let Some(ns) = trimmed.strip_suffix(".*") {
        if is_valid_sse_namespace(ns) {
            return Ok(trimmed.to_string());
        }
        return Err(format!(
            "invalid SSE wildcard topic '{trimmed}': expected bounded '<ns>.*'"
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("inbox:") {
        let Some((ns, agent_id)) = rest.split_once(':') else {
            return Err(format!(
                "invalid SSE inbox topic '{trimmed}': expected 'inbox:<ns>:<agent_id>'"
            ));
        };
        if is_valid_sse_namespace(ns) && AgentId::is_valid_str(agent_id) {
            return Ok(trimmed.to_string());
        }
        return Err(format!(
            "invalid SSE inbox topic '{trimmed}': expected exact 'inbox:<ns>:<agent_id>'"
        ));
    }
    if let Some(cid) = trimmed.strip_prefix("channel:") {
        if is_valid_channel_topic_id(cid) {
            return Ok(trimmed.to_string());
        }
        return Err(format!(
            "invalid SSE channel topic '{trimmed}': expected exact 'channel:<id>'"
        ));
    }
    Err(format!(
        "invalid SSE topic '{trimmed}': expected 'inbox:<ns>:<agent_id>', 'channel:<id>', or '<ns>.*'"
    ))
}

fn push_csv(dst: &mut Vec<String>, val: &str) {
    for part in val.split(',') {
        let t = part.trim();
        if !t.is_empty() {
            dst.push(t.to_string());
        }
    }
}

fn parse_sse_params(
    headers: &HeaderMap,
    raw_query: Option<&str>,
) -> Result<SseQueryParams, ApiError> {
    let mut last_id_vals = headers.get_all(LAST_EVENT_ID_HEADER).iter();
    let header_since = if let Some(first) = last_id_vals.next() {
        if last_id_vals.next().is_some() {
            return Err(ApiError::bad_request("multiple Last-Event-ID headers"));
        }
        let raw = first
            .to_str()
            .map_err(|_| ApiError::bad_request("malformed Last-Event-ID header"))?;
        Some(parse_last_event_id(raw).map_err(ApiError::bad_request)?)
    } else {
        None
    };

    let mut query_since: Option<u64> = None;
    let mut expected_uid = None;
    let mut expected_schema = None;
    let mut raw_handles = Vec::new();
    let mut raw_topics = Vec::new();
    let mut filter = WatchFilter::default();

    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (rk, rv) = pair.split_once('=').unwrap_or((pair, ""));
            let key = percent_decode(rk)?;
            let val = percent_decode(rv)?;
            match key.as_str() {
                "since_seq" | "since" | "after_seq" => {
                    let parsed = parse_strict_u64(&key, &val)?;
                    if let Some(prev) = query_since {
                        if prev != parsed {
                            return Err(ApiError::bad_request(
                                "conflicting since/since_seq/after_seq query parameters",
                            ));
                        }
                    }
                    query_since = Some(parsed);
                }
                "store_uid" => {
                    let t = val.trim();
                    if t.is_empty() {
                        return Err(ApiError::bad_request("store_uid must not be empty"));
                    }
                    expected_uid = Some(t.to_string());
                }
                "schema_version" => {
                    expected_schema = Some(parse_strict_u64("schema_version", &val)?);
                }
                "handle" | "handles" => push_csv(&mut raw_handles, &val),
                "topic" | "topics" => {
                    if val.trim().is_empty() {
                        return Err(ApiError::bad_request("topic must not be empty"));
                    }
                    for part in val.split(',') {
                        let trimmed = part.trim();
                        if trimmed.is_empty() {
                            return Err(ApiError::bad_request("topic must not be empty"));
                        }
                        raw_topics.push(trimmed.to_string());
                    }
                }
                "include_prefix" | "include_prefixes" => {
                    push_csv(&mut filter.include_prefixes, &val);
                }
                "exclude_prefix" | "exclude_prefixes" => {
                    push_csv(&mut filter.exclude_prefixes, &val);
                }
                "include_tag" | "include_tags" => push_csv(&mut filter.include_tags, &val),
                "exclude_tag" | "exclude_tags" => push_csv(&mut filter.exclude_tags, &val),
                "filter" => {
                    filter = serde_json::from_str(&val)
                        .map_err(|e| ApiError::bad_request(format!("invalid filter JSON: {e}")))?;
                }
                other => {
                    return Err(ApiError::bad_request(format!(
                        "unknown SSE query parameter '{other}'"
                    )));
                }
            }
        }
    }

    if raw_handles.len() > MAX_WATCH_FILTER_ENTRIES {
        return Err(ApiError::bad_request(format!(
            "handles exceeds maximum {MAX_WATCH_FILTER_ENTRIES} entries"
        )));
    }
    if raw_topics.len() > MAX_WATCH_FILTER_ENTRIES {
        return Err(ApiError::bad_request(format!(
            "topics exceeds maximum {MAX_WATCH_FILTER_ENTRIES} entries"
        )));
    }
    let handles = raw_handles
        .iter()
        .map(|h| Handle::parse(h).map_err(ApiError::bad_request))
        .collect::<Result<Vec<_>, _>>()?;
    let topics = raw_topics
        .iter()
        .map(|t| validate_sse_topic(t).map_err(ApiError::bad_request))
        .collect::<Result<Vec<_>, _>>()?;
    let normalized_filter = if filter.is_empty() {
        None
    } else {
        Some(filter.normalized().map_err(ApiError::bad_request)?)
    };
    Ok(SseQueryParams {
        requested_since: header_since.or(query_since),
        expected_uid,
        expected_schema,
        handles,
        topics,
        filter: normalized_filter,
    })
}

fn build_sse_frame(id: Option<u64>, name: &str, payload: &impl Serialize) -> Option<Event> {
    let mut ev = Event::default().event(name);
    if let Some(seq) = id {
        ev = ev.id(seq.to_string());
    }
    ev.json_data(payload).ok()
}

async fn send_sse(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    id: Option<u64>,
    name: &str,
    payload: &impl Serialize,
) -> bool {
    let Some(frame) = build_sse_frame(id, name, payload) else {
        return false;
    };
    tx.send(Ok(frame)).await.is_ok()
}

async fn send_resync(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    meta: &StoreSyncMeta,
    rev_epoch: &str,
    requested_since: u64,
    max_gap: u64,
    reason: ResyncReason,
) -> bool {
    let payload = json!({
        "store_uid": meta.store_uid,
        "schema_version": meta.schema_version,
        "rev_epoch": rev_epoch,
        "requested_since": requested_since,
        "head_seq": meta.head_seq,
        "events_floor_seq": meta.events_floor_seq,
        "max_gap": max_gap,
        "reason": reason,
    });
    send_sse(tx, Some(meta.head_seq), "resync", &payload).await
}

pub(crate) struct SubscriberCursor {
    pub(crate) cursor: u64,
    pub(crate) expected_uid: String,
    pub(crate) expected_schema: u64,
    pub(crate) acl_epoch: u64,
    pub(crate) cache: HashMap<String, bool>,
    pub(crate) identity: AuthenticatedIdentity,
    pub(crate) scoped_store: Option<Store>,
    pub(crate) scope_epoch_rx: Option<watch::Receiver<u64>>,
}

async fn is_scoped_store_live_async(scoped: Option<&Store>) -> bool {
    let Some(store) = scoped.cloned() else {
        return true;
    };
    run_blocking(move || check_scoped_store_live(&store))
        .await
        .is_ok()
}

async fn is_subscriber_member_live(
    state: &AppState,
    identity: &AuthenticatedIdentity,
    scoped: Option<&Store>,
) -> bool {
    !identity.is_expired_at(state.store.backend().now_ms())
        && is_scoped_store_live_async(scoped).await
        && is_store_member_active_async(
            state.store.backend(),
            state.server_auth.is_multi_user(),
            identity,
            scoped.is_some(),
        )
        .await
}

fn scope_expiry_sleep_dur(scoped: Option<&Store>) -> Option<Duration> {
    let store = scoped?;
    let token = store.scope_token()?;
    let rem_ms = token
        .expires_at_ms()
        .saturating_sub(store.backend().now_ms());
    if rem_ms <= 0 {
        Some(Duration::ZERO)
    } else {
        Some(Duration::from_millis(
            rem_ms.min(MAX_SCOPE_EXPIRY_SLEEP_MS) as u64,
        ))
    }
}

enum FencedSend {
    Sent,
    AclChanged,
    Closed,
}

enum ScopeFence {
    Ok,
    Recheck,
    Closed,
}

/// Synchronously inspects `scoped_store` expiry and `scope_epoch_rx` without
/// awaiting; consumes a pending `scope_epoch_rx` tick when returning `Recheck`.
fn poll_scope_fence(
    scoped: Option<&Store>,
    scope_epoch_rx: Option<&mut watch::Receiver<u64>>,
) -> ScopeFence {
    let Some(scoped) = scoped else {
        return ScopeFence::Ok;
    };
    if scoped
        .scope_token()
        .is_some_and(|t| t.is_expired(scoped.backend().now_ms()))
    {
        return ScopeFence::Closed;
    }
    match scope_epoch_rx.map(|rx| (rx.has_changed(), rx)) {
        None | Some((Ok(false), _)) => ScopeFence::Ok,
        Some((Err(_), _)) => ScopeFence::Closed,
        Some((Ok(true), rx)) => {
            let _ = *rx.borrow_and_update();
            ScopeFence::Recheck
        }
    }
}

/// Enqueues one pre-filtered `store_event` frame only while `acl_epoch` still
/// matches `sub.acl_epoch` and any bound `scoped_store` remains live.
///
/// The uncontended `try_reserve()` path avoids subscribing to `acl_epoch_tx`
/// or issuing Store reads. On backpressure, `acl_epoch_rx` is subscribed lazily
/// and `tx.reserve()` races against ACL epoch changes, scope epoch changes, and
/// scope token expiry; any acquired permit is dropped before awaiting an async
/// scope liveness check, and all fences are re-checked synchronously before
/// `permit.send`.
async fn send_fenced_store_event(
    hub: &SseHub,
    sub: &mut SubscriberCursor,
    acl_epoch_rx: &mut Option<watch::Receiver<u64>>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    frame: Event,
) -> FencedSend {
    loop {
        if hub.acl_epoch() != sub.acl_epoch {
            return FencedSend::AclChanged;
        }
        match poll_scope_fence(sub.scoped_store.as_ref(), sub.scope_epoch_rx.as_mut()) {
            ScopeFence::Ok => {}
            ScopeFence::Closed => return FencedSend::Closed,
            ScopeFence::Recheck => {
                if !is_scoped_store_live_async(sub.scoped_store.as_ref()).await {
                    return FencedSend::Closed;
                }
                continue;
            }
        }
        let permit = match tx.try_reserve() {
            Ok(permit) => permit,
            Err(mpsc::error::TrySendError::Closed(())) => return FencedSend::Closed,
            Err(mpsc::error::TrySendError::Full(())) => {
                let acl_rx = acl_epoch_rx.get_or_insert_with(|| hub.subscribe_acl_epoch());
                if hub.acl_epoch() != sub.acl_epoch {
                    return FencedSend::AclChanged;
                }
                let expiry_sleep = scope_expiry_sleep_dur(sub.scoped_store.as_ref());
                if expiry_sleep == Some(Duration::ZERO) {
                    return FencedSend::Closed;
                }
                let has_scoped = sub.scoped_store.is_some();
                tokio::select! {
                    biased;
                    acl_res = acl_rx.changed() => {
                        if acl_res.is_err() {
                            return FencedSend::Closed;
                        }
                        if hub.acl_epoch() != sub.acl_epoch {
                            return FencedSend::AclChanged;
                        }
                        continue;
                    }
                    () = async {
                        match expiry_sleep {
                            Some(dur) => tokio::time::sleep(dur).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if !is_scoped_store_live_async(sub.scoped_store.as_ref()).await {
                            return FencedSend::Closed;
                        }
                        continue;
                    }
                    epoch_res = async {
                        match sub.scope_epoch_rx.as_mut() {
                            Some(rx) if has_scoped => rx.changed().await,
                            _ => std::future::pending().await,
                        }
                    } => {
                        if epoch_res.is_err()
                            || !is_scoped_store_live_async(sub.scoped_store.as_ref()).await
                        {
                            return FencedSend::Closed;
                        }
                        continue;
                    }
                    res = tx.reserve() => match res {
                        Ok(permit) => permit,
                        Err(_) => return FencedSend::Closed,
                    },
                }
            }
        };
        if acl_epoch_rx.as_ref().is_some_and(|rx| rx.has_changed().is_err()) {
            return FencedSend::Closed;
        }
        if hub.acl_epoch() != sub.acl_epoch {
            return FencedSend::AclChanged;
        }
        match poll_scope_fence(sub.scoped_store.as_ref(), sub.scope_epoch_rx.as_mut()) {
            ScopeFence::Ok => {}
            ScopeFence::Closed => return FencedSend::Closed,
            ScopeFence::Recheck => {
                drop(permit);
                if !is_scoped_store_live_async(sub.scoped_store.as_ref()).await {
                    return FencedSend::Closed;
                }
                continue;
            }
        }
        permit.send(Ok(frame));
        return FencedSend::Sent;
    }
}

pub(crate) async fn drain_subscriber_once(
    state: &AppState,
    policy: &SessionReadPolicy,
    handles: &[Handle],
    topics: &[String],
    filter: Option<&WatchFilter>,
    sub: &mut SubscriberCursor,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> bool {
    let max_gap = state.sse_hub.max_gap;
    loop {
        if !is_scoped_store_live_async(sub.scoped_store.as_ref()).await {
            return false;
        }
        let cur_acl = state.sse_hub.acl_epoch();
        if cur_acl != sub.acl_epoch {
            sub.cache.clear();
            let Ok(meta) = state
                .sse_hub
                .catchup(&state.store, state.server_auth.read_authorizer())
                .await
            else {
                return false;
            };
            let observed_acl = state.sse_hub.acl_epoch();
            if !is_subscriber_member_live(state, &sub.identity, sub.scoped_store.as_ref()).await {
                return false;
            }
            if state.sse_hub.acl_epoch() != observed_acl {
                continue;
            }
            if let Some(authz) = sub.identity.read_authorizer.as_ref() {
                authz.invalidate_all();
            }
            sub.acl_epoch = observed_acl;
            let req_since = sub.cursor;
            sub.cursor = meta.head_seq;
            sub.expected_uid = meta.store_uid.clone();
            sub.expected_schema = meta.schema_version;
            return send_resync(
                tx,
                &meta,
                &state.rev_epoch,
                req_since,
                max_gap,
                ResyncReason::AclChanged,
            )
            .await;
        }

        let (meta, batch, covered_through) = match state
            .sse_hub
            .slice_since(sub.cursor, SSE_REPLAY_BATCH_CAP)
        {
            RingSlice::Uninitialized => {
                if state
                    .sse_hub
                    .catchup(&state.store, state.server_auth.read_authorizer())
                    .await
                    .is_err()
                {
                    return false;
                }
                continue;
            }
            RingSlice::Ahead { meta } => {
                let reason = classify_resync_reason(
                    &meta,
                    sub.cursor,
                    Some(&sub.expected_uid),
                    Some(sub.expected_schema),
                    max_gap,
                )
                .unwrap_or(ResyncReason::CursorAhead);
                let req_since = sub.cursor;
                sub.cursor = meta.head_seq;
                sub.expected_uid = meta.store_uid.clone();
                sub.expected_schema = meta.schema_version;
                sub.cache.clear();
                return send_resync(tx, &meta, &state.rev_epoch, req_since, max_gap, reason).await;
            }
            RingSlice::Behind { meta, .. } => {
                if let Some(reason) = classify_resync_reason(
                    &meta,
                    sub.cursor,
                    Some(&sub.expected_uid),
                    Some(sub.expected_schema),
                    max_gap,
                ) {
                    let req_since = sub.cursor;
                    sub.cursor = meta.head_seq;
                    sub.expected_uid = meta.store_uid.clone();
                    sub.expected_schema = meta.schema_version;
                    sub.cache.clear();
                    return send_resync(tx, &meta, &state.rev_epoch, req_since, max_gap, reason)
                        .await;
                }
                // `max_gap` explicitly exceeds `ring_capacity`: read an
                // atomic `(SyncMeta, EventsSince)` batch from the backend.
                let backend = Arc::clone(state.store.backend());
                let since = sub.cursor;
                let Ok((snap_meta, evs)) = run_blocking(move || {
                    read_snapshot_events(backend.as_ref(), since, SSE_REPLAY_BATCH_CAP)
                })
                .await
                else {
                    return false;
                };
                if let Some(reason) = classify_resync_reason(
                    &snap_meta,
                    sub.cursor,
                    Some(&sub.expected_uid),
                    Some(sub.expected_schema),
                    max_gap,
                ) {
                    let req_since = sub.cursor;
                    sub.cursor = snap_meta.head_seq;
                    sub.expected_uid = snap_meta.store_uid.clone();
                    sub.expected_schema = snap_meta.schema_version;
                    sub.cache.clear();
                    return send_resync(
                        tx,
                        &snap_meta,
                        &state.rev_epoch,
                        req_since,
                        max_gap,
                        reason,
                    )
                    .await;
                }
                let Some(first) = evs.first() else {
                    let req_since = sub.cursor;
                    sub.cursor = snap_meta.head_seq;
                    return send_resync(
                        tx,
                        &snap_meta,
                        &state.rev_epoch,
                        req_since,
                        max_gap,
                        ResyncReason::GapExceeded,
                    )
                    .await;
                };
                if first.seq > sub.cursor.saturating_add(1) {
                    let req_since = sub.cursor;
                    sub.cursor = snap_meta.head_seq;
                    return send_resync(
                        tx,
                        &snap_meta,
                        &state.rev_epoch,
                        req_since,
                        max_gap,
                        ResyncReason::GapExceeded,
                    )
                    .await;
                }
                let through = evs.last().map_or(sub.cursor, |e| e.seq);
                (snap_meta, evs, through)
            }
            RingSlice::Hit {
                events,
                covered_through,
                meta,
            } => {
                if let Some(reason) = classify_resync_reason(
                    &meta,
                    sub.cursor,
                    Some(&sub.expected_uid),
                    Some(sub.expected_schema),
                    max_gap,
                ) {
                    let req_since = sub.cursor;
                    sub.cursor = meta.head_seq;
                    sub.expected_uid = meta.store_uid.clone();
                    sub.expected_schema = meta.schema_version;
                    sub.cache.clear();
                    return send_resync(tx, &meta, &state.rev_epoch, req_since, max_gap, reason)
                        .await;
                }
                (meta, events, covered_through)
            }
        };

        if batch.is_empty() {
            sub.cursor = covered_through;
            if state.sse_hub.acl_epoch() != sub.acl_epoch {
                continue;
            }
            return true;
        }

        let backend = Arc::clone(state.store.backend());
        let pol = policy.clone();
        let hs = handles.to_vec();
        let tps = topics.to_vec();
        let flt = filter.cloned();
        let scoped_for_batch = sub.scoped_store.clone();
        let mut cache = std::mem::take(&mut sub.cache);
        let filtered = run_blocking(move || {
            if let Some(ref scoped) = scoped_for_batch {
                check_scoped_store_live(scoped)?;
            }
            let mut res = filter_watch_batch(
                &pol,
                backend.as_ref(),
                batch,
                &hs,
                &tps,
                flt.as_ref(),
                &mut cache,
            )
            .map_err(ApiError::from_rpc_error)?;
            if let Some(ref scoped) = scoped_for_batch {
                match &mut res {
                    FilteredBatch::AclChanged => check_scoped_store_live(scoped)?,
                    FilteredBatch::Events(visible) => retain_events_in_scope(scoped, visible)?,
                }
            }
            Ok((res, cache))
        })
        .await;
        let Ok((outcome, next_cache)) = filtered else {
            // Fail closed on ReadAuthorizer, ScopeToken revocation/expiry, or
            // backend error: drop stream without framing any unverified event.
            return false;
        };
        sub.cache = next_cache;
        match outcome {
            FilteredBatch::AclChanged => {
                let observed_acl = state.sse_hub.acl_epoch();
                if !is_subscriber_member_live(state, &sub.identity, sub.scoped_store.as_ref()).await
                {
                    return false;
                }
                if state.sse_hub.acl_epoch() != observed_acl {
                    continue;
                }
                let req_since = sub.cursor;
                sub.cursor = meta.head_seq;
                sub.expected_uid = meta.store_uid.clone();
                sub.expected_schema = meta.schema_version;
                sub.acl_epoch = observed_acl;
                return send_resync(
                    tx,
                    &meta,
                    &state.rev_epoch,
                    req_since,
                    max_gap,
                    ResyncReason::AclChanged,
                )
                .await;
            }
            FilteredBatch::Events(visible) => {
                if state.sse_hub.acl_epoch() != sub.acl_epoch {
                    continue;
                }
                let mut acl_epoch_rx: Option<watch::Receiver<u64>> = None;
                let mut acl_changed = false;
                for ev in &visible {
                    let Some(frame) = build_sse_frame(Some(ev.seq), "store_event", ev) else {
                        return false;
                    };
                    match send_fenced_store_event(
                        &state.sse_hub,
                        sub,
                        &mut acl_epoch_rx,
                        tx,
                        frame,
                    )
                    .await
                    {
                        FencedSend::Sent => {
                            sub.cursor = sub.cursor.max(ev.seq);
                        }
                        FencedSend::AclChanged => {
                            acl_changed = true;
                            break;
                        }
                        FencedSend::Closed => return false,
                    }
                }
                if acl_changed || state.sse_hub.acl_epoch() != sub.acl_epoch {
                    continue;
                }
                sub.cursor = covered_through;
                if sub.cursor >= meta.head_seq && state.sse_hub.acl_epoch() == sub.acl_epoch {
                    return true;
                }
            }
        }
    }
}

/// `GET /api/v1/events` — ACL-filtered, lossless SSE event stream.
pub(crate) async fn handle_events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Result<Response, ApiError> {
    let params = parse_sse_params(&headers, raw_query.as_deref())?;
    state.sse_hub.ensure_tailer(
        state.store.clone(),
        state.server_auth.read_authorizer().cloned(),
        Duration::from_millis(state.config.sse_catchup_poll_ms),
        state.shutdown.clone(),
    );
    let mut gen_rx = state.sse_hub.subscribe_gen();
    let initial_meta = state
        .sse_hub
        .catchup(&state.store, state.server_auth.read_authorizer())
        .await?;
    let _ = *gen_rx.borrow_and_update();
    let initial_acl_epoch = state.sse_hub.acl_epoch();

    let revoke_token = identity_revocation_token(state.auth_backend.as_ref(), &auth.identity);
    if revoke_token
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
    {
        return Err(ApiError::unauthorized("credential revoked"));
    }
    let mut scope_epoch_rx = auth
        .scoped_store
        .as_ref()
        .map(|_| state.sse_hub.subscribe_scope_epoch());
    if let Some(ref mut rx) = scope_epoch_rx {
        let _ = *rx.borrow_and_update();
    }
    if let Some(scoped) = auth.scoped_store.clone() {
        run_blocking(move || check_scoped_store_live(&scoped)).await?;
    }
    let policy = auth.session.read_policy();
    let identity = auth.identity;
    let scoped_store = auth.scoped_store;
    let heartbeat_dur = Duration::from_millis(state.config.sse_heartbeat_ms);
    let revoke_poll_dur = Duration::from_millis(state.config.sse_revocation_poll_ms);
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(SSE_CHANNEL_CAPACITY);
    let stream_shutdown = state.shutdown.clone();

    let producer = async move {
        if !is_subscriber_member_live(&state, &identity, scoped_store.as_ref()).await {
            return;
        }
        // `hello` intentionally omits `id:` so a disconnect mid-replay never
        // advances the client's `Last-Event-ID` past undelivered events.
        let hello = json!({
            "store_uid": initial_meta.store_uid,
            "schema_version": initial_meta.schema_version,
            "head_seq": initial_meta.head_seq,
            "events_floor_seq": initial_meta.events_floor_seq,
            "rev_epoch": state.rev_epoch,
        });
        if !send_sse(&tx, None, "hello", &hello).await {
            return;
        }

        let mut sub = SubscriberCursor {
            cursor: params.requested_since.unwrap_or(initial_meta.head_seq),
            expected_uid: params
                .expected_uid
                .unwrap_or_else(|| initial_meta.store_uid.clone()),
            expected_schema: params
                .expected_schema
                .unwrap_or(initial_meta.schema_version),
            acl_epoch: initial_acl_epoch,
            cache: HashMap::new(),
            identity,
            scoped_store,
            scope_epoch_rx,
        };

        if !drain_subscriber_once(
            &state,
            &policy,
            &params.handles,
            &params.topics,
            params.filter.as_ref(),
            &mut sub,
            &tx,
        )
        .await
        {
            return;
        }

        let mut heartbeat =
            tokio::time::interval_at(tokio::time::Instant::now() + heartbeat_dur, heartbeat_dur);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut revoke_poll = tokio::time::interval_at(
            tokio::time::Instant::now() + revoke_poll_dur,
            revoke_poll_dur,
        );
        revoke_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            let expiry_sleep = scope_expiry_sleep_dur(sub.scoped_store.as_ref());
            if expiry_sleep == Some(Duration::ZERO) {
                break;
            }
            tokio::select! {
                biased;
                () = state.shutdown.cancelled() => break,
                () = tx.closed() => break,
                () = async {
                    match &revoke_token {
                        Some(tok) => tok.cancelled().await,
                        None => std::future::pending().await,
                    }
                } => break,
                () = async {
                    match expiry_sleep {
                        Some(dur) => tokio::time::sleep(dur).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if !is_scoped_store_live_async(sub.scoped_store.as_ref()).await {
                        break;
                    }
                }
                epoch_res = async {
                    match sub.scope_epoch_rx.as_mut() {
                        Some(rx) => rx.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if epoch_res.is_err()
                        || !is_scoped_store_live_async(sub.scoped_store.as_ref()).await
                    {
                        break;
                    }
                }
                _ = revoke_poll.tick() => {
                    let now_ms = state.store.backend().now_ms();
                    if sub.identity.is_expired_at(now_ms) {
                        break;
                    }
                    if !is_scoped_store_live_async(sub.scoped_store.as_ref()).await {
                        break;
                    }
                    if !matches!(
                        check_auth_backend_active(state.auth_backend.as_ref(), &sub.identity, now_ms)
                            .await,
                        Ok(true)
                    ) {
                        break;
                    }
                    if !is_store_member_active_async(
                        state.store.backend(),
                        state.server_auth.is_multi_user(),
                        &sub.identity,
                        sub.scoped_store.is_some(),
                    )
                    .await
                    {
                        break;
                    }
                }
                changed = gen_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    if !drain_subscriber_once(
                        &state,
                        &policy,
                        &params.handles,
                        &params.topics,
                        params.filter.as_ref(),
                        &mut sub,
                        &tx,
                    )
                    .await
                    {
                        break;
                    }
                }
                _ = heartbeat.tick() => {
                    if !is_scoped_store_live_async(sub.scoped_store.as_ref()).await {
                        break;
                    }
                    if !send_sse(&tx, Some(sub.cursor), "heartbeat", &json!({ "head_seq": sub.cursor })).await {
                        break;
                    }
                }
            }
        }
    };
    tokio::spawn(async move {
        let _ = stream_shutdown.run_until_cancelled(producer).await;
    });

    let mut resp = Sse::new(ReceiverStream::new(rx)).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    h.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    h.insert(
        HeaderName::from_static(PROTOCOL_VERSION_HEADER),
        HeaderValue::from(DISCOVERY_PROTOCOL_VERSION),
    );
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_acl_event_bumps_on_out_of_order_commits_and_dedupes_repeats() {
        let hub = SseHub::new(16, 16);
        assert_eq!(hub.acl_epoch(), 1);
        assert!(!hub.record_acl_event(0));
        assert_eq!(hub.acl_epoch(), 1);

        // Writer B finishes seq 11 before writer A finishes seq 10.
        assert!(hub.record_acl_event(11));
        assert_eq!(hub.acl_epoch(), 2);
        assert!(hub.record_acl_event(10));
        assert_eq!(hub.acl_epoch(), 3);

        // Duplicate deliveries from the shared tailer do not re-bump.
        assert!(!hub.record_acl_event(10));
        assert!(!hub.record_acl_event(11));
        assert!(!hub.record_acl_events(&[10, 11]));
        assert_eq!(hub.acl_epoch(), 3);

        // Batch containing an already-seen higher seq plus an unseen lower seq bumps once.
        assert!(hub.record_acl_event(20));
        assert_eq!(hub.acl_epoch(), 4);
        assert!(hub.record_acl_events(&[18, 19, 20]));
        assert_eq!(hub.acl_epoch(), 5);
        assert!(!hub.record_acl_events(&[18, 19, 20]));
        assert_eq!(hub.acl_epoch(), 5);
    }

    #[test]
    fn record_acl_event_bounds_seen_set_and_fails_safe_after_eviction() {
        let hub = SseHub::new(16, 16);
        let total = (MAX_SEEN_ACL_EVENT_SEQS as u64) + 5;
        for seq in 1..=total {
            assert!(hub.record_acl_event(seq));
        }
        assert_eq!(
            lock_or_recover(&hub.seen_acl_event_seqs).len(),
            MAX_SEEN_ACL_EVENT_SEQS
        );
        assert!(!hub.record_acl_event(total));
        // Evicted oldest sequence fails safe (bumps rather than suppressing).
        assert!(hub.record_acl_event(1));
    }

    #[tokio::test]
    async fn catchup_resets_seen_acl_events_on_store_change() {
        let hub = SseHub::new(16, 16);
        let store_a = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
        let store_b = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
        assert!(hub.catchup(&store_a, None).await.is_ok());
        assert!(hub.record_acl_event(1));
        assert!(!hub.record_acl_event(1));
        assert!(hub.catchup(&store_b, None).await.is_ok());
        assert!(hub.record_acl_event(1));
    }

    #[tokio::test]
    async fn catchup_resets_acl_floor_when_restored_rev_index_sees_new_store_before_ring_init() {
        struct AnyEventAcl;
        impl ReadAuthorizer for AnyEventAcl {
            fn name(&self) -> &str {
                "any-event-acl"
            }
            fn can_read_node(
                &self,
                _ctx: &impromptu_store::ReadAuthContext,
                _node: &impromptu_core::state::Node,
                _read: Option<&impromptu_store::StoreReadFn<'_>>,
            ) -> Result<bool, String> {
                Ok(true)
            }
            fn on_event(&self, _ev: &StoreEvent) -> bool {
                true
            }
        }

        let old_meta = StoreSyncMeta {
            store_uid: "old-store".into(),
            schema_version: 1,
            head_seq: 50,
            events_floor_seq: 0,
        };
        let restored_idx =
            RevIndex::fresh_at(&old_meta, crate::rev_index::RevIndexLimits::default());
        let hub = SseHub::with_rev_state(16, 16, 3, vec![1], 50, restored_idx);

        let new_backend = Arc::new(impromptu_store::MemoryBackend::new());
        new_backend
            .commit(
                &[],
                &[impromptu_core::state::CommitOp::PutNode {
                    id: Some("n:acl1".into()),
                    tags: vec!["acl".into()],
                    owner: "human:owner".into(),
                    body: serde_json::json!({}),
                }],
            )
            .unwrap();
        let new_store = Store::from_backend(new_backend);
        let authz: Arc<dyn ReadAuthorizer> = Arc::new(AnyEventAcl);
        let meta = hub.catchup(&new_store, Some(&authz)).await.unwrap();
        assert_eq!(hub.acl_floor_seq.load(Ordering::Acquire), 0);
        let (caught_up, acl_epoch) = hub.is_rev_caught_up(&meta);
        assert!(caught_up);
        assert!(acl_epoch >= 4);
    }

    #[test]
    fn concurrent_flush_checkpoint_never_regresses_persisted_acl_epoch() {
        let dir = tempfile::TempDir::new().unwrap();
        let meta = StoreSyncMeta {
            store_uid: "flush-race-store".into(),
            schema_version: 1,
            head_seq: 5,
            events_floor_seq: 0,
        };
        let idx = RevIndex::fresh_at(&meta, crate::rev_index::RevIndexLimits::default());
        let hub = Arc::new(SseHub::with_rev_state(16, 16, 1, Vec::new(), 0, idx));

        let mut threads = Vec::new();
        for _ in 0..8 {
            let h = Arc::clone(&hub);
            let p = dir.path().to_path_buf();
            threads.push(std::thread::spawn(move || {
                for _ in 0..15 {
                    h.bump_acl_epoch();
                    h.flush_checkpoint(&p, "rev_race").unwrap();
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        let cp_path = crate::rev_index::rev_checkpoint_path(dir.path(), &meta.store_uid);
        let raw = std::fs::read_to_string(cp_path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["acl_epoch"].as_u64(), Some(hub.acl_epoch()));
        assert_eq!(hub.acl_epoch(), 1 + 8 * 15);
    }

    #[tokio::test]
    async fn acl_epoch_watch_is_monotonic_and_notifies_on_catchup_rev_skip() {
        struct SilentAcl;
        impl ReadAuthorizer for SilentAcl {
            fn name(&self) -> &str {
                "silent-acl"
            }
            fn can_read_node(
                &self,
                _ctx: &impromptu_store::ReadAuthContext,
                _node: &impromptu_core::state::Node,
                _read: Option<&impromptu_store::StoreReadFn<'_>>,
            ) -> Result<bool, String> {
                Ok(true)
            }
            fn on_event(&self, _ev: &StoreEvent) -> bool {
                false
            }
        }

        let hub = Arc::new(SseHub::with_rev_state(
            16,
            16,
            0,
            Vec::new(),
            0,
            RevIndex::with_limits(crate::rev_index::RevIndexLimits::default()),
        ));
        let mut rx = hub.subscribe_acl_epoch();
        assert_eq!(*rx.borrow_and_update(), 1);
        assert!(!rx.has_changed().unwrap());

        // Out-of-order lower/equal notifications must not regress or wake subscribers.
        let bumped = hub.bump_acl_epoch();
        assert_eq!(bumped, 2);
        assert!(rx.has_changed().unwrap());
        assert_eq!(*rx.borrow_and_update(), 2);
        hub.notify_acl_epoch(1);
        hub.notify_acl_epoch(2);
        assert!(!rx.has_changed().unwrap());
        assert_eq!(*rx.borrow(), 2);

        // Concurrent bumps leave watch value monotonically equal to final atomic acl_epoch.
        let mut threads = Vec::new();
        for _ in 0..8 {
            let h = Arc::clone(&hub);
            threads.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    h.bump_acl_epoch();
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        let expected = 2 + 8 * 25;
        assert_eq!(hub.acl_epoch(), expected);
        assert_eq!(*rx.borrow_and_update(), expected);

        // catchup rev_skipped (store switch) with a ReadAuthorizer whose on_event returns false
        // bumps acl_epoch and notifies acl_epoch_tx.
        let authz: Arc<dyn ReadAuthorizer> = Arc::new(SilentAcl);
        let store_a = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
        let store_b = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
        hub.catchup(&store_a, Some(&authz)).await.unwrap();
        assert!(!rx.has_changed().unwrap());
        hub.catchup(&store_b, Some(&authz)).await.unwrap();
        assert!(rx.has_changed().unwrap());
        assert_eq!(hub.acl_epoch(), expected + 1);
        assert_eq!(*rx.borrow_and_update(), expected + 1);
    }

    use crate::traces::tests::fence_support;

    async fn setup_sse_fixture(
        now_ms: i64,
        role: &str,
        scope: crate::auth::AuthScope,
        ids: &[&str],
        tags: &[&str],
    ) -> (
        Arc<fence_support::HookBackend>,
        Arc<fence_support::ToggleAcl>,
        AppState,
        SessionReadPolicy,
        SubscriberCursor,
        Vec<u64>,
    ) {
        use fence_support::*;
        let be = Arc::new(HookBackend::new(now_ms));
        seed_member(&be.inner, "human:alice", role, "active");
        let acl = Arc::new(ToggleAcl::new());
        let state = make_state(be.clone(), acl.clone());
        let base = state
            .sse_hub
            .catchup(&state.store, state.server_auth.read_authorizer())
            .await
            .unwrap();
        let seqs: Vec<u64> = ids.iter().map(|id| put_node(&be.inner, id, tags)).collect();
        state
            .sse_hub
            .catchup(&state.store, state.server_auth.read_authorizer())
            .await
            .unwrap();
        let session =
            impromptu_store::StoreSessionAuth::for_principal(state.server_auth.clone(), "human:alice")
                .unwrap();
        let sub = SubscriberCursor {
            cursor: base.head_seq,
            expected_uid: base.store_uid,
            expected_schema: base.schema_version,
            acl_epoch: state.sse_hub.acl_epoch(),
            cache: HashMap::from([("stale:key".into(), true)]),
            identity: peer_id("human:alice", scope),
            scoped_store: None,
            scope_epoch_rx: None,
        };
        (be, acl, state, session.read_policy(), sub, seqs)
    }

    fn spawn_sse_drain(
        state: &AppState,
        pol: SessionReadPolicy,
        mut sub: SubscriberCursor,
        tx: mpsc::Sender<Result<Event, Infallible>>,
    ) -> tokio::task::JoinHandle<(bool, SubscriberCursor)> {
        let st = state.clone();
        tokio::spawn(async move {
            let ok = drain_subscriber_once(&st, &pol, &[], &[], None, &mut sub, &tx).await;
            (ok, sub)
        })
    }

    #[tokio::test]
    async fn ec1_sse_fences_mid_batch_and_filter_acl_bumps_for_active_member() {
        use crate::auth::AuthScope;
        use fence_support::*;
        // (a) Mid-batch bump while ev2 is backpressured on capacity-1 channel (admin -> member).
        let (be, acl, state, pol, sub, seqs) =
            setup_sse_fixture(1_000, "admin", AuthScope::Peer, &["n:1", "n:2", "n:3"], &["doc"])
                .await;
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        wait_until_full(&rx, 1).await;
        assert_eq!(state.sse_hub.acl_subscribe_count.load(Ordering::Acquire), 1);
        seed_member(&be.inner, "human:alice", "member", "active");
        acl.set_hidden(&["n:2", "n:3"]);
        let new_epoch = state.sse_hub.bump_acl_epoch();
        let (n1, id1, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n1.as_str(), id1), ("store_event", Some(seqs[0])));
        let (n2, id2, d2) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n2.as_str(), id2), ("resync", Some(seqs[2])));
        assert_eq!(d2["reason"], "acl_changed");
        assert_eq!(d2["requested_since"], seqs[0]);
        let (ok, sub) = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .unwrap()
            .unwrap();
        assert!(ok && sub.cache.is_empty() && rx.recv().await.is_none());
        assert_eq!((sub.cursor, sub.acl_epoch), (seqs[2], new_epoch));

        // (b) Bump during filter_watch_batch (before ev1): 0 store_event frames, pre-batch cursor.
        for hide_all in [false, true] {
            let (_be, acl, state, pol, sub, seqs) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1", "n:2"], &["doc"])
                    .await;
            let pre = sub.cursor;
            if hide_all {
                acl.set_hidden(&["n:1", "n:2"]);
            }
            let (gate, entered, release) = make_gate();
            *acl.gate.lock().unwrap() = Some(("n:1".into(), gate));
            let (tx, mut rx) = mpsc::channel(4);
            let handle = spawn_sse_drain(&state, pol, sub, tx);
            entered.await.unwrap();
            let ep = state.sse_hub.bump_acl_epoch();
            release.send(()).unwrap();
            let (ok, sub) = handle.await.unwrap();
            let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
            assert_eq!((name.as_str(), id), ("resync", Some(seqs[1])), "hide_all={hide_all}");
            assert_eq!((data["reason"].as_str(), data["requested_since"].as_u64()), (Some("acl_changed"), Some(pre)));
            assert!(ok && sub.cache.is_empty() && rx.recv().await.is_none());
            assert_eq!((sub.cursor, sub.acl_epoch), (seqs[1], ep));
        }

        // (c) Single-event batch: bump after ev1 is delivered emits resync on the next drain.
        let (_be, _acl, state, pol, mut sub, seqs) =
            setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1"], &["doc"]).await;
        let (tx, mut rx) = mpsc::channel(4);
        assert!(drain_subscriber_once(&state, &pol, &[], &[], None, &mut sub, &tx).await);
        let (n1, id1, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n1.as_str(), id1), ("store_event", Some(seqs[0])));
        let ep = state.sse_hub.bump_acl_epoch();
        assert!(drain_subscriber_once(&state, &pol, &[], &[], None, &mut sub, &tx).await);
        let (n2, id2, d2) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n2.as_str(), id2), ("resync", Some(seqs[0])));
        assert_eq!((d2["reason"].as_str(), d2["requested_since"].as_u64()), (Some("acl_changed"), Some(seqs[0])));
        assert_eq!((sub.cursor, sub.acl_epoch), (seqs[0], ep));

        // (d) Single-event batch backpressured on full tx: bump while ev1 waits skips ev1 and
        // emits resync(AclChanged) with pre-batch requested_since.
        let (_be, _acl, state, pol, sub, seqs) =
            setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1"], &["doc"]).await;
        let pre = sub.cursor;
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(Ok(build_sse_frame(None, "hello", &json!({})).unwrap()))
            .unwrap();
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        tokio::time::timeout(Duration::from_secs(5), async {
            while state.sse_hub.acl_subscribe_count.load(Ordering::Acquire) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("ev1 should block on full tx and subscribe to acl_epoch");
        let ep = state.sse_hub.bump_acl_epoch();
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.0, "hello");
        let (nr, idr, dr) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((nr.as_str(), idr), ("resync", Some(seqs[0])));
        assert_eq!((dr["reason"].as_str(), dr["requested_since"].as_u64()), (Some("acl_changed"), Some(pre)));
        let (ok, sub) = handle.await.unwrap();
        assert!(ok && sub.cache.is_empty() && rx.recv().await.is_none());
        assert_eq!((sub.cursor, sub.acl_epoch), (seqs[0], ep));
    }

    #[tokio::test]
    async fn ec2_sse_wakes_and_closes_inactive_subscriber_while_backpressured() {
        use crate::auth::AuthScope;
        use fence_support::*;
        for case in ["suspended", "revoked", "expired", "downgraded"] {
            let (be, _acl, state, pol, mut sub, seqs) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1", "n:2"], &["doc"])
                    .await;
            sub.identity.expires_at_ms = Some(2_000);
            let (tx, mut rx) = mpsc::channel(1);
            let handle = spawn_sse_drain(&state, pol, sub, tx);
            wait_until_full(&rx, 1).await;
            match case {
                "suspended" => seed_member(&be.inner, "human:alice", "member", "suspended"),
                "revoked" => seed_member(&be.inner, "human:alice", "member", "revoked"),
                "expired" => be.now_override.store(2_000, Ordering::Release),
                "downgraded" => seed_member(&be.inner, "human:alice", "guest", "active"),
                _ => unreachable!(),
            }
            state.sse_hub.bump_acl_epoch();
            // Must return false WITHOUT draining ev1 from rx.
            let (ok, sub) = tokio::time::timeout(Duration::from_secs(5), handle)
                .await
                .unwrap_or_else(|_| panic!("{case}: hung waiting on full tx"))
                .unwrap();
            assert!(!ok && sub.cursor == seqs[0], "{case}: expected false at ev1");
            let (n1, id1, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
            assert_eq!((n1.as_str(), id1), ("store_event", Some(seqs[0])));
            assert!(rx.recv().await.is_none(), "{case}: neither ev2 nor resync allowed");
        }
    }

    #[tokio::test]
    async fn ec2_sse_scoped_store_races_and_ec4_fast_path() {
        use crate::auth::AuthScope;
        use fence_support::*;
        use impromptu_store::Caller;
        let mk_scoped = |expires_at_ms: i64| async move {
            let (be, acl, state, pol, mut sub, _) =
                setup_sse_fixture(1_000, "owner", AuthScope::Owner, &[], &[]).await;
            let caller = Caller::new("human:alice");
            state.store.create_scope(&caller, "proj-a", "human:alice").unwrap();
            let base = state.sse_hub.catchup(&state.store, state.server_auth.read_authorizer()).await.unwrap();
            let s1 = put_node(&be.inner, "n:1", &["doc", "scope_id:proj-a"]);
            let s2 = put_node(&be.inner, "n:2", &["doc", "scope_id:proj-a"]);
            state.sse_hub.catchup(&state.store, state.server_auth.read_authorizer()).await.unwrap();
            let secret: &[u8; 32] = &state.scope_token_secret;
            let tok = state
                .store
                .mint_scope_token(secret, "human:alice", BTreeSet::from(["proj-a".into()]), BTreeSet::new(), expires_at_ms)
                .unwrap();
            let scoped = state.store.clone().with_scope_token(secret, &tok).unwrap();
            let mut srx = state.sse_hub.subscribe_scope_epoch();
            let _ = *srx.borrow_and_update();
            sub.cursor = base.head_seq;
            sub.scoped_store = Some(scoped);
            sub.scope_epoch_rx = Some(srx);
            (be, acl, state, pol, sub, [s1, s2])
        };

        // (a) acl_epoch bumps during is_scoped_store_live_async; permit is NOT held during await.
        let (be, _acl, state, pol, sub, seqs) = mk_scoped(10_000).await;
        let (tx, mut rx) = mpsc::channel(1);
        let tx_probe = tx.clone();
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        wait_until_full(&rx, 1).await;
        let (gate, entered, release) = make_gate();
        *be.node_gate.lock().unwrap() = Some(("policy:scope:proj-a".into(), gate));
        state.sse_hub.notify_scope_epoch_change();
        let (n1, id1, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n1.as_str(), id1), ("store_event", Some(seqs[0])));
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .expect("scope epoch check must run before ev2")
            .unwrap();
        // Permit must be dropped before awaiting is_scoped_store_live_async.
        assert_eq!(tx_probe.capacity(), 1);
        drop(tx_probe);
        state.sse_hub.bump_acl_epoch();
        release.send(()).unwrap();
        assert!(handle.await.unwrap().0);
        let (n2, id2, d2) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n2.as_str(), id2), ("resync", Some(seqs[1])));
        assert_eq!(d2["requested_since"], seqs[0]);
        assert!(rx.recv().await.is_none());

        // (a2) Post-permit scope_epoch_rx change drops permit before awaiting liveness.
        let (be, _acl, state, _pol, mut sub, _seqs) = mk_scoped(10_000).await;
        let (tx, mut rx) = mpsc::channel(1);
        let tx_probe = tx.clone();
        let (gate, entered, release) = make_gate();
        *be.node_gate.lock().unwrap() = Some(("policy:scope:proj-a".into(), gate));
        let hub_cb = Arc::clone(&state.sse_hub);
        let calls = AtomicU64::new(0);
        *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
            // 1st call: pre-reserve poll_scope_fence; 2nd call: post-permit poll_scope_fence.
            if calls.fetch_add(1, Ordering::AcqRel) == 1 {
                hub_cb.notify_scope_epoch_change();
            }
        }));
        let hub = Arc::clone(&state.sse_hub);
        let handle = tokio::spawn(async move {
            let mut slot = None;
            let frame = build_sse_frame(Some(9), "store_event", &json!({})).unwrap();
            matches!(
                send_fenced_store_event(&hub, &mut sub, &mut slot, &tx, frame).await,
                FencedSend::Sent
            )
        });
        tokio::time::timeout(Duration::from_secs(5), entered).await.unwrap().unwrap();
        assert_eq!(tx_probe.capacity(), 1);
        drop(tx_probe);
        release.send(()).unwrap();
        assert!(handle.await.unwrap());
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(9));
        assert!(rx.recv().await.is_none());

        // (a3) Post-subscribe re-check catches an acl_epoch bump between pre-check and subscribe.
        let (be, _acl, state, _pol, mut sub, _seqs) = mk_scoped(10_000).await;
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(Ok(build_sse_frame(Some(1), "store_event", &json!({})).unwrap()))
            .unwrap();
        let hub_cb = Arc::clone(&state.sse_hub);
        let bumped = AtomicBool::new(false);
        *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
            if !bumped.swap(true, Ordering::AcqRel) {
                hub_cb.bump_acl_epoch();
            }
        }));
        let mut slot = None;
        let frame = build_sse_frame(Some(2), "store_event", &json!({})).unwrap();
        let res = tokio::time::timeout(
            Duration::from_secs(5),
            send_fenced_store_event(&state.sse_hub, &mut sub, &mut slot, &tx, frame),
        )
        .await
        .expect("must not hang waiting on acl_rx.changed() after pre-subscribe bump");
        assert!(matches!(res, FencedSend::AclChanged));
        assert_eq!(state.sse_hub.acl_subscribe_count.load(Ordering::Acquire), 1);
        drop(tx);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
        assert!(rx.recv().await.is_none());

        // (a4) Single-event batch where acl_epoch bumps right as ev1 finishes sending
        // still loops and emits resync(AclChanged) with requested_since == ev1.seq.
        let (be, _acl, state, pol, mut sub, seqs) = mk_scoped(10_000).await;
        sub.cursor = seqs[0];
        let hub_cb = Arc::clone(&state.sse_hub);
        let fired = AtomicBool::new(false);
        let (tx, mut rx) = mpsc::channel(1);
        let tx_obs = tx.clone();
        *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
            // Fires only inside the post-permit poll_scope_fence (permit held, capacity == 0),
            // after the pre-send acl_epoch check, so ev is sent and the post-loop check runs.
            if tx_obs.capacity() == 0 && !fired.swap(true, Ordering::AcqRel) {
                hub_cb.bump_acl_epoch();
            }
        }));
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        let (n1, id1, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n1.as_str(), id1), ("store_event", Some(seqs[1])));
        let (n2, id2, d2) = decode_event(rx.recv().await.unwrap().unwrap()).await;
        assert_eq!((n2.as_str(), id2), ("resync", Some(seqs[1])));
        assert_eq!((d2["reason"].as_str(), d2["requested_since"].as_u64()), (Some("acl_changed"), Some(seqs[1])));
        let (ok, sub) = tokio::time::timeout(Duration::from_secs(5), handle).await.unwrap().unwrap();
        assert!(ok && sub.cache.is_empty());
        assert_eq!((sub.cursor, sub.acl_epoch), (seqs[1], state.sse_hub.acl_epoch()));
        *be.on_now_ms.lock().unwrap() = None;
        assert!(rx.recv().await.is_none());

        // (b) scope_epoch_rx revoked while ev2 waits on full tx -> closes without draining ev1.
        let (_be, _acl, state, pol, sub, seqs) = mk_scoped(10_000).await;
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        wait_until_full(&rx, 1).await;
        state.store.bump_scope_epoch(&Caller::new("human:alice"), "proj-a").unwrap();
        state.sse_hub.notify_scope_epoch_change();
        let (ok, _) = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("revoked scope must wake full tx")
            .unwrap();
        assert!(!ok);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[0]));
        assert!(rx.recv().await.is_none());

        // (c) scoped_store expires while ev2 waits on tx.reserve() -> ev2 not enqueued on drain.
        let (be, _acl, state, pol, sub, seqs) = mk_scoped(5_000).await;
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        wait_until_full(&rx, 1).await;
        be.now_override.store(5_000, Ordering::Release);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[0]));
        assert!(!handle.await.unwrap().0);
        assert!(rx.recv().await.is_none());

        // (c2) dropped scope_epoch_rx sender while ev2 waits on full tx -> closes without draining.
        let (_be, _acl, state, pol, mut sub, seqs) = mk_scoped(10_000).await;
        let (scope_tx, scope_rx) = watch::channel(0u64);
        sub.scope_epoch_rx = Some(scope_rx);
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        wait_until_full(&rx, 1).await;
        drop(scope_tx);
        let (ok, _) = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("dropped scope_epoch_rx sender must wake full tx")
            .unwrap();
        assert!(!ok);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[0]));
        assert!(rx.recv().await.is_none());

        // (c3) dropped acl_epoch_rx sender while waiting on full tx -> closes without enqueueing.
        let (_be, _acl, state, _pol, mut sub, _seqs) =
            setup_sse_fixture(1_000, "member", AuthScope::Peer, &[], &[]).await;
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(Ok(build_sse_frame(Some(1), "store_event", &json!({})).unwrap()))
            .unwrap();
        let (acl_tx, acl_rx) = watch::channel(state.sse_hub.acl_epoch());
        let hub = Arc::clone(&state.sse_hub);
        let handle = tokio::spawn(async move {
            let mut slot = Some(acl_rx);
            let frame = build_sse_frame(Some(2), "store_event", &json!({})).unwrap();
            matches!(
                send_fenced_store_event(&hub, &mut sub, &mut slot, &tx, frame).await,
                FencedSend::Closed
            )
        });
        tokio::task::yield_now().await;
        drop(acl_tx);
        assert!(tokio::time::timeout(Duration::from_secs(5), handle).await.unwrap().unwrap());
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
        assert!(rx.recv().await.is_none());

        // (c4) scope expiry timer wakes full tx without receiver draining ev1.
        let (be, _acl, state, pol, sub, seqs) = mk_scoped(1_020).await;
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        wait_until_full(&rx, 1).await;
        be.now_override.store(1_020, Ordering::Release);
        let (ok, _) = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("scope expiry timer must wake full tx")
            .unwrap();
        assert!(!ok);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[0]));
        assert!(rx.recv().await.is_none());

        // (c5) scope_epoch_rx bump for a still-live scope while ev2 waits delivers ev2 once.
        let (_be, _acl, state, pol, sub, seqs) = mk_scoped(10_000).await;
        let (tx, mut rx) = mpsc::channel(1);
        let handle = spawn_sse_drain(&state, pol, sub, tx);
        wait_until_full(&rx, 1).await;
        state.sse_hub.notify_scope_epoch_change();
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[0]));
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[1]));
        assert!(tokio::time::timeout(Duration::from_secs(5), handle).await.unwrap().unwrap().0);
        assert!(rx.recv().await.is_none());

        // (d) EC4: unchanged-epoch fast path (trailing invisible, 0 member reads, 0 watch subs) + closed tx.
        let (be, acl, state, pol, mut sub, seqs) =
            setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1", "n:2", "n:3"], &["doc"])
                .await;
        acl.set_hidden(&["n:3"]);
        be.member_reads.store(0, Ordering::Release);
        let (tx, mut rx) = mpsc::channel(4);
        assert!(drain_subscriber_once(&state, &pol, &[], &[], None, &mut sub, &tx).await);
        assert_eq!(be.member_reads.load(Ordering::Acquire), 0);
        assert_eq!(state.sse_hub.acl_subscribe_count.load(Ordering::Acquire), 0);
        assert_eq!(state.sse_hub.acl_epoch_tx.receiver_count(), 0);
        assert_eq!(sub.cursor, seqs[2]);
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[0]));
        assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[1]));
        assert!(rx.try_recv().is_err());

        let (_be, _acl, state, pol, mut sub, _seqs) =
            setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1"], &["doc"]).await;
        let pre = sub.cursor;
        let (tx, rx) = mpsc::channel(4);
        drop(rx);
        assert!(!drain_subscriber_once(&state, &pol, &[], &[], None, &mut sub, &tx).await);
        assert_eq!(sub.cursor, pre);
    }
}

//! Live PostgreSQL `LISTEN/NOTIFY` push supervisor with automatic exponential-backoff reconnect
//! and post-reconnect sequence catch-up (resilient to Neon scale-to-zero idle socket drops and
//! Supabase Session Pooler connection recycling).

use crate::driver::{PgDriver, PgValue};
use crate::schema::qualify_table;
use impromptu_store::pubsub::{notify_events, PublishHub};
use impromptu_store::StoreEvent;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

const CATCHUP_BATCH_LIMIT: i64 = 512;

/// Compact JSON payload emitted via same-transaction `SELECT pg_notify($1, $2)`.
///
/// Carries only `(scope, seq)` so payloads remain far below PostgreSQL's 8,000-byte `NOTIFY`
/// limit regardless of committed batch size or event payload size; subscribers drain exact
/// committed events from `events WHERE scope = $1 AND seq > $watermark ORDER BY seq ASC`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotifyPayload {
    pub scope: String,
    pub seq: u64,
}

impl NotifyPayload {
    pub fn encode(scope: &str, seq: u64) -> Result<String, String> {
        serde_json::to_string(&Self {
            scope: scope.to_string(),
            seq,
        })
        .map_err(|e| format!("failed to encode pg_notify payload: {e}"))
    }

    pub fn decode(raw: &str) -> Option<Self> {
        serde_json::from_str(raw.trim()).ok()
    }
}

/// Observable live health counters for the background `LISTEN/NOTIFY` supervisor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListenStats {
    pub connected: bool,
    pub connects: u64,
    pub reconnects: u64,
    pub notifications_received: u64,
    pub notified_seq: u64,
}

/// Computes bounded exponential reconnect delay `min(max, base * 2^attempt)` with small
/// deterministic spread (`0..=25%`) to avoid thundering-herd wakes on scale-to-zero endpoints.
pub fn reconnect_backoff_delay(
    base: Duration,
    max: Duration,
    attempt: u32,
    spread_seed: u64,
) -> Duration {
    let base_ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX).max(1);
    let max_ms = u64::try_from(max.as_millis())
        .unwrap_or(u64::MAX)
        .max(base_ms);
    let shift = attempt.min(20);
    let exp_ms = base_ms.saturating_mul(1u64 << shift).min(max_ms);
    let quarter = exp_ms / 4;
    if quarter == 0 {
        return Duration::from_millis(exp_ms);
    }
    // SplitMix64 mixing step for deterministic, dependency-free jitter across attempts.
    let mut z =
        spread_seed.wrapping_add((u64::from(attempt) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    let jitter = z % (quarter + 1);
    Duration::from_millis(exp_ms.saturating_add(jitter).min(max_ms))
}

pub(crate) struct ListenState {
    pub(crate) driver: Arc<dyn PgDriver>,
    pub(crate) pg_schema: String,
    pub(crate) scope: String,
    pub(crate) channel: String,
    pub(crate) listen_enabled: bool,
    pub(crate) reconnect_base: Duration,
    pub(crate) reconnect_max: Duration,
    pub(crate) catchup_poll: Option<Duration>,
    pub(crate) hub: Arc<PublishHub>,
    pub(crate) shutdown: CancellationToken,
    started: AtomicBool,
    connected: AtomicBool,
    connects: AtomicU64,
    reconnects: AtomicU64,
    notifications_received: AtomicU64,
    notified_seq: AtomicU64,
    catchup_gate: AsyncMutex<()>,
}

pub(crate) struct ListenParams {
    pub(crate) pg_schema: String,
    pub(crate) scope: String,
    pub(crate) channel: String,
    pub(crate) listen_enabled: bool,
    pub(crate) reconnect_base: Duration,
    pub(crate) reconnect_max: Duration,
    pub(crate) catchup_poll: Option<Duration>,
    pub(crate) initial_seq: u64,
}

impl ListenState {
    pub(crate) fn new(driver: Arc<dyn PgDriver>, params: ListenParams) -> Self {
        Self {
            driver,
            pg_schema: params.pg_schema,
            scope: params.scope,
            channel: params.channel,
            listen_enabled: params.listen_enabled,
            reconnect_base: params.reconnect_base,
            reconnect_max: params.reconnect_max,
            catchup_poll: params.catchup_poll,
            hub: Arc::new(PublishHub::default()),
            shutdown: CancellationToken::new(),
            started: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            connects: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            notifications_received: AtomicU64::new(0),
            notified_seq: AtomicU64::new(params.initial_seq),
            catchup_gate: AsyncMutex::new(()),
        }
    }

    pub(crate) fn stats(&self) -> ListenStats {
        ListenStats {
            connected: self.connected.load(Ordering::Acquire),
            connects: self.connects.load(Ordering::Acquire),
            reconnects: self.reconnects.load(Ordering::Acquire),
            notifications_received: self.notifications_received.load(Ordering::Acquire),
            notified_seq: self.notified_seq.load(Ordering::Acquire),
        }
    }

    /// Fans out locally committed events immediately while advancing `notified_seq` monotonically
    /// only when contiguous so any interleaved remote commits are never skipped.
    pub(crate) async fn publish_local_commit(&self, events: &[StoreEvent], head_seq: u64) {
        let Some(first) = events.first() else {
            return;
        };
        let _guard = self.catchup_gate.lock().await;
        let cur = self.notified_seq.load(Ordering::Acquire);
        if head_seq <= cur {
            return;
        }
        if first.seq == cur.saturating_add(1) {
            self.notified_seq.store(head_seq, Ordering::Release);
            notify_events(&self.hub, head_seq, events);
        } else {
            // Another writer committed between `cur` and `first.seq`; drain in strict seq order.
            let _ = self.catchup_locked().await;
        }
    }

    /// Drains all committed events with `seq > notified_seq` in ascending order and pushes them to
    /// [`PublishHub`]. Safe to invoke concurrently from `NOTIFY`, post-reconnect, and manual polls.
    pub(crate) async fn catchup(&self) -> Result<u64, String> {
        let _guard = self.catchup_gate.lock().await;
        self.catchup_locked().await
    }

    async fn catchup_locked(&self) -> Result<u64, String> {
        let events_tbl = qualify_table(&self.pg_schema, "events")?;
        let sql = format!(
            "SELECT seq, kind, actor, target, payload, created_at, client_op_id \
             FROM {events_tbl} WHERE scope = $1 AND seq > $2 ORDER BY seq ASC LIMIT $3"
        );
        loop {
            let since = self.notified_seq.load(Ordering::Acquire);
            let since_i64 = i64::try_from(since).unwrap_or(i64::MAX);
            let rows = self
                .driver
                .query(
                    &sql,
                    &[
                        PgValue::text(&self.scope),
                        PgValue::int64(since_i64),
                        PgValue::int64(CATCHUP_BATCH_LIMIT),
                    ],
                )
                .await
                .map_err(String::from)?;
            if rows.is_empty() {
                return Ok(since);
            }
            let mut batch = Vec::with_capacity(rows.len());
            for row in &rows {
                batch.push(StoreEvent {
                    seq: row.get_u64(0)?,
                    kind: row.get_text(1)?,
                    actor: row.get_text(2)?,
                    target: row.get_text(3)?,
                    payload: row.get_jsonb(4)?,
                    created_at: row.get_i64(5)?,
                    client_op_id: row.get_opt_text(6)?,
                });
            }
            let last_seq = batch.last().map_or(since, |e| e.seq);
            let count = batch.len();
            self.notified_seq.store(last_seq, Ordering::Release);
            notify_events(&self.hub, last_seq, &batch);
            if (count as i64) < CATCHUP_BATCH_LIMIT {
                return Ok(last_seq);
            }
        }
    }

    /// Advances the local high-water cursor after a bulk out-of-band mirror so subsequent
    /// subscribers do not replay already-mirrored historical events from `0`.
    pub(crate) fn advance_notified_seq(&self, seq: u64) {
        self.notified_seq.fetch_max(seq, Ordering::AcqRel);
    }

    /// Spawns the background `LISTEN/NOTIFY` + catch-up supervisor once onto `handle`.
    pub(crate) fn ensure_started(self: &Arc<Self>, handle: &tokio::runtime::Handle) {
        if self.shutdown.is_cancelled() {
            return;
        }
        let has_poll = self.catchup_poll.is_some_and(|d| !d.is_zero());
        if !self.listen_enabled && !has_poll {
            return;
        }
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let state = Arc::clone(self);
        handle.spawn(async move {
            state.run_supervisor().await;
        });
    }

    async fn run_supervisor(self: Arc<Self>) {
        if !self.listen_enabled {
            self.run_poll_only().await;
            return;
        }
        let spread_seed = crate::schema::advisory_lock_key(&[&self.pg_schema, &self.scope]) as u64;
        let mut attempt: u32 = 0;
        let mut had_prior_attempt = false;

        while !self.shutdown.is_cancelled() {
            match self.driver.listen(&self.channel).await {
                Ok(mut listener) => {
                    self.connected.store(true, Ordering::Release);
                    self.connects.fetch_add(1, Ordering::AcqRel);
                    if had_prior_attempt {
                        self.reconnects.fetch_add(1, Ordering::AcqRel);
                    }
                    had_prior_attempt = true;
                    attempt = 0;

                    // Immediately drain any events committed while disconnected (or before LISTEN
                    // registration completed) so scale-to-zero drops never lose a notification.
                    if self.hub.has_subscribers() {
                        let _ = self.catchup().await;
                    }

                    let disconnected = self.pump_listener(listener.as_mut()).await;
                    self.connected.store(false, Ordering::Release);
                    if !disconnected {
                        break;
                    }
                }
                Err(_) => {
                    self.connected.store(false, Ordering::Release);
                    had_prior_attempt = true;
                }
            }

            if self.shutdown.is_cancelled() {
                break;
            }
            let delay = reconnect_backoff_delay(
                self.reconnect_base,
                self.reconnect_max,
                attempt,
                spread_seed,
            );
            attempt = attempt.saturating_add(1);
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                () = tokio::time::sleep(delay) => {}
            }
        }
        self.connected.store(false, Ordering::Release);
    }

    /// Pumps `listener` until cancelled (`false`) or disconnected (`true`).
    async fn pump_listener(&self, listener: &mut dyn crate::driver::PgListener) -> bool {
        let poll_iv = self.catchup_poll.filter(|d| !d.is_zero());
        loop {
            match poll_iv {
                Some(iv) => {
                    tokio::select! {
                        biased;
                        () = self.shutdown.cancelled() => return false,
                        res = listener.next_notification() => {
                            if !self.handle_notification(res).await {
                                return true;
                            }
                        }
                        () = tokio::time::sleep(iv) => {
                            if self.hub.has_subscribers() {
                                let _ = self.catchup().await;
                            }
                        }
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        () = self.shutdown.cancelled() => return false,
                        res = listener.next_notification() => {
                            if !self.handle_notification(res).await {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }

    async fn handle_notification(
        &self,
        res: Result<crate::driver::PgNotification, crate::driver::PgError>,
    ) -> bool {
        let Ok(note) = res else {
            return false;
        };
        self.notifications_received.fetch_add(1, Ordering::AcqRel);
        let should_catchup = match NotifyPayload::decode(&note.payload) {
            Some(p) => p.scope == self.scope && p.seq > self.notified_seq.load(Ordering::Acquire),
            // Unknown/manual NOTIFY payload on our channel: conservatively run catch-up.
            None => true,
        };
        if should_catchup && self.hub.has_subscribers() {
            let _ = self.catchup().await;
        }
        true
    }

    async fn run_poll_only(&self) {
        let Some(iv) = self.catchup_poll.filter(|d| !d.is_zero()) else {
            return;
        };
        while !self.shutdown.is_cancelled() {
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                () = tokio::time::sleep(iv) => {
                    if self.hub.has_subscribers() {
                        let _ = self.catchup().await;
                    }
                }
            }
        }
    }
}

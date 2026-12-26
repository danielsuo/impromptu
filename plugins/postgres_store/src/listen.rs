//! Live PostgreSQL `LISTEN/NOTIFY` push supervisor with `(database, channel)` multiplexing,
//! automatic exponential-backoff reconnect, bounded backoff polling, compaction-gap wakeup, and
//! post-reconnect sequence catch-up (resilient to Neon scale-to-zero idle socket drops and
//! Supabase Session Pooler connection recycling).

use crate::backend::queries::{parse_meta_u64, row_to_event};
use crate::config::{ChannelBindingMode, PostgresConfig, SslMode};
use crate::driver::{PgDriver, PgError, PgListener, PgNotification, PgValue};
use crate::schema::{advisory_lock_key, qualify_table};
use impromptu_core::lock_or_recover;
use impromptu_store::pubsub::{notify_events, PublishHub};
use impromptu_store::StoreEvent;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{watch, Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

const CATCHUP_BATCH_LIMIT: i64 = 512;
/// PostgreSQL rejects `NOTIFY` payloads of 8,000 bytes or more.
const MAX_PG_NOTIFY_PAYLOAD_BYTES: usize = 8_000;

thread_local! {
    static ACTIVE_LISTEN_MUX: RefCell<Option<Arc<ListenMux>>> = const { RefCell::new(None) };
}

/// Scopes a shared [`ListenMux`] around a synchronous backend factory invocation so custom
/// `PostgresStoreOpener::with_factory` callers multiplex `LISTEN` sockets without exposing extra
/// public constructors on `PostgresBackend`.
pub(crate) fn with_scoped_listen_mux<T>(mux: Arc<ListenMux>, f: impl FnOnce() -> T) -> T {
    struct ResetGuard(Option<Arc<ListenMux>>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            let prev = self.0.take();
            let _ = ACTIVE_LISTEN_MUX.try_with(|slot| *slot.borrow_mut() = prev);
        }
    }
    let prev = ACTIVE_LISTEN_MUX.with(|slot| slot.replace(Some(mux)));
    let _guard = ResetGuard(prev);
    f()
}

pub(crate) fn current_or_new_listen_mux() -> Arc<ListenMux> {
    ACTIVE_LISTEN_MUX
        .try_with(|slot| slot.borrow().clone())
        .ok()
        .flatten()
        .unwrap_or_else(|| Arc::new(ListenMux::default()))
}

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
        let encoded = serde_json::to_string(&Self {
            scope: scope.to_string(),
            seq,
        })
        .map_err(|e| format!("failed to encode pg_notify payload: {e}"))?;
        if encoded.len() >= MAX_PG_NOTIFY_PAYLOAD_BYTES {
            return Err(format!(
                "pg_notify payload must be < {MAX_PG_NOTIFY_PAYLOAD_BYTES} bytes (got {})",
                encoded.len()
            ));
        }
        Ok(encoded)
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

/// Canonical identity for sharing one `LISTEN` connection across scopes and schemas.
///
/// Intentionally omits `scope`, `pg_schema`, `poll_ms`, and pool-sizing fields so sibling scopes
/// share a single socket, while isolating distinct endpoints, databases, credentials, startup
/// `options`, TLS settings, and notification channels. `Debug` is omitted to avoid printing
/// `password`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ListenMuxKey {
    host: String,
    port: u16,
    user: Option<String>,
    password: Option<String>,
    dbname: Option<String>,
    options: Option<String>,
    ssl_mode: SslMode,
    ssl_root_cert: Option<PathBuf>,
    channel_binding: ChannelBindingMode,
    notify_channel: String,
}

impl ListenMuxKey {
    pub(crate) fn from_config(cfg: &PostgresConfig) -> Result<Self, String> {
        let eff = cfg.effective_listen_config()?;
        Ok(Self {
            host: eff.host,
            port: eff.port,
            user: eff.user,
            password: eff.password,
            dbname: eff.dbname,
            options: eff.options,
            ssl_mode: eff.ssl_mode,
            ssl_root_cert: eff.ssl_root_cert,
            channel_binding: eff.channel_binding,
            notify_channel: eff.notify_channel,
        })
    }

    fn spread_seed(&self) -> u64 {
        let port = self.port.to_string();
        advisory_lock_key(&[
            &self.host,
            &port,
            self.dbname.as_deref().unwrap_or(""),
            &self.notify_channel,
        ]) as u64
    }
}

/// Registry multiplexing one [`SharedListener`] per [`ListenMuxKey`] across sibling scopes opened
/// via `PostgresBackend::with_scope` or a shared `PostgresStoreOpener`.
///
/// Lock order: `ListenState::lifecycle` -> `ListenMux::entries` -> `SharedListener::members`.
#[derive(Default)]
pub(crate) struct ListenMux {
    entries: Mutex<HashMap<ListenMuxKey, Weak<SharedListener>>>,
}

struct SharedMembers {
    next_id: u64,
    closed: bool,
    scopes: HashMap<u64, Weak<ListenState>>,
    /// Keeps the host driver and Tokio runtime alive while at least one scope remains attached;
    /// taken and dropped on last detach so the spawned task never forms a runtime ref cycle.
    host_lease: Option<Arc<dyn Send + Sync>>,
}

struct SharedListener {
    driver: Arc<dyn PgDriver>,
    channel: String,
    spread_seed: u64,
    default_reconnect_base: Duration,
    default_reconnect_max: Duration,
    shutdown: CancellationToken,
    connected: AtomicBool,
    connected_tx: watch::Sender<bool>,
    connects: AtomicU64,
    reconnects: AtomicU64,
    members: Mutex<SharedMembers>,
}

struct MuxAttachment {
    mux: Arc<ListenMux>,
    key: ListenMuxKey,
    shared: Arc<SharedListener>,
    member_id: u64,
}

struct AttachOutcome {
    attachment: MuxAttachment,
    connected_rx: watch::Receiver<bool>,
    already_connected: bool,
    to_spawn: Option<Arc<SharedListener>>,
}

impl ListenMux {
    fn attach(
        self: &Arc<Self>,
        key: ListenMuxKey,
        state: &Arc<ListenState>,
        host_lease: Arc<dyn Send + Sync>,
    ) -> AttachOutcome {
        let mut entries = lock_or_recover(&self.entries);
        if let Some(existing) = entries.get(&key).and_then(Weak::upgrade) {
            let mut members = lock_or_recover(&existing.members);
            if !members.closed {
                let member_id = members.next_id;
                members.next_id = members.next_id.wrapping_add(1);
                members.scopes.insert(member_id, Arc::downgrade(state));
                let already_connected = existing.connected.load(Ordering::Acquire);
                let connected_rx = existing.connected_tx.subscribe();
                drop(members);
                return AttachOutcome {
                    attachment: MuxAttachment {
                        mux: Arc::clone(self),
                        key,
                        shared: existing,
                        member_id,
                    },
                    connected_rx,
                    already_connected,
                    to_spawn: None,
                };
            }
        }
        entries.retain(|_, w| w.strong_count() > 0);
        let (connected_tx, connected_rx) = watch::channel(false);
        let mut scopes = HashMap::new();
        scopes.insert(1, Arc::downgrade(state));
        let shared = Arc::new(SharedListener {
            driver: Arc::clone(&state.driver),
            channel: key.notify_channel.clone(),
            spread_seed: key.spread_seed(),
            default_reconnect_base: state.reconnect_base,
            default_reconnect_max: state.reconnect_max,
            shutdown: CancellationToken::new(),
            connected: AtomicBool::new(false),
            connected_tx,
            connects: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            members: Mutex::new(SharedMembers {
                next_id: 2,
                closed: false,
                scopes,
                host_lease: Some(host_lease),
            }),
        });
        entries.insert(key.clone(), Arc::downgrade(&shared));
        AttachOutcome {
            attachment: MuxAttachment {
                mux: Arc::clone(self),
                key,
                shared: Arc::clone(&shared),
                member_id: 1,
            },
            connected_rx,
            already_connected: false,
            to_spawn: Some(shared),
        }
    }
}

impl MuxAttachment {
    fn detach(self) {
        let released_lease = {
            let mut entries = lock_or_recover(&self.mux.entries);
            let mut members = lock_or_recover(&self.shared.members);
            members.scopes.remove(&self.member_id);
            members.scopes.retain(|_, w| w.strong_count() > 0);
            if members.scopes.is_empty() && !members.closed {
                members.closed = true;
                let lease = members.host_lease.take();
                drop(members);
                if entries
                    .get(&self.key)
                    .is_some_and(|w| Weak::ptr_eq(w, &Arc::downgrade(&self.shared)))
                {
                    entries.remove(&self.key);
                }
                self.shared.set_connected(false);
                self.shared.shutdown.cancel();
                lease
            } else {
                None
            }
        };
        // Drop the host runtime/driver lease strictly outside all mux locks.
        drop(released_lease);
    }
}

impl SharedListener {
    fn set_connected(&self, connected: bool) {
        self.connected.store(connected, Ordering::Release);
        self.connected_tx.send_if_modified(|cur| {
            if *cur == connected {
                false
            } else {
                *cur = connected;
                true
            }
        });
    }

    fn snapshot_members(&self) -> Vec<Arc<ListenState>> {
        let mut members = lock_or_recover(&self.members);
        let mut live = Vec::with_capacity(members.scopes.len());
        members.scopes.retain(|_, w| match w.upgrade() {
            Some(s) => {
                live.push(s);
                true
            }
            None => false,
        });
        live
    }

    fn effective_backoff_bounds(&self) -> (Duration, Duration) {
        let live = self.snapshot_members();
        if live.is_empty() {
            return (self.default_reconnect_base, self.default_reconnect_max);
        }
        let base = live
            .iter()
            .map(|m| m.reconnect_base)
            .min()
            .unwrap_or(self.default_reconnect_base);
        let max = live
            .iter()
            .map(|m| m.reconnect_max)
            .min()
            .unwrap_or(self.default_reconnect_max)
            .max(base);
        (base, max)
    }

    async fn run(self: Arc<Self>) {
        let mut attempt: u32 = 0;
        let mut had_prior_attempt = false;

        while !self.shutdown.is_cancelled() {
            let listen_res = tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                res = self.driver.listen(&self.channel) => res,
            };
            match listen_res {
                Ok(mut listener) => {
                    self.connects.fetch_add(1, Ordering::AcqRel);
                    if had_prior_attempt {
                        self.reconnects.fetch_add(1, Ordering::AcqRel);
                    }
                    had_prior_attempt = true;
                    attempt = 0;
                    self.set_connected(true);

                    // Wake every attached scope after marking connected so commits made while
                    // disconnected (or before LISTEN registration completed) are never missed.
                    for member in self.snapshot_members() {
                        member.request_catchup();
                    }

                    let disconnected = self.pump_listener(listener.as_mut()).await;
                    self.set_connected(false);
                    if !disconnected {
                        break;
                    }
                }
                Err(_) => {
                    self.set_connected(false);
                    had_prior_attempt = true;
                }
            }

            if self.shutdown.is_cancelled() {
                break;
            }
            let (base, max) = self.effective_backoff_bounds();
            let delay = reconnect_backoff_delay(base, max, attempt, self.spread_seed);
            attempt = attempt.saturating_add(1);
            // Each attached scope's worker polls `catchup()` at its own `backoff_poll` interval
            // while `connected` is false (INV-TOPO-11).
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                () = tokio::time::sleep(delay) => {}
            }
        }
        self.set_connected(false);
    }

    /// Pumps `listener` until cancelled (`false`) or disconnected (`true`).
    async fn pump_listener(&self, listener: &mut dyn PgListener) -> bool {
        loop {
            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => return false,
                res = listener.next_notification() => {
                    if !self.dispatch_notification(res) {
                        return true;
                    }
                }
            }
        }
    }

    fn dispatch_notification(&self, res: Result<PgNotification, PgError>) -> bool {
        let Ok(note) = res else {
            return false;
        };
        let decoded = NotifyPayload::decode(&note.payload);
        for member in self.snapshot_members() {
            match &decoded {
                Some(p) if p.scope == member.scope => {
                    member.notifications_received.fetch_add(1, Ordering::AcqRel);
                    if p.seq > member.notified_seq.load(Ordering::Acquire) {
                        member.request_catchup();
                    }
                }
                Some(_) => {}
                // Unknown/manual NOTIFY payload on our channel: conservatively wake all scopes.
                None => {
                    member.notifications_received.fetch_add(1, Ordering::AcqRel);
                    member.request_catchup();
                }
            }
        }
        true
    }
}

enum ListenLifecycle {
    Idle,
    Running(Option<MuxAttachment>),
    Cancelled,
}

pub(crate) struct ListenState {
    driver: Arc<dyn PgDriver>,
    pg_schema: String,
    scope: String,
    listen_enabled: bool,
    mux: Arc<ListenMux>,
    mux_key: Option<ListenMuxKey>,
    reconnect_base: Duration,
    reconnect_max: Duration,
    catchup_poll: Option<Duration>,
    backoff_poll: Option<Duration>,
    pub(crate) hub: Arc<PublishHub>,
    shutdown: CancellationToken,
    lifecycle: Mutex<ListenLifecycle>,
    wake: Notify,
    catchup_pending: AtomicBool,
    last_connects: AtomicU64,
    last_reconnects: AtomicU64,
    notifications_received: AtomicU64,
    notified_seq: AtomicU64,
    catchup_gate: AsyncMutex<()>,
}

impl Drop for ListenState {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(crate) struct ListenParams {
    pub(crate) pg_schema: String,
    pub(crate) scope: String,
    pub(crate) listen_enabled: bool,
    pub(crate) mux: Arc<ListenMux>,
    pub(crate) mux_key: Option<ListenMuxKey>,
    pub(crate) reconnect_base: Duration,
    pub(crate) reconnect_max: Duration,
    pub(crate) catchup_poll: Option<Duration>,
    pub(crate) backoff_poll: Option<Duration>,
    pub(crate) initial_seq: u64,
}

impl ListenState {
    pub(crate) fn new(driver: Arc<dyn PgDriver>, params: ListenParams) -> Self {
        Self {
            driver,
            pg_schema: params.pg_schema,
            scope: params.scope,
            listen_enabled: params.listen_enabled,
            mux: params.mux,
            mux_key: params.mux_key,
            reconnect_base: params.reconnect_base,
            reconnect_max: params.reconnect_max,
            catchup_poll: params.catchup_poll,
            backoff_poll: params.backoff_poll,
            hub: Arc::new(PublishHub::default()),
            shutdown: CancellationToken::new(),
            lifecycle: Mutex::new(ListenLifecycle::Idle),
            wake: Notify::new(),
            catchup_pending: AtomicBool::new(false),
            last_connects: AtomicU64::new(0),
            last_reconnects: AtomicU64::new(0),
            notifications_received: AtomicU64::new(0),
            notified_seq: AtomicU64::new(params.initial_seq),
            catchup_gate: AsyncMutex::new(()),
        }
    }

    pub(crate) fn stats(&self) -> ListenStats {
        let (connected, connects, reconnects) = {
            let guard = lock_or_recover(&self.lifecycle);
            match &*guard {
                ListenLifecycle::Running(Some(att)) => (
                    !self.shutdown.is_cancelled() && att.shared.connected.load(Ordering::Acquire),
                    att.shared.connects.load(Ordering::Acquire),
                    att.shared.reconnects.load(Ordering::Acquire),
                ),
                ListenLifecycle::Idle
                | ListenLifecycle::Running(None)
                | ListenLifecycle::Cancelled => (
                    false,
                    self.last_connects.load(Ordering::Acquire),
                    self.last_reconnects.load(Ordering::Acquire),
                ),
            }
        };
        ListenStats {
            connected,
            connects,
            reconnects,
            notifications_received: self.notifications_received.load(Ordering::Acquire),
            notified_seq: self.notified_seq.load(Ordering::Acquire),
        }
    }

    fn request_catchup(&self) {
        self.catchup_pending.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    /// Cancels only this scope's worker and detaches it from any shared `LISTEN` socket, stopping
    /// the shared listener only when this was the last attached scope.
    pub(crate) fn cancel(&self) {
        self.shutdown.cancel();
        let attachment = {
            let mut guard = lock_or_recover(&self.lifecycle);
            match std::mem::replace(&mut *guard, ListenLifecycle::Cancelled) {
                ListenLifecycle::Running(Some(att)) => {
                    self.last_connects.store(
                        att.shared.connects.load(Ordering::Acquire),
                        Ordering::Release,
                    );
                    self.last_reconnects.store(
                        att.shared.reconnects.load(Ordering::Acquire),
                        Ordering::Release,
                    );
                    Some(att)
                }
                _ => None,
            }
        };
        self.wake.notify_one();
        if let Some(att) = attachment {
            att.detach();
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
            self.notified_seq.fetch_max(head_seq, Ordering::AcqRel);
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

    async fn read_events_floor_seq(&self, meta_tbl: &str) -> Result<u64, String> {
        let sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
        let rows = self
            .driver
            .query(
                &sql,
                &[
                    PgValue::text(&self.scope),
                    PgValue::text("events_floor_seq"),
                ],
            )
            .await
            .map_err(String::from)?;
        let raw = rows.first().map(|r| r.get_text(0)).transpose()?;
        Ok(parse_meta_u64(raw, 0))
    }

    async fn catchup_locked(&self) -> Result<u64, String> {
        let events_tbl = qualify_table(&self.pg_schema, "events")?;
        let meta_tbl = qualify_table(&self.pg_schema, "store_meta")?;
        let sql = format!(
            "SELECT seq, kind, actor, target, payload, created_at, client_op_id \
             FROM {events_tbl} WHERE scope = $1 AND seq > $2 ORDER BY seq ASC LIMIT $3"
        );
        let mut rechecked_after_floor = false;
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
                let floor = self.read_events_floor_seq(&meta_tbl).await?;
                if floor > since {
                    let prev = self.notified_seq.fetch_max(floor, Ordering::AcqRel);
                    if floor > prev {
                        self.hub.notify(floor, &BTreeSet::new(), true);
                    }
                    if !rechecked_after_floor {
                        rechecked_after_floor = true;
                        continue;
                    }
                    return Ok(floor.max(prev));
                }
                return Ok(since);
            }
            let mut batch = Vec::with_capacity(rows.len());
            for row in &rows {
                batch.push(row_to_event(row)?);
            }
            let first_seq = batch.first().map_or(since, |e| e.seq);
            let last_seq = batch.last().map_or(since, |e| e.seq);
            let count = batch.len();
            self.notified_seq.fetch_max(last_seq, Ordering::AcqRel);
            notify_events(&self.hub, last_seq, &batch);
            if first_seq > since.saturating_add(1) {
                // Events in (since, first_seq) were pruned before drain; wake filtered and
                // handle-scoped subscribers conservatively so they observe the compaction gap.
                self.hub.notify(last_seq, &BTreeSet::new(), true);
            }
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

    /// Attaches to the shared `LISTEN` socket (when enabled) and spawns this scope's wake/poll
    /// worker once onto `handle`.
    pub(crate) fn ensure_started(
        self: &Arc<Self>,
        handle: &tokio::runtime::Handle,
        host_lease: &Arc<dyn Send + Sync>,
    ) {
        if self.shutdown.is_cancelled() {
            return;
        }
        let has_poll = self.catchup_poll.is_some_and(|d| !d.is_zero());
        if !self.listen_enabled && !has_poll {
            return;
        }
        let (connected_rx, already_connected, to_spawn) = {
            let mut guard = lock_or_recover(&self.lifecycle);
            if !matches!(*guard, ListenLifecycle::Idle) || self.shutdown.is_cancelled() {
                return;
            }
            if let (true, Some(key)) = (self.listen_enabled, self.mux_key.clone()) {
                let outcome = self.mux.attach(key, self, Arc::clone(host_lease));
                *guard = ListenLifecycle::Running(Some(outcome.attachment));
                (
                    Some(outcome.connected_rx),
                    outcome.already_connected,
                    outcome.to_spawn,
                )
            } else {
                *guard = ListenLifecycle::Running(None);
                (None, false, None)
            }
        };
        if let Some(shared) = to_spawn {
            handle.spawn(async move {
                shared.run().await;
            });
        }
        if already_connected {
            self.request_catchup();
        }
        let state = Arc::clone(self);
        handle.spawn(async move {
            state.run_worker(connected_rx).await;
        });
    }

    async fn catchup_if_subscribed(&self) -> bool {
        if !self.hub.has_subscribers() {
            return true;
        }
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => false,
            _ = self.catchup() => true,
        }
    }

    async fn run_worker(self: Arc<Self>, mut connected_rx: Option<watch::Receiver<bool>>) {
        while !self.shutdown.is_cancelled() {
            if self.catchup_pending.swap(false, Ordering::AcqRel) {
                if !self.catchup_if_subscribed().await {
                    break;
                }
                continue;
            }
            let connected = connected_rx
                .as_mut()
                .is_some_and(|rx| *rx.borrow_and_update());
            let poll_iv = if connected || !self.listen_enabled {
                self.catchup_poll
            } else {
                self.backoff_poll
            }
            .filter(|d| !d.is_zero());

            let notified = self.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.catchup_pending.load(Ordering::Acquire) {
                continue;
            }

            tokio::select! {
                biased;
                () = self.shutdown.cancelled() => break,
                () = &mut notified => {}
                still_open = wait_connected_change(&mut connected_rx) => {
                    if !still_open {
                        connected_rx = None;
                    }
                }
                () = sleep_opt(poll_iv) => {
                    if !self.catchup_if_subscribed().await {
                        break;
                    }
                }
            }
        }
    }
}

async fn wait_connected_change(rx: &mut Option<watch::Receiver<bool>>) -> bool {
    match rx {
        Some(r) => r.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

async fn sleep_opt(iv: Option<Duration>) {
    match iv {
        Some(d) => tokio::time::sleep(d).await,
        None => std::future::pending().await,
    }
}

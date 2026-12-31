//! Store event-stream watcher ([`StoreWatcher`]), filter matching, and [`StoreWatcherHooks`].

use crate::adapter::{
    caller_for_store_ctx, is_remote_store_origin, trusted_principal, trusted_store_entry,
    try_resolve_store_profile, StoreProfile, DEFAULT_STORE_ALIAS, TRUSTED_STORES,
    TRUSTED_TURN_STORE,
};
use crate::backend::{
    extend_unique, is_human_principal, opt_trimmed,
    resolve_store_members_caller_auth_with_revocation, Caller, CommitProvenance, Handle,
    StoreEvent, StoreEventKind,
};
use crate::policy::owned_agent_namespace_owner;
use crate::store::Store;
use impromptu_core::{Context, Event, EventQueue, Func, Input, Output};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub use impromptu_core::state::{
    build_mid_turn_preview_event, build_wake_origin, build_wake_origin_for_profile,
    event_inline_tags, event_node_ids, format_system_reminder_preview,
    has_matching_event_between_backend, matches_urgent_kind, read_wake_origin,
    scan_watch_events_backend, stamp_wake_origin, truncate_preview_chars, urgent_targets_principal,
    watch_since_backend, watch_since_with_tags_backend, BackendNodeTagLookup, BackendWatchScan,
    ControlEventPredicate, StoreWatchFilter, TagPredicate, UrgentEventPredicate, WakeOrigin,
    WakeOriginContext, WakeProvenance, DEFAULT_STORE_EVENT_KIND, MAX_PREVIEW_CHARS,
    META_WAKE_ORIGIN_KEY, STEER_EVENT_KIND,
};

pub(crate) fn push_u(out: &mut Vec<String>, raw: &str) {
    extend_unique(out, opt_trimmed(Some(raw)));
}

pub trait StoreWatcherHooks: Send + Sync {
    fn cursor_get(&self, store: &Store, principal: &str) -> Result<Option<u64>, String>;
    fn cursor_set(&self, store: &Store, principal: &str, seq: u64) -> Result<(), String>;
    /// Advances the watch cursor to `seq`, passing the sequence numbers of any turn-triggering
    /// events (`payload.turn == true`) emitted in the same batch (empty for quiet-gap checkpoints,
    /// shutdown flushes, and non-turn/control/urgent-only batches).
    ///
    /// Defaults to calling [`Self::cursor_set`] immediately; turn-driven hooks may override this
    /// to defer persisting past `emitted_turn_seqs` until their turns finish.
    fn cursor_advance(
        &self,
        store: &Store,
        principal: &str,
        seq: u64,
        _emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        self.cursor_set(store, principal, seq)
    }
    fn on_heartbeat(&self, store: &Store, principal: &str, interval_ms: i64);
}

pub type TurnActivePredicate = Arc<dyn Fn() -> bool + Send + Sync>;
/// Table-agnostic callback resolving canonical node tags for a `node_id`.
pub type NodeTagLookup = Arc<dyn Fn(&Store, &str) -> Result<Vec<String>, String> + Send + Sync>;

#[derive(Clone, Default)]
struct ActiveTurnPartition {
    store_alias: Option<String>,
    partition_key: Option<String>,
}

#[derive(Clone, Default)]
struct WatcherTurnTracker(Arc<Mutex<BTreeMap<String, ActiveTurnPartition>>>);

impl WatcherTurnTracker {
    fn set_active(&self, key: &str, active: bool, part: ActiveTurnPartition) {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if active {
            guard.insert(key.to_string(), part);
        } else {
            guard.remove(key);
        }
    }

    fn is_active_for(&self, key: &str, store_alias: Option<&str>, primary: bool) -> bool {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.get(key) else {
            return false;
        };
        if active.partition_key.is_some() {
            return false;
        }
        match (active.store_alias.as_deref(), store_alias) {
            (Some(a), Some(b)) => !a.is_empty() && a == b,
            (Some(a), None) => a == DEFAULT_STORE_ALIAS,
            (None, Some(_)) => primary,
            (None, None) => true,
        }
    }
}

fn ensure_turn_tracker(ctx: &mut Context) -> WatcherTurnTracker {
    if let Some(existing) = ctx.extensions.get::<WatcherTurnTracker>() {
        return (*existing).clone();
    }
    let tracker = WatcherTurnTracker::default();
    ctx.extensions.insert(tracker.clone());
    let tr = tracker.clone();
    ctx.func(impromptu_core::annotate_contract(
        Func::on(
            "store_watcher.turn_tracker",
            ["turn.start", "turn.parked", "turn.resumed", "turn.done"],
            move |inp: Input, _| {
                let (key, part) = inp
                    .ctx
                    .as_ref()
                    .map(|c| {
                        let t = impromptu_core::tool::ContextToolExt::trusted(c.as_ref());
                        let k = opt_trimmed(t.get("spawn_id").and_then(Value::as_str))
                            .unwrap_or_default();
                        let part = if let Some(ts) =
                            t.get(TRUSTED_TURN_STORE).filter(|v| !v.is_null())
                        {
                            ActiveTurnPartition {
                                store_alias: Some(
                                    opt_trimmed(ts.get("origin_alias").and_then(Value::as_str))
                                        .unwrap_or_default(),
                                ),
                                partition_key: opt_trimmed(
                                    ts.get("partition_key").and_then(Value::as_str),
                                ),
                            }
                        } else {
                            ActiveTurnPartition {
                                store_alias: opt_trimmed(
                                    inp.event.payload.get("store_alias").and_then(Value::as_str),
                                ),
                                partition_key: None,
                            }
                        };
                        (k, part)
                    })
                    .unwrap_or_default();
                let active = matches!(inp.event.kind.as_str(), "turn.start" | "turn.resumed");
                tr.set_active(&key, active, part);
                async { Ok(Output::default()) }
            },
        ),
        "Track active (non-parked) turn state per agent and store alias so StoreWatcher delivers same-store mid-turn events as bounded steer previews without cross-store steer bleed.",
        &[],
        &[],
        &[],
        &[],
    ));
    tracker
}

fn def_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreWatcherConfig {
    pub caller: Caller,
    pub filter: StoreWatchFilter,
    pub since_seq: Option<u64>,
    #[serde(default = "def_true")]
    pub turn: bool,
    #[serde(skip)]
    pub hooks: Option<Arc<dyn StoreWatcherHooks>>,
}

impl Default for StoreWatcherConfig {
    fn default() -> Self {
        Self {
            caller: Caller::default(),
            filter: StoreWatchFilter::default(),
            since_seq: None,
            turn: true,
            hooks: None,
        }
    }
}

impl fmt::Debug for StoreWatcherConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreWatcherConfig")
            .field("caller", &self.caller)
            .field("filter", &self.filter)
            .field("since_seq", &self.since_seq)
            .field("turn", &self.turn)
            .field("hooks", &self.hooks.as_ref().map(|_| ".."))
            .finish()
    }
}

pub(crate) fn watcher_enabled_fields(
    w: bool,
    t: &[String],
    k: &[String],
    m: &[String],
    tags: &TagPredicate,
) -> bool {
    w || !t.is_empty() || !k.is_empty() || !m.is_empty() || !tags.is_empty()
}

pub(crate) fn effective_targets_for(
    principal: Option<&str>,
    role: Option<&str>,
    enabled: bool,
    watch_targets: &[String],
) -> Vec<String> {
    let (mut out, role_t) = (Vec::new(), opt_trimmed(role));
    let p = opt_trimmed(principal);
    if p.is_some() || role_t.is_some() || enabled {
        push_u(&mut out, &p.unwrap_or_else(|| "agent".into()));
    }
    if let Some(r) = role_t.as_deref() {
        push_u(&mut out, r);
    }
    for t in watch_targets {
        push_u(&mut out, t);
    }
    out
}

pub(crate) fn build_watcher_config(att: &crate::adapter::StoreAttachment) -> StoreWatcherConfig {
    let caller = att.caller();
    let scoped = att.watch_targets.is_empty()
        && (!att.watch_kinds.is_empty()
            || !att.watch_mentions.is_empty()
            || !att.watch_tags.is_empty());
    let filter = StoreWatchFilter {
        targets: if scoped {
            vec![]
        } else {
            att.effective_watch_targets()
        },
        kinds: att.watch_kinds.clone(),
        mentions: att.watch_mentions.clone(),
        tags: att.watch_tags.clone(),
        exclude_actor: att.exclude_self.then(|| caller.principal.clone()),
        ..Default::default()
    };
    StoreWatcherConfig {
        caller,
        filter,
        since_seq: att.since_seq,
        turn: att.turn.unwrap_or(true),
        hooks: None,
    }
}

pub(crate) fn targets_principal(target: &str, principal: &str) -> bool {
    let (t, p) = (target.trim(), principal.trim());
    !p.is_empty()
        && (t == p
            || t.strip_prefix("agent:") == Some(p)
            || p.strip_prefix("agent:") == Some(t))
}

pub fn watch_since(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    since: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    watch_since_with_tags(st, caller, f, None, since)
}

pub fn watch_since_with_tags(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    tag_lookup: Option<&NodeTagLookup>,
    since: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    watch_since_with_control(st, caller, f, tag_lookup, since, |ev| f.is_control_event(ev))
}

fn is_self_node_put(ev: &StoreEvent, principal: &str) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        && targets_principal(&ev.actor, principal)
        && targets_principal(&ev.target, principal)
}

#[derive(Clone, Copy)]
struct WatchBounds {
    since: u64,
    until_inclusive: Option<u64>,
}

/// Returns `true` if any non-self-`node.put` Store event in `(since, until_inclusive]` matches `f`
/// or `is_control` for `caller`, stopping as soon as `until_inclusive` is passed.
pub fn has_matching_event_between(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    since: u64,
    until_inclusive: u64,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<bool, String> {
    has_matching_event_between_backend(
        st.backend().as_ref(),
        caller,
        f,
        since,
        until_inclusive,
        is_control,
    )
}

type WatchScan = BackendWatchScan;

fn watch_since_with_control(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    tag_lookup: Option<&NodeTagLookup>,
    since: u64,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<(Vec<StoreEvent>, u64), String> {
    let scan = watch_since_with_control_bounded(
        st,
        caller,
        f,
        tag_lookup,
        WatchBounds { since, until_inclusive: None },
        is_control,
    )?;
    Ok((scan.events, scan.cursor))
}

fn watch_since_with_control_bounded(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    tag_lookup: Option<&NodeTagLookup>,
    bounds: WatchBounds,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<WatchScan, String> {
    let adapted: Option<BackendNodeTagLookup> = tag_lookup.map(|lookup| {
        let lookup = Arc::clone(lookup);
        let store = st.clone();
        let cb: BackendNodeTagLookup = Arc::new(move |_backend, nid| lookup(&store, nid));
        cb
    });
    scan_watch_events_backend(
        st.backend().as_ref(),
        caller,
        f,
        adapted.as_ref(),
        bounds.since,
        bounds.until_inclusive,
        is_control,
    )
}

struct EventDispatchOpts<'a> {
    urgent: bool,
    is_control: bool,
    turn: bool,
    mid_turn: bool,
    event_kind: &'a str,
    store_alias: Option<&'a str>,
    primary: bool,
    origin: WakeOrigin,
}

fn event_to_imp(ev: &StoreEvent, opts: EventDispatchOpts<'_>) -> (Event, bool) {
    let EventDispatchOpts {
        urgent,
        is_control,
        turn,
        mid_turn,
        event_kind,
        store_alias,
        primary,
        origin,
    } = opts;
    let alias = opt_trimmed(store_alias);
    // Only primary watchers may emit preempting `interrupt` events; non-primary urgent events
    // keep `origin.urgent = true` and flow as same-partition `steer` (when `mid_turn`) or
    // turn-triggering `store.event` so they can never preempt another store's turn via
    // `race_preempt` (including across turn-boundary TOCTOU) or drop past an advanced cursor.
    if primary && urgent && !is_control {
        let d = ev
            .payload
            .as_str()
            .map_or_else(|| ev.payload.to_string(), str::to_string);
        let pid = format!("{}:{}", ev.kind, ev.target);
        let r =
            opt_trimmed(ev.payload["reason"].as_str()).unwrap_or_else(|| format!("store:{pid}"));
        let mut pl = json!({ "reason": r, "detail": d, "author": ev.actor, "seq": ev.seq, "post_id": pid, "kind": ev.kind, "target": ev.target, "payload": ev.payload });
        if let Some(ref a) = alias {
            pl["store"] = json!(a);
            pl["store_alias"] = json!(a);
            pl["source"] = json!(format!("store:{a}:{}", ev.target));
        }
        return (stamp_wake_origin(Event::new("interrupt", pl), &origin), true);
    }
    if mid_turn && turn && !is_control {
        return (
            stamp_wake_origin(build_mid_turn_preview_event(ev, alias.as_deref()), &origin),
            true,
        );
    }
    let d = ev
        .payload
        .as_str()
        .map_or_else(|| ev.payload.to_string(), str::to_string);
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
    let mut pl = json!({ "source": source, "text": text, "turn": turn && !is_control, "seq": ev.seq, "kind": ev.kind, "actor": ev.actor, "target": ev.target, "payload": ev.payload });
    if let Some(ref a) = alias {
        pl["store"] = json!(a);
        pl["store_alias"] = json!(a);
    }
    (stamp_wake_origin(Event::new(event_kind, pl), &origin), false)
}

#[derive(Clone)]
pub struct StoreWatcher {
    pub store: Store,
    pub cfg: StoreWatcherConfig,
    pub heartbeat_interval: Duration,
    pub store_alias: Option<String>,
    primary: bool,
    origin_remote: Option<bool>,
    profile: Option<StoreProfile>,
    store_uid: Option<String>,
    error_backoff_base: Duration,
    error_backoff_max: Duration,
    degraded: Arc<AtomicBool>,
    event_kind: String,
    urgent_predicate: Option<UrgentEventPredicate>,
    control_predicate: Option<ControlEventPredicate>,
    turn_active: Option<TurnActivePredicate>,
    tag_lookup: Option<NodeTagLookup>,
}

const SHUTDOWN_CURSOR_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone)]
struct CatchUpState {
    cursor: Option<u64>,
    persisted: Option<u64>,
    boot: Option<u64>,
    store_uid: String,
    profile: Option<StoreProfile>,
}

struct CatchUpTick {
    events: Vec<(Event, bool)>,
    state: CatchUpState,
    disconnected: bool,
    had_error: bool,
}

impl CatchUpTick {
    fn ok(events: Vec<(Event, bool)>, state: CatchUpState) -> Self {
        Self { events, state, disconnected: false, had_error: false }
    }

    fn err(state: CatchUpState, disconnected: bool) -> Self {
        Self { events: Vec::new(), state, disconnected, had_error: true }
    }
}

impl StoreWatcher {
    pub fn new(store: Store, cfg: StoreWatcherConfig) -> Self {
        Self {
            store,
            cfg,
            heartbeat_interval: Duration::from_secs(30),
            store_alias: None,
            primary: true,
            origin_remote: None,
            profile: None,
            store_uid: None,
            error_backoff_base: Duration::from_millis(50),
            error_backoff_max: Duration::from_secs(5),
            degraded: Arc::new(AtomicBool::new(false)),
            event_kind: DEFAULT_STORE_EVENT_KIND.into(),
            urgent_predicate: None,
            control_predicate: None,
            turn_active: None,
            tag_lookup: None,
        }
    }
    pub fn with_tags(mut self, tags: TagPredicate) -> Self {
        self.cfg.filter.tags = tags;
        self
    }
    pub fn with_tag_lookup(mut self, lookup: NodeTagLookup) -> Self {
        self.tag_lookup = Some(lookup);
        self
    }
    pub fn with_turn(mut self, turn: bool) -> Self {
        self.cfg.turn = turn;
        self
    }
    pub fn with_event_kind(mut self, kind: impl Into<String>) -> Self {
        if let Some(k) = opt_trimmed(Some(&kind.into())) {
            self.event_kind = k;
        }
        self
    }
    pub fn with_urgent_predicate(
        mut self,
        pred: impl Fn(&StoreEvent, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.urgent_predicate = Some(Arc::new(pred));
        self
    }
    pub fn with_control_predicate(
        mut self,
        pred: impl Fn(&StoreEvent) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.control_predicate = Some(Arc::new(pred));
        self
    }
    pub fn with_alias(mut self, alias: impl Into<String>) -> Self {
        self.store_alias = opt_trimmed(Some(&alias.into()));
        self
    }
    pub fn with_primary(mut self, primary: bool) -> Self {
        self.primary = primary;
        self
    }
    pub fn with_remote(mut self, remote: bool) -> Self {
        self.origin_remote = Some(remote);
        self
    }
    pub fn with_profile(mut self, profile: StoreProfile) -> Self {
        self.profile = Some(profile);
        self
    }
    pub fn with_store_uid(mut self, uid: impl Into<String>) -> Self {
        self.store_uid = opt_trimmed(Some(&uid.into()));
        self
    }
    pub fn with_error_backoff(mut self, base: Duration, max: Duration) -> Self {
        self.error_backoff_base = base.max(Duration::from_millis(1));
        self.error_backoff_max = max.max(self.error_backoff_base);
        self
    }
    pub fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::Acquire)
    }
    pub fn with_turn_active(self, flag: Arc<AtomicBool>) -> Self {
        self.with_turn_active_predicate(move || flag.load(Ordering::Acquire))
    }
    pub fn with_turn_active_predicate(
        mut self,
        pred: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.turn_active = Some(Arc::new(pred));
        self
    }
    fn is_turn_active(&self) -> bool {
        self.turn_active.as_ref().is_some_and(|f| f())
    }
    pub fn subscription_handles(&self) -> Option<Vec<Handle>> {
        if !self.cfg.filter.tags.is_empty() {
            return None;
        }
        self.cfg.filter.subscribed_handles()
    }
    fn is_non_primary_attached(&self) -> bool {
        self.store_alias.is_some() && !self.primary
    }
    fn open_subscription(&self) -> Result<crate::pubsub::StoreSubscription, String> {
        self.subscription_handles()
            .map_or_else(|| self.store.subscribe_all(), |h| self.store.subscribe(&h))
    }
    fn emit_disconnect_shutdown(&self, sink: &EventQueue, stop: &CancellationToken) {
        if !stop.is_cancelled() && self.store_alias.is_none() {
            sink.push(
                Event::new("shutdown", serde_json::json!({ "reason": "store_disconnected" }))
                    .with_priority(1),
            );
        }
    }
    async fn wait_error_backoff(
        &self,
        err_backoff: &mut Duration,
        stop: &CancellationToken,
    ) -> bool {
        self.degraded.store(true, Ordering::Release);
        let delay = *err_backoff;
        *err_backoff = err_backoff.saturating_mul(2).min(self.error_backoff_max);
        tokio::select! {
            biased;
            _ = stop.cancelled() => false,
            _ = tokio::time::sleep(delay) => true,
        }
    }
    pub async fn run(self, sink: EventQueue, stop: CancellationToken) {
        let origin_remote =
            self.origin_remote.unwrap_or_else(|| is_remote_store_origin(&self.store));
        let mut sub_opt = None;
        let mut initial_boot = None;
        // Sample `boot` synchronously before the first yield/worker-thread spawn for local primary
        // watchers so urgent/control events emitted immediately after startup are never mistaken
        // for pre-boot events. Non-primary and remote watchers defer `head_seq` to the blocking
        // worker so a hung attachment never blocks the async executor or starves sibling stores.
        if !self.is_non_primary_attached() && !origin_remote {
            match self.open_subscription() {
                Ok(sub) => sub_opt = Some(sub),
                Err(e) => {
                    eprintln!("[store-watcher] subscribe: {e}");
                    self.degraded.store(true, Ordering::Release);
                    return;
                }
            }
            initial_boot = self.store.head_seq().ok();
        }
        let mut st = CatchUpState {
            cursor: self.cfg.since_seq,
            persisted: None,
            boot: initial_boot,
            store_uid: self.store_uid.clone().unwrap_or_default(),
            profile: None,
        };
        let ms = self.heartbeat_interval.as_millis().max(1) as i64;
        let mut hb = tokio::time::interval(self.heartbeat_interval);
        hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        hb.tick().await;
        let mut last_hb = tokio::time::Instant::now();
        let mut worker = WatcherBlockingWorker::new();
        let mut err_backoff = self.error_backoff_base;
        let mut sub_backoff = self.error_backoff_base;
        loop {
            if sub_opt.is_none() {
                match self.open_subscription() {
                    Ok(sub) => sub_opt = Some(sub),
                    Err(e) => {
                        eprintln!("[store-watcher] subscribe: {e}");
                        if self.is_non_primary_attached() {
                            if !self.wait_error_backoff(&mut err_backoff, &stop).await {
                                return;
                            }
                            continue;
                        }
                        self.degraded.store(true, Ordering::Release);
                        return;
                    }
                }
            }
            let w = self.clone();
            let st_in = st.clone();
            let stop_in = stop.clone();
            let tick = worker
                .run(&stop, move || w.catch_up_tick(st_in, origin_remote, &stop_in))
                .await;
            if let Some(tick) = tick {
                st = tick.state;
                if !tick.events.is_empty() {
                    sink.push_all(
                        tick.events
                            .into_iter()
                            .map(|(ev, u)| if u { ev.with_priority(1) } else { ev }),
                    );
                }
                if stop.is_cancelled() {
                    self.flush_cursor_on_shutdown(st.cursor, st.persisted).await;
                    return;
                }
                if tick.disconnected {
                    if self.is_non_primary_attached() {
                        sub_opt = None;
                        if !self.wait_error_backoff(&mut err_backoff, &stop).await {
                            return;
                        }
                        continue;
                    }
                    self.degraded.store(true, Ordering::Release);
                    self.emit_disconnect_shutdown(&sink, &stop);
                    return;
                }
                if tick.had_error {
                    if !self.wait_error_backoff(&mut err_backoff, &stop).await {
                        return;
                    }
                    continue;
                }
                self.degraded.store(false, Ordering::Release);
                err_backoff = self.error_backoff_base;
            } else if stop.is_cancelled() {
                self.flush_cursor_on_shutdown(st.cursor, st.persisted).await;
                return;
            } else {
                if !self.wait_error_backoff(&mut err_backoff, &stop).await {
                    return;
                }
                continue;
            }
            if last_hb.elapsed() >= self.heartbeat_interval {
                last_hb = tokio::time::Instant::now();
                hb.reset();
                if let Some(hooks) = &self.cfg.hooks {
                    let (h, s, p) =
                        (Arc::clone(hooks), self.store.clone(), self.cfg.caller.principal.clone());
                    let _ = worker.run(&stop, move || h.on_heartbeat(&s, &p, ms)).await;
                }
            }
            let sub = sub_opt.as_mut().expect("subscription initialized above");
            if std::iter::from_fn(|| sub.try_recv())
                .any(|n| st.cursor.is_none_or(|c| n.head_seq > c))
            {
                continue;
            }
            tokio::select! {
                biased; _ = stop.cancelled() => {
                    self.flush_cursor_on_shutdown(st.cursor, st.persisted).await;
                    return;
                }
                _ = hb.tick() => {
                    last_hb = tokio::time::Instant::now();
                    if let Some(hooks) = &self.cfg.hooks {
                        let (h, s, p) = (Arc::clone(hooks), self.store.clone(), self.cfg.caller.principal.clone());
                        let _ = worker.run(&stop, move || h.on_heartbeat(&s, &p, ms)).await;
                    }
                }
                n = sub.recv() => if n.is_none() {
                    if self.is_non_primary_attached() {
                        sub_opt = None;
                        if !self.wait_error_backoff(&mut sub_backoff, &stop).await {
                            return;
                        }
                        continue;
                    }
                    self.degraded.store(true, Ordering::Release);
                    self.emit_disconnect_shutdown(&sink, &stop);
                    return;
                } else {
                    sub_backoff = self.error_backoff_base;
                }
            }
        }
    }
    pub fn register_source(&self, ctx: &mut Context) {
        let tracker =
            (self.cfg.turn && self.turn_active.is_none()).then(|| ensure_turn_tracker(ctx));
        let base = self.clone();
        ctx.source_with_ctx(move |ac, sink, stop| {
            let trusted = impromptu_core::tool::ContextToolExt::trusted(ac);
            let t = trusted.as_ref();
            let mut w = base.clone();
            let sid = opt_trimmed(t.get("spawn_id").and_then(Value::as_str));
            let store_entry = trusted_store_entry(t, base.store_alias.as_deref());
            if let Some(entry) = store_entry {
                if let Some(pri) = entry.get("primary").and_then(Value::as_bool) {
                    w.primary = pri;
                }
                if let Some(rem) = entry.get("remote").and_then(Value::as_bool) {
                    w.origin_remote = Some(rem);
                }
                if let Some(raw_prof) = entry.get("profile").filter(|v| !v.is_null()) {
                    let parsed = raw_prof
                        .as_str()
                        .and_then(StoreProfile::parse)
                        .unwrap_or(StoreProfile::Shared);
                    w.profile = match (w.profile, parsed) {
                        (Some(StoreProfile::Shared), _) | (_, StoreProfile::Shared) => {
                            Some(StoreProfile::Shared)
                        }
                        _ => Some(StoreProfile::Personal),
                    };
                }
                if w.store_uid.is_none() {
                    w.store_uid = opt_trimmed(entry.get("store_uid").and_then(Value::as_str));
                }
            }
            if let Some(ref tr) = tracker {
                let tr = tr.clone();
                let key = sid.clone().unwrap_or_default();
                let alias_for_pred = base.store_alias.clone();
                let pri_for_pred = w.primary;
                w.turn_active = Some(Arc::new(move || {
                    tr.is_active_for(&key, alias_for_pred.as_deref(), pri_for_pred)
                }));
            }
            let has_multi = t
                .get(TRUSTED_STORES)
                .and_then(Value::as_object)
                .is_some_and(|m| !m.is_empty());
            let has_t = if let Some(entry) = store_entry {
                opt_trimmed(entry.get("principal").and_then(Value::as_str)).is_some()
            } else if has_multi {
                false
            } else {
                trusted_principal(t).is_some()
            };
            w.cfg.caller = caller_for_store_ctx(
                t,
                base.store_alias.as_deref(),
                sid.as_deref(),
                &base.cfg.caller,
            );
            if has_t || sid.is_some() {
                let (p, wf) = (w.cfg.caller.principal.clone(), &mut w.cfg.filter);
                wf.exclude_actor = wf.exclude_actor.as_ref().map(|_| p.clone());
                let r = if !has_t {
                    None
                } else if let Some(entry) = store_entry {
                    opt_trimmed(entry.get("role").and_then(Value::as_str))
                } else {
                    opt_trimmed(t.get("role").and_then(Value::as_str))
                };
                if !wf.targets.is_empty() && !wf.targets.iter().any(|x| x == "*") {
                    let widened = if !has_t {
                        effective_targets_for(Some(&p), r.as_deref(), true, &wf.targets)
                    } else {
                        let mut xs = wf.targets.clone();
                        for (pfx, raw) in [("agent", Some(p.as_str())), ("role", r.as_deref())] {
                            if let Some(v) = opt_trimmed(raw) {
                                if Handle::parse(&v).is_ok() {
                                    push_u(&mut xs, &v);
                                } else {
                                    push_u(&mut xs, &format!("{pfx}:{v}"));
                                }
                            }
                        }
                        xs
                    };
                    wf.targets = widened;
                }
                if !has_t && !wf.mentions.is_empty() {
                    let mention = p.strip_prefix("agent:").unwrap_or(&p);
                    wf.mentions = vec![format!("@{mention}")];
                }
            }
            async move { w.run(sink, stop).await }
        });
    }
    fn resolve_is_control(&self, ev: &StoreEvent) -> bool {
        self.control_predicate
            .as_ref()
            .map_or_else(|| self.cfg.filter.is_control_event(ev), |f| f(ev))
    }
    fn is_disconnected_err(err: &str) -> bool {
        err.contains("rpc writer closed")
            || err.contains("store rpc driver closed")
            || err.contains("store rpc driver dropped")
            || err.contains("rpc peer closed")
    }
    async fn flush_cursor_on_shutdown(&self, cur: Option<u64>, persisted_cur: Option<u64>) {
        let Some(h) = &self.cfg.hooks else {
            return;
        };
        if self.is_degraded() {
            return;
        }
        let p = self.cfg.caller.principal.clone();
        let h = Arc::clone(h);
        let w = self.clone();
        struct FlushCancelGuard(Arc<AtomicBool>);
        impl Drop for FlushCancelGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let timed_out = Arc::new(AtomicBool::new(false));
        let timed_out_bg = Arc::clone(&timed_out);
        let _cancel_guard = FlushCancelGuard(timed_out);
        let fut = tokio::task::spawn_blocking(move || {
            if timed_out_bg.load(Ordering::Acquire) {
                return;
            }
            let cur_seq = match cur.or(w.cfg.since_seq) {
                Some(c) => c,
                None => match h.cursor_get(&w.store, &p) {
                    Ok(got) => got.unwrap_or(0),
                    Err(_) => return,
                },
            };
            let persisted = persisted_cur.unwrap_or(cur_seq);
            let safe_seq = match watch_since_with_control(
                &w.store,
                &w.cfg.caller,
                &w.cfg.filter,
                w.tag_lookup.as_ref(),
                cur_seq,
                |ev| w.resolve_is_control(ev),
            ) {
                Ok((evs, next)) => {
                    let first_match = evs.iter().find(|ev| !is_self_node_put(ev, &p));
                    match first_match {
                        Some(ev) => ev.seq.saturating_sub(1).max(cur_seq),
                        None => next.max(cur_seq),
                    }
                }
                Err(_) => cur_seq,
            };
            if timed_out_bg.load(Ordering::Acquire) {
                return;
            }
            if safe_seq.saturating_sub(persisted) >= 64 {
                let Ok(latest_opt) = h.cursor_get(&w.store, &p) else {
                    return;
                };
                let latest = latest_opt.unwrap_or(0);
                if safe_seq > latest && !timed_out_bg.load(Ordering::Acquire) {
                    let _ = h.cursor_advance(&w.store, &p, safe_seq, &[]);
                }
            }
        });
        let _ = tokio::time::timeout(SHUTDOWN_CURSOR_FLUSH_TIMEOUT, fut).await;
    }

    fn resolve_tick_profile(&self, st: &mut CatchUpState, origin_remote: bool) -> StoreProfile {
        if let Some(cached) = st.profile {
            return cached;
        }
        match try_resolve_store_profile(
            &self.store,
            self.primary,
            origin_remote,
            None,
            self.profile,
        ) {
            Ok(prof) => {
                st.profile = Some(prof);
                prof
            }
            Err(err) => {
                eprintln!(
                    "[store-watcher] failed to resolve store profile (defaulting to shared): {err}"
                );
                StoreProfile::Shared
            }
        }
    }

    fn clamp_shared_member_provenance(
        &self,
        ev: &StoreEvent,
        origin: &mut WakeOrigin,
        auth_cache: &mut BTreeMap<String, Option<CommitProvenance>>,
    ) {
        if origin.provenance == WakeProvenance::UntrustedData
            || ev.payload.get("provenance").is_some_and(|v| !v.is_null())
        {
            return;
        }
        let init = origin.initiating_principal.trim();
        if !is_human_principal(init) && owned_agent_namespace_owner(init).is_none() {
            return;
        }
        let ceil = match auth_cache.get(init).copied() {
            Some(cached) => cached,
            None => {
                let resolved = match resolve_store_members_caller_auth_with_revocation(
                    self.store.backend().as_ref(),
                    init,
                ) {
                    Ok(None) => None,
                    Ok(Some(auth)) => {
                        Some(auth.provenance.unwrap_or(CommitProvenance::UntrustedData))
                    }
                    Err(_) => Some(CommitProvenance::UntrustedData),
                };
                auth_cache.insert(init.to_string(), resolved);
                resolved
            }
        };
        if let Some(c) = ceil {
            origin.provenance = origin.provenance.clamp_down(c);
        }
    }

    fn catch_up_tick(
        &self,
        mut st: CatchUpState,
        origin_remote: bool,
        stop: &CancellationToken,
    ) -> CatchUpTick {
        if stop.is_cancelled() {
            return CatchUpTick::ok(Vec::new(), st);
        }
        let p = &self.cfg.caller.principal;
        let had_prior_cursor = st.cursor.is_some();
        let mut cur = match st.cursor {
            Some(c) => c,
            None => match self.cfg.since_seq {
                Some(s) => {
                    st.persisted.get_or_insert(s);
                    s
                }
                None => match self.cfg.hooks.as_ref() {
                    Some(h) => match h.cursor_get(&self.store, p) {
                        Ok(got) => {
                            let loaded = got.unwrap_or(0);
                            st.persisted.get_or_insert(loaded);
                            loaded
                        }
                        Err(e) => {
                            eprintln!("[store-watcher] cursor_get: {e}");
                            return CatchUpTick::err(st, Self::is_disconnected_err(&e));
                        }
                    },
                    None => {
                        st.persisted.get_or_insert(0);
                        0
                    }
                },
            },
        };
        st.cursor = Some(cur);
        if stop.is_cancelled() {
            return CatchUpTick::ok(Vec::new(), st);
        }
        let boot = match st.boot {
            Some(b) => b,
            None => match self.store.head_seq() {
                Ok(h) => {
                    st.boot = Some(h);
                    h
                }
                Err(e) => {
                    eprintln!("[store-watcher] head_seq: {e}");
                    return CatchUpTick::err(st, Self::is_disconnected_err(&e));
                }
            },
        };
        if stop.is_cancelled() {
            return CatchUpTick::ok(Vec::new(), st);
        }
        let WatchScan { events: mut evs, cursor: next, mut profile_dirty } =
            match watch_since_with_control_bounded(
                &self.store,
                &self.cfg.caller,
                &self.cfg.filter,
                self.tag_lookup.as_ref(),
                WatchBounds { since: cur, until_inclusive: None },
                |ev| self.resolve_is_control(ev),
            ) {
                Ok(ok) => ok,
                Err(e) => {
                    eprintln!("[store-watcher] catch_up: {e}");
                    return CatchUpTick::err(st, Self::is_disconnected_err(&e));
                }
            };
        // Only consult the persisted cursor after scanning finds matching events (or right before
        // a 5k quiet-gap checkpoint) so idle poll ticks perform zero extra DB/RPC reads.
        if had_prior_cursor
            && self.cfg.since_seq.is_none()
            && (!evs.is_empty() || next.saturating_sub(st.persisted.unwrap_or(cur)) >= 5_000)
        {
            if let Some(ext) = self
                .cfg
                .hooks
                .as_ref()
                .and_then(|h| h.cursor_get(&self.store, p).ok().flatten())
            {
                if ext > cur {
                    if ext > next {
                        profile_dirty = true;
                    }
                    evs.retain(|ev| ev.seq > ext);
                    cur = ext;
                    st.cursor = Some(ext);
                    st.persisted = Some(st.persisted.unwrap_or(0).max(ext));
                }
            }
        }
        if profile_dirty && st.profile == Some(StoreProfile::Personal) {
            st.profile = None;
        }
        if st.store_uid.is_empty() && !stop.is_cancelled() {
            if let Ok(meta) = self.store.sync_meta() {
                st.store_uid = meta.store_uid;
            }
        }
        if stop.is_cancelled() {
            return CatchUpTick::ok(Vec::new(), st);
        }
        let has_external_match = evs.iter().any(|ev| !is_self_node_put(ev, p));
        let unmatched_gap = next.saturating_sub(st.persisted.unwrap_or(cur));
        let mid_turn = self.is_turn_active();
        let mut tick_profile: Option<StoreProfile> = None;
        let mut auth_cache: BTreeMap<String, Option<CommitProvenance>> = BTreeMap::new();
        let out: Vec<(Event, bool)> = evs
            .into_iter()
            .filter_map(|ev| {
                let is_control = self.resolve_is_control(&ev);
                let (u, urgent_targeted) = if is_control || !self.cfg.turn {
                    (false, true)
                } else if let Some(pred) = &self.urgent_predicate {
                    let hit = pred(&ev, p);
                    (hit, hit)
                } else {
                    let hit = self.cfg.filter.is_urgent_event(&ev);
                    let ok = !hit || urgent_targets_principal(&ev, p);
                    (hit, ok)
                };
                let skip = (u && !urgent_targeted)
                    || (ev.seq <= boot && (is_control || (self.primary && u)));
                (!skip).then(|| {
                    let profile = *tick_profile
                        .get_or_insert_with(|| self.resolve_tick_profile(&mut st, origin_remote));
                    let mut origin = build_wake_origin_for_profile(
                        &ev,
                        WakeOriginContext {
                            store_alias: self.store_alias.as_deref(),
                            store_uid: &st.store_uid,
                            recipient_principal: p,
                            primary: self.primary,
                            origin_remote,
                            profile,
                        },
                        u,
                    );
                    if !profile.is_personal() {
                        self.clamp_shared_member_provenance(&ev, &mut origin, &mut auth_cache);
                    }
                    event_to_imp(
                        &ev,
                        EventDispatchOpts {
                            urgent: u,
                            is_control,
                            turn: self.cfg.turn,
                            mid_turn,
                            event_kind: &self.event_kind,
                            store_alias: self.store_alias.as_deref(),
                            primary: self.primary,
                            origin,
                        },
                    )
                })
            })
            .collect();
        if stop.is_cancelled() {
            return CatchUpTick::ok(Vec::new(), st);
        }
        if (has_external_match && next > cur) || unmatched_gap >= 5_000 {
            if let Some(h) = &self.cfg.hooks {
                let emitted_turn_seqs: Vec<u64> = out
                    .iter()
                    .filter(|(e, _)| e.payload.get("turn").and_then(Value::as_bool) == Some(true))
                    .filter_map(|(e, _)| e.payload.get("seq")?.as_u64())
                    .collect();
                if h.cursor_advance(&self.store, p, next, &emitted_turn_seqs).is_ok() {
                    st.persisted = Some(next);
                }
            }
        }
        st.cursor = Some(next.max(cur));
        CatchUpTick::ok(out, st)
    }
}

type BlockingJob = Box<dyn FnOnce() + Send>;
type WorkerSpawner =
    Box<dyn Fn(std::sync::mpsc::Receiver<BlockingJob>) -> std::io::Result<()> + Send>;

struct WatcherBlockingWorker {
    tx: Option<std::sync::mpsc::SyncSender<BlockingJob>>,
    spawner: WorkerSpawner,
}

impl WatcherBlockingWorker {
    fn new() -> Self {
        Self::with_spawner(Box::new(|rx| {
            std::thread::Builder::new()
                .name("store-watcher-io".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        job();
                    }
                })
                .map(|_| ())
        }))
    }

    fn with_spawner(spawner: WorkerSpawner) -> Self {
        Self { tx: None, spawner }
    }

    async fn run<T: Send + 'static>(
        &mut self,
        stop: &CancellationToken,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        if self.tx.is_none() {
            let (tx, rx) = std::sync::mpsc::sync_channel::<BlockingJob>(8);
            match (self.spawner)(rx) {
                Ok(()) => self.tx = Some(tx),
                Err(err) => {
                    eprintln!(
                        "[store-watcher] worker thread unavailable ({err}); running blocking op inline"
                    );
                    return (!stop.is_cancelled()).then(f);
                }
            }
        }
        let (res_tx, res_rx) = tokio::sync::oneshot::channel::<T>();
        let job: BlockingJob = Box::new(move || {
            let _ = res_tx.send(f());
        });
        if let Some(tx) = self.tx.as_ref() {
            if let Err(std::sync::mpsc::SendError(unsent)) = tx.send(job) {
                self.tx = None;
                if stop.is_cancelled() {
                    return None;
                }
                unsent();
                return res_rx.await.ok();
            }
        }
        tokio::select! {
            biased;
            _ = stop.cancelled() => None,
            res = res_rx => {
                if res.is_err() {
                    self.tx = None;
                }
                res.ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(flavor = "current_thread")]
    async fn blocking_worker_reuses_single_thread_and_survives_eagain() {
        let stop = CancellationToken::new();
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let sc = Arc::clone(&spawn_count);
        let mut worker = WatcherBlockingWorker::with_spawner(Box::new(move |rx| {
            sc.fetch_add(1, Ordering::SeqCst);
            std::thread::Builder::new()
                .name("test-watcher-io".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        job();
                    }
                })
                .map(|_| ())
        }));
        let mut seen_threads = HashSet::new();
        for _ in 0..10 {
            let tid = worker
                .run(&stop, || std::thread::current().id())
                .await
                .unwrap();
            seen_threads.insert(tid);
        }
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
        assert_eq!(seen_threads.len(), 1);
        assert_ne!(
            seen_threads.into_iter().next().unwrap(),
            std::thread::current().id()
        );

        // Simulated EAGAIN (os error 11) must fall back without panicking.
        let mut eagain_worker = WatcherBlockingWorker::with_spawner(Box::new(|_rx| {
            Err(std::io::Error::from_raw_os_error(11))
        }));
        let ran = eagain_worker.run(&stop, || 42usize).await;
        assert_eq!(ran, Some(42));
    }

    #[test]
    fn watch_since_streams_batches_across_5000_event_boundary() {
        use crate::backend::CommitOp;
        use serde_json::json;

        let st = crate::in_memory_store();
        let caller = Caller::new("tester");
        // Emit 5105 events in batches so we cross the 5000-row batch boundary.
        let mut ops = Vec::with_capacity(5105);
        for i in 0..5105 {
            let target = if i == 10 || i == 5090 { "agent:w1" } else { "agent:other" };
            ops.push(CommitOp::EmitEvent {
                kind: "msg".into(),
                actor: "tester".into(),
                target: target.into(),
                payload: json!({ "idx": i }),
            });
        }
        st.commit(&[], &ops).unwrap();

        let head = st.head_seq().unwrap();
        assert!(head >= 5105);

        // Empty filter returns head_seq() directly without returning events.
        let (empty_evs, empty_seq) =
            watch_since_with_control(&st, &caller, &StoreWatchFilter::default(), None, 0, |_| false)
                .unwrap();
        assert!(empty_evs.is_empty());
        assert_eq!(empty_seq, head);

        // Filtered scan streams across batches and returns only the 2 matching events.
        let filter = StoreWatchFilter {
            targets: vec!["agent:w1".into()],
            ..Default::default()
        };
        let (matched, next_seq) =
            watch_since_with_control(&st, &caller, &filter, None, 0, |_| false).unwrap();
        assert_eq!(matched.len(), 2);
        assert_eq!(matched[0].payload["idx"], json!(10));
        assert_eq!(matched[1].payload["idx"], json!(5090));
        assert_eq!(next_seq, head);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn heartbeat_fires_during_continuous_event_bursts() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TestHbHooks(Arc<AtomicUsize>);
        impl StoreWatcherHooks for TestHbHooks {
            fn cursor_get(&self, _store: &Store, _principal: &str) -> Result<Option<u64>, String> {
                Ok(None)
            }
            fn cursor_set(&self, _store: &Store, _principal: &str, _seq: u64) -> Result<(), String> {
                Ok(())
            }
            fn on_heartbeat(&self, _store: &Store, _principal: &str, _interval_ms: i64) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let st = crate::in_memory_store();
        let beats = Arc::new(AtomicUsize::new(0));
        let mut watcher = StoreWatcher::new(
            st.clone(),
            StoreWatcherConfig {
                caller: Caller::new("lead"),
                hooks: Some(Arc::new(TestHbHooks(Arc::clone(&beats)))),
                ..StoreWatcherConfig::default()
            },
        );
        watcher.heartbeat_interval = Duration::from_millis(25);

        let queue = EventQueue::default();
        let stop = CancellationToken::new();

        let emitter_st = st.clone();
        let emitter_stop = stop.clone();
        let emitter = tokio::spawn(async move {
            let mut idx = 0u64;
            while !emitter_stop.is_cancelled() {
                idx += 1;
                let _ = emitter_st.emit_event(
                    &Caller::new("worker-x"),
                    "burst",
                    "board:general",
                    Some(serde_json::json!({ "idx": idx })),
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });

        let stop_watch = stop.clone();
        let watcher_task = tokio::spawn(async move {
            watcher.run(queue, stop_watch).await;
        });

        tokio::time::sleep(Duration::from_millis(160)).await;
        stop.cancel();
        let _ = emitter.await;
        let _ = watcher_task.await;
        assert!(
            beats.load(Ordering::SeqCst) >= 3,
            "expected >= 3 heartbeats during continuous event stream, got {}",
            beats.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn m1_3g_seq_gap_marks_profile_dirty_after_until_inclusive_and_clears_cached_personal() {
        let st = crate::in_memory_store();
        let alice = Caller::new("human:alice");
        let caller = Caller::new("lead");
        let filter = StoreWatchFilter {
            targets: vec!["agent:lead".into()],
            kinds: vec!["msg".into()],
            ..Default::default()
        };
        let scan = |since, until_inclusive| {
            watch_since_with_control_bounded(
                &st,
                &caller,
                &filter,
                None,
                WatchBounds { since, until_inclusive },
                |_| false,
            )
            .unwrap()
        };

        for i in 1..=6 {
            st.emit_event(&alice, "noise", "agent:lead", Some(json!({ "i": i }))).unwrap();
        }
        // Contiguous 0 -> 1 and boot-at-head h -> h + 1 stay clean.
        let s01 = scan(0, Some(1));
        assert_eq!((s01.cursor, s01.profile_dirty), (1, false));
        let s56 = scan(5, None);
        assert_eq!((s56.cursor, s56.profile_dirty), (6, false));

        // Prune 1..=5 so only seq = 6 remains: stopping at until_inclusive = 5 does not dirty,
        // while crossing 0 -> 6 marks profile_dirty and clears cached Personal (not sticky Shared).
        assert_eq!(st.prune_events_through(5).unwrap(), 5);
        let bounded = scan(0, Some(5));
        assert_eq!((bounded.cursor, bounded.profile_dirty), (0, false));
        let gapped = scan(0, Some(6));
        assert_eq!((gapped.cursor, gapped.profile_dirty), (6, true));

        let w = StoreWatcher::new(
            st,
            StoreWatcherConfig { caller, filter, ..Default::default() },
        );
        let stop = CancellationToken::new();
        let mk_state = |profile| CatchUpState {
            cursor: Some(0),
            persisted: Some(0),
            boot: Some(0),
            store_uid: "11111111111111111111111111111111".into(),
            profile: Some(profile),
        };
        let pri = w.catch_up_tick(mk_state(StoreProfile::Personal), false, &stop);
        assert!(pri.events.is_empty());
        assert_eq!((pri.state.cursor, pri.state.profile), (Some(6), None));
        let sh = w.catch_up_tick(mk_state(StoreProfile::Shared), false, &stop);
        assert_eq!((sh.state.cursor, sh.state.profile), (Some(6), Some(StoreProfile::Shared)));
    }

    #[test]
    fn watch_bounded_respects_until_inclusive_and_invisible_gap() {
        let sess = crate::StoreSessionAuth::for_principal(crate::StoreServerAuth::unarmed(), "agent:w1").unwrap();
        let raw = crate::in_memory_store();
        let ev1 = raw.emit_event(&Caller::new("human:alice"), "msg", "agent:w1", None).unwrap();
        raw.emit_event(&Caller::new("agent:w2"), "msg", "node:gone-priv", Some(json!({"visibility": "private", "owner": "agent:w2"}))).unwrap();
        raw.emit_event(&Caller::new("human:alice"), "msg", "agent:w1", Some(json!({"after": true}))).unwrap();
        let f = StoreWatchFilter { targets: vec!["agent:w1".into()], ..Default::default() };
        let scan = watch_since_with_control_bounded(&sess.scoped_store(raw), &Caller::new("agent:w1"), &f, None, WatchBounds { since: 0, until_inclusive: Some(ev1.seq + 1) }, |_| false).unwrap();
        assert_eq!((scan.events.len(), scan.cursor, scan.profile_dirty), (1, ev1.seq + 1, true));
    }
}

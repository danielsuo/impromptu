//! Distributed single-leader `lease:store:after_loop` coordinator, sequential `.after` tailer,
//! and shared post-commit provenance resolution for replayed/tailed `StoreEvent`s.

use super::{
    has_after_subscribers, AfterBatch, CommitCallMeta, RootCascade, StoreHooks,
    EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_APPLY,
};
use crate::backend::{
    epoch_now_ms, generate_store_uid, is_human_principal,
    resolve_store_members_caller_auth_with_revocation, Caller, CommitAuthResolver,
    CommitCallerAuth, CommitError, CommitOp, CommitProvenance, CommitResult, Precondition,
    StoreBackend, StoreEvent, StoreRead, StoreReadResult, AFTER_LOOP_LEASE_KEY, LEASE_NODE_TAG,
    STORE_MEMBERS_TABLE, STORE_PRINCIPAL,
};
use crate::policy::{owned_agent_namespace_owner, STORE_META_NODE_ID};
use crate::pubsub::StoreSubscription;
use crate::rpc_backend::block_in_place_if_multi_thread;
use impromptu_core::{matches_event, Context};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Default server-clock TTL for `lease:store:after_loop` (15 s, renewed at `TTL / 3` = 5 s).
pub const DEFAULT_AFTER_LOOP_LEASE_TTL_MS: i64 = 15_000;
/// Default poll-fallback interval for the distributed `.after` leader tailer and standby retry.
pub const DEFAULT_AFTER_LOOP_POLL_INTERVAL: Duration = Duration::from_millis(250);

const AFTER_LOOP_PAGE_LIMIT: usize = 500;
const MAX_LEASE_CAS_ATTEMPTS: usize = 3;
const MAX_TRACKED_CASCADE_DEPTHS: usize = 4096;
const LEASE_RELEASE_TIMEOUT: Duration = Duration::from_secs(2);
const EVENT_CRON_TICK: &str = "cron.tick";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeldLease {
    pub version: u64,
    pub fencing_token: u64,
    pub expires_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LeaseFenceCheck {
    /// Still held at the same `version` (so a `PreconditionFailed` came from a domain precondition).
    Unchanged,
    /// Renewed by this same `(boot_id, fencing_token)` at a newer `version`; safe to retry once.
    Renewed(HeldLease),
    /// Lost, released, expired, or unreadable; caller must abort the fenced batch.
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenewState {
    Fresh(HeldLease),
    Due,
    Inactive,
}

/// Per-commit `lease:store:after_loop` fence carried on `CommitCallMeta` so `commit_async`
/// attaches `Precondition::NodeVersion` right before `backend.commit` (after `.before` hooks)
/// and reports fence loss unambiguously without matching error strings.
#[derive(Clone)]
pub(super) struct LeaseFenceGuard {
    pub token: u64,
    pub lost: Arc<AtomicBool>,
}

impl LeaseFenceGuard {
    pub(super) fn mark_lost(guard: Option<&Self>) -> CommitError {
        if let Some(g) = guard {
            g.lost.store(true, Ordering::Release);
        }
        CommitError::PreconditionFailed(format!("lost lease fence on '{AFTER_LOOP_LEASE_KEY}'"))
    }
}

pub(super) struct DistributedAfterLoop {
    boot_id: String,
    ttl_ms: i64,
    poll_interval: Duration,
    cancel: CancellationToken,
    wake: Notify,
    started: AtomicBool,
    shutdown_attached: AtomicBool,
    tail_lock: tokio::sync::Mutex<()>,
    lease_io_lock: Mutex<()>,
    held: Mutex<Option<HeldLease>>,
    foreign_expires_at_ms: AtomicI64,
    last_drained_seq: AtomicU64,
    cascade_depths: Mutex<BTreeMap<u64, u32>>,
}

fn fresh_boot_id() -> String {
    static FALLBACK: AtomicU64 = AtomicU64::new(1);
    let suffix = generate_store_uid().unwrap_or_else(|_| {
        format!(
            "{:016x}{:016x}",
            epoch_now_ms() as u64,
            FALLBACK.fetch_add(1, Ordering::Relaxed)
        )
    });
    format!("boot_{suffix}")
}

fn lease_body(
    boot_id: &str,
    fencing_token: u64,
    acquired_at_ms: i64,
    expires_at_ms: i64,
    ttl_ms: i64,
) -> Value {
    json!({
        "holder_principal": STORE_PRINCIPAL,
        "holder_boot_id": boot_id,
        "fencing_token": fencing_token,
        "acquired_at_ms": acquired_at_ms,
        "expires_at_ms": expires_at_ms,
        "ttl_ms": ttl_ms,
    })
}

fn read_lease_node(
    backend: &dyn StoreBackend,
) -> Result<Option<crate::backend::Node>, String> {
    match backend.read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.to_string() })? {
        StoreReadResult::Node(Some(n)) if !n.deleted => Ok(Some(n)),
        StoreReadResult::Node(_) => Ok(None),
        other => Err(format!("unexpected Node result for '{AFTER_LOOP_LEASE_KEY}': {other:?}")),
    }
}

fn parse_active_lease_for_boot(
    node: &crate::backend::Node,
    boot_id: &str,
    now_ms: i64,
) -> Option<(HeldLease, i64)> {
    if !node.tags.iter().any(|t| t == LEASE_NODE_TAG)
        || node.tags.iter().any(|t| t == "status:completed")
    {
        return None;
    }
    let obj = node.body.as_object()?;
    if obj.get("holder_principal").and_then(Value::as_str).map(str::trim) != Some(STORE_PRINCIPAL) {
        return None;
    }
    if obj.get("holder_boot_id").and_then(Value::as_str) != Some(boot_id) {
        return None;
    }
    let fencing_token = obj.get("fencing_token").and_then(Value::as_u64).filter(|&t| t >= 1)?;
    let expires_at_ms = obj.get("expires_at_ms").and_then(Value::as_i64)?;
    if expires_at_ms <= 0 || now_ms >= expires_at_ms {
        return None;
    }
    let acquired_at_ms = obj.get("acquired_at_ms").and_then(Value::as_i64).unwrap_or(now_ms);
    Some((HeldLease { version: node.version, fencing_token, expires_at_ms }, acquired_at_ms))
}

fn lease_write_op(existing: Option<&crate::backend::Node>, body: Value) -> CommitOp {
    if existing.is_some_and(|n| n.tags.iter().any(|t| t == LEASE_NODE_TAG)) {
        CommitOp::PatchNode {
            id: AFTER_LOOP_LEASE_KEY.to_string(),
            patch: body,
            actor: STORE_PRINCIPAL.to_string(),
        }
    } else {
        CommitOp::PutNode {
            id: Some(AFTER_LOOP_LEASE_KEY.to_string()),
            tags: vec![LEASE_NODE_TAG.to_string()],
            owner: STORE_PRINCIPAL.to_string(),
            body,
        }
    }
}

pub(super) fn is_after_loop_lease_event(ev: &StoreEvent) -> bool {
    let target = ev.target.strip_prefix("node:").unwrap_or(&ev.target);
    ev.kind.starts_with("node.")
        && (target == AFTER_LOOP_LEASE_KEY
            || ev.payload.get("id").and_then(Value::as_str) == Some(AFTER_LOOP_LEASE_KEY))
}

pub(super) fn has_cron_subscribers(ctx: &Context) -> bool {
    ctx.funcs.iter().any(|f| matches_event(&f.on, EVENT_CRON_TICK))
}

pub(super) fn has_leader_subscribers(ctx: &Context) -> bool {
    ctx.funcs
        .iter()
        .any(|f| matches_event(&f.on, EVENT_STORE_COMMIT_AFTER) || matches_event(&f.on, EVENT_CRON_TICK))
}

pub(super) fn with_lease_precondition(pre: &[Precondition], version: u64) -> Vec<Precondition> {
    let lease_pre = Precondition::NodeVersion {
        id: AFTER_LOOP_LEASE_KEY.to_string(),
        expected: version,
    };
    let mut out = Vec::with_capacity(pre.len() + 1);
    out.extend_from_slice(pre);
    if !out.contains(&lease_pre) {
        out.push(lease_pre);
    }
    out
}

impl DistributedAfterLoop {
    pub(super) fn new(cancel: CancellationToken) -> Self {
        Self {
            boot_id: fresh_boot_id(),
            ttl_ms: DEFAULT_AFTER_LOOP_LEASE_TTL_MS,
            poll_interval: DEFAULT_AFTER_LOOP_POLL_INTERVAL,
            cancel,
            wake: Notify::new(),
            started: AtomicBool::new(false),
            shutdown_attached: AtomicBool::new(false),
            tail_lock: tokio::sync::Mutex::new(()),
            lease_io_lock: Mutex::new(()),
            held: Mutex::new(None),
            foreign_expires_at_ms: AtomicI64::new(0),
            last_drained_seq: AtomicU64::new(0),
            cascade_depths: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn boot_id(&self) -> &str {
        &self.boot_id
    }

    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    pub(super) fn wake_on_commit(&self, now_ms: i64) {
        if self.held_lease().is_some()
            || now_ms >= self.foreign_expires_at_ms.load(Ordering::Acquire)
        {
            self.wake.notify_one();
        }
    }

    pub(super) fn held_lease(&self) -> Option<HeldLease> {
        *self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn clear_held(&self, only_token: Option<u64>) {
        let mut guard = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if only_token.is_none_or(|tok| guard.is_some_and(|h| h.fencing_token == tok)) {
            *guard = None;
            self.last_drained_seq.store(0, Ordering::Release);
        }
    }

    fn set_held(&self, next: HeldLease) {
        self.foreign_expires_at_ms.store(0, Ordering::Release);
        let mut guard = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if guard.map(|h| h.fencing_token) != Some(next.fencing_token) {
            self.last_drained_seq.store(0, Ordering::Release);
        }
        *guard = Some(next);
    }

    fn needs_renew(&self, held: HeldLease, now_ms: i64) -> bool {
        let renew_interval = (self.ttl_ms / 3).max(1);
        let renew_at = held.expires_at_ms.saturating_sub(self.ttl_ms.saturating_sub(renew_interval));
        now_ms >= renew_at
    }

    fn fresh_held(&self, now_ms: i64) -> Option<HeldLease> {
        self.held_lease()
            .filter(|&held| now_ms < held.expires_at_ms && !self.needs_renew(held, now_ms))
    }

    fn renew_state(&self, now_ms: i64, fencing_token: u64) -> RenewState {
        if self.cancel.is_cancelled() {
            return RenewState::Inactive;
        }
        let mut guard = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let Some(held) = *guard else {
            return RenewState::Inactive;
        };
        if held.fencing_token != fencing_token {
            return RenewState::Inactive;
        }
        if now_ms >= held.expires_at_ms {
            *guard = None;
            self.last_drained_seq.store(0, Ordering::Release);
            return RenewState::Inactive;
        }
        if self.needs_renew(held, now_ms) {
            RenewState::Due
        } else {
            RenewState::Fresh(held)
        }
    }

    fn update_held_if_active(&self, next: HeldLease) -> Option<HeldLease> {
        let mut guard = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if self.cancel.is_cancelled() {
            return None;
        }
        match *guard {
            Some(prev) if prev.fencing_token == next.fencing_token => {
                if next.version >= prev.version {
                    *guard = Some(next);
                    Some(next)
                } else {
                    Some(prev)
                }
            }
            _ => None,
        }
    }

    pub(super) fn active_fence_for_token(
        &self,
        backend: &dyn StoreBackend,
        fencing_token: u64,
    ) -> Option<HeldLease> {
        self.renew_lease_only(backend, fencing_token).ok().flatten()
    }

    /// Extends `lease:store:after_loop` strictly while `now < expires_at_ms` and still held by
    /// this `(boot_id, fencing_token)`. Performs zero DB I/O unless renewal is due, and never
    /// re-acquires a new fencing token after expiry.
    pub(super) fn renew_lease_only(
        &self,
        backend: &dyn StoreBackend,
        fencing_token: u64,
    ) -> Result<Option<HeldLease>, String> {
        if self.cancel.is_cancelled() {
            return Ok(None);
        }
        match self.renew_state(backend.now_ms(), fencing_token) {
            RenewState::Fresh(held) => Ok(Some(held)),
            RenewState::Inactive => Ok(None),
            RenewState::Due => self.acquire_or_renew_locked(backend, Some(fencing_token)),
        }
    }

    pub(super) fn check_fence_after_conflict(
        &self,
        backend: &dyn StoreBackend,
        used: HeldLease,
    ) -> LeaseFenceCheck {
        if self.cancel.is_cancelled() {
            return LeaseFenceCheck::Lost;
        }
        let now = backend.now_ms();
        let node = match read_lease_node(backend) {
            Ok(Some(node)) => node,
            Ok(None) => {
                self.clear_held(Some(used.fencing_token));
                return LeaseFenceCheck::Lost;
            }
            // Keep `held` on transient read errors so graceful shutdown can still release it.
            Err(_) => return LeaseFenceCheck::Lost,
        };
        let Some((cur, _)) = parse_active_lease_for_boot(&node, &self.boot_id, now) else {
            self.clear_held(Some(used.fencing_token));
            return LeaseFenceCheck::Lost;
        };
        if cur.fencing_token != used.fencing_token {
            self.clear_held(Some(used.fencing_token));
            return LeaseFenceCheck::Lost;
        }
        if cur.version == used.version {
            if self.cancel.is_cancelled() {
                LeaseFenceCheck::Lost
            } else {
                LeaseFenceCheck::Unchanged
            }
        } else {
            match self.update_held_if_active(cur) {
                Some(newer) => LeaseFenceCheck::Renewed(newer),
                None => LeaseFenceCheck::Lost,
            }
        }
    }

    /// Attempts to acquire or renew `lease:store:after_loop` directly against `backend` without
    /// recursing into `StoreHooks::commit_async`. Returns `Ok(None)` immediately when another
    /// replica holds an unexpired lease (never blocking on TTL expiry).
    pub(super) fn ensure_lease(
        &self,
        backend: &dyn StoreBackend,
    ) -> Result<Option<HeldLease>, String> {
        if self.cancel.is_cancelled() {
            return Ok(None);
        }
        if let Some(held) = self.fresh_held(backend.now_ms()) {
            return Ok(Some(held));
        }
        self.acquire_or_renew_locked(backend, None)
    }

    fn acquire_or_renew_locked(
        &self,
        backend: &dyn StoreBackend,
        renew_only_token: Option<u64>,
    ) -> Result<Option<HeldLease>, String> {
        block_in_place_if_multi_thread(|| {
            let _io = self.lease_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.cancel.is_cancelled() {
                return Ok(None);
            }
            match renew_only_token {
                Some(want) => match self.renew_state(backend.now_ms(), want) {
                    RenewState::Fresh(held) => return Ok(Some(held)),
                    RenewState::Inactive => return Ok(None),
                    RenewState::Due => {}
                },
                None => {
                    if let Some(held) = self.fresh_held(backend.now_ms()) {
                        return Ok(Some(held));
                    }
                }
            }
            for _ in 0..MAX_LEASE_CAS_ATTEMPTS {
                if self.cancel.is_cancelled() {
                    return Ok(None);
                }
                let now = backend.now_ms();
                let existing = read_lease_node(backend)?;
                let (expected, token, acquired_at_ms) = match existing.as_ref() {
                    None => {
                        self.clear_held(renew_only_token);
                        if renew_only_token.is_some() {
                            return Ok(None);
                        }
                        (0, 1, now)
                    }
                    Some(node) => {
                        if node.tags.iter().any(|t| t == "status:completed") {
                            self.clear_held(renew_only_token);
                            return Ok(None);
                        }
                        if let Some((cur, prev_acquired)) =
                            parse_active_lease_for_boot(node, &self.boot_id, now)
                        {
                            if renew_only_token.is_some_and(|want| cur.fencing_token != want) {
                                self.clear_held(renew_only_token);
                                return Ok(None);
                            }
                            if !self.needs_renew(cur, now) {
                                self.set_held(cur);
                                return Ok((!self.cancel.is_cancelled()).then_some(cur));
                            }
                            (node.version, cur.fencing_token, prev_acquired)
                        } else {
                            let obj = node.body.as_object();
                            let prev_token = obj
                                .and_then(|o| o.get("fencing_token"))
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let prev_boot = obj
                                .and_then(|o| o.get("holder_boot_id"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim();
                            let prev_expires = obj
                                .and_then(|o| o.get("expires_at_ms"))
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            self.clear_held(renew_only_token);
                            if !prev_boot.is_empty() && prev_expires > 0 && now < prev_expires {
                                self.foreign_expires_at_ms.store(prev_expires, Ordering::Release);
                                return Ok(None);
                            }
                            if renew_only_token.is_some() {
                                return Ok(None);
                            }
                            (node.version, prev_token.saturating_add(1), now)
                        }
                    }
                };
                if self.cancel.is_cancelled() {
                    return Ok(None);
                }
                let expires_at_ms = now.saturating_add(self.ttl_ms);
                let body =
                    lease_body(&self.boot_id, token, acquired_at_ms, expires_at_ms, self.ttl_ms);
                let pre = [Precondition::NodeVersion {
                    id: AFTER_LOOP_LEASE_KEY.to_string(),
                    expected,
                }];
                let op = lease_write_op(existing.as_ref(), body);
                match backend.commit(&pre, &[op]) {
                    Ok(res) => {
                        let version = res
                            .nodes
                            .iter()
                            .find(|n| n.id == AFTER_LOOP_LEASE_KEY)
                            .map_or_else(|| expected.saturating_add(1), |n| n.version);
                        let next = HeldLease { version, fencing_token: token, expires_at_ms };
                        // Record `next` even if cancelled mid-commit so a `release_lease` waiting
                        // on `lease_io_lock` observes and releases the committed lease.
                        self.set_held(next);
                        return Ok((!self.cancel.is_cancelled()).then_some(next));
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(e) => return Err(format!("acquire/renew {AFTER_LOOP_LEASE_KEY}: {e}")),
                }
            }
            self.last_drained_seq.store(0, Ordering::Release);
            Ok(None)
        })
    }

    /// Expires `lease:store:after_loop` in place (`expires_at_ms = 0`, `holder_boot_id = ""`),
    /// preserving `fencing_token` and `node.owner`, if currently held by this `boot_id`.
    pub(super) fn release_lease(&self, backend: &dyn StoreBackend) {
        block_in_place_if_multi_thread(|| {
            let _io = self.lease_io_lock.lock().unwrap_or_else(|e| e.into_inner());
            let Some(held) = self.held_lease() else {
                return;
            };
            self.last_drained_seq.store(0, Ordering::Release);
            for _ in 0..MAX_LEASE_CAS_ATTEMPTS {
                let Ok(Some(node)) = read_lease_node(backend) else {
                    break;
                };
                let Some(obj) = node.body.as_object() else {
                    break;
                };
                let same_holder = obj
                    .get("holder_principal")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    == Some(STORE_PRINCIPAL)
                    && obj.get("holder_boot_id").and_then(Value::as_str)
                        == Some(self.boot_id.as_str());
                let token = obj.get("fencing_token").and_then(Value::as_u64).unwrap_or(0);
                if !same_holder || token != held.fencing_token {
                    break;
                }
                let pre = [Precondition::NodeVersion {
                    id: AFTER_LOOP_LEASE_KEY.to_string(),
                    expected: node.version,
                }];
                let op = CommitOp::PatchNode {
                    id: AFTER_LOOP_LEASE_KEY.to_string(),
                    patch: json!({
                        "holder_boot_id": "",
                        "expires_at_ms": 0,
                        "fencing_token": token,
                    }),
                    actor: STORE_PRINCIPAL.to_string(),
                };
                match backend.commit(&pre, &[op]) {
                    Ok(_) => break,
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(_) => break,
                }
            }
            // Clear `held` after the commit completes so `release_lease_bounded` waits for any
            // concurrent shutdown-triggered release before the backend drops.
            self.clear_held(Some(held.fencing_token));
        });
    }

    pub(super) fn release_lease_bounded(self: &Arc<Self>, backend: Arc<dyn StoreBackend>) {
        if self.held_lease().is_none() {
            return;
        }
        let this = Arc::clone(self);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("imp-lease-release".into())
            .spawn(move || {
                this.release_lease(backend.as_ref());
                drop(backend);
                let _ = tx.send(());
            });
        if spawned.is_err() {
            return;
        }
        block_in_place_if_multi_thread(|| {
            let _ = rx.recv_timeout(LEASE_RELEASE_TIMEOUT);
        });
    }

    pub(super) fn record_cascade_depths(&self, events: &[StoreEvent], next_depth: u32) {
        if next_depth <= 1 || events.is_empty() {
            return;
        }
        let mut map = self.cascade_depths.lock().unwrap_or_else(|e| e.into_inner());
        for ev in events {
            if ev.seq > 0 {
                map.insert(ev.seq, next_depth);
            }
        }
        while map.len() > MAX_TRACKED_CASCADE_DEPTHS {
            map.pop_first();
        }
    }

    pub(super) fn cascade_depth(&self, seq: u64, default_depth: u32) -> u32 {
        let map = self.cascade_depths.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&seq).copied().unwrap_or(default_depth)
    }

    pub(super) fn prune_cascade_depths(&self, through_seq: u64) {
        let mut map = self.cascade_depths.lock().unwrap_or_else(|e| e.into_inner());
        while map.first_key_value().is_some_and(|(&k, _)| k <= through_seq) {
            map.pop_first();
        }
    }

    pub(super) fn ensure_started(self: &Arc<Self>, hooks: &Arc<StoreHooks>) {
        if self.cancel.is_cancelled() {
            return;
        }
        if self
            .started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let al = Arc::clone(self);
        let weak_hooks = Arc::downgrade(hooks);
        // Bind to the authoritative backend owned by `StoreHooks` (matching `run_after_worker`),
        // never a caller-supplied filtered or short-lived wrapper such as `SessionScopedBackend`.
        let weak_backend = Weak::clone(&hooks.backend);
        hooks.runtime.handle.spawn(run_distributed_tailer(al, weak_hooks, weak_backend));
    }

    pub(super) fn attach_shutdown(
        self: &Arc<Self>,
        hooks: &Arc<StoreHooks>,
        shutdown: CancellationToken,
    ) {
        if self
            .shutdown_attached
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let al = Arc::clone(self);
        let weak_backend = Weak::clone(&hooks.backend);
        hooks.runtime.handle.spawn(async move {
            tokio::select! {
                biased;
                _ = al.cancel.cancelled() => {}
                _ = shutdown.cancelled() => {
                    al.cancel.cancel();
                    if let Some(b) = weak_backend.upgrade() {
                        let _ = tokio::task::spawn_blocking(move || al.release_lease(b.as_ref())).await;
                    }
                }
            }
        });
    }

    async fn wait_drained_with_heartbeat(
        self: &Arc<Self>,
        hooks: &StoreHooks,
        backend: &Arc<dyn StoreBackend>,
        root: &RootCascade,
        fencing_token: u64,
    ) {
        let drained = root.wait_drained();
        tokio::pin!(drained);
        let mut keep_renewing = true;
        loop {
            if !keep_renewing || self.cancel.is_cancelled() {
                drained.await;
                return;
            }
            tokio::select! {
                biased;
                _ = &mut drained => return,
                _ = tokio::time::sleep(self.poll_interval) => {
                    match self.renew_state(backend.now_ms(), fencing_token) {
                        RenewState::Fresh(_) => continue,
                        RenewState::Inactive => {
                            keep_renewing = false;
                            continue;
                        }
                        RenewState::Due => {}
                    }
                    let al = Arc::clone(self);
                    let b = Arc::clone(backend);
                    match tokio::task::spawn_blocking(move || {
                        al.renew_lease_only(b.as_ref(), fencing_token)
                    })
                    .await
                    {
                        Ok(Ok(Some(_))) => {}
                        Ok(Ok(None)) => {
                            if self.cancel.is_cancelled()
                                || self.held_lease().map(|h| h.fencing_token) != Some(fencing_token)
                            {
                                keep_renewing = false;
                            }
                        }
                        Ok(Err(e)) => hooks.record_after_error(format!(
                            "distributed after_loop lease renewal failed (token={fencing_token}): {e}"
                        )),
                        Err(e) => hooks.record_after_error(format!(
                            "distributed after_loop lease renewal task failed: {e}"
                        )),
                    }
                }
            }
        }
    }

    /// Drains persisted `events > after_cursor` in strict `seq` order while holding
    /// `lease:store:after_loop`. Returns the count of non-lease events dispatched.
    pub(super) async fn drain_once(
        self: &Arc<Self>,
        hooks: &Arc<StoreHooks>,
        backend: &Arc<dyn StoreBackend>,
        replay: bool,
    ) -> Result<usize, String> {
        let _tail = self.tail_lock.lock().await;
        if self.cancel.is_cancelled() {
            return Ok(0);
        }
        let ctx = hooks.context_snapshot();
        let has_after = has_after_subscribers(&ctx);
        if !has_after {
            if replay {
                let _ = backend.after_cursor()?;
            }
            if has_cron_subscribers(&ctx) {
                let _ = self.ensure_lease(backend.as_ref())?;
            }
            return Ok(0);
        }
        if self.ensure_lease(backend.as_ref())?.is_none() {
            return Ok(0);
        }
        let mut cursor = backend.after_cursor()?;
        let target_head = match backend.read(StoreRead::HeadSeq)? {
            StoreReadResult::HeadSeq(s) => s,
            other => return Err(format!("unexpected HeadSeq result: {other:?}")),
        };
        if target_head <= cursor {
            self.last_drained_seq.store(cursor, Ordering::Release);
            self.prune_cascade_depths(cursor);
            return Ok(0);
        }
        let mut total = 0usize;
        while cursor < target_head {
            if self.cancel.is_cancelled() {
                break;
            }
            let Some(held) = self.ensure_lease(backend.as_ref())? else {
                break;
            };
            let mut events = match backend.read(StoreRead::EventsSince {
                since_seq: cursor,
                limit: Some(AFTER_LOOP_PAGE_LIMIT),
            })? {
                StoreReadResult::Events(es) => es,
                other => return Err(format!("unexpected EventsSince result: {other:?}")),
            };
            events.retain(|e| e.seq <= target_head);
            if events.is_empty() {
                break;
            }
            let head_seq = events.last().map_or(cursor, |e| e.seq);
            if head_seq <= cursor {
                return Err(format!(
                    "non-monotonic EventsSince page during after drain: head_seq={head_seq} <= cursor={cursor}"
                ));
            }
            let dispatched = Arc::new(AtomicU64::new(0));
            let fence_lost = Arc::new(AtomicBool::new(false));
            let root = RootCascade::new();
            root.inc();
            let batch = AfterBatch {
                events,
                head_seq,
                before_emits: Vec::new(),
                depth: 1,
                replay,
                from_log: true,
                advance_cursor: true,
                fence_token: Some(held.fencing_token),
                fence_lost: Some(Arc::clone(&fence_lost)),
                dispatched_count: Some(Arc::clone(&dispatched)),
                root: root.clone(),
                provenance: None,
                initiating_principal: None,
            };
            if hooks.after_tx.send(batch).is_err() {
                root.dec();
                return Err("store.commit.after worker is stopped".into());
            }
            self.wait_drained_with_heartbeat(hooks, backend, &root, held.fencing_token).await;
            total += dispatched.load(Ordering::Acquire) as usize;
            if fence_lost.load(Ordering::Acquire) {
                // `held` is cleared only on confirmed loss/expiry/release, never on cancellation
                // or transient errors, so shutdown can still release the lease in place.
                self.last_drained_seq.store(0, Ordering::Release);
                break;
            }
            cursor = head_seq;
            self.last_drained_seq.store(cursor, Ordering::Release);
            self.prune_cascade_depths(cursor);
        }
        Ok(total)
    }
}

impl StoreHooks {
    /// Starts and wakes the distributed `.after` leader tailer on `store/open` without acquiring
    /// `tail_lock` or awaiting `drain_once`. Falls back to synchronous
    /// [`Self::replay_after_cursor`] on local backends (`after_loop.is_none()`) or when the
    /// originating weak `hooks.backend` has already been dropped (where a spawned tailer would
    /// exit immediately).
    pub(crate) async fn start_or_replay_after_cursor(
        self: &Arc<Self>,
        backend: &Arc<dyn StoreBackend>,
    ) -> Result<usize, String> {
        if let Some(ref al) = self.after_loop {
            if self.backend.strong_count() > 0 {
                al.ensure_started(self);
                al.wake();
                return Ok(0);
            }
        }
        self.replay_after_cursor(backend).await
    }
}

async fn run_distributed_tailer(
    al: Arc<DistributedAfterLoop>,
    weak_hooks: Weak<StoreHooks>,
    weak_backend: Weak<dyn StoreBackend>,
) {
    let mut sub: Option<StoreSubscription> = None;
    loop {
        if al.cancel.is_cancelled() {
            break;
        }
        let active = {
            let (Some(hooks), Some(backend)) = (weak_hooks.upgrade(), weak_backend.upgrade()) else {
                break;
            };
            let ctx = hooks.context_snapshot();
            let has_after = has_after_subscribers(&ctx);
            let active = has_after || has_cron_subscribers(&ctx);
            if has_after {
                if sub.is_none() {
                    sub = Some(backend.subscribe_all());
                }
            } else {
                sub = None;
            }
            if active {
                if let Err(e) = al.drain_once(&hooks, &backend, false).await {
                    hooks.record_after_error(format!("distributed after_loop drain failed: {e}"));
                }
            }
            // Drop `hooks` before `backend` so `StoreHooks::drop` can still release the lease.
            drop(hooks);
            drop(backend);
            active
        };
        if al.cancel.is_cancelled() {
            break;
        }
        if !active {
            tokio::select! {
                biased;
                _ = al.cancel.cancelled() => break,
                _ = al.wake.notified() => {}
            }
            continue;
        }
        let sleep = tokio::time::sleep(al.poll_interval);
        tokio::pin!(sleep);
        loop {
            let notified = al.wake.notified();
            match sub.as_mut() {
                Some(s) => {
                    tokio::select! {
                        biased;
                        _ = al.cancel.cancelled() => return,
                        _ = notified => break,
                        msg = s.recv() => {
                            match msg {
                                Some(first) => {
                                    let mut max_seq = first.head_seq;
                                    while let Some(more) = s.try_recv() {
                                        max_seq = max_seq.max(more.head_seq);
                                    }
                                    if max_seq > al.last_drained_seq.load(Ordering::Acquire)
                                        && al.held_lease().is_some()
                                    {
                                        break;
                                    }
                                }
                                None => {
                                    sub = None;
                                    continue;
                                }
                            }
                        }
                        _ = &mut sleep => break,
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        _ = al.cancel.cancelled() => return,
                        _ = notified => break,
                        _ = &mut sleep => break,
                    }
                }
            }
        }
    }
}

pub(super) fn resolve_caller_auth_with_fallback(
    backend: &dyn StoreBackend,
    ctx: &Context,
    principal: &str,
) -> Result<Option<CommitCallerAuth>, String> {
    if let Some(r) = ctx.extensions.get::<CommitAuthResolver>() {
        if let Some(a) = r.resolve(backend, principal)? {
            return Ok(Some(a));
        }
    }
    resolve_store_members_caller_auth_with_revocation(backend, principal)
}

/// Resolves `(provenance, initiating_principal)` for a `store.commit.after` event.
///
/// Live local commits carry `batch.provenance` directly. Replayed and leader-tailed events
/// (`batch.from_log && batch.provenance.is_none()`) read persisted `ev.payload["provenance"]`
/// (malformed values fail closed to [`CommitProvenance::UntrustedData`]) and
/// `ev.payload["initiating_principal"]`; when `provenance` is absent on a `human:*` or
/// `agent:<owner>--*` actor (e.g. backend-emitted `node.put`), they fall back to the actor's
/// ceiling via [`CommitAuthResolver`] / `resolve_store_members_caller_auth_with_revocation` (zero
/// `store:meta` reads when no resolver is installed, failing closed to `UntrustedData` on error).
pub(super) fn resolve_after_event_provenance(
    backend: &dyn StoreBackend,
    ctx: &Context,
    batch: &AfterBatch,
    ev: &StoreEvent,
    actor_cache: &mut HashMap<String, (Option<CommitProvenance>, Option<String>)>,
) -> (Option<CommitProvenance>, Option<String>) {
    if batch.provenance.is_some() || !batch.from_log {
        return (batch.provenance, batch.initiating_principal.clone());
    }
    let target = ev.target.trim();
    let node_target = target.strip_prefix("node:").unwrap_or(target).trim();
    if target.starts_with("table:store_members")
        || target == STORE_MEMBERS_TABLE
        || target.starts_with("store_members:")
        || node_target == STORE_META_NODE_ID
        || (ev.kind.starts_with("node.")
            && (node_target.starts_with("human:") || node_target.starts_with("agent:")))
        || (ev.kind.starts_with("table.")
            && ev.payload.get("table").and_then(Value::as_str).map(str::trim)
                == Some(STORE_MEMBERS_TABLE))
    {
        actor_cache.clear();
    }
    let payload_init = ev
        .payload
        .get("initiating_principal")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| batch.initiating_principal.clone());
    if let Some(raw_prov) = ev.payload.get("provenance").filter(|v| !v.is_null()) {
        let prov = raw_prov
            .as_str()
            .and_then(CommitProvenance::parse)
            .unwrap_or(CommitProvenance::UntrustedData);
        return (Some(prov), payload_init);
    }
    let actor = ev.actor.trim();
    if !is_human_principal(actor) && owned_agent_namespace_owner(actor).is_none() {
        return (None, payload_init);
    }
    if let Some((cached_prov, cached_init)) = actor_cache.get(actor) {
        return (*cached_prov, payload_init.or_else(|| cached_init.clone()));
    }
    let resolved = match resolve_caller_auth_with_fallback(backend, ctx, actor) {
        Ok(Some(a)) if a.multi_user => (
            Some(a.provenance.unwrap_or(CommitProvenance::UntrustedData)),
            a.initiating_principal,
        ),
        Ok(_) => (None, None),
        Err(_) => (Some(CommitProvenance::UntrustedData), None),
    };
    actor_cache.insert(actor.to_string(), resolved.clone());
    (resolved.0, payload_init.or(resolved.1))
}

pub(super) enum FencedCommitOutcome {
    Committed(CommitResult),
    Failed(CommitError),
    FenceLost,
}

/// Refreshes and attaches `Precondition::NodeVersion` on `lease:store:after_loop` immediately
/// before invoking `commit_fn`, retrying only `commit_fn` on a narrow same-token renewal (without
/// re-running `.before` hooks) and aborting immediately on fence loss.
pub(super) fn commit_backend_fenced(
    after_loop: Option<&DistributedAfterLoop>,
    backend: &dyn StoreBackend,
    preconditions: &[Precondition],
    fence_token: Option<u64>,
    mut commit_fn: impl FnMut(&[Precondition]) -> Result<CommitResult, CommitError>,
) -> FencedCommitOutcome {
    let (Some(token), Some(al)) = (fence_token, after_loop) else {
        return match commit_fn(preconditions) {
            Ok(res) => FencedCommitOutcome::Committed(res),
            Err(e) => FencedCommitOutcome::Failed(e),
        };
    };
    let Some(mut held) = al.active_fence_for_token(backend, token) else {
        return FencedCommitOutcome::FenceLost;
    };
    for _ in 0..MAX_LEASE_CAS_ATTEMPTS {
        let fenced_pre = with_lease_precondition(preconditions, held.version);
        match commit_fn(&fenced_pre) {
            Ok(res) => return FencedCommitOutcome::Committed(res),
            Err(CommitError::PreconditionFailed(msg)) => {
                match al.check_fence_after_conflict(backend, held) {
                    LeaseFenceCheck::Renewed(newer) => held = newer,
                    LeaseFenceCheck::Unchanged => {
                        return FencedCommitOutcome::Failed(CommitError::PreconditionFailed(msg));
                    }
                    LeaseFenceCheck::Lost => return FencedCommitOutcome::FenceLost,
                }
            }
            Err(e) => return FencedCommitOutcome::Failed(e),
        }
    }
    FencedCommitOutcome::FenceLost
}

/// Executes a `STORE_PRINCIPAL` commit through `StoreHooks::commit_async`, pre-checking
/// `lease:store:after_loop` when `fence_token` is `Some` and attaching a fresh
/// `Precondition::NodeVersion` right before `backend.commit` so concurrent same-token renewals
/// during slow `.before` hooks do not trigger CAS livelock.
pub(super) async fn commit_fenced_as_store(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    mut meta: CommitCallMeta,
    fence_token: Option<u64>,
) -> FencedCommitOutcome {
    let (Some(token), Some(al)) = (fence_token, hooks.after_loop.as_ref()) else {
        return match hooks
            .commit_async(backend, &Caller::store(), preconditions, ops, meta)
            .await
        {
            Ok(res) => FencedCommitOutcome::Committed(res),
            Err(e) => FencedCommitOutcome::Failed(e),
        };
    };
    if al.active_fence_for_token(backend.as_ref(), token).is_none() {
        return FencedCommitOutcome::FenceLost;
    }
    let lost = Arc::new(AtomicBool::new(false));
    meta.lease_fence = Some(LeaseFenceGuard { token, lost: Arc::clone(&lost) });
    match hooks
        .commit_async(backend, &Caller::store(), preconditions, ops, meta)
        .await
    {
        Ok(res) => FencedCommitOutcome::Committed(res),
        Err(_) if lost.load(Ordering::Acquire) => FencedCommitOutcome::FenceLost,
        Err(e) => FencedCommitOutcome::Failed(e),
    }
}

/// Advances `after_cursor` for `batch` (fenced when `batch.fence_token` is `Some`). Returns
/// `false` if a fenced batch must stop immediately.
pub(super) fn advance_batch_cursor(
    hooks: &StoreHooks,
    backend: &dyn StoreBackend,
    batch: &AfterBatch,
    seq: u64,
) -> bool {
    if !batch.advance_cursor || seq == 0 {
        return true;
    }
    match batch.fence_token {
        Some(token) => match backend.advance_after_cursor_fenced(seq, AFTER_LOOP_LEASE_KEY, token) {
            Ok(_) => true,
            Err(CommitError::PreconditionFailed(msg)) => {
                if let Some(ref al) = hooks.after_loop {
                    al.clear_held(Some(token));
                }
                if let Some(ref flag) = batch.fence_lost {
                    flag.store(true, Ordering::Release);
                }
                hooks.record_after_error(format!(
                    "advance_after_cursor_fenced({seq}, token={token}): {msg}"
                ));
                false
            }
            Err(e) => {
                if let Some(ref flag) = batch.fence_lost {
                    flag.store(true, Ordering::Release);
                }
                hooks.record_after_error(format!(
                    "advance_after_cursor_fenced({seq}, token={token}): {e}"
                ));
                false
            }
        },
        None => {
            if let Err(e) = backend.advance_after_cursor(seq) {
                hooks.record_after_error(format!("advance_after_cursor({seq}): {e}"));
            }
            true
        }
    }
}

pub(super) async fn process_after_batch(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    batch: &AfterBatch,
) {
    let ctx = hooks.context_snapshot();
    let call_meta = CommitCallMeta {
        depth: batch.depth,
        in_before: false,
        root: Some(batch.root.clone()),
        ..Default::default()
    };
    let mark_lost = || {
        if let Some(ref flag) = batch.fence_lost {
            flag.store(true, Ordering::Release);
        }
    };

    // 1. Dispatch any buffered emits (local `.before` or `dispatch_store_event`).
    for ev in &batch.before_emits {
        if let (Some(token), Some(al)) = (batch.fence_token, hooks.after_loop.as_ref()) {
            if al.active_fence_for_token(backend.as_ref(), token).is_none() {
                mark_lost();
                return;
            }
        }
        if !super::dispatch_after_event(
            hooks,
            backend,
            &ctx,
            &call_meta,
            batch.head_seq,
            ev,
            batch.fence_token,
        )
        .await
        {
            mark_lost();
            return;
        }
    }

    // 2. Dispatch each committed `StoreEvent` to `store.commit.after` subscribers in `seq` order,
    //    advancing `after_cursor` monotonically out-of-band after each event.
    let has_after = has_after_subscribers(&ctx);
    let mut actor_cache = HashMap::new();
    let mut last_advanced = 0u64;
    for ev in &batch.events {
        if let (Some(token), Some(al)) = (batch.fence_token, hooks.after_loop.as_ref()) {
            if al.active_fence_for_token(backend.as_ref(), token).is_none() {
                mark_lost();
                return;
            }
        }
        let skip_lease_ev = batch.fence_token.is_some() && is_after_loop_lease_event(ev);
        if has_after && !skip_lease_ev {
            let ev_depth = match (batch.fence_token, hooks.after_loop.as_ref()) {
                (Some(_), Some(al)) => al.cascade_depth(ev.seq, batch.depth),
                _ => batch.depth,
            };
            let ev_meta = CommitCallMeta { depth: ev_depth, ..call_meta.clone() };
            let payload = serde_json::to_value(ev).unwrap_or(Value::Null);
            let mut am = json!({
                "store_id": hooks.store_id,
                "seq": ev.seq,
                "head_seq": batch.head_seq,
                "commit_depth": ev_depth,
                "replay": batch.replay,
            });
            let (prov, init) =
                resolve_after_event_provenance(backend.as_ref(), &ctx, batch, ev, &mut actor_cache);
            if let Some(p) = prov {
                am["provenance"] = json!(p.as_str());
            }
            if let Some(init) = init {
                am["initiating_principal"] = json!(init);
            }
            let after_ev = impromptu_core::Event::new(EVENT_STORE_COMMIT_AFTER, payload).with_meta(am);
            if !super::dispatch_after_event(
                hooks,
                backend,
                &ctx,
                &ev_meta,
                ev.seq,
                &after_ev,
                batch.fence_token,
            )
            .await
            {
                mark_lost();
                return;
            }
        }
        if !advance_batch_cursor(hooks, backend.as_ref(), batch, ev.seq) {
            return;
        }
        last_advanced = last_advanced.max(ev.seq);
        if !skip_lease_ev {
            if let Some(ref cnt) = batch.dispatched_count {
                cnt.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
    if batch.head_seq > last_advanced {
        let _ = advance_batch_cursor(hooks, backend.as_ref(), batch, batch.head_seq);
    }
}

pub(super) async fn apply_store_after_commit(
    hooks: &Arc<StoreHooks>,
    backend: &Arc<dyn StoreBackend>,
    payload: Value,
    apply_meta: CommitCallMeta,
    seq: u64,
    fence_token: Option<u64>,
    pending: &mut std::collections::VecDeque<(impromptu_core::Event, u32)>,
) -> bool {
    let depth = apply_meta.depth;
    match serde_json::from_value::<super::StoreAfterCommit>(payload) {
        Ok(req) if !req.ops.is_empty() => {
            match commit_fenced_as_store(
                hooks,
                backend,
                &req.preconditions,
                &req.ops,
                apply_meta,
                fence_token,
            )
            .await
            {
                FencedCommitOutcome::Committed(res) => {
                    let stamp_seq = res.head_seq.max(seq);
                    for mut follow in req.on_ok_emit {
                        if follow.payload.is_object()
                            && follow.payload.get("source_seq").is_none()
                            && stamp_seq > 0
                        {
                            follow.payload["source_seq"] = json!(stamp_seq);
                        }
                        pending.push_back((follow, depth));
                    }
                    true
                }
                // Benign CAS race (e.g. a concurrent unblocker/liveness sweep already won):
                // skip `on_ok_emit` so duplicate downstream notifications never fire.
                FencedCommitOutcome::Failed(CommitError::PreconditionFailed(_)) => true,
                FencedCommitOutcome::Failed(e) => {
                    hooks.record_after_error(format!("{EVENT_STORE_COMMIT_APPLY} failed: {e}"));
                    true
                }
                FencedCommitOutcome::FenceLost => false,
            }
        }
        Ok(req) => {
            for follow in req.on_ok_emit {
                pending.push_back((follow, depth));
            }
            true
        }
        Err(e) => {
            hooks.record_after_error(format!("invalid {EVENT_STORE_COMMIT_APPLY}: {e}"));
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{CommitMeta, Handle, TableSchema, TableSpec};
    use crate::memory::MemoryBackend;
    use crate::store::Store;
    use impromptu_core::{Func, Output};
    use std::sync::OnceLock;

    struct CancelRaceBackend {
        inner: Arc<MemoryBackend>,
        clock: Arc<AtomicI64>,
        cancel_on_lease_read: AtomicBool,
        cancel_hook: OnceLock<Arc<DistributedAfterLoop>>,
    }

    impl StoreBackend for CancelRaceBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let is_lease = matches!(&req, StoreRead::Node { id } if id == AFTER_LOOP_LEASE_KEY);
            let res = self.inner.read(req);
            if is_lease && self.cancel_on_lease_read.swap(false, Ordering::AcqRel) {
                if let Some(al) = self.cancel_hook.get() {
                    al.cancel.cancel();
                    al.release_lease(self.inner.as_ref());
                }
            }
            res
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.clock.load(Ordering::SeqCst)
        }
        fn after_cursor(&self) -> Result<u64, String> {
            self.inner.after_cursor()
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
        fn advance_after_cursor_fenced(
            &self,
            seq: u64,
            lease_key: &str,
            fencing_token: u64,
        ) -> Result<u64, CommitError> {
            self.inner.advance_after_cursor_fenced(seq, lease_key, fencing_token)
        }
        fn is_distributed(&self) -> bool {
            true
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn s0a2_cancel_mid_batch_preserves_held_lease_for_release() {
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let cc = Arc::clone(&clock);
        let shared =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))));
        shared
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("ev-1".into()),
                        tags: vec!["note".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("ev-2".into()),
                        tags: vec!["note".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();

        let backend = Arc::new(CancelRaceBackend {
            inner: Arc::clone(&shared),
            clock: Arc::clone(&clock),
            cancel_on_lease_read: AtomicBool::new(false),
            cancel_hook: OnceLock::new(),
        });
        let store = Store::from_backend(backend.clone());
        let entered = Arc::new(Notify::new());
        let unblock = Arc::new(Notify::new());
        let ent = Arc::clone(&entered);
        let unb = Arc::clone(&unblock);
        store
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("pause_ev1", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let ent = Arc::clone(&ent);
                    let unb = Arc::clone(&unb);
                    async move {
                        if inp.event.payload["target"] == "ev-1" {
                            ent.notify_one();
                            unb.notified().await;
                            let apply = super::super::StoreAfterCommit {
                                ops: vec![CommitOp::PutNode {
                                    id: Some("after-cancel-write".into()),
                                    tags: vec!["note".into()],
                                    owner: STORE_PRINCIPAL.into(),
                                    body: json!({}),
                                }],
                                ..Default::default()
                            };
                            return Ok(Output::default().with_emit(apply.into_event()));
                        }
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();

        let hooks = Arc::clone(store.hooks().unwrap());
        let al = Arc::clone(hooks.after_loop.as_ref().unwrap());
        let (al_d, h_d, b_d) = (Arc::clone(&al), Arc::clone(&hooks), Arc::clone(store.backend()));
        let drain = tokio::spawn(async move { al_d.drain_once(&h_d, &b_d, false).await });
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("entered ev-1");
        let held_before = al.held_lease().expect("leader holds token 1");
        assert_eq!(held_before.fencing_token, 1);

        // Cancel while drain_once is mid-batch and let drain_once exit via fence_lost BEFORE
        // release_lease runs (reproducing the cancel-before-spawn_blocking race deterministically).
        hooks.cron_cancel.cancel();
        unblock.notify_one();
        let drained = tokio::time::timeout(Duration::from_secs(3), drain)
            .await
            .expect("drain_once completed")
            .unwrap()
            .unwrap();
        assert_eq!(drained, 0);
        assert!(store.node_get("after-cancel-write").unwrap().is_none());
        assert_eq!(
            al.held_lease(),
            Some(held_before),
            "mid-batch cancellation must preserve held lease for graceful release"
        );
        assert_eq!(
            al.check_fence_after_conflict(backend.as_ref(), held_before),
            LeaseFenceCheck::Lost
        );
        assert_eq!(
            al.held_lease(),
            Some(held_before),
            "cancelled check_fence_after_conflict must not clear held lease"
        );

        hooks.shutdown_oop_plugins().await;
        assert_eq!(al.held_lease(), None);
        let released = store.node_get(AFTER_LOOP_LEASE_KEY).unwrap().expect("lease node kept");
        assert_eq!(released.body["holder_boot_id"], "");
        assert_eq!(released.body["expires_at_ms"], 0);
        assert_eq!(released.body["fencing_token"], 1);

        // Also ensure check_fence_after_conflict cannot resurrect `held` if cancel + release
        // interleaves between reading a renewed lease snapshot and updating `held`.
        let backend2 = Arc::new(CancelRaceBackend {
            inner: Arc::clone(&shared),
            clock: Arc::clone(&clock),
            cancel_on_lease_read: AtomicBool::new(false),
            cancel_hook: OnceLock::new(),
        });
        let al2 = Arc::new(DistributedAfterLoop::new(CancellationToken::new()));
        let _ = backend2.cancel_hook.set(Arc::clone(&al2));
        let h1 = al2.ensure_lease(backend2.as_ref()).unwrap().expect("acquired token 2");
        assert_eq!(h1.fencing_token, 2);
        clock.fetch_add(DEFAULT_AFTER_LOOP_LEASE_TTL_MS / 3, Ordering::SeqCst);
        let h2 = al2.ensure_lease(backend2.as_ref()).unwrap().expect("renewed token 2");
        assert!(h2.version > h1.version);
        backend2.cancel_on_lease_read.store(true, Ordering::Release);
        assert_eq!(
            al2.check_fence_after_conflict(backend2.as_ref(), h1),
            LeaseFenceCheck::Lost
        );
        assert_eq!(al2.held_lease(), None, "cancelled conflict check must not resurrect held");
    }

    struct TestStoreBackend {
        inner: Arc<MemoryBackend>,
        clock: Arc<AtomicI64>,
        distributed: bool,
        fail_after_cursor: AtomicBool,
        fail_lease_read: AtomicBool,
    }

    impl TestStoreBackend {
        fn new(inner: Arc<MemoryBackend>, clock: Arc<AtomicI64>, distributed: bool) -> Arc<Self> {
            Arc::new(Self {
                inner,
                clock,
                distributed,
                fail_after_cursor: AtomicBool::new(false),
                fail_lease_read: AtomicBool::new(false),
            })
        }
    }

    impl StoreBackend for TestStoreBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if self.fail_lease_read.load(Ordering::Acquire)
                && matches!(&req, StoreRead::Node { id } if id == AFTER_LOOP_LEASE_KEY)
            {
                return Err("injected lease read failure".into());
            }
            self.inner.read(req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.clock.load(Ordering::SeqCst)
        }
        fn after_cursor(&self) -> Result<u64, String> {
            if self.fail_after_cursor.load(Ordering::Acquire) {
                return Err("injected after_cursor failure".into());
            }
            self.inner.after_cursor()
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
        fn advance_after_cursor_fenced(
            &self,
            seq: u64,
            lease_key: &str,
            fencing_token: u64,
        ) -> Result<u64, CommitError> {
            self.inner.advance_after_cursor_fenced(seq, lease_key, fencing_token)
        }
        fn is_distributed(&self) -> bool {
            self.distributed
        }
    }

    async fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool, msg: &str) {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if pred() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {msg}");
    }

    fn new_clocked_mem() -> (Arc<AtomicI64>, Arc<MemoryBackend>) {
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let cc = Arc::clone(&clock);
        let mem =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))));
        (clock, mem)
    }

    fn put_note_op(id: &str) -> CommitOp {
        CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec!["note".into()],
            owner: "human:alice".into(),
            body: json!({}),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_does_not_block_on_active_tail_lock_both_branches() {
        use crate::rpc_server::{build_authoritative_store, StoreServerAuth};

        let (clock, shared) = new_clocked_mem();
        let backend = TestStoreBackend::new(Arc::clone(&shared), Arc::clone(&clock), true);
        let parent = Store::from_backend(backend.clone());
        let entered = Arc::new(Notify::new());
        let unblock = Arc::new(Notify::new());
        let seen = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let (ent, unb, sc) = (Arc::clone(&entered), Arc::clone(&unblock), Arc::clone(&seen));
        parent
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("gated_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let (ent, unb, sc) = (Arc::clone(&ent), Arc::clone(&unb), Arc::clone(&sc));
                    async move {
                        let target =
                            inp.event.payload["target"].as_str().unwrap_or("").to_string();
                        let replay =
                            inp.event.meta["replay"].as_bool().unwrap_or(false);
                        if target == "ev-1" {
                            ent.notify_one();
                            unb.notified().await;
                        }
                        sc.lock().unwrap().push((target, replay));
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();

        let hooks = Arc::clone(parent.hooks().unwrap());
        let alice = Caller::new("human:alice");
        parent.commit_async_as(&alice, &[], &[put_note_op("ev-1")]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("tailer entered ev-1 while holding tail_lock");

        // Commit a second event while drain_once holds tail_lock.
        let ev2_res = parent.commit_async_as(&alice, &[], &[put_note_op("ev-2")]).await.unwrap();

        // Branch (a): auth.with_preinstalled_hooks(hooks) must return promptly.
        let auth_pre = StoreServerAuth::unarmed().with_preinstalled_hooks(Arc::clone(&hooks));
        let _opened_pre = tokio::time::timeout(
            Duration::from_millis(500),
            build_authoritative_store(
                "dist-pre".into(),
                backend.clone(),
                None,
                &auth_pre,
                None,
                false,
            ),
        )
        .await
        .expect("preinstalled_hooks open must not block on active tail_lock")
        .unwrap();

        // Branch (b): shared_hooks = Some(hooks) must also return promptly.
        let auth_shared = StoreServerAuth::unarmed();
        let _opened_shared = tokio::time::timeout(
            Duration::from_millis(500),
            build_authoritative_store(
                "dist-shared".into(),
                backend.clone(),
                Some(Arc::clone(&hooks)),
                &auth_shared,
                None,
                false,
            ),
        )
        .await
        .expect("shared_hooks open must not block on active tail_lock")
        .unwrap();

        // Release gate: ev-1 and ev-2 must drain promptly via the stored wake permit without dupes.
        unblock.notify_one();
        wait_until(
            Duration::from_secs(2),
            || seen.lock().unwrap().iter().any(|(t, _)| t == "ev-2"),
            "ev-2 drained after releasing gate",
        )
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        let targets: Vec<String> =
            seen.lock().unwrap().iter().map(|(t, _)| t.clone()).collect();
        assert_eq!(targets, vec!["ev-1".to_string(), "ev-2".to_string()]);
        assert!(shared.after_cursor().unwrap() >= ev2_res.head_seq);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fresh_distributed_open_backlog_and_late_subscribers() {
        use crate::rpc_server::{build_authoritative_store, StoreServerAuth};

        // 2a. Fresh open with pre-existing backlog returns promptly and drains asynchronously.
        let (clock, shared) = new_clocked_mem();
        shared.commit(&[], &[put_note_op("pre-1"), put_note_op("pre-2")]).unwrap();
        let backend = TestStoreBackend::new(Arc::clone(&shared), Arc::clone(&clock), true);
        let store = Store::from_backend(backend.clone());
        let entered = Arc::new(Notify::new());
        let unblock = Arc::new(Notify::new());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let (ent, unb, sc) = (Arc::clone(&entered), Arc::clone(&unblock), Arc::clone(&seen));
        store
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("pre_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let (ent, unb, sc) = (Arc::clone(&ent), Arc::clone(&unb), Arc::clone(&sc));
                    async move {
                        let target =
                            inp.event.payload["target"].as_str().unwrap_or("").to_string();
                        if target == "pre-1" {
                            ent.notify_one();
                            unb.notified().await;
                        }
                        sc.lock().unwrap().push(target);
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();
        let hooks = Arc::clone(store.hooks().unwrap());
        let al = Arc::clone(hooks.after_loop.as_ref().unwrap());
        assert!(!al.started.load(Ordering::Acquire));

        let _opened = tokio::time::timeout(
            Duration::from_millis(500),
            build_authoritative_store(
                "dist-fresh".into(),
                backend.clone(),
                Some(Arc::clone(&hooks)),
                &StoreServerAuth::unarmed(),
                None,
                false,
            ),
        )
        .await
        .expect("fresh distributed open must return before backlog finishes")
        .unwrap();
        assert!(al.started.load(Ordering::Acquire));
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .expect("tailer started and began draining pre-1");
        unblock.notify_one();
        wait_until(
            Duration::from_secs(2),
            || seen.lock().unwrap().len() == 2,
            "pre-existing backlog drained",
        )
        .await;
        assert_eq!(*seen.lock().unwrap(), vec!["pre-1".to_string(), "pre-2".to_string()]);
        assert_eq!(hooks.after_loop_fencing_token(), Some(1));

        // 2b. Zero subscribers (tailer parked) -> late .after subscriber -> second open wakes.
        let (clock2, shared2) = new_clocked_mem();
        shared2.commit(&[], &[put_note_op("late-1")]).unwrap();
        let backend2 = TestStoreBackend::new(Arc::clone(&shared2), Arc::clone(&clock2), true);
        let opened2 = build_authoritative_store(
            "dist-zero-after".into(),
            backend2.clone(),
            None,
            &StoreServerAuth::unarmed(),
            None,
            false,
        )
        .await
        .unwrap();
        let hooks2 = Arc::clone(opened2.hooks().unwrap());
        let al2 = Arc::clone(hooks2.after_loop.as_ref().unwrap());
        assert!(al2.started.load(Ordering::Acquire));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(hooks2.after_loop_fencing_token(), None);
        assert_eq!(shared2.after_cursor().unwrap(), 0);

        let seen2 = Arc::new(Mutex::new(Vec::<String>::new()));
        let sc2 = Arc::clone(&seen2);
        {
            // Mutate ctx directly without calling al2.wake() so the second open proves wakeup.
            let mut guard = hooks2.ctx.write().unwrap();
            let mut next = (**guard).clone();
            next.func(Func::on("late_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                let sc2 = Arc::clone(&sc2);
                async move {
                    let t = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                    sc2.lock().unwrap().push(t);
                    Ok(Output::default())
                }
            }));
            *guard = Arc::new(next);
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(hooks2.after_loop_fencing_token(), None);
        assert!(seen2.lock().unwrap().is_empty());

        let _reopened2 = build_authoritative_store(
            "dist-zero-after".into(),
            backend2.clone(),
            Some(Arc::clone(&hooks2)),
            &StoreServerAuth::unarmed(),
            None,
            false,
        )
        .await
        .unwrap();
        wait_until(
            Duration::from_secs(2),
            || seen2.lock().unwrap().iter().any(|t| t == "late-1"),
            "second open woke parked tailer for late .after subscriber",
        )
        .await;
        assert_eq!(hooks2.after_loop_fencing_token(), Some(1));
        assert_eq!(*seen2.lock().unwrap(), vec!["late-1".to_string()]);

        // 2c. Zero subscribers (tailer parked) -> late cron.tick subscriber -> second open wakes.
        let (clock3, shared3) = new_clocked_mem();
        let backend3 = TestStoreBackend::new(Arc::clone(&shared3), Arc::clone(&clock3), true);
        let opened3 = build_authoritative_store(
            "dist-zero-cron".into(),
            backend3.clone(),
            None,
            &StoreServerAuth::unarmed(),
            None,
            false,
        )
        .await
        .unwrap();
        let hooks3 = Arc::clone(opened3.hooks().unwrap());
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(hooks3.after_loop_fencing_token(), None);

        {
            let mut guard = hooks3.ctx.write().unwrap();
            let mut next = (**guard).clone();
            next.func(Func::on("late_cron", [EVENT_CRON_TICK], |_, _| async {
                Ok(Output::default())
            }));
            *guard = Arc::new(next);
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(hooks3.after_loop_fencing_token(), None);

        let auth3 = StoreServerAuth::unarmed().with_preinstalled_hooks(Arc::clone(&hooks3));
        let _reopened3 = build_authoritative_store(
            "dist-zero-cron".into(),
            backend3.clone(),
            None,
            &auth3,
            None,
            false,
        )
        .await
        .unwrap();
        wait_until(
            Duration::from_secs(2),
            || hooks3.after_loop_fencing_token() == Some(1),
            "second open woke parked tailer for late cron.tick subscriber",
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_local_read_only_cancelled_and_dropped_backend() {
        use crate::rpc_server::{build_authoritative_store, StoreServerAuth};

        // 3a. Local backend replays synchronously and propagates after_cursor errors.
        let (clock, shared_local) = new_clocked_mem();
        let local_res = shared_local.commit(&[], &[put_note_op("local-1")]).unwrap();
        let local_backend =
            TestStoreBackend::new(Arc::clone(&shared_local), Arc::clone(&clock), false);
        let local_store = Store::from_backend(local_backend.clone());
        let local_seen = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let ls = Arc::clone(&local_seen);
        local_store
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("local_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let ls = Arc::clone(&ls);
                    async move {
                        let t = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                        let replay = inp.event.meta["replay"].as_bool().unwrap_or(false);
                        ls.lock().unwrap().push((t, replay));
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();
        let local_hooks = Arc::clone(local_store.hooks().unwrap());
        let _ = build_authoritative_store(
            "local".into(),
            local_backend.clone(),
            Some(Arc::clone(&local_hooks)),
            &StoreServerAuth::unarmed(),
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(*local_seen.lock().unwrap(), vec![("local-1".to_string(), true)]);
        assert!(shared_local.after_cursor().unwrap() >= local_res.head_seq);

        local_backend.fail_after_cursor.store(true, Ordering::Release);
        let err = match build_authoritative_store(
            "local".into(),
            local_backend.clone(),
            Some(Arc::clone(&local_hooks)),
            &StoreServerAuth::unarmed(),
            None,
            false,
        )
        .await
        {
            Ok(_) => panic!("expected local after_cursor error to propagate"),
            Err(e) => e,
        };
        assert!(err.contains("injected after_cursor failure"), "unexpected error: {err}");

        // 3b. read_only == true on distributed store neither starts after_loop nor acquires lease.
        let (clock_ro, shared_ro) = new_clocked_mem();
        shared_ro.commit(&[], &[put_note_op("ro-1")]).unwrap();
        let ro_backend =
            TestStoreBackend::new(Arc::clone(&shared_ro), Arc::clone(&clock_ro), true);
        let ro_store = Store::from_backend(ro_backend.clone());
        let ro_seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let rs = Arc::clone(&ro_seen);
        ro_store
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("ro_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let rs = Arc::clone(&rs);
                    async move {
                        let t = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                        rs.lock().unwrap().push(t);
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();
        let ro_hooks = Arc::clone(ro_store.hooks().unwrap());
        let ro_al = Arc::clone(ro_hooks.after_loop.as_ref().unwrap());
        let ro_auth = StoreServerAuth::unarmed().with_preinstalled_hooks(Arc::clone(&ro_hooks));
        let _ = build_authoritative_store(
            "dist-ro-pre".into(),
            ro_backend.clone(),
            None,
            &ro_auth,
            None,
            true,
        )
        .await
        .unwrap();
        let _ = build_authoritative_store(
            "dist-ro-shared".into(),
            ro_backend.clone(),
            Some(Arc::clone(&ro_hooks)),
            &StoreServerAuth::unarmed(),
            None,
            true,
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!ro_al.started.load(Ordering::Acquire));
        assert_eq!(ro_hooks.after_loop_fencing_token(), None);
        assert!(matches!(
            shared_ro.read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.into() }),
            Ok(StoreReadResult::Node(None))
        ));
        assert!(ro_seen.lock().unwrap().is_empty());

        // 3c. Cancelled loop does not spawn a tailer.
        let (clock_c, shared_c) = new_clocked_mem();
        let c_backend = TestStoreBackend::new(Arc::clone(&shared_c), Arc::clone(&clock_c), true);
        let c_store = Store::from_backend(c_backend.clone());
        c_store
            .mutate_hook_context(|ctx| {
                ctx.func(Func::on("c_after", [EVENT_STORE_COMMIT_AFTER], |_, _| async {
                    Ok(Output::default())
                }));
                Ok(())
            })
            .unwrap();
        let c_hooks = Arc::clone(c_store.hooks().unwrap());
        let c_al = Arc::clone(c_hooks.after_loop.as_ref().unwrap());
        c_hooks.cron_cancel.cancel();
        let _ = build_authoritative_store(
            "dist-cancelled".into(),
            c_backend.clone(),
            Some(Arc::clone(&c_hooks)),
            &StoreServerAuth::unarmed(),
            None,
            false,
        )
        .await
        .unwrap();
        assert!(!c_al.started.load(Ordering::Acquire));
        assert_eq!(c_hooks.after_loop_fencing_token(), None);

        // 3d. Dropped originating hooks.backend falls back to replay_after_cursor(backend).
        let (clock_d, shared_d) = new_clocked_mem();
        let orig_backend =
            TestStoreBackend::new(Arc::clone(&shared_d), Arc::clone(&clock_d), true);
        let orig_store = Store::from_backend(orig_backend.clone());
        orig_store
            .mutate_hook_context(|ctx| {
                ctx.func(Func::on("drop_after", [EVENT_STORE_COMMIT_AFTER], |_, _| async {
                    Ok(Output::default())
                }));
                Ok(())
            })
            .unwrap();
        let drop_hooks = Arc::clone(orig_store.hooks().unwrap());
        drop(orig_store);
        drop(orig_backend);
        assert_eq!(drop_hooks.backend.strong_count(), 0);

        let fresh_backend =
            TestStoreBackend::new(Arc::clone(&shared_d), Arc::clone(&clock_d), true);
        fresh_backend.fail_lease_read.store(true, Ordering::Release);
        let drop_auth =
            StoreServerAuth::unarmed().with_preinstalled_hooks(Arc::clone(&drop_hooks));
        let drop_err = match build_authoritative_store(
            "dist-dropped".into(),
            fresh_backend.clone(),
            None,
            &drop_auth,
            None,
            false,
        )
        .await
        {
            Ok(_) => panic!("expected fallback replay_after_cursor error to propagate"),
            Err(e) => e,
        };
        assert!(
            drop_err.contains("injected lease read failure"),
            "unexpected error: {drop_err}"
        );

        fresh_backend.fail_lease_read.store(false, Ordering::Release);
        let _ = build_authoritative_store(
            "dist-dropped".into(),
            fresh_backend.clone(),
            None,
            &drop_auth,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(drop_hooks.after_loop_fencing_token(), Some(1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn explicit_replay_after_cursor_and_shutdown_semantics() {
        use crate::rpc_server::{build_authoritative_store, StoreServerAuth};

        let (clock, shared) = new_clocked_mem();
        shared.commit(&[], &[put_note_op("exp-1")]).unwrap();
        let backend = TestStoreBackend::new(Arc::clone(&shared), Arc::clone(&clock), true);
        let store = Store::from_backend(backend.clone());
        let seen = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let sc = Arc::clone(&seen);
        store
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("exp_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let sc = Arc::clone(&sc);
                    async move {
                        let t = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                        let replay = inp.event.meta["replay"].as_bool().unwrap_or(false);
                        sc.lock().unwrap().push((t, replay));
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();

        // Explicit replay_after_cursor propagates lease-read errors and replays synchronously.
        backend.fail_lease_read.store(true, Ordering::Release);
        let err = store.replay_after_cursor().await.unwrap_err();
        assert!(err.contains("injected lease read failure"), "unexpected error: {err}");
        backend.fail_lease_read.store(false, Ordering::Release);

        let drained = store.replay_after_cursor().await.unwrap();
        assert_eq!(drained, 1);
        let hooks = Arc::clone(store.hooks().unwrap());
        assert_eq!(hooks.after_loop_fencing_token(), Some(1));
        assert_eq!(*seen.lock().unwrap(), vec![("exp-1".to_string(), true)]);

        // preinstalled_hooks without with_shutdown stays alive when child Store drops.
        let auth_no_sd = StoreServerAuth::unarmed().with_preinstalled_hooks(Arc::clone(&hooks));
        let child = build_authoritative_store(
            "dist-child".into(),
            backend.clone(),
            None,
            &auth_no_sd,
            None,
            false,
        )
        .await
        .unwrap();
        drop(child);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(hooks.after_loop_fencing_token(), Some(1));

        // Explicit with_shutdown releases lease in place on cancellation.
        let sd = CancellationToken::new();
        let auth_sd = StoreServerAuth::unarmed()
            .with_preinstalled_hooks(Arc::clone(&hooks))
            .with_shutdown(sd.clone());
        let _child2 = build_authoritative_store(
            "dist-child-sd".into(),
            backend.clone(),
            None,
            &auth_sd,
            None,
            false,
        )
        .await
        .unwrap();
        sd.cancel();
        wait_until(
            Duration::from_secs(2),
            || {
                hooks.after_loop_fencing_token().is_none()
                    && matches!(
                        shared.read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.into() }),
                        Ok(StoreReadResult::Node(Some(ref n)))
                            if n.body["holder_boot_id"] == ""
                                && n.body["expires_at_ms"] == 0
                                && n.body["fencing_token"] == 1
                    )
            },
            "explicit with_shutdown releasing lease in place",
        )
        .await;
    }

    #[derive(Clone)]
    enum AuthNodeOverride {
        Node(crate::backend::Node),
        Err(String),
        Unexpected,
    }

    struct AuthOverlayBackend {
        inner: MemoryBackend,
        node_reads: Mutex<Vec<String>>,
        member_reads: AtomicU64,
        overrides: Mutex<BTreeMap<String, AuthNodeOverride>>,
    }

    impl AuthOverlayBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                node_reads: Mutex::new(Vec::new()),
                member_reads: AtomicU64::new(0),
                overrides: Mutex::new(BTreeMap::new()),
            })
        }

        fn ensure_members(&self) {
            use crate::orm::{ColSpec, ColType};
            self.inner
                .ensure_table_spec(&TableSpec {
                    name: "store_members".into(),
                    primary_key: "principal".into(),
                    columns: vec![
                        ColSpec::new("principal", ColType::Text),
                        ColSpec::new("role", ColType::Text),
                        ColSpec::new("status", ColType::Text),
                    ],
                    indexes: Vec::new(),
                    versioned: true,
                })
                .unwrap();
        }

        fn seed_member(&self, principal: &str, role: &str, status: &str) {
            use crate::backend::SqlVal;
            self.ensure_members();
            self.inner
                .commit(
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text(principal.into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text(principal.into())),
                            ("role".into(), SqlVal::Text(role.into())),
                            ("status".into(), SqlVal::Text(status.into())),
                        ]),
                        actor: STORE_PRINCIPAL.into(),
                        silent: false,
                    }],
                )
                .unwrap();
        }

        fn set_override(&self, id: &str, ov: AuthNodeOverride) {
            self.overrides.lock().unwrap().insert(id.to_string(), ov);
        }

        fn clear_overrides(&self) {
            self.overrides.lock().unwrap().clear();
        }

        fn take_node_reads(&self) -> Vec<String> {
            std::mem::take(&mut *self.node_reads.lock().unwrap())
        }

        fn reset_counts(&self) {
            self.node_reads.lock().unwrap().clear();
            self.member_reads.store(0, Ordering::SeqCst);
        }
    }

    impl StoreBackend for AuthOverlayBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                self.node_reads.lock().unwrap().push(id.clone());
                if let Some(ov) = self.overrides.lock().unwrap().get(id).cloned() {
                    return match ov {
                        AuthNodeOverride::Node(n) => Ok(StoreReadResult::Node(Some(n))),
                        AuthNodeOverride::Err(e) => Err(e),
                        AuthNodeOverride::Unexpected => Ok(StoreReadResult::Nodes(Vec::new())),
                    };
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == "store_members" {
                self.member_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn raw_actor_node(id: &str, tags: &[&str], deleted: bool) -> crate::backend::Node {
        crate::backend::Node {
            id: id.to_string(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: STORE_PRINCIPAL.to_string(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        }
    }

    fn replay_batch() -> AfterBatch {
        AfterBatch {
            events: Vec::new(),
            head_seq: 1,
            before_emits: Vec::new(),
            depth: 1,
            replay: true,
            from_log: true,
            advance_cursor: false,
            fence_token: None,
            fence_lost: None,
            dispatched_count: None,
            root: RootCascade::new(),
            provenance: None,
            initiating_principal: None,
        }
    }

    fn mk_after_ev(seq: u64, actor: &str, kind: &str, target: &str, payload: Value) -> StoreEvent {
        StoreEvent {
            seq,
            created_at: 0,
            actor: actor.to_string(),
            kind: kind.to_string(),
            target: target.to_string(),
            payload,
            client_op_id: None,
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn m2_2a25_after_loop_revocation_and_zero_read_fallback() {
        use crate::backend::{
            resolve_human_auth_from_state, CommitPrivilege, SqlVal,
        };
        use crate::policy::STORE_META_NODE_ID;

        let empty_ctx = Context::new();
        let mut none_res_ctx = Context::new();
        none_res_ctx.extensions.insert(CommitAuthResolver::new(|_, _| Ok(None)));

        // Absent and empty store_members: Ok(None) with 0 StoreRead::Node reads (incl. store:meta).
        let be = AuthOverlayBackend::new();
        for create_empty in [false, true] {
            if create_empty {
                be.ensure_members();
            }
            for who in ["human:owner", "human:alice", "agent:alice--bot", "agent:team-bot"] {
                be.reset_counts();
                assert_eq!(resolve_caller_auth_with_fallback(be.as_ref(), &empty_ctx, who), Ok(None));
                assert!(be.take_node_reads().is_empty(), "empty={create_empty} who={who}");
                assert_eq!(
                    resolve_caller_auth_with_fallback(be.as_ref(), &none_res_ctx, who),
                    Ok(None)
                );
                assert!(be.take_node_reads().is_empty(), "none-res empty={create_empty} who={who}");
            }
        }

        // Empty store_members: resolve_human_auth_from_state records 0 TableVersion CAS pins.
        {
            let rec = Arc::new(super::super::BeforeStateRecorder::new(
                Arc::clone(&be) as Arc<dyn StoreBackend>,
            ));
            let sf = Some(rec.as_state_fn());
            be.reset_counts();
            assert_eq!(
                resolve_human_auth_from_state("human:alice", &sf).await.unwrap(),
                (false, CommitPrivilege::Owner)
            );
            assert_eq!(be.take_node_reads(), vec![STORE_META_NODE_ID.to_string()]);
            let snap = rec.finish();
            assert!(
                !snap.preconditions.iter().any(|p| matches!(p, Precondition::TableVersion { .. })),
                "empty table must not record TableVersion: {:?}",
                snap.preconditions
            );
        }

        // store:meta-only MultiUser: resolve_human_auth_from_state rejects CI default human and
        // non-human principals before reading node:<caller>.
        {
            let mu = AuthOverlayBackend::new();
            mu.inner
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(STORE_META_NODE_ID.into()),
                        tags: vec!["kind:policy".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({ "multi_user": true }),
                    }],
                )
                .unwrap();
            for bad in ["human:owner", " human:OWNER ", "HUMAN:Owner", "agent:bot"] {
                mu.set_override(
                    bad.trim(),
                    AuthNodeOverride::Node(raw_actor_node(bad.trim(), &["role:owner"], false)),
                );
                let rec = Arc::new(super::super::BeforeStateRecorder::new(
                    Arc::clone(&mu) as Arc<dyn StoreBackend>,
                ));
                let sf = Some(rec.as_state_fn());
                mu.reset_counts();
                assert_eq!(
                    resolve_human_auth_from_state(bad, &sf).await.unwrap(),
                    (true, CommitPrivilege::None),
                    "bad={bad:?}"
                );
                assert_eq!(
                    mu.take_node_reads(),
                    vec![STORE_META_NODE_ID.to_string()],
                    "must skip actor node read for {bad:?}"
                );
            }
        }

        // Populated store_members: already-untrusted and non-actor principals perform 0 Node reads.
        for (p, r, s) in [
            ("human:alice", "owner", "active"),
            ("human:alice+1", "owner", "active"),
            ("human:carol", "admin", "active"),
            ("human:bob", "member", "active"),
            ("human:guest", "guest", "active"),
            ("human:susp", "owner", "suspended"),
            ("human:rev", "admin", "revoked"),
            ("human:owner", "owner", "active"),
            ("human:OWNER", "owner", "active"),
        ] {
            be.seed_member(p, r, s);
        }
        for who in [
            "human:guest",
            "human:susp",
            "human:rev",
            "human:unlisted",
            "human:owner",
            "human:OWNER",
            "agent:guest--bot",
            "agent:owner--bot",
        ] {
            be.reset_counts();
            let auth = resolve_caller_auth_with_fallback(be.as_ref(), &empty_ctx, who)
                .unwrap()
                .expect("populated");
            assert_eq!(auth.privilege, CommitPrivilege::None, "{who}");
            assert_eq!(auth.provenance, Some(CommitProvenance::UntrustedData), "{who}");
            assert!(be.take_node_reads().is_empty(), "0 Node reads for {who}");
        }
        for non_actor in ["HUMAN:Owner", "store"] {
            be.reset_counts();
            let auth = resolve_caller_auth_with_fallback(be.as_ref(), &empty_ctx, non_actor)
                .unwrap()
                .expect("populated");
            assert_eq!(auth.privilege, CommitPrivilege::None, "{non_actor}");
            assert_eq!(auth.provenance, None, "{non_actor}");
            assert!(be.take_node_reads().is_empty(), "0 Node reads for {non_actor}");
        }

        // Populated store_members: resolve_human_auth_from_state records TableVersion CAS via ?pk=,
        // skips node:<caller> for member, and skips ?pk= + node:<caller> for HUMAN:Owner.
        {
            let rec = Arc::new(super::super::BeforeStateRecorder::new(
                Arc::clone(&be) as Arc<dyn StoreBackend>,
            ));
            let sf = Some(rec.as_state_fn());
            be.reset_counts();
            assert_eq!(
                resolve_human_auth_from_state("human:alice+1", &sf).await.unwrap(),
                (true, CommitPrivilege::Owner)
            );
            assert_eq!(be.take_node_reads(), vec!["human:alice+1".to_string()]);
            let snap = rec.finish();
            assert!(
                snap.preconditions.contains(&Precondition::TableVersion {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:alice+1".into()),
                    expected: 1,
                }),
                "expected TableVersion CAS pin: {:?}",
                snap.preconditions
            );

            let rec_mem = Arc::new(super::super::BeforeStateRecorder::new(
                Arc::clone(&be) as Arc<dyn StoreBackend>,
            ));
            let sf_mem = Some(rec_mem.as_state_fn());
            be.reset_counts();
            assert_eq!(
                resolve_human_auth_from_state("human:bob", &sf_mem).await.unwrap(),
                (true, CommitPrivilege::None)
            );
            assert!(be.take_node_reads().is_empty(), "member skips node read");
            assert!(rec_mem.finish().preconditions.contains(&Precondition::TableVersion {
                table: "store_members".into(),
                pk: SqlVal::Text("human:bob".into()),
                expected: 1,
            }));

            let rec_def = Arc::new(super::super::BeforeStateRecorder::new(
                Arc::clone(&be) as Arc<dyn StoreBackend>,
            ));
            let sf_def = Some(rec_def.as_state_fn());
            be.reset_counts();
            assert_eq!(
                resolve_human_auth_from_state("HUMAN:Owner", &sf_def).await.unwrap(),
                (true, CommitPrivilege::None)
            );
            assert!(be.take_node_reads().is_empty(), "HUMAN:Owner skips node read");
            assert!(rec_def.finish().preconditions.is_empty(), "HUMAN:Owner skips ?pk=");
        }

        // All 4 revocation tags (incl. raw unnormalized) clamp owner/admin/member, owned agent,
        // and unprefixed agent; deleted node does not revoke.
        let batch = replay_batch();
        let rev_tags = [
            "disabled",
            "status:suspended",
            "role:revoked",
            "rbac:denied",
            " DISABLED ",
            "Role:Revoked",
            " Status:Suspended ",
            " RBAC:DENIED ",
        ];
        for (who, want_priv, want_prov) in [
            ("human:alice", CommitPrivilege::Owner, CommitProvenance::Directive),
            ("human:carol", CommitPrivilege::Admin, CommitProvenance::Request),
            ("human:bob", CommitPrivilege::None, CommitProvenance::Request),
        ] {
            for tag in rev_tags {
                be.clear_overrides();
                be.set_override(who, AuthNodeOverride::Node(raw_actor_node(who, &[tag], false)));
                for ctx in [&empty_ctx, &none_res_ctx] {
                    let auth = resolve_caller_auth_with_fallback(be.as_ref(), ctx, who)
                        .unwrap()
                        .expect("populated");
                    assert_eq!(auth.privilege, CommitPrivilege::None, "{who} tag={tag:?}");
                    assert_eq!(
                        auth.provenance,
                        Some(CommitProvenance::UntrustedData),
                        "{who} tag={tag:?}"
                    );
                    let mut cache = HashMap::new();
                    let ev = mk_after_ev(1, who, "node.put", "node:n1", json!({}));
                    let (prov, init) =
                        resolve_after_event_provenance(be.as_ref(), ctx, &batch, &ev, &mut cache);
                    assert_eq!(prov, Some(CommitProvenance::UntrustedData), "{who} tag={tag:?}");
                    assert_eq!(init.as_deref(), Some(who));
                }
            }
            be.clear_overrides();
            be.set_override(
                who,
                AuthNodeOverride::Node(raw_actor_node(who, &[" DISABLED ", "Role:Revoked"], true)),
            );
            let auth = resolve_caller_auth_with_fallback(be.as_ref(), &empty_ctx, who)
                .unwrap()
                .expect("populated");
            assert_eq!((auth.privilege, auth.provenance), (want_priv, Some(want_prov)), "{who}");
            let mut cache = HashMap::new();
            let ev = mk_after_ev(2, who, "node.put", "node:n1", json!({}));
            let (prov, _) =
                resolve_after_event_provenance(be.as_ref(), &empty_ctx, &batch, &ev, &mut cache);
            assert_eq!(prov, Some(want_prov), "deleted node must not revoke {who}");
        }

        // Owned agent: revoked controller or revoked agent clamps; active stays Request.
        for revoked_id in ["human:alice", "agent:alice--bot"] {
            be.clear_overrides();
            be.set_override(
                revoked_id,
                AuthNodeOverride::Node(raw_actor_node(revoked_id, &["Role:Revoked"], false)),
            );
            be.reset_counts();
            let mut cache = HashMap::new();
            let ev = mk_after_ev(3, "agent:alice--bot", "node.put", "node:n2", json!({}));
            let (prov, init) =
                resolve_after_event_provenance(be.as_ref(), &empty_ctx, &batch, &ev, &mut cache);
            assert_eq!(prov, Some(CommitProvenance::UntrustedData), "revoked={revoked_id}");
            assert_eq!(init.as_deref(), Some("human:alice"));
            let want_reads = if revoked_id == "human:alice" {
                vec!["human:alice".to_string()]
            } else {
                vec!["human:alice".to_string(), "agent:alice--bot".to_string()]
            };
            assert_eq!(be.take_node_reads(), want_reads, "revoked={revoked_id}");
        }

        // Unprefixed agent in resolve_caller_auth_with_fallback.
        be.clear_overrides();
        let active_team = resolve_caller_auth_with_fallback(be.as_ref(), &empty_ctx, "agent:team-bot")
            .unwrap()
            .expect("populated");
        assert_eq!((active_team.privilege, active_team.provenance), (CommitPrivilege::None, None));
        be.set_override(
            "agent:team-bot",
            AuthNodeOverride::Node(raw_actor_node("agent:team-bot", &[" DISABLED "], false)),
        );
        let rev_team = resolve_caller_auth_with_fallback(be.as_ref(), &empty_ctx, "agent:team-bot")
            .unwrap()
            .expect("populated");
        assert_eq!(
            (rev_team.privilege, rev_team.provenance),
            (CommitPrivilege::None, Some(CommitProvenance::UntrustedData))
        );

        // Node read Err and unexpected StoreReadResult fail closed (Err on helper, UntrustedData on
        // resolve_after_event_provenance).
        for (actor, fault_id) in [
            ("human:alice", "human:alice"),
            ("agent:alice--bot", "human:alice"),
            ("agent:alice--bot", "agent:alice--bot"),
        ] {
            for ov in [AuthNodeOverride::Err("boom".into()), AuthNodeOverride::Unexpected] {
                be.clear_overrides();
                be.set_override(fault_id, ov);
                assert!(
                    resolve_caller_auth_with_fallback(be.as_ref(), &empty_ctx, actor).is_err(),
                    "actor={actor} fault={fault_id}"
                );
                let mut cache = HashMap::new();
                let ev = mk_after_ev(4, actor, "node.put", "node:n3", json!({}));
                let (prov, init) =
                    resolve_after_event_provenance(be.as_ref(), &empty_ctx, &batch, &ev, &mut cache);
                assert_eq!(prov, Some(CommitProvenance::UntrustedData), "actor={actor} fault={fault_id}");
                assert_eq!(init, None);
            }
        }
    }

    #[test]
    fn m2_2a25_after_loop_actor_cache_invalidation() {
        let be = AuthOverlayBackend::new();
        be.seed_member("human:alice", "owner", "active");
        let ctx = Context::new();
        let batch = replay_batch();

        let prime = |cache: &mut HashMap<String, (Option<CommitProvenance>, Option<String>)>| {
            be.clear_overrides();
            cache.clear();
            let (pa, _) = resolve_after_event_provenance(
                be.as_ref(),
                &ctx,
                &batch,
                &mk_after_ev(1, "human:alice", "node.put", "node:note-1", json!({})),
                cache,
            );
            let (pb, _) = resolve_after_event_provenance(
                be.as_ref(),
                &ctx,
                &batch,
                &mk_after_ev(2, "agent:alice--bot", "node.put", "node:note-2", json!({})),
                cache,
            );
            assert_eq!(pa, Some(CommitProvenance::Directive));
            assert_eq!(pb, Some(CommitProvenance::Request));
            assert_eq!(cache.len(), 2);
            be.reset_counts();
        };

        // Unrelated events keep actor_cache intact with 0 backend re-reads.
        let mut cache = HashMap::new();
        prime(&mut cache);
        for (kind, target, payload) in [
            ("node.put", "node:note-3", json!({})),
            ("node.put", "note-4", json!({})),
            ("msg", "agent:alice--bot", json!({})),
            ("table.put", "other_table:k1", json!({ "table": "other_table" })),
        ] {
            let _ = resolve_after_event_provenance(
                be.as_ref(),
                &ctx,
                &batch,
                &mk_after_ev(3, "agent:alice--bot", kind, target, payload),
                &mut cache,
            );
            assert_eq!(cache.len(), 2, "kept cached for {kind} {target}");
            assert_eq!(be.member_reads.load(Ordering::SeqCst), 0, "0 member reads for {kind} {target}");
            assert!(be.take_node_reads().is_empty(), "0 node reads for {kind} {target}");
        }

        // Every auth-relevant event clears actor_cache and forces re-resolution of revoked agent.
        let mut cases: Vec<(&str, &str, Value)> = Vec::new();
        for kind in ["node.put", "node.tags_added", "node.deleted"] {
            for target in [
                "agent:alice--bot",
                "node:agent:alice--bot",
                " node:agent:alice--bot ",
                "human:alice",
                "node:human:alice",
                " human:alice ",
            ] {
                cases.push((kind, target, json!({})));
            }
        }
        cases.extend([
            ("node.put", "store:meta", json!({})),
            ("node.put", "node:store:meta", json!({})),
            ("node.put", " store:meta ", json!({})),
            ("table.put", "store_members:human:alice", json!({})),
            ("table.patch", " store_members:human:alice ", json!({})),
            ("table.deleted", "table:store_members:human:alice", json!({})),
            ("table.put", " table:store_members:human:alice ", json!({})),
            ("table.put", " store_members ", json!({})),
            ("table.put", "other", json!({ "table": "store_members" })),
            ("table.put", "other", json!({ "table": " store_members " })),
        ]);
        for (kind, target, payload) in cases {
            prime(&mut cache);
            be.set_override(
                "agent:alice--bot",
                AuthNodeOverride::Node(raw_actor_node("agent:alice--bot", &[" DISABLED "], false)),
            );
            let _ = resolve_after_event_provenance(
                be.as_ref(),
                &ctx,
                &batch,
                &mk_after_ev(4, STORE_PRINCIPAL, kind, target, payload.clone()),
                &mut cache,
            );
            assert!(
                cache.is_empty(),
                "actor_cache must clear on kind={kind} target={target:?} payload={payload}"
            );
            let (prov, _) = resolve_after_event_provenance(
                be.as_ref(),
                &ctx,
                &batch,
                &mk_after_ev(5, "agent:alice--bot", "node.put", "node:note-5", json!({})),
                &mut cache,
            );
            assert_eq!(
                prov,
                Some(CommitProvenance::UntrustedData),
                "re-resolved agent must clamp after kind={kind} target={target:?} payload={payload}"
            );
        }
    }
}

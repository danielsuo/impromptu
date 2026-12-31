//! Shared SSE pre-spawn auth, response headers, cancellation-bounded producer
//! spawning, and backpressure-fenced frame delivery.

use crate::auth::{
    check_auth_backend_active, identity_revocation_token, is_store_member_active_async,
    AuthBackend, AuthError, AuthenticatedIdentity,
};
use crate::config::{ApiError, DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use crate::scopes::{check_scoped_store_live, MAX_SCOPE_EXPIRY_SLEEP_MS};
use crate::server::{run_blocking, AppState};
use crate::sse::SubscriberCursor;
use axum::http::{header, HeaderName, HeaderValue};
use axum::response::sse::Event;
use axum::response::Response;
use impromptu_core::state::StoreBackend;
use impromptu_store::Store;
use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// Computes the next bounded sleep until `expires_at_ms`, capped at
/// [`MAX_SCOPE_EXPIRY_SLEEP_MS`]. Never invokes `backend.now_ms()` when
/// `expires_at_ms` is `None`.
pub(crate) fn expiry_sleep_dur(
    expires_at_ms: Option<i64>,
    backend: &dyn StoreBackend,
) -> Option<Duration> {
    let exp = expires_at_ms?;
    let rem_ms = exp.saturating_sub(backend.now_ms());
    if rem_ms <= 0 {
        Some(Duration::ZERO)
    } else {
        Some(Duration::from_millis(
            rem_ms.min(MAX_SCOPE_EXPIRY_SLEEP_MS) as u64,
        ))
    }
}

/// Checks `identity.is_expired_at` against `backend.now_ms()` only when
/// `identity.expires_at_ms` is `Some`.
pub(crate) fn is_identity_expired(
    identity: &AuthenticatedIdentity,
    backend: &dyn StoreBackend,
) -> bool {
    identity.expires_at_ms.is_some() && identity.is_expired_at(backend.now_ms())
}

fn is_revoked(revoke_token: Option<&CancellationToken>) -> bool {
    revoke_token.is_some_and(CancellationToken::is_cancelled)
}

/// Waits until `revoke_token` is cancelled, or stays pending when `None`.
pub(crate) async fn wait_cancelled(revoke_token: Option<&CancellationToken>) {
    match revoke_token {
        Some(tok) => tok.cancelled().await,
        None => std::future::pending().await,
    }
}

/// Sleeps for `dur`, or stays pending when `None`.
pub(crate) async fn sleep_opt(dur: Option<Duration>) {
    match dur {
        Some(d) => tokio::time::sleep(d).await,
        None => std::future::pending().await,
    }
}

/// Returns the earlier of `identity.expires_at_ms` and any bound `scoped_store`
/// token expiry, skipping `backend.now_ms()` when neither has an expiry.
pub(super) fn subscriber_expiry_sleep_dur(
    identity: &AuthenticatedIdentity,
    backend: &dyn StoreBackend,
    scoped: Option<&Store>,
) -> Option<Duration> {
    let id_dur = expiry_sleep_dur(identity.expires_at_ms, backend);
    if id_dur == Some(Duration::ZERO) {
        return id_dur;
    }
    let scope_dur = scoped.and_then(|store| {
        let exp = store.scope_token()?.expires_at_ms();
        expiry_sleep_dur(Some(exp), store.backend().as_ref())
    });
    match (id_dur, scope_dur) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Fetches the live revocation token before checking cancellation, expiry, and
/// `check_auth_backend_active`, closing the window where a credential is revoked
/// (and its cancel handle removed) between auth middleware and SSE spawn.
pub(crate) async fn prepare_sse_auth(
    auth_backend: &dyn AuthBackend,
    identity: &AuthenticatedIdentity,
    backend: &dyn StoreBackend,
) -> Result<Option<CancellationToken>, ApiError> {
    let revoke_token = identity_revocation_token(auth_backend, identity);
    if is_revoked(revoke_token.as_ref()) {
        return Err(ApiError::unauthorized("credential revoked"));
    }
    let now_ms = backend.now_ms();
    if identity.is_expired_at(now_ms) {
        return Err(ApiError::unauthorized("credential expired"));
    }
    match check_auth_backend_active(auth_backend, identity, now_ms).await {
        Ok(true) => Ok(revoke_token),
        Err(AuthError::Internal(_)) => Err(ApiError::internal()),
        Ok(false) | Err(_) => Err(ApiError::unauthorized("credential revoked")),
    }
}

/// Applies canonical non-cacheable, unbuffered SSE response headers.
pub(crate) fn apply_sse_headers(resp: &mut Response) {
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
}

/// Spawns a boxed SSE producer raced `biased;` against server `shutdown` and
/// optional credential `revoke_token` so stalled awaits drop immediately.
pub(crate) fn spawn_sse_producer<F>(
    shutdown: CancellationToken,
    revoke_token: Option<CancellationToken>,
    producer: F,
) where
    F: Future<Output = ()> + Send + 'static,
{
    let producer = Box::pin(producer);
    tokio::spawn(async move {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {}
            () = wait_cancelled(revoke_token.as_ref()) => {}
            () = producer => {}
        }
    });
}

pub(super) async fn is_scoped_store_live_async(scoped: Option<&Store>) -> bool {
    let Some(store) = scoped.cloned() else {
        return true;
    };
    run_blocking(move || check_scoped_store_live(&store))
        .await
        .is_ok()
}

pub(super) enum FencedSend {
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

/// Enqueues one SSE frame for `/api/v1/events` only while `revoke_token` is
/// uncancelled, `identity` is unexpired, `acl_epoch == expected_acl`, and any
/// bound `scoped_store` remains live.
///
/// The uncontended `try_reserve()` path avoids subscribing to `acl_epoch_tx`
/// or issuing Store reads (and skips `backend.now_ms()` when
/// `identity.expires_at_ms` is `None` and no `scoped_store` is bound). On
/// backpressure, `acl_epoch_rx` is subscribed lazily and `tx.reserve()` races
/// against revocation, ACL epoch changes, expiry, and scope epoch changes; any
/// acquired permit is dropped before awaiting an async scope liveness check,
/// and all fences are re-checked synchronously before `permit.send`.
pub(super) async fn send_fenced_frame(
    state: &AppState,
    expected_acl: u64,
    sub: &mut SubscriberCursor,
    acl_epoch_rx: &mut Option<watch::Receiver<u64>>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    frame: Event,
) -> FencedSend {
    let hub = &state.sse_hub;
    let backend = state.store.backend().as_ref();
    loop {
        if is_revoked(sub.revoke_token.as_ref()) || is_identity_expired(&sub.identity, backend) {
            return FencedSend::Closed;
        }
        if hub.acl_epoch() != expected_acl {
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
                if is_revoked(sub.revoke_token.as_ref()) {
                    return FencedSend::Closed;
                }
                if hub.acl_epoch() != expected_acl {
                    return FencedSend::AclChanged;
                }
                let expiry_sleep = subscriber_expiry_sleep_dur(
                    &sub.identity,
                    backend,
                    sub.scoped_store.as_ref(),
                );
                if expiry_sleep == Some(Duration::ZERO) {
                    return FencedSend::Closed;
                }
                let has_scoped = sub.scoped_store.is_some();
                tokio::select! {
                    biased;
                    () = wait_cancelled(sub.revoke_token.as_ref()) => {
                        return FencedSend::Closed;
                    }
                    acl_res = acl_rx.changed() => {
                        if acl_res.is_err() {
                            return FencedSend::Closed;
                        }
                        if hub.acl_epoch() != expected_acl {
                            return FencedSend::AclChanged;
                        }
                        continue;
                    }
                    () = sleep_opt(expiry_sleep) => {
                        if is_identity_expired(&sub.identity, backend)
                            || !is_scoped_store_live_async(sub.scoped_store.as_ref()).await
                        {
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
        if is_identity_expired(&sub.identity, backend)
            || is_revoked(sub.revoke_token.as_ref())
            || acl_epoch_rx
                .as_ref()
                .is_some_and(|rx| rx.has_changed().is_err())
        {
            return FencedSend::Closed;
        }
        if hub.acl_epoch() != expected_acl {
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

/// Shared caller/liveness context for `watch`-fenced SSE streams (`traces`,
/// `relay`).
#[derive(Clone, Copy)]
pub(crate) struct WatchFenceCtx<'a> {
    pub(crate) backend: &'a Arc<dyn StoreBackend>,
    pub(crate) server_mu: bool,
    pub(crate) identity: &'a AuthenticatedIdentity,
    pub(crate) revoke_token: Option<&'a CancellationToken>,
}

pub(crate) enum AclSettle {
    Unchanged,
    Changed,
    Closed,
}

/// Drains any pending `acl_epoch_rx` advances (or starts immediately when
/// `must_check` is `true`, e.g. after `acl_epoch_rx.changed()` already marked
/// the new epoch seen), invalidating any per-identity authorizer and
/// re-verifying revocation, identity expiry (via `backend.now_ms()`), and store
/// membership until `acl_epoch_rx` settles.
pub(crate) async fn settle_acl_epoch(
    ctx: &WatchFenceCtx<'_>,
    acl_epoch_rx: &mut watch::Receiver<u64>,
    mut must_check: bool,
) -> AclSettle {
    let mut changed = false;
    loop {
        if is_revoked(ctx.revoke_token) || is_identity_expired(ctx.identity, ctx.backend.as_ref()) {
            return AclSettle::Closed;
        }
        if !must_check {
            match acl_epoch_rx.has_changed() {
                Ok(false) => {
                    return if changed {
                        AclSettle::Changed
                    } else {
                        AclSettle::Unchanged
                    };
                }
                Err(_) => return AclSettle::Closed,
                Ok(true) => {
                    let _ = *acl_epoch_rx.borrow_and_update();
                }
            }
        }
        must_check = false;
        changed = true;
        if let Some(authz) = ctx.identity.read_authorizer.as_ref() {
            authz.invalidate_all();
        }
        if !is_store_member_active_async(ctx.backend, ctx.server_mu, ctx.identity, false).await {
            return AclSettle::Closed;
        }
    }
}

pub(crate) enum WatchFencedSend {
    Sent,
    AclChanged { already_seen: bool },
    Closed,
}

/// Enqueues one frame only while `revoke_token` is uncancelled, `identity` is
/// unexpired, and `acl_epoch_rx` has not advanced or closed, re-checking all
/// three synchronously right before `permit.send`.
pub(crate) async fn send_fenced_watch_frame(
    ctx: &WatchFenceCtx<'_>,
    acl_epoch_rx: &mut watch::Receiver<u64>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    frame: Result<Event, Infallible>,
) -> WatchFencedSend {
    let backend = ctx.backend.as_ref();
    loop {
        if is_revoked(ctx.revoke_token) || is_identity_expired(ctx.identity, backend) {
            return WatchFencedSend::Closed;
        }
        match acl_epoch_rx.has_changed() {
            Ok(false) => {}
            Ok(true) => {
                return WatchFencedSend::AclChanged {
                    already_seen: false,
                };
            }
            Err(_) => return WatchFencedSend::Closed,
        }
        let permit = match tx.try_reserve() {
            Ok(permit) => permit,
            Err(mpsc::error::TrySendError::Closed(())) => return WatchFencedSend::Closed,
            Err(mpsc::error::TrySendError::Full(())) => {
                let expiry_sleep = expiry_sleep_dur(ctx.identity.expires_at_ms, backend);
                if expiry_sleep == Some(Duration::ZERO) {
                    return WatchFencedSend::Closed;
                }
                tokio::select! {
                    biased;
                    () = wait_cancelled(ctx.revoke_token) => {
                        return WatchFencedSend::Closed;
                    }
                    acl_res = acl_epoch_rx.changed() => {
                        return match acl_res {
                            Ok(()) => WatchFencedSend::AclChanged { already_seen: true },
                            Err(_) => WatchFencedSend::Closed,
                        };
                    }
                    () = sleep_opt(expiry_sleep) => {
                        if is_identity_expired(ctx.identity, backend) {
                            return WatchFencedSend::Closed;
                        }
                        continue;
                    }
                    res = tx.reserve() => match res {
                        Ok(permit) => permit,
                        Err(_) => return WatchFencedSend::Closed,
                    },
                }
            }
        };
        if is_identity_expired(ctx.identity, backend) || is_revoked(ctx.revoke_token) {
            return WatchFencedSend::Closed;
        }
        return match acl_epoch_rx.has_changed() {
            Ok(false) => {
                permit.send(frame);
                WatchFencedSend::Sent
            }
            Ok(true) => WatchFencedSend::AclChanged {
                already_seen: false,
            },
            Err(_) => WatchFencedSend::Closed,
        };
    }
}

/// Sends a best-effort heartbeat via [`send_fenced_watch_frame`], aborting the
/// stale heartbeat on `acl_epoch` advance and returning `true` only if the
/// stream remains live after [`settle_acl_epoch`].
pub(crate) async fn send_fenced_watch_heartbeat(
    ctx: &WatchFenceCtx<'_>,
    acl_epoch_rx: &mut watch::Receiver<u64>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    frame: Result<Event, Infallible>,
) -> bool {
    match send_fenced_watch_frame(ctx, acl_epoch_rx, tx, frame).await {
        WatchFencedSend::Sent => true,
        WatchFencedSend::AclChanged { already_seen } => {
            !matches!(
                settle_acl_epoch(ctx, acl_epoch_rx, already_seen).await,
                AclSettle::Closed
            )
        }
        WatchFencedSend::Closed => false,
    }
}

/// Sends a frame that must be preserved across benign `acl_epoch` advances
/// (such as a relay `ui_drive_req`), retrying after [`settle_acl_epoch`] while
/// the caller remains active and closing without enqueueing otherwise.
pub(crate) async fn send_fenced_watch_frame_retry(
    ctx: &WatchFenceCtx<'_>,
    acl_epoch_rx: &mut watch::Receiver<u64>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    event_name: &str,
    data: &str,
) -> bool {
    loop {
        let frame = Ok(Event::default().event(event_name).data(data));
        match send_fenced_watch_frame(ctx, acl_epoch_rx, tx, frame).await {
            WatchFencedSend::Sent => return true,
            WatchFencedSend::AclChanged { already_seen } => {
                if matches!(
                    settle_acl_epoch(ctx, acl_epoch_rx, already_seen).await,
                    AclSettle::Closed
                ) {
                    return false;
                }
            }
            WatchFencedSend::Closed => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthContext, AuthCredential, AuthScope};
    use crate::relay::{RelayHub, UI_DRIVE_SSE_EVENT};
    use crate::server::tests::RecordingAcl;
    use crate::sse::tests::{setup_sse_fixture, spawn_sse_drain};
    use crate::sse::{build_sse_frame, drain_subscriber_once, send_subscriber_heartbeat, SseHub};
    use crate::traces::tests::fence_support::{
        decode_event, make_gate, make_state, peer_id, put_node, seed_member, wait_until_full, Gate,
        HookBackend, ToggleAcl,
    };
    use crate::traces::tests::{all_query, append_trace_entries, setup_trace_fixture};
    use crate::traces::{drain_traces_once, TraceConfig, TraceDrainCtx, TraceHub};
    use async_trait::async_trait;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use impromptu_core::state::{
        CommitError, CommitOp, CommitResult, Handle, Precondition, StoreRead, StoreReadResult,
        StoreSubscription, TableSchema, TableSpec,
    };
    use impromptu_store::StoreSessionAuth;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    const WAIT: Duration = Duration::from_secs(2);

    fn spawn_trace_drain(
        hub: Arc<TraceHub>,
        backend: Arc<dyn StoreBackend>,
        auth: AuthContext,
        revoke_token: Option<CancellationToken>,
        mut cursor: u64,
        mut acl_rx: watch::Receiver<u64>,
        tx: mpsc::Sender<Result<Event, Infallible>>,
    ) -> tokio::task::JoinHandle<(bool, u64)> {
        tokio::spawn(async move {
            let ctx = TraceDrainCtx {
                hub: &hub,
                backend: &backend,
                server_mu: true,
                auth: &auth,
                revoke_token: revoke_token.as_ref(),
                query: all_query(16),
            };
            let ok = drain_traces_once(&ctx, &mut cursor, &mut acl_rx, &tx).await;
            (ok, cursor)
        })
    }

    type SseItem = Result<Event, Infallible>;

    fn full_channel() -> (mpsc::Sender<SseItem>, mpsc::Receiver<SseItem>) {
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(Ok(build_sse_frame(None, "hello", &json!({})).unwrap()))
            .unwrap();
        (tx, rx)
    }

    async fn assert_only_hello(mut rx: mpsc::Receiver<Result<Event, Infallible>>, label: &str) {
        assert_eq!(
            decode_event(rx.recv().await.unwrap().unwrap()).await.0,
            "hello",
            "{label}: missing sentinel"
        );
        assert!(
            rx.recv().await.is_none(),
            "{label}: pending frame must not be enqueued"
        );
    }

    struct SnapshotGateBackend {
        inner: HookBackend,
        snap_gate: Mutex<Option<Gate>>,
        empty_next_snap: AtomicBool,
    }

    impl SnapshotGateBackend {
        fn new(now_ms: i64) -> Self {
            Self {
                inner: HookBackend::new(now_ms),
                snap_gate: Mutex::new(None),
                empty_next_snap: AtomicBool::new(false),
            }
        }
    }

    impl StoreBackend for SnapshotGateBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn commit(&self, p: &[Precondition], o: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(p, o)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let is_snap = matches!(req, StoreRead::Snapshot { .. });
            let mut res = self.inner.read(req)?;
            if is_snap {
                if let Some((entered, release)) = self.snap_gate.lock().unwrap().take() {
                    let _ = entered.send(());
                    let _ = release.recv();
                }
                if self.empty_next_snap.swap(false, Ordering::AcqRel) {
                    if let StoreReadResult::Snapshot(ref mut snap) = res {
                        for item in &mut snap.results {
                            if let StoreReadResult::Events(evs) = item {
                                evs.clear();
                            }
                        }
                    }
                }
            }
            Ok(res)
        }
        fn try_read_table_spec(
            &self,
            s: &TableSpec,
            r: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(s, r)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    #[tokio::test]
    async fn ec1_sse_and_trace_drains_close_on_revoke_and_expiry_without_acl_bump() {
        // SSE store_event: revoke_token and identity.expires_at_ms timer on full tx, 0 acl bumps.
        for mode in ["revoke", "expiry"] {
            let (be, _acl, state, pol, mut sub, seqs) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1", "n:2"], &["doc"])
                    .await;
            let tok = CancellationToken::new();
            sub.revoke_token = Some(tok.clone());
            if mode == "expiry" {
                sub.identity.expires_at_ms = Some(1_025);
            }
            let (tx, mut rx) = mpsc::channel(1);
            let handle = spawn_sse_drain(&state, pol, sub, tx);
            wait_until_full(&rx, 1).await;
            if mode == "revoke" {
                tok.cancel();
            } else {
                be.now_override.store(1_025, Ordering::Release);
            }
            let (ok, sub) = tokio::time::timeout(WAIT, handle)
                .await
                .unwrap_or_else(|_| panic!("sse store_event {mode}: hung on full tx"))
                .unwrap();
            assert!(!ok && sub.cursor == seqs[0], "sse store_event {mode}");
            assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(seqs[0]));
            assert!(rx.recv().await.is_none(), "sse store_event {mode}: leaked ev2");
        }

        // SSE resync: revoke_token and identity.expires_at_ms timer on full tx, 0 extra acl bumps.
        for mode in ["revoke", "expiry"] {
            let (be, _acl, state, pol, mut sub, _seqs) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1"], &["doc"]).await;
            let tok = CancellationToken::new();
            sub.revoke_token = Some(tok.clone());
            if mode == "expiry" {
                sub.identity.expires_at_ms = Some(1_025);
            }
            sub.cursor = 99;
            let (tx, rx) = full_channel();
            let handle = spawn_sse_drain(&state, pol, sub, tx);
            tokio::task::yield_now().await;
            if mode == "revoke" {
                tok.cancel();
            } else {
                be.now_override.store(1_025, Ordering::Release);
            }
            let (ok, sub) = tokio::time::timeout(WAIT, handle)
                .await
                .unwrap_or_else(|_| panic!("sse resync {mode}: hung on full tx"))
                .unwrap();
            assert!(!ok && sub.cursor == 99 && sub.cache.is_empty(), "sse resync {mode}");
            assert_only_hello(rx, &format!("sse resync {mode}")).await;
        }

        // Trace drain: already-expired Some(0) closes at cursor == 0 with 0 frames.
        let (be, _acl, hub, mut auth) = setup_trace_fixture(&["n:1", "n:2"]);
        auth.identity.expires_at_ms = Some(0);
        let (_acl_tx, acl_rx) = watch::channel(1u64);
        let (tx, mut rx) = mpsc::channel(4);
        let (ok, cursor) = spawn_trace_drain(hub, be, auth, None, 0, acl_rx, tx)
            .await
            .unwrap();
        assert!(!ok && cursor == 0, "already-expired trace drain must close at 0");
        assert!(rx.recv().await.is_none(), "already-expired trace drain emitted frame");

        // Trace frame and resync: revoke_token and expiry on full tx, 0 acl bumps.
        for kind in ["trace", "resync"] {
            for mode in ["revoke", "expiry"] {
                let (be, _acl, hub, mut auth) = setup_trace_fixture(&["n:1", "n:2"]);
                let now = be.now_override.load(Ordering::Acquire);
                let tok = CancellationToken::new();
                if mode == "expiry" {
                    auth.identity.expires_at_ms = Some(now + 25);
                }
                let (_acl_tx, acl_rx) = watch::channel(1u64);
                let (tx, mut rx) = if kind == "trace" {
                    mpsc::channel(1)
                } else {
                    full_channel()
                };
                let start = if kind == "trace" { 0 } else { 99 };
                let handle = spawn_trace_drain(
                    hub,
                    be.clone(),
                    auth,
                    Some(tok.clone()),
                    start,
                    acl_rx,
                    tx,
                );
                if kind == "trace" {
                    wait_until_full(&rx, 1).await;
                } else {
                    tokio::task::yield_now().await;
                }
                if mode == "revoke" {
                    tok.cancel();
                } else {
                    be.now_override.store(now + 25, Ordering::Release);
                }
                let (ok, cursor) = tokio::time::timeout(WAIT, handle)
                    .await
                    .unwrap_or_else(|_| panic!("trace {kind} {mode}: hung on full tx"))
                    .unwrap();
                assert!(!ok, "trace {kind} {mode}");
                if kind == "trace" {
                    assert_eq!(cursor, 1);
                    assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.1, Some(1));
                    assert!(rx.recv().await.is_none());
                } else {
                    assert_eq!(cursor, 99);
                    assert_only_hello(rx, &format!("trace resync {mode}")).await;
                }
            }
        }
    }

    #[tokio::test]
    async fn ec2_sse_backpressured_resync_and_mid_snapshot_acl_bump() {
        // (a) Second acl_epoch bump while resync waits on full tx: revoked/suspended close with 0
        // resync frames and unchanged cursor/uid/schema/acl_epoch; active emits one fresh resync.
        for outcome in ["revoked", "suspended", "active"] {
            let (be, _acl, state, pol, mut sub, seqs) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1"], &["doc"]).await;
            let id_acl = Arc::new(RecordingAcl::new("id-resync"));
            id_acl.prime_cached("n:sec", true);
            id_acl.set_hidden(&["n:sec"]);
            sub.identity.read_authorizer = Some(id_acl.clone());
            sub.expected_uid = "prev-uid".into();
            sub.expected_schema = 77;
            let pre = (
                sub.cursor,
                sub.expected_uid.clone(),
                sub.expected_schema,
                sub.acl_epoch,
            );
            let _ep1 = state.sse_hub.bump_acl_epoch();
            let (tx, mut rx) = full_channel();
            let handle = spawn_sse_drain(&state, pol, sub, tx);
            tokio::time::timeout(WAIT, async {
                while id_acl.invalidations().is_empty() {
                    tokio::task::yield_now().await;
                }
                tokio::task::yield_now().await;
            })
            .await
            .expect("first resync must invalidate before waiting on full tx");
            assert!(!id_acl.check_cached("n:sec"));

            let new_seq = put_node(&be.inner, "n:2", &["doc"]);
            assert!(new_seq > seqs[0]);
            if outcome != "active" {
                seed_member(&be.inner, "human:alice", "member", outcome);
            }
            let ep2 = state.sse_hub.bump_acl_epoch();
            if outcome != "active" {
                let (ok, sub) = tokio::time::timeout(WAIT, handle)
                    .await
                    .unwrap_or_else(|_| panic!("sse resync {outcome}: hung on full tx"))
                    .unwrap();
                assert!(!ok && sub.cache.is_empty(), "sse resync {outcome}");
                assert_eq!(
                    (sub.cursor, sub.expected_uid, sub.expected_schema, sub.acl_epoch),
                    pre,
                    "sse resync {outcome}: state mutated"
                );
                assert_only_hello(rx, &format!("sse resync {outcome}")).await;
            } else {
                // Let the second bump abort the stale resync and loop through catchup before drain.
                tokio::task::yield_now().await;
                assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.0, "hello");
                let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
                assert_eq!((name.as_str(), id), ("resync", Some(new_seq)));
                assert_eq!(data["reason"], "acl_changed");
                assert_eq!(data["requested_since"], pre.0);
                let (ok, sub) = tokio::time::timeout(WAIT, handle).await.unwrap().unwrap();
                assert!(ok && sub.cache.is_empty() && rx.recv().await.is_none());
                assert_eq!((sub.cursor, sub.acl_epoch), (new_seq, ep2));
            }
        }

        // (b) scoped_store revocation or expiry closes a backpressured resync.
        for mode in ["scope_revoke", "scope_expiry"] {
            use impromptu_store::Caller;
            use std::collections::BTreeSet;
            let (be, _acl, state, pol, mut sub, _) =
                setup_sse_fixture(1_000, "owner", AuthScope::Owner, &[], &[]).await;
            let caller = Caller::new("human:alice");
            state.store.create_scope(&caller, "proj-r", "human:alice").unwrap();
            let secret: &[u8; 32] = &state.scope_token_secret;
            let exp = if mode == "scope_expiry" { 1_025 } else { 10_000 };
            let tok = state
                .store
                .mint_scope_token(
                    secret,
                    "human:alice",
                    BTreeSet::from(["proj-r".into()]),
                    BTreeSet::new(),
                    exp,
                )
                .unwrap();
            sub.scoped_store = Some(state.store.clone().with_scope_token(secret, &tok).unwrap());
            let mut srx = state.sse_hub.subscribe_scope_epoch();
            let _ = *srx.borrow_and_update();
            sub.scope_epoch_rx = Some(srx);
            sub.cursor = 99;
            let (tx, rx) = full_channel();
            let handle = spawn_sse_drain(&state, pol, sub, tx);
            tokio::time::timeout(WAIT, async {
                while state.sse_hub.acl_subscribe_count.load(Ordering::Acquire) == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("resync should block on full tx");
            if mode == "scope_revoke" {
                state.store.bump_scope_epoch(&caller, "proj-r").unwrap();
                state.sse_hub.notify_scope_epoch_change();
            } else {
                be.now_override.store(1_025, Ordering::Release);
            }
            let (ok, sub) = tokio::time::timeout(WAIT, handle).await.unwrap().unwrap();
            assert!(!ok && sub.cursor == 99, "sse resync {mode}");
            assert_only_hello(rx, &format!("sse resync {mode}")).await;
        }

        // (c) acl_epoch bump during read_snapshot_events loops to acl_changed (or closes if
        // revoked) instead of emitting gap_exceeded.
        for revoked in [false, true] {
            let be = Arc::new(SnapshotGateBackend::new(1_000));
            seed_member(&be.inner.inner, "human:alice", "member", "active");
            let acl = Arc::new(ToggleAcl::new());
            let mut state = make_state(be.clone(), acl);
            state.sse_hub = Arc::new(SseHub::new(2, 16));
            let base = state
                .sse_hub
                .catchup(&state.store, state.server_auth.read_authorizer())
                .await
                .unwrap();
            for id in ["n:1", "n:2", "n:3", "n:4"] {
                put_node(&be.inner.inner, id, &["doc"]);
            }
            let caught = state
                .sse_hub
                .catchup(&state.store, state.server_auth.read_authorizer())
                .await
                .unwrap();
            let session = StoreSessionAuth::for_principal(state.server_auth.clone(), "human:alice")
                .unwrap();
            let mut sub = SubscriberCursor {
                cursor: base.head_seq,
                expected_uid: base.store_uid,
                expected_schema: base.schema_version,
                acl_epoch: state.sse_hub.acl_epoch(),
                cache: HashMap::new(),
                identity: peer_id("human:alice", AuthScope::Peer),
                scoped_store: None,
                scope_epoch_rx: None,
                revoke_token: None,
            };
            let (gate, entered, release) = make_gate();
            *be.snap_gate.lock().unwrap() = Some(gate);
            be.empty_next_snap.store(true, Ordering::Release);
            let (tx, mut rx) = mpsc::channel(4);
            let st = state.clone();
            let pol = session.read_policy();
            let handle = tokio::spawn(async move {
                let ok = drain_subscriber_once(&st, &pol, &[], &[], None, &mut sub, &tx).await;
                (ok, sub)
            });
            tokio::time::timeout(WAIT, entered).await.unwrap().unwrap();
            if revoked {
                seed_member(&be.inner.inner, "human:alice", "member", "revoked");
            }
            let ep = state.sse_hub.bump_acl_epoch();
            release.send(()).unwrap();
            let (ok, sub) = tokio::time::timeout(WAIT, handle).await.unwrap().unwrap();
            if revoked {
                assert!(!ok && sub.cursor == base.head_seq);
                assert!(rx.recv().await.is_none(), "revoked must not receive gap_exceeded");
            } else {
                assert!(ok);
                let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
                assert_eq!((name.as_str(), id), ("resync", Some(caught.head_seq)));
                assert_eq!(data["reason"], "acl_changed");
                assert_eq!(sub.acl_epoch, ep);
                assert!(rx.recv().await.is_none());
            }
        }
    }

    #[tokio::test]
    async fn ec2_traces_backpressured_ahead_and_behind_resync() {
        for case in ["ahead", "behind"] {
            for revoked in [true, false] {
                let (be, _acl, _default_hub, auth) = setup_trace_fixture(&[]);
                let hub = Arc::new(TraceHub::new(&TraceConfig {
                    max_entries: 2,
                    ..TraceConfig::default()
                }));
                let start = if case == "ahead" {
                    append_trace_entries(&hub, &be.inner, &["n:1"]);
                    2
                } else {
                    append_trace_entries(&hub, &be.inner, &["n:1", "n:2", "n:3"]);
                    0
                };
                let (acl_tx, acl_rx) = watch::channel(1u64);
                let (tx, mut rx) = full_channel();
                let handle = spawn_trace_drain(
                    Arc::clone(&hub),
                    be.clone(),
                    auth,
                    None,
                    start,
                    acl_rx,
                    tx,
                );
                tokio::task::yield_now().await;
                if revoked {
                    seed_member(&be.inner, "human:alice", "member", "revoked");
                    acl_tx.send(2).unwrap();
                    let (ok, cursor) = tokio::time::timeout(WAIT, handle)
                        .await
                        .unwrap_or_else(|_| panic!("trace {case} revoked: hung on full tx"))
                        .unwrap();
                    assert!(!ok && cursor == start);
                    assert_only_hello(rx, &format!("trace {case} revoked")).await;
                } else if case == "ahead" {
                    // Advance head_seq from 1 to 3 so re-slicing from cursor 2 hits rec 3.
                    append_trace_entries(&hub, &be.inner, &["n:2", "n:3"]);
                    acl_tx.send(2).unwrap();
                    assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.0, "hello");
                    let (name, id, _) = decode_event(rx.recv().await.unwrap().unwrap()).await;
                    assert_eq!((name.as_str(), id), ("trace", Some(3)));
                    let (ok, cursor) = tokio::time::timeout(WAIT, handle).await.unwrap().unwrap();
                    assert!(ok && cursor == 3 && rx.recv().await.is_none());
                } else {
                    // Advance head_seq from 3 to 4 (oldest 2) so re-slicing emits fresh resync.
                    append_trace_entries(&hub, &be.inner, &["n:4"]);
                    acl_tx.send(2).unwrap();
                    assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.0, "hello");
                    let (name, _, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
                    assert_eq!(name, "resync");
                    assert_eq!(data["reason"], "gap_exceeded");
                    assert_eq!(data["head_seq"], 4);
                    assert_eq!(data["oldest_seq"], 2);
                    let (ok, cursor) = tokio::time::timeout(WAIT, handle).await.unwrap().unwrap();
                    assert!(!ok && cursor == 0 && rx.recv().await.is_none());
                }
            }
        }
    }

    #[tokio::test]
    async fn ec1_expiry_bounds_post_permit_heartbeats_relay_and_spawn_producer() {
        // (a) expiry_sleep_dur overflow bounds and 0 now_ms calls on None.
        let be = Arc::new(HookBackend::new(0));
        let now_calls = Arc::new(AtomicUsize::new(0));
        let nc = Arc::clone(&now_calls);
        *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
            nc.fetch_add(1, Ordering::AcqRel);
        }));
        assert_eq!(expiry_sleep_dur(None, be.as_ref()), None);
        assert_eq!(now_calls.load(Ordering::Acquire), 0);
        let cap = Duration::from_millis(MAX_SCOPE_EXPIRY_SLEEP_MS as u64);
        for (now, exp, want) in [
            (i64::MAX, i64::MIN, Duration::ZERO),
            (i64::MIN, i64::MIN, Duration::ZERO),
            (i64::MAX, i64::MAX, Duration::ZERO),
            (1_000, 1_000, Duration::ZERO),
            (1_000, 999, Duration::ZERO),
            (i64::MIN, i64::MAX, cap),
            (0, i64::MAX, cap),
            (1_000, 1_050, Duration::from_millis(50)),
        ] {
            be.now_override.store(now, Ordering::Release);
            assert_eq!(expiry_sleep_dur(Some(exp), be.as_ref()), Some(want), "({now}, {exp})");
        }
        *be.on_now_ms.lock().unwrap() = None;

        // (b) rem_ms <= 0 returns Closed immediately without busy-looping on full tx.
        let (be, _acl, state, _pol, mut sub, _) =
            setup_sse_fixture(1_000, "member", AuthScope::Peer, &[], &[]).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let cc = Arc::clone(&calls);
        *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
            cc.fetch_add(1, Ordering::AcqRel);
        }));
        for exp in [i64::MIN, 1_000] {
            calls.store(0, Ordering::Release);
            sub.identity.expires_at_ms = Some(exp);
            let (tx, rx) = full_channel();
            let mut slot = None;
            let frame = build_sse_frame(Some(1), "store_event", &json!({})).unwrap();
            let res =
                send_fenced_frame(&state, sub.acl_epoch, &mut sub, &mut slot, &tx, frame).await;
            assert!(matches!(res, FencedSend::Closed));
            assert_eq!(calls.load(Ordering::Acquire), 1);
            drop(tx);
            assert_only_hello(rx, "sse rem<=0").await;

            calls.store(0, Ordering::Release);
            let (_acl_tx, mut acl_rx) = watch::channel(1u64);
            let (tx, rx) = full_channel();
            let backend: Arc<dyn StoreBackend> = be.clone();
            let ctx = WatchFenceCtx {
                backend: &backend,
                server_mu: true,
                identity: &sub.identity,
                revoke_token: None,
            };
            let wres = send_fenced_watch_frame(
                &ctx,
                &mut acl_rx,
                &tx,
                Ok(Event::default().event("heartbeat").data("{}")),
            )
            .await;
            assert!(matches!(wres, WatchFencedSend::Closed));
            assert_eq!(calls.load(Ordering::Acquire), 1);
            drop(tx);
            assert_only_hello(rx, "watch rem<=0").await;
        }
        *be.on_now_ms.lock().unwrap() = None;

        // (c) Backpressured SSE heartbeat, trace heartbeat, relay heartbeat, and relay
        // ui_drive_req close on revoke_token and identity.expires_at_ms with 0 acl_epoch bumps.
        for mode in ["revoke", "expiry"] {
            let (be, _acl, state, pol, mut sub, _) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &[], &[]).await;
            let tok = CancellationToken::new();
            sub.revoke_token = Some(tok.clone());
            if mode == "expiry" {
                sub.identity.expires_at_ms = Some(1_025);
            }
            let (tx, rx) = full_channel();
            let st = state.clone();
            let h = tokio::spawn(async move {
                send_subscriber_heartbeat(&st, &pol, &[], &[], None, &mut sub, &tx).await
            });
            tokio::task::yield_now().await;
            if mode == "revoke" {
                tok.cancel();
            } else {
                be.now_override.store(1_025, Ordering::Release);
            }
            assert!(!tokio::time::timeout(WAIT, h).await.unwrap().unwrap());
            assert_only_hello(rx, &format!("sse heartbeat {mode}")).await;

            for kind in ["trace_hb", "relay_hb", "relay_drive"] {
                let be = Arc::new(HookBackend::new(1_000));
                seed_member(&be.inner, "human:alice", "member", "active");
                let mut id = peer_id("human:alice", AuthScope::Peer);
                if mode == "expiry" {
                    id.expires_at_ms = Some(1_025);
                }
                let tok = CancellationToken::new();
                let (_acl_tx, mut acl_rx) = watch::channel(1u64);
                let (tx, rx) = full_channel();
                let backend: Arc<dyn StoreBackend> = be.clone();
                let tok_t = tok.clone();
                let h = tokio::spawn(async move {
                    let ctx = WatchFenceCtx {
                        backend: &backend,
                        server_mu: true,
                        identity: &id,
                        revoke_token: Some(&tok_t),
                    };
                    match kind {
                        "trace_hb" => {
                            let ev = Event::default().event("heartbeat").data("{\"head_seq\":0}");
                            send_fenced_watch_heartbeat(&ctx, &mut acl_rx, &tx, Ok(ev)).await
                        }
                        "relay_hb" => {
                            let ev = Event::default().event("heartbeat").data("{}");
                            send_fenced_watch_heartbeat(&ctx, &mut acl_rx, &tx, Ok(ev)).await
                        }
                        _ => {
                            send_fenced_watch_frame_retry(
                                &ctx,
                                &mut acl_rx,
                                &tx,
                                UI_DRIVE_SSE_EVENT,
                                "{\"req_id\":\"r1\"}",
                            )
                            .await
                        }
                    }
                });
                tokio::task::yield_now().await;
                if mode == "revoke" {
                    tok.cancel();
                } else {
                    be.now_override.store(1_025, Ordering::Release);
                }
                assert!(!tokio::time::timeout(WAIT, h).await.unwrap().unwrap(), "{kind} {mode}");
                assert_only_hello(rx, &format!("{kind} {mode}")).await;
            }
        }

        // (d) Post-permit revoke_token cancellation and identity expiry drop permit without
        // sending on both send_fenced_frame and send_fenced_watch_frame.
        for mode in ["revoke", "expiry"] {
            let (be, _acl, state, _pol, mut sub, _) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &[], &[]).await;
            let tok = CancellationToken::new();
            sub.revoke_token = Some(tok.clone());
            sub.identity.expires_at_ms = Some(5_000);
            let (tx, mut rx) = mpsc::channel(1);
            let tx_obs = tx.clone();
            let tok_cb = tok.clone();
            let be_cb = Arc::clone(&be);
            let fired = Arc::new(AtomicBool::new(false));
            let f_cb = Arc::clone(&fired);
            *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
                if tx_obs.capacity() == 0 && !f_cb.swap(true, Ordering::AcqRel) {
                    if mode == "revoke" {
                        tok_cb.cancel();
                    } else {
                        be_cb.now_override.store(5_000, Ordering::Release);
                    }
                }
            }));
            let mut slot = None;
            let frame = build_sse_frame(Some(7), "store_event", &json!({})).unwrap();
            let res =
                send_fenced_frame(&state, sub.acl_epoch, &mut sub, &mut slot, &tx, frame).await;
            assert!(fired.load(Ordering::Acquire) && matches!(res, FencedSend::Closed));
            assert_eq!(tx.capacity(), 1);
            *be.on_now_ms.lock().unwrap() = None;
            drop(tx);
            assert!(rx.recv().await.is_none(), "sse post-permit {mode}");

            let be = Arc::new(HookBackend::new(1_000));
            let mut id = peer_id("human:alice", AuthScope::Peer);
            id.expires_at_ms = Some(5_000);
            let tok = CancellationToken::new();
            let (tx, mut rx) = mpsc::channel(1);
            let tx_obs = tx.clone();
            let tok_cb = tok.clone();
            let be_cb = Arc::clone(&be);
            let fired = Arc::new(AtomicBool::new(false));
            let f_cb = Arc::clone(&fired);
            *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
                if tx_obs.capacity() == 0 && !f_cb.swap(true, Ordering::AcqRel) {
                    if mode == "revoke" {
                        tok_cb.cancel();
                    } else {
                        be_cb.now_override.store(5_000, Ordering::Release);
                    }
                }
            }));
            let (_acl_tx, mut acl_rx) = watch::channel(1u64);
            let backend: Arc<dyn StoreBackend> = be.clone();
            let ctx = WatchFenceCtx {
                backend: &backend,
                server_mu: true,
                identity: &id,
                revoke_token: Some(&tok),
            };
            let wres = send_fenced_watch_frame(
                &ctx,
                &mut acl_rx,
                &tx,
                Ok(Event::default().event("trace").data("{}")),
            )
            .await;
            assert!(fired.load(Ordering::Acquire) && matches!(wres, WatchFencedSend::Closed));
            assert_eq!(tx.capacity(), 1);
            *be.on_now_ms.lock().unwrap() = None;
            drop(tx);
            assert!(rx.recv().await.is_none(), "watch post-permit {mode}");
        }

        // (e) spawn_sse_producer cancels a producer stalled mid-await, dropping tx and
        // RelayConnGuard (on both revoke_token and shutdown).
        for trigger in ["revoke", "shutdown"] {
            let hub = Arc::new(RelayHub::new());
            let (_drive_rx, guard) = hub
                .connect_sse("human:alice".into(), Some("tab-stall".into()), true, None, false)
                .unwrap();
            assert_eq!(hub.list_live_tabs_for("human:alice").len(), 1);
            let shutdown = CancellationToken::new();
            let revoke = CancellationToken::new();
            let (tx, mut rx) = mpsc::channel::<Result<Event, Infallible>>(1);
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            spawn_sse_producer(shutdown.clone(), Some(revoke.clone()), async move {
                let _guard = guard;
                let _tx = tx;
                let _ = started_tx.send(());
                std::future::pending::<()>().await;
            });
            tokio::time::timeout(WAIT, started_rx).await.unwrap().unwrap();
            if trigger == "revoke" {
                revoke.cancel();
            } else {
                shutdown.cancel();
            }
            assert!(tokio::time::timeout(WAIT, rx.recv()).await.unwrap().is_none());
            assert!(
                hub.list_live_tabs_for("human:alice").is_empty(),
                "RelayConnGuard must drop on {trigger}"
            );
        }
    }

    #[tokio::test]
    async fn ec3_relay_drive_retry_and_heartbeat_acl_fencing() {
        // (a) Relay ui_drive_req on full tx: active (incl. second bump during member check)
        // retries and delivers the exact same frame; revoked/suspended/expired/closed close.
        for case in [
            "active_double_bump",
            "revoked_second_bump",
            "revoked",
            "suspended",
            "expired",
            "closed",
        ] {
            let be = Arc::new(HookBackend::new(1_000));
            seed_member(&be.inner, "human:alice", "member", "active");
            let mut id = peer_id("human:alice", AuthScope::Peer);
            id.expires_at_ms = Some(10_000);
            let (acl_tx, mut acl_rx) = watch::channel(1u64);
            let (tx, mut rx) = full_channel();
            let backend: Arc<dyn StoreBackend> = be.clone();
            let payload = "{\"req_id\":\"req-42\",\"op\":\"state\"}";
            let h = tokio::spawn(async move {
                let ctx = WatchFenceCtx {
                    backend: &backend,
                    server_mu: true,
                    identity: &id,
                    revoke_token: None,
                };
                send_fenced_watch_frame_retry(&ctx, &mut acl_rx, &tx, UI_DRIVE_SSE_EVENT, payload)
                    .await
            });
            tokio::task::yield_now().await;
            match case {
                "active_double_bump" | "revoked_second_bump" => {
                    let (gate, entered, release) = make_gate();
                    *be.post_member_get_gate.lock().unwrap() = Some(gate);
                    acl_tx.send(2).unwrap();
                    tokio::time::timeout(WAIT, entered).await.unwrap().unwrap();
                    if case == "revoked_second_bump" {
                        seed_member(&be.inner, "human:alice", "member", "revoked");
                    }
                    acl_tx.send(3).unwrap();
                    release.send(()).unwrap();
                    if case == "active_double_bump" {
                        assert_eq!(
                            decode_event(rx.recv().await.unwrap().unwrap()).await.0,
                            "hello"
                        );
                        let (name, _, data) =
                            decode_event(rx.recv().await.unwrap().unwrap()).await;
                        assert_eq!(name, UI_DRIVE_SSE_EVENT);
                        assert_eq!(data, json!({ "req_id": "req-42", "op": "state" }));
                        assert!(tokio::time::timeout(WAIT, h).await.unwrap().unwrap());
                        assert!(be.member_reads.load(Ordering::Acquire) >= 2);
                        assert!(rx.recv().await.is_none());
                        continue;
                    }
                }
                "revoked" | "suspended" => {
                    seed_member(&be.inner, "human:alice", "member", case);
                    acl_tx.send(2).unwrap();
                }
                "expired" => {
                    be.now_override.store(10_000, Ordering::Release);
                    acl_tx.send(2).unwrap();
                }
                "closed" => drop(acl_tx),
                _ => unreachable!(),
            }
            assert!(!tokio::time::timeout(WAIT, h).await.unwrap().unwrap(), "{case}");
            assert_only_hello(rx, &format!("relay drive {case}")).await;
        }

        // (b) Backpressured watch heartbeats (traces & relay) abort on acl_epoch bump without
        // enqueueing, returning false when revoked and true when still active.
        for (label, body) in [("trace_hb", "{\"head_seq\":5}"), ("relay_hb", "{}")] {
            for revoked in [true, false] {
                let be = Arc::new(HookBackend::new(1_000));
                seed_member(&be.inner, "human:alice", "member", "active");
                let id = peer_id("human:alice", AuthScope::Peer);
                let (acl_tx, mut acl_rx) = watch::channel(1u64);
                let (tx, rx) = full_channel();
                let backend: Arc<dyn StoreBackend> = be.clone();
                let h = tokio::spawn(async move {
                    let ctx = WatchFenceCtx {
                        backend: &backend,
                        server_mu: true,
                        identity: &id,
                        revoke_token: None,
                    };
                    let ev = Event::default().event("heartbeat").data(body);
                    send_fenced_watch_heartbeat(&ctx, &mut acl_rx, &tx, Ok(ev)).await
                });
                tokio::task::yield_now().await;
                if revoked {
                    seed_member(&be.inner, "human:alice", "member", "revoked");
                }
                acl_tx.send(2).unwrap();
                let ok = tokio::time::timeout(WAIT, h).await.unwrap().unwrap();
                assert_eq!(ok, !revoked, "{label} revoked={revoked}");
                assert_only_hello(rx, &format!("{label} revoked={revoked}")).await;
            }
        }

        // (c) Backpressured SSE heartbeat aborts on acl_epoch bump: closes if revoked, or runs
        // drain_subscriber_once (emitting resync instead of stale heartbeat) if still active.
        for revoked in [true, false] {
            let (be, _acl, state, pol, mut sub, seqs) =
                setup_sse_fixture(1_000, "member", AuthScope::Peer, &["n:1"], &["doc"]).await;
            sub.cursor = seqs[0];
            let (tx, mut rx) = full_channel();
            let st = state.clone();
            let h = tokio::spawn(async move {
                let ok = send_subscriber_heartbeat(&st, &pol, &[], &[], None, &mut sub, &tx).await;
                (ok, sub)
            });
            tokio::task::yield_now().await;
            if revoked {
                seed_member(&be.inner, "human:alice", "member", "revoked");
            }
            let ep = state.sse_hub.bump_acl_epoch();
            if revoked {
                let (ok, _) = tokio::time::timeout(WAIT, h).await.unwrap().unwrap();
                assert!(!ok);
                assert_only_hello(rx, "sse heartbeat revoked").await;
            } else {
                assert_eq!(decode_event(rx.recv().await.unwrap().unwrap()).await.0, "hello");
                let (name, id, data) = decode_event(rx.recv().await.unwrap().unwrap()).await;
                assert_eq!((name.as_str(), id), ("resync", Some(seqs[0])));
                assert_eq!(data["reason"], "acl_changed");
                let (ok, sub) = tokio::time::timeout(WAIT, h).await.unwrap().unwrap();
                assert!(ok && sub.acl_epoch == ep && rx.recv().await.is_none());
            }
        }
    }

    #[tokio::test]
    async fn ec5_none_expiry_skips_now_ms_and_prepare_sse_auth_skips_ambient() {
        struct CountingAuth {
            rev_calls: AtomicUsize,
            active_calls: AtomicUsize,
        }
        #[async_trait]
        impl AuthBackend for CountingAuth {
            fn instance_id(&self) -> &str {
                "inst_count"
            }
            async fn authenticate(
                &self,
                _c: &AuthCredential,
            ) -> Result<AuthenticatedIdentity, AuthError> {
                Err(AuthError::InvalidCredential)
            }
            fn revocation_token(&self, _id: &AuthenticatedIdentity) -> Option<CancellationToken> {
                self.rev_calls.fetch_add(1, Ordering::AcqRel);
                None
            }
            async fn is_active(&self, _identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
                self.active_calls.fetch_add(1, Ordering::AcqRel);
                Err(AuthError::Internal("must not be called".into()))
            }
        }

        let (be, _acl, state, _pol, mut sub, _) =
            setup_sse_fixture(1_000, "member", AuthScope::Peer, &[], &[]).await;
        let now_calls = Arc::new(AtomicUsize::new(0));
        let nc = Arc::clone(&now_calls);
        *be.on_now_ms.lock().unwrap() = Some(Box::new(move || {
            nc.fetch_add(1, Ordering::AcqRel);
        }));
        assert_eq!(
            subscriber_expiry_sleep_dur(&sub.identity, be.as_ref(), None),
            None
        );

        // Both uncontended and backpressured sends skip backend.now_ms() when expires_at_ms is None.
        let (tx, mut rx) = mpsc::channel(1);
        let mut slot = None;
        let f1 = build_sse_frame(Some(1), "store_event", &json!({})).unwrap();
        assert!(matches!(
            send_fenced_frame(&state, sub.acl_epoch, &mut sub, &mut slot, &tx, f1).await,
            FencedSend::Sent
        ));
        let st = state.clone();
        let tx2 = tx.clone();
        let h = tokio::spawn(async move {
            let f2 = build_sse_frame(Some(2), "store_event", &json!({})).unwrap();
            let res = send_fenced_frame(&st, sub.acl_epoch, &mut sub, &mut slot, &tx2, f2).await;
            (matches!(res, FencedSend::Sent), sub)
        });
        tokio::task::yield_now().await;
        let _ = rx.recv().await.unwrap();
        let (sent, sub) = h.await.unwrap();
        assert!(sent);
        let _ = rx.recv().await.unwrap();

        let (_acl_tx, mut acl_rx) = watch::channel(1u64);
        let backend: Arc<dyn StoreBackend> = be.clone();
        let ctx = WatchFenceCtx {
            backend: &backend,
            server_mu: true,
            identity: &sub.identity,
            revoke_token: None,
        };
        assert!(matches!(
            send_fenced_watch_frame(
                &ctx,
                &mut acl_rx,
                &tx,
                Ok(Event::default().event("trace").data("{}"))
            )
            .await,
            WatchFencedSend::Sent
        ));
        let id_w = sub.identity.clone();
        let be_w = Arc::clone(&backend);
        let tx_w = tx.clone();
        let hw = tokio::spawn(async move {
            let ctx = WatchFenceCtx {
                backend: &be_w,
                server_mu: true,
                identity: &id_w,
                revoke_token: None,
            };
            matches!(
                send_fenced_watch_frame(
                    &ctx,
                    &mut acl_rx,
                    &tx_w,
                    Ok(Event::default().event("trace").data("{}"))
                )
                .await,
                WatchFencedSend::Sent
            )
        });
        tokio::task::yield_now().await;
        let _ = rx.recv().await.unwrap();
        assert!(hw.await.unwrap());
        assert_eq!(now_calls.load(Ordering::Acquire), 0);

        // Ambient and ScopeToken-only identities make 0 AuthBackend calls in prepare_sse_auth.
        let auth = CountingAuth {
            rev_calls: AtomicUsize::new(0),
            active_calls: AtomicUsize::new(0),
        };
        for kind in ["ambient", "scope_only"] {
            let mut id = peer_id("human:alice", AuthScope::Peer);
            if kind == "ambient" {
                id.from_ambient_auth = true;
            } else {
                id.from_scope_token_only = true;
            }
            assert!(prepare_sse_auth(&auth, &id, be.as_ref()).await.unwrap().is_none());
            id.expires_at_ms = Some(1_000);
            let err = prepare_sse_auth(&auth, &id, be.as_ref()).await.unwrap_err();
            assert_eq!(err.into_response().status(), StatusCode::UNAUTHORIZED);
        }
        assert_eq!(auth.rev_calls.load(Ordering::Acquire), 0);
        assert_eq!(auth.active_calls.load(Ordering::Acquire), 0);

        // apply_sse_headers sets all three canonical headers.
        let mut resp = StatusCode::OK.into_response();
        apply_sse_headers(&mut resp);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-cache, no-store");
        assert_eq!(resp.headers()["x-accel-buffering"], "no");
        assert_eq!(
            resp.headers()[PROTOCOL_VERSION_HEADER],
            DISCOVERY_PROTOCOL_VERSION.to_string().as_str()
        );
    }
}

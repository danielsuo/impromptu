//! Human-only live watch frame/a11y RPCs, zero-leak interactive takeover input,
//! rendezvous lifecycle wiring, and low-level pointer/key input helpers for
//! [`SessionManager`] (`specs/computer-use.md` §§2.4, 7.2).

use super::{
    release_and_clear_frames, spawn_host_yield_watcher, SessionEntry, SessionManager,
    SessionRuntime, SessionSummary, MAX_ACTION_LOG, MAX_SCROLL_DELTA, MAX_TYPE_BYTES,
    RELEASE_STEP_TIMEOUT,
};
use crate::backend::{
    BackendKind, DisplayBackend, HeldInputTracker, KeyModifier, MouseButton, SnapshotOptions,
};
use crate::browser::keys::parse_key_chord;
use crate::contract::{
    ActionLogEntry, LiveA11yParams, LiveA11yResult, LiveFrameParams, LiveFrameResult, SessionState,
    TakeoverInputKind, TakeoverInputParams, TakeoverInputResult, ERR_HUMAN_ONLY,
    ERR_HUMAN_TAKEOVER, POLICY_BLOCKED_PREFIX,
};
use crate::coords::{DisplayGeometry, LogicalPoint, NormPoint};
use crate::framing::{sanitize_untrusted_text, scrub_url_for_display, truncate_utf8};
use crate::imaging::{render_frame, ImageEncoding, RenderOptions};
use crate::rendezvous::{
    canonical_store_target, mint_session_id, resolve_rendezvous_root, SessionRendezvousHandle,
};
use impromptu_core::lock_or_recover;
use impromptu_core::agent::Part;
use impromptu_core::state::is_human_principal;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Cap live inspector `@eN` text well below the 64 KiB `<imp-frame>` port limit.
const MAX_LIVE_A11Y_BYTES: usize = 24 * 1024;
const MAX_ACTION_SUMMARY_BYTES: usize = 160;
const RESUME_LOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// Restores a fresh `takeover_cancel` token if `resume_entry` fails or is
/// dropped while the session remains in `Takeover` at the same epoch.
struct TakeoverCancelRestore<'a> {
    entry: &'a SessionEntry,
    epoch: u64,
    armed: bool,
}

impl Drop for TakeoverCancelRestore<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut f = lock_or_recover(&self.entry.fence);
        if f.state == SessionState::Takeover
            && f.epoch == self.epoch
            && f.takeover_cancel.is_cancelled()
        {
            f.takeover_cancel = CancellationToken::new();
        }
    }
}

impl SessionEntry {
    pub(super) fn record_action(&self, kind: &str, detail: Option<String>) {
        let mut f = lock_or_recover(&self.fence);
        let cursor_norm = f.cursor_norm;
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        f.next_action_seq = f.next_action_seq.saturating_add(1);
        let seq = f.next_action_seq;
        let summary = detail
            .as_deref()
            .map(|d| truncate_utf8(sanitize_untrusted_text(d).trim(), MAX_ACTION_SUMMARY_BYTES))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| kind.to_string());
        if f.action_log.len() >= MAX_ACTION_LOG {
            f.action_log.pop_front();
        }
        f.action_log.push_back(ActionLogEntry {
            seq,
            ts_ms,
            kind: kind.to_string(),
            summary,
            cursor_norm,
            ok: true,
        });
    }

    pub(super) async fn sync_rendezvous_state(&self) {
        if let Some(rv) = self.rendezvous.lock().await.as_ref() {
            let st = lock_or_recover(&self.fence).state;
            rv.update_state(st);
        }
    }

    pub(super) async fn release_and_clear_frames_locked(&self, rt: &mut SessionRuntime) {
        // Discard release errors so takeover key names are never echoed.
        let _ = rt
            .held
            .release_all(self.backend.as_ref(), RELEASE_STEP_TIMEOUT)
            .await;
        if let Some(hc) = self.backend.host_control() {
            hc.release_all_synthetic().await;
        }
        rt.last_frame = None;
        rt.zooms.clear();
        lock_or_recover(&self.fence).active_zoom_id = None;
    }
}

impl SessionManager {
    /// Resumes a paused or takeover session while fencing in-flight and queued
    /// human takeover input.
    ///
    /// Keeps `entry.runtime` unlocked across `host_control.rearm_after_resume`
    /// so a concurrent `Takeover` cannot deadlock, then (for `Takeover` or
    /// `PausedByUser`) acquires `entry.runtime` with a hard timeout, releases
    /// held inputs discarding errors, clears cached frames/zooms, and flips
    /// `fence.state = Active` while still holding `entry.runtime`
    /// (`runtime -> fence` lock order).
    pub(super) async fn resume_entry(
        &self,
        entry: &Arc<SessionEntry>,
        actor_is_human: bool,
    ) -> Result<SessionSummary, String> {
        let _ = entry.sync_host_yield();
        let (was_user_paused, start_epoch) = {
            let f = lock_or_recover(&entry.fence);
            if f.state == SessionState::Closed {
                return Err(format!("session '{}' is closed", entry.id));
            }
            if f.revoked {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} session '{}' was revoked and cannot be resumed",
                    entry.id
                ));
            }
            if (f.human_locked
                || matches!(f.state, SessionState::Takeover | SessionState::PausedByUser))
                && !actor_is_human
            {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_ONLY}: session '{}' is under human takeover or human pause; \
                     only a human caller may resume it",
                    entry.id
                ));
            }
            (
                matches!(f.state, SessionState::PausedByUser | SessionState::Takeover),
                f.epoch,
            )
        };
        if entry.backend.kind() == BackendKind::Host {
            self.inner.policy.check_host_caller(false, "resume")?;
        }
        let changed_err = || {
            format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: session '{}' state changed concurrently during resume",
                entry.id
            )
        };
        let mut restore = TakeoverCancelRestore {
            entry,
            epoch: start_epoch,
            armed: false,
        };
        if was_user_paused {
            let f = lock_or_recover(&entry.fence);
            if f.epoch != start_epoch {
                return Err(changed_err());
            }
            f.takeover_cancel.cancel();
            restore.armed = true;
        }
        if let Some(hc) = entry.backend.host_control() {
            if was_user_paused {
                release_and_clear_frames(entry).await;
            }
            if lock_or_recover(&entry.fence).epoch != start_epoch {
                return Err(changed_err());
            }
            if let Err(err) = hc.rearm_after_resume(actor_is_human).await {
                let _ = entry.sync_host_yield();
                return Err(err);
            }
        }
        let rt_guard = if was_user_paused {
            {
                let f = lock_or_recover(&entry.fence);
                if f.epoch != start_epoch {
                    return Err(changed_err());
                }
                f.takeover_cancel.cancel();
            }
            let mut rt = tokio::time::timeout(RESUME_LOCK_TIMEOUT, entry.runtime.lock())
                .await
                .map_err(|_| {
                    format!(
                        "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: session '{}' is still busy releasing takeover input; retry resume",
                        entry.id
                    )
                })?;
            if lock_or_recover(&entry.fence).epoch != start_epoch {
                return Err(changed_err());
            }
            entry.release_and_clear_frames_locked(&mut rt).await;
            Some(rt)
        } else {
            None
        };
        let _ = entry.sync_host_yield();
        {
            let mut f = lock_or_recover(&entry.fence);
            if f.state == SessionState::Closed || f.revoked {
                return Err(format!("session '{}' is closed or revoked", entry.id));
            }
            let yielded = entry
                .backend
                .host_control()
                .is_some_and(|hc| hc.yielded().is_some());
            if f.epoch != start_epoch || yielded {
                return Err(changed_err());
            }
            if (f.human_locked
                || matches!(f.state, SessionState::Takeover | SessionState::PausedByUser))
                && !actor_is_human
            {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_ONLY}: session '{}' requires a human caller to resume",
                    entry.id
                ));
            }
            f.state = SessionState::Active;
            f.pause_reason = None;
            f.yield_reason = None;
            f.takeover_by = None;
            f.human_locked = false;
            f.epoch = f.epoch.wrapping_add(1);
            f.active_cancel = CancellationToken::new();
            f.takeover_cancel.cancel();
            f.last_used = Instant::now();
            restore.armed = false;
        }
        drop(rt_guard);
        spawn_host_yield_watcher(entry);
        entry.sync_rendezvous_state().await;
        Ok(entry.summary(Instant::now()))
    }

    /// Enables owner-only Unix socket rendezvous under the deterministic
    /// store-scoped root (`specs/computer-use.md` §2.4).
    pub fn configure_rendezvous(
        &self,
        store_target: Option<&str>,
        agent_id: Option<&str>,
        principal: Option<&str>,
        env: &BTreeMap<String, String>,
    ) {
        let (root, canon) = resolve_rendezvous_root(store_target, env);
        *self
            .inner
            .store_target
            .write()
            .unwrap_or_else(|e| e.into_inner()) = canon;
        *self
            .inner
            .rendezvous_root
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(root);
        *self
            .inner
            .agent_id
            .write()
            .unwrap_or_else(|e| e.into_inner()) = agent_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        *self
            .inner
            .host_principal
            .write()
            .unwrap_or_else(|e| e.into_inner()) = principal
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }

    /// Overrides the rendezvous root directly (used by hermetic tests).
    pub fn set_rendezvous_root(&self, root: Option<PathBuf>, store_target: Option<&str>) {
        *self
            .inner
            .store_target
            .write()
            .unwrap_or_else(|e| e.into_inner()) = canonical_store_target(store_target);
        *self
            .inner
            .rendezvous_root
            .write()
            .unwrap_or_else(|e| e.into_inner()) = root;
    }

    pub fn session_summary(&self, session_id: &str) -> Option<SessionSummary> {
        let entry = lock_or_recover(&self.inner.sessions)
            .get(session_id)
            .cloned()?;
        Some(entry.summary(Instant::now()))
    }

    pub fn session_owner(&self, session_id: &str) -> Option<String> {
        let entry = lock_or_recover(&self.inner.sessions)
            .get(session_id)
            .cloned()?;
        entry.owner_principal.clone()
    }

    pub(super) fn alloc_session_slot(
        &self,
        backend: BackendKind,
        principal: Option<String>,
    ) -> Result<(String, Option<SessionRendezvousHandle>), String> {
        let rv_root = self
            .inner
            .rendezvous_root
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(root) = rv_root {
            let store_target = self
                .inner
                .store_target
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let agent_id = self
                .inner
                .agent_id
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let eff_principal = principal.or_else(|| {
                self.inner
                    .host_principal
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            });
            let (id, handle) = SessionRendezvousHandle::start(
                &root,
                store_target,
                agent_id,
                eff_principal,
                backend,
                self.clone(),
            )?;
            Ok((id, Some(handle)))
        } else {
            let map = lock_or_recover(&self.inner.sessions);
            for _ in 0..32 {
                let id = mint_session_id()?;
                if !map.contains_key(&id) {
                    return Ok((id, None));
                }
            }
            Err("failed to mint unique session_id".into())
        }
    }

    /// Captures a fresh human-only live watch frame without advancing model
    /// `frame_count`, mutating zoom history, or writing anything to disk.
    pub async fn handle_live_frame(
        &self,
        params: LiveFrameParams,
    ) -> Result<LiveFrameResult, String> {
        if !params.actor.as_deref().is_some_and(is_human_principal) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_ONLY}: live frame requires a human principal"
            ));
        }
        let entry = self.resolve_session(Some(&params.session_id))?;
        {
            let _ = entry.sync_host_yield();
            if lock_or_recover(&entry.fence).state == SessionState::Closed {
                return Err(format!("session '{}' is closed", entry.id));
            }
        }
        let cfg = self.config();
        let timeout = Duration::from_millis(cfg.action_timeout_ms);
        let max_w = params
            .max_width
            .unwrap_or(cfg.max_capture_width)
            .clamp(160, 4096);
        let max_h = params
            .max_height
            .unwrap_or(cfg.max_capture_height)
            .clamp(120, 4096);
        let format = match params.format.unwrap_or(ImageEncoding::Png) {
            ImageEncoding::Webp => ImageEncoding::Webp,
            ImageEncoding::Png | ImageEncoding::Jpeg => ImageEncoding::Png,
        };
        let cancel = CancellationToken::new();
        let rt = tokio::time::timeout(timeout, entry.runtime.lock())
            .await
            .map_err(|_| "live frame capture timed out".to_string())?;
        if lock_or_recover(&entry.fence).state == SessionState::Closed {
            return Err(format!("session '{}' is closed", entry.id));
        }
        let raw = tokio::time::timeout(timeout, entry.backend.capture(&cancel))
            .await
            .map_err(|_| {
                cancel.cancel();
                "live frame capture timed out".to_string()
            })??;
        let cursor_norm = rt
            .cursor_logical
            .and_then(|lp| raw.geometry.logical_to_norm(lp).ok())
            .or_else(|| lock_or_recover(&entry.fence).cursor_norm);
        drop(rt);
        // Live watch frames travel over the local Unix socket (never model context)
        // and must stay PNG or WebP to match `strict_asset_mime`.
        const MAX_LIVE_FRAME_BYTES: usize = 8 * 1024 * 1024;
        let (mut rw, mut rh) = (max_w, max_h);
        let mut encoded = None;
        for _ in 0..3 {
            let cand = render_frame(
                &raw.image,
                RenderOptions {
                    max_width: rw,
                    max_height: rh,
                    max_inline_bytes: MAX_LIVE_FRAME_BYTES,
                    format,
                    cursor_norm,
                    draw_cursor: cfg.draw_cursor,
                },
            )?;
            if cand.mime_type == "image/png" || cand.mime_type == "image/webp" {
                encoded = Some(cand);
                break;
            }
            rw = (rw / 2).max(160);
            rh = (rh / 2).max(120);
        }
        let encoded = encoded.ok_or_else(|| "live frame exceeded PNG/WebP size cap".to_string())?;
        let data_base64 = match encoded.part {
            Part::InlineData { data_base64, .. } => data_base64,
            _ => return Err("unexpected non-inline encoded frame".into()),
        };
        let mut target = raw.target;
        if let Some(ref u) = target.url {
            target.url = Some(scrub_url_for_display(u));
        }
        let (frame_seq, tainted, state) = {
            let mut f = lock_or_recover(&entry.fence);
            if f.state == SessionState::Closed {
                return Err(format!("session '{}' is closed", entry.id));
            }
            f.live_frame_seq = f.live_frame_seq.saturating_add(1);
            if target.untrusted {
                f.tainted = true;
            }
            f.last_target = Some(target.clone());
            (f.live_frame_seq, f.tainted, f.state)
        };
        Ok(LiveFrameResult {
            session_id: entry.id.clone(),
            frame_seq,
            mime_type: encoded.mime_type,
            width: encoded.width,
            height: encoded.height,
            state,
            backend: entry.backend.kind(),
            tainted,
            cursor_norm,
            target: Some(target),
            data_base64,
        })
    }

    /// Returns a bounded `@eN` a11y tree (password values always redacted) and
    /// compact non-secret action log for the human-only Workbench inspector drawer.
    pub async fn handle_live_a11y(
        &self,
        params: LiveA11yParams,
    ) -> Result<LiveA11yResult, String> {
        if !params.actor.as_deref().is_some_and(is_human_principal) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_ONLY}: live a11y requires a human principal"
            ));
        }
        let entry = self.resolve_session(Some(&params.session_id))?;
        let action_log: Vec<ActionLogEntry> = {
            let f = lock_or_recover(&entry.fence);
            if f.state == SessionState::Closed {
                return Err(format!("session '{}' is closed", entry.id));
            }
            f.action_log.iter().cloned().collect()
        };
        let Some(a11y) = entry.backend.accessibility() else {
            return Ok(LiveA11yResult {
                session_id: entry.id.clone(),
                available: false,
                node_count: 0,
                truncated: false,
                tree_text: String::new(),
                action_log,
            });
        };
        let cfg = self.config();
        let max_nodes = params
            .max_nodes
            .unwrap_or(cfg.max_snapshot_nodes)
            .min(cfg.max_snapshot_nodes);
        let max_bytes = cfg.max_snapshot_bytes.min(MAX_LIVE_A11Y_BYTES);
        let timeout = Duration::from_millis(cfg.action_timeout_ms);
        let cancel = CancellationToken::new();
        let _rt = tokio::time::timeout(timeout, entry.runtime.lock())
            .await
            .map_err(|_| "live a11y snapshot timed out".to_string())?;
        if lock_or_recover(&entry.fence).state == SessionState::Closed {
            return Err(format!("session '{}' is closed", entry.id));
        }
        let snap = tokio::time::timeout(
            timeout,
            a11y.snapshot(
                SnapshotOptions {
                    interactive_only: params.interactive_only,
                    max_nodes,
                    max_bytes,
                },
                &cancel,
            ),
        )
        .await
        .map_err(|_| {
            cancel.cancel();
            "live a11y snapshot timed out".to_string()
        })??;
        let clean_tree = sanitize_untrusted_text(&snap.tree_text);
        let over = clean_tree.len() > max_bytes;
        Ok(LiveA11yResult {
            session_id: entry.id.clone(),
            available: true,
            node_count: snap.node_count,
            truncated: snap.truncated || over,
            tree_text: truncate_utf8(&clean_tree, max_bytes),
            action_log,
        })
    }

    /// Dispatches interactive human takeover input onto a paused `browser` or
    /// `desktop` session.
    ///
    /// Security invariants (`specs/computer-use.md` §§2.4, 7.2):
    /// - Requires a verified `human:*` actor.
    /// - Only succeeds when `state == SessionState::Takeover` (returns
    ///   `E_TAKEOVER_REQUIRED` otherwise).
    /// - Rejected on `host` sessions (`E_HOST_DIRECT`; the human already
    ///   controls physical HID).
    /// - Keystrokes and typed text are NEVER appended to `action_log`, error
    ///   messages, Store, or TraceDb and are zeroized via `scrub_secrets`/`Drop`.
    pub async fn handle_takeover_input(
        &self,
        mut params: TakeoverInputParams,
    ) -> Result<TakeoverInputResult, String> {
        if !params.actor.as_deref().is_some_and(is_human_principal) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_ONLY}: takeover input requires a human principal"
            ));
        }
        let entry = self.resolve_session(Some(&params.session_id))?;
        if entry.backend.kind() == BackendKind::Host {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} E_HOST_DIRECT: takeover input forwarding is disabled on host sessions; use your physical keyboard and pointer directly"
            ));
        }
        let (start_epoch, cancel) = {
            let mut f = lock_or_recover(&entry.fence);
            if f.state != SessionState::Takeover || f.takeover_cancel.is_cancelled() {
                return Err(format!(
                    "E_TAKEOVER_REQUIRED: session '{}' is in state '{}'; enter human takeover first",
                    entry.id,
                    f.state.as_str()
                ));
            }
            f.last_used = Instant::now();
            (f.epoch, f.takeover_cancel.child_token())
        };

        let cfg = self.config();
        let timeout = Duration::from_millis(cfg.action_timeout_ms);
        let exited_err = || {
            format!(
                "E_TAKEOVER_REQUIRED: session '{}' exited human takeover",
                entry.id
            )
        };
        let mut rt = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(exited_err()),
            locked = tokio::time::timeout(timeout, entry.runtime.lock()) => {
                locked.map_err(|_| "takeover input timed out".to_string())?
            }
        };
        {
            let f = lock_or_recover(&entry.fence);
            if f.state != SessionState::Takeover
                || f.epoch != start_epoch
                || f.takeover_cancel.is_cancelled()
                || cancel.is_cancelled()
            {
                return Err(exited_err());
            }
        }
        let backend = entry.backend.as_ref();
        let dispatch = async {
            let resolve_norm_pt = |x: Option<f64>, y: Option<f64>, geom: &DisplayGeometry| {
                let (Some(nx), Some(ny)) = (x, y) else {
                    return Err("takeover pointer event requires normalized x and y".to_string());
                };
                geom.norm_to_logical(NormPoint::new(nx, ny)?)
            };
            match params.kind {
                TakeoverInputKind::PointerMove => {
                    let geom = backend.geometry().await?;
                    let pt = resolve_norm_pt(params.x, params.y, &geom)?;
                    update_cursor(&entry, &mut rt, pt).await;
                    let buttons = rt.held.buttons().to_vec();
                    backend
                        .pointer_move(pt, &buttons, &params.modifiers, &cancel)
                        .await
                }
                TakeoverInputKind::PointerDown => {
                    let geom = backend.geometry().await?;
                    let pt = resolve_norm_pt(params.x, params.y, &geom)?;
                    let btn = params.button.unwrap_or(MouseButton::Left);
                    update_cursor(&entry, &mut rt, pt).await;
                    rt.held.record_button_down(btn, pt);
                    backend
                        .pointer_down(pt, btn, 1, &params.modifiers, &cancel)
                        .await
                }
                TakeoverInputKind::PointerUp => {
                    let geom = backend.geometry().await?;
                    let pt = resolve_norm_pt(params.x, params.y, &geom)?;
                    let btn = params.button.unwrap_or(MouseButton::Left);
                    update_cursor(&entry, &mut rt, pt).await;
                    let r = backend
                        .pointer_up(pt, btn, 1, &params.modifiers, &cancel)
                        .await;
                    if r.is_ok() {
                        rt.held.record_button_up(btn);
                    }
                    r
                }
                TakeoverInputKind::Click | TakeoverInputKind::DoubleClick => {
                    let geom = backend.geometry().await?;
                    let pt = resolve_norm_pt(params.x, params.y, &geom)?;
                    let btn = params.button.unwrap_or(MouseButton::Left);
                    let clicks = if params.kind == TakeoverInputKind::DoubleClick {
                        2
                    } else {
                        1
                    };
                    update_cursor(&entry, &mut rt, pt).await;
                    click_at(
                        backend,
                        &mut rt.held,
                        pt,
                        btn,
                        clicks,
                        &params.modifiers,
                        &cancel,
                    )
                    .await
                }
                TakeoverInputKind::Scroll => {
                    let dx = params.delta_x.unwrap_or(0.0);
                    let dy = params.delta_y.unwrap_or(0.0);
                    if !dx.is_finite()
                        || !dy.is_finite()
                        || dx.abs() > MAX_SCROLL_DELTA
                        || dy.abs() > MAX_SCROLL_DELTA
                    {
                        return Err("invalid takeover scroll delta".into());
                    }
                    let geom = backend.geometry().await?;
                    let pt = if params.x.is_some() && params.y.is_some() {
                        resolve_norm_pt(params.x, params.y, &geom)?
                    } else if let Some(cur) = rt.cursor_logical {
                        cur
                    } else {
                        geom.norm_to_logical(NormPoint::new(500.0, 500.0)?)?
                    };
                    update_cursor(&entry, &mut rt, pt).await;
                    backend.scroll(pt, dx, dy, &params.modifiers, &cancel).await
                }
                TakeoverInputKind::KeyDown => {
                    let raw_key = params
                        .key
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "takeover key_down requires key".to_string())?;
                    let chord = parse_key_chord(raw_key, &params.modifiers)
                        .map_err(|_| "invalid takeover key".to_string())?;
                    rt.held.record_key_down(&chord.key);
                    backend
                        .key_down(&chord.key, &chord.modifiers, &cancel)
                        .await
                        .map_err(|_| "takeover key_down dispatch failed".to_string())
                }
                TakeoverInputKind::KeyUp => {
                    let raw_key = params
                        .key
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "takeover key_up requires key".to_string())?;
                    let chord = parse_key_chord(raw_key, &params.modifiers)
                        .map_err(|_| "invalid takeover key".to_string())?;
                    let r = backend
                        .key_up(&chord.key, &chord.modifiers, &cancel)
                        .await
                        .map_err(|_| "takeover key_up dispatch failed".to_string());
                    if r.is_ok() {
                        rt.held.record_key_up(&chord.key);
                    }
                    r
                }
                TakeoverInputKind::Key => {
                    let raw_key = params
                        .key
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "takeover key requires key".to_string())?;
                    let chord = parse_key_chord(raw_key, &params.modifiers)
                        .map_err(|_| "invalid takeover key".to_string())?;
                    press_chord(backend, &mut rt.held, &chord.modifiers, &chord.key, &cancel)
                        .await
                        .map_err(|_| "takeover key dispatch failed".to_string())
                }
                TakeoverInputKind::Type => {
                    let text = params
                        .text
                        .as_deref()
                        .ok_or_else(|| "takeover type requires text".to_string())?;
                    if text.len() > MAX_TYPE_BYTES {
                        return Err("takeover text exceeds size cap".into());
                    }
                    if !text.is_empty() {
                        backend
                            .insert_text(text, &cancel)
                            .await
                            .map_err(|_| "takeover text dispatch failed".to_string())?;
                    }
                    Ok(())
                }
            }
        };
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(exited_err()),
            timed = tokio::time::timeout(timeout, dispatch) => {
                timed.unwrap_or_else(|_| Err("takeover input timed out".to_string()))
            }
        };
        params.scrub_secrets();
        let cancelled = cancel.is_cancelled();
        if outcome.is_err() || cancelled {
            cancel.cancel();
            // Discard release errors so a failed takeover key name is never echoed.
            let _ = rt.held.release_all(backend, RELEASE_STEP_TIMEOUT).await;
            rt.last_frame = None;
        }
        outcome?;
        if cancelled {
            return Err(exited_err());
        }
        rt.last_frame = None;
        let cursor_norm = lock_or_recover(&entry.fence).cursor_norm;
        Ok(TakeoverInputResult {
            ok: true,
            session_id: entry.id.clone(),
            cursor_norm,
        })
    }
}

pub(super) async fn update_cursor(
    entry: &SessionEntry,
    rt: &mut SessionRuntime,
    pt: LogicalPoint,
) {
    rt.cursor_logical = Some(pt);
    rt.held.set_point(pt);
    if let Ok(geom) = entry.backend.geometry().await {
        if let Ok(norm) = geom.logical_to_norm(pt) {
            lock_or_recover(&entry.fence).cursor_norm = Some(norm);
        }
    }
}

pub(super) async fn press_modifiers(
    backend: &dyn DisplayBackend,
    held: &mut HeldInputTracker,
    modifiers: &[KeyModifier],
    cancel: &CancellationToken,
) -> Result<(), String> {
    for &m in modifiers {
        if held.modifiers().contains(&m) {
            continue;
        }
        // Record before awaiting so a timeout mid-dispatch still releases it.
        held.record_modifier_down(m);
        let active = held.modifiers().to_vec();
        backend.key_down(m.key_name(), &active, cancel).await?;
    }
    Ok(())
}

pub(super) async fn release_modifiers(
    backend: &dyn DisplayBackend,
    held: &mut HeldInputTracker,
    cancel: &CancellationToken,
) -> Result<(), String> {
    while let Some(&m) = held.modifiers().last() {
        let mut remaining = held.modifiers().to_vec();
        remaining.pop();
        backend.key_up(m.key_name(), &remaining, cancel).await?;
        held.record_modifier_up(m);
    }
    Ok(())
}

pub(super) async fn click_at(
    backend: &dyn DisplayBackend,
    held: &mut HeldInputTracker,
    pt: LogicalPoint,
    button: MouseButton,
    clicks: u32,
    modifiers: &[KeyModifier],
    cancel: &CancellationToken,
) -> Result<(), String> {
    press_modifiers(backend, held, modifiers, cancel).await?;
    let mods = held.modifiers().to_vec();
    backend.pointer_move(pt, &[], &mods, cancel).await?;
    for count in 1..=clicks.max(1) {
        held.record_button_down(button, pt);
        backend
            .pointer_down(pt, button, count, &mods, cancel)
            .await?;
        backend.pointer_up(pt, button, count, &mods, cancel).await?;
        held.record_button_up(button);
    }
    release_modifiers(backend, held, cancel).await
}

pub(super) async fn press_chord(
    backend: &dyn DisplayBackend,
    held: &mut HeldInputTracker,
    modifiers: &[KeyModifier],
    key: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    press_modifiers(backend, held, modifiers, cancel).await?;
    let mods = held.modifiers().to_vec();
    held.record_key_down(key);
    backend.key_down(key, &mods, cancel).await?;
    backend.key_up(key, &mods, cancel).await?;
    held.record_key_up(key);
    release_modifiers(backend, held, cancel).await
}

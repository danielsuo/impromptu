//! Backend-agnostic [`SessionManager`] owning bounded concurrent computer-use
//! sessions, idle-TTL reaping, `plugin/shutdown` teardown, pause/takeover/resume
//! fencing, coordinate/zoom resolution, held-input cleanup, and the six
//! canonical tool operations.

use crate::backend::{
    BackendCapabilities, BackendKind, DisplayBackend, HeldInputTracker, KeyModifier, MouseButton,
    SnapshotOptions, TargetInfo, TargetSensitivity,
};
use crate::browser::keys::parse_key_chord;
use crate::browser::{BrowserBackend, BrowserOpenOptions};
use crate::config::{resolve_confined_profile_dir, ComputerConfig, ComputerHostConfig};
use crate::contract::{
    ActArgs, ActKind, ControlAction, DesktopDriver, HostOpenArgs, HostScope, HostStopParams,
    HostStopResult, NavigateAction, NavigateArgs, ScreenshotArgs, SessionAction, SessionArgs,
    SessionMode, SessionState, SnapshotArgs, ZoomArgs, ERR_HUMAN_ONLY, ERR_HUMAN_TAKEOVER,
    ERR_PAUSED_TAKEOVER, ERR_STALE_FRAME, POLICY_BLOCKED_PREFIX, TOOL_COMPUTER_HOST_OPEN,
    TOOL_COMPUTER_NAVIGATE, TOOL_COMPUTER_SESSION,
};
use crate::coords::{CoordSpace, DisplayGeometry, LogicalPoint, NormPoint, NormRect, ZoomRegion};
use crate::desktop::container::CheckedDesktopEndpoint;
use crate::desktop::{DesktopBackend, DesktopOpenOptions};
use crate::framing::{sanitize_untrusted_text, truncate_utf8, wrap_untrusted_content};
use crate::host::contention::{YieldEvent, YieldReason};
use crate::host::coords::validate_zoom_geometry;
use crate::host::{filter_host_env, host_env_from_process, HostBackend, HostOpenOptions};
use crate::imaging::{crop_rgba, render_frame, EncodedFrame, RenderOptions};
use crate::policy::{PolicyHandle, UrlCheckContext};
use async_trait::async_trait;
use image::RgbaImage;
use impromptu_core::lock_or_recover;
use impromptu_store::is_human_principal;
use impromptu_turn::Part;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MAX_DRAG_STEPS: u32 = 64;
const DEFAULT_DRAG_STEPS: u32 = 8;
const MAX_WAIT_MS: u64 = 30_000;
const DEFAULT_WAIT_MS: u64 = 500;
const MAX_SETTLE_MS: u64 = 5_000;
const MAX_TYPE_BYTES: usize = 16 * 1024;
const MAX_SCROLL_DELTA: f64 = 20_000.0;
const MAX_ZOOM_HISTORY: usize = 8;
const MAX_REASON_BYTES: usize = 200;
const RELEASE_STEP_TIMEOUT: Duration = Duration::from_millis(500);

/// Request forwarded to a [`BackendFactory`] when opening a session.
#[derive(Debug, Clone)]
pub struct BackendOpenRequest {
    pub backend: BackendKind,
    pub mode: SessionMode,
    pub driver: Option<DesktopDriver>,
    pub profile_dir: Option<PathBuf>,
    pub cdp_url: Option<String>,
    pub desktop_endpoint: Option<CheckedDesktopEndpoint>,
    pub app_cmd: Vec<String>,
    pub host: Option<HostOpenOptions>,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub device_scale_factor: f64,
    pub override_attached_viewport: bool,
    pub override_attached_logical_size: bool,
    pub config: ComputerConfig,
    pub policy: PolicyHandle,
    pub principal: Option<String>,
}

/// Pluggable backend factory so `CU-3` (`desktop`), `CU-4` (`host`), and
/// hermetic tests construct [`DisplayBackend`] instances without changing
/// [`SessionManager`] or tool contracts.
#[async_trait]
pub trait BackendFactory: Send + Sync {
    async fn open(
        &self,
        req: BackendOpenRequest,
        cancel: &CancellationToken,
    ) -> Result<Arc<dyn DisplayBackend>, String>;
}

/// Default factory shipping the Phase 1 CDP `browser` backend.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultBackendFactory;

#[async_trait]
impl BackendFactory for DefaultBackendFactory {
    async fn open(
        &self,
        req: BackendOpenRequest,
        cancel: &CancellationToken,
    ) -> Result<Arc<dyn DisplayBackend>, String> {
        match req.backend {
            BackendKind::Browser => {
                let backend = BrowserBackend::open(
                    BrowserOpenOptions {
                        mode: req.mode,
                        browser_bin: req.config.browser_bin.clone(),
                        headless: req.config.headless,
                        no_sandbox: req.config.browser_no_sandbox,
                        viewport_width: req.viewport_width,
                        viewport_height: req.viewport_height,
                        device_scale_factor: req.device_scale_factor,
                        override_attached_viewport: req.override_attached_viewport,
                        persistent_profile_dir: req.profile_dir,
                        cdp_url: req.cdp_url,
                        action_timeout: Duration::from_millis(req.config.action_timeout_ms),
                        navigation_timeout: Duration::from_millis(req.config.navigation_timeout_ms),
                        policy: req.policy,
                        principal: req.principal,
                    },
                    cancel,
                )
                .await?;
                Ok(Arc::new(backend))
            }
            BackendKind::Desktop => {
                let driver = req.driver.unwrap_or(req.config.desktop_driver);
                let backend = DesktopBackend::open(
                    DesktopOpenOptions {
                        mode: req.mode,
                        driver,
                        attached_endpoint: req.desktop_endpoint,
                        app_cmd: req.app_cmd,
                        viewport_width: req.viewport_width,
                        viewport_height: req.viewport_height,
                        device_scale_factor: req.device_scale_factor,
                        override_attached_viewport: req.override_attached_logical_size,
                        config: req.config,
                        policy: req.policy,
                    },
                    cancel,
                )
                .await?;
                Ok(Arc::new(backend))
            }
            BackendKind::Host => {
                let opts = req.host.ok_or_else(|| {
                    "backend 'host' requires validated computer_host options".to_string()
                })?;
                let backend = Box::pin(HostBackend::open(opts, cancel)).await?;
                Ok(Arc::new(backend))
            }
        }
    }
}

/// Caller metadata extracted from trusted host context (never from tool args).
#[derive(Debug, Clone, Default)]
pub struct CallContext {
    pub principal: Option<String>,
    pub turn: u64,
    pub cancel: CancellationToken,
    /// `true` when invoked from an `inproc://` (`trusted["spawn_id"]`) or
    /// `proc://` (`HelloParams.host.is_subagent || spawn_depth > 0`) subagent.
    pub is_subagent: bool,
}

/// Tool response produced by [`SessionManager`] (text + optional inline image
/// parts + whether untrusted external content was observed).
#[derive(Debug, Clone)]
pub struct ToolOutcome {
    pub text: String,
    pub parts: Vec<Part>,
    pub untrusted: bool,
}

impl ToolOutcome {
    fn json(val: Value, untrusted: bool) -> Self {
        Self {
            text: val.to_string(),
            parts: Vec::new(),
            untrusted,
        }
    }
}

/// Public summary of a single session (returned by `computer_session` and
/// `computer/sessions`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSummary {
    pub session_id: String,
    pub backend: BackendKind,
    pub mode: SessionMode,
    pub state: SessionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub takeover_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed_pid: Option<u32>,
    pub capabilities: BackendCapabilities,
    pub tainted: bool,
    pub frame_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_frame_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_zoom_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_norm: Option<NormPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<TargetInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_scope: Option<HostScope>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_apps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yield_reason: Option<YieldReason>,
    pub idle_secs: u64,
}

/// Response payload for `computer/sessions`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionsListResult {
    pub sessions: Vec<SessionSummary>,
}

struct CachedFrame {
    frame_id: String,
    image: RgbaImage,
    geometry: DisplayGeometry,
    target: TargetInfo,
}

struct SessionFence {
    state: SessionState,
    pause_reason: Option<String>,
    yield_reason: Option<YieldReason>,
    takeover_by: Option<String>,
    /// `true` when takeover was initiated by a human (so only a human caller
    /// may resume it, preventing an agent from grabbing control back mid-SSO).
    human_locked: bool,
    /// `true` when a host session was permanently revoked (or its portal closed).
    revoked: bool,
    /// Monotonic counter bumped on every lifecycle transition to fence `Resume`.
    epoch: u64,
    /// Cancelled immediately on `pause`, `takeover`, or `close` to abort any
    /// in-flight agent action.
    active_cancel: CancellationToken,
    last_used: Instant,
    tainted: bool,
    frame_count: u64,
    last_frame_id: Option<String>,
    active_zoom_id: Option<String>,
    cursor_norm: Option<NormPoint>,
    last_target: Option<TargetInfo>,
}

struct SessionRuntime {
    held: HeldInputTracker,
    cursor_logical: Option<LogicalPoint>,
    last_frame: Option<CachedFrame>,
    zooms: Vec<ZoomRegion>,
    next_zoom: u64,
}

struct SessionEntry {
    id: String,
    mode: SessionMode,
    profile: Option<String>,
    backend: Arc<dyn DisplayBackend>,
    fence: Mutex<SessionFence>,
    runtime: AsyncMutex<SessionRuntime>,
}

impl SessionEntry {
    fn sync_host_yield(&self) -> Option<YieldEvent> {
        let ev = self.backend.host_control()?.yielded()?;
        let mut f = lock_or_recover(&self.fence);
        if f.state == SessionState::Closed {
            return Some(ev);
        }
        if matches!(f.state, SessionState::Active | SessionState::Paused) {
            f.state = SessionState::PausedByUser;
            f.pause_reason = Some(ev.detail.clone());
            f.yield_reason = Some(ev.reason);
            f.human_locked = true;
            f.revoked |= ev.reason.is_terminal();
            f.epoch = f.epoch.wrapping_add(1);
            f.active_cancel.cancel();
        } else if f.state == SessionState::PausedByUser
            && (ev.reason.is_terminal()
                || (ev.reason == YieldReason::KillSwitch
                    && f.yield_reason == Some(YieldReason::KeyPress)))
        {
            f.pause_reason = Some(ev.detail.clone());
            f.yield_reason = Some(ev.reason);
            f.revoked |= ev.reason.is_terminal();
            f.epoch = f.epoch.wrapping_add(1);
        } else if ev.reason.is_terminal() {
            f.revoked = true;
            f.yield_reason = Some(ev.reason);
            f.epoch = f.epoch.wrapping_add(1);
        }
        Some(ev)
    }

    fn summary(&self, now: Instant) -> SessionSummary {
        let _ = self.sync_host_yield();
        let (host_scope, allowed_apps, display_id) = match self.backend.host_control() {
            Some(hc) => (Some(hc.scope()), hc.allowed_apps(), hc.active_display_id()),
            None => (None, Vec::new(), None),
        };
        let f = lock_or_recover(&self.fence);
        SessionSummary {
            session_id: self.id.clone(),
            backend: self.backend.kind(),
            mode: self.mode,
            state: f.state,
            pause_reason: f.pause_reason.clone(),
            takeover_by: f.takeover_by.clone(),
            profile: self.profile.clone(),
            managed_pid: self.backend.managed_pid(),
            capabilities: self.backend.capabilities(),
            tainted: f.tainted,
            frame_count: f.frame_count,
            last_frame_id: f.last_frame_id.clone(),
            active_zoom_id: f.active_zoom_id.clone(),
            cursor_norm: f.cursor_norm,
            target: f.last_target.clone(),
            host_scope,
            allowed_apps,
            display_id,
            yield_reason: f.yield_reason,
            idle_secs: now.saturating_duration_since(f.last_used).as_secs(),
        }
    }

    fn check_agent_allowed(&self, op: &str) -> Result<CancellationToken, String> {
        let _ = self.sync_host_yield();
        let mut f = lock_or_recover(&self.fence);
        match f.state {
            SessionState::Active => {
                f.last_used = Instant::now();
                Ok(f.active_cancel.child_token())
            }
            SessionState::Paused => {
                let why = f
                    .pause_reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                Err(format!(
                    "{POLICY_BLOCKED_PREFIX} session '{}' is paused{why}; '{op}' is blocked until explicit resume",
                    self.id
                ))
            }
            SessionState::PausedByUser => {
                let why = f
                    .pause_reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_PAUSED_TAKEOVER}: session '{}' is paused by user{why}; agent '{op}' is blocked until explicit human resume",
                    self.id
                ))
            }
            SessionState::Takeover => {
                let why = f
                    .pause_reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                Err(format!(
                    "{POLICY_BLOCKED_PREFIX} session '{}' is under human takeover{why}; agent '{op}' is blocked until explicit resume",
                    self.id
                ))
            }
            SessionState::Closed => Err(format!("session '{}' is closed", self.id)),
        }
    }

    fn record_target(&self, target: &TargetInfo) {
        let mut f = lock_or_recover(&self.fence);
        if target.untrusted {
            f.tainted = true;
        }
        f.last_target = Some(target.clone());
        f.last_used = Instant::now();
    }

    fn next_frame_id(&self) -> String {
        let mut f = lock_or_recover(&self.fence);
        f.frame_count += 1;
        let id = format!("{}:f{}", self.id, f.frame_count);
        f.last_frame_id = Some(id.clone());
        f.last_used = Instant::now();
        id
    }
}

/// Manages all live computer-use sessions inside one `impromptu-computer` runtime.
#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<ManagerInner>,
}

struct ManagerInner {
    config: RwLock<ComputerConfig>,
    state_dir: RwLock<Option<PathBuf>>,
    host_env: RwLock<BTreeMap<String, String>>,
    policy: PolicyHandle,
    factory: Arc<dyn BackendFactory>,
    sessions: Mutex<BTreeMap<String, Arc<SessionEntry>>>,
    open_gate: AsyncMutex<()>,
    next_id: AtomicU64,
    host_stop_epoch: AtomicU64,
}

impl SessionManager {
    pub fn new(
        config: ComputerConfig,
        state_dir: Option<PathBuf>,
        policy: PolicyHandle,
    ) -> Self {
        Self::with_factory(
            config,
            state_dir,
            policy,
            Arc::new(DefaultBackendFactory),
        )
    }

    pub fn with_factory(
        config: ComputerConfig,
        state_dir: Option<PathBuf>,
        policy: PolicyHandle,
        factory: Arc<dyn BackendFactory>,
    ) -> Self {
        policy.set_approval_state_dir(state_dir.clone());
        Self {
            inner: Arc::new(ManagerInner {
                config: RwLock::new(config),
                state_dir: RwLock::new(state_dir),
                host_env: RwLock::new(host_env_from_process()),
                policy,
                factory,
                sessions: Mutex::new(BTreeMap::new()),
                open_gate: AsyncMutex::new(()),
                next_id: AtomicU64::new(1),
                host_stop_epoch: AtomicU64::new(0),
            }),
        }
    }

    pub fn set_host_env(&self, env: BTreeMap<String, String>) {
        *self.inner.host_env.write().unwrap_or_else(|e| e.into_inner()) = filter_host_env(&env);
    }

    pub fn config(&self) -> ComputerConfig {
        self.inner
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn policy(&self) -> &PolicyHandle {
        &self.inner.policy
    }

    pub fn set_config_sync(&self, config: ComputerConfig, state_dir: Option<PathBuf>) {
        self.inner.policy.set_approval_state_dir(state_dir.clone());
        *self.inner.config.write().unwrap_or_else(|e| e.into_inner()) = config;
        *self
            .inner
            .state_dir
            .write()
            .unwrap_or_else(|e| e.into_inner()) = state_dir;
    }

    /// Updates `computer_host` enablement and config, narrowing active host
    /// sessions and immediately revoking/closing any host session when
    /// `computer_host` or `computer_policy` is disabled or its allowed apps
    /// become empty.
    pub async fn apply_host_config(&self, enabled: bool, config: ComputerHostConfig) {
        self.inner.policy.update_host(enabled, config.clone());
        let policy_on = self.inner.policy.is_enabled();
        let entries: Vec<Arc<SessionEntry>> = lock_or_recover(&self.inner.sessions)
            .values()
            .filter(|e| e.backend.kind() == BackendKind::Host)
            .cloned()
            .collect();
        for entry in entries {
            let outcome = if !enabled {
                Err("computer_host plugin group disabled".to_string())
            } else if !policy_on {
                Err("computer_policy plugin group disabled".to_string())
            } else if let Some(hc) = entry.backend.host_control() {
                hc.apply_host_config(&config)
            } else {
                Ok(false)
            };
            match outcome {
                Err(reason) => self.revoke_entry(&entry, &reason).await,
                Ok(true) => {
                    let mut rt = entry.runtime.lock().await;
                    rt.last_frame = None;
                    rt.zooms.clear();
                    lock_or_recover(&entry.fence).active_zoom_id = None;
                }
                Ok(false) => {}
            }
        }
    }

    fn guard_host_entry(&self, entry: &SessionEntry, ctx: &CallContext, op: &str) -> Result<(), String> {
        if entry.backend.kind() == BackendKind::Host {
            self.inner.policy.check_host_caller(ctx.is_subagent, op)?;
        }
        Ok(())
    }

    fn guard_host_subagent(
        &self,
        entry: &SessionEntry,
        ctx: &CallContext,
        op: &str,
    ) -> Result<(), String> {
        if entry.backend.kind() == BackendKind::Host {
            self.inner
                .policy
                .check_host_not_subagent(ctx.is_subagent, op)?;
        }
        Ok(())
    }

    async fn revoke_entry(&self, entry: &Arc<SessionEntry>, reason: &str) {
        lock_or_recover(&self.inner.sessions).remove(&entry.id);
        {
            let mut f = lock_or_recover(&entry.fence);
            f.revoked = true;
            f.yield_reason = Some(YieldReason::Revoked);
            f.pause_reason = Some(truncate_utf8(reason.trim(), MAX_REASON_BYTES));
            f.epoch = f.epoch.wrapping_add(1);
            f.active_cancel.cancel();
        }
        if let Some(hc) = entry.backend.host_control() {
            let _ = hc.emergency_stop(reason, true).await;
        }
        close_entry(entry).await;
    }

    /// Emergency stop or permanent revocation hook for one or all active
    /// `computer_host` sessions (served by `computer/host_stop`).
    pub async fn host_stop(&self, params: HostStopParams) -> Result<HostStopResult, String> {
        let targets: Vec<Arc<SessionEntry>> = match params
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(id) => {
                let entry = self.resolve_session(Some(id))?;
                if entry.backend.kind() != BackendKind::Host {
                    return Err(format!("session '{id}' is not a host session"));
                }
                vec![entry]
            }
            None => {
                let map = lock_or_recover(&self.inner.sessions);
                self.inner.host_stop_epoch.fetch_add(1, Ordering::AcqRel);
                map.values()
                    .filter(|e| e.backend.kind() == BackendKind::Host)
                    .cloned()
                    .collect()
            }
        };
        let reason = params
            .reason
            .as_deref()
            .map(|r| truncate_utf8(sanitize_untrusted_text(r).trim(), MAX_REASON_BYTES))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if params.revoke {
                    "host session revoked".to_string()
                } else {
                    "emergency stop requested".to_string()
                }
            });
        let actor = params
            .actor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut stopped = Vec::with_capacity(targets.len());
        for entry in targets {
            stopped.push(entry.id.clone());
            if params.revoke {
                self.revoke_entry(&entry, &reason).await;
            } else {
                {
                    let mut f = lock_or_recover(&entry.fence);
                    if f.state != SessionState::Closed {
                        f.state = SessionState::PausedByUser;
                        f.pause_reason = Some(reason.clone());
                        f.yield_reason = Some(YieldReason::EmergencyStop);
                        f.takeover_by = actor.clone();
                        f.human_locked = true;
                        f.epoch = f.epoch.wrapping_add(1);
                        f.active_cancel.cancel();
                    }
                }
                if let Some(hc) = entry.backend.host_control() {
                    let _ = hc.emergency_stop(&reason, false).await;
                }
                release_and_clear_frames(&entry).await;
            }
        }
        if params.revoke {
            self.inner.policy.host_approvals().clear_pending();
        }
        Ok(HostStopResult {
            stopped,
            revoked: params.revoke,
            pending_approvals_cleared: params.revoke,
        })
    }

    /// Updates runtime configuration and propagates live download policy to
    /// all currently open sessions.
    pub async fn apply_config(&self, config: ComputerConfig, state_dir: Option<PathBuf>) {
        self.set_config_sync(config, state_dir);
        let allow_dl = self.inner.policy.downloads_allowed();
        let entries: Vec<Arc<SessionEntry>> = lock_or_recover(&self.inner.sessions)
            .values()
            .cloned()
            .collect();
        for entry in entries {
            let _ = entry.backend.set_downloads_allowed(allow_dl).await;
        }
    }

    pub fn list_summaries(&self) -> Vec<SessionSummary> {
        let now = Instant::now();
        lock_or_recover(&self.inner.sessions)
            .values()
            .map(|e| e.summary(now))
            .collect()
    }

    /// Reaps sessions idle for at least `idle_ttl_secs` (or `ttl_override`),
    /// and enforces `computer_host`'s bounded `idle_pause_secs` /
    /// `idle_close_secs` (plus closing terminally revoked/portal-closed hosts).
    pub async fn reap_idle(&self, ttl_override: Option<Duration>) -> Vec<String> {
        let base_ttl =
            ttl_override.unwrap_or_else(|| Duration::from_secs(self.config().idle_ttl_secs));
        let hcfg = self.inner.policy.host_config();
        let host_close_ttl = ttl_override
            .unwrap_or_else(|| base_ttl.min(Duration::from_secs(hcfg.idle_close_secs)));
        let host_pause_ttl = Duration::from_secs(hcfg.idle_pause_secs);
        let now = Instant::now();
        let (expired, to_pause): (Vec<Arc<SessionEntry>>, Vec<Arc<SessionEntry>>) = {
            let mut map = lock_or_recover(&self.inner.sessions);
            let mut close_ids = Vec::new();
            let mut pause_list = Vec::new();
            for (id, e) in map.iter() {
                let is_host = e.backend.kind() == BackendKind::Host;
                if is_host {
                    let _ = e.sync_host_yield();
                }
                let mut f = lock_or_recover(&e.fence);
                let idle = now.saturating_duration_since(f.last_used);
                let ttl = if is_host { host_close_ttl } else { base_ttl };
                if idle >= ttl || (is_host && f.revoked) {
                    close_ids.push(id.clone());
                } else if is_host && f.state == SessionState::Active && idle >= host_pause_ttl {
                    f.state = SessionState::Paused;
                    f.pause_reason = Some(format!(
                        "host session auto-paused after {} s idle",
                        hcfg.idle_pause_secs
                    ));
                    f.yield_reason = Some(YieldReason::IdleTimeout);
                    f.human_locked = true;
                    f.epoch = f.epoch.wrapping_add(1);
                    f.active_cancel.cancel();
                    // Preserve `last_used` so `idle_close_secs` still fires on schedule.
                    pause_list.push(Arc::clone(e));
                }
            }
            let closed = close_ids
                .into_iter()
                .filter_map(|id| map.remove(&id))
                .collect();
            (closed, pause_list)
        };
        for entry in to_pause {
            release_and_clear_frames(&entry).await;
        }
        let mut closed_ids = Vec::with_capacity(expired.len());
        for entry in expired {
            closed_ids.push(entry.id.clone());
            close_entry(&entry).await;
        }
        closed_ids
    }

    /// Closes all active sessions, releasing held inputs and reaping managed
    /// process groups (while detaching cleanly from attached browsers).
    pub async fn shutdown_all(&self) -> usize {
        let entries: Vec<Arc<SessionEntry>> = {
            let mut map = lock_or_recover(&self.inner.sessions);
            std::mem::take(&mut *map).into_values().collect()
        };
        let count = entries.len();
        for entry in entries {
            close_entry(&entry).await;
        }
        count
    }

    /// Applies a pause/takeover/resume/close transition (used by both
    /// `computer_session` and the `computer/control` RPC).
    pub async fn control(
        &self,
        session_id: Option<&str>,
        action: ControlAction,
        reason: Option<&str>,
        actor: Option<&str>,
    ) -> Result<SessionSummary, String> {
        let entry = self.resolve_session(session_id)?;
        let clean_reason = reason
            .map(|r| truncate_utf8(sanitize_untrusted_text(r).trim(), MAX_REASON_BYTES))
            .filter(|s| !s.is_empty());
        let actor_str = actor.map(str::trim).filter(|s| !s.is_empty());
        let actor_is_human = actor_str.is_some_and(is_human_principal);

        match action {
            ControlAction::Pause | ControlAction::Takeover => {
                let _ = entry.sync_host_yield();
                let target_state = if action == ControlAction::Pause {
                    SessionState::Paused
                } else {
                    SessionState::Takeover
                };
                {
                    let mut f = lock_or_recover(&entry.fence);
                    if f.state == SessionState::Closed {
                        return Err(format!("session '{}' is already closed", entry.id));
                    }
                    if matches!(f.state, SessionState::Takeover | SessionState::PausedByUser)
                        && target_state == SessionState::Paused
                        && !actor_is_human
                    {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_ONLY}: session '{}' is under human takeover; \
                             only a human caller may change its state",
                            entry.id
                        ));
                    }
                    f.state = target_state;
                    f.pause_reason = clean_reason;
                    if target_state == SessionState::Takeover {
                        f.takeover_by = actor_str.map(str::to_string);
                        f.human_locked = true;
                    } else if actor_is_human {
                        f.human_locked = true;
                    }
                    f.epoch = f.epoch.wrapping_add(1);
                    f.active_cancel.cancel();
                    if actor_is_human || entry.backend.kind() != BackendKind::Host {
                        f.last_used = Instant::now();
                    }
                }
                // Wait for any in-flight action to exit, release held inputs,
                // and drop the cached frame on takeover so stale pre/mid-login
                // crops are never served after resume.
                let mut rt = entry.runtime.lock().await;
                let _ = rt
                    .held
                    .release_all(entry.backend.as_ref(), RELEASE_STEP_TIMEOUT)
                    .await;
                if target_state == SessionState::Takeover
                    || entry.backend.kind() == BackendKind::Host
                {
                    rt.last_frame = None;
                    rt.zooms.clear();
                    lock_or_recover(&entry.fence).active_zoom_id = None;
                }
                Ok(entry.summary(Instant::now()))
            }
            ControlAction::Resume => {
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
                    (f.state == SessionState::PausedByUser, f.epoch)
                };
                if entry.backend.kind() == BackendKind::Host {
                    self.inner.policy.check_host_caller(false, "resume")?;
                }
                if was_user_paused {
                    release_and_clear_frames(&entry).await;
                }
                if lock_or_recover(&entry.fence).epoch != start_epoch {
                    return Err(format!(
                        "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: session '{}' state changed concurrently during resume",
                        entry.id
                    ));
                }
                if let Some(hc) = entry.backend.host_control() {
                    if let Err(err) = hc.rearm_after_resume(actor_is_human).await {
                        let _ = entry.sync_host_yield();
                        return Err(err);
                    }
                }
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
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: session '{}' state changed concurrently during resume",
                            entry.id
                        ));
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
                    f.last_used = Instant::now();
                }
                spawn_host_yield_watcher(&entry);
                Ok(entry.summary(Instant::now()))
            }
            ControlAction::Close => {
                lock_or_recover(&self.inner.sessions).remove(&entry.id);
                close_entry(&entry).await;
                Ok(entry.summary(Instant::now()))
            }
            ControlAction::Revoke => {
                let why = clean_reason.as_deref().unwrap_or("session revoked");
                self.revoke_entry(&entry, why).await;
                if entry.backend.kind() == BackendKind::Host {
                    self.inner.policy.host_approvals().clear_pending();
                }
                Ok(entry.summary(Instant::now()))
            }
        }
    }

    /// Handles the `DoorClass::OneWay` `computer_host_open` tool.
    pub async fn handle_host_open(
        &self,
        args: HostOpenArgs,
        ctx: &CallContext,
    ) -> Result<ToolOutcome, String> {
        self.inner
            .policy
            .check_host_caller(ctx.is_subagent, TOOL_COMPUTER_HOST_OPEN)?;
        self.reap_idle(None).await;
        let _gate = self.inner.open_gate.lock().await;
        let stop_epoch = self.inner.host_stop_epoch.load(Ordering::Acquire);
        let cfg = self.config();
        let current = lock_or_recover(&self.inner.sessions).len();
        if current >= cfg.max_sessions {
            return Err(format!(
                "maximum concurrent computer sessions reached ({current}/{}); close an existing session first",
                cfg.max_sessions
            ));
        }
        let scope_policy = self
            .inner
            .policy
            .check_host_open(&args, ctx.principal.as_deref(), ctx.is_subagent, true)
            .await?;
        let host_config = self.inner.policy.host_config();
        let env = self
            .inner
            .host_env
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let host_opts = HostOpenOptions {
            driver: args.driver.or(host_config.driver),
            scope_policy,
            display_id: args
                .display_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            window_id: args
                .window_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            computer_config: cfg.clone(),
            host_config,
            env,
        };
        let backend = self
            .inner
            .factory
            .open(
                BackendOpenRequest {
                    backend: BackendKind::Host,
                    mode: SessionMode::Attach,
                    driver: None,
                    profile_dir: None,
                    cdp_url: None,
                    desktop_endpoint: None,
                    app_cmd: Vec::new(),
                    host: Some(host_opts),
                    viewport_width: cfg.viewport_width,
                    viewport_height: cfg.viewport_height,
                    device_scale_factor: cfg.device_scale_factor,
                    override_attached_viewport: false,
                    override_attached_logical_size: false,
                    config: cfg,
                    policy: self.inner.policy.clone(),
                    principal: ctx.principal.clone(),
                },
                &ctx.cancel,
            )
            .await?;

        let initial_target = backend.target_info().await.ok();
        let seq = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("cs-{seq}");
        let entry = Arc::new(SessionEntry {
            id: id.clone(),
            mode: SessionMode::Attach,
            profile: None,
            backend,
            fence: Mutex::new(SessionFence {
                state: SessionState::Active,
                pause_reason: None,
                yield_reason: None,
                takeover_by: None,
                human_locked: false,
                revoked: false,
                epoch: 0,
                active_cancel: CancellationToken::new(),
                last_used: Instant::now(),
                tainted: true,
                frame_count: 0,
                last_frame_id: None,
                active_zoom_id: None,
                cursor_norm: None,
                last_target: None,
            }),
            runtime: AsyncMutex::new(SessionRuntime {
                held: HeldInputTracker::default(),
                cursor_logical: None,
                last_frame: None,
                zooms: Vec::new(),
                next_zoom: 1,
            }),
        });
        if let Some(info) = initial_target {
            entry.record_target(&info);
        }
        // Re-check enablement, hot-reloaded config, and global host_stop under
        // the `sessions` lock so no concurrent reload/revoke can slip past.
        let insert_res = {
            let mut map = lock_or_recover(&self.inner.sessions);
            let check = if self.inner.host_stop_epoch.load(Ordering::Acquire) != stop_epoch {
                Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: host_stop fired while opening host session"
                ))
            } else {
                self.inner
                    .policy
                    .check_host_caller(ctx.is_subagent, TOOL_COMPUTER_HOST_OPEN)
                    .and_then(|()| match entry.backend.host_control() {
                        Some(hc) => hc.apply_host_config(&self.inner.policy.host_config()),
                        None => Ok(false),
                    })
            };
            match check {
                Ok(changed) => {
                    if changed {
                        lock_or_recover(&entry.fence).last_target = None;
                    }
                    map.insert(id, Arc::clone(&entry));
                    Ok(())
                }
                Err(err) => Err(err),
            }
        };
        if let Err(err) = insert_res {
            close_entry(&entry).await;
            return Err(err);
        }
        spawn_host_yield_watcher(&entry);
        let displays = entry
            .backend
            .host_control()
            .map(|hc| hc.displays())
            .unwrap_or_default();
        let summary = entry.summary(Instant::now());
        self.inner.policy.mark_turn_tainted(ctx.turn);
        Ok(ToolOutcome::json(
            json!({ "session": summary, "displays": displays, "untrusted": true }),
            true,
        ))
    }

    /// Handles `computer_session`.
    pub async fn handle_session(
        &self,
        args: SessionArgs,
        ctx: &CallContext,
    ) -> Result<ToolOutcome, String> {
        self.reap_idle(None).await;
        match args.action {
            SessionAction::Open => self.open_session(args, ctx).await,
            SessionAction::List => {
                let is_sub = ctx.is_subagent || self.inner.policy.is_host_subagent();
                let sessions: Vec<SessionSummary> = self
                    .list_summaries()
                    .into_iter()
                    .filter(|s| !(is_sub && s.backend == BackendKind::Host))
                    .collect();
                let untrusted = sessions.iter().any(|s| s.tainted);
                Ok(ToolOutcome::json(
                    json!({ "sessions": sessions, "untrusted": untrusted }),
                    untrusted,
                ))
            }
            SessionAction::Status => {
                let entry = self.resolve_session(args.session_id.as_deref())?;
                self.guard_host_subagent(&entry, ctx, TOOL_COMPUTER_SESSION)?;
                let summary = entry.summary(Instant::now());
                let untrusted = summary.tainted;
                Ok(ToolOutcome::json(
                    json!({ "session": summary, "untrusted": untrusted }),
                    untrusted,
                ))
            }
            SessionAction::Pause
            | SessionAction::Takeover
            | SessionAction::Resume
            | SessionAction::Close => {
                let entry = self.resolve_session(args.session_id.as_deref())?;
                self.guard_host_subagent(&entry, ctx, TOOL_COMPUTER_SESSION)?;
                let (ctrl, reason) = match args.action {
                    SessionAction::Pause => (ControlAction::Pause, args.reason.as_deref()),
                    SessionAction::Takeover => (ControlAction::Takeover, args.reason.as_deref()),
                    SessionAction::Resume => (ControlAction::Resume, None),
                    _ => (ControlAction::Close, None),
                };
                let summary = self
                    .control(Some(&entry.id), ctrl, reason, ctx.principal.as_deref())
                    .await?;
                let untrusted = summary.tainted;
                Ok(ToolOutcome::json(
                    json!({ "session": summary, "untrusted": untrusted }),
                    untrusted,
                ))
            }
            SessionAction::ListWindows => {
                let entry = self.resolve_session(args.session_id.as_deref())?;
                self.guard_host_entry(&entry, ctx, "computer_session list_windows")?;
                let fence_cancel = entry.check_agent_allowed("computer_session list_windows")?;
                let win = entry.backend.windows().ok_or_else(|| {
                    format!(
                        "backend '{}' does not support window listing",
                        entry.backend.kind().as_str()
                    )
                })?;
                let timeout = Duration::from_millis(self.config().action_timeout_ms);
                let _rt = entry.runtime.lock().await;
                let _ = entry.check_agent_allowed("computer_session list_windows")?;
                let (cancel, _link) = link_cancel(&fence_cancel, &ctx.cancel);
                let windows = tokio::time::timeout(timeout, win.list_windows(&cancel))
                    .await
                    .map_err(|_| "list_windows timed out".to_string())??;
                {
                    let mut f = lock_or_recover(&entry.fence);
                    f.tainted = true;
                    f.last_used = Instant::now();
                }
                self.inner.policy.mark_turn_tainted(ctx.turn);
                Ok(ToolOutcome::json(
                    json!({
                        "session_id": entry.id,
                        "windows": windows,
                        "untrusted": true,
                    }),
                    true,
                ))
            }
            SessionAction::FocusWindow => {
                let wid = args
                    .window_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "action=\"focus_window\" requires window_id".to_string())?;
                let entry = self.resolve_session(args.session_id.as_deref())?;
                self.guard_host_entry(&entry, ctx, "computer_session focus_window")?;
                let fence_cancel = entry.check_agent_allowed("computer_session focus_window")?;
                let win = entry.backend.windows().ok_or_else(|| {
                    format!(
                        "backend '{}' does not support window focusing",
                        entry.backend.kind().as_str()
                    )
                })?;
                let timeout = Duration::from_millis(self.config().action_timeout_ms);
                let mut rt = entry.runtime.lock().await;
                let _ = entry.check_agent_allowed("computer_session focus_window")?;
                let (cancel, _link) = link_cancel(&fence_cancel, &ctx.cancel);
                let target = tokio::time::timeout(timeout, win.focus_window(wid, &cancel))
                    .await
                    .map_err(|_| "focus_window timed out".to_string())??;
                rt.last_frame = None;
                rt.zooms.clear();
                lock_or_recover(&entry.fence).active_zoom_id = None;
                entry.record_target(&target);
                let untrusted = target.untrusted || lock_or_recover(&entry.fence).tainted;
                if untrusted {
                    self.inner.policy.mark_turn_tainted(ctx.turn);
                }
                Ok(ToolOutcome::json(
                    json!({
                        "session_id": entry.id,
                        "target": target,
                        "untrusted": untrusted,
                    }),
                    untrusted,
                ))
            }
        }
    }

    async fn open_session(
        &self,
        args: SessionArgs,
        ctx: &CallContext,
    ) -> Result<ToolOutcome, String> {
        let backend_kind = args.backend.unwrap_or(BackendKind::Browser);
        if backend_kind == BackendKind::Host {
            return Err(self.inner.policy.reject_host_via_session(ctx.is_subagent));
        }
        let _gate = self.inner.open_gate.lock().await;
        let cfg = self.config();
        let current = lock_or_recover(&self.inner.sessions).len();
        if current >= cfg.max_sessions {
            return Err(format!(
                "maximum concurrent computer sessions reached ({current}/{}); close an existing session first",
                cfg.max_sessions
            ));
        }
        let mode = args.mode.unwrap_or(SessionMode::Isolated);
        let override_attached_logical_size =
            args.viewport_width.is_some() && args.viewport_height.is_some();
        let override_attached_viewport = args.viewport_width.is_some()
            || args.viewport_height.is_some()
            || args.device_scale_factor.is_some();
        let viewport_width = args.viewport_width.unwrap_or(cfg.viewport_width);
        let viewport_height = args.viewport_height.unwrap_or(cfg.viewport_height);
        let device_scale_factor = args
            .device_scale_factor
            .unwrap_or(cfg.device_scale_factor);

        if !(320..=4096).contains(&viewport_width) {
            return Err(format!(
                "viewport_width ({viewport_width}) must be in 320..=4096"
            ));
        }
        if !(240..=4096).contains(&viewport_height) {
            return Err(format!(
                "viewport_height ({viewport_height}) must be in 240..=4096"
            ));
        }
        if !device_scale_factor.is_finite() || !(0.5..=4.0).contains(&device_scale_factor) {
            return Err(format!(
                "device_scale_factor ({device_scale_factor}) must be finite in 0.5..=4.0"
            ));
        }

        let (profile_name, profile_dir, cdp_url, driver, desktop_endpoint) =
            if backend_kind == BackendKind::Desktop {
                if args.cdp_url.is_some() {
                    return Err("cdp_url is only valid with backend=\"browser\"".into());
                }
                if args.profile.is_some() {
                    return Err("profile is only valid with backend=\"browser\"".into());
                }
                if args.url.is_some() {
                    return Err("url is not supported for backend=\"desktop\"".into());
                }
                match mode {
                    SessionMode::Isolated => {
                        if args.container_endpoint.is_some() {
                            return Err(
                                "container_endpoint is only valid with mode=\"attach\"".into(),
                            );
                        }
                        if args.xauthority_path.is_some() {
                            return Err(
                                "xauthority_path is only valid with mode=\"attach\"".into(),
                            );
                        }
                        let drv = args.driver.unwrap_or(cfg.desktop_driver);
                        if drv == DesktopDriver::Container {
                            return Err(
                                "driver=\"container\" requires mode=\"attach\" and container_endpoint"
                                    .into(),
                            );
                        }
                        if !args.app_cmd.is_empty() {
                            self.inner.policy.check_desktop_app(&args.app_cmd)?;
                        }
                        (None, None, None, Some(drv), None)
                    }
                    SessionMode::Persistent => {
                        return Err(
                            "backend 'desktop' does not support mode=\"persistent\" (use isolated or attach)"
                                .into(),
                        );
                    }
                    SessionMode::Attach => {
                        if !args.app_cmd.is_empty() {
                            return Err("app_cmd is not valid with desktop mode=\"attach\"".into());
                        }
                        let ep = args.container_endpoint.as_deref().ok_or_else(|| {
                            "desktop mode=\"attach\" requires container_endpoint".to_string()
                        })?;
                        let checked = self
                            .inner
                            .policy
                            .check_desktop_attach_endpoint(ep, args.xauthority_path.as_deref())
                            .await?;
                        let drv = args.driver.unwrap_or(DesktopDriver::Container);
                        match (drv, checked.endpoint.is_wayland()) {
                            (DesktopDriver::X11, true) => {
                                return Err(
                                    "driver=\"x11\" cannot attach to a wayland+unix:// endpoint"
                                        .into(),
                                );
                            }
                            (DesktopDriver::Wayland, false) => {
                                return Err(
                                    "driver=\"wayland\" requires a wayland+unix:// endpoint".into(),
                                );
                            }
                            _ => {}
                        }
                        (None, None, None, Some(drv), Some(checked))
                    }
                }
            } else {
                if args.driver.is_some()
                    || args.container_endpoint.is_some()
                    || args.xauthority_path.is_some()
                    || !args.app_cmd.is_empty()
                {
                    return Err(
                        "driver, container_endpoint, xauthority_path, and app_cmd are only valid with backend=\"desktop\""
                            .into(),
                    );
                }
                let (pname, pdir, cdp) = match mode {
                    SessionMode::Isolated => {
                        if args.profile.is_some() {
                            return Err("profile is only valid with mode=\"persistent\"".into());
                        }
                        if args.cdp_url.is_some() {
                            return Err("cdp_url is only valid with mode=\"attach\"".into());
                        }
                        (None, None, None)
                    }
                    SessionMode::Persistent => {
                        if args.cdp_url.is_some() {
                            return Err("cdp_url is only valid with mode=\"attach\"".into());
                        }
                        self.inner.policy.check_persistent_profile()?;
                        let name = args.profile.as_deref().ok_or_else(|| {
                            "mode=\"persistent\" requires a profile name".to_string()
                        })?;
                        let state_dir = self
                            .inner
                            .state_dir
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                            .ok_or_else(|| {
                                "mode=\"persistent\" requires a configured state_dir (plugins.computer.state_dir or host state_dir)"
                                    .to_string()
                            })?;
                        let dir = resolve_confined_profile_dir(&state_dir, name)?;
                        let in_use = lock_or_recover(&self.inner.sessions)
                            .values()
                            .any(|s| s.profile.as_deref() == Some(name));
                        if in_use {
                            return Err(format!(
                                "persistent profile '{name}' is already open in another session"
                            ));
                        }
                        (Some(name.to_string()), Some(dir), None)
                    }
                    SessionMode::Attach => {
                        if args.profile.is_some() {
                            return Err("profile is not valid with mode=\"attach\"".into());
                        }
                        let ep = args
                            .cdp_url
                            .as_deref()
                            .ok_or_else(|| "mode=\"attach\" requires cdp_url".to_string())?;
                        self.inner.policy.check_attach_endpoint(ep).await?;
                        (None, None, Some(ep.trim().to_string()))
                    }
                };
                (pname, pdir, cdp, None, None)
            };

        if let Some(url) = args.url.as_deref() {
            self.inner
                .policy
                .check_url(
                    url,
                    UrlCheckContext {
                        principal: ctx.principal.as_deref(),
                        tool_name: TOOL_COMPUTER_SESSION,
                        allow_about_blank: true,
                        consume_one_shot: false,
                    },
                )
                .await?;
        }

        let backend = self
            .inner
            .factory
            .open(
                BackendOpenRequest {
                    backend: backend_kind,
                    mode,
                    driver,
                    profile_dir,
                    cdp_url,
                    desktop_endpoint,
                    app_cmd: args.app_cmd.clone(),
                    host: None,
                    viewport_width,
                    viewport_height,
                    device_scale_factor,
                    override_attached_viewport,
                    override_attached_logical_size,
                    config: cfg,
                    policy: self.inner.policy.clone(),
                    principal: ctx.principal.clone(),
                },
                &ctx.cancel,
            )
            .await?;

        let seq = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("cs-{seq}");
        let entry = Arc::new(SessionEntry {
            id: id.clone(),
            mode,
            profile: profile_name,
            backend,
            fence: Mutex::new(SessionFence {
                state: SessionState::Active,
                pause_reason: None,
                yield_reason: None,
                takeover_by: None,
                human_locked: false,
                revoked: false,
                epoch: 0,
                active_cancel: CancellationToken::new(),
                last_used: Instant::now(),
                tainted: mode == SessionMode::Attach || backend_kind == BackendKind::Desktop,
                frame_count: 0,
                last_frame_id: None,
                active_zoom_id: None,
                cursor_norm: None,
                last_target: None,
            }),
            runtime: AsyncMutex::new(SessionRuntime {
                held: HeldInputTracker::default(),
                cursor_logical: None,
                last_frame: None,
                zooms: Vec::new(),
                next_zoom: 1,
            }),
        });

        if let Some(url) = args
            .url
            .as_deref()
            .filter(|u| !u.trim().eq_ignore_ascii_case("about:blank"))
        {
            let nav_res = match entry.backend.navigation() {
                Some(nav) => nav.navigate_url(url, &ctx.cancel).await,
                None => Err(format!(
                    "backend '{}' does not support URL navigation",
                    entry.backend.kind().as_str()
                )),
            };
            match nav_res {
                Ok(out) => entry.record_target(&out.target),
                Err(err) => {
                    close_entry(&entry).await;
                    return Err(err);
                }
            }
        } else if let Ok(info) = entry.backend.target_info().await {
            entry.record_target(&info);
        }

        let summary = entry.summary(Instant::now());
        let untrusted = summary.tainted;
        if untrusted {
            self.inner.policy.mark_turn_tainted(ctx.turn);
        }
        lock_or_recover(&self.inner.sessions).insert(id, entry);
        Ok(ToolOutcome::json(
            json!({ "session": summary, "untrusted": untrusted }),
            untrusted,
        ))
    }

    /// Handles `computer_snapshot`.
    pub async fn handle_snapshot(
        &self,
        args: SnapshotArgs,
        ctx: &CallContext,
    ) -> Result<ToolOutcome, String> {
        self.reap_idle(None).await;
        let entry = self.resolve_session(args.session_id.as_deref())?;
        self.guard_host_entry(&entry, ctx, "computer_snapshot")?;
        let fence_cancel = entry.check_agent_allowed("computer_snapshot")?;
        let a11y = entry.backend.accessibility().ok_or_else(|| {
            format!(
                "backend '{}' does not expose an accessibility tree; use computer_screenshot",
                entry.backend.kind().as_str()
            )
        })?;
        let cfg = self.config();
        let opts = SnapshotOptions {
            max_nodes: args
                .max_nodes
                .unwrap_or(cfg.max_snapshot_nodes)
                .clamp(1, cfg.max_snapshot_nodes),
            max_bytes: args
                .max_bytes
                .unwrap_or(cfg.max_snapshot_bytes)
                .clamp(128, cfg.max_snapshot_bytes),
            interactive_only: args.interactive_only,
        };

        let _rt = entry.runtime.lock().await;
        let _ = entry.check_agent_allowed("computer_snapshot")?;
        let (cancel, _link) = link_cancel(&fence_cancel, &ctx.cancel);
        let snap = tokio::time::timeout(
            Duration::from_millis(cfg.action_timeout_ms),
            a11y.snapshot(opts, &cancel),
        )
        .await
        .map_err(|_| "computer_snapshot timed out".to_string())??;

        entry.record_target(&snap.target);
        let untrusted = snap.target.untrusted || lock_or_recover(&entry.fence).tainted;
        if untrusted {
            self.inner.policy.mark_turn_tainted(ctx.turn);
        }
        let framed = wrap_untrusted_content(&snap.tree_text);
        let header = json!({
            "session_id": entry.id,
            "target": snap.target,
            "geometry": snap.geometry,
            "node_count": snap.node_count,
            "ref_count": snap.ref_count,
            "truncated": snap.truncated,
            "nonce": framed.nonce,
            "untrusted": untrusted,
        });
        Ok(ToolOutcome {
            text: format!("{header}\n{}", framed.text),
            parts: Vec::new(),
            untrusted,
        })
    }

    /// Handles `computer_screenshot`.
    pub async fn handle_screenshot(
        &self,
        args: ScreenshotArgs,
        ctx: &CallContext,
    ) -> Result<ToolOutcome, String> {
        self.reap_idle(None).await;
        let entry = self.resolve_session(args.session_id.as_deref())?;
        self.guard_host_entry(&entry, ctx, "computer_screenshot")?;
        let fence_cancel = entry.check_agent_allowed("computer_screenshot")?;
        let cfg = self.config();
        let mut rt = entry.runtime.lock().await;
        let _ = entry.check_agent_allowed("computer_screenshot")?;
        if let Some(did) = args
            .display_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let hc = entry.backend.host_control().ok_or_else(|| {
                format!(
                    "display_id is only supported on host sessions (got '{}')",
                    entry.backend.kind().as_str()
                )
            })?;
            let prev = hc.active_display_id();
            let chosen = hc.select_display(did)?;
            if prev.as_deref() != Some(chosen.display_id.as_str()) {
                rt.last_frame = None;
                rt.zooms.clear();
                lock_or_recover(&entry.fence).active_zoom_id = None;
            }
        }
        let (cancel, _link) = link_cancel(&fence_cancel, &ctx.cancel);

        let (frame_id, encoded, geom, target) = capture_and_render(
            &entry,
            &mut rt,
            &cfg,
            args.format.unwrap_or(cfg.image_format),
            args.draw_cursor.unwrap_or(cfg.draw_cursor),
            &cancel,
        )
        .await?;
        let untrusted = target.untrusted || lock_or_recover(&entry.fence).tainted;
        if untrusted {
            self.inner.policy.mark_turn_tainted(ctx.turn);
        }
        let cursor_norm = lock_or_recover(&entry.fence).cursor_norm;
        let mut receipt = json!({
            "session_id": entry.id,
            "frame_id": frame_id,
            "mime_type": encoded.mime_type,
            "width": encoded.width,
            "height": encoded.height,
            "bytes": encoded.byte_len,
            "sha256": encoded.sha256,
            "geometry": geom,
            "cursor_norm": cursor_norm,
            "target": target,
            "untrusted": untrusted,
        });
        if let Some(did) = entry
            .backend
            .host_control()
            .and_then(|hc| hc.active_display_id())
        {
            receipt["display_id"] = json!(did);
        }
        Ok(ToolOutcome {
            text: receipt.to_string(),
            parts: vec![encoded.part],
            untrusted,
        })
    }

    /// Handles `computer_zoom` (full-resolution crop from the backing frame).
    pub async fn handle_zoom(
        &self,
        args: ZoomArgs,
        ctx: &CallContext,
    ) -> Result<ToolOutcome, String> {
        let norm_rect = NormRect::new(args.x1, args.y1, args.x2, args.y2)?;
        self.reap_idle(None).await;
        let entry = self.resolve_session(args.session_id.as_deref())?;
        self.guard_host_entry(&entry, ctx, "computer_zoom")?;
        let fence_cancel = entry.check_agent_allowed("computer_zoom")?;
        let cfg = self.config();
        let mut rt = entry.runtime.lock().await;
        let _ = entry.check_agent_allowed("computer_zoom")?;
        let (cancel, _link) = link_cancel(&fence_cancel, &ctx.cancel);

        if args.refresh || rt.last_frame.is_none() {
            let raw = tokio::time::timeout(
                Duration::from_millis(cfg.action_timeout_ms),
                entry.backend.capture(&cancel),
            )
            .await
            .map_err(|_| "computer_zoom capture timed out".to_string())??;
            entry.record_target(&raw.target);
            let frame_id = entry.next_frame_id();
            rt.last_frame = Some(CachedFrame {
                frame_id,
                image: raw.image,
                geometry: raw.geometry,
                target: raw.target,
            });
        } else if let Some(hc) = entry.backend.host_control() {
            hc.verify_focus_for_observation(&cancel).await?;
            let live_geom = entry.backend.geometry().await?;
            if let Some(ref cached) = rt.last_frame {
                if cached.geometry != live_geom {
                    rt.last_frame = None;
                    return Err(format!(
                        "{ERR_STALE_FRAME}: cached host frame geometry no longer matches live \
                         display/window bounds; pass refresh=true or call computer_screenshot"
                    ));
                }
            }
        }

        let cached = rt
            .last_frame
            .as_ref()
            .ok_or_else(|| "no captured frame available for zoom".to_string())?;
        let zoom_id = format!("z{}", rt.next_zoom);
        let region = ZoomRegion::new(
            zoom_id.clone(),
            cached.frame_id.clone(),
            norm_rect,
            cached.geometry,
        )?;
        let cropped = crop_rgba(&cached.image, region.pixel_rect)?;
        let cursor_in_crop = rt
            .cursor_logical
            .and_then(|lp| cached.geometry.logical_to_physical(lp).ok())
            .and_then(|px| region.physical_to_crop_norm(px));
        let encoded = render_frame(
            &cropped,
            RenderOptions {
                max_width: cfg.max_capture_width,
                max_height: cfg.max_capture_height,
                max_inline_bytes: cfg.max_inline_image_bytes,
                format: args.format.unwrap_or(cfg.image_format),
                cursor_norm: cursor_in_crop,
                draw_cursor: args.draw_cursor.unwrap_or(cfg.draw_cursor),
            },
        )?;
        let target = cached.target.clone();
        let source_frame_id = cached.frame_id.clone();
        rt.next_zoom += 1;
        if rt.zooms.len() >= MAX_ZOOM_HISTORY {
            rt.zooms.remove(0);
        }
        rt.zooms.push(region.clone());
        lock_or_recover(&entry.fence).active_zoom_id = Some(zoom_id.clone());

        let untrusted = target.untrusted || lock_or_recover(&entry.fence).tainted;
        if untrusted {
            self.inner.policy.mark_turn_tainted(ctx.turn);
        }
        let receipt = json!({
            "session_id": entry.id,
            "frame_id": source_frame_id,
            "zoom_id": zoom_id,
            "norm_rect": region.norm_rect,
            "pixel_rect": region.pixel_rect,
            "mime_type": encoded.mime_type,
            "width": encoded.width,
            "height": encoded.height,
            "bytes": encoded.byte_len,
            "sha256": encoded.sha256,
            "geometry": region.geometry,
            "target": target,
            "untrusted": untrusted,
        });
        Ok(ToolOutcome {
            text: receipt.to_string(),
            parts: vec![encoded.part],
            untrusted,
        })
    }

    /// Handles `computer_act`, guaranteeing LIFO release of any pressed mouse
    /// buttons, keys, or modifiers on error, timeout, or cancellation.
    pub async fn handle_act(&self, args: ActArgs, ctx: &CallContext) -> Result<ToolOutcome, String> {
        self.reap_idle(None).await;
        let entry = self.resolve_session(args.session_id.as_deref())?;
        self.guard_host_entry(&entry, ctx, "computer_act")?;
        let fence_cancel = entry.check_agent_allowed("computer_act")?;
        let cfg = self.config();
        let settle_ms = args.settle_ms.unwrap_or(cfg.settle_ms);
        if settle_ms > MAX_SETTLE_MS {
            return Err(format!("settle_ms ({settle_ms}) must be in 0..={MAX_SETTLE_MS}"));
        }

        let mut rt = entry.runtime.lock().await;
        let _ = entry.check_agent_allowed("computer_act")?;
        let (cancel, _link) = link_cancel(&fence_cancel, &ctx.cancel);
        let timeout = if args.action == ActKind::Wait {
            let w = args.wait_ms.unwrap_or(DEFAULT_WAIT_MS);
            if w > MAX_WAIT_MS {
                return Err(format!("wait_ms ({w}) must be in 0..={MAX_WAIT_MS}"));
            }
            Duration::from_millis(w.saturating_add(cfg.action_timeout_ms))
        } else {
            Duration::from_millis(cfg.action_timeout_ms)
        };

        let exec_res = tokio::time::timeout(
            timeout,
            execute_action(&entry, &mut rt, &self.inner.policy, &args, &cancel),
        )
        .await;

        // Always unwind any still-held keys/buttons/modifiers on error, timeout,
        // or cancellation so the backend is never left with stuck input state.
        let yielded_ev = entry.sync_host_yield();
        let mut release_errs = Vec::new();
        if !rt.held.is_empty() || !matches!(exec_res, Ok(Ok(_))) || yielded_ev.is_some() {
            release_errs = rt
                .held
                .release_all(entry.backend.as_ref(), RELEASE_STEP_TIMEOUT)
                .await;
        }
        if let Some(ev) = yielded_ev {
            rt.last_frame = None;
            rt.zooms.clear();
            lock_or_recover(&entry.fence).active_zoom_id = None;
            let msg = format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: host session yielded ({}): {}",
                ev.reason.as_str(),
                ev.detail
            );
            return if release_errs.is_empty() {
                Err(msg)
            } else {
                Err(format!("{msg} (cleanup: {})", release_errs.join("; ")))
            };
        }

        let resolved_point = match exec_res {
            Ok(Ok(pt)) => pt,
            Ok(Err(err)) => {
                if release_errs.is_empty() {
                    return Err(err);
                }
                return Err(format!("{err} (cleanup: {})", release_errs.join("; ")));
            }
            Err(_) => {
                cancel.cancel();
                let msg = format!(
                    "computer_act '{}' timed out after {} ms",
                    args.action.as_str(),
                    timeout.as_millis()
                );
                if release_errs.is_empty() {
                    return Err(msg);
                }
                return Err(format!("{msg} (cleanup: {})", release_errs.join("; ")));
            }
        };

        // Invalidate cached full-res frame after mutating actions.
        if !matches!(args.action, ActKind::Move | ActKind::Wait) {
            rt.last_frame = None;
        }

        if args.action != ActKind::Wait && settle_ms > 0 {
            let _ = entry
                .backend
                .wait_settle(Duration::from_millis(settle_ms), &cancel)
                .await;
            if let Some(ev) = entry.sync_host_yield() {
                let _ = rt
                    .held
                    .release_all(entry.backend.as_ref(), RELEASE_STEP_TIMEOUT)
                    .await;
                rt.last_frame = None;
                rt.zooms.clear();
                lock_or_recover(&entry.fence).active_zoom_id = None;
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: host session yielded ({}): {}",
                    ev.reason.as_str(),
                    ev.detail
                ));
            }
        }

        let mut parts = Vec::new();
        let mut receipt = json!({
            "session_id": entry.id,
            "action": args.action.as_str(),
            "ok": true,
        });
        if let Some(pt) = resolved_point {
            receipt["logical_point"] = json!(pt);
            if let Ok(geom) = entry.backend.geometry().await {
                if let Ok(norm) = geom.logical_to_norm(pt) {
                    receipt["cursor_norm"] = json!(norm);
                }
            }
        }
        if args.action == ActKind::Type {
            // Never echo typed text back into receipts/logs (only char length).
            receipt["typed_chars"] = json!(args.text.as_deref().map_or(0, |s| s.chars().count()));
        }

        let target = if args.screenshot {
            let _ = entry.check_agent_allowed("computer_act screenshot")?;
            let (frame_id, encoded, geom, target) = capture_and_render(
                &entry,
                &mut rt,
                &cfg,
                cfg.image_format,
                cfg.draw_cursor,
                &cancel,
            )
            .await?;
            receipt["frame_id"] = json!(frame_id);
            receipt["mime_type"] = json!(encoded.mime_type);
            receipt["width"] = json!(encoded.width);
            receipt["height"] = json!(encoded.height);
            receipt["bytes"] = json!(encoded.byte_len);
            receipt["sha256"] = json!(encoded.sha256);
            receipt["geometry"] = json!(geom);
            parts.push(encoded.part);
            target
        } else {
            let info = entry.backend.target_info().await.unwrap_or(TargetInfo {
                untrusted: true,
                ..TargetInfo::default()
            });
            entry.record_target(&info);
            info
        };

        let untrusted = target.untrusted || lock_or_recover(&entry.fence).tainted;
        if untrusted {
            self.inner.policy.mark_turn_tainted(ctx.turn);
        }
        receipt["target"] = json!(target);
        receipt["untrusted"] = json!(untrusted);
        Ok(ToolOutcome {
            text: receipt.to_string(),
            parts,
            untrusted,
        })
    }

    /// Handles `computer_navigate`.
    pub async fn handle_navigate(
        &self,
        args: NavigateArgs,
        ctx: &CallContext,
    ) -> Result<ToolOutcome, String> {
        self.reap_idle(None).await;
        let entry = self.resolve_session(args.session_id.as_deref())?;
        self.guard_host_entry(&entry, ctx, "computer_navigate")?;
        let fence_cancel = entry.check_agent_allowed("computer_navigate")?;
        let nav = entry.backend.navigation().ok_or_else(|| {
            format!(
                "backend '{}' does not support navigation/tabs",
                entry.backend.kind().as_str()
            )
        })?;
        let mut rt = entry.runtime.lock().await;
        let _ = entry.check_agent_allowed("computer_navigate")?;
        let (cancel, _link) = link_cancel(&fence_cancel, &ctx.cancel);

        let outcome = match args.action {
            NavigateAction::Goto => {
                let url = args
                    .url
                    .as_deref()
                    .ok_or_else(|| "action=\"goto\" requires url".to_string())?;
                self.inner
                    .policy
                    .check_url(
                        url,
                        UrlCheckContext {
                            principal: ctx.principal.as_deref(),
                            tool_name: TOOL_COMPUTER_NAVIGATE,
                            allow_about_blank: false,
                            consume_one_shot: false,
                        },
                    )
                    .await?;
                nav.navigate_url(url, &cancel).await?
            }
            NavigateAction::Back => nav.go_back(&cancel).await?,
            NavigateAction::Forward => nav.go_forward(&cancel).await?,
            NavigateAction::Reload => nav.reload(&cancel).await?,
            NavigateAction::ListTabs => nav.list_tabs(&cancel).await?,
            NavigateAction::NewTab => {
                if let Some(url) = args.url.as_deref() {
                    self.inner
                        .policy
                        .check_url(
                            url,
                            UrlCheckContext {
                                principal: ctx.principal.as_deref(),
                                tool_name: TOOL_COMPUTER_NAVIGATE,
                                allow_about_blank: true,
                                consume_one_shot: false,
                            },
                        )
                        .await?;
                }
                nav.new_tab(args.url.as_deref(), &cancel).await?
            }
            NavigateAction::SwitchTab => {
                let tid = args
                    .tab_id
                    .as_deref()
                    .ok_or_else(|| "action=\"switch_tab\" requires tab_id".to_string())?;
                nav.switch_tab(tid, &cancel).await?
            }
            NavigateAction::CloseTab => nav.close_tab(args.tab_id.as_deref(), &cancel).await?,
        };

        if args.action != NavigateAction::ListTabs {
            rt.last_frame = None;
            rt.zooms.clear();
            lock_or_recover(&entry.fence).active_zoom_id = None;
        }
        entry.record_target(&outcome.target);
        let untrusted = outcome.target.untrusted || lock_or_recover(&entry.fence).tainted;
        if untrusted {
            self.inner.policy.mark_turn_tainted(ctx.turn);
        }
        Ok(ToolOutcome::json(
            json!({
                "session_id": entry.id,
                "target": outcome.target,
                "tabs": outcome.tabs,
                "untrusted": untrusted,
            }),
            untrusted,
        ))
    }

    fn resolve_session(&self, session_id: Option<&str>) -> Result<Arc<SessionEntry>, String> {
        let map = lock_or_recover(&self.inner.sessions);
        if let Some(id) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            return map
                .get(id)
                .cloned()
                .ok_or_else(|| format!("unknown computer session '{id}'"));
        }
        match map.len() {
            0 => Err("no active computer session; call computer_session(action=\"open\") first".into()),
            1 => map
                .values()
                .next()
                .cloned()
                .ok_or_else(|| "no active computer session".into()),
            n => Err(format!(
                "{n} computer sessions are open; specify session_id explicitly"
            )),
        }
    }
}

async fn capture_and_render(
    entry: &SessionEntry,
    rt: &mut SessionRuntime,
    cfg: &ComputerConfig,
    format: crate::imaging::ImageEncoding,
    draw_cursor: bool,
    cancel: &CancellationToken,
) -> Result<(String, EncodedFrame, DisplayGeometry, TargetInfo), String> {
    let raw = tokio::time::timeout(
        Duration::from_millis(cfg.action_timeout_ms),
        entry.backend.capture(cancel),
    )
    .await
    .map_err(|_| "screenshot capture timed out".to_string())??;
    entry.record_target(&raw.target);
    let cursor_norm = rt
        .cursor_logical
        .and_then(|lp| raw.geometry.logical_to_norm(lp).ok());
    let encoded = render_frame(
        &raw.image,
        RenderOptions {
            max_width: cfg.max_capture_width,
            max_height: cfg.max_capture_height,
            max_inline_bytes: cfg.max_inline_image_bytes,
            format,
            cursor_norm,
            draw_cursor,
        },
    )?;
    let frame_id = entry.next_frame_id();
    let geom = raw.geometry;
    let target = raw.target.clone();
    rt.last_frame = Some(CachedFrame {
        frame_id: frame_id.clone(),
        image: raw.image,
        geometry: geom,
        target: raw.target,
    });
    Ok((frame_id, encoded, geom, target))
}

struct TargetSpec<'a> {
    target_ref: Option<&'a str>,
    x: Option<f64>,
    y: Option<f64>,
    coord_space: Option<CoordSpace>,
    zoom_id: Option<&'a str>,
}

async fn resolve_target(
    entry: &SessionEntry,
    rt: &SessionRuntime,
    spec: TargetSpec<'_>,
    cancel: &CancellationToken,
) -> Result<(LogicalPoint, TargetSensitivity), String> {
    let has_ref = spec.target_ref.is_some_and(|s| !s.trim().is_empty());
    let has_xy = spec.x.is_some() || spec.y.is_some();
    if has_ref && has_xy {
        return Err("specify either 'ref' or '(x, y)', not both".into());
    }
    if let Some(r) = spec.target_ref.filter(|s| !s.trim().is_empty()) {
        let a11y = entry.backend.accessibility().ok_or_else(|| {
            format!(
                "backend '{}' does not support @ref targeting; pass (x, y)",
                entry.backend.kind().as_str()
            )
        })?;
        let resolved = a11y.resolve_ref(r, cancel).await?;
        return Ok((resolved.center, resolved.sensitivity));
    }
    let (Some(x), Some(y)) = (spec.x, spec.y) else {
        return Err("both 'x' and 'y' (in 0..=1000) or 'ref' are required".into());
    };
    let norm = NormPoint::new(x, y)?;
    let space = if spec.zoom_id.is_some() {
        if spec.coord_space == Some(CoordSpace::Screen) {
            return Err("cannot combine zoom_id with coord_space=\"screen\"".into());
        }
        CoordSpace::Zoom
    } else {
        spec.coord_space.unwrap_or(CoordSpace::Screen)
    };
    let pt = match space {
        CoordSpace::Screen => {
            let geom = entry.backend.geometry().await?;
            geom.norm_to_logical(norm)?
        }
        CoordSpace::Zoom => {
            let region = match spec.zoom_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(zid) => rt.zooms.iter().rev().find(|z| z.zoom_id == zid).ok_or_else(|| {
                    format!("unknown or expired zoom_id '{zid}'; call computer_zoom again")
                })?,
                None => rt.zooms.last().ok_or_else(|| {
                    "coord_space=\"zoom\" requires an active computer_zoom crop".to_string()
                })?,
            };
            if entry.backend.kind() == BackendKind::Host {
                let live_geom = entry.backend.geometry().await?;
                validate_zoom_geometry(region, &live_geom)?;
            }
            region.crop_norm_to_logical(norm)?
        }
    };
    let sens = match entry.backend.accessibility() {
        Some(a11y) => a11y.inspect_sensitivity(Some(pt), cancel).await?,
        None => TargetSensitivity::Normal,
    };
    Ok((pt, sens))
}

async fn update_cursor(entry: &SessionEntry, rt: &mut SessionRuntime, pt: LogicalPoint) {
    rt.cursor_logical = Some(pt);
    rt.held.set_point(pt);
    if let Ok(geom) = entry.backend.geometry().await {
        if let Ok(norm) = geom.logical_to_norm(pt) {
            lock_or_recover(&entry.fence).cursor_norm = Some(norm);
        }
    }
}

async fn press_modifiers(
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

async fn release_modifiers(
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

async fn click_at(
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

async fn press_chord(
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

async fn execute_action(
    entry: &SessionEntry,
    rt: &mut SessionRuntime,
    policy: &PolicyHandle,
    args: &ActArgs,
    cancel: &CancellationToken,
) -> Result<Option<LogicalPoint>, String> {
    let backend = entry.backend.as_ref();
    let primary_spec = TargetSpec {
        target_ref: args.target_ref.as_deref(),
        x: args.x,
        y: args.y,
        coord_space: args.coord_space,
        zoom_id: args.zoom_id.as_deref(),
    };
    let has_primary = args.target_ref.as_deref().is_some_and(|s| !s.trim().is_empty())
        || args.x.is_some()
        || args.y.is_some();

    match args.action {
        ActKind::Click | ActKind::DoubleClick | ActKind::TripleClick | ActKind::RightClick => {
            let (pt, sens) = resolve_target(entry, rt, primary_spec, cancel).await?;
            policy.check_target_sensitivity(args.action, sens)?;
            let (button, clicks) = match args.action {
                ActKind::Click => (args.button.unwrap_or(MouseButton::Left), 1),
                ActKind::DoubleClick => (args.button.unwrap_or(MouseButton::Left), 2),
                ActKind::TripleClick => (args.button.unwrap_or(MouseButton::Left), 3),
                ActKind::RightClick => (MouseButton::Right, 1),
                _ => unreachable!(),
            };
            policy.check_clipboard_button(backend.kind(), args.action, button)?;
            update_cursor(entry, rt, pt).await;
            click_at(backend, &mut rt.held, pt, button, clicks, &args.modifiers, cancel).await?;
            Ok(Some(pt))
        }
        ActKind::Move => {
            let (pt, _) = resolve_target(entry, rt, primary_spec, cancel).await?;
            update_cursor(entry, rt, pt).await;
            press_modifiers(backend, &mut rt.held, &args.modifiers, cancel).await?;
            let mods = rt.held.modifiers().to_vec();
            backend.pointer_move(pt, &[], &mods, cancel).await?;
            release_modifiers(backend, &mut rt.held, cancel).await?;
            Ok(Some(pt))
        }
        ActKind::Drag => {
            let steps = args.steps.unwrap_or(DEFAULT_DRAG_STEPS);
            if !(1..=MAX_DRAG_STEPS).contains(&steps) {
                return Err(format!("drag steps ({steps}) must be in 1..={MAX_DRAG_STEPS}"));
            }
            let (from, from_sens) = resolve_target(entry, rt, primary_spec, cancel).await?;
            policy.check_target_sensitivity(ActKind::Drag, from_sens)?;
            let (to, to_sens) = resolve_target(
                entry,
                rt,
                TargetSpec {
                    target_ref: args.to_ref.as_deref(),
                    x: args.to_x,
                    y: args.to_y,
                    coord_space: args.coord_space,
                    zoom_id: args.zoom_id.as_deref(),
                },
                cancel,
            )
            .await?;
            policy.check_target_sensitivity(ActKind::Drag, to_sens)?;
            let button = args.button.unwrap_or(MouseButton::Left);
            policy.check_clipboard_button(backend.kind(), ActKind::Drag, button)?;

            update_cursor(entry, rt, from).await;
            press_modifiers(backend, &mut rt.held, &args.modifiers, cancel).await?;
            let mods = rt.held.modifiers().to_vec();
            backend.pointer_move(from, &[], &mods, cancel).await?;
            rt.held.record_button_down(button, from);
            backend
                .pointer_down(from, button, 1, &mods, cancel)
                .await?;
            for i in 1..=steps {
                let t = f64::from(i) / f64::from(steps);
                let cur = LogicalPoint {
                    x: from.x + (to.x - from.x) * t,
                    y: from.y + (to.y - from.y) * t,
                };
                update_cursor(entry, rt, cur).await;
                backend.pointer_move(cur, &[button], &mods, cancel).await?;
            }
            backend.pointer_up(to, button, 1, &mods, cancel).await?;
            rt.held.record_button_up(button);
            release_modifiers(backend, &mut rt.held, cancel).await?;
            Ok(Some(to))
        }
        ActKind::Scroll => {
            let dx = args.delta_x.unwrap_or(0.0);
            let dy = args.delta_y.unwrap_or(0.0);
            if !dx.is_finite()
                || !dy.is_finite()
                || dx.abs() > MAX_SCROLL_DELTA
                || dy.abs() > MAX_SCROLL_DELTA
            {
                return Err(format!(
                    "scroll delta_x/delta_y must be finite within ±{MAX_SCROLL_DELTA}"
                ));
            }
            if dx == 0.0 && dy == 0.0 {
                return Err("scroll requires a non-zero delta_x or delta_y".into());
            }
            let pt = if has_primary {
                resolve_target(entry, rt, primary_spec, cancel).await?.0
            } else if let Some(cur) = rt.cursor_logical {
                cur
            } else {
                let geom = backend.geometry().await?;
                geom.norm_to_logical(NormPoint::new(500.0, 500.0)?)?
            };
            update_cursor(entry, rt, pt).await;
            press_modifiers(backend, &mut rt.held, &args.modifiers, cancel).await?;
            let mods = rt.held.modifiers().to_vec();
            backend.scroll(pt, dx, dy, &mods, cancel).await?;
            release_modifiers(backend, &mut rt.held, cancel).await?;
            Ok(Some(pt))
        }
        ActKind::Type => {
            let text = args
                .text
                .as_deref()
                .ok_or_else(|| "action=\"type\" requires text".to_string())?;
            if text.len() > MAX_TYPE_BYTES {
                return Err(format!(
                    "text length ({}) exceeds max {MAX_TYPE_BYTES} bytes",
                    text.len()
                ));
            }
            let mut clicked = None;
            if has_primary {
                let (pt, sens) = resolve_target(entry, rt, primary_spec, cancel).await?;
                policy.check_target_sensitivity(ActKind::Type, sens)?;
                update_cursor(entry, rt, pt).await;
                click_at(backend, &mut rt.held, pt, MouseButton::Left, 1, &[], cancel).await?;
                clicked = Some(pt);
            }
            // Re-check the currently focused element before typing (catches
            // JS focus redirects into a password or file input).
            if let Some(a11y) = backend.accessibility() {
                let focused = a11y.inspect_sensitivity(None, cancel).await?;
                policy.check_target_sensitivity(ActKind::Type, focused)?;
            }
            if args.clear_first {
                let sel_mod = backend.select_all_modifier();
                press_chord(backend, &mut rt.held, &[sel_mod], "a", cancel).await?;
                press_chord(backend, &mut rt.held, &[], "Backspace", cancel).await?;
            }
            if !text.is_empty() {
                backend.insert_text(text, cancel).await?;
            }
            Ok(clicked)
        }
        ActKind::Key => {
            let raw_key = args
                .key
                .as_deref()
                .ok_or_else(|| "action=\"key\" requires key".to_string())?;
            let chord = parse_key_chord(raw_key, &args.modifiers)?;
            policy.check_clipboard_chord(&chord.modifiers, &chord.key)?;
            let mut clicked = None;
            if has_primary {
                let (pt, sens) = resolve_target(entry, rt, primary_spec, cancel).await?;
                policy.check_target_sensitivity(ActKind::Key, sens)?;
                update_cursor(entry, rt, pt).await;
                click_at(backend, &mut rt.held, pt, MouseButton::Left, 1, &[], cancel).await?;
                clicked = Some(pt);
            }
            if let Some(a11y) = backend.accessibility() {
                let focused = a11y.inspect_sensitivity(None, cancel).await?;
                policy.check_target_sensitivity(ActKind::Key, focused)?;
            }
            press_chord(backend, &mut rt.held, &chord.modifiers, &chord.key, cancel).await?;
            Ok(clicked)
        }
        ActKind::Wait => {
            let ms = args.wait_ms.unwrap_or(DEFAULT_WAIT_MS);
            if ms > MAX_WAIT_MS {
                return Err(format!("wait_ms ({ms}) must be in 0..={MAX_WAIT_MS}"));
            }
            if ms > 0 {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err("wait cancelled".into()),
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                }
            }
            Ok(None)
        }
    }
}

fn spawn_host_yield_watcher(entry: &Arc<SessionEntry>) {
    let Some(hc) = entry.backend.host_control() else {
        return;
    };
    let yield_tok = hc.contention_token();
    let fence_tok = lock_or_recover(&entry.fence).active_cancel.clone();
    let weak = Arc::downgrade(entry);
    tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = fence_tok.cancelled() => {}
            _ = yield_tok.cancelled() => {
                if let Some(entry) = weak.upgrade() {
                    let _ = entry.sync_host_yield();
                    if let Some(hc) = entry.backend.host_control() {
                        hc.release_all_synthetic().await;
                    }
                    release_and_clear_frames(&entry).await;
                }
            }
        }
    });
}

async fn release_and_clear_frames(entry: &SessionEntry) {
    if let Ok(mut rt) = tokio::time::timeout(Duration::from_secs(2), entry.runtime.lock()).await {
        let _ = rt
            .held
            .release_all(entry.backend.as_ref(), RELEASE_STEP_TIMEOUT)
            .await;
        if let Some(hc) = entry.backend.host_control() {
            hc.release_all_synthetic().await;
        }
        rt.last_frame = None;
        rt.zooms.clear();
        lock_or_recover(&entry.fence).active_zoom_id = None;
    }
}

async fn close_entry(entry: &SessionEntry) {
    {
        let mut f = lock_or_recover(&entry.fence);
        f.state = SessionState::Closed;
        f.epoch = f.epoch.wrapping_add(1);
        f.active_cancel.cancel();
    }
    if let Ok(mut rt) = tokio::time::timeout(Duration::from_secs(2), entry.runtime.lock()).await {
        let _ = rt
            .held
            .release_all(entry.backend.as_ref(), RELEASE_STEP_TIMEOUT)
            .await;
        rt.last_frame = None;
        rt.zooms.clear();
    }
    let _ = entry.backend.close().await;
}

struct CancelLinkGuard {
    done: CancellationToken,
}

impl Drop for CancelLinkGuard {
    fn drop(&mut self) {
        self.done.cancel();
    }
}

fn link_cancel(a: &CancellationToken, b: &CancellationToken) -> (CancellationToken, CancelLinkGuard) {
    let linked = CancellationToken::new();
    let done = CancellationToken::new();
    if a.is_cancelled() || b.is_cancelled() {
        linked.cancel();
        return (linked, CancelLinkGuard { done });
    }
    let (ac, bc, lc, dc) = (a.clone(), b.clone(), linked.clone(), done.clone());
    tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = dc.cancelled() => {}
            _ = ac.cancelled() => lc.cancel(),
            _ = bc.cancelled() => lc.cancel(),
        }
    });
    (linked, CancelLinkGuard { done })
}

//! Direct Chrome DevTools Protocol (CDP) `browser` backend implementing
//! [`DisplayBackend`], [`AccessibilityBackend`], and [`NavigationBackend`].
//!
//! Supports three modes:
//! - `isolated` (default): managed Chromium child in its own PGID with an
//!   ephemeral `0700` temp profile deleted on close/timeout/shutdown.
//! - `persistent`: managed Chromium child backed by a named `0700` profile
//!   confined under `<state_dir>/computer/profiles/<slug>/`.
//! - `attach`: opt-in connection to an external CDP endpoint; closing detaches
//!   cleanly without issuing `Browser.close` or terminating the host browser.

pub mod a11y;
pub mod cdp;
pub mod keys;
pub mod launch;

use crate::backend::{
    A11ySnapshot, AccessibilityBackend, BackendCapabilities, BackendKind, DisplayBackend,
    KeyModifier, MouseButton, NavigationBackend, NavigationOutcome, RawCapture, ResolvedRef,
    SnapshotOptions, TabInfo, TargetInfo, TargetSensitivity,
};
use crate::contract::{SessionMode, POLICY_BLOCKED_PREFIX, TOOL_COMPUTER_NAVIGATE};
use crate::coords::{DisplayGeometry, LogicalPoint, NormRect};
use crate::framing::{sanitize_untrusted_text, scrub_url_for_display, truncate_utf8};
use crate::imaging::decode_png_base64;
use crate::policy::{is_untrusted_url, PolicyHandle, UrlCheckContext};
use a11y::{build_ax_snapshot, classify_dom_sensitivity, CdpRefEntry};
use async_trait::async_trait;
use cdp::{resolve_cdp_ws_url, CdpClient, CdpEvent};
use impromptu_core::lock_or_recover;
use keys::{cdp_buttons_mask, cdp_key_spec, cdp_modifier_mask};
use launch::{LaunchOptions, ManagedChromium};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const GUARD_CMD_TIMEOUT: Duration = Duration::from_secs(5);
const GUARD_CONCURRENCY: usize = 32;
const MAX_TITLE_BYTES: usize = 200;

/// Options for opening a [`BrowserBackend`].
#[derive(Debug, Clone)]
pub struct BrowserOpenOptions {
    pub mode: SessionMode,
    pub browser_bin: Option<String>,
    pub headless: bool,
    pub no_sandbox: bool,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub device_scale_factor: f64,
    /// When `true` in `attach` mode, apply `Emulation.setDeviceMetricsOverride`.
    pub override_attached_viewport: bool,
    pub persistent_profile_dir: Option<PathBuf>,
    pub cdp_url: Option<String>,
    pub action_timeout: Duration,
    pub navigation_timeout: Duration,
    pub policy: PolicyHandle,
    pub principal: Option<String>,
}

#[derive(Debug, Clone)]
struct BlockedEvent {
    reason: String,
    is_document: bool,
}

struct ActivePage {
    session_id: Option<String>,
    target_id: Option<String>,
    geometry: DisplayGeometry,
    refs: BTreeMap<String, CdpRefEntry>,
    target_sessions: BTreeMap<String, String>,
    attached_sessions: BTreeSet<String>,
    configured_sessions: BTreeSet<String>,
}

/// Live CDP browser backend.
pub struct BrowserBackend {
    cdp: CdpClient,
    attached: bool,
    direct_page: bool,
    managed_pid: Option<u32>,
    profile_dir: Option<PathBuf>,
    download_dir: Option<PathBuf>,
    viewport_width: u32,
    viewport_height: u32,
    device_scale_factor: f64,
    apply_viewport: bool,
    action_timeout: Duration,
    navigation_timeout: Duration,
    policy: PolicyHandle,
    principal: Option<String>,
    page: AsyncMutex<ActivePage>,
    last_blocked: Arc<Mutex<Option<BlockedEvent>>>,
    guard_task: Mutex<Option<JoinHandle<()>>>,
    managed: AsyncMutex<Option<ManagedChromium>>,
    closed: AtomicBool,
}

impl BrowserBackend {
    /// Launches or attaches to a Chromium instance over CDP and arms
    /// fail-closed `Fetch` interception, download denial, and file-chooser
    /// interception before returning.
    pub async fn open(
        opts: BrowserOpenOptions,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let initial_geom = DisplayGeometry::from_logical(
            0.0,
            0.0,
            opts.viewport_width,
            opts.viewport_height,
            opts.device_scale_factor,
        )?;

        let (mut managed, ws_url, attached) = match opts.mode {
            SessionMode::Isolated | SessionMode::Persistent => {
                let proc = ManagedChromium::launch(
                    LaunchOptions {
                        browser_bin: opts.browser_bin.clone(),
                        headless: opts.headless,
                        no_sandbox: opts.no_sandbox,
                        viewport_width: opts.viewport_width,
                        viewport_height: opts.viewport_height,
                        device_scale_factor: opts.device_scale_factor,
                        persistent_profile_dir: opts.persistent_profile_dir.clone(),
                    },
                    cancel,
                )
                .await?;
                let ws = proc.ws_url().to_string();
                (Some(proc), ws, false)
            }
            SessionMode::Attach => {
                let raw = opts
                    .cdp_url
                    .as_deref()
                    .ok_or_else(|| "mode=\"attach\" requires cdp_url".to_string())?;
                opts.policy.check_attach_endpoint(raw).await?;
                let ws = resolve_cdp_ws_url(raw, CONNECT_TIMEOUT).await?;
                (None, ws, true)
            }
        };

        let (cdp, guard_rx) = match CdpClient::connect(&ws_url, CONNECT_TIMEOUT).await {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(mut proc) = managed.take() {
                    proc.shutdown().await;
                }
                return Err(err);
            }
        };

        let direct_page = ws_url.contains("/devtools/page/");
        let managed_pid = managed.as_ref().map(ManagedChromium::pid);
        let profile_dir = managed.as_ref().map(|m| m.profile_dir().to_path_buf());
        let download_dir = managed.as_ref().map(|m| m.download_dir().to_path_buf());
        let last_blocked = Arc::new(Mutex::new(None));
        let guard_task = tokio::spawn(run_guard_loop(
            cdp.clone(),
            guard_rx,
            opts.policy.clone(),
            opts.principal.clone(),
            Arc::clone(&last_blocked),
        ));

        let backend = Self {
            cdp,
            attached,
            direct_page,
            managed_pid,
            profile_dir,
            download_dir,
            viewport_width: opts.viewport_width,
            viewport_height: opts.viewport_height,
            device_scale_factor: opts.device_scale_factor,
            apply_viewport: !attached || opts.override_attached_viewport,
            action_timeout: opts.action_timeout,
            navigation_timeout: opts.navigation_timeout,
            policy: opts.policy,
            principal: opts.principal,
            page: AsyncMutex::new(ActivePage {
                session_id: None,
                target_id: None,
                geometry: initial_geom,
                refs: BTreeMap::new(),
                target_sessions: BTreeMap::new(),
                attached_sessions: BTreeSet::new(),
                configured_sessions: BTreeSet::new(),
            }),
            last_blocked,
            guard_task: Mutex::new(Some(guard_task)),
            managed: AsyncMutex::new(managed),
            closed: AtomicBool::new(false),
        };

        if let Err(err) = backend.initialize(cancel).await {
            let _ = backend.close().await;
            return Err(err);
        }
        Ok(backend)
    }

    /// Returns the managed browser profile directory path (for tests/diagnostics).
    pub fn profile_dir(&self) -> Option<&std::path::Path> {
        self.profile_dir.as_deref()
    }

    /// Returns the most recent policy-blocked request/event reason, if any.
    pub fn last_blocked_reason(&self) -> Option<String> {
        lock_or_recover(&self.last_blocked)
            .as_ref()
            .map(|b| b.reason.clone())
    }

    async fn initialize(&self, cancel: &CancellationToken) -> Result<(), String> {
        self.apply_download_behavior(self.policy.downloads_allowed(), cancel)
            .await?;

        if self.direct_page {
            self.configure_page_session(None, cancel).await?;
            if !self.apply_viewport {
                if let Ok(geom) = self.query_live_geometry(None, cancel).await {
                    self.page.lock().await.geometry = geom;
                }
            }
            return Ok(());
        }

        if !self.attached {
            // Auto-attach newly spawned popups/targets paused on managed browsers
            // so Fetch.enable arms before any page script or request executes.
            let _ = self
                .cdp
                .call(
                    None,
                    "Target.setAutoAttach",
                    json!({
                        "autoAttach": true,
                        "waitForDebuggerOnStart": true,
                        "flatten": true,
                    }),
                    self.action_timeout,
                    cancel,
                )
                .await;
        }

        let targets = self.fetch_page_targets(cancel).await?;
        let target_id = if let Some(first) = targets.first() {
            first.tab_id.clone()
        } else {
            self.create_blank_target(cancel).await?
        };
        self.attach_and_activate(&target_id, cancel).await?;
        Ok(())
    }

    async fn apply_download_behavior(
        &self,
        allowed: bool,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let params = if allowed {
            match &self.download_dir {
                Some(dir) => json!({
                    "behavior": "allowAndName",
                    "downloadPath": dir.to_string_lossy(),
                    "eventsEnabled": true,
                }),
                None => json!({
                    "behavior": "default",
                    "eventsEnabled": true,
                }),
            }
        } else {
            json!({
                "behavior": "deny",
                "eventsEnabled": true,
            })
        };
        if let Err(err) = self
            .cdp
            .call(
                None,
                "Browser.setDownloadBehavior",
                params,
                self.action_timeout,
                cancel,
            )
            .await
        {
            // Direct page-level endpoints may not expose Browser.*; fail closed
            // on managed browser endpoints when denying downloads.
            if !self.direct_page && !allowed {
                return Err(format!("failed to deny browser downloads: {err}"));
            }
        }
        Ok(())
    }

    async fn configure_page_session(
        &self,
        session_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let key = session_id.unwrap_or("").to_string();
        if self.page.lock().await.configured_sessions.contains(&key) {
            return Ok(());
        }
        // Enable Fetch interception FIRST so no navigation/redirect/subresource
        // can bypass two-phase SSRF & allowlist enforcement.
        self.cdp
            .call(
                session_id,
                "Fetch.enable",
                json!({
                    "patterns": [
                        { "urlPattern": "*", "requestStage": "Request" },
                        { "urlPattern": "*", "resourceType": "Document", "requestStage": "Response" }
                    ],
                    "handleAuthRequests": true,
                }),
                self.action_timeout,
                cancel,
            )
            .await
            .map_err(|e| format!("failed to enable CDP Fetch interception: {e}"))?;

        self.cdp
            .call(
                session_id,
                "Page.enable",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await?;
        let _ = self
            .cdp
            .call(
                session_id,
                "Page.setLifecycleEventsEnabled",
                json!({ "enabled": true }),
                self.action_timeout,
                cancel,
            )
            .await;
        // Suppress native OS file-chooser dialogs so unattended uploads cannot open.
        let _ = self
            .cdp
            .call(
                session_id,
                "Page.setInterceptFileChooserDialog",
                json!({ "enabled": true }),
                self.action_timeout,
                cancel,
            )
            .await;
        // Auto-attach child iframes/workers paused so Fetch.enable arms before execution.
        let _ = self
            .cdp
            .call(
                session_id,
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true,
                }),
                self.action_timeout,
                cancel,
            )
            .await;
        let _ = self
            .cdp
            .call(
                session_id,
                "DOM.enable",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await;
        let _ = self
            .cdp
            .call(
                session_id,
                "Accessibility.enable",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await;

        if self.apply_viewport {
            self.cdp
                .call(
                    session_id,
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": self.viewport_width,
                        "height": self.viewport_height,
                        "deviceScaleFactor": self.device_scale_factor,
                        "mobile": false,
                    }),
                    self.action_timeout,
                    cancel,
                )
                .await?;
        }

        self.page.lock().await.configured_sessions.insert(key);
        Ok(())
    }

    async fn attach_and_activate(
        &self,
        target_id: &str,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let existing = self
            .page
            .lock()
            .await
            .target_sessions
            .get(target_id)
            .cloned();
        let sid = if let Some(sid) = existing {
            sid
        } else {
            let res = self
                .cdp
                .call(
                    None,
                    "Target.attachToTarget",
                    json!({ "targetId": target_id, "flatten": true }),
                    self.action_timeout,
                    cancel,
                )
                .await?;
            let sid = res
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Target.attachToTarget missing sessionId".to_string())?
                .to_string();
            let mut page = self.page.lock().await;
            page.target_sessions
                .insert(target_id.to_string(), sid.clone());
            page.attached_sessions.insert(sid.clone());
            sid
        };

        self.configure_page_session(Some(&sid), cancel).await?;
        let _ = self
            .cdp
            .call(
                None,
                "Target.activateTarget",
                json!({ "targetId": target_id }),
                self.action_timeout,
                cancel,
            )
            .await;
        let _ = self
            .cdp
            .call(
                Some(&sid),
                "Page.bringToFront",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await;

        let geom = if self.apply_viewport {
            DisplayGeometry::from_logical(
                0.0,
                0.0,
                self.viewport_width,
                self.viewport_height,
                self.device_scale_factor,
            )?
        } else {
            self.query_live_geometry(Some(&sid), cancel)
                .await
                .unwrap_or(self.page.lock().await.geometry)
        };

        let mut page = self.page.lock().await;
        page.session_id = Some(sid.clone());
        page.target_id = Some(target_id.to_string());
        page.geometry = geom;
        page.refs.clear();
        Ok(sid)
    }

    async fn create_blank_target(&self, cancel: &CancellationToken) -> Result<String, String> {
        let res = self
            .cdp
            .call(
                None,
                "Target.createTarget",
                json!({ "url": "about:blank" }),
                self.action_timeout,
                cancel,
            )
            .await?;
        res.get("targetId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| "Target.createTarget missing targetId".to_string())
    }

    async fn fetch_page_targets(&self, cancel: &CancellationToken) -> Result<Vec<TabInfo>, String> {
        let active_id = self.page.lock().await.target_id.clone();
        if self.direct_page {
            let info = self.read_target_info(cancel).await?;
            return Ok(vec![TabInfo {
                tab_id: info.target_id.unwrap_or_else(|| "page".into()),
                url: info.url.unwrap_or_else(|| "about:blank".into()),
                title: info.title.unwrap_or_default(),
                active: true,
            }]);
        }
        let res = self
            .cdp
            .call(
                None,
                "Target.getTargets",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await?;
        let infos = res
            .get("targetInfos")
            .and_then(Value::as_array)
            .ok_or_else(|| "Target.getTargets missing targetInfos".to_string())?;
        let mut tabs = Vec::new();
        for item in infos {
            if item.get("type").and_then(Value::as_str) != Some("page") {
                continue;
            }
            let Some(tid) = item.get("targetId").and_then(Value::as_str) else {
                continue;
            };
            let raw_url = item.get("url").and_then(Value::as_str).unwrap_or("");
            let raw_title = item.get("title").and_then(Value::as_str).unwrap_or("");
            tabs.push(TabInfo {
                tab_id: tid.to_string(),
                url: scrub_url_for_display(raw_url),
                title: clean_title(raw_title),
                active: active_id.as_deref() == Some(tid),
            });
        }
        Ok(tabs)
    }

    async fn active_session(&self) -> (Option<String>, Option<String>) {
        let page = self.page.lock().await;
        (page.session_id.clone(), page.target_id.clone())
    }

    async fn query_live_geometry(
        &self,
        session_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<DisplayGeometry, String> {
        let expr = "({w: Math.max(1, Math.round(window.innerWidth || 0)), \
                     h: Math.max(1, Math.round(window.innerHeight || 0)), \
                     dpr: Number(window.devicePixelRatio || 1)})";
        if let Ok(res) = self
            .cdp
            .call(
                session_id,
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true }),
                self.action_timeout,
                cancel,
            )
            .await
        {
            if let Some(val) = res.get("result").and_then(|r| r.get("value")) {
                if let (Some(w), Some(h), Some(dpr)) = (
                    val.get("w").and_then(Value::as_u64),
                    val.get("h").and_then(Value::as_u64),
                    val.get("dpr").and_then(Value::as_f64),
                ) {
                    if let Ok(g) =
                        DisplayGeometry::from_logical(0.0, 0.0, w as u32, h as u32, dpr)
                    {
                        return Ok(g);
                    }
                }
            }
        }
        let metrics = self
            .cdp
            .call(
                session_id,
                "Page.getLayoutMetrics",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await?;
        let vp = metrics
            .get("cssLayoutViewport")
            .or_else(|| metrics.get("layoutViewport"))
            .ok_or_else(|| "Page.getLayoutMetrics missing viewport".to_string())?;
        let w = vp
            .get("clientWidth")
            .and_then(Value::as_u64)
            .ok_or_else(|| "missing clientWidth".to_string())? as u32;
        let h = vp
            .get("clientHeight")
            .and_then(Value::as_u64)
            .ok_or_else(|| "missing clientHeight".to_string())? as u32;
        DisplayGeometry::from_logical(0.0, 0.0, w, h, self.device_scale_factor)
    }

    async fn read_target_info(&self, cancel: &CancellationToken) -> Result<TargetInfo, String> {
        let (sid, tid) = self.active_session().await;
        if let Ok(res) = self
            .cdp
            .call(
                sid.as_deref(),
                "Target.getTargetInfo",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await
        {
            if let Some(info) = res.get("targetInfo") {
                let raw_url = info.get("url").and_then(Value::as_str).unwrap_or("");
                let raw_title = info.get("title").and_then(Value::as_str).unwrap_or("");
                let target_id = info
                    .get("targetId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(tid);
                return Ok(TargetInfo {
                    url: Some(scrub_url_for_display(raw_url)),
                    title: (!raw_title.is_empty()).then(|| clean_title(raw_title)),
                    target_id,
                    app_id: None,
                    untrusted: is_untrusted_url(raw_url, self.attached),
                });
            }
        }
        let tree = self
            .cdp
            .call(
                sid.as_deref(),
                "Page.getFrameTree",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await?;
        let raw_url = tree
            .get("frameTree")
            .and_then(|ft| ft.get("frame"))
            .and_then(|f| f.get("url"))
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(TargetInfo {
            url: Some(scrub_url_for_display(raw_url)),
            title: None,
            target_id: tid,
            app_id: None,
            untrusted: is_untrusted_url(raw_url, self.attached),
        })
    }

    async fn wait_for_load(
        &self,
        session_id: Option<&str>,
        frame_id: Option<&str>,
        mut events: broadcast::Receiver<CdpEvent>,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let deadline = Instant::now() + self.navigation_timeout;
        loop {
            if let Some(blocked) = self.take_blocked_document() {
                return Err(blocked);
            }
            if cancel.is_cancelled() {
                return Err("navigation cancelled".into());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "navigation timed out after {} ms",
                    self.navigation_timeout.as_millis()
                ));
            }
            let slice = (deadline - now).min(Duration::from_millis(200));
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("navigation cancelled".into()),
                recv = tokio::time::timeout(slice, events.recv()) => {
                    match recv {
                        Ok(Ok(ev)) => {
                            if ev.session_id.as_deref() != session_id {
                                continue;
                            }
                            if ev.method == "Page.loadEventFired" {
                                break;
                            }
                            if ev.method == "Page.lifecycleEvent"
                                && ev.params.get("name").and_then(Value::as_str) == Some("load")
                                && frame_id.is_none_or(|fid| {
                                    ev.params.get("frameId").and_then(Value::as_str) == Some(fid)
                                })
                            {
                                break;
                            }
                            if ev.method == "Page.frameStoppedLoading"
                                && frame_id.is_some_and(|fid| {
                                    ev.params.get("frameId").and_then(Value::as_str) == Some(fid)
                                })
                            {
                                break;
                            }
                        }
                        Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                        Ok(Err(broadcast::error::RecvError::Closed)) => {
                            return Err("CDP connection closed during navigation".into());
                        }
                        Err(_) => continue,
                    }
                }
            }
        }
        if let Some(blocked) = self.take_blocked_document() {
            return Err(blocked);
        }
        Ok(())
    }

    fn clear_last_blocked(&self) {
        *lock_or_recover(&self.last_blocked) = None;
    }

    fn take_blocked_document(&self) -> Option<String> {
        let mut g = lock_or_recover(&self.last_blocked);
        if g.as_ref().is_some_and(|b| b.is_document) {
            return g.take().map(|b| b.reason);
        }
        None
    }

    async fn collect_dom_sensitivity(
        &self,
        session_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> BTreeMap<i64, TargetSensitivity> {
        let mut out = BTreeMap::new();
        let Ok(doc) = self
            .cdp
            .call(
                session_id,
                "DOM.getDocument",
                json!({ "depth": -1, "pierce": true }),
                self.action_timeout,
                cancel,
            )
            .await
        else {
            return out;
        };
        let Some(root) = doc.get("root") else {
            return out;
        };
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if let Some(bid) = node.get("backendNodeId").and_then(Value::as_i64) {
                let s = sensitivity_from_cdp_dom_node(node);
                if s != TargetSensitivity::Normal {
                    out.insert(bid, s);
                }
            }
            for field in ["children", "shadowRoots"] {
                if let Some(arr) = node.get(field).and_then(Value::as_array) {
                    for child in arr {
                        stack.push(child);
                    }
                }
            }
            if let Some(cd) = node.get("contentDocument") {
                stack.push(cd);
            }
        }
        out
    }

    async fn describe_node_sensitivity(
        &self,
        session_id: Option<&str>,
        backend_node_id: i64,
        cancel: &CancellationToken,
    ) -> TargetSensitivity {
        let Ok(res) = self
            .cdp
            .call(
                session_id,
                "DOM.describeNode",
                json!({ "backendNodeId": backend_node_id, "depth": 0 }),
                self.action_timeout,
                cancel,
            )
            .await
        else {
            return TargetSensitivity::Normal;
        };
        res.get("node")
            .map_or(TargetSensitivity::Normal, sensitivity_from_cdp_dom_node)
    }

    async fn build_nav_outcome(
        &self,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        let target = self.read_target_info(cancel).await?;
        let tabs = self.fetch_page_targets(cancel).await?;
        Ok(NavigationOutcome { target, tabs })
    }
}

#[async_trait]
impl DisplayBackend for BrowserBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Browser
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            accessibility: true,
            navigation: true,
            tabs: !self.direct_page,
            windows: false,
            attached: self.attached,
            managed_process: self.managed_pid.is_some(),
        }
    }

    fn managed_pid(&self) -> Option<u32> {
        self.managed_pid
    }

    async fn geometry(&self) -> Result<DisplayGeometry, String> {
        Ok(self.page.lock().await.geometry)
    }

    async fn target_info(&self) -> Result<TargetInfo, String> {
        let cancel = CancellationToken::new();
        self.read_target_info(&cancel).await
    }

    async fn capture(&self, cancel: &CancellationToken) -> Result<RawCapture, String> {
        let (sid, _) = self.active_session().await;
        if !self.apply_viewport {
            if let Ok(geom) = self.query_live_geometry(sid.as_deref(), cancel).await {
                self.page.lock().await.geometry = geom;
            }
        }
        let res = self
            .cdp
            .call(
                sid.as_deref(),
                "Page.captureScreenshot",
                json!({ "format": "png", "fromSurface": true }),
                self.action_timeout,
                cancel,
            )
            .await?;
        let b64 = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| "Page.captureScreenshot missing 'data'".to_string())?;
        let image = decode_png_base64(b64)?;
        let geometry = {
            let mut page = self.page.lock().await;
            let updated = page.geometry.with_physical(image.width(), image.height())?;
            page.geometry = updated;
            updated
        };
        let target = self.read_target_info(cancel).await?;
        Ok(RawCapture {
            image,
            geometry,
            target,
        })
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        held_buttons: &[MouseButton],
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (sid, _) = self.active_session().await;
        let button = held_buttons.first().map_or("none", |b| b.as_str());
        self.cdp
            .call(
                sid.as_deref(),
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseMoved",
                    "x": point.x,
                    "y": point.y,
                    "button": button,
                    "buttons": cdp_buttons_mask(held_buttons),
                    "modifiers": cdp_modifier_mask(modifiers),
                }),
                self.action_timeout,
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (sid, _) = self.active_session().await;
        self.cdp
            .call(
                sid.as_deref(),
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mousePressed",
                    "x": point.x,
                    "y": point.y,
                    "button": button.as_str(),
                    "buttons": cdp_buttons_mask(&[button]),
                    "clickCount": click_count.max(1),
                    "modifiers": cdp_modifier_mask(modifiers),
                }),
                self.action_timeout,
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (sid, _) = self.active_session().await;
        self.cdp
            .call(
                sid.as_deref(),
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": point.x,
                    "y": point.y,
                    "button": button.as_str(),
                    "buttons": 0,
                    "clickCount": click_count.max(1),
                    "modifiers": cdp_modifier_mask(modifiers),
                }),
                self.action_timeout,
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (sid, _) = self.active_session().await;
        self.cdp
            .call(
                sid.as_deref(),
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseWheel",
                    "x": point.x,
                    "y": point.y,
                    "deltaX": delta_x,
                    "deltaY": delta_y,
                    "modifiers": cdp_modifier_mask(modifiers),
                }),
                self.action_timeout,
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let spec = cdp_key_spec(key)?;
        let (sid, _) = self.active_session().await;
        let mut mask = cdp_modifier_mask(modifiers);
        if let Some(self_mod) = KeyModifier::parse(&spec.key) {
            mask |= cdp_modifier_mask(&[self_mod]);
        }
        let has_chord_mod = modifiers.iter().any(|m| {
            matches!(
                m,
                KeyModifier::Control | KeyModifier::Alt | KeyModifier::Meta
            )
        });
        let send_text = !has_chord_mod && spec.text.is_some();
        let mut params = json!({
            "type": if send_text { "keyDown" } else { "rawKeyDown" },
            "key": spec.key,
            "code": spec.code,
            "windowsVirtualKeyCode": spec.windows_virtual_key_code,
            "nativeVirtualKeyCode": spec.windows_virtual_key_code,
            "modifiers": mask,
        });
        if send_text {
            if let Some(t) = spec.text {
                params["text"] = Value::String(t.clone());
                params["unmodifiedText"] = Value::String(t);
            }
        } else if spec.code == "KeyA"
            && (modifiers.contains(&KeyModifier::Control) || modifiers.contains(&KeyModifier::Meta))
            && !modifiers.contains(&KeyModifier::Shift)
            && !modifiers.contains(&KeyModifier::Alt)
        {
            params["commands"] = json!(["selectAll"]);
        }
        self.cdp
            .call(
                sid.as_deref(),
                "Input.dispatchKeyEvent",
                params,
                self.action_timeout,
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let spec = cdp_key_spec(key)?;
        let (sid, _) = self.active_session().await;
        self.cdp
            .call(
                sid.as_deref(),
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp",
                    "key": spec.key,
                    "code": spec.code,
                    "windowsVirtualKeyCode": spec.windows_virtual_key_code,
                    "nativeVirtualKeyCode": spec.windows_virtual_key_code,
                    "modifiers": cdp_modifier_mask(modifiers),
                }),
                self.action_timeout,
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        let (sid, _) = self.active_session().await;
        self.cdp
            .call(
                sid.as_deref(),
                "Input.insertText",
                json!({ "text": text }),
                self.action_timeout,
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn wait_settle(&self, budget: Duration, cancel: &CancellationToken) -> Result<(), String> {
        if budget.is_zero() {
            return Ok(());
        }
        let start = Instant::now();
        let (sid, _) = self.active_session().await;
        let raf_expr = "new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))";
        let _ = self
            .cdp
            .call(
                sid.as_deref(),
                "Runtime.evaluate",
                json!({
                    "expression": raf_expr,
                    "awaitPromise": true,
                    "returnByValue": true,
                }),
                budget,
                cancel,
            )
            .await;
        let remaining = budget.saturating_sub(start.elapsed());
        let min_pause = remaining.min(Duration::from_millis(40));
        if !min_pause.is_zero() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("settle cancelled".into()),
                _ = tokio::time::sleep(min_pause) => {}
            }
        }
        Ok(())
    }

    async fn set_downloads_allowed(&self, allowed: bool) -> Result<(), String> {
        let cancel = CancellationToken::new();
        self.apply_download_behavior(allowed, &cancel).await
    }

    fn accessibility(&self) -> Option<&dyn AccessibilityBackend> {
        Some(self)
    }

    fn navigation(&self) -> Option<&dyn NavigationBackend> {
        Some(self)
    }

    async fn close(&self) -> Result<(), String> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let cleanup_cancel = CancellationToken::new();
        let short = Duration::from_millis(400);
        if self.attached && !self.cdp.is_closed() {
            // Detach cleanly without calling Browser.close or killing the user's browser.
            let sessions: Vec<String> = {
                let mut page = self.page.lock().await;
                page.refs.clear();
                page.attached_sessions.iter().cloned().collect()
            };
            if self.direct_page {
                let _ = self
                    .cdp
                    .call(None, "Fetch.disable", json!({}), short, &cleanup_cancel)
                    .await;
                let _ = self
                    .cdp
                    .call(
                        None,
                        "Page.setInterceptFileChooserDialog",
                        json!({ "enabled": false }),
                        short,
                        &cleanup_cancel,
                    )
                    .await;
            }
            for sid in sessions {
                let _ = self
                    .cdp
                    .call(
                        Some(&sid),
                        "Fetch.disable",
                        json!({}),
                        short,
                        &cleanup_cancel,
                    )
                    .await;
                let _ = self
                    .cdp
                    .call(
                        Some(&sid),
                        "Page.setInterceptFileChooserDialog",
                        json!({ "enabled": false }),
                        short,
                        &cleanup_cancel,
                    )
                    .await;
                let _ = self
                    .cdp
                    .call(
                        None,
                        "Target.detachFromTarget",
                        json!({ "sessionId": sid }),
                        short,
                        &cleanup_cancel,
                    )
                    .await;
            }
            if !self.direct_page {
                let _ = self
                    .cdp
                    .call(
                        None,
                        "Browser.setDownloadBehavior",
                        json!({ "behavior": "default", "eventsEnabled": false }),
                        short,
                        &cleanup_cancel,
                    )
                    .await;
            }
        } else if !self.cdp.is_closed() {
            // Gracefully close managed Chromium so persistent profiles flush
            // localStorage/cookies to disk before PGID SIGTERM/SIGKILL cleanup.
            let _ = self
                .cdp
                .call(
                    None,
                    "Browser.close",
                    json!({}),
                    Duration::from_millis(1_500),
                    &cleanup_cancel,
                )
                .await;
            if let Some(proc) = self.managed.lock().await.as_mut() {
                let grace = if proc.is_ephemeral() {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(3)
                };
                let _ = proc.wait_for_exit(grace).await;
            }
        }

        self.cdp.close().await;
        let guard = lock_or_recover(&self.guard_task).take();
        if let Some(task) = guard {
            let _ = tokio::time::timeout(Duration::from_millis(500), task).await;
        }
        let managed = self.managed.lock().await.take();
        if let Some(mut proc) = managed {
            proc.shutdown().await;
        }
        Ok(())
    }
}

#[async_trait]
impl AccessibilityBackend for BrowserBackend {
    async fn snapshot(
        &self,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let (sid, _) = self.active_session().await;
        let dom_sens = self
            .collect_dom_sensitivity(sid.as_deref(), cancel)
            .await;
        let res = self
            .cdp
            .call(
                sid.as_deref(),
                "Accessibility.getFullAXTree",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await?;
        let nodes = res
            .get("nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| "Accessibility.getFullAXTree missing 'nodes'".to_string())?;
        let parsed = build_ax_snapshot(nodes, &dom_sens, opts);
        let ref_count = parsed.refs.len();
        let geometry = {
            let mut page = self.page.lock().await;
            page.refs = parsed.refs;
            page.geometry
        };
        let target = self.read_target_info(cancel).await?;
        Ok(A11ySnapshot {
            target,
            geometry,
            tree_text: parsed.tree_text,
            node_count: parsed.node_count,
            ref_count,
            truncated: parsed.truncated,
        })
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        let key = ref_id.trim();
        let (sid, entry, geom) = {
            let page = self.page.lock().await;
            let entry = page.refs.get(key).cloned().ok_or_else(|| {
                format!(
                    "unknown or stale accessibility ref '{key}'; run computer_snapshot to refresh refs"
                )
            })?;
            (page.session_id.clone(), entry, page.geometry)
        };

        let _ = self
            .cdp
            .call(
                sid.as_deref(),
                "DOM.scrollIntoViewIfNeeded",
                json!({ "backendNodeId": entry.backend_node_id }),
                self.action_timeout,
                cancel,
            )
            .await;

        let box_res = self
            .cdp
            .call(
                sid.as_deref(),
                "DOM.getBoxModel",
                json!({ "backendNodeId": entry.backend_node_id }),
                self.action_timeout,
                cancel,
            )
            .await
            .map_err(|e| {
                format!("cannot resolve bounds for ref '{key}' (re-run computer_snapshot): {e}")
            })?;
        let quad = box_res
            .get("model")
            .and_then(|m| m.get("border").or_else(|| m.get("content")))
            .and_then(Value::as_array)
            .ok_or_else(|| format!("DOM.getBoxModel missing quad for ref '{key}'"))?;
        let (min_x, min_y, max_x, max_y) = parse_quad_bounds(quad, key)?;
        let center = LogicalPoint {
            x: (min_x + max_x) * 0.5,
            y: (min_y + max_y) * 0.5,
        };
        let bounds_norm = match (
            geom.logical_to_norm(LogicalPoint { x: min_x, y: min_y }),
            geom.logical_to_norm(LogicalPoint { x: max_x, y: max_y }),
        ) {
            (Ok(a), Ok(b)) => NormRect::new(a.x, a.y, b.x, b.y).ok(),
            _ => None,
        };

        let mut sensitivity = entry.sensitivity;
        let live_dom = self
            .describe_node_sensitivity(sid.as_deref(), entry.backend_node_id, cancel)
            .await;
        if sensitivity == TargetSensitivity::Normal {
            sensitivity = live_dom;
        }
        if sensitivity == TargetSensitivity::Normal {
            if let Ok(pt_sens) = self.inspect_sensitivity(Some(center), cancel).await {
                sensitivity = pt_sens;
            }
        }

        Ok(ResolvedRef {
            ref_id: entry.ref_id,
            role: entry.role,
            center,
            bounds_norm,
            sensitivity,
        })
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let (sid, _) = self.active_session().await;
        let expr = match point {
            Some(pt) if pt.x.is_finite() && pt.y.is_finite() => {
                sensitivity_probe_js(Some((pt.x, pt.y)))
            }
            Some(_) => return Err("non-finite point for sensitivity probe".into()),
            None => sensitivity_probe_js(None),
        };
        if let Ok(res) = self
            .cdp
            .call(
                sid.as_deref(),
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true }),
                self.action_timeout,
                cancel,
            )
            .await
        {
            if let Some(val) = res.get("result").and_then(|r| r.get("value")) {
                if val.is_object() {
                    let s = classify_dom_sensitivity(
                        val.get("tag").and_then(Value::as_str).unwrap_or(""),
                        val.get("type").and_then(Value::as_str).unwrap_or(""),
                        val.get("autocomplete")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                        val.get("role").and_then(Value::as_str).unwrap_or(""),
                        val.get("download").and_then(Value::as_bool).unwrap_or(false),
                    );
                    if s != TargetSensitivity::Normal {
                        return Ok(s);
                    }
                }
            }
        }

        if let Some(pt) = point {
            if let Ok(loc) = self
                .cdp
                .call(
                    sid.as_deref(),
                    "DOM.getNodeForLocation",
                    json!({
                        "x": pt.x.round() as i64,
                        "y": pt.y.round() as i64,
                        "includeUserAgentShadowDOM": false,
                    }),
                    self.action_timeout,
                    cancel,
                )
                .await
            {
                if let Some(bid) = loc.get("backendNodeId").and_then(Value::as_i64) {
                    return Ok(self
                        .describe_node_sensitivity(sid.as_deref(), bid, cancel)
                        .await);
                }
            }
        }
        Ok(TargetSensitivity::Normal)
    }
}

#[async_trait]
impl NavigationBackend for BrowserBackend {
    async fn navigate_url(
        &self,
        url: &str,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        self.policy
            .check_url(
                url,
                UrlCheckContext {
                    principal: self.principal.as_deref(),
                    tool_name: TOOL_COMPUTER_NAVIGATE,
                    allow_about_blank: false,
                    consume_one_shot: false,
                },
            )
            .await?;

        let (sid, _) = self.active_session().await;
        self.clear_last_blocked();
        self.page.lock().await.refs.clear();
        let events = self.cdp.subscribe();
        let res = self
            .cdp
            .call(
                sid.as_deref(),
                "Page.navigate",
                json!({ "url": url.trim() }),
                self.navigation_timeout,
                cancel,
            )
            .await?;

        if let Some(err_text) = res
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(blocked) = self.last_blocked_reason() {
                return Err(blocked);
            }
            return Err(format!(
                "navigation to '{}' failed: {err_text}",
                scrub_url_for_display(url)
            ));
        }

        let frame_id = res.get("frameId").and_then(Value::as_str);
        if res
            .get("loaderId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            self.wait_for_load(sid.as_deref(), frame_id, events, cancel)
                .await?;
        } else if let Some(blocked) = self.take_blocked_document() {
            return Err(blocked);
        }

        let outcome = self.build_nav_outcome(cancel).await?;
        if let Some(final_url) = outcome.target.url.as_deref() {
            if final_url.starts_with("chrome-error://") {
                if let Some(blocked) = self.last_blocked_reason() {
                    return Err(blocked);
                }
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} navigation ended on browser error page"
                ));
            }
        }
        Ok(outcome)
    }

    async fn go_back(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        self.step_history(-1, cancel).await
    }

    async fn go_forward(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        self.step_history(1, cancel).await
    }

    async fn reload(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        let (sid, _) = self.active_session().await;
        self.clear_last_blocked();
        self.page.lock().await.refs.clear();
        let events = self.cdp.subscribe();
        self.cdp
            .call(
                sid.as_deref(),
                "Page.reload",
                json!({ "ignoreCache": false }),
                self.navigation_timeout,
                cancel,
            )
            .await?;
        self.wait_for_load(sid.as_deref(), None, events, cancel)
            .await?;
        self.build_nav_outcome(cancel).await
    }

    async fn list_tabs(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        self.build_nav_outcome(cancel).await
    }

    async fn new_tab(
        &self,
        url: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        if self.direct_page {
            return Err("tab management is unavailable on a direct page-level CDP endpoint".into());
        }
        if let Some(u) = url {
            self.policy
                .check_url(
                    u,
                    UrlCheckContext {
                        principal: self.principal.as_deref(),
                        tool_name: TOOL_COMPUTER_NAVIGATE,
                        allow_about_blank: true,
                        consume_one_shot: false,
                    },
                )
                .await?;
        }
        // Always open about:blank first so Fetch.enable is armed before loading `url`.
        let tid = self.create_blank_target(cancel).await?;
        self.attach_and_activate(&tid, cancel).await?;
        if let Some(u) = url.filter(|s| !s.trim().eq_ignore_ascii_case("about:blank")) {
            return self.navigate_url(u, cancel).await;
        }
        self.build_nav_outcome(cancel).await
    }

    async fn switch_tab(
        &self,
        tab_id: &str,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        if self.direct_page {
            return Err("tab management is unavailable on a direct page-level CDP endpoint".into());
        }
        let tid = tab_id.trim();
        if tid.is_empty() {
            return Err("tab_id must not be empty".into());
        }
        let tabs = self.fetch_page_targets(cancel).await?;
        if !tabs.iter().any(|t| t.tab_id == tid) {
            return Err(format!("unknown tab_id '{tid}'"));
        }
        self.attach_and_activate(tid, cancel).await?;
        self.build_nav_outcome(cancel).await
    }

    async fn close_tab(
        &self,
        tab_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        if self.direct_page {
            return Err("tab management is unavailable on a direct page-level CDP endpoint".into());
        }
        let tabs = self.fetch_page_targets(cancel).await?;
        let active_id = self.page.lock().await.target_id.clone();
        let victim = tab_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| active_id.clone())
            .ok_or_else(|| "no active tab to close".to_string())?;
        if !tabs.iter().any(|t| t.tab_id == victim) {
            return Err(format!("unknown tab_id '{victim}'"));
        }

        let remaining: Vec<String> = tabs
            .iter()
            .filter(|t| t.tab_id != victim)
            .map(|t| t.tab_id.clone())
            .collect();
        let fallback = if let Some(next) = remaining.first() {
            next.clone()
        } else if self.attached {
            return Err(
                "refusing to close the last tab of an attached external browser (use computer_session action=\"close\" to detach)"
                    .into(),
            );
        } else {
            self.create_blank_target(cancel).await?
        };

        if active_id.as_deref() == Some(victim.as_str()) {
            self.attach_and_activate(&fallback, cancel).await?;
        }
        let close_res = self
            .cdp
            .call(
                None,
                "Target.closeTarget",
                json!({ "targetId": victim }),
                self.action_timeout,
                cancel,
            )
            .await?;
        if close_res.get("success").and_then(Value::as_bool) == Some(false) {
            return Err(format!("CDP Target.closeTarget refused to close tab '{victim}'"));
        }
        {
            let mut page = self.page.lock().await;
            if let Some(old_sid) = page.target_sessions.remove(&victim) {
                page.attached_sessions.remove(&old_sid);
                page.configured_sessions.remove(&old_sid);
            }
        }
        // CDP Target.closeTarget acknowledges asynchronously before Chromium
        // removes the target from Target.getTargets; wait briefly for teardown.
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(2).min(self.action_timeout);
        loop {
            let outcome = self.build_nav_outcome(cancel).await?;
            if !outcome.tabs.iter().any(|t| t.tab_id == victim)
                || tokio::time::Instant::now() >= deadline
            {
                return Ok(outcome);
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("close_tab cancelled".into()),
                _ = tokio::time::sleep(Duration::from_millis(25)) => {}
            }
        }
    }
}

impl BrowserBackend {
    async fn step_history(
        &self,
        delta: isize,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        let (sid, _) = self.active_session().await;
        let hist = self
            .cdp
            .call(
                sid.as_deref(),
                "Page.getNavigationHistory",
                json!({}),
                self.action_timeout,
                cancel,
            )
            .await?;
        let cur = hist
            .get("currentIndex")
            .and_then(Value::as_i64)
            .ok_or_else(|| "Page.getNavigationHistory missing currentIndex".to_string())?
            as isize;
        let entries = hist
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| "Page.getNavigationHistory missing entries".to_string())?;
        let target_idx = cur + delta;
        if target_idx < 0 || target_idx as usize >= entries.len() {
            return Err(if delta < 0 {
                "cannot go back: already at start of history".into()
            } else {
                "cannot go forward: already at end of history".into()
            });
        }
        let entry = &entries[target_idx as usize];
        let entry_id = entry
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| "history entry missing id".to_string())?;
        let entry_url = entry.get("url").and_then(Value::as_str).unwrap_or("");
        self.policy
            .check_url(
                entry_url,
                UrlCheckContext {
                    principal: self.principal.as_deref(),
                    tool_name: TOOL_COMPUTER_NAVIGATE,
                    allow_about_blank: true,
                    consume_one_shot: false,
                },
            )
            .await?;

        self.clear_last_blocked();
        self.page.lock().await.refs.clear();
        let events = self.cdp.subscribe();
        self.cdp
            .call(
                sid.as_deref(),
                "Page.navigateToHistoryEntry",
                json!({ "entryId": entry_id }),
                self.navigation_timeout,
                cancel,
            )
            .await?;
        if let Ok(Err(err)) = tokio::time::timeout(
            Duration::from_secs(2).min(self.navigation_timeout),
            self.wait_for_load(sid.as_deref(), None, events, cancel),
        )
        .await
        {
            return Err(err);
        }
        if let Some(blocked) = self.take_blocked_document() {
            return Err(blocked);
        }
        self.build_nav_outcome(cancel).await
    }
}

async fn run_guard_loop(
    cdp: CdpClient,
    mut rx: mpsc::Receiver<CdpEvent>,
    policy: PolicyHandle,
    principal: Option<String>,
    last_blocked: Arc<Mutex<Option<BlockedEvent>>>,
) {
    let stop = cdp.stop_token();
    let sem = Arc::new(Semaphore::new(GUARD_CONCURRENCY));
    loop {
        let ev = tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            item = rx.recv() => match item {
                Some(ev) => ev,
                None => break,
            },
        };
        let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
            break;
        };
        let cdp_c = cdp.clone();
        let pol_c = policy.clone();
        let prin_c = principal.clone();
        let blk_c = Arc::clone(&last_blocked);
        tokio::spawn(async move {
            let _permit = permit;
            handle_guard_event(&cdp_c, ev, &pol_c, prin_c.as_deref(), &blk_c).await;
        });
    }
}

async fn handle_guard_event(
    cdp: &CdpClient,
    ev: CdpEvent,
    policy: &PolicyHandle,
    principal: Option<&str>,
    last_blocked: &Mutex<Option<BlockedEvent>>,
) {
    let cancel = cdp.stop_token();
    let sid = ev.session_id.as_deref();
    match ev.method.as_str() {
        "Fetch.requestPaused" => {
            let Some(req_id) = ev.params.get("requestId").and_then(Value::as_str) else {
                return;
            };
            let req_url = ev
                .params
                .get("request")
                .and_then(|r| r.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_doc = ev
                .params
                .get("resourceType")
                .and_then(Value::as_str)
                .is_some_and(|t| t == "Document");
            let status = ev.params.get("responseStatusCode").and_then(Value::as_u64);
            let resp_err = ev
                .params
                .get("responseErrorReason")
                .and_then(Value::as_str);
            if let Some(err_reason) = resp_err {
                let _ = cdp
                    .call(
                        sid,
                        "Fetch.failRequest",
                        json!({
                            "requestId": req_id,
                            "errorReason": err_reason,
                        }),
                        GUARD_CMD_TIMEOUT,
                        &cancel,
                    )
                    .await;
                return;
            }
            let is_response_stage = status.is_some();

            let check_ctx = UrlCheckContext {
                principal,
                tool_name: TOOL_COMPUTER_NAVIGATE,
                allow_about_blank: true,
                consume_one_shot: false,
            };

            let verdict = if is_response_stage {
                check_paused_response(&ev.params, req_url, status, policy, check_ctx).await
            } else {
                policy.check_url(req_url, check_ctx).await.map(|_| ())
            };

            match verdict {
                Ok(()) => {
                    let method = if is_response_stage {
                        "Fetch.continueResponse"
                    } else {
                        "Fetch.continueRequest"
                    };
                    let _ = cdp
                        .call(
                            sid,
                            method,
                            json!({ "requestId": req_id }),
                            GUARD_CMD_TIMEOUT,
                            &cancel,
                        )
                        .await;
                }
                Err(reason) => {
                    record_blocked(last_blocked, reason, is_doc);
                    let _ = cdp
                        .call(
                            sid,
                            "Fetch.failRequest",
                            json!({
                                "requestId": req_id,
                                "errorReason": "BlockedByClient",
                            }),
                            GUARD_CMD_TIMEOUT,
                            &cancel,
                        )
                        .await;
                }
            }
        }
        "Fetch.authRequired" => {
            if let Some(req_id) = ev.params.get("requestId").and_then(Value::as_str) {
                let _ = cdp
                    .call(
                        sid,
                        "Fetch.continueWithAuth",
                        json!({
                            "requestId": req_id,
                            "authChallengeResponse": { "response": "CancelAuth" },
                        }),
                        GUARD_CMD_TIMEOUT,
                        &cancel,
                    )
                    .await;
            }
        }
        "Target.attachedToTarget" => {
            let Some(child_sid) = ev.params.get("sessionId").and_then(Value::as_str) else {
                return;
            };
            let waiting = ev
                .params
                .get("waitingForDebugger")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !waiting {
                return;
            }
            let ttype = ev
                .params
                .get("targetInfo")
                .and_then(|t| t.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if matches!(
                ttype,
                "page" | "iframe" | "worker" | "service_worker" | "shared_worker"
            ) {
                let _ = cdp
                    .call(
                        Some(child_sid),
                        "Fetch.enable",
                        json!({
                            "patterns": [
                                { "urlPattern": "*", "requestStage": "Request" },
                                { "urlPattern": "*", "resourceType": "Document", "requestStage": "Response" }
                            ],
                            "handleAuthRequests": true,
                        }),
                        GUARD_CMD_TIMEOUT,
                        &cancel,
                    )
                    .await;
            }
            let _ = cdp
                .call(
                    Some(child_sid),
                    "Runtime.runIfWaitingForDebugger",
                    json!({}),
                    GUARD_CMD_TIMEOUT,
                    &cancel,
                )
                .await;
        }
        "Page.fileChooserOpened" => {
            if !policy.file_uploads_allowed() {
                record_blocked(
                    last_blocked,
                    format!(
                        "{POLICY_BLOCKED_PREFIX} file-chooser upload dialog blocked by default"
                    ),
                    false,
                );
                if let Some(bid) = ev.params.get("backendNodeId").and_then(Value::as_i64) {
                    let _ = cdp
                        .call(
                            sid,
                            "DOM.setFileInputFiles",
                            json!({ "files": [], "backendNodeId": bid }),
                            GUARD_CMD_TIMEOUT,
                            &cancel,
                        )
                        .await;
                }
            }
        }
        "Browser.downloadWillBegin" => {
            let url = ev.params.get("url").and_then(Value::as_str).unwrap_or("");
            let deny_reason = if !policy.downloads_allowed() {
                Some(format!(
                    "{POLICY_BLOCKED_PREFIX} unattended download blocked ({})",
                    scrub_url_for_display(url)
                ))
            } else {
                policy
                    .check_url(
                        url,
                        UrlCheckContext {
                            principal,
                            tool_name: TOOL_COMPUTER_NAVIGATE,
                            allow_about_blank: false,
                            consume_one_shot: false,
                        },
                    )
                    .await
                    .err()
            };
            if let Some(reason) = deny_reason {
                record_blocked(last_blocked, reason, false);
                if let Some(guid) = ev.params.get("guid").and_then(Value::as_str) {
                    let _ = cdp
                        .call(
                            None,
                            "Browser.cancelDownload",
                            json!({ "guid": guid }),
                            GUARD_CMD_TIMEOUT,
                            &cancel,
                        )
                        .await;
                }
            }
        }
        "Page.javascriptDialogOpening" => {
            let accept = ev.params.get("type").and_then(Value::as_str) == Some("beforeunload");
            let _ = cdp
                .call(
                    sid,
                    "Page.handleJavaScriptDialog",
                    json!({ "accept": accept }),
                    GUARD_CMD_TIMEOUT,
                    &cancel,
                )
                .await;
        }
        _ => {}
    }
}

async fn check_paused_response(
    params: &Value,
    req_url: &str,
    status: Option<u64>,
    policy: &PolicyHandle,
    ctx: UrlCheckContext<'_>,
) -> Result<(), String> {
    let headers = params.get("responseHeaders").and_then(Value::as_array);
    if let Some(code) = status {
        if (300..=399).contains(&code) {
            if let Some(loc) = find_header(headers, "location") {
                let resolved = match Url::parse(req_url).and_then(|base| base.join(loc)) {
                    Ok(u) => u.to_string(),
                    Err(_) => loc.to_string(),
                };
                policy.check_url(&resolved, ctx).await.map_err(|e| {
                    format!("{e} (redirected from {})", scrub_url_for_display(req_url))
                })?;
            }
        }
    }
    if !policy.downloads_allowed() {
        if let Some(cd) = find_header(headers, "content-disposition") {
            if cd.trim().to_ascii_lowercase().starts_with("attachment") {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} unattended attachment download blocked ({})",
                    scrub_url_for_display(req_url)
                ));
            }
        }
    }
    Ok(())
}

fn find_header<'a>(headers: Option<&'a Vec<Value>>, name_lower: &str) -> Option<&'a str> {
    for h in headers? {
        if h.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case(name_lower))
        {
            return h.get("value").and_then(Value::as_str);
        }
    }
    None
}

fn record_blocked(slot: &Mutex<Option<BlockedEvent>>, reason: String, is_document: bool) {
    let mut g = lock_or_recover(slot);
    // Preserve a blocked document navigation reason over a subsequent subresource block.
    if !is_document && g.as_ref().is_some_and(|b| b.is_document) {
        return;
    }
    *g = Some(BlockedEvent {
        reason,
        is_document,
    });
}

fn sensitivity_from_cdp_dom_node(node: &Value) -> TargetSensitivity {
    let tag = node
        .get("localName")
        .or_else(|| node.get("nodeName"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut input_type = "";
    let mut autocomplete = "";
    let mut role = "";
    let mut has_download = false;
    if let Some(attrs) = node.get("attributes").and_then(Value::as_array) {
        let mut iter = attrs.iter();
        while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
            let Some(ks) = k.as_str() else { continue };
            let vs = v.as_str().unwrap_or("");
            if ks.eq_ignore_ascii_case("type") {
                input_type = vs;
            } else if ks.eq_ignore_ascii_case("autocomplete") {
                autocomplete = vs;
            } else if ks.eq_ignore_ascii_case("role") {
                role = vs;
            } else if ks.eq_ignore_ascii_case("download") {
                has_download = true;
            }
        }
    }
    classify_dom_sensitivity(tag, input_type, autocomplete, role, has_download)
}

fn sensitivity_probe_js(point: Option<(f64, f64)>) -> String {
    let seed = match point {
        Some((x, y)) => format!(
            "let el = document.elementFromPoint({x}, {y}); \
             while (el && el.shadowRoot) {{ \
               const inner = el.shadowRoot.elementFromPoint({x}, {y}); \
               if (!inner || inner === el) break; \
               el = inner; \
             }}"
        ),
        None => "let el = document.activeElement; \
                 while (el && el.shadowRoot && el.shadowRoot.activeElement) { \
                   el = el.shadowRoot.activeElement; \
                 }"
        .to_string(),
    };
    format!(
        "(() => {{ \
           {seed} \
           if (!el || !el.tagName) return null; \
           const cand = el.closest ? (el.closest('input,textarea,a[download],area[download],label,[role=\"password\"]') || el) : el; \
           const target = (cand.tagName === 'LABEL' && cand.control) ? cand.control : cand; \
           return {{ \
             tag: String(target.tagName || ''), \
             type: String(target.getAttribute ? (target.getAttribute('type') || target.type || '') : ''), \
             autocomplete: String(target.getAttribute ? (target.getAttribute('autocomplete') || '') : ''), \
             role: String(target.getAttribute ? (target.getAttribute('role') || '') : ''), \
             download: Boolean(target.hasAttribute && target.hasAttribute('download')) \
           }}; \
         }})()"
    )
}

fn parse_quad_bounds(quad: &[Value], ref_id: &str) -> Result<(f64, f64, f64, f64), String> {
    if quad.len() < 8 {
        return Err(format!("invalid box model quad for ref '{ref_id}'"));
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for pair in quad.as_chunks::<2>().0.iter().take(4) {
        let x = pair[0]
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("non-finite quad X for ref '{ref_id}'"))?;
        let y = pair[1]
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("non-finite quad Y for ref '{ref_id}'"))?;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if max_x <= min_x || max_y <= min_y {
        return Err(format!(
            "accessibility ref '{ref_id}' has zero-size bounds (element may be hidden)"
        ));
    }
    Ok((min_x, min_y, max_x, max_y))
}

fn clean_title(raw: &str) -> String {
    let sanitized = sanitize_untrusted_text(raw).replace(['\n', '\t'], " ");
    truncate_utf8(sanitized.trim(), MAX_TITLE_BYTES)
}

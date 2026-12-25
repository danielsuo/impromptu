//! Generic update-check and opt-in upgrade boundary for `impromptu_ui`.
//!
//! Keeps build/distribution systems out of `impromptu_ui`; external binaries or
//! downstream adapters can supply either `[upgrade]` commands or an
//! [`UpstreamUpdateChecker`] implementation.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use impromptu_core::config::{is_loopback_host, resolve_config_path, try_load_config_section};
pub use impromptu_core::IMP_VERSION;
pub use impromptu_services::auto_update::{
    build_plugin_version_report, build_version, load_upgrade_config as ui_upgrade_config,
    parse_manifest_versioning, run_command_streaming_with_stdin, sanitize_version_text,
    set_build_version, summarize_server_update, validate_plugin_version_input,
    validate_release_url,
    validate_version_token, ApplyOutcome, DetectorConfig, GitHubReleaseDetector,
    PluginVersionInput, PluginVersionRegistration, PluginVersionRegistry, PluginVersionReport,
    ServerUpdateSummary, UpdateCandidate, UpdateDetector, UpdateFuture as UpgradeFuture,
    UpdateOutcome, UpdateStatus, Updater, UpgradeConfig, VersionUpdateState,
    DEFAULT_GITHUB_API_BASE, DEFAULT_GITHUB_RELEASE_REPO, MAX_REGISTERED_PLUGIN_VERSIONS,
    METHOD_HOST_PLUGIN_VERSION, NOTIFY_PLUGIN_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;

pub trait UpstreamUpdateChecker: Send + Sync {
    fn check(&self) -> UpgradeFuture<'_, UpdateStatus>;
    fn apply(
        &self,
        _log_tx: mpsc::UnboundedSender<String>,
    ) -> UpgradeFuture<'_, Result<ApplyOutcome, String>> {
        Box::pin(async { Err("upgrade apply is not configured".to_string()) })
    }
    /// Optional post-response restart hook invoked after `POST /api/upgrade` or
    /// `POST /api/restart` has sent `200 OK` and `upgrade_done`.
    /// Returning `Ok(true)` indicates an external supervisor/service restart was
    /// scheduled so the UI should not also re-bind in-process on the same port.
    fn schedule_process_restart(&self, _exec_path: Option<&Path>) -> Result<bool, String> {
        Ok(false)
    }
}

pub(crate) fn normalize_update_status(
    allow_remote: bool,
    upgrade_allow_remote: bool,
    mut st: UpdateStatus,
) -> UpdateStatus {
    if allow_remote && !upgrade_allow_remote {
        st.can_apply = false;
        st.disabled_reason = Some(
            "remote upgrades and restarts are disabled; set [upgrade].allow_remote = true".into(),
        );
    }
    st
}

pub(crate) fn infer_upgrade_stage(line: &str) -> Option<&'static str> {
    let low = line.to_ascii_lowercase();
    if low.contains("restarting") || low.contains("promoting") || low.contains("exec ") {
        Some("restarting")
    } else if low.contains("staging")
        || low.contains("canary")
        || low.contains("verifying")
        || low.contains("dev :")
        || low.contains("smoke")
        || low.contains("install")
    {
        Some("staging")
    } else if low.contains("build") || low.contains("cargo") || low.contains("compil") {
        Some("building")
    } else if low.contains("sync") || low.contains("fetch") || low.contains("pull") {
        Some("syncing")
    } else {
        None
    }
}

pub(crate) struct PipelineUpdateChecker {
    detector: Option<Box<dyn UpdateDetector>>,
    updater: Option<Box<dyn Updater>>,
    enabled: bool,
}

impl PipelineUpdateChecker {
    pub fn from_config(cfg: &UpgradeConfig) -> Option<Self> {
        let detector = impromptu_services::auto_update::build_detector(cfg);
        let updater = impromptu_services::auto_update::build_updater(cfg);
        if detector.is_none() && updater.is_none() {
            return None;
        }
        Some(Self {
            detector,
            updater,
            enabled: cfg.enabled,
        })
    }
}

/// Builds the default OSS GitHub Releases [`UpstreamUpdateChecker`] for `imp ui`
/// when `[upgrade]` is enabled and no explicit `detector` or `check_cmd` is set.
///
/// Preserves any configured `[upgrade]` updater / `apply_cmd`. Library callers
/// of [`crate::ServerConfig`] stay unconfigured (`server_update: null`) unless
/// they explicitly opt in.
pub fn default_oss_update_checker(
    cfg: &UpgradeConfig,
) -> Option<Arc<dyn UpstreamUpdateChecker>> {
    if !cfg.enabled || cfg.detector.is_some() || cfg.check_cmd.is_some() {
        return None;
    }
    let mut effective = cfg.clone();
    effective.detector = Some(DetectorConfig::GithubRelease {
        repo: DEFAULT_GITHUB_RELEASE_REPO.into(),
        api_base: DEFAULT_GITHUB_API_BASE.into(),
        poll_secs: cfg.poll_secs,
    });
    PipelineUpdateChecker::from_config(&effective)
        .map(|c| Arc::new(c) as Arc<dyn UpstreamUpdateChecker>)
}

pub async fn run_command_with_stdin(
    argv: &[String],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    log_tx: Option<&mpsc::UnboundedSender<String>>,
) -> Result<(i32, String, String), String> {
    run_command_streaming_with_stdin(argv, None, stdin_bytes, timeout, log_tx).await
}

pub async fn run_upgrade_command(
    argv: &[String],
    timeout: Duration,
    log_tx: Option<&mpsc::UnboundedSender<String>>,
) -> Result<(i32, String), String> {
    let (code, stdout, _) =
        run_command_streaming_with_stdin(argv, None, None, timeout, log_tx).await?;
    Ok((code, stdout))
}

impl UpstreamUpdateChecker for PipelineUpdateChecker {
    fn check(&self) -> UpgradeFuture<'_, UpdateStatus> {
        Box::pin(async move {
            let Some(detector) = self.detector.as_ref() else {
                return UpdateStatus::unknown("custom", None);
            };
            let channel = detector.channel().to_string();
            match detector.probe().await {
                Ok(Some(cand)) => UpdateStatus {
                    available: true,
                    status: "available".into(),
                    current: cand.current_rev,
                    latest: Some(cand.target_rev),
                    summary: cand.summary,
                    channel: cand.source,
                    can_apply: self.enabled && self.updater.is_some(),
                    disabled_reason: None,
                    ..UpdateStatus::default()
                },
                Ok(None) => UpdateStatus {
                    available: false,
                    status: "up_to_date".into(),
                    current: detector.current_version().map(str::to_string),
                    channel,
                    ..UpdateStatus::default()
                },
                Err(_) => {
                    UpdateStatus::unknown(channel, detector.current_version().map(str::to_string))
                }
            }
        })
    }

    fn apply(
        &self,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> UpgradeFuture<'_, Result<ApplyOutcome, String>> {
        Box::pin(async move {
            if !self.enabled {
                return Err("upgrades are disabled".into());
            }
            let updater = self
                .updater
                .as_ref()
                .ok_or_else(|| "no [upgrade] updater or apply_cmd configured".to_string())?;
            let candidate = match self.detector.as_ref() {
                Some(det) => det.probe().await.ok().flatten(),
                None => None,
            }
            .unwrap_or_else(|| UpdateCandidate {
                source: updater.kind().into(),
                current_rev: None,
                target_rev: "requested".into(),
                summary: None,
                metadata: Value::Null,
            });
            match updater.apply(&candidate, log_tx).await? {
                UpdateOutcome::Applied {
                    reload_target,
                    restart_needed: true,
                    ..
                } => Ok(ApplyOutcome::RestartRequired {
                    exec_path: reload_target,
                }),
                UpdateOutcome::Applied {
                    restart_needed: false,
                    ..
                }
                | UpdateOutcome::UpToDate => Ok(ApplyOutcome::Complete),
            }
        })
    }
}

pub const DEV_REBUILD_MAX_LOG_LINES: usize = 256;
pub const DEV_REBUILD_DEFAULT_TIMEOUT_SECS: u64 = 300;

/// Opt-in `[dev]` rebuild configuration for 1-click local rebuild + live log streaming.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DevConfig {
    pub enabled: bool,
    pub allow_remote: bool,
    pub rebuild_cmd: Option<Vec<String>>,
    pub restart_after_rebuild: bool,
    pub timeout_secs: u64,
}

impl Default for DevConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_remote: false,
            rebuild_cmd: None,
            restart_after_rebuild: false,
            timeout_secs: DEV_REBUILD_DEFAULT_TIMEOUT_SECS,
        }
    }
}

impl DevConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.timeout_secs == 0 {
            return Err("[dev].timeout_secs must be >= 1".into());
        }
        if let Some(ref argv) = self.rebuild_cmd {
            if argv.is_empty() || argv[0].trim().is_empty() {
                return Err("[dev].rebuild_cmd must have a non-empty program argv[0]".into());
            }
        }
        Ok(())
    }

    pub fn is_configured(&self) -> bool {
        self.rebuild_cmd
            .as_deref()
            .is_some_and(|a| !a.is_empty() && !a[0].trim().is_empty())
    }
}

pub fn ui_dev_config(cfg_p: Option<&Path>) -> Result<DevConfig, String> {
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(DevConfig::default());
    };
    let cfg: DevConfig = try_load_config_section(&p, "dev")?;
    cfg.validate()?;
    Ok(cfg)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevRebuildLogLine {
    pub seq: u64,
    pub ts_ms: i64,
    pub line: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DevRebuildSnapshot {
    pub ok: bool,
    pub enabled: bool,
    pub configured: bool,
    pub running: bool,
    pub run_id: u64,
    pub status: String,
    pub exit_code: Option<i32>,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    pub restart_after_rebuild: bool,
    pub error: Option<String>,
    pub logs: Vec<DevRebuildLogLine>,
}

struct DevRebuildInner {
    running: bool,
    run_id: u64,
    status: String,
    exit_code: Option<i32>,
    started_ms: Option<i64>,
    finished_ms: Option<i64>,
    error: Option<String>,
    next_seq: u64,
    logs: VecDeque<DevRebuildLogLine>,
}

impl Default for DevRebuildInner {
    fn default() -> Self {
        Self {
            running: false,
            run_id: 0,
            status: "idle".into(),
            exit_code: None,
            started_ms: None,
            finished_ms: None,
            error: None,
            next_seq: 0,
            logs: VecDeque::with_capacity(DEV_REBUILD_MAX_LOG_LINES),
        }
    }
}

pub(crate) struct DevRebuildState {
    inner: StdMutex<DevRebuildInner>,
    events: broadcast::Sender<(String, Value)>,
}

impl Default for DevRebuildState {
    fn default() -> Self {
        let (events, _) = broadcast::channel(256);
        Self { inner: StdMutex::new(DevRebuildInner::default()), events }
    }
}

fn dev_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl DevRebuildState {
    pub(crate) fn snapshot(&self, dev: &DevConfig) -> DevRebuildSnapshot {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        DevRebuildSnapshot {
            ok: true,
            enabled: dev.enabled,
            configured: dev.is_configured(),
            running: g.running,
            run_id: g.run_id,
            status: g.status.clone(),
            exit_code: g.exit_code,
            started_ms: g.started_ms,
            finished_ms: g.finished_ms,
            restart_after_rebuild: dev.restart_after_rebuild,
            error: g.error.clone(),
            logs: g.logs.iter().cloned().collect(),
        }
    }

    fn begin_run(&self) -> Result<u64, String> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.running {
            return Err("dev rebuild already in progress".into());
        }
        g.running = true;
        g.run_id = g.run_id.saturating_add(1);
        g.status = "running".into();
        g.exit_code = None;
        g.started_ms = Some(dev_now_ms());
        g.finished_ms = None;
        g.error = None;
        g.logs.clear();
        let rid = g.run_id;
        let _ = self.events.send((
            "rebuild_start".into(),
            json!({ "run_id": rid, "status": "running", "started_ms": g.started_ms }),
        ));
        Ok(rid)
    }

    fn push_log(&self, run_id: u64, line: String) {
        let entry = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.next_seq = g.next_seq.saturating_add(1);
            let entry = DevRebuildLogLine { seq: g.next_seq, ts_ms: dev_now_ms(), line };
            if g.logs.len() >= DEV_REBUILD_MAX_LOG_LINES {
                g.logs.pop_front();
            }
            g.logs.push_back(entry.clone());
            entry
        };
        let _ = self.events.send((
            "rebuild_log".into(),
            json!({
                "run_id": run_id,
                "seq": entry.seq,
                "ts_ms": entry.ts_ms,
                "line": entry.line,
            }),
        ));
    }

    fn finish_run(
        &self,
        run_id: u64,
        exit_code: Option<i32>,
        error: Option<String>,
        restarting: bool,
    ) {
        let succeeded = error.is_none() && exit_code == Some(0);
        let status = if succeeded { "succeeded" } else { "failed" };
        let finished_ms = dev_now_ms();
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.running = false;
            g.status = status.into();
            g.exit_code = exit_code;
            g.finished_ms = Some(finished_ms);
            g.error = error.clone();
        }
        let kind = if succeeded { "rebuild_done" } else { "rebuild_failed" };
        let _ = self.events.send((
            kind.into(),
            json!({
                "run_id": run_id,
                "status": status,
                "exit_code": exit_code,
                "finished_ms": finished_ms,
                "restarting": restarting,
                "error": error,
            }),
        ));
    }
}

fn is_loopback_bind_or_host(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(sa) = trimmed.parse::<std::net::SocketAddr>() {
        return sa.ip().is_loopback();
    }
    let host_only = trimmed
        .strip_prefix('[')
        .and_then(|s| s.split(']').next())
        .unwrap_or_else(|| {
            // Bare IPv6 has multiple colons; `host:port` has a single colon.
            if trimmed.matches(':').count() == 1 {
                trimmed.split(':').next().unwrap_or(trimmed)
            } else {
                trimmed
            }
        });
    is_loopback_host(host_only)
}

fn check_dev_loopback_allowed(
    state: &crate::server::AppState,
    hdrs: &HeaderMap,
) -> Result<(), crate::server::ApiErr> {
    if state.cfg.dev.allow_remote {
        return Ok(());
    }
    let host_raw = crate::server::hdr(hdrs, "host").unwrap_or("");
    let bind_loopback = is_loopback_bind_or_host(&state.cfg.bind);
    let host_loopback = host_raw.trim().is_empty() || is_loopback_bind_or_host(host_raw);
    if !bind_loopback || !host_loopback {
        return Err(crate::server::ApiErr(
            StatusCode::FORBIDDEN,
            "dev rebuild is loopback-only unless [dev].allow_remote = true".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn handle_get_dev_rebuild_status(
    State(state): State<crate::server::AppState>,
    hdrs: HeaderMap,
) -> Response {
    let mut snap = state.dev_rebuild.snapshot(&state.cfg.dev);
    if !state.cfg.dev.enabled || check_dev_loopback_allowed(&state, &hdrs).is_err() {
        snap.enabled = false;
        snap.logs.clear();
        snap.error = None;
    }
    crate::server::json_ok(StatusCode::OK, snap)
}

pub(crate) async fn handle_post_dev_rebuild(
    State(state): State<crate::server::AppState>,
    hdrs: HeaderMap,
) -> Result<Response, crate::server::ApiErr> {
    if !state.cfg.dev.enabled {
        return Err(crate::server::ApiErr(
            StatusCode::FORBIDDEN,
            "dev rebuild is disabled; set [dev].enabled = true in config.toml".into(),
        ));
    }
    check_dev_loopback_allowed(&state, &hdrs)?;
    state.cfg.dev.validate().map_err(crate::server::ApiErr::bad)?;
    let argv = state.cfg.dev.rebuild_cmd.clone().ok_or_else(|| {
        crate::server::ApiErr::bad("no [dev].rebuild_cmd configured in config.toml")
    })?;
    let upgrade_guard = Arc::clone(&state.upgrade_lock).try_lock_owned().map_err(|_| {
        crate::server::ApiErr(
            StatusCode::CONFLICT,
            "upgrade, restart, or dev rebuild already in progress".into(),
        )
    })?;
    let run_id = state
        .dev_rebuild
        .begin_run()
        .map_err(|e| crate::server::ApiErr(StatusCode::CONFLICT, e))?;
    let timeout = Duration::from_secs(state.cfg.dev.timeout_secs.clamp(1, 1800));
    let restart_after = state.cfg.dev.restart_after_rebuild && state.cfg.allow_restart;
    let dev_state = Arc::clone(&state.dev_rebuild);
    let restart_target = Arc::clone(&state.restart_target);
    let stop = state.stop.clone();

    tokio::spawn(async move {
        let _upgrade_guard = upgrade_guard;
        let (log_tx, mut log_rx) = mpsc::unbounded_channel::<String>();
        let ds_fwd = Arc::clone(&dev_state);
        let fwd = tokio::spawn(async move {
            while let Some(line) = log_rx.recv().await {
                ds_fwd.push_log(run_id, line);
            }
        });
        let run_res = run_command_with_stdin(&argv, None, timeout, Some(&log_tx)).await;
        drop(log_tx);
        let _ = fwd.await;
        match run_res {
            Ok((0, _, _)) => {
                if restart_after {
                    if let Ok(exe) = std::env::current_exe() {
                        if let Ok(mut g) = restart_target.lock() {
                            *g = Some(exe);
                        }
                        dev_state.finish_run(run_id, Some(0), None, true);
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        stop.cancel();
                        return;
                    }
                }
                dev_state.finish_run(run_id, Some(0), None, false);
            }
            Ok((code, _, _)) => {
                dev_state.finish_run(
                    run_id,
                    Some(code),
                    Some(format!("rebuild command exited with status {code}")),
                    false,
                );
            }
            Err(err) => {
                dev_state.finish_run(run_id, None, Some(err), false);
            }
        }
    });

    let snap = state.dev_rebuild.snapshot(&state.cfg.dev);
    Ok(crate::server::json_ok(StatusCode::ACCEPTED, snap))
}

pub(crate) async fn handle_get_dev_rebuild_stream(
    State(state): State<crate::server::AppState>,
    hdrs: HeaderMap,
) -> Result<Response, crate::server::ApiErr> {
    if !state.cfg.dev.enabled {
        return Err(crate::server::ApiErr(
            StatusCode::FORBIDDEN,
            "dev rebuild is disabled; set [dev].enabled = true in config.toml".into(),
        ));
    }
    check_dev_loopback_allowed(&state, &hdrs)?;
    let mut rx = state.dev_rebuild.events.subscribe();
    let snap = state.dev_rebuild.snapshot(&state.cfg.dev);
    let init_data = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".into());
    let stop = state.stop.clone();
    let (tx, stream_rx) = mpsc::channel::<Result<SseEvent, Infallible>>(128);
    tokio::spawn(async move {
        if tx
            .send(Ok(SseEvent::default().event("rebuild_snapshot").data(init_data)))
            .await
            .is_err()
        {
            return;
        }
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                msg = rx.recv() => match msg {
                    Ok((kind, val)) => {
                        let data = serde_json::to_string(&val).unwrap_or_else(|_| "{}".into());
                        if tx.send(Ok(SseEvent::default().event(kind).data(data))).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    Ok(Sse::new(ReceiverStream::new(stream_rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infer_upgrade_stage_maps_known_keywords() {
        assert_eq!(infer_upgrade_stage("Syncing upstream workspace..."), Some("syncing"));
        assert_eq!(infer_upgrade_stage("Compiling impromptu_ui v0.4.0"), Some("building"));
        assert_eq!(infer_upgrade_stage("Running cargo build --release"), Some("building"));
        assert_eq!(infer_upgrade_stage("Verifying dev :7701 canary"), Some("staging"));
        assert_eq!(infer_upgrade_stage("Promoting to live :7700"), Some("restarting"));
        assert_eq!(infer_upgrade_stage("Hot-restarting UI server..."), Some("restarting"));
        assert_eq!(infer_upgrade_stage("misc informational output"), None);
    }
}

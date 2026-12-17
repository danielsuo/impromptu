//! OSS-first abstract 3-stage auto-update & hot-reload pipeline:
//! [`UpdateDetector`] -> [`Updater`] -> [`Autoreloader`], orchestrated by [`AutoUpdateRunner`].
//!
//! Keeps all detection (timer, git repo, dir/binary watch, external command), update application
//! (source rebuild, precompiled binary atomic `.prev` swap/rollback, external command, or no-op),
//! and reload mechanisms (in-process `exec`, child supervisor reload, systemd restart, or HTTP
//! readiness check) generic and 100% free of downstream/internal build systems.

#[path = "auto_update_adapters.rs"]
mod adapters;
#[path = "auto_update_ops.rs"]
mod ops;

pub use adapters::*;
pub use ops::*;

use impromptu_host::config::{resolve_config_path, try_load_config_section};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub type UpdateFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type BinaryStamp = (u64, u64, u64, u128);

const DEFAULT_WATCH_POLL_MS: u64 = 150;
const EXEC_MAGIC: &[[u8; 4]] = &[
    *b"\x7fELF",
    [0xcf, 0xfa, 0xed, 0xfe],
    [0xfe, 0xed, 0xfa, 0xcf],
    [0xca, 0xfe, 0xba, 0xbe],
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCandidate {
    pub source: String,
    pub current_rev: Option<String>,
    pub target_rev: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Applied {
        new_rev: String,
        reload_target: Option<PathBuf>,
        restart_needed: bool,
    },
    UpToDate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub available: bool,
    pub status: String,
    pub current: Option<String>,
    pub latest: Option<String>,
    pub summary: Option<String>,
    pub channel: String,
    pub can_apply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            available: false,
            status: "unknown".into(),
            current: None,
            latest: None,
            summary: None,
            channel: "default".into(),
            can_apply: false,
            disabled_reason: None,
            stage: None,
            started_at_ms: None,
            logs: Vec::new(),
        }
    }
}

impl UpdateStatus {
    pub fn unknown(channel: impl Into<String>, current: Option<String>) -> Self {
        Self {
            channel: channel.into(),
            current,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    RestartRequired { exec_path: Option<PathBuf> },
    Complete,
}

pub trait UpdateDetector: Send + Sync {
    fn kind(&self) -> &'static str;
    fn channel(&self) -> &'static str {
        self.kind()
    }
    /// One-shot probe returning `Some(candidate)` when an update is available, or `None` if current.
    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>>;
    /// Event-driven or interval wait returning the next candidate (or `None` on cancellation).
    fn detect(&self, stop: CancellationToken) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            if stop.is_cancelled() {
                return Ok(None);
            }
            self.probe().await
        })
    }
}

pub trait Updater: Send + Sync {
    fn kind(&self) -> &'static str;
    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>>;
}

pub trait Autoreloader: Send + Sync {
    fn kind(&self) -> &'static str;
    fn is_busy(&self) -> UpdateFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DetectorConfig {
    Timer {
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
        #[serde(default)]
        inner: Option<Box<DetectorConfig>>,
    },
    Git {
        repo: PathBuf,
        #[serde(default = "default_git_remote")]
        remote: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
    },
    DirWatch {
        path: PathBuf,
        #[serde(default)]
        target_bin: Option<PathBuf>,
        #[serde(default = "default_watch_poll_ms")]
        poll_ms: u64,
    },
    Command {
        argv: Vec<String>,
        #[serde(default = "default_poll_secs")]
        poll_secs: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdaterConfig {
    SourceBuild {
        argv: Vec<String>,
        #[serde(default)]
        workdir: Option<PathBuf>,
        #[serde(default)]
        lock_file: Option<PathBuf>,
        #[serde(default)]
        stamp_file: Option<PathBuf>,
        #[serde(default)]
        reload_target: Option<PathBuf>,
    },
    PrecompiledBinary {
        source_dir: PathBuf,
        bin_dir: PathBuf,
        #[serde(default)]
        binaries: Vec<String>,
        #[serde(default)]
        lock_file: Option<PathBuf>,
        #[serde(default)]
        stamp_file: Option<PathBuf>,
        #[serde(default)]
        reload_target: Option<PathBuf>,
    },
    Command {
        argv: Vec<String>,
    },
    Noop,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutoreloadConfig {
    Exec {
        #[serde(default)]
        target: Option<PathBuf>,
        #[serde(default)]
        args: Vec<String>,
    },
    Systemd {
        unit: String,
        #[serde(default)]
        readyz_url: Option<String>,
        #[serde(default)]
        state_url: Option<String>,
        #[serde(default)]
        auth_token_file: Option<PathBuf>,
        #[serde(default = "default_reload_timeout_secs")]
        timeout_secs: u64,
    },
    Command {
        argv: Vec<String>,
    },
    Noop,
}

fn default_poll_secs() -> u64 {
    600
}
fn default_watch_poll_ms() -> u64 {
    DEFAULT_WATCH_POLL_MS
}
fn default_git_remote() -> String {
    "origin".into()
}
fn default_reload_timeout_secs() -> u64 {
    60
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct UpgradeConfig {
    pub enabled: bool,
    pub allow_remote: bool,
    pub auto_apply: bool,
    #[serde(default = "default_true")]
    pub defer_when_busy: bool,
    pub check_cmd: Option<Vec<String>>,
    pub apply_cmd: Option<Vec<String>>,
    pub poll_secs: u64,
    pub detector: Option<DetectorConfig>,
    pub updater: Option<UpdaterConfig>,
    pub autoreload: Option<AutoreloadConfig>,
}

impl Default for UpgradeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_remote: false,
            auto_apply: false,
            defer_when_busy: true,
            check_cmd: None,
            apply_cmd: None,
            poll_secs: default_poll_secs(),
            detector: None,
            updater: None,
            autoreload: None,
        }
    }
}

pub fn load_upgrade_config(cfg_p: Option<&Path>) -> Result<UpgradeConfig, String> {
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(UpgradeConfig::default());
    };
    try_load_config_section(&p, "upgrade")
}


// ---------------------------------------------------------------------------
// Pipeline Orchestrator (`AutoUpdateRunner`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncRunReport {
    pub changed: bool,
    pub deferred_busy: bool,
    pub busy_agents: Vec<String>,
    pub candidate: Option<UpdateCandidate>,
    pub new_rev: Option<String>,
    pub reloaded: bool,
}

pub struct AutoUpdateRunner {
    pub detector: Box<dyn UpdateDetector>,
    pub updater: Box<dyn Updater>,
    pub autoreloader: Box<dyn Autoreloader>,
    pub defer_when_busy: bool,
}

impl AutoUpdateRunner {
    pub async fn run_once(
        &self,
        force: bool,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> Result<SyncRunReport, String> {
        let Some(candidate) = self.detector.probe().await? else {
            return Ok(SyncRunReport {
                changed: false,
                deferred_busy: false,
                busy_agents: Vec::new(),
                candidate: None,
                new_rev: None,
                reloaded: false,
            });
        };
        self.apply_candidate(candidate, force, log_tx).await
    }

    pub async fn apply_candidate(
        &self,
        candidate: UpdateCandidate,
        force: bool,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> Result<SyncRunReport, String> {
        if self.defer_when_busy && !force {
            let busy = self.autoreloader.is_busy().await?;
            if !busy.is_empty() {
                return Ok(SyncRunReport {
                    changed: true,
                    deferred_busy: true,
                    busy_agents: busy,
                    candidate: Some(candidate),
                    new_rev: None,
                    reloaded: false,
                });
            }
        }
        let outcome = self.updater.apply(&candidate, log_tx).await?;
        let (new_rev, restart_needed) = match &outcome {
            UpdateOutcome::UpToDate => {
                return Ok(SyncRunReport {
                    changed: false,
                    deferred_busy: false,
                    busy_agents: Vec::new(),
                    candidate: Some(candidate),
                    new_rev: None,
                    reloaded: false,
                });
            }
            UpdateOutcome::Applied {
                new_rev,
                restart_needed,
                ..
            } => (Some(new_rev.clone()), *restart_needed),
        };
        if restart_needed {
            // Re-check busy status right before reload to close the TOCTOU window across long builds.
            if self.defer_when_busy && !force {
                let busy = self.autoreloader.is_busy().await?;
                if !busy.is_empty() {
                    return Ok(SyncRunReport {
                        changed: true,
                        deferred_busy: true,
                        busy_agents: busy,
                        candidate: Some(candidate),
                        new_rev,
                        reloaded: false,
                    });
                }
            }
            self.autoreloader.reload(&outcome).await?;
        }
        Ok(SyncRunReport {
            changed: true,
            deferred_busy: false,
            busy_agents: Vec::new(),
            candidate: Some(candidate),
            new_rev,
            reloaded: restart_needed,
        })
    }

    pub async fn run_loop(
        &self,
        stop: CancellationToken,
        status_tx: Option<watch::Sender<UpdateStatus>>,
        log_tx: mpsc::UnboundedSender<String>,
    ) {
        while !stop.is_cancelled() {
            match self.detector.detect(stop.clone()).await {
                Ok(Some(cand)) => {
                    if let Some(tx) = status_tx.as_ref() {
                        let started_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_millis() as i64);
                        tx.send_modify(|s| {
                            s.available = true;
                            s.status = "updating".into();
                            s.current = cand.current_rev.clone();
                            s.latest = Some(cand.target_rev.clone());
                            s.summary = cand.summary.clone();
                            s.channel = cand.source.clone();
                            s.can_apply = false;
                            s.stage = Some("syncing".into());
                            s.started_at_ms = started_ms;
                        });
                    }
                    match self.apply_candidate(cand, false, log_tx.clone()).await {
                        Ok(rep) if rep.deferred_busy => {
                            let _ = log_tx.send(format!(
                                "auto-update deferred (busy agents: {})",
                                rep.busy_agents.join(", ")
                            ));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            let _ = log_tx.send(format!("auto-update error: {e}"));
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = log_tx.send(format!("update detection error: {e}"));
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                    }
                }
            }
        }
    }
}

pub fn build_detector(cfg: &UpgradeConfig) -> Option<Box<dyn UpdateDetector>> {
    if let Some(det) = cfg.detector.as_ref() {
        return Some(build_detector_from_cfg(det));
    }
    cfg.check_cmd.as_ref().map(|argv| {
        Box::new(IntervalDetector::new(
            Duration::from_secs(cfg.poll_secs.max(5)),
            Box::new(CommandDetector { argv: argv.clone() }),
        )) as Box<dyn UpdateDetector>
    })
}

fn build_detector_from_cfg(det: &DetectorConfig) -> Box<dyn UpdateDetector> {
    match det {
        DetectorConfig::Timer { poll_secs, inner } => {
            let inner_box = inner
                .as_deref()
                .map(build_detector_from_cfg)
                .unwrap_or_else(|| Box::new(CommandDetector { argv: Vec::new() }));
            Box::new(IntervalDetector::new(
                Duration::from_secs((*poll_secs).max(5)),
                inner_box,
            ))
        }
        DetectorConfig::Git {
            repo,
            remote,
            branch,
            poll_secs,
        } => Box::new(IntervalDetector::new(
            Duration::from_secs((*poll_secs).max(5)),
            Box::new(GitRepoDetector {
                repo: repo.clone(),
                remote: remote.clone(),
                branch: branch.clone(),
            }),
        )),
        DetectorConfig::DirWatch {
            path,
            target_bin,
            poll_ms,
        } => Box::new(DirWatchDetector::new(
            path.clone(),
            target_bin.clone(),
            Duration::from_millis((*poll_ms).max(25)),
        )),
        DetectorConfig::Command { argv, poll_secs } => Box::new(IntervalDetector::new(
            Duration::from_secs((*poll_secs).max(5)),
            Box::new(CommandDetector { argv: argv.clone() }),
        )),
    }
}

pub fn build_updater(cfg: &UpgradeConfig) -> Option<Box<dyn Updater>> {
    if let Some(upd) = cfg.updater.as_ref() {
        return Some(match upd {
            UpdaterConfig::SourceBuild {
                argv,
                workdir,
                lock_file,
                stamp_file,
                reload_target,
            } => Box::new(SourceBuildUpdater {
                argv: argv.clone(),
                workdir: workdir.clone(),
                lock_file: lock_file.clone(),
                stamp_file: stamp_file.clone(),
                reload_target: reload_target.clone(),
                timeout: Duration::from_secs(600),
            }),
            UpdaterConfig::PrecompiledBinary {
                source_dir,
                bin_dir,
                binaries,
                lock_file,
                stamp_file,
                reload_target,
            } => Box::new(PrecompiledBinaryUpdater {
                source_dir: source_dir.clone(),
                bin_dir: bin_dir.clone(),
                binaries: binaries.clone(),
                lock_file: lock_file.clone(),
                stamp_file: stamp_file.clone(),
                reload_target: reload_target.clone(),
            }),
            UpdaterConfig::Command { argv } => Box::new(SourceBuildUpdater {
                argv: argv.clone(),
                workdir: None,
                lock_file: None,
                stamp_file: None,
                reload_target: None,
                timeout: Duration::from_secs(300),
            }),
            UpdaterConfig::Noop => Box::new(NoopUpdater),
        });
    }
    cfg.apply_cmd.as_ref().map(|argv| {
        Box::new(SourceBuildUpdater {
            argv: argv.clone(),
            workdir: None,
            lock_file: None,
            stamp_file: None,
            reload_target: None,
            timeout: Duration::from_secs(300),
        }) as Box<dyn Updater>
    })
}

pub fn build_autoreloader(cfg: &UpgradeConfig) -> Box<dyn Autoreloader> {
    match cfg.autoreload.as_ref() {
        Some(AutoreloadConfig::Exec { target, args }) => Box::new(ExecAutoreloader {
            target: target.clone(),
            args: args.clone(),
            state_url: None,
            auth_token_file: None,
        }),
        Some(AutoreloadConfig::Systemd {
            unit,
            readyz_url,
            state_url,
            auth_token_file,
            timeout_secs,
        }) => Box::new(SystemdAutoreloader {
            unit: unit.clone(),
            readyz_url: readyz_url.clone(),
            state_url: state_url.clone(),
            auth_token_file: auth_token_file.clone(),
            timeout: Duration::from_secs((*timeout_secs).max(5)),
        }),
        Some(AutoreloadConfig::Command { argv }) => Box::new(CommandAutoreloader {
            argv: argv.clone(),
            timeout: Duration::from_secs(120),
        }),
        Some(AutoreloadConfig::Noop) | None => Box::new(NoopAutoreloader),
    }
}

pub fn build_oss_pipeline(cfg: &UpgradeConfig) -> Option<AutoUpdateRunner> {
    if !cfg.enabled {
        return None;
    }
    let detector = build_detector(cfg)?;
    let updater = build_updater(cfg).unwrap_or_else(|| Box::new(NoopUpdater));
    let autoreloader = build_autoreloader(cfg);
    Some(AutoUpdateRunner {
        detector,
        updater,
        autoreloader,
        defer_when_busy: cfg.defer_when_busy,
    })
}


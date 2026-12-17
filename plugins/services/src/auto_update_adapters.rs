use super::{
    acquire_head_sync_lock_async, atomic_swap_binaries, ensure_executable_file,
    is_valid_executable_header, probe_busy_live_agents, read_binary_stamp, resolve_auth_token,
    run_command_streaming, wait_for_readyz, Autoreloader, UpdateCandidate, UpdateDetector,
    UpdateFuture, UpdateOutcome, Updater, DEFAULT_SYNC_LOCK_TIMEOUT_SECS,
};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Built-in OSS UpdateDetector implementations
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CheckCmdPayload {
    available: bool,
    #[serde(default)]
    current: Option<String>,
    #[serde(default)]
    latest: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    channel: Option<String>,
}

pub struct CommandDetector {
    pub argv: Vec<String>,
}

impl UpdateDetector for CommandDetector {
    fn kind(&self) -> &'static str {
        "command"
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let (code, stdout) =
                run_command_streaming(&self.argv, None, Duration::from_secs(15), None).await?;
            if code != 0 {
                return Err(format!("check_cmd exited with status {code}"));
            }
            let parsed: CheckCmdPayload = serde_json::from_str(stdout.trim())
                .map_err(|e| format!("invalid check_cmd JSON: {e}"))?;
            if !parsed.available {
                return Ok(None);
            }
            let target_rev = parsed
                .latest
                .clone()
                .ok_or_else(|| "check_cmd reported available=true without latest".to_string())?;
            Ok(Some(UpdateCandidate {
                source: parsed.channel.unwrap_or_else(|| "command".into()),
                current_rev: parsed.current,
                target_rev,
                summary: parsed.summary,
                metadata: Value::Null,
            }))
        })
    }
}

pub struct GitRepoDetector {
    pub repo: PathBuf,
    pub remote: String,
    pub branch: Option<String>,
}

impl GitRepoDetector {
    async fn git(&self, args: &[&str]) -> Result<String, String> {
        let mut argv = vec!["git".to_string(), "-C".to_string(), self.repo.display().to_string()];
        argv.extend(args.iter().map(|s| (*s).to_string()));
        let (code, out) = run_command_streaming(&argv, None, Duration::from_secs(30), None).await?;
        if code != 0 {
            return Err(format!("git {} failed (exit {code}): {}", args.join(" "), out.trim()));
        }
        Ok(out.trim().to_string())
    }
}

impl UpdateDetector for GitRepoDetector {
    fn kind(&self) -> &'static str {
        "git"
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let local_sha = self.git(&["rev-parse", "HEAD"]).await?;
            let remote_ref = match self.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(b) => format!("refs/heads/{b}"),
                None => {
                    let cur_branch = self.git(&["rev-parse", "--abbrev-ref", "HEAD"]).await?;
                    if cur_branch == "HEAD" {
                        "HEAD".to_string()
                    } else {
                        format!("refs/heads/{cur_branch}")
                    }
                }
            };
            let ls = self.git(&["ls-remote", &self.remote, &remote_ref]).await?;
            let Some(remote_sha) = ls.lines().next().and_then(|l| l.split_whitespace().next()) else {
                return Ok(None);
            };
            if remote_sha == local_sha {
                return Ok(None);
            }
            let _ = self.git(&["fetch", "--quiet", &self.remote, &remote_ref]).await;
            let summary = self
                .git(&["log", "-1", "--oneline", remote_sha])
                .await
                .ok();
            Ok(Some(UpdateCandidate {
                source: "git".into(),
                current_rev: Some(local_sha),
                target_rev: remote_sha.to_string(),
                summary,
                metadata: json!({ "repo": self.repo, "remote": self.remote, "ref": remote_ref }),
            }))
        })
    }
}

pub struct DirWatchDetector {
    pub path: PathBuf,
    pub target_bin: Option<PathBuf>,
    pub poll_iv: Duration,
    last_stamp: std::sync::Mutex<Option<String>>,
}

impl DirWatchDetector {
    pub fn new(path: PathBuf, target_bin: Option<PathBuf>, poll_iv: Duration) -> Self {
        let initial = Self::snapshot(&path, target_bin.as_deref()).ok().flatten();
        Self {
            path,
            target_bin,
            poll_iv: poll_iv.max(Duration::from_millis(25)),
            last_stamp: std::sync::Mutex::new(initial),
        }
    }

    fn snapshot(path: &Path, target_bin: Option<&Path>) -> Result<Option<String>, String> {
        if let Some(bin) = target_bin.or_else(|| path.is_file().then_some(path)) {
            if let Some((dev, ino, len, ns)) = read_binary_stamp(bin) {
                if is_valid_executable_header(bin) {
                    return Ok(Some(format!("{dev}:{ino}:{len}:{ns}")));
                }
            }
            return Ok(None);
        }
        if !path.is_dir() {
            return Ok(None);
        }
        let mut entries = Vec::new();
        let rd = fs::read_dir(path)
            .map_err(|e| format!("failed reading watch dir {}: {e}", path.display()))?;
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Ok(m) = entry.metadata() {
                    let ns = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos());
                    entries.push(format!("{}:{}:{ns}", entry.file_name().to_string_lossy(), m.len()));
                }
            }
        }
        entries.sort();
        Ok((!entries.is_empty()).then(|| entries.join("|")))
    }

    fn check_changed(&self) -> Result<Option<UpdateCandidate>, String> {
        let cur = Self::snapshot(&self.path, self.target_bin.as_deref())?;
        let mut guard = self
            .last_stamp
            .lock()
            .map_err(|_| "dir watch state poisoned".to_string())?;
        if cur.is_some() && cur != *guard {
            let prev = guard.clone();
            *guard = cur.clone();
            let rev = cur.unwrap_or_default();
            return Ok(Some(UpdateCandidate {
                source: "dir_watch".into(),
                current_rev: prev,
                target_rev: rev,
                summary: Some(format!("Detected updated artifacts in {}", self.path.display())),
                metadata: json!({
                    "path": self.path,
                    "target_bin": self.target_bin,
                }),
            }));
        }
        Ok(None)
    }
}

impl UpdateDetector for DirWatchDetector {
    fn kind(&self) -> &'static str {
        "dir_watch"
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move { self.check_changed() })
    }

    fn detect(&self, stop: CancellationToken) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            if let Some(c) = self.check_changed()? {
                return Ok(Some(c));
            }
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<()>();
            let watch_root = if self.path.exists() {
                self.path.clone()
            } else {
                self.path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf()
            };
            let _watcher = RecommendedWatcher::new(
                move |res: notify::Result<Event>| {
                    if let Ok(ev) = res {
                        if !matches!(ev.kind, EventKind::Access(_)) {
                            let _ = ev_tx.send(());
                        }
                    }
                },
                notify::Config::default(),
            )
            .ok()
            .and_then(|mut w| {
                w.watch(&watch_root, RecursiveMode::NonRecursive).ok().map(|_| w)
            });

            loop {
                tokio::select! {
                    _ = stop.cancelled() => return Ok(None),
                    _ = ev_rx.recv() => {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        if let Some(c) = self.check_changed()? {
                            return Ok(Some(c));
                        }
                    }
                    _ = tokio::time::sleep(self.poll_iv) => {
                        if let Some(c) = self.check_changed()? {
                            return Ok(Some(c));
                        }
                    }
                }
            }
        })
    }
}

pub struct IntervalDetector {
    pub poll_every: Duration,
    pub inner: Box<dyn UpdateDetector>,
    probed_once: AtomicBool,
}

impl IntervalDetector {
    pub fn new(poll_every: Duration, inner: Box<dyn UpdateDetector>) -> Self {
        Self {
            poll_every,
            inner,
            probed_once: AtomicBool::new(false),
        }
    }
}

impl UpdateDetector for IntervalDetector {
    fn kind(&self) -> &'static str {
        "timer"
    }

    fn channel(&self) -> &'static str {
        self.inner.channel()
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        self.inner.probe()
    }

    fn detect(&self, stop: CancellationToken) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let step = self.poll_every.max(Duration::from_secs(1));
            let first = !self.probed_once.swap(true, Ordering::SeqCst);
            let start = if first {
                tokio::time::Instant::now()
            } else {
                tokio::time::Instant::now() + step
            };
            let mut iv = tokio::time::interval_at(start, step);
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return Ok(None),
                    _ = iv.tick() => {
                        if let Some(cand) = self.inner.probe().await? {
                            return Ok(Some(cand));
                        }
                    }
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Built-in OSS Updater implementations
// ---------------------------------------------------------------------------

pub struct SourceBuildUpdater {
    pub argv: Vec<String>,
    pub workdir: Option<PathBuf>,
    pub lock_file: Option<PathBuf>,
    pub stamp_file: Option<PathBuf>,
    pub reload_target: Option<PathBuf>,
    pub timeout: Duration,
}

impl Updater for SourceBuildUpdater {
    fn kind(&self) -> &'static str {
        "source_build"
    }

    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        Box::pin(async move {
            let _lock = match self.lock_file.as_deref() {
                Some(p) => Some(
                    acquire_head_sync_lock_async(
                        p,
                        "impromptu-source-build",
                        Duration::from_secs(DEFAULT_SYNC_LOCK_TIMEOUT_SECS),
                    )
                    .await?,
                ),
                None => None,
            };
            let (code, _) =
                run_command_streaming(&self.argv, self.workdir.as_deref(), self.timeout, Some(&log_tx))
                    .await?;
            if code != 0 {
                return Err(format!("source build exited with status {code}"));
            }
            if let Some(stamp) = self.stamp_file.clone() {
                let rev = candidate.target_rev.clone();
                tokio::task::spawn_blocking(move || write_rev_stamp(&stamp, &rev))
                    .await
                    .map_err(|e| format!("stamp task failed: {e}"))??;
            }
            Ok(UpdateOutcome::Applied {
                new_rev: candidate.target_rev.clone(),
                reload_target: self.reload_target.clone(),
                restart_needed: true,
            })
        })
    }
}

pub struct PrecompiledBinaryUpdater {
    pub source_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub binaries: Vec<String>,
    pub lock_file: Option<PathBuf>,
    pub stamp_file: Option<PathBuf>,
    pub reload_target: Option<PathBuf>,
}

impl Updater for PrecompiledBinaryUpdater {
    fn kind(&self) -> &'static str {
        "precompiled_binary"
    }

    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        Box::pin(async move {
            let _lock = match self.lock_file.as_deref() {
                Some(p) => Some(
                    acquire_head_sync_lock_async(
                        p,
                        "impromptu-precompiled-swap",
                        Duration::from_secs(DEFAULT_SYNC_LOCK_TIMEOUT_SECS),
                    )
                    .await?,
                ),
                None => None,
            };
            let src_dir = self.source_dir.clone();
            let bin_dir = self.bin_dir.clone();
            let configured_bins = self.binaries.clone();
            let stamp_file = self.stamp_file.clone();
            let target_rev = candidate.target_rev.clone();
            let swapped = tokio::task::spawn_blocking(move || -> Result<Vec<super::SwappedBinary>, String> {
                let names = if configured_bins.is_empty() {
                    discover_executables_in(&src_dir)?
                } else {
                    configured_bins
                };
                if names.is_empty() {
                    return Err(format!("no executables found in {}", src_dir.display()));
                }
                let swapped = atomic_swap_binaries(&src_dir, &bin_dir, &names, false)?;
                if let Some(stamp) = stamp_file.as_deref() {
                    write_rev_stamp(stamp, &target_rev)?;
                }
                Ok(swapped)
            })
            .await
            .map_err(|e| format!("precompiled binary swap task failed: {e}"))??;
            let _ = log_tx.send(format!(
                "atomically swapped {} binary(ies) into {}",
                swapped.len(),
                self.bin_dir.display()
            ));
            let reload_target = self
                .reload_target
                .clone()
                .or_else(|| swapped.first().map(|s| s.dst.clone()));
            Ok(UpdateOutcome::Applied {
                new_rev: candidate.target_rev.clone(),
                reload_target,
                restart_needed: true,
            })
        })
    }
}

pub struct NoopUpdater;

impl Updater for NoopUpdater {
    fn kind(&self) -> &'static str {
        "noop"
    }

    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        _log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        Box::pin(async move {
            let reload_target = candidate
                .metadata
                .get("target_bin")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            Ok(UpdateOutcome::Applied {
                new_rev: candidate.target_rev.clone(),
                reload_target,
                restart_needed: true,
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Built-in OSS Autoreloader implementations
// ---------------------------------------------------------------------------

pub struct ExecAutoreloader {
    pub target: Option<PathBuf>,
    pub args: Vec<String>,
    pub state_url: Option<String>,
    pub auth_token_file: Option<PathBuf>,
}

impl Autoreloader for ExecAutoreloader {
    fn kind(&self) -> &'static str {
        "exec"
    }

    fn is_busy(&self) -> UpdateFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            match self.state_url.as_deref() {
                Some(u) => probe_busy_live_agents(u, self.auth_token_file.as_deref()).await,
                None => Ok(Vec::new()),
            }
        })
    }

    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let UpdateOutcome::Applied {
                reload_target,
                restart_needed: true,
                ..
            } = outcome
            else {
                return Ok(());
            };
            let exe = self
                .target
                .clone()
                .or_else(|| reload_target.clone())
                .or_else(|| std::env::current_exe().ok())
                .ok_or_else(|| "cannot resolve executable for exec reload".to_string())?;
            ensure_executable_file(&exe)?;
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                let mut cmd = std::process::Command::new(&exe);
                if self.args.is_empty() {
                    cmd.args(std::env::args_os().skip(1));
                } else {
                    cmd.args(&self.args);
                }
                let err = cmd.exec();
                Err(format!("failed to exec {}: {err}", exe.display()))
            }
            #[cfg(not(unix))]
            {
                Err("exec reload is only supported on Unix".into())
            }
        })
    }
}

pub struct SystemdAutoreloader {
    pub unit: String,
    pub readyz_url: Option<String>,
    pub state_url: Option<String>,
    pub auth_token_file: Option<PathBuf>,
    pub timeout: Duration,
}

impl Autoreloader for SystemdAutoreloader {
    fn kind(&self) -> &'static str {
        "systemd"
    }

    fn is_busy(&self) -> UpdateFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            match self.state_url.as_deref() {
                Some(u) => probe_busy_live_agents(u, self.auth_token_file.as_deref()).await,
                None => Ok(Vec::new()),
            }
        })
    }

    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if !matches!(outcome, UpdateOutcome::Applied { restart_needed: true, .. }) {
                return Ok(());
            }
            let tok = resolve_auth_token(self.auth_token_file.as_deref())?;
            let prev_boot = match self.readyz_url.as_deref() {
                Some(u) => wait_for_readyz(u, Duration::from_secs(2), None, tok.as_deref())
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };
            let argv = vec![
                "systemctl".into(),
                "--user".into(),
                "restart".into(),
                self.unit.clone(),
            ];
            let (code, out) = run_command_streaming(&argv, None, self.timeout, None).await?;
            if code != 0 {
                return Err(format!("systemctl --user restart {} failed ({code}): {}", self.unit, out.trim()));
            }
            if let Some(u) = self.readyz_url.as_deref() {
                let _ = wait_for_readyz(u, self.timeout, prev_boot.as_deref(), tok.as_deref()).await?;
            }
            Ok(())
        })
    }
}

pub struct CommandAutoreloader {
    pub argv: Vec<String>,
    pub timeout: Duration,
}

impl Autoreloader for CommandAutoreloader {
    fn kind(&self) -> &'static str {
        "command"
    }

    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if !matches!(outcome, UpdateOutcome::Applied { restart_needed: true, .. }) {
                return Ok(());
            }
            let (code, out) = run_command_streaming(&self.argv, None, self.timeout, None).await?;
            if code != 0 {
                return Err(format!("autoreload command exited {code}: {}", out.trim()));
            }
            Ok(())
        })
    }
}

pub struct NoopAutoreloader;

impl Autoreloader for NoopAutoreloader {
    fn kind(&self) -> &'static str {
        "noop"
    }

    fn reload<'a>(&'a self, _outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}


fn write_rev_stamp(stamp_file: &Path, rev: &str) -> Result<(), String> {
    if let Some(parent) = stamp_file.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating stamp dir {}: {e}", parent.display()))?;
    }
    let tmp = stamp_file.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, format!("{rev}\n"))
        .map_err(|e| format!("failed writing {}: {e}", tmp.display()))?;
    fs::rename(&tmp, stamp_file)
        .map_err(|e| format!("failed updating {}: {e}", stamp_file.display()))
}

fn discover_executables_in(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = BTreeSet::new();
    let rd = fs::read_dir(dir)
        .map_err(|e| format!("failed reading {}: {e}", dir.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() && ensure_executable_file(&p).is_ok() {
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                names.insert(name.to_string());
            }
        }
    }
    Ok(names.into_iter().collect())
}

//! File-lock-serialized, crash-safe pre-warmed `@HEAD` workspace pool for fast flywheel tasks.
//!
//! Keeps up to `capacity` clean isolated workspaces synced to `@HEAD` (via `git worktree`,
//! `jj workspace`, or custom `[plugins.flywheel.workspace]` command hooks) so flywheel-scoped
//! tasks can reuse a ready `workspace_path` immediately without touching Lane 1/Lane 2 workspaces
//! or shared dev-stage locks. Dirty slots are quarantined (never handed out, and preserved on disk
//! when `preserve_dirty` is `true`).

use crate::config::{sanitize_slug, FlywheelConfig, WorkspaceFlywheelConfig, WorkspaceMode};
use crate::diff_stat::{detect_vcs, format_output_tail, run_bounded_output, VcsKind};
use crate::lkg::write_atomic_bytes;
use impromptu_core::child::scrub_std_child_env;
use impromptu_store::Node;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PREWARM_POOL_DIR_NAME: &str = ".prewarm";
pub const PREWARM_STATE_FILENAME: &str = ".prewarm_pool.json";
pub const PREWARM_LOCK_FILENAME: &str = ".prewarm.lock";
pub const PREWARM_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_PREWARM_TTL_SECS: u64 = 3_600;
pub const MAX_PREWARM_POOL_SIZE: u32 = 16;
pub const DEFAULT_PREWARM_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_QUARANTINED_SLOTS: usize = 32;
const DEFAULT_VCS_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_VCS_STDOUT_BYTES: usize = 256 * 1024;
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Resolves the configured pre-warmed workspace pool root, if enabled or explicitly configured.
pub fn resolve_prewarm_pool_root(ws: &WorkspaceFlywheelConfig) -> Option<PathBuf> {
    if ws.mode == WorkspaceMode::None {
        return None;
    }
    if let Some(explicit) = ws.prewarm_root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    if ws.prewarm_pool_size == 0 {
        return None;
    }
    ws.root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|r| PathBuf::from(r).join(PREWARM_POOL_DIR_NAME))
}

/// Returns `true` when `candidate` equals or resides inside the configured pre-warmed pool root.
pub fn is_prewarm_managed_path(ws: &WorkspaceFlywheelConfig, candidate: &Path) -> bool {
    let Some(pool_root) = resolve_prewarm_pool_root(ws) else {
        return false;
    };
    if candidate == pool_root || candidate.starts_with(&pool_root) {
        return true;
    }
    if let (Ok(cp), Ok(cc)) = (fs::canonicalize(&pool_root), fs::canonicalize(candidate)) {
        return cc == cp || cc.starts_with(&cp);
    }
    false
}

/// Configuration for [`PrewarmedWorkspacePool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrewarmPoolConfig {
    pub pool_root: PathBuf,
    pub capacity: usize,
    pub ttl_secs: u64,
    pub preserve_dirty: bool,
    pub lock_timeout: Duration,
}

impl PrewarmPoolConfig {
    pub fn from_flywheel(cfg: &FlywheelConfig) -> Option<Self> {
        if !cfg.enabled || cfg.workspace.prewarm_pool_size == 0 {
            return None;
        }
        let pool_root = resolve_prewarm_pool_root(&cfg.workspace)?;
        Some(Self {
            pool_root,
            capacity: cfg.workspace.prewarm_pool_size as usize,
            ttl_secs: cfg.workspace.prewarm_ttl_secs.max(1),
            preserve_dirty: cfg.cleanup.preserve_dirty,
            lock_timeout: DEFAULT_PREWARM_LOCK_TIMEOUT,
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.pool_root.as_os_str().is_empty() || !self.pool_root.is_absolute() {
            return Err(format!(
                "prewarm pool_root must be a non-empty absolute path (got '{}')",
                self.pool_root.display()
            ));
        }
        if self.capacity > MAX_PREWARM_POOL_SIZE as usize {
            return Err(format!(
                "prewarm capacity {} exceeds max {MAX_PREWARM_POOL_SIZE}",
                self.capacity
            ));
        }
        if self.ttl_secs == 0 {
            return Err("prewarm ttl_secs must be >= 1".to_string());
        }
        Ok(())
    }

    fn ttl_ms(&self) -> i64 {
        i64::try_from(self.ttl_secs.saturating_mul(1_000)).unwrap_or(i64::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrewarmSlotState {
    Ready,
    Leased,
    Quarantined,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrewarmSlot {
    pub slot_id: String,
    pub path: PathBuf,
    pub head_rev: String,
    pub state: PrewarmSlotState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leased_to: Option<String>,
    pub warmed_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leased_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine_reason: Option<String>,
}

impl PrewarmSlot {
    fn is_expired(&self, now_ms: i64, ttl_ms: i64) -> bool {
        now_ms.saturating_sub(self.warmed_at_ms) >= ttl_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PrewarmState {
    schema_version: u32,
    next_seq: u64,
    slots: Vec<PrewarmSlot>,
}

impl Default for PrewarmState {
    fn default() -> Self {
        Self { schema_version: PREWARM_SCHEMA_VERSION, next_seq: 1, slots: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrewarmStatus {
    pub pool_root: PathBuf,
    pub capacity: usize,
    pub ready: usize,
    pub leased: usize,
    pub quarantined: usize,
    pub slots: Vec<PrewarmSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrewarmLease {
    pub slot_id: String,
    pub task_id: String,
    pub path: PathBuf,
    pub head_rev: String,
    pub reused: bool,
    pub refreshed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrewarmWarmReport {
    pub head_rev: String,
    pub created: Vec<String>,
    pub refreshed: Vec<String>,
    pub invalidated: Vec<String>,
    pub quarantined: Vec<String>,
    pub ready_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrewarmInvalidateReport {
    pub head_rev: String,
    pub invalidated: Vec<String>,
    pub quarantined: Vec<String>,
    pub retained_ready: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum PrewarmReleaseOutcome {
    NotFound,
    Recycled { slot_id: String, head_rev: String },
    Quarantined { slot_id: String, reason: String },
    Removed { slot_id: String, reason: String },
}

/// Workspace lifecycle backend consumed by [`PrewarmedWorkspacePool`].
pub trait PrewarmWorkspaceOps: Send + Sync {
    /// Returns the current opaque committed `@HEAD` revision string.
    fn head_rev(&self) -> Result<String, String>;
    /// Creates a clean isolated workspace for `slot_id` at `path` synced to `head_rev` and returns
    /// the usable repository directory path (must remain strictly inside `pool_root`).
    fn create(&self, slot_id: &str, path: &Path, head_rev: &str) -> Result<PathBuf, String>;
    /// Returns `Ok(true)` iff `path` has zero uncommitted or untracked changes.
    fn is_clean(&self, slot_id: &str, path: &Path) -> Result<bool, String>;
    /// Resets/syncs an already-verified-clean workspace at `path` to `head_rev`.
    fn sync_to_head(&self, slot_id: &str, path: &Path, head_rev: &str) -> Result<(), String>;
    /// Removes a workspace directory and any VCS worktree registration.
    fn remove(&self, slot_id: &str, path: &Path) -> Result<(), String>;
}

/// Portable OSS [`PrewarmWorkspaceOps`] backed by `git worktree`, `jj workspace`, or custom
/// `[plugins.flywheel.workspace]` command hooks.
#[derive(Debug, Clone)]
pub struct VcsPrewarmOps {
    pub repo_root: PathBuf,
    pub create_cmd: Option<Vec<String>>,
    pub status_cmd: Option<Vec<String>>,
    pub sync_cmd: Option<Vec<String>>,
    pub remove_cmd: Option<Vec<String>>,
    pub head_rev_override: Option<String>,
    pub timeout: Duration,
}

impl VcsPrewarmOps {
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
            create_cmd: None,
            status_cmd: None,
            sync_cmd: None,
            remove_cmd: None,
            head_rev_override: None,
            timeout: DEFAULT_VCS_TIMEOUT,
        }
    }

    pub fn from_config(repo_root: impl Into<PathBuf>, ws: &WorkspaceFlywheelConfig) -> Self {
        Self {
            repo_root: repo_root.into(),
            create_cmd: ws.create_cmd.clone(),
            status_cmd: ws.status_cmd.clone(),
            sync_cmd: ws.sync_cmd.clone(),
            remove_cmd: ws.remove_cmd.clone(),
            head_rev_override: None,
            timeout: DEFAULT_VCS_TIMEOUT,
        }
    }

    fn run_hook(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        slot_id: &str,
        ws_path: &Path,
        head_rev: Option<&str>,
        label: &str,
    ) -> Result<String, String> {
        let Some((prog, args)) = argv.split_first() else {
            return Err(format!("{label} is empty"));
        };
        let mut cmd = Command::new(prog);
        cmd.args(args);
        scrub_std_child_env(&mut cmd, &[]);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.env("FLYWHEEL_TASK_ID", slot_id)
            .env("FLYWHEEL_SLOT_ID", slot_id)
            .env("FLYWHEEL_WORKSPACE_PATH", ws_path)
            .env("FLYWHEEL_REPO_ROOT", &self.repo_root);
        if let Some(rev) = head_rev {
            cmd.env("FLYWHEEL_HEAD_REV", rev);
        }
        let out = run_bounded_output(cmd, label, self.timeout, MAX_VCS_STDOUT_BYTES)?;
        if !out.status.success() {
            let tail = format_output_tail(&out.stdout, &out.stderr, 512);
            return Err(format!("{label} failed ({}): {tail}", out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn run_vcs(&self, prog: &str, args: &[&str], cwd: &Path, label: &str) -> Result<String, String> {
        let mut cmd = Command::new(prog);
        cmd.args(args).current_dir(cwd);
        scrub_std_child_env(&mut cmd, &[]);
        let out = run_bounded_output(cmd, label, self.timeout, MAX_VCS_STDOUT_BYTES)?;
        if !out.status.success() {
            let tail = format_output_tail(&out.stdout, &out.stderr, 512);
            return Err(format!("{label} failed ({}): {tail}", out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// Reads the current committed `@HEAD` revision from a `git` or `jj` repository root.
pub fn read_vcs_head_rev(repo_root: &Path, timeout: Duration) -> Result<String, String> {
    let (kind, vcs_root) = detect_vcs(repo_root)?;
    let mut cmd = match kind {
        VcsKind::Git => {
            let mut c = Command::new("git");
            c.args(["rev-parse", "--verify", "HEAD"]).current_dir(&vcs_root);
            c
        }
        VcsKind::Jj => {
            let mut c = Command::new("jj");
            c.args(["--no-pager", "--color=never", "log", "-r", "@-", "--no-graph", "-T", "commit_id"])
                .current_dir(&vcs_root);
            c
        }
        VcsKind::Auto => return Err("detect_vcs returned unresolved Auto".to_string()),
    };
    scrub_std_child_env(&mut cmd, &[]);
    let out = run_bounded_output(cmd, "vcs head_rev", timeout, 4096)?;
    if !out.status.success() {
        let tail = format_output_tail(&out.stdout, &out.stderr, 512);
        return Err(format!("failed reading VCS HEAD in {}: {tail}", repo_root.display()));
    }
    let rev = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if rev.is_empty() {
        return Err(format!("empty VCS HEAD revision in {}", repo_root.display()));
    }
    Ok(rev)
}

impl PrewarmWorkspaceOps for VcsPrewarmOps {
    fn head_rev(&self) -> Result<String, String> {
        if let Some(ref rev) = self.head_rev_override {
            let tr = rev.trim();
            if !tr.is_empty() {
                return Ok(tr.to_string());
            }
        }
        read_vcs_head_rev(&self.repo_root, self.timeout)
    }

    fn create(&self, slot_id: &str, path: &Path, head_rev: &str) -> Result<PathBuf, String> {
        if let Some(ref argv) = self.create_cmd {
            let stdout =
                self.run_hook(argv, Some(&self.repo_root), slot_id, path, Some(head_rev), "prewarm.create_cmd")?;
            let reported = stdout.lines().rev().map(str::trim).find(|l| !l.is_empty());
            if let Some(line) = reported {
                let cand = PathBuf::from(line);
                if cand.is_absolute() && cand.is_dir() {
                    return Ok(cand);
                }
            }
            return Ok(path.to_path_buf());
        }
        let (kind, vcs_root) = detect_vcs(&self.repo_root)?;
        let path_s = path.to_str().ok_or_else(|| format!("non-UTF-8 slot path: {}", path.display()))?;
        match kind {
            VcsKind::Git => {
                self.run_vcs(
                    "git",
                    &["worktree", "add", "--detach", path_s, head_rev],
                    &vcs_root,
                    "git worktree add",
                )?;
            }
            VcsKind::Jj => {
                self.run_vcs(
                    "jj",
                    &["--no-pager", "--color=never", "workspace", "add", "--name", slot_id, "--revision", head_rev, path_s],
                    &vcs_root,
                    "jj workspace add",
                )?;
            }
            VcsKind::Auto => return Err("detect_vcs returned unresolved Auto".to_string()),
        }
        Ok(path.to_path_buf())
    }

    fn is_clean(&self, slot_id: &str, path: &Path) -> Result<bool, String> {
        if let Some(ref argv) = self.status_cmd {
            let out = self.run_hook(argv, Some(path), slot_id, path, None, "prewarm.status_cmd")?;
            return Ok(out.trim().is_empty());
        }
        let (kind, _) = detect_vcs(path)?;
        let out = match kind {
            VcsKind::Git => self.run_vcs("git", &["status", "--porcelain"], path, "git status")?,
            VcsKind::Jj => self.run_vcs(
                "jj",
                &["--no-pager", "--color=never", "diff", "--summary"],
                path,
                "jj diff --summary",
            )?,
            VcsKind::Auto => return Err("detect_vcs returned unresolved Auto".to_string()),
        };
        Ok(out.trim().is_empty())
    }

    fn sync_to_head(&self, slot_id: &str, path: &Path, head_rev: &str) -> Result<(), String> {
        if let Some(ref argv) = self.sync_cmd {
            self.run_hook(argv, Some(path), slot_id, path, Some(head_rev), "prewarm.sync_cmd")?;
            return Ok(());
        }
        let (kind, _) = detect_vcs(path)?;
        match kind {
            VcsKind::Git => {
                self.run_vcs("git", &["checkout", "--detach", head_rev], path, "git checkout")?;
            }
            VcsKind::Jj => {
                self.run_vcs(
                    "jj",
                    &["--no-pager", "--color=never", "new", head_rev],
                    path,
                    "jj new",
                )?;
            }
            VcsKind::Auto => return Err("detect_vcs returned unresolved Auto".to_string()),
        }
        Ok(())
    }

    fn remove(&self, slot_id: &str, path: &Path) -> Result<(), String> {
        if let Some(ref argv) = self.remove_cmd {
            self.run_hook(argv, None, slot_id, path, None, "prewarm.remove_cmd")?;
            return Ok(());
        }
        if let Ok((kind, vcs_root)) = detect_vcs(&self.repo_root) {
            match kind {
                VcsKind::Git => {
                    if let Some(ps) = path.to_str() {
                        let _ = self.run_vcs("git", &["worktree", "remove", ps], &vcs_root, "git worktree remove");
                    }
                }
                VcsKind::Jj => {
                    let _ = self.run_vcs(
                        "jj",
                        &["--no-pager", "--color=never", "workspace", "forget", slot_id],
                        &vcs_root,
                        "jj workspace forget",
                    );
                }
                VcsKind::Auto => {}
            }
        }
        if path.exists() {
            fs::remove_dir_all(path)
                .map_err(|e| format!("failed removing prewarm slot {}: {e}", path.display()))?;
        }
        Ok(())
    }
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn is_confined_real_dir(canon_root: &Path, path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    let Ok(canon) = fs::canonicalize(path) else {
        return false;
    };
    canon != canon_root && canon.starts_with(canon_root)
}

fn validate_head_rev(raw: &str) -> Result<String, String> {
    let tr = raw.trim();
    if tr.is_empty() || tr.len() > 128 || tr.contains(['\0', '\n', '\r']) {
        return Err(format!("invalid prewarm head_rev '{raw}'"));
    }
    Ok(tr.to_string())
}

/// Manages a bounded pool of pre-warmed `@HEAD` workspaces under `config.pool_root`.
#[derive(Debug, Clone)]
pub struct PrewarmedWorkspacePool {
    config: PrewarmPoolConfig,
}

impl PrewarmedWorkspacePool {
    pub fn new(config: PrewarmPoolConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self { config })
    }

    pub fn config(&self) -> &PrewarmPoolConfig {
        &self.config
    }

    pub fn state_path(&self) -> PathBuf {
        self.config.pool_root.join(PREWARM_STATE_FILENAME)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.config.pool_root.join(PREWARM_LOCK_FILENAME)
    }

    fn acquire_lock(&self) -> Result<(Flock<File>, PathBuf), String> {
        fs::create_dir_all(&self.config.pool_root).map_err(|e| {
            format!("failed creating prewarm pool root {}: {e}", self.config.pool_root.display())
        })?;
        let canon_root = fs::canonicalize(&self.config.pool_root).map_err(|e| {
            format!("failed canonicalizing {}: {e}", self.config.pool_root.display())
        })?;
        let lock_path = canon_root.join(PREWARM_LOCK_FILENAME);
        let deadline = Instant::now() + self.config.lock_timeout;
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("failed opening prewarm lock {}: {e}", lock_path.display()))?;
        loop {
            match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
                Ok(guard) => return Ok((guard, canon_root)),
                Err((returned, Errno::EWOULDBLOCK)) => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "prewarm pool lock busy at {} after {:?}",
                            lock_path.display(),
                            self.config.lock_timeout
                        ));
                    }
                    file = returned;
                    std::thread::sleep(LOCK_POLL_INTERVAL);
                }
                Err((_, errno)) => {
                    return Err(format!("failed locking {}: {errno}", lock_path.display()));
                }
            }
        }
    }

    fn load_state(&self, root: &Path) -> Result<PrewarmState, String> {
        let path = root.join(PREWARM_STATE_FILENAME);
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(PrewarmState::default()),
            Err(e) => return Err(format!("failed reading {}: {e}", path.display())),
        };
        let state: PrewarmState = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid prewarm pool state {}: {e}", path.display()))?;
        if state.schema_version != PREWARM_SCHEMA_VERSION {
            return Err(format!(
                "unsupported prewarm pool schema_version={} in {} (expected {PREWARM_SCHEMA_VERSION})",
                state.schema_version,
                path.display()
            ));
        }
        Ok(state)
    }

    fn save_state(&self, root: &Path, state: &PrewarmState) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(state)
            .map_err(|e| format!("failed serializing prewarm pool state: {e}"))?;
        write_atomic_bytes(&root.join(PREWARM_STATE_FILENAME), &bytes, "prewarm")
    }

    fn handle_unclean_slot(
        &self,
        mut slot: PrewarmSlot,
        reason: String,
        ops: &dyn PrewarmWorkspaceOps,
        quarantined: &mut Vec<String>,
        invalidated: &mut Vec<String>,
    ) -> Option<PrewarmSlot> {
        if self.config.preserve_dirty {
            slot.state = PrewarmSlotState::Quarantined;
            slot.leased_to = None;
            slot.leased_at_ms = None;
            slot.quarantine_reason = Some(reason);
            quarantined.push(slot.slot_id.clone());
            Some(slot)
        } else {
            let _ = ops.remove(&slot.slot_id, &slot.path);
            invalidated.push(slot.slot_id);
            None
        }
    }

    /// Returns a snapshot of the pool without creating directories when absent.
    pub fn status(&self) -> Result<PrewarmStatus, String> {
        if !self.config.pool_root.exists() {
            return Ok(PrewarmStatus {
                pool_root: self.config.pool_root.clone(),
                capacity: self.config.capacity,
                ready: 0,
                leased: 0,
                quarantined: 0,
                slots: Vec::new(),
            });
        }
        let (_lock, canon_root) = self.acquire_lock()?;
        let state = self.load_state(&canon_root)?;
        let ready = state.slots.iter().filter(|s| s.state == PrewarmSlotState::Ready).count();
        let leased = state.slots.iter().filter(|s| s.state == PrewarmSlotState::Leased).count();
        let quarantined =
            state.slots.iter().filter(|s| s.state == PrewarmSlotState::Quarantined).count();
        Ok(PrewarmStatus {
            pool_root: canon_root,
            capacity: self.config.capacity,
            ready,
            leased,
            quarantined,
            slots: state.slots,
        })
    }

    pub fn warm(&self, ops: &dyn PrewarmWorkspaceOps) -> Result<PrewarmWarmReport, String> {
        self.warm_at(ops, now_epoch_ms())
    }

    /// Validates, refreshes, and replenishes `Ready` slots at current `@HEAD` up to `capacity`
    /// (`Ready + Leased <= capacity`). Never touches `Leased` slots.
    pub fn warm_at(
        &self,
        ops: &dyn PrewarmWorkspaceOps,
        now_ms: i64,
    ) -> Result<PrewarmWarmReport, String> {
        let head_rev = validate_head_rev(&ops.head_rev()?)?;
        let (_lock, canon_root) = self.acquire_lock()?;
        let mut state = self.load_state(&canon_root)?;
        let ttl_ms = self.config.ttl_ms();
        let mut report = PrewarmWarmReport { head_rev: head_rev.clone(), ..Default::default() };
        let mut kept = Vec::with_capacity(state.slots.len());

        for mut slot in state.slots.drain(..) {
            if slot.state != PrewarmSlotState::Ready {
                kept.push(slot);
                continue;
            }
            if !is_confined_real_dir(&canon_root, &slot.path) {
                report.invalidated.push(slot.slot_id);
                continue;
            }
            match ops.is_clean(&slot.slot_id, &slot.path) {
                Ok(true) => {}
                Ok(false) => {
                    if let Some(q) = self.handle_unclean_slot(
                        slot,
                        "dirty_workspace".to_string(),
                        ops,
                        &mut report.quarantined,
                        &mut report.invalidated,
                    ) {
                        kept.push(q);
                    }
                    continue;
                }
                Err(e) => {
                    if let Some(q) = self.handle_unclean_slot(
                        slot,
                        format!("clean_check_failed: {e}"),
                        ops,
                        &mut report.quarantined,
                        &mut report.invalidated,
                    ) {
                        kept.push(q);
                    }
                    continue;
                }
            }
            if slot.head_rev != head_rev || slot.is_expired(now_ms, ttl_ms) {
                if ops.sync_to_head(&slot.slot_id, &slot.path, &head_rev).is_ok()
                    && ops.is_clean(&slot.slot_id, &slot.path).unwrap_or(false)
                {
                    slot.head_rev = head_rev.clone();
                    slot.warmed_at_ms = now_ms;
                    report.refreshed.push(slot.slot_id.clone());
                    kept.push(slot);
                } else if !ops.is_clean(&slot.slot_id, &slot.path).unwrap_or(false) {
                    if let Some(q) = self.handle_unclean_slot(
                        slot,
                        "sync_left_dirty".to_string(),
                        ops,
                        &mut report.quarantined,
                        &mut report.invalidated,
                    ) {
                        kept.push(q);
                    }
                } else {
                    let _ = ops.remove(&slot.slot_id, &slot.path);
                    report.invalidated.push(slot.slot_id);
                }
            } else {
                kept.push(slot);
            }
        }
        state.slots = kept;

        let quarantined_count =
            state.slots.iter().filter(|s| s.state == PrewarmSlotState::Quarantined).count();
        let mut active_count = state
            .slots
            .iter()
            .filter(|s| matches!(s.state, PrewarmSlotState::Ready | PrewarmSlotState::Leased))
            .count();
        while active_count < self.config.capacity && quarantined_count < MAX_QUARANTINED_SLOTS {
            let slot_id = format!("warm-{}", state.next_seq);
            state.next_seq = state.next_seq.saturating_add(1);
            let target = canon_root.join(&slot_id);
            if target.exists() {
                continue;
            }
            let created_path = ops.create(&slot_id, &target, &head_rev)?;
            if !is_confined_real_dir(&canon_root, &created_path) {
                let _ = ops.remove(&slot_id, &target);
                return Err(format!(
                    "prewarm slot '{slot_id}' path '{}' is missing, symlinked, or outside pool root '{}'",
                    created_path.display(),
                    canon_root.display()
                ));
            }
            let canon_slot = fs::canonicalize(&created_path).map_err(|e| e.to_string())?;
            state.slots.push(PrewarmSlot {
                slot_id: slot_id.clone(),
                path: canon_slot,
                head_rev: head_rev.clone(),
                state: PrewarmSlotState::Ready,
                leased_to: None,
                warmed_at_ms: now_ms,
                leased_at_ms: None,
                quarantine_reason: None,
            });
            report.created.push(slot_id);
            active_count += 1;
        }

        report.ready_count =
            state.slots.iter().filter(|s| s.state == PrewarmSlotState::Ready).count();
        self.save_state(&canon_root, &state)?;
        Ok(report)
    }

    /// Scope-gated acquire: returns `Ok(None)` without touching disk for non-flywheel tasks.
    pub fn acquire_for_task(
        &self,
        cfg: &FlywheelConfig,
        task: &Node,
        ops: &dyn PrewarmWorkspaceOps,
        allow_refresh: bool,
    ) -> Result<Option<PrewarmLease>, String> {
        if !cfg.is_task_in_scope(&task.tags, &task.body) {
            return Ok(None);
        }
        self.acquire_at(&task.id, ops, now_epoch_ms(), None, allow_refresh)
    }

    pub fn acquire(
        &self,
        task_id: &str,
        ops: &dyn PrewarmWorkspaceOps,
        allow_refresh: bool,
    ) -> Result<Option<PrewarmLease>, String> {
        self.acquire_at(task_id, ops, now_epoch_ms(), None, allow_refresh)
    }

    /// Leases a verified-clean `Ready` workspace matching `head_rev` (preferring an exact,
    /// non-expired slot; refreshing a stale/expired clean slot only when `allow_refresh` is `true`,
    /// otherwise invalidating it). Returns `Ok(None)` if no eligible slot is available.
    pub fn acquire_at(
        &self,
        task_id: &str,
        ops: &dyn PrewarmWorkspaceOps,
        now_ms: i64,
        expected_head_rev: Option<&str>,
        allow_refresh: bool,
    ) -> Result<Option<PrewarmLease>, String> {
        let clean_task = sanitize_slug("task_id", task_id)?;
        let head_rev = match expected_head_rev {
            Some(r) => validate_head_rev(r)?,
            None => validate_head_rev(&ops.head_rev()?)?,
        };
        let (_lock, canon_root) = self.acquire_lock()?;
        let mut state = self.load_state(&canon_root)?;
        if let Some(existing) = state.slots.iter().find(|s| {
            s.state == PrewarmSlotState::Leased
                && s.leased_to.as_deref() == Some(clean_task)
                && is_confined_real_dir(&canon_root, &s.path)
        }) {
            return Ok(Some(PrewarmLease {
                slot_id: existing.slot_id.clone(),
                task_id: clean_task.to_string(),
                path: existing.path.clone(),
                head_rev: existing.head_rev.clone(),
                reused: true,
                refreshed: false,
            }));
        }

        let ttl_ms = self.config.ttl_ms();
        let mut quarantined = Vec::new();
        let mut invalidated = Vec::new();
        let mut kept = Vec::with_capacity(state.slots.len());
        let mut exact_idx: Option<usize> = None;
        let mut stale_indices: Vec<usize> = Vec::new();
        let mut dirty_state = false;

        for slot in state.slots.drain(..) {
            if slot.state != PrewarmSlotState::Ready || exact_idx.is_some() {
                kept.push(slot);
                continue;
            }
            if !is_confined_real_dir(&canon_root, &slot.path) {
                dirty_state = true;
                continue;
            }
            match ops.is_clean(&slot.slot_id, &slot.path) {
                Ok(true) => {}
                Ok(false) => {
                    dirty_state = true;
                    if let Some(q) = self.handle_unclean_slot(
                        slot,
                        "dirty_workspace".to_string(),
                        ops,
                        &mut quarantined,
                        &mut invalidated,
                    ) {
                        kept.push(q);
                    }
                    continue;
                }
                Err(e) => {
                    dirty_state = true;
                    if let Some(q) = self.handle_unclean_slot(
                        slot,
                        format!("clean_check_failed: {e}"),
                        ops,
                        &mut quarantined,
                        &mut invalidated,
                    ) {
                        kept.push(q);
                    }
                    continue;
                }
            }
            let idx = kept.len();
            if slot.head_rev == head_rev && !slot.is_expired(now_ms, ttl_ms) {
                exact_idx = Some(idx);
                kept.push(slot);
            } else if allow_refresh {
                stale_indices.push(idx);
                kept.push(slot);
            } else {
                dirty_state = true;
                let _ = ops.remove(&slot.slot_id, &slot.path);
            }
        }

        let mut lease = None;
        if let Some(idx) = exact_idx {
            let slot = &mut kept[idx];
            slot.state = PrewarmSlotState::Leased;
            slot.leased_to = Some(clean_task.to_string());
            slot.leased_at_ms = Some(now_ms);
            dirty_state = true;
            lease = Some(PrewarmLease {
                slot_id: slot.slot_id.clone(),
                task_id: clean_task.to_string(),
                path: slot.path.clone(),
                head_rev: slot.head_rev.clone(),
                reused: true,
                refreshed: false,
            });
        } else if allow_refresh {
            let mut drop_ids = Vec::new();
            for idx in stale_indices {
                let slot = &mut kept[idx];
                dirty_state = true;
                if ops.sync_to_head(&slot.slot_id, &slot.path, &head_rev).is_ok()
                    && ops.is_clean(&slot.slot_id, &slot.path).unwrap_or(false)
                {
                    slot.head_rev = head_rev.clone();
                    slot.warmed_at_ms = now_ms;
                    slot.state = PrewarmSlotState::Leased;
                    slot.leased_to = Some(clean_task.to_string());
                    slot.leased_at_ms = Some(now_ms);
                    lease = Some(PrewarmLease {
                        slot_id: slot.slot_id.clone(),
                        task_id: clean_task.to_string(),
                        path: slot.path.clone(),
                        head_rev: slot.head_rev.clone(),
                        reused: true,
                        refreshed: true,
                    });
                    break;
                } else if self.config.preserve_dirty
                    && !ops.is_clean(&slot.slot_id, &slot.path).unwrap_or(false)
                {
                    slot.state = PrewarmSlotState::Quarantined;
                    slot.quarantine_reason = Some("sync_left_dirty".to_string());
                } else {
                    let _ = ops.remove(&slot.slot_id, &slot.path);
                    drop_ids.push(slot.slot_id.clone());
                }
            }
            if !drop_ids.is_empty() {
                kept.retain(|s| !drop_ids.contains(&s.slot_id));
            }
        }

        state.slots = kept;
        if dirty_state {
            self.save_state(&canon_root, &state)?;
        }
        Ok(lease)
    }

    pub fn release(
        &self,
        task_id: &str,
        ops: &dyn PrewarmWorkspaceOps,
        head_rev: Option<&str>,
    ) -> Result<PrewarmReleaseOutcome, String> {
        self.release_at(task_id, ops, now_epoch_ms(), head_rev)
    }

    /// Releases a slot leased to `task_id`, recycling it to `Ready` iff clean and synced to
    /// `head_rev` (and within `capacity`), quarantining dirty slots when `preserve_dirty` is set.
    pub fn release_at(
        &self,
        task_id: &str,
        ops: &dyn PrewarmWorkspaceOps,
        now_ms: i64,
        head_rev: Option<&str>,
    ) -> Result<PrewarmReleaseOutcome, String> {
        let clean_task = sanitize_slug("task_id", task_id)?;
        if !self.config.pool_root.exists() {
            return Ok(PrewarmReleaseOutcome::NotFound);
        }
        let (_lock, canon_root) = self.acquire_lock()?;
        let mut state = self.load_state(&canon_root)?;
        let Some(pos) = state.slots.iter().position(|s| {
            s.state == PrewarmSlotState::Leased && s.leased_to.as_deref() == Some(clean_task)
        }) else {
            return Ok(PrewarmReleaseOutcome::NotFound);
        };
        let mut slot = state.slots.remove(pos);
        let slot_id = slot.slot_id.clone();

        if !is_confined_real_dir(&canon_root, &slot.path) {
            self.save_state(&canon_root, &state)?;
            return Ok(PrewarmReleaseOutcome::Removed {
                slot_id,
                reason: "missing_or_unconfined".to_string(),
            });
        }

        let clean_res = ops.is_clean(&slot_id, &slot.path);
        if !matches!(clean_res, Ok(true)) {
            let reason = match clean_res {
                Ok(false) => "dirty_workspace".to_string(),
                Err(e) => format!("clean_check_failed: {e}"),
                Ok(true) => unreachable!(),
            };
            let outcome = if self.config.preserve_dirty {
                slot.state = PrewarmSlotState::Quarantined;
                slot.leased_to = None;
                slot.leased_at_ms = None;
                slot.quarantine_reason = Some(reason.clone());
                state.slots.push(slot);
                PrewarmReleaseOutcome::Quarantined { slot_id, reason }
            } else {
                let _ = ops.remove(&slot_id, &slot.path);
                PrewarmReleaseOutcome::Removed { slot_id, reason }
            };
            self.save_state(&canon_root, &state)?;
            return Ok(outcome);
        }

        let active_count = state
            .slots
            .iter()
            .filter(|s| matches!(s.state, PrewarmSlotState::Ready | PrewarmSlotState::Leased))
            .count();
        if active_count >= self.config.capacity {
            let _ = ops.remove(&slot_id, &slot.path);
            self.save_state(&canon_root, &state)?;
            return Ok(PrewarmReleaseOutcome::Removed {
                slot_id,
                reason: "pool_at_capacity".to_string(),
            });
        }

        let target_rev = match head_rev {
            Some(r) => validate_head_rev(r)?,
            None => validate_head_rev(&ops.head_rev()?)?,
        };
        if let Err(e) = ops.sync_to_head(&slot_id, &slot.path, &target_rev) {
            let reason = format!("sync_failed: {e}");
            let outcome = if self.config.preserve_dirty
                && !ops.is_clean(&slot_id, &slot.path).unwrap_or(false)
            {
                slot.state = PrewarmSlotState::Quarantined;
                slot.leased_to = None;
                slot.leased_at_ms = None;
                slot.quarantine_reason = Some(reason.clone());
                state.slots.push(slot);
                PrewarmReleaseOutcome::Quarantined { slot_id, reason }
            } else {
                let _ = ops.remove(&slot_id, &slot.path);
                PrewarmReleaseOutcome::Removed { slot_id, reason }
            };
            self.save_state(&canon_root, &state)?;
            return Ok(outcome);
        }
        if !ops.is_clean(&slot_id, &slot.path).unwrap_or(false) {
            let reason = "sync_left_dirty".to_string();
            let outcome = if self.config.preserve_dirty {
                slot.state = PrewarmSlotState::Quarantined;
                slot.leased_to = None;
                slot.leased_at_ms = None;
                slot.quarantine_reason = Some(reason.clone());
                state.slots.push(slot);
                PrewarmReleaseOutcome::Quarantined { slot_id, reason }
            } else {
                let _ = ops.remove(&slot_id, &slot.path);
                PrewarmReleaseOutcome::Removed { slot_id, reason }
            };
            self.save_state(&canon_root, &state)?;
            return Ok(outcome);
        }
        slot.head_rev = target_rev.clone();
        slot.warmed_at_ms = now_ms;
        slot.state = PrewarmSlotState::Ready;
        slot.leased_to = None;
        slot.leased_at_ms = None;
        slot.quarantine_reason = None;
        state.slots.push(slot);
        self.save_state(&canon_root, &state)?;
        Ok(PrewarmReleaseOutcome::Recycled { slot_id, head_rev: target_rev })
    }

    pub fn invalidate_stale(
        &self,
        head_rev: &str,
        ops: &dyn PrewarmWorkspaceOps,
    ) -> Result<PrewarmInvalidateReport, String> {
        self.invalidate_stale_at(head_rev, now_epoch_ms(), ops)
    }

    /// Invalidates all `Ready` slots that are missing, dirty (quarantined when `preserve_dirty`),
    /// expired, or not pinned to `head_rev`. Never touches `Leased` slots.
    pub fn invalidate_stale_at(
        &self,
        head_rev: &str,
        now_ms: i64,
        ops: &dyn PrewarmWorkspaceOps,
    ) -> Result<PrewarmInvalidateReport, String> {
        let rev = validate_head_rev(head_rev)?;
        if !self.config.pool_root.exists() {
            return Ok(PrewarmInvalidateReport { head_rev: rev, ..Default::default() });
        }
        let (_lock, canon_root) = self.acquire_lock()?;
        let mut state = self.load_state(&canon_root)?;
        let ttl_ms = self.config.ttl_ms();
        let mut report = PrewarmInvalidateReport { head_rev: rev.clone(), ..Default::default() };
        let mut kept = Vec::with_capacity(state.slots.len());

        for slot in state.slots.drain(..) {
            if slot.state != PrewarmSlotState::Ready {
                kept.push(slot);
                continue;
            }
            if !is_confined_real_dir(&canon_root, &slot.path) {
                report.invalidated.push(slot.slot_id);
                continue;
            }
            match ops.is_clean(&slot.slot_id, &slot.path) {
                Ok(true) => {}
                Ok(false) => {
                    if let Some(q) = self.handle_unclean_slot(
                        slot,
                        "dirty_workspace".to_string(),
                        ops,
                        &mut report.quarantined,
                        &mut report.invalidated,
                    ) {
                        kept.push(q);
                    }
                    continue;
                }
                Err(e) => {
                    if let Some(q) = self.handle_unclean_slot(
                        slot,
                        format!("clean_check_failed: {e}"),
                        ops,
                        &mut report.quarantined,
                        &mut report.invalidated,
                    ) {
                        kept.push(q);
                    }
                    continue;
                }
            }
            if slot.head_rev != rev || slot.is_expired(now_ms, ttl_ms) {
                let _ = ops.remove(&slot.slot_id, &slot.path);
                report.invalidated.push(slot.slot_id);
            } else {
                report.retained_ready.push(slot.slot_id.clone());
                kept.push(slot);
            }
        }
        state.slots = kept;
        if !report.invalidated.is_empty() || !report.quarantined.is_empty() {
            self.save_state(&canon_root, &state)?;
        }
        Ok(report)
    }
}

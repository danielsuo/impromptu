//! Portable dev-stage lease (`dev_stage_lease.json`), candidate stage record (`dev_stage.json`),
//! UI invariant write-protection, stage artifact verification, and Node test-runner resolution.

use crate::capture::{CaptureReport, CaptureTotals, CAPTURE_REPORT_FILENAME};
use crate::lkg::{sha256_file, write_atomic_bytes};
use crate::tree_digest::{
    compute_binary_digests, compute_bundle_sha256, is_valid_sha256_hex, DevGateReceipt, TreeDigest,
};
use crate::ui_assets::{
    compute_ui_assets_dir_sha256_with_plugin_roots, rollback_ui_assets_swap, RepoChangedFile,
    UiAssetsSwap,
};
use crate::ui_fast::node_supports_strip_types_and_test;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEV_STAGE_SCHEMA_VERSION: u32 = 1;
pub const DEV_STAGE_LEASE_SCHEMA_VERSION: u32 = 1;
pub const DEV_STAGE_FILENAME: &str = "dev_stage.json";
pub const DEV_STAGE_LEASE_FILENAME: &str = "dev_stage_lease.json";
pub const DEV_STAGE_BIN_DIRNAME: &str = "dev_stage_bin";
pub const DEFAULT_STAGE_LEASE_SECS: u64 = 600;
pub const MAX_STAGE_LEASE_SECS: u64 = 24 * 60 * 60;
pub const DEFAULT_DEV_STAGE_PORT: u16 = 7701;
pub const ENV_STAGE_OWNER_PID: &str = "IMP_STAGE_OWNER_PID";
pub const ENV_UI_INVARIANT_CHANGE: &str = "IMPROMPTU_UI_INVARIANT_CHANGE";
pub const ENV_UI_INVARIANT_REASON: &str = "IMPROMPTU_UI_INVARIANT_REASON";
pub const PRE_PUSH_AUDIT_SCRIPT_REL: &str = "tools/verify/pre_push_audit.sh";

const MAX_TASK_ID_LEN: usize = 128;
static LEASE_TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageMode {
    UiOverlay,
    Binary,
}

impl StageMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UiOverlay => "ui_overlay",
            Self::Binary => "binary",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageTestKind {
    UiUnit,
    DiffScoped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseDisposition {
    Acquired,
    Refreshed,
    Stolen,
}

/// Error returned by stage-lease claim and ownership checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageLeaseError {
    /// Another live task currently holds or superseded the lease (maps to `EX_TEMPFAIL`).
    Busy(String),
    /// Non-transient I/O or malformed lease/record error.
    Fatal(String),
}

/// Atomic per-candidate dev stage lease stored at `<state_dir>/dev_stage_lease.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevStageLease {
    pub schema_version: u32,
    pub task_id: String,
    pub workspace: PathBuf,
    pub lease_token: String,
    /// PID of the invocation that last acquired or refreshed this lease (informational).
    pub holder_pid: u32,
    /// PID of an in-flight stage/check invocation; cleared to `None` on clean exit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_op_pid: Option<u32>,
    /// Optional long-lived owning worker PID (from `IMP_STAGE_OWNER_PID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
    pub acquired_at_epoch_secs: u64,
    pub refreshed_at_epoch_secs: u64,
    pub expires_at_epoch_secs: u64,
    pub lease_secs: u64,
}

impl DevStageLease {
    /// Returns `Some(reason)` when this lease is expired or owned by a dead process and may be
    /// cleanly stolen by another task.
    pub fn steal_reason(&self, now_epoch_secs: u64) -> Option<String> {
        if now_epoch_secs >= self.expires_at_epoch_secs {
            return Some(format!(
                "TTL expired (expires_at={}, now={now_epoch_secs})",
                self.expires_at_epoch_secs
            ));
        }
        if let Some(pid) = self.active_op_pid {
            if !is_pid_alive(pid) {
                return Some(format!("in-flight operation pid {pid} is dead"));
            }
        }
        if let Some(pid) = self.owner_pid {
            if !is_pid_alive(pid) {
                return Some(format!("owner pid {pid} is dead"));
            }
        }
        None
    }

    pub fn is_live(&self, now_epoch_secs: u64) -> bool {
        self.steal_reason(now_epoch_secs).is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCaptureReceipt {
    pub passed: bool,
    pub ephemeral: bool,
    pub readyz_status: Option<u16>,
    pub out_dir: PathBuf,
    pub report_path: PathBuf,
    pub totals: CaptureTotals,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageAuditReceipt {
    pub passed: bool,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageTestsReceipt {
    pub kind: StageTestKind,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ui_test_files: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ui_doctor_passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_cdp_invariant_pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_targets: Vec<String>,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCheckReceipts {
    pub capture: StageCaptureReceipt,
    pub pre_push_audit: StageAuditReceipt,
    pub tests: StageTestsReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_receipt: Option<DevGateReceipt>,
}

fn default_dev_port() -> u16 {
    DEFAULT_DEV_STAGE_PORT
}

/// Candidate dev stage record stored at `<state_dir>/dev_stage.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevStageRecord {
    pub schema_version: u32,
    pub task_id: String,
    pub workspace: PathBuf,
    pub mode: StageMode,
    /// SHA-256 content digest of the workspace trees, independent of `base_cl` and path.
    pub content_tree_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_cl: Option<u64>,
    pub bundle_sha256: String,
    pub binary_digests: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub build_cls: BTreeMap<String, Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_binary_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_overlay_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets_sha256: Option<String>,
    /// Original pre-stage overlay release directory preserved across same-task re-stages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_overlay_dir: Option<PathBuf>,
    #[serde(default = "default_dev_port")]
    pub dev_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_version: Option<String>,
    pub staged_at_epoch_secs: u64,
    pub checks_passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_epoch_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_digest: Option<TreeDigest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_receipts: Option<StageCheckReceipts>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lease_token: String,
}

pub fn current_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn dev_stage_path(state_dir: &Path) -> PathBuf {
    state_dir.join(DEV_STAGE_FILENAME)
}

pub fn dev_stage_lease_path(state_dir: &Path) -> PathBuf {
    state_dir.join(DEV_STAGE_LEASE_FILENAME)
}

pub fn dev_stage_bin_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(DEV_STAGE_BIN_DIRNAME)
}

pub fn load_dev_stage_lease(state_dir: &Path) -> Result<Option<DevStageLease>, String> {
    let path = dev_stage_lease_path(state_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed reading {}: {e}", path.display())),
    };
    let lease: DevStageLease = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid stage lease JSON in {}: {e}", path.display()))?;
    if lease.schema_version != DEV_STAGE_LEASE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported stage lease schema_version {} in {} (expected {DEV_STAGE_LEASE_SCHEMA_VERSION})",
            lease.schema_version,
            path.display()
        ));
    }
    Ok(Some(lease))
}

pub fn write_dev_stage_lease(state_dir: &Path, lease: &DevStageLease) -> Result<(), String> {
    let path = dev_stage_lease_path(state_dir);
    let bytes = serde_json::to_vec_pretty(lease)
        .map_err(|e| format!("failed serializing stage lease: {e}"))?;
    write_atomic_bytes(&path, &bytes, "dev-stage-lease")
}

pub fn load_dev_stage(state_dir: &Path) -> Result<Option<DevStageRecord>, String> {
    let path = dev_stage_path(state_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed reading {}: {e}", path.display())),
    };
    let rec: DevStageRecord = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid dev_stage JSON in {}: {e}", path.display()))?;
    if rec.schema_version != DEV_STAGE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported dev_stage schema_version {} in {} (expected {DEV_STAGE_SCHEMA_VERSION})",
            rec.schema_version,
            path.display()
        ));
    }
    Ok(Some(rec))
}

pub fn write_dev_stage(state_dir: &Path, record: &DevStageRecord) -> Result<(), String> {
    let path = dev_stage_path(state_dir);
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|e| format!("failed serializing dev_stage record: {e}"))?;
    write_atomic_bytes(&path, &bytes, "dev-stage")
}

pub fn remove_file_if_exists(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("failed removing {}: {e}", path.display())),
    }
}

pub fn cleanup_staged_binary_artifacts(state_dir: &Path, staged_binary_path: Option<&Path>) {
    let bin_dir = dev_stage_bin_dir(state_dir);
    if let Some(p) = staged_binary_path {
        if p.starts_with(&bin_dir) {
            let _ = fs::remove_file(p);
        }
    }
    let _ = fs::remove_dir_all(&bin_dir);
}

/// Releases `dev_stage_lease.json` when it belongs to `release_lease_for_task` or is expired/dead
/// at `release_expired_at`. Caller must hold the dev deploy lock.
pub fn release_dev_stage_lease_if(
    state_dir: &Path,
    release_lease_for_task: Option<&str>,
    release_expired_at: Option<u64>,
) -> Result<bool, String> {
    match load_dev_stage_lease(state_dir) {
        Ok(Some(lease)) => {
            let matches_task = release_lease_for_task.is_some_and(|t| lease.task_id == t);
            let expired = release_expired_at.is_some_and(|now| !lease.is_live(now));
            if matches_task || expired {
                remove_file_if_exists(&dev_stage_lease_path(state_dir))
            } else {
                Ok(false)
            }
        }
        Ok(None) => Ok(false),
        Err(_) if release_expired_at.is_some() => {
            remove_file_if_exists(&dev_stage_lease_path(state_dir))
        }
        Err(e) => Err(e),
    }
}

/// Retains `dev_stage.json` on disk with `checks_passed = false` after a failed binary rollback so
/// it can never be fast-forwarded while preserving retry visibility.
pub fn invalidate_dev_stage_for_retry(
    state_dir: &Path,
    stage: &DevStageRecord,
) -> Result<(), String> {
    let mut retained = stage.clone();
    retained.checks_passed = false;
    retained.checked_at_epoch_secs = None;
    retained.check_receipts = None;
    write_dev_stage(state_dir, &retained)
}

/// Removes `dev_stage.json` (and its staged binary copy) and optionally releases
/// `dev_stage_lease.json`. Caller must hold the dev deploy lock.
pub fn clear_dev_stage_files(
    state_dir: &Path,
    stage: Option<&DevStageRecord>,
    release_lease_for_task: Option<&str>,
    release_expired_at: Option<u64>,
) -> Result<bool, String> {
    cleanup_staged_binary_artifacts(state_dir, stage.and_then(|s| s.staged_binary_path.as_deref()));
    let _ = remove_file_if_exists(&dev_stage_path(state_dir))?;
    release_dev_stage_lease_if(state_dir, release_lease_for_task, release_expired_at)
}

/// Restores a dev `ui-assets` symlink to `previous_overlay_dir` (or removes it when `None`).
pub fn restore_overlay_to_previous(
    dev_assets_dir: &Path,
    previous_overlay_dir: Option<&Path>,
) -> Result<(), String> {
    rollback_ui_assets_swap(&UiAssetsSwap {
        target: dev_assets_dir.to_path_buf(),
        release_dir: None,
        previous: previous_overlay_dir.map(Path::to_path_buf),
        assets_sha256: None,
        file_count: 0,
        changed: true,
    })
}

/// Checks whether a POSIX PID refers to a currently live (non-zombie) process.
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some((_, rest)) = stat.rsplit_once(')') {
                if rest.split_whitespace().next() == Some("Z") {
                    return false;
                }
            }
        }
    }
    #[cfg(unix)]
    {
        use nix::errno::Errno;
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        match kill(Pid::from_raw(pid as i32), None) {
            Ok(()) | Err(Errno::EPERM) => true,
            Err(Errno::ESRCH) | Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

pub fn read_owner_pid_from_env() -> Result<Option<u32>, String> {
    let Some(raw) = std::env::var_os(ENV_STAGE_OWNER_PID) else {
        return Ok(None);
    };
    let s = raw
        .to_str()
        .ok_or_else(|| format!("{ENV_STAGE_OWNER_PID} is not valid UTF-8"))?
        .trim();
    if s.is_empty() {
        return Ok(None);
    }
    let pid: u32 = s
        .parse()
        .map_err(|e| format!("invalid {ENV_STAGE_OWNER_PID} `{s}`: {e}"))?;
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(format!("invalid {ENV_STAGE_OWNER_PID} `{s}`: out of PID range"));
    }
    Ok(Some(pid))
}

pub fn new_lease_token() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let seq = LEASE_TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{seq}", std::process::id())
}

pub fn validate_task_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TASK_ID_LEN {
        return Err(format!(
            "task id must be 1..={MAX_TASK_ID_LEN} characters (got {})",
            trimmed.len()
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(format!(
            "invalid task id `{trimmed}`: allowed characters are [A-Za-z0-9._:-]"
        ));
    }
    Ok(trimmed.to_string())
}

pub fn resolve_task_id(explicit: Option<&str>, workspace: &Path) -> Result<String, String> {
    if let Some(raw) = explicit.filter(|s| !s.trim().is_empty()) {
        return validate_task_id(raw);
    }
    let mut hasher = Sha256::new();
    hasher.update(workspace.as_os_str().as_encoded_bytes());
    let hex = format!("{:x}", hasher.finalize());
    Ok(format!("ws:{}", &hex[..12]))
}

pub fn sanitize_task_dir_name(task_id: &str) -> String {
    task_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect()
}

pub fn format_lease_busy(
    dev_port: u16,
    lease: &DevStageLease,
    now: u64,
    lease_file: &Path,
) -> String {
    let remaining = lease.expires_at_epoch_secs.saturating_sub(now);
    format!(
        "dev :{dev_port} stage lease is held by task `{}` (workspace={}, expires_at={}, remaining={remaining}s, holder_pid={}, lease={})",
        lease.task_id,
        lease.workspace.display(),
        lease.expires_at_epoch_secs,
        lease.holder_pid,
        lease_file.display(),
    )
}

#[derive(Debug, Clone)]
pub struct LeaseClaim {
    pub lease: DevStageLease,
    pub disposition: LeaseDisposition,
    pub stolen_from: Option<String>,
    pub had_own_prior_stage: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct LeaseClaimRequest<'a> {
    pub state_dir: &'a Path,
    pub dev_port: u16,
    pub task_id: &'a str,
    pub workspace: &'a Path,
    pub lease_secs: u64,
    pub owner_pid: Option<u32>,
    pub now: u64,
}

/// Acquires, refreshes, or steals an expired/dead stage lease. Caller must hold the dev deploy lock.
pub fn claim_stage_lease_locked(req: LeaseClaimRequest<'_>) -> Result<LeaseClaim, StageLeaseError> {
    let lease_file = dev_stage_lease_path(req.state_dir);
    let existing = load_dev_stage_lease(req.state_dir).map_err(StageLeaseError::Fatal)?;
    let prior_stage = load_dev_stage(req.state_dir).map_err(StageLeaseError::Fatal)?;
    let had_own_prior_stage = prior_stage.as_ref().is_some_and(|s| s.task_id == req.task_id);
    let pid = std::process::id();
    let expires_at = req.now.saturating_add(req.lease_secs);

    let (disposition, stolen_from, acquired_at) = match existing {
        None => (LeaseDisposition::Acquired, None, req.now),
        Some(prev) if prev.task_id == req.task_id => {
            (LeaseDisposition::Refreshed, None, prev.acquired_at_epoch_secs)
        }
        Some(prev) => match prev.steal_reason(req.now) {
            Some(reason) => {
                eprintln!(
                    "[stage-dev] stealing :{} stage lease from `{}` ({reason})",
                    req.dev_port, prev.task_id
                );
                (LeaseDisposition::Stolen, Some(prev.task_id), req.now)
            }
            None => {
                return Err(StageLeaseError::Busy(format_lease_busy(
                    req.dev_port,
                    &prev,
                    req.now,
                    &lease_file,
                )));
            }
        },
    };

    let lease = DevStageLease {
        schema_version: DEV_STAGE_LEASE_SCHEMA_VERSION,
        task_id: req.task_id.to_string(),
        workspace: req.workspace.to_path_buf(),
        lease_token: new_lease_token(),
        holder_pid: pid,
        active_op_pid: Some(pid),
        owner_pid: req.owner_pid,
        acquired_at_epoch_secs: acquired_at,
        refreshed_at_epoch_secs: req.now,
        expires_at_epoch_secs: expires_at,
        lease_secs: req.lease_secs,
    };
    write_dev_stage_lease(req.state_dir, &lease).map_err(StageLeaseError::Fatal)?;
    Ok(LeaseClaim { lease, disposition, stolen_from, had_own_prior_stage })
}

pub fn verify_lease_still_owned(
    state_dir: &Path,
    dev_port: u16,
    task_id: &str,
    lease_token: &str,
) -> Result<DevStageLease, StageLeaseError> {
    let cur = load_dev_stage_lease(state_dir).map_err(StageLeaseError::Fatal)?;
    match cur {
        Some(l) if l.task_id == task_id && l.lease_token == lease_token => Ok(l),
        Some(l) => Err(StageLeaseError::Busy(format!(
            "dev :{dev_port} stage lease was superseded by task `{}` (token={}) while staging `{task_id}`",
            l.task_id, l.lease_token
        ))),
        None => Err(StageLeaseError::Busy(format!(
            "dev :{dev_port} stage lease for `{task_id}` was released while staging"
        ))),
    }
}

pub fn unwind_lease_on_pre_swap_failure(
    state_dir: &Path,
    task_id: &str,
    lease_token: &str,
    keep_lease: bool,
) {
    let Ok(Some(mut cur)) = load_dev_stage_lease(state_dir) else {
        return;
    };
    if cur.task_id != task_id || cur.lease_token != lease_token {
        return;
    }
    if keep_lease {
        cur.active_op_pid = None;
        let _ = write_dev_stage_lease(state_dir, &cur);
    } else {
        let _ = remove_file_if_exists(&dev_stage_lease_path(state_dir));
    }
}

/// Returns `true` when repo-relative `rel` refers to a write-protected `clients/web/tests/invariants*.test.ts`.
pub fn is_protected_ui_invariant_rel(rel: &str) -> bool {
    let trimmed = rel.trim().strip_prefix("./").unwrap_or_else(|| rel.trim());
    let Some(name) = trimmed.strip_prefix("clients/web/tests/") else {
        return false;
    };
    if name.contains('/') {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower.starts_with("invariants") && lower.ends_with(".test.ts")
}

/// Fails closed when `changed_files` touches any `clients/web/tests/invariants*.test.ts` file without both
/// `IMPROMPTU_UI_INVARIANT_CHANGE=1` and a non-empty `IMPROMPTU_UI_INVARIANT_REASON`.
pub fn validate_ui_invariant_changes(
    changed_files: &[RepoChangedFile],
    change_flag: Option<&str>,
    reason: Option<&str>,
) -> Result<Vec<String>, String> {
    let touched: BTreeSet<String> = changed_files
        .iter()
        .filter(|cf| is_protected_ui_invariant_rel(&cf.path))
        .map(|cf| cf.path.trim().strip_prefix("./").unwrap_or_else(|| cf.path.trim()).to_string())
        .collect();
    if touched.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<String> = touched.into_iter().collect();
    let opted_in = change_flag.map(str::trim) == Some("1");
    let has_reason = reason.map(str::trim).is_some_and(|r| !r.is_empty());
    if opted_in && has_reason {
        return Ok(list);
    }
    let joined = list.join(", ");
    if opted_in {
        Err(format!(
            "UI invariant write-protection: {joined} touched with {ENV_UI_INVARIANT_CHANGE}=1 but empty {ENV_UI_INVARIANT_REASON}; set {ENV_UI_INVARIANT_REASON}=\"<feature change or additive invariant justification>\" (always requires 1/1 review)"
        ))
    } else {
        Err(format!(
            "UI invariant write-protection: unapproved change to {joined}. Modify clients/web/tests/invariants*.test.ts ONLY when explicitly changing the feature or appending a new invariant; set {ENV_UI_INVARIANT_CHANGE}=1 and {ENV_UI_INVARIANT_REASON}=\"<justification>\" (always requires 1/1 review)"
        ))
    }
}

/// Lists `~/.linuxbrew/Cellar/node/*/bin/node` candidates in reverse lexicographic order.
pub fn find_linuxbrew_cellar_node_bins(home: &Path) -> Vec<PathBuf> {
    let cellar = home.join(".linuxbrew").join("Cellar").join("node");
    let Ok(entries) = fs::read_dir(cellar) else {
        return Vec::new();
    };
    let mut versions: Vec<PathBuf> =
        entries.filter_map(Result::ok).map(|e| e.path().join("bin").join("node")).collect();
    versions.sort();
    versions.reverse();
    versions
}

/// Resolves the first executable `node` >= 22 whose `--experimental-strip-types --test` runner
/// succeeds, checking `NODE_BIN`, `PATH`, and `~/.linuxbrew`.
pub fn resolve_working_node_test_bin_with(
    node_bin_env: Option<&OsStr>,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(raw) = node_bin_env.filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(raw));
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if !dir.as_os_str().is_empty() {
                candidates.push(dir.join("node"));
            }
        }
    }
    if let Some(home) = home_dir {
        candidates.push(home.join(".linuxbrew").join("bin").join("node"));
        candidates.extend(find_linuxbrew_cellar_node_bins(home));
    }
    let mut seen = BTreeSet::new();
    candidates
        .into_iter()
        .find(|cand| seen.insert(cand.clone()) && node_supports_strip_types_and_test(cand))
}

/// Verifies on-disk binaries and staged binary/UI-overlay artifacts match `stage`.
pub fn verify_stage_disk_artifacts_for(
    stage: &DevStageRecord,
    dev_bin_dir: &Path,
    dev_assets_dir: &Path,
    primary_bin_name: &str,
    plugin_roots: &[&str],
) -> Result<(), String> {
    if !is_valid_sha256_hex(&stage.content_tree_sha256)
        || !is_valid_sha256_hex(&stage.bundle_sha256)
    {
        return Err("dev_stage.json has invalid SHA-256 digest".into());
    }
    if stage.binary_digests.is_empty()
        || compute_bundle_sha256(&stage.binary_digests) != stage.bundle_sha256
    {
        return Err("dev_stage.json bundle_sha256 does not match binary_digests".into());
    }
    let names: Vec<String> = stage.binary_digests.keys().cloned().collect();
    let (live_digests, live_bundle) = compute_binary_digests(dev_bin_dir, &names)?;
    if live_digests != stage.binary_digests || live_bundle != stage.bundle_sha256 {
        return Err(format!(
            "dev_bin_dir binaries drifted from dev_stage.json (expected {}, got {})",
            &stage.bundle_sha256[..12],
            &live_bundle[..12]
        ));
    }
    match stage.mode {
        StageMode::Binary => {
            let staged_path = stage
                .staged_binary_path
                .as_deref()
                .ok_or_else(|| "binary dev_stage.json missing staged_binary_path".to_string())?;
            let expected_bin = stage.binary_digests.get(primary_bin_name).ok_or_else(|| {
                format!("binary dev_stage.json missing {primary_bin_name} digest")
            })?;
            let (staged_sha, _) = sha256_file(staged_path).map_err(|e| {
                format!("staged binary {} unreadable: {e}", staged_path.display())
            })?;
            if &staged_sha != expected_bin {
                return Err(format!(
                    "staged binary {} sha256 {staged_sha} != dev_stage.json {expected_bin}",
                    staged_path.display()
                ));
            }
        }
        StageMode::UiOverlay => {
            let expected_assets = stage
                .assets_sha256
                .as_deref()
                .filter(|s| is_valid_sha256_hex(s))
                .ok_or_else(|| "ui_overlay dev_stage.json missing valid assets_sha256".to_string())?;
            let actual_assets =
                compute_ui_assets_dir_sha256_with_plugin_roots(dev_assets_dir, plugin_roots)?;
            if actual_assets != expected_assets {
                return Err(format!(
                    "dev UI overlay {} sha256 {} != dev_stage.json {}",
                    dev_assets_dir.display(),
                    &actual_assets[..12],
                    &expected_assets[..12]
                ));
            }
        }
    }
    Ok(())
}

/// Verifies `tree` matches `stage.content_tree_sha256` and optional recorded `TreeDigest`.
pub fn verify_stage_tree_matches(stage: &DevStageRecord, tree: &TreeDigest) -> Result<(), String> {
    if tree.sha256 != stage.content_tree_sha256 {
        return Err(format!(
            "workspace content_tree_sha256 drifted ({} != staged {})",
            &tree.sha256[..12],
            &stage.content_tree_sha256[..stage.content_tree_sha256.len().min(12)]
        ));
    }
    if let Some(ref staged_td) = stage.tree_digest {
        if !staged_td.matches_content(tree) {
            return Err("workspace tree digest metadata drifted from dev_stage.json".into());
        }
    }
    Ok(())
}

/// Summarizes a capture outcome into a [`StageCaptureReceipt`].
pub fn summarize_capture_result(
    res: Result<CaptureReport, String>,
    ephemeral: bool,
    out_dir: &Path,
    elapsed_ms: u64,
) -> StageCaptureReceipt {
    match res {
        Ok(rep) => {
            let t = &rep.totals;
            let zero_errors = t.console_errors == 0
                && t.page_errors == 0
                && t.http_errors == 0
                && t.network_failures == 0
                && t.overflow_violations == 0;
            let readyz_200 = rep.readyz.ok && rep.readyz.status == Some(200);
            let passed = readyz_200
                && !rep.timed_out
                && rep.error.is_none()
                && rep.passed
                && zero_errors
                && t.captures > 0;
            let error = if passed {
                None
            } else {
                Some(format!(
                    "readyz={:?}(ok={}) timed_out={} captures={} console={} page={} http={} net={} overflow={}{}",
                    rep.readyz.status,
                    rep.readyz.ok,
                    rep.timed_out,
                    t.captures,
                    t.console_errors,
                    t.page_errors,
                    t.http_errors,
                    t.network_failures,
                    t.overflow_violations,
                    rep.error.as_deref().map(|e| format!(" err={e}")).unwrap_or_default()
                ))
            };
            StageCaptureReceipt {
                passed,
                ephemeral,
                readyz_status: rep.readyz.status,
                out_dir: rep.out_dir,
                report_path: rep.report_path,
                totals: rep.totals,
                elapsed_ms,
                error,
            }
        }
        Err(err) => StageCaptureReceipt {
            passed: false,
            ephemeral,
            readyz_status: None,
            out_dir: out_dir.to_path_buf(),
            report_path: out_dir.join(CAPTURE_REPORT_FILENAME),
            totals: CaptureTotals::default(),
            elapsed_ms,
            error: Some(err),
        },
    }
}

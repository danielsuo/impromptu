//! Durable, Store-free local pause checkpoint sidecar for scoped pool agents.
//!
//! When a scoped pool child (`IMP_POOL_ROLE` + `IMP_SCOPE_ID`, `IMP_POOL_LIFECYCLE=scoped`) is
//! interrupted mid-turn by `SIGTERM` or a graceful pause/cancel, the tape plugin already holds the
//! full conversation history and flushes closed `ToolCall`/`ToolResult` framing to disk. This
//! module records only the ephemeral in-flight runtime context not yet committed to tape/Store in
//! an atomically replaced `0600` JSON sidecar (`pause_checkpoint.json`) under the agent's local
//! state directory, with zero Store RPC dependency.

use crate::local_io::{state_dir, wait_shutdown_signal, write_file_atomic_mode};
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::redact::{redact_json_with_extra_keys, redact_secrets, REDACTED};
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, ForkHook, Func, Output};
use impromptu_core::tool::{ContextToolExt, TrustedConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

pub const PAUSE_CHECKPOINT_SCHEMA_VERSION: u32 = 1;
pub const PAUSE_CHECKPOINT_FILENAME: &str = "pause_checkpoint.json";
pub const MAX_CHECKPOINT_FILE_BYTES: u64 = 256 * 1024;
pub const MAX_CONSECUTIVE_CHECKPOINT_RESUMES: u32 = 3;
pub const DEFAULT_DIRTY_SCAN_TIMEOUT: Duration = Duration::from_millis(400);
/// Default continuous supervisor/Store absence duration before a detached pool child gracefully
/// pauses and exits with [`ShutdownReason::SupervisorLeaseExpired`].
pub const DEFAULT_SUPERVISOR_LEASE: Duration = Duration::from_secs(60);
/// Optional environment override (positive integer milliseconds) for [`DEFAULT_SUPERVISOR_LEASE`].
pub const ENV_SUPERVISOR_LEASE_MS: &str = "IMP_SUPERVISOR_LEASE_MS";

const MIN_LEASE_POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_LEASE_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MIN_LEASE_PROBE_TIMEOUT: Duration = Duration::from_millis(50);
const MAX_LEASE_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

const MAX_INTERRUPTED_TOOLS: usize = 16;
const MAX_TRACKED_PARTITIONS: usize = 64;
const MAX_TOOL_ARG_SUMMARY_CHARS: usize = 256;
const MAX_BULK_ARG_FIELD_CHARS: usize = 120;
const MAX_STEPS_ITEMS: usize = 32;
const MAX_STEP_ITEM_CHARS: usize = 240;
const MAX_ACTIVE_FORM_CHARS: usize = 200;
const MAX_SHORT_FIELD_CHARS: usize = 128;
const MAX_DIRTY_FILES: usize = 64;
const MAX_DIRTY_PATH_CHARS: usize = 256;
const MAX_DIRTY_STDOUT_BYTES: u64 = 64 * 1024;
const MAX_VCS_ANCESTOR_DEPTH: usize = 16;

/// Runs before `imp.run.heartbeat_stop` (`-100`) and `agent-store-lifecycle` (`0`) so reconnect
/// cancellation takes effect before any shutdown-time Store RPC runs.
const CHECKPOINT_TRACK_PRIORITY: i32 = -200;
/// Runs strictly after in-proc `tape` and `oop.tape` (`i32::MAX - 1`) so the sidecar is only
/// renamed into place once the local tape has been flushed and synced.
const CHECKPOINT_WRITE_PRIORITY: i32 = i32::MAX;
const PAUSE_SHUTDOWN_EVENT_PRIORITY: i32 = 1_000;
const CHECKPOINT_HOOK_META_KEY: &str = "pause_checkpoint_hook_id";

const EXTRA_SENSITIVE_ARG_KEYS: &[&str] = &[
    "token",
    "admin_token",
    "imp_store_admin_token",
    "imp_store_auth_token",
    "cookie",
    "set_cookie",
    "credential",
    "credentials",
    "passphrase",
    "proxy_authorization",
    "x_auth_token",
    "jwt",
    "signing_key",
    "encryption_key",
    "master_key",
    "webhook_secret",
];

const EXTRA_SENSITIVE_KEY_SUFFIXES: &[&str] = &[
    "_token",
    "_secret",
    "_password",
    "_passwd",
    "_credential",
    "_credentials",
    "_passphrase",
    "_cookie",
    "_private_key",
    "_api_key",
];

const SENSITIVE_CLI_FLAGS: &[&str] = &[
    "--token",
    "--auth-token",
    "--access-token",
    "--refresh-token",
    "--admin-token",
    "--api-key",
    "--apikey",
    "--password",
    "--passwd",
    "--passphrase",
    "--secret",
    "--client-secret",
    "--private-key",
    "--cookie",
    "--credential",
];

const BULK_ARG_FIELDS: &[&str] =
    &["content", "new_string", "old_string", "body", "patch", "diff", "markdown"];

const ENV_POOL_ROLE: &str = "IMP_POOL_ROLE";
const ENV_POOL_LIFECYCLE: &str = "IMP_POOL_LIFECYCLE";
const ENV_SCOPE_KIND: &str = "IMP_SCOPE_KIND";
const ENV_SCOPE_ID: &str = "IMP_SCOPE_ID";
const ENV_POOL_TRACE_ID: &str = "IMP_POOL_TRACE_ID";
const ENV_SESSION_ID: &str = "IMP_SESSION_ID";
const ENV_WORKSPACE_ID: &str = "IMP_WORKSPACE_ID";
const ENV_PENDING_CL: &str = "IMP_PENDING_CL";
const ENV_DIE_WITH_PARENT: &str = "IMP_DIE_WITH_PARENT";

static NEXT_HOOK_ID: AtomicU64 = AtomicU64::new(1);

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_idle_phase(p: &InterruptedPhase) -> bool {
    *p == InterruptedPhase::Idle
}

/// Typed reason a scoped pool agent paused and wrote a local checkpoint sidecar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    #[default]
    Sigterm,
    Cancelled,
    GracefulShutdown,
    /// Full supervisor/service stop (pause-and-reap on service stop).
    ServiceStop,
    /// Extended supervisor/Store absence lease expiration (detached pool child self-exit).
    SupervisorLeaseExpired,
}

impl ShutdownReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sigterm => "sigterm",
            Self::Cancelled => "cancelled",
            Self::GracefulShutdown => "graceful_shutdown",
            Self::ServiceStop => "service_stop",
            Self::SupervisorLeaseExpired => "supervisor_lease_expired",
        }
    }

    pub fn from_reason_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" => None,
            "sigterm" | "signal" | "sigint" => Some(Self::Sigterm),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            "service_stop" => Some(Self::ServiceStop),
            "supervisor_lease_expired" => Some(Self::SupervisorLeaseExpired),
            "graceful_shutdown" | "pause" | "force_shutdown" => Some(Self::GracefulShutdown),
            other if other.starts_with("store shutdown") => Some(Self::GracefulShutdown),
            _ => None,
        }
    }
}

/// Coarse execution phase inside the active turn when interruption occurred.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptedPhase {
    #[default]
    Idle,
    ModelCall,
    ToolCall,
    BetweenSteps,
}

impl InterruptedPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::ModelCall => "model_call",
            Self::ToolCall => "tool_call",
            Self::BetweenSteps => "between_steps",
        }
    }
}

/// Bounded, secret-redacted description of a tool call still in flight at interruption time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterruptedToolCall {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub args_summary: String,
}

/// Schema-versioned local pause checkpoint written atomically (`0600`) on mid-turn interruption.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PauseCheckpoint {
    pub schema_version: u32,
    pub principal: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<String>,
    pub scope_id: String,
    pub trace_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tape_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_cl: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub turn: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub step: u64,
    #[serde(skip_serializing_if = "is_idle_phase")]
    pub phase: InterruptedPhase,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub completed_steps_in_run: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub completed_tool_calls_in_run: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub interrupted_tools: Vec<InterruptedToolCall>,
    /// `None` when the workspace is not a supported VCS checkout or the bounded scan timed out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty_files: Option<Vec<String>>,
    #[serde(skip_serializing_if = "is_false")]
    pub dirty_files_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partition_key: Option<String>,
    pub shutdown_reason: ShutdownReason,
    pub created_at_ms: i64,
}

impl PauseCheckpoint {
    /// Returns `true` when the interrupted run made observable forward progress before pausing.
    ///
    /// A single `step.done` (model emitting a tool call that is immediately interrupted again)
    /// does not count on its own so repeated `SIGTERM`s inside step 1's first tool call are still
    /// bounded by [`MAX_CONSECUTIVE_CHECKPOINT_RESUMES`].
    pub fn made_forward_progress(&self) -> bool {
        self.completed_tool_calls_in_run > 0 || self.completed_steps_in_run >= 2
    }
}

/// Expected slot identity used to validate a checkpoint file fail-closed at the read boundary.
#[derive(Clone, Copy, Debug)]
pub struct CheckpointExpectation<'a> {
    pub principal: &'a str,
    pub role: &'a str,
    pub scope_id: &'a str,
    pub trace_id: Option<&'a str>,
}

/// Result of reading and validating a checkpoint sidecar from disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointLoad {
    Missing,
    Valid(Box<PauseCheckpoint>),
    Invalid(String),
}

fn is_safe_principal_segment(principal: &str) -> bool {
    let p = principal.trim();
    !p.is_empty()
        && p != "."
        && p != ".."
        && !p.contains(['/', '\\', '\0'])
        && !p.contains("..")
}

fn bare_principal(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("agent:").unwrap_or(t)
}

/// Validated `(store_alias, trust_tier, acl_hash)` session partition for non-default (shared,
/// non-primary, or non-default-ACL) checkpoints and fork prefix snapshots.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CheckpointPartition {
    pub store_alias: String,
    pub trust_tier: String,
    pub acl_hash: String,
}

impl CheckpointPartition {
    /// Constructs a validated partition via [`TrustedConfig::validate_partition`].
    pub fn new(store_alias: &str, trust_tier: &str, acl_hash: &str) -> Result<Self, String> {
        let (store_alias, tier, acl_hash) =
            TrustedConfig::validate_partition(store_alias, trust_tier, acl_hash)?;
        Ok(Self { store_alias, trust_tier: tier.to_string(), acl_hash })
    }

    /// Canonical `<store_alias>/<trust_tier>/<acl_hash>` partition key.
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.store_alias, self.trust_tier, self.acl_hash)
    }

    /// Returns `true` when this partition is outside the owner `personal` trust tier.
    pub fn is_shared(&self) -> bool {
        self.trust_tier != TrustedConfig::TRUST_TIER_OWNER
    }

    /// Resolves `<state_root>/partitions/<store_alias>/<trust_tier>/<acl_hash>` fail-closed.
    pub fn dir(&self, state_root: &Path) -> Result<PathBuf, String> {
        TrustedConfig::partition_dir(state_root, &self.store_alias, &self.trust_tier, &self.acl_hash)
    }

    /// Resolves the non-default partition for `trusted`, returning `Ok(None)` strictly for
    /// unscoped/default-ACL primary `personal` turns (including loopback PG `origin_remote = true`).
    pub fn from_trusted(trusted: &BTreeMap<String, Value>) -> Result<Option<Self>, String> {
        let raw_scope = trusted.get("turn_store").filter(|v| !v.is_null());
        let host_stores = trusted.get("stores").filter(|v| !v.is_null());
        if let Some(scope_val) = raw_scope {
            let parsed = TrustedConfig::parse_turn_store_partition(Some(scope_val), host_stores)?;
            if let (Some((ref alias, _, _)), Some(Value::Object(map))) = (&parsed, host_stores) {
                let scope_uid = scope_val
                    .get("origin_uid")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|u| !u.is_empty());
                let host_uid = map
                    .get(alias)
                    .and_then(|e| e.get("store_uid"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|u| !u.is_empty());
                if let (Some(su), Some(hu)) = (scope_uid, host_uid) {
                    if su != hu {
                        return Err(
                            "permission denied: turn_store.origin_uid mismatches trusted store_uid"
                                .into(),
                        );
                    }
                }
            }
            return Ok(TrustedConfig::non_default_turn_partition_with_stores(
                trusted.get("turn_store"),
                trusted.get("stores"),
            )?
            .map(|(a, t, h)| Self {
                store_alias: a,
                trust_tier: t.to_string(),
                acl_hash: h,
            }));
        }
        let Some(stores_val) = host_stores else {
            return Ok(None);
        };
        let Some(map) = stores_val.as_object() else {
            return Err("permission denied: malformed trusted stores map".into());
        };
        let Some((alias, entry_val)) = map
            .iter()
            .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
            .or_else(|| map.iter().next())
        else {
            return Ok(None);
        };
        let Some(entry) = entry_val.as_object() else {
            return Err("permission denied: malformed trusted store entry".into());
        };
        let host_primary = match entry.get("primary") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("permission denied: malformed trusted store entry".into()),
        };
        let remote = match entry.get("remote") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("permission denied: malformed trusted store entry".into()),
        };
        let profile_personal = match entry.get("profile") {
            None | Some(Value::Null) => !remote,
            Some(Value::String(p)) => p.trim() == "personal",
            Some(_) => false,
        };
        if host_primary && profile_personal {
            Ok(None)
        } else {
            Self::new(alias, TrustedConfig::TRUST_TIER_SHARED, TrustedConfig::DEFAULT_ACL_HASH)
                .map(Some)
        }
    }

    /// Resolves the non-default partition from `ctx`'s trusted metadata.
    pub fn from_ctx(ctx: Option<&Context>) -> Result<Option<Self>, String> {
        match ctx {
            Some(c) => Self::from_trusted(&c.trusted()),
            None => Ok(None),
        }
    }
}

/// Validates a relative key confined to a partition root, rejecting empty strings, absolute paths,
/// drive prefixes, `..`, `.`, `\`, NUL, control characters, and duplicate/trailing slashes.
pub fn validate_partition_relative_key(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw != raw.trim()
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.contains("..")
        || raw.contains("//")
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.chars().any(char::is_control)
        || (raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':')
        || Path::new(raw).is_absolute()
    {
        return Err("invalid partition-relative key".into());
    }
    let mut saw_normal = false;
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                let Some(s) = seg.to_str() else {
                    return Err("invalid partition-relative key".into());
                };
                if s.is_empty() || s == "." || s == ".." {
                    return Err("invalid partition-relative key".into());
                }
                saw_normal = true;
            }
            _ => return Err("invalid partition-relative key".into()),
        }
    }
    if !saw_normal || raw.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err("invalid partition-relative key".into());
    }
    Ok(raw.to_string())
}

/// Normalizes a partition-relative tape key (accepting either `<rel>` or
/// `partitions/<alias>/<tier>/<acl>/<rel>` for the exact matching `part`) and rejects absolute
/// paths, traversal, and keys referencing any other partition.
pub(crate) fn sanitize_partition_tape_key(raw: &str, part: &CheckpointPartition) -> Option<String> {
    let rel = validate_partition_relative_key(raw).ok()?;
    if rel.starts_with("fork_prefixes/") {
        return None;
    }
    if let Some(rest) = rel.strip_prefix("partitions/") {
        let prefix = format!("{}/", part.key());
        let inner = rest.strip_prefix(&prefix)?;
        return validate_partition_relative_key(inner).ok();
    }
    Some(rel)
}

/// Stamps `partition_key` and strips host-local filesystem paths from shared checkpoints.
pub(crate) fn strip_shared_host_fields(ckpt: &mut PauseCheckpoint, part: &CheckpointPartition) {
    ckpt.partition_key = Some(part.key());
    ckpt.tape_path = ckpt.tape_path.as_deref().and_then(|tp| sanitize_partition_tape_key(tp, part));
    if part.is_shared() {
        ckpt.cwd = None;
        ckpt.dirty_files = None;
        ckpt.dirty_files_truncated = false;
    }
}

/// Returns the checkpoint sidecar path inside an agent's own `impromptu` state directory.
pub fn checkpoint_path_in_state_dir(agent_state_dir: &Path) -> PathBuf {
    agent_state_dir.join(PAUSE_CHECKPOINT_FILENAME)
}

/// Returns the checkpoint sidecar path for `partition` (`None` keeps the default primary
/// `<agent_state_dir>/pause_checkpoint.json`; `Some` resolves under
/// `<agent_state_dir>/partitions/<store_alias>/<trust_tier>/<acl_hash>/pause_checkpoint.json`).
pub fn checkpoint_path_for_partition(
    agent_state_dir: &Path,
    partition: Option<&CheckpointPartition>,
) -> Result<PathBuf, String> {
    match partition {
        None => Ok(checkpoint_path_in_state_dir(agent_state_dir)),
        Some(p) => Ok(p.dir(agent_state_dir)?.join(PAUSE_CHECKPOINT_FILENAME)),
    }
}

fn partitioned_checkpoint_path(
    base_checkpoint_path: &Path,
    partition: Option<&CheckpointPartition>,
) -> Result<PathBuf, String> {
    match partition {
        None => Ok(base_checkpoint_path.to_path_buf()),
        Some(p) => {
            let root = base_checkpoint_path
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .ok_or_else(|| "checkpoint_path has no parent state directory".to_string())?;
            checkpoint_path_for_partition(root, Some(p))
        }
    }
}

/// Returns `<spawn_state_dir>/<principal>/impromptu/pause_checkpoint.json`, matching the
/// `XDG_STATE_HOME` layout configured for `proc://` and `stdio://` pool children.
pub fn checkpoint_path_for_principal(spawn_state_dir: &Path, principal: &str) -> Option<PathBuf> {
    let bare = bare_principal(principal);
    if !is_safe_principal_segment(bare) {
        return None;
    }
    Some(spawn_state_dir.join(bare).join("impromptu").join(PAUSE_CHECKPOINT_FILENAME))
}

/// Returns `true` when `tape_path` resolves cleanly inside `<spawn_state_dir>/<principal>/`.
pub fn is_tape_path_within_principal_state(
    spawn_state_dir: &Path,
    principal: &str,
    tape_path: &Path,
) -> bool {
    let bare = bare_principal(principal);
    if !is_safe_principal_segment(bare) {
        return false;
    }
    let root = spawn_state_dir.join(bare);
    let (Ok(canon_root), Ok(canon_tape)) = (std::fs::canonicalize(root), std::fs::canonicalize(tape_path))
    else {
        return false;
    };
    canon_tape.starts_with(&canon_root)
        && std::fs::metadata(&canon_tape).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Atomically writes `ckpt` to `path` with mode `0600` (`.tmp` + `sync_all` + rename).
pub fn write_checkpoint_atomic(path: &Path, ckpt: &PauseCheckpoint) -> Result<(), String> {
    let mut bytes = serde_json::to_vec_pretty(ckpt)
        .map_err(|e| format!("serialize pause checkpoint: {e}"))?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_CHECKPOINT_FILE_BYTES {
        return Err(format!(
            "pause checkpoint exceeds {} bytes ({} bytes)",
            MAX_CHECKPOINT_FILE_BYTES,
            bytes.len()
        ));
    }
    write_file_atomic_mode(path, &bytes, true)
}

/// Reads and validates a default-partition checkpoint sidecar fail-closed without following symlinks.
pub fn load_matching_checkpoint(path: &Path, expect: CheckpointExpectation<'_>) -> CheckpointLoad {
    load_matching_checkpoint_for_partition(path, expect, None)
}

/// Reads and validates a checkpoint sidecar for `partition` fail-closed without following symlinks.
pub fn load_matching_checkpoint_for_partition(
    path: &Path,
    expect: CheckpointExpectation<'_>,
    partition: Option<&CheckpointPartition>,
) -> CheckpointLoad {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return CheckpointLoad::Missing,
        Err(e) => return CheckpointLoad::Invalid(format!("stat failed: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return CheckpointLoad::Invalid("checkpoint path is not a regular file".into());
    }
    if meta.len() == 0 {
        return CheckpointLoad::Invalid("checkpoint file is empty".into());
    }
    if meta.len() > MAX_CHECKPOINT_FILE_BYTES {
        return CheckpointLoad::Invalid(format!(
            "checkpoint file exceeds {} bytes ({})",
            MAX_CHECKPOINT_FILE_BYTES,
            meta.len()
        ));
    }
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return CheckpointLoad::Missing,
        Err(e) => return CheckpointLoad::Invalid(format!("read failed: {e}")),
    };
    let ckpt: PauseCheckpoint = match serde_json::from_slice(&raw) {
        Ok(c) => c,
        Err(e) => return CheckpointLoad::Invalid(format!("invalid JSON: {e}")),
    };
    if ckpt.schema_version != PAUSE_CHECKPOINT_SCHEMA_VERSION {
        return CheckpointLoad::Invalid(format!(
            "unsupported schema_version {} (expected {PAUSE_CHECKPOINT_SCHEMA_VERSION})",
            ckpt.schema_version
        ));
    }
    if bare_principal(&ckpt.principal) != bare_principal(expect.principal) {
        return CheckpointLoad::Invalid(format!(
            "principal mismatch (got '{}', expected '{}')",
            ckpt.principal, expect.principal
        ));
    }
    if !ckpt.role.trim().eq_ignore_ascii_case(expect.role.trim()) {
        return CheckpointLoad::Invalid(format!(
            "role mismatch (got '{}', expected '{}')",
            ckpt.role, expect.role
        ));
    }
    if ckpt.scope_id.trim() != expect.scope_id.trim() || ckpt.scope_id.trim().is_empty() {
        return CheckpointLoad::Invalid(format!(
            "scope_id mismatch (got '{}', expected '{}')",
            ckpt.scope_id, expect.scope_id
        ));
    }
    if ckpt.trace_id.trim().is_empty() {
        return CheckpointLoad::Invalid("missing trace_id".into());
    }
    if let Some(want_trace) = expect.trace_id.map(str::trim).filter(|s| !s.is_empty()) {
        if ckpt.trace_id.trim() != want_trace {
            return CheckpointLoad::Invalid(format!(
                "trace_id mismatch (got '{}', expected '{want_trace}')",
                ckpt.trace_id
            ));
        }
    }
    let want_part = partition.map(CheckpointPartition::key);
    if ckpt.partition_key.as_deref() != want_part.as_deref() {
        return CheckpointLoad::Invalid(format!(
            "partition mismatch (got {:?}, expected {:?})",
            ckpt.partition_key, want_part
        ));
    }
    if let Some(part) = partition {
        if let Err(err) = TrustedConfig::validate_partition(
            &part.store_alias,
            &part.trust_tier,
            &part.acl_hash,
        ) {
            return CheckpointLoad::Invalid(err);
        }
        if let Some(ref tp) = ckpt.tape_path {
            if sanitize_partition_tape_key(tp, part).is_none() {
                return CheckpointLoad::Invalid("invalid partition-relative tape_path".into());
            }
        }
        if part.is_shared() && (ckpt.cwd.is_some() || ckpt.dirty_files.is_some()) {
            return CheckpointLoad::Invalid("shared checkpoint must not contain host paths".into());
        }
    }
    CheckpointLoad::Valid(Box::new(ckpt))
}

/// Best-effort removal of a checkpoint file (ignores `NotFound`).
pub fn remove_checkpoint(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            eprintln!("[checkpoint] failed to remove {}: {e}", path.display());
            false
        }
    }
}

/// Best-effort removal of `<spawn_state_dir>/<principal>/impromptu/pause_checkpoint.json`.
pub fn remove_checkpoint_for_principal(spawn_state_dir: Option<&Path>, principal: &str) -> bool {
    let Some(path) = spawn_state_dir.and_then(|d| checkpoint_path_for_principal(d, principal)) else {
        return false;
    };
    remove_checkpoint(&path)
}

/// Removes `path` only when it still holds `expected_trace_id` (or is unreadable/corrupt), avoiding
/// deleting a newer checkpoint written by a freshly respawned child.
pub fn remove_checkpoint_if_trace(path: &Path, expected_trace_id: &str) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_CHECKPOINT_FILE_BYTES {
        return remove_checkpoint(path);
    }
    let Ok(raw) = std::fs::read(path) else {
        return false;
    };
    match serde_json::from_slice::<PauseCheckpoint>(&raw) {
        Ok(ckpt) if ckpt.trace_id.trim() != expected_trace_id.trim() => false,
        _ => remove_checkpoint(path),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut iter = s.char_indices();
    match iter.nth(max_chars) {
        None => s.to_string(),
        Some((idx, _)) => {
            let mut out = s[..idx].to_string();
            out.push('…');
            out
        }
    }
}

fn is_extra_sensitive_key(key: &str) -> bool {
    let norm: String = key
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect();
    EXTRA_SENSITIVE_KEY_SUFFIXES
        .iter()
        .any(|sfx| norm.ends_with(sfx) && norm.len() > sfx.len())
}

/// Scrubs `KEY=VAL` (for `*_TOKEN` / `TOKEN` / `*_SECRET` / etc.) and `--flag VAL` / `--flag=VAL`
/// patterns that appear inline inside shell-command strings in addition to
/// `core::redact::redact_secrets`.
fn scrub_inline_cli_secrets(input: &str) -> String {
    let base = redact_secrets(input);
    if !base.contains('=') && !base.contains("--") {
        return base;
    }
    let mut out = String::with_capacity(base.len());
    let mut redact_next = false;
    let mut idx = 0usize;
    let bytes = base.as_bytes();
    while idx < bytes.len() {
        let ws_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        out.push_str(&base[ws_start..idx]);
        if idx >= bytes.len() {
            break;
        }
        let tok_start = idx;
        let mut quote: Option<u8> = None;
        while idx < bytes.len() {
            let b = bytes[idx];
            match quote {
                Some(q) if b == b'\\' && q == b'"' && idx + 1 < bytes.len() => idx += 2,
                Some(q) if b == q => {
                    quote = None;
                    idx += 1;
                }
                Some(_) => idx += 1,
                None if b == b'\'' || b == b'"' => {
                    quote = Some(b);
                    idx += 1;
                }
                None if b.is_ascii_whitespace() => break,
                None => idx += 1,
            }
        }
        let tok = &base[tok_start..idx];
        if redact_next {
            out.push_str(REDACTED);
            redact_next = false;
            continue;
        }
        let low = tok.to_ascii_lowercase();
        if SENSITIVE_CLI_FLAGS.contains(&low.as_str()) {
            out.push_str(tok);
            redact_next = true;
            continue;
        }
        if let Some((k, v)) = tok.split_once('=') {
            let k_low = k.to_ascii_lowercase();
            let k_clean = k_low.trim_start_matches('-');
            let is_secret_lhs = SENSITIVE_CLI_FLAGS.contains(&k_low.as_str())
                || EXTRA_SENSITIVE_ARG_KEYS.contains(&k_clean)
                || is_extra_sensitive_key(k_clean);
            if is_secret_lhs && !v.is_empty() && !v.starts_with('$') && v != REDACTED {
                out.push_str(k);
                out.push('=');
                out.push_str(REDACTED);
                continue;
            }
        }
        out.push_str(tok);
    }
    out
}

fn compact_and_scrub_value(val: Value) -> Value {
    match val {
        Value::String(s) => Value::String(scrub_inline_cli_secrets(&s)),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(compact_and_scrub_value).collect())
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_extra_sensitive_key(&k) {
                    let rv = match v {
                        Value::Null => Value::Null,
                        Value::String(ref s) if s.trim().is_empty() => v,
                        Value::Array(ref a) if a.is_empty() => v,
                        Value::Object(ref o) if o.is_empty() => v,
                        _ => Value::String(REDACTED.into()),
                    };
                    out.insert(k, rv);
                    continue;
                }
                let is_bulk = BULK_ARG_FIELDS.iter().any(|b| k.eq_ignore_ascii_case(b));
                let rv = match v {
                    Value::String(s) if is_bulk => {
                        let char_len = s.chars().count();
                        if char_len > MAX_BULK_ARG_FIELD_CHARS {
                            Value::String(format!("<{char_len} chars omitted>"))
                        } else {
                            Value::String(scrub_inline_cli_secrets(&s))
                        }
                    }
                    other => compact_and_scrub_value(other),
                };
                out.insert(k, rv);
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Produces a bounded, secret-redacted single-line summary of tool-call arguments.
pub fn summarize_tool_args(args: &Value) -> String {
    if args.is_null() {
        return String::new();
    }
    if let Value::Object(m) = args {
        if m.is_empty() {
            return "{}".into();
        }
    }
    let redacted = redact_json_with_extra_keys(args, EXTRA_SENSITIVE_ARG_KEYS);
    let scrubbed = compact_and_scrub_value(redacted);
    let rendered = match serde_json::to_string(&scrubbed) {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    let single_line: String = rendered
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    truncate_chars(&single_line, MAX_TOOL_ARG_SUMMARY_CHARS)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VcsKind {
    Jj,
    Git,
}

fn detect_vcs(cwd: &Path) -> Option<VcsKind> {
    for dir in cwd.ancestors().take(MAX_VCS_ANCESTOR_DEPTH) {
        if dir.join(".jj").is_dir() {
            return Some(VcsKind::Jj);
        }
        if dir.join(".git").exists() {
            return Some(VcsKind::Git);
        }
    }
    None
}

async fn run_bounded_vcs_cmd(
    mut cmd: tokio::process::Command,
    cwd: &Path,
    timeout: Duration,
    max_bytes: u64,
) -> Option<(Vec<u8>, bool)> {
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    let stdout = child.stdout.take()?;
    let collect = async {
        let mut buf = Vec::new();
        let mut limited = stdout.take(max_bytes);
        if limited.read_to_end(&mut buf).await.is_err() {
            return None;
        }
        let hit_byte_cap = buf.len() as u64 >= max_bytes;
        if hit_byte_cap {
            return Some((buf, true));
        }
        let status = child.wait().await.ok()?;
        status.success().then_some((buf, false))
    };
    let Some((buf, hit_byte_cap)) = tokio::time::timeout(timeout, collect).await.ok().flatten()
    else {
        #[cfg(unix)]
        if let Some(pgid) = pid {
            let _ = crate::local_io::signal_process_group_kill(pgid);
        }
        let _ = child.start_kill();
        return None;
    };
    if hit_byte_cap {
        #[cfg(unix)]
        if let Some(pgid) = pid {
            let _ = crate::local_io::signal_process_group_kill(pgid);
        }
        let _ = child.start_kill();
    }
    Some((buf, hit_byte_cap))
}

/// Captures a bounded dirty workspace file list using `jj` or `git` with a strict timeout.
///
/// Returns `(None, false)` when `cwd` is not a `jj`/`git` workspace, when the VCS binary is
/// unavailable or exits non-zero, or when the scan exceeds `timeout` (killing the spawned child
/// process group immediately so shutdown never stalls past `TimeoutStopSec`).
pub async fn capture_dirty_files_with_timeout(
    cwd: &Path,
    timeout: Duration,
) -> (Option<Vec<String>>, bool) {
    if !cwd.is_dir() {
        return (None, false);
    }
    let Some(vcs) = detect_vcs(cwd) else {
        return (None, false);
    };
    let cmd = match vcs {
        VcsKind::Jj => {
            let mut c = tokio::process::Command::new("jj");
            c.args(["diff", "--summary", "--no-pager", "--color=never"]);
            c
        }
        VcsKind::Git => {
            let mut c = tokio::process::Command::new("git");
            c.args(["status", "--porcelain=v1", "--untracked-files=normal"]);
            c.env("GIT_OPTIONAL_LOCKS", "0");
            c
        }
    };
    let Some((buf, hit_byte_cap)) =
        run_bounded_vcs_cmd(cmd, cwd, timeout, MAX_DIRTY_STDOUT_BYTES).await
    else {
        return (None, false);
    };
    let text = String::from_utf8_lossy(&buf);
    let mut files = Vec::new();
    let mut truncated = hit_byte_cap;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if files.len() >= MAX_DIRTY_FILES {
            truncated = true;
            break;
        }
        files.push(truncate_chars(&redact_secrets(line), MAX_DIRTY_PATH_CHARS));
    }
    (Some(files), truncated)
}

/// Captures a short, bounded VCS working-copy revision identifier (`jj` change ID or `git` HEAD)
/// with a strict timeout, returning `None` outside a supported checkout or on error/timeout.
pub async fn capture_workspace_rev_with_timeout(cwd: &Path, timeout: Duration) -> Option<String> {
    if !cwd.is_dir() {
        return None;
    }
    let vcs = detect_vcs(cwd)?;
    let cmd = match vcs {
        VcsKind::Jj => {
            let mut c = tokio::process::Command::new("jj");
            c.args([
                "log",
                "-r",
                "@",
                "--no-graph",
                "--no-pager",
                "--color=never",
                "--ignore-working-copy",
                "-T",
                "change_id.short()",
            ]);
            c
        }
        VcsKind::Git => {
            let mut c = tokio::process::Command::new("git");
            c.args(["rev-parse", "--short=12", "HEAD"]);
            c.env("GIT_OPTIONAL_LOCKS", "0");
            c
        }
    };
    let (buf, _) = run_bounded_vcs_cmd(cmd, cwd, timeout, 256).await?;
    let line = String::from_utf8_lossy(&buf).lines().next()?.trim().to_string();
    if line.is_empty() || line.chars().any(char::is_control) {
        return None;
    }
    Some(truncate_chars(&redact_secrets(&line), MAX_SHORT_FIELD_CHARS))
}

/// Formats a concise, structured rehydration brief to prepend to the resumed agent's user prompt.
pub fn format_rehydration_brief(ckpt: &PauseCheckpoint) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "### Pause Checkpoint Rehydration (reason: `{}`, trace: `{}`)",
        ckpt.shutdown_reason.as_str(),
        ckpt.trace_id
    );
    let _ = writeln!(
        out,
        "- Interrupted at: turn {}, step {}, phase `{}` (saved_at_ms: {})",
        ckpt.turn,
        ckpt.step,
        ckpt.phase.as_str(),
        ckpt.created_at_ms
    );
    if ckpt.workspace_id.is_some() || ckpt.cwd.is_some() {
        let ws = ckpt.workspace_id.as_deref().unwrap_or("none");
        let cwd = ckpt.cwd.as_deref().unwrap_or("unknown");
        let _ = writeln!(out, "- Workspace: id=`{ws}`, cwd=`{cwd}`");
    }
    if let Some(ref cl) = ckpt.pending_cl {
        let _ = writeln!(out, "- Last-known pending change: `{cl}`");
    }
    if let Some(ref af) = ckpt.active_form {
        let _ = writeln!(out, "- Active status: {af}");
    }
    if !ckpt.steps.is_empty() {
        out.push_str("- Checklist state:\n");
        for item in &ckpt.steps {
            let _ = writeln!(out, "  - {item}");
        }
    }
    if !ckpt.interrupted_tools.is_empty() {
        out.push_str("- Interrupted in-flight tool call(s):\n");
        for tc in &ckpt.interrupted_tools {
            if tc.args_summary.is_empty() {
                let _ = writeln!(out, "  - `{}`", tc.name);
            } else {
                let _ = writeln!(out, "  - `{}` args={}", tc.name, tc.args_summary);
            }
        }
        out.push_str(
            "- IMPORTANT: Before re-running any interrupted side-effecting tool (edits, shell \
             commands, VCS commits/uploads, or external writes), inspect current workspace and \
             pending-change state so you do not duplicate a half-completed mutation.\n",
        );
    } else if ckpt.phase == InterruptedPhase::ModelCall {
        out.push_str(
            "- Interrupted mid-model-response (no partial assistant output was committed); \
             continue from the prior completed tape messages.\n",
        );
    }
    match &ckpt.dirty_files {
        Some(files) if files.is_empty() => {
            out.push_str("- Dirty workspace files: (clean)\n");
        }
        Some(files) => {
            let suffix = if ckpt.dirty_files_truncated { " (truncated)" } else { "" };
            let _ = writeln!(out, "- Dirty workspace files{suffix}:");
            for f in files {
                let _ = writeln!(out, "  - `{f}`");
            }
        }
        None => {
            out.push_str("- Dirty workspace files: unavailable (check workspace status directly)\n");
        }
    }
    out.trim_end().to_string()
}

/// Asynchronous Store-free probe returning `true` when the supervisor (and backing Store, if any)
/// is currently reachable and alive.
pub type SupervisorProbeFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Monotonic supervisor-absence lease configuration for detached pool agents.
#[derive(Clone)]
pub struct SupervisorLeaseConfig {
    pub lease: Duration,
    pub poll_interval: Duration,
    pub probe_timeout: Duration,
    pub probe: SupervisorProbeFn,
}

impl SupervisorLeaseConfig {
    /// Builds a lease config with bounded `poll_interval` and `probe_timeout` derived from `lease`.
    pub fn new(lease: Duration, probe: SupervisorProbeFn) -> Self {
        let lease = lease.max(Duration::from_millis(1));
        let poll_interval =
            (lease / 12).clamp(MIN_LEASE_POLL_INTERVAL, MAX_LEASE_POLL_INTERVAL).min(lease);
        let probe_timeout =
            (lease / 4).clamp(MIN_LEASE_PROBE_TIMEOUT, MAX_LEASE_PROBE_TIMEOUT).min(lease);
        Self { lease, poll_interval, probe_timeout, probe }
    }
}

/// Strictly parses an optional [`ENV_SUPERVISOR_LEASE_MS`] value, defaulting to
/// [`DEFAULT_SUPERVISOR_LEASE`] when unset or blank and rejecting `0` or non-integer values.
pub fn parse_supervisor_lease_ms(raw: Option<&str>) -> Result<Duration, String> {
    let Some(s) = opt_trimmed(raw) else {
        return Ok(DEFAULT_SUPERVISOR_LEASE);
    };
    let ms = s.parse::<u64>().ok().filter(|&n| n > 0).ok_or_else(|| {
        format!(
            "invalid {ENV_SUPERVISOR_LEASE_MS}='{s}': expected a positive integer number of milliseconds"
        )
    })?;
    Ok(Duration::from_millis(ms))
}

/// Reads and strictly validates [`ENV_SUPERVISOR_LEASE_MS`] from the process environment.
pub fn supervisor_lease_from_env() -> Result<Duration, String> {
    parse_supervisor_lease_ms(std::env::var(ENV_SUPERVISOR_LEASE_MS).ok().as_deref())
}

/// Returns `true` when the current process environment identifies a detached ephemeral pool child
/// (`IMP_DIE_WITH_PARENT=0`, non-empty `IMP_POOL_ROLE` and `IMP_SCOPE_ID`, and lifecycle not
/// `standing`).
pub fn is_detached_pool_child_env() -> bool {
    std::env::var(ENV_DIE_WITH_PARENT).ok().as_deref() == Some("0")
        && opt_trimmed(std::env::var(ENV_POOL_ROLE).ok().as_deref()).is_some()
        && opt_trimmed(std::env::var(ENV_SCOPE_ID).ok().as_deref()).is_some()
        && !opt_trimmed(std::env::var(ENV_POOL_LIFECYCLE).ok().as_deref())
            .is_some_and(|lc| lc.eq_ignore_ascii_case("standing"))
}

/// Configuration for installing the pause-checkpoint and supervisor-lease tracker on an ephemeral
/// pool agent `Context`.
#[derive(Clone)]
pub struct PauseCheckpointConfig {
    pub principal: String,
    pub role: String,
    pub scope_kind: Option<String>,
    pub scope_id: String,
    pub trace_id: String,
    pub session_id: Option<String>,
    pub workspace_id: Option<String>,
    pub pending_cl: Option<String>,
    pub checkpoint_path: PathBuf,
    pub dirty_scan_timeout: Duration,
    /// When `true` (`scoped` pool agents), atomically writes `pause_checkpoint.json` on pause.
    /// When `false` (detached `oneshot` pool agents), pauses and exits cleanly without writing a
    /// scoped checkpoint sidecar.
    pub write_checkpoint: bool,
    /// When `true`, spawns a background `SIGTERM`/`SIGINT` listener on `app.start` (outside
    /// `ctx.source` so single-shot `run -p` keeps an empty background-source set).
    pub listen_signals: bool,
    /// Optional monotonic supervisor-absence lease armed on `app.start` (outside `ctx.source`).
    pub supervisor_lease: Option<SupervisorLeaseConfig>,
    /// Optional callback fired synchronously when a pause begins (e.g. `Store::cancel_reconnect`).
    pub on_pause: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl PauseCheckpointConfig {
    /// Builds a config from `IMP_POOL_*` / `IMP_SCOPE_*` process environment variables when the
    /// current process is a `scoped` pool agent or a detached (`IMP_DIE_WITH_PARENT=0`) `oneshot`
    /// pool agent. Returns `None` for non-pool, `standing`, or non-detached `oneshot` agents.
    pub fn from_env(
        principal: &str,
        on_pause: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Option<Self> {
        let bare = bare_principal(principal);
        if bare.is_empty() {
            return None;
        }
        let role = opt_trimmed(std::env::var(ENV_POOL_ROLE).ok().as_deref())?;
        let scope_id = opt_trimmed(std::env::var(ENV_SCOPE_ID).ok().as_deref())?;
        let lc = opt_trimmed(std::env::var(ENV_POOL_LIFECYCLE).ok().as_deref());
        let is_scoped = lc.as_deref().is_none_or(|v| v.eq_ignore_ascii_case("scoped"));
        let is_detached_oneshot = lc.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("oneshot"))
            && std::env::var(ENV_DIE_WITH_PARENT).ok().as_deref() == Some("0");
        if !is_scoped && !is_detached_oneshot {
            return None;
        }
        let trace_id = if is_scoped {
            opt_trimmed(std::env::var(ENV_POOL_TRACE_ID).ok().as_deref())?
        } else {
            opt_trimmed(std::env::var(ENV_POOL_TRACE_ID).ok().as_deref()).unwrap_or_default()
        };
        Some(Self {
            principal: bare.to_string(),
            role: role.to_ascii_lowercase(),
            scope_kind: opt_trimmed(std::env::var(ENV_SCOPE_KIND).ok().as_deref()),
            scope_id,
            trace_id,
            session_id: opt_trimmed(std::env::var(ENV_SESSION_ID).ok().as_deref()),
            workspace_id: opt_trimmed(std::env::var(ENV_WORKSPACE_ID).ok().as_deref()),
            pending_cl: opt_trimmed(std::env::var(ENV_PENDING_CL).ok().as_deref()),
            checkpoint_path: checkpoint_path_in_state_dir(&state_dir()),
            dirty_scan_timeout: DEFAULT_DIRTY_SCAN_TIMEOUT,
            write_checkpoint: is_scoped,
            listen_signals: true,
            supervisor_lease: None,
            on_pause,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CheckpointIdentity<'a> {
    pub principal: &'a str,
    pub role: &'a str,
    pub scope_kind: Option<&'a str>,
    pub scope_id: &'a str,
    pub trace_id: &'a str,
    pub session_id: Option<&'a str>,
}

#[derive(Debug)]
pub(crate) struct TrackerState {
    partition: Option<CheckpointPartition>,
    cwd: Option<String>,
    tape_path: Option<String>,
    workspace_id: Option<String>,
    pending_cl: Option<String>,
    active_form: Option<String>,
    steps: Vec<String>,
    in_turn: bool,
    turn: u64,
    step: u64,
    phase: InterruptedPhase,
    completed_steps_in_run: u64,
    completed_tool_calls_in_run: u64,
    in_flight_tools: BTreeMap<String, InterruptedToolCall>,
    anon_tool_seq: u64,
    should_checkpoint: bool,
}

impl TrackerState {
    fn new(cfg: &PauseCheckpointConfig) -> Self {
        Self::with_seed(cfg.workspace_id.clone(), cfg.pending_cl.clone())
    }

    pub(crate) fn with_seed(workspace_id: Option<String>, pending_cl: Option<String>) -> Self {
        Self {
            partition: None,
            cwd: std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned()),
            tape_path: None,
            workspace_id,
            pending_cl,
            active_form: None,
            steps: Vec::new(),
            in_turn: false,
            turn: 0,
            step: 0,
            phase: InterruptedPhase::Idle,
            completed_steps_in_run: 0,
            completed_tool_calls_in_run: 0,
            in_flight_tools: BTreeMap::new(),
            anon_tool_seq: 0,
            should_checkpoint: false,
        }
    }

    pub(crate) fn new_partitioned(partition: CheckpointPartition) -> Self {
        Self {
            partition: Some(partition),
            cwd: None,
            tape_path: None,
            workspace_id: None,
            pending_cl: None,
            active_form: None,
            steps: Vec::new(),
            in_turn: false,
            turn: 0,
            step: 0,
            phase: InterruptedPhase::Idle,
            completed_steps_in_run: 0,
            completed_tool_calls_in_run: 0,
            in_flight_tools: BTreeMap::new(),
            anon_tool_seq: 0,
            should_checkpoint: false,
        }
    }

    #[cfg(feature = "store")]
    pub(crate) fn is_in_turn(&self) -> bool {
        self.in_turn
    }

    pub(crate) fn on_turn_start(&mut self, pl: &Value, ctx: Option<&Context>) {
        self.in_turn = true;
        self.should_checkpoint = false;
        self.turn = pl["turn"].as_u64().unwrap_or_else(|| self.turn.saturating_add(1));
        self.step = 0;
        self.phase = InterruptedPhase::BetweenSteps;
        self.in_flight_tools.clear();
        if !self.partition.as_ref().is_some_and(CheckpointPartition::is_shared) {
            if let Some(cwd) = opt_trimmed(pl["cwd"].as_str()) {
                self.cwd = Some(cwd);
            }
        }
        self.capture_tape_path(ctx);
    }

    pub(crate) fn on_step_start(&mut self, pl: &Value, ctx: Option<&Context>) {
        self.step = pl["step"].as_u64().unwrap_or_else(|| self.step.saturating_add(1));
        self.phase = InterruptedPhase::ModelCall;
        // Clear any tool call denied before `tool.done` in an earlier step.
        self.in_flight_tools.clear();
        self.capture_tape_path(ctx);
    }

    pub(crate) fn on_step_done(&mut self, pl: &Value) {
        if pl.get("error").is_none_or(Value::is_null) {
            self.completed_steps_in_run = self.completed_steps_in_run.saturating_add(1);
        }
        if self.in_flight_tools.is_empty() {
            self.phase = InterruptedPhase::BetweenSteps;
        }
    }

    pub(crate) fn on_tool_call(
        &mut self,
        scope_id: &str,
        name: String,
        raw_id: String,
        args: &Value,
        summary: String,
    ) {
        self.observe_task_metadata(scope_id, &name, args);
        let key = if raw_id.is_empty() {
            self.anon_tool_seq = self.anon_tool_seq.saturating_add(1);
            format!("__anon_{}", self.anon_tool_seq)
        } else {
            raw_id.clone()
        };
        self.in_flight_tools
            .insert(key, InterruptedToolCall { id: raw_id, name, args_summary: summary });
        self.phase = InterruptedPhase::ToolCall;
    }

    pub(crate) fn on_tool_done(&mut self, pl: &Value) {
        let id = pl["call"]["id"].as_str().unwrap_or("").trim();
        if !id.is_empty() {
            self.in_flight_tools.remove(id);
        } else if let Some(name) = pl["call"]["name"].as_str() {
            if let Some(k) =
                self.in_flight_tools.iter().find(|(_, v)| v.name == name).map(|(k, _)| k.clone())
            {
                self.in_flight_tools.remove(&k);
            }
        }
        if pl["ok"].as_bool() == Some(true) {
            self.completed_tool_calls_in_run = self.completed_tool_calls_in_run.saturating_add(1);
        }
        if self.in_flight_tools.is_empty() {
            self.phase = InterruptedPhase::BetweenSteps;
        }
    }

    pub(crate) fn clear_turn(&mut self) {
        self.in_turn = false;
        self.phase = InterruptedPhase::Idle;
        self.in_flight_tools.clear();
    }

    pub(crate) fn build_snapshot(
        &self,
        ident: CheckpointIdentity<'_>,
        reason: ShutdownReason,
    ) -> PauseCheckpoint {
        let interrupted_tools: Vec<InterruptedToolCall> =
            self.in_flight_tools.values().take(MAX_INTERRUPTED_TOOLS).cloned().collect();
        let phase = if !interrupted_tools.is_empty() {
            InterruptedPhase::ToolCall
        } else {
            self.phase
        };
        let created_at_ms =
            SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let mut ckpt = PauseCheckpoint {
            schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
            principal: ident.principal.to_string(),
            role: ident.role.to_string(),
            scope_kind: ident.scope_kind.map(str::to_string),
            scope_id: ident.scope_id.to_string(),
            trace_id: ident.trace_id.to_string(),
            session_id: ident.session_id.map(str::to_string),
            tape_path: self.tape_path.clone(),
            cwd: self.cwd.clone(),
            workspace_id: self.workspace_id.clone(),
            pending_cl: self.pending_cl.clone(),
            active_form: self.active_form.clone(),
            steps: self.steps.clone(),
            turn: self.turn,
            step: self.step,
            phase,
            completed_steps_in_run: self.completed_steps_in_run,
            completed_tool_calls_in_run: self.completed_tool_calls_in_run,
            interrupted_tools,
            dirty_files: None,
            dirty_files_truncated: false,
            partition_key: None,
            shutdown_reason: reason,
            created_at_ms,
        };
        if let Some(ref part) = self.partition {
            if part.is_shared() {
                ckpt.session_id = None;
            }
            strip_shared_host_fields(&mut ckpt, part);
        }
        ckpt
    }

    pub(crate) fn capture_tape_path(&mut self, ctx: Option<&Context>) {
        if let Some(p) = ctx
            .and_then(|c| impromptu_core::agent::model::read_turn_plugin_state(c, "tape"))
            .as_ref()
            .and_then(|v| v.get("path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match self.partition {
                Some(ref part) => {
                    if let Some(rel) = sanitize_partition_tape_key(p, part) {
                        self.tape_path = Some(rel);
                    }
                }
                None => self.tape_path = Some(p.to_string()),
            }
        }
    }

    fn observe_task_metadata(&mut self, scope_id: &str, tool_name: &str, args: &Value) {
        if scope_id.is_empty()
            || !matches!(
                tool_name,
                "task_update" | "node_put" | "node_update" | "node_patch" | "store_update"
            )
        {
            return;
        }
        let target_id = args
            .get("task_id")
            .or_else(|| args.get("id"))
            .or_else(|| args.get("node_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match target_id {
            Some(raw_id) => {
                let norm = raw_id.strip_prefix("node:").unwrap_or(raw_id);
                if norm != scope_id {
                    return;
                }
            }
            // `node_put` without an explicit `id` creates a new unrelated node (e.g. a post).
            None if tool_name == "node_put" => return,
            None => {}
        }
        self.apply_metadata_object(args);
        if let Some(body) = args.get("body").or_else(|| args.get("patch")) {
            self.apply_metadata_object(body);
        }
    }

    fn apply_metadata_object(&mut self, obj: &Value) {
        let Some(map) = obj.as_object() else {
            return;
        };
        if let Some(Value::String(af)) = map.get("active_form") {
            let t = af.trim();
            self.active_form = if t.is_empty() {
                None
            } else {
                Some(truncate_chars(&redact_secrets(t), MAX_ACTIVE_FORM_CHARS))
            };
        }
        if let Some(Value::Array(arr)) = map.get("steps") {
            self.steps = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(MAX_STEPS_ITEMS)
                .map(|s| truncate_chars(&redact_secrets(s), MAX_STEP_ITEM_CHARS))
                .collect();
        }
        if extract_submitted_change_id(obj).is_some() {
            self.pending_cl = None;
        } else if let Some((_, val)) = select_change_field(obj, "pending_change", "pending_cl") {
            if let Some(tok) = extract_change_value_token(val) {
                self.pending_cl = Some(truncate_chars(&redact_secrets(&tok), MAX_SHORT_FIELD_CHARS));
            }
        } else if map.contains_key("pending_change") || map.contains_key("pending_cl") {
            self.pending_cl = None;
        }
        if let Some(Value::String(ws)) = map.get("workspace_id") {
            let t = ws.trim();
            if !t.is_empty() {
                self.workspace_id = Some(truncate_chars(t, MAX_SHORT_FIELD_CHARS));
            }
        }
    }
}

const CHANGE_OBJECT_KEYS: &[&str] = &[
    "id",
    "cl",
    "change_id",
    "number",
    "change_ref",
    "revision",
    "rev_id",
    "rev",
    "commit",
    "ref",
];

fn is_empty_change_value(val: &Value) -> bool {
    matches!(val, Value::Null) || matches!(val, Value::String(s) if s.trim().is_empty())
}

/// Selects the first non-null, non-blank change field from `body`, preferring `canonical` over
/// `legacy` so a malformed canonical value never silently falls back to a stale legacy key.
pub fn select_change_field<'a>(
    body: &'a Value,
    canonical: &'static str,
    legacy: &'static str,
) -> Option<(&'static str, &'a Value)> {
    [canonical, legacy]
        .into_iter()
        .find_map(|key| body.get(key).filter(|v| !is_empty_change_value(v)).map(|v| (key, v)))
}

fn extract_scalar_change_token(val: &Value) -> Option<String> {
    match val {
        Value::Number(n) => n.as_u64().filter(|&v| v > 0).map(|v| v.to_string()),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t.bytes().all(|b| b == b'0') || t.contains('\0') {
                return None;
            }
            let low = t.to_ascii_lowercase();
            if let Some(rest) = low.strip_prefix("cl/").or_else(|| low.strip_prefix('#')) {
                let r = rest.trim();
                if r.is_empty() || r.bytes().all(|b| b == b'0') {
                    return None;
                }
            }
            Some(t.to_string())
        }
        _ => None,
    }
}

/// Extracts a raw, NUL-free change token from a positive integer, non-empty string, or 1-level
/// structured change object (checking the first non-empty key in `CHANGE_OBJECT_KEYS`).
pub fn extract_change_value_token(val: &Value) -> Option<String> {
    match val {
        Value::Object(obj) => CHANGE_OBJECT_KEYS
            .iter()
            .find_map(|k| obj.get(*k).filter(|v| !is_empty_change_value(v)))
            .and_then(extract_scalar_change_token),
        other => extract_scalar_change_token(other),
    }
}

/// Extracts a raw pending change token from a task `body`, preferring canonical `pending_change`
/// over legacy `pending_cl`.
pub fn extract_pending_change_id(body: &Value) -> Option<String> {
    select_change_field(body, "pending_change", "pending_cl")
        .and_then(|(_, v)| extract_change_value_token(v))
}

/// Extracts a raw submitted change token from a task `body`, preferring canonical
/// `submitted_change` over legacy `submitted_cl`.
pub fn extract_submitted_change_id(body: &Value) -> Option<String> {
    select_change_field(body, "submitted_change", "submitted_cl")
        .and_then(|(_, v)| extract_change_value_token(v))
}

#[derive(Debug)]
pub(crate) struct PartitionedTracker {
    primary: TrackerState,
    partitions: BTreeMap<CheckpointPartition, TrackerState>,
    active: Option<CheckpointPartition>,
    pending_write: Option<Option<CheckpointPartition>>,
    shutdown_reason: Option<ShutdownReason>,
}

impl PartitionedTracker {
    pub(crate) fn new(primary: TrackerState) -> Self {
        Self {
            primary,
            partitions: BTreeMap::new(),
            active: None,
            pending_write: None,
            shutdown_reason: None,
        }
    }

    pub(crate) fn slot(&self, part: Option<&CheckpointPartition>) -> Option<&TrackerState> {
        match part {
            None => Some(&self.primary),
            Some(p) => self.partitions.get(p),
        }
    }

    pub(crate) fn slot_mut(&mut self, part: Option<&CheckpointPartition>) -> &mut TrackerState {
        let Some(p) = part else {
            return &mut self.primary;
        };
        if !self.partitions.contains_key(p) {
            while self.partitions.len() >= MAX_TRACKED_PARTITIONS {
                let victim = self
                    .partitions
                    .iter()
                    .find(|(_, s)| !s.in_turn && !s.should_checkpoint)
                    .map(|(k, _)| k.clone());
                match victim {
                    Some(k) => {
                        self.partitions.remove(&k);
                    }
                    None => {
                        self.partitions.pop_first();
                    }
                }
            }
        }
        self.partitions
            .entry(p.clone())
            .or_insert_with(|| TrackerState::new_partitioned(p.clone()))
    }

    pub(crate) fn snapshot_for(
        &self,
        part: Option<&CheckpointPartition>,
        ident: CheckpointIdentity<'_>,
        reason: ShutdownReason,
    ) -> (bool, PauseCheckpoint) {
        match self.slot(part) {
            Some(s) => (s.in_turn, s.build_snapshot(ident, reason)),
            None => {
                let empty = match part {
                    Some(p) => TrackerState::new_partitioned(p.clone()),
                    None => TrackerState::with_seed(None, None),
                };
                (false, empty.build_snapshot(ident, reason))
            }
        }
    }
}

struct PauseCheckpointInner {
    cfg: PauseCheckpointConfig,
    queue: EventQueue,
    state: Mutex<PartitionedTracker>,
    bg_stop: Mutex<Option<CancellationToken>>,
    pause_requested: AtomicBool,
    checkpoint_written: AtomicBool,
    clean_pause_exit: AtomicBool,
}

impl PauseCheckpointInner {
    fn fire_on_pause(&self) {
        if let Some(ref cb) = self.cfg.on_pause {
            cb();
        }
    }

    fn stop_background_watchers(&self) {
        if let Some(tok) = lock_or_recover(&self.bg_stop).take() {
            tok.cancel();
        }
    }

    fn arm_background_watchers(self: &Arc<Self>) {
        if !self.cfg.listen_signals && self.cfg.supervisor_lease.is_none() {
            return;
        }
        self.stop_background_watchers();
        let tok = CancellationToken::new();
        *lock_or_recover(&self.bg_stop) = Some(tok.clone());
        if self.cfg.listen_signals {
            // Register the OS signal stream synchronously before spawning so there is no gap after
            // `app.start` returns.
            let sig_fut = wait_shutdown_signal();
            let inner = Arc::clone(self);
            let sig_tok = tok.clone();
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = sig_tok.cancelled() => {}
                    _ = sig_fut => {
                        inner.request_pause(ShutdownReason::Sigterm);
                    }
                }
            });
        }
        if let Some(ref lease_cfg) = self.cfg.supervisor_lease {
            let inner = Arc::clone(self);
            let cfg = lease_cfg.clone();
            tokio::spawn(run_supervisor_lease_loop(inner, cfg, tok));
        }
    }

    fn request_pause(&self, reason: ShutdownReason) {
        self.pause_requested.store(true, Ordering::Release);
        {
            let mut st = lock_or_recover(&self.state);
            st.shutdown_reason.get_or_insert(reason);
        }
        self.fire_on_pause();
        self.queue.push(
            Event::new(
                "shutdown",
                json!({
                    "force": true,
                    "reason": reason.as_str(),
                    "pause_checkpoint": self.cfg.write_checkpoint,
                }),
            )
            .with_priority(PAUSE_SHUTDOWN_EVENT_PRIORITY),
        );
    }

    fn identity(&self) -> CheckpointIdentity<'_> {
        CheckpointIdentity {
            principal: &self.cfg.principal,
            role: &self.cfg.role,
            scope_kind: self.cfg.scope_kind.as_deref(),
            scope_id: &self.cfg.scope_id,
            trace_id: &self.cfg.trace_id,
            session_id: self.cfg.session_id.as_deref(),
        }
    }

    fn snapshot_for_write(
        &self,
        ctx: Option<&Context>,
    ) -> Option<(Option<CheckpointPartition>, PauseCheckpoint)> {
        let ctx_part = CheckpointPartition::from_ctx(ctx).ok();
        let mut st = lock_or_recover(&self.state);
        let target = st.pending_write.clone().unwrap_or_else(|| st.active.clone());
        if ctx_part.as_ref() == Some(&target) {
            st.slot_mut(target.as_ref()).capture_tape_path(ctx);
        }
        let reason_opt = st.shutdown_reason;
        let slot = st.slot(target.as_ref())?;
        let write = slot.should_checkpoint || (slot.in_turn && reason_opt.is_some());
        if !write {
            return None;
        }
        let reason = reason_opt.unwrap_or(ShutdownReason::GracefulShutdown);
        Some((target, slot.build_snapshot(self.identity(), reason)))
    }
}

async fn run_supervisor_lease_loop(
    inner: Arc<PauseCheckpointInner>,
    cfg: SupervisorLeaseConfig,
    stop: CancellationToken,
) {
    let mut last_alive = tokio::time::Instant::now();
    let mut next_probe_at = last_alive + cfg.poll_interval;
    loop {
        let deadline = last_alive + cfg.lease;
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let wait_until = next_probe_at.min(deadline);
        tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep_until(wait_until) => {}
        }
        if stop.is_cancelled() {
            return;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let budget = cfg.probe_timeout.min(deadline.saturating_duration_since(now));
        let alive = tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            res = tokio::time::timeout(budget, (cfg.probe)()) => matches!(res, Ok(true)),
        };
        let after = tokio::time::Instant::now();
        if alive {
            last_alive = after;
        } else if after >= deadline {
            break;
        }
        next_probe_at = after + cfg.poll_interval;
    }
    if !stop.is_cancelled() {
        eprintln!(
            "[checkpoint] supervisor/store absent for >= {:?}; initiating graceful pause exit",
            cfg.lease
        );
        inner.request_pause(ShutdownReason::SupervisorLeaseExpired);
    }
}

/// Handle stored in `ctx.extensions` allowing programmatic pause requests (e.g. service stop or
/// supervisor-absence lease expiry) and letting `ErrorRelay` suppress bogus fatal-exit alerts on
/// cleanly checkpointed pauses.
#[derive(Clone)]
pub struct PauseCheckpointHandle {
    inner: Arc<PauseCheckpointInner>,
}

impl PauseCheckpointHandle {
    /// Initiates a graceful pause-and-checkpoint preemption of the active turn.
    pub fn request_pause(&self, reason: ShutdownReason) {
        self.inner.request_pause(reason);
    }

    /// Returns `true` once a pause has been requested or a checkpointed preemption occurred.
    pub fn is_pausing(&self) -> bool {
        self.inner.pause_requested.load(Ordering::Acquire)
    }

    /// Returns `true` once a pause checkpoint sidecar was written during shutdown.
    pub fn was_checkpointed(&self) -> bool {
        self.inner.checkpoint_written.load(Ordering::Acquire)
    }

    /// Returns `true` when this pool child completed a clean graceful pause exit: for `scoped`
    /// agents, strictly after `pause_checkpoint.json` was atomically written; for detached
    /// `oneshot` agents (`write_checkpoint == false`), after a pause shutdown was handled.
    pub fn is_clean_pause_exit(&self) -> bool {
        self.inner.clean_pause_exit.load(Ordering::Acquire)
    }

    pub fn checkpoint_path(&self) -> &Path {
        &self.inner.cfg.checkpoint_path
    }

    /// Captures a non-destructive `(in_turn, snapshot)` of the default primary partition's tracked
    /// turn state without requesting a pause, cancelling Store reconnects, or touching disk.
    pub fn snapshot_live(&self, reason: ShutdownReason) -> (bool, PauseCheckpoint) {
        self.snapshot_live_for_partition(None, reason)
    }

    /// Captures a non-destructive `(in_turn, snapshot)` for a specific [`CheckpointPartition`]
    /// (`None` selects the default primary `personal` partition).
    pub fn snapshot_live_for_partition(
        &self,
        partition: Option<&CheckpointPartition>,
        reason: ShutdownReason,
    ) -> (bool, PauseCheckpoint) {
        let st = lock_or_recover(&self.inner.state);
        st.snapshot_for(partition, self.inner.identity(), reason)
    }
}

/// Returns `true` when `err` is the turn-loop halt error produced by a graceful pause/cancel
/// that completed cleanly (atomically written checkpoint sidecar for `scoped` pool agents, or
/// clean no-checkpoint pause shutdown for detached `oneshot` pool agents).
pub fn is_checkpointed_pause_error(ctx: &Context, err: &str) -> bool {
    let is_pause_halt = impromptu_core::PreemptReason::ForceShutdown.halt_error() == Some(err)
        || impromptu_core::PreemptReason::Cancelled.halt_error() == Some(err);
    is_pause_halt
        && ctx
            .extensions
            .get::<PauseCheckpointHandle>()
            .is_some_and(|h| h.is_clean_pause_exit())
}

fn is_forked_child(ctx: Option<&Context>) -> bool {
    ctx.is_some_and(|c| c.trusted().contains_key("spawn_id"))
}

/// Installs the pause-checkpoint lifecycle hooks on `ctx` and returns its [`PauseCheckpointHandle`].
pub fn install_pause_checkpoint(
    ctx: &mut Context,
    cfg: PauseCheckpointConfig,
) -> PauseCheckpointHandle {
    let queue = ctx.event_queue.get_or_insert_with(EventQueue::default).clone();
    let state = Mutex::new(PartitionedTracker::new(TrackerState::new(&cfg)));
    let inner = Arc::new(PauseCheckpointInner {
        cfg,
        queue,
        state,
        bg_stop: Mutex::new(None),
        pause_requested: AtomicBool::new(false),
        checkpoint_written: AtomicBool::new(false),
        clean_pause_exit: AtomicBool::new(false),
    });
    let hook_id = NEXT_HOOK_ID.fetch_add(1, Ordering::Relaxed);

    let track_inner = Arc::clone(&inner);
    let mut track_fn = Func::on(
        "swarm.pause_checkpoint.track",
        [
            "app.start",
            "turn.start",
            "step.start",
            "step.done",
            "tool.call",
            "tool.done",
            "trace.event",
            "turn.done",
            "app.shutdown",
        ],
        move |inp, _| {
            let inner = Arc::clone(&track_inner);
            async move {
                let c = inp.ctx.as_deref();
                if is_forked_child(c) {
                    return Ok(Output::default());
                }
                let kind = inp.event.kind.as_str();
                let pl = &inp.event.payload;
                let part_res = CheckpointPartition::from_ctx(c);
                match kind {
                    "app.start" => {
                        if let Ok(part) = part_res {
                            lock_or_recover(&inner.state).slot_mut(part.as_ref()).capture_tape_path(c);
                        }
                        inner.arm_background_watchers();
                    }
                    "turn.start" => {
                        if let Ok(part) = part_res {
                            let mut st = lock_or_recover(&inner.state);
                            st.active = part.clone();
                            st.slot_mut(part.as_ref()).on_turn_start(pl, c);
                        }
                    }
                    "step.start" => {
                        if let Ok(part) = part_res {
                            lock_or_recover(&inner.state).slot_mut(part.as_ref()).on_step_start(pl, c);
                        }
                    }
                    "step.done" => {
                        if let Ok(part) = part_res {
                            lock_or_recover(&inner.state).slot_mut(part.as_ref()).on_step_done(pl);
                        }
                    }
                    "tool.call" => {
                        if let Ok(part) = part_res {
                            let name = pl["name"].as_str().unwrap_or("").trim().to_string();
                            if !name.is_empty() {
                                let args = pl.get("args").unwrap_or(&Value::Null);
                                let summary = summarize_tool_args(args);
                                let raw_id = pl["id"].as_str().unwrap_or("").trim().to_string();
                                lock_or_recover(&inner.state).slot_mut(part.as_ref()).on_tool_call(
                                    &inner.cfg.scope_id,
                                    name,
                                    raw_id,
                                    args,
                                    summary,
                                );
                            }
                        }
                    }
                    "tool.done" => {
                        if let Ok(part) = part_res {
                            lock_or_recover(&inner.state).slot_mut(part.as_ref()).on_tool_done(pl);
                        }
                    }
                    "trace.event" => {
                        if pl["input"]["mid_turn"] == true && pl["output"]["kind"] == "shutdown" {
                            if let Some(reason) = pl["output"]["payload"]["reason"]
                                .as_str()
                                .and_then(ShutdownReason::from_reason_str)
                            {
                                let mut st = lock_or_recover(&inner.state);
                                st.shutdown_reason.get_or_insert(reason);
                            }
                        }
                    }
                    "turn.done" => {
                        let status = pl["status"].as_str().unwrap_or("");
                        let force_stop = pl["force_stop"].as_bool() == Some(true);
                        let pre_reason = pl["reason"].as_str().unwrap_or("");
                        let is_pause_preempt = status == "preempted"
                            && force_stop
                            && matches!(pre_reason, "force_shutdown" | "cancelled");
                        let should_fire = match part_res {
                            Ok(part) => {
                                let mut st = lock_or_recover(&inner.state);
                                if is_pause_preempt {
                                    let fallback = if pre_reason == "cancelled" {
                                        ShutdownReason::Cancelled
                                    } else {
                                        ShutdownReason::GracefulShutdown
                                    };
                                    st.shutdown_reason.get_or_insert(fallback);
                                    let slot = st.slot_mut(part.as_ref());
                                    slot.capture_tape_path(c);
                                    slot.should_checkpoint = true;
                                    st.pending_write = Some(part);
                                    true
                                } else {
                                    let has_reason = st.shutdown_reason.is_some();
                                    let slot = st.slot_mut(part.as_ref());
                                    slot.capture_tape_path(c);
                                    if slot.in_turn && has_reason && status == "completed" {
                                        // Graceful mid-turn `shutdown` (non-force, carrying a reason).
                                        slot.should_checkpoint = true;
                                        st.pending_write = Some(part);
                                        true
                                    } else {
                                        slot.clear_turn();
                                        if st.active == part {
                                            st.active = None;
                                        }
                                        false
                                    }
                                }
                            }
                            Err(_) => is_pause_preempt,
                        };
                        if should_fire {
                            inner.pause_requested.store(true, Ordering::Release);
                            inner.fire_on_pause();
                        }
                    }
                    "app.shutdown" => {
                        // Stop signal/lease watchers immediately and never stall a pool child's
                        // shutdown on a dead Store reconnect loop.
                        inner.stop_background_watchers();
                        inner.fire_on_pause();
                    }
                    _ => {}
                }
                Ok(Output::default())
            }
        },
    )
    .with_priority(CHECKPOINT_TRACK_PRIORITY);
    track_fn.meta[CHECKPOINT_HOOK_META_KEY] = json!(hook_id);

    let write_inner = Arc::clone(&inner);
    let mut write_fn = Func::on("swarm.pause_checkpoint.write", ["app.shutdown"], move |inp, _| {
        let inner = Arc::clone(&write_inner);
        async move {
            let c = inp.ctx.as_deref();
            if is_forked_child(c) {
                return Ok(Output::default());
            }
            inner.stop_background_watchers();
            if !inner.cfg.write_checkpoint {
                if inner.pause_requested.load(Ordering::Acquire) {
                    inner.clean_pause_exit.store(true, Ordering::Release);
                }
                return Ok(Output::default());
            }
            let Some((part, mut ckpt)) = inner.snapshot_for_write(c) else {
                return Ok(Output::default());
            };
            if !part.as_ref().is_some_and(CheckpointPartition::is_shared) {
                if let Some(ref cwd) = ckpt.cwd {
                    let (dirty, truncated) = capture_dirty_files_with_timeout(
                        Path::new(cwd),
                        inner.cfg.dirty_scan_timeout,
                    )
                    .await;
                    ckpt.dirty_files = dirty;
                    ckpt.dirty_files_truncated = truncated;
                }
            }
            let path = match partitioned_checkpoint_path(&inner.cfg.checkpoint_path, part.as_ref()) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("[checkpoint] invalid pause checkpoint partition path: {err}");
                    return Ok(Output::default());
                }
            };
            match tokio::task::spawn_blocking(move || write_checkpoint_atomic(&path, &ckpt)).await {
                Ok(Ok(())) => {
                    inner.checkpoint_written.store(true, Ordering::Release);
                    inner.clean_pause_exit.store(true, Ordering::Release);
                }
                Ok(Err(err)) => {
                    eprintln!("[checkpoint] failed to write pause checkpoint: {err}");
                }
                Err(err) => {
                    eprintln!("[checkpoint] pause checkpoint writer task failed: {err}");
                }
            }
            Ok(Output::default())
        }
    })
    .with_priority(CHECKPOINT_WRITE_PRIORITY);
    write_fn.meta[CHECKPOINT_HOOK_META_KEY] = json!(hook_id);

    struct CheckpointForkIsolator(u64);
    impl ForkHook for CheckpointForkIsolator {
        fn on_fork(&self, _parent: &Context, child: &mut Context) {
            child.funcs.retain(|f| {
                f.meta.get(CHECKPOINT_HOOK_META_KEY).and_then(Value::as_u64) != Some(self.0)
            });
            child.extensions.remove::<PauseCheckpointHandle>();
        }
    }

    let handle = PauseCheckpointHandle { inner };
    ctx.func(track_fn);
    ctx.func(write_fn);
    ctx.on_fork(Arc::new(CheckpointForkIsolator(hook_id)));
    ctx.extensions.insert(handle.clone());
    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> PauseCheckpointConfig {
        PauseCheckpointConfig {
            principal: "worker-t1".into(),
            role: "worker".into(),
            scope_kind: Some("task".into()),
            scope_id: "t1".into(),
            trace_id: "tr1".into(),
            session_id: None,
            workspace_id: None,
            pending_cl: None,
            checkpoint_path: PathBuf::from("/tmp/unused-ckpt.json"),
            dirty_scan_timeout: Duration::from_secs(1),
            write_checkpoint: false,
            listen_signals: false,
            supervisor_lease: None,
            on_pause: None,
        }
    }

    #[test]
    fn tracker_observes_canonical_pending_change_precedence_and_clear() {
        let mut st = TrackerState::new(&test_cfg());
        st.observe_task_metadata(
            "t1",
            "task_update",
            &json!({ "task_id": "t1", "pending_change": "cl/41001" }),
        );
        assert_eq!(st.pending_cl.as_deref(), Some("cl/41001"));

        st.observe_task_metadata(
            "t1",
            "node_put",
            &json!({
                "id": "t1",
                "body": { "pending_change": { "id": "ssyqwrsx" }, "pending_cl": "111" }
            }),
        );
        assert_eq!(st.pending_cl.as_deref(), Some("ssyqwrsx"));

        st.observe_task_metadata(
            "t1",
            "task_update",
            &json!({ "task_id": "t1", "pending_change": null }),
        );
        assert_eq!(st.pending_cl, None);

        st.observe_task_metadata(
            "t1",
            "node_put",
            &json!({ "id": "t1", "body": { "pending_change": null, "pending_cl": 41002 } }),
        );
        assert_eq!(st.pending_cl.as_deref(), Some("41002"));

        st.observe_task_metadata(
            "t1",
            "task_update",
            &json!({ "task_id": "t1", "pending_change": "" }),
        );
        assert_eq!(st.pending_cl, None);

        st.observe_task_metadata(
            "t1",
            "task_update",
            &json!({ "task_id": "t1", "pending_change": "41003" }),
        );
        st.observe_task_metadata(
            "t1",
            "task_update",
            &json!({ "task_id": "t1", "submitted_change": "cl/41004" }),
        );
        assert_eq!(st.pending_cl, None);

        for bad in ["0", "00", "cl/", "cl/0", "CL/00", "#", "#0", " # 00 "] {
            assert_eq!(extract_change_value_token(&json!(bad)), None, "must reject {bad:?}");
        }
        assert_eq!(extract_change_value_token(&json!("#42")).as_deref(), Some("#42"));
    }
}

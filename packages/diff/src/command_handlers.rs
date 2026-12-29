//! Host `agent_command` handlers (`diff.*`) for Option B Store-only architecture.
//!
//! Exposes `diff.status`, `diff.show`, `diff.capture_snapshot`, `diff.comment`,
//! `diff.review.submit`, `diff.stage`, and `diff.revert` via `CommandHandler`s that:
//! - Reuse [`DiffEngine`], [`parse_unified_diff_with_meta`], [`validate_rel_path`], and
//!   PGID-supervised, env-scrubbed `git` / `jj` subprocess primitives with zero duplication.
//! - Enforce strict workspace-root bounds, `validate_rel_path`, `.git`/`.jj` protection,
//!   and symlink-escape rejection on all filesystem/VCS operations.
//! - Verify server-stamped `StoreEvent` provenance for `cmd.owner` and active Store Owner
//!   + `DoorClass::OneWay` + `op` + `params_sha256` human approval pinning on `diff.revert`.

use crate::engine::{DiffEngine, DiffError};
use crate::local_io::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use crate::patch::{parse_unified_diff_with_meta, ParseLimits, UnifiedDiffMeta};
use crate::refs::{validate_rel_path, ChangeRef, ChangeScheme};
use crate::types::{
    ChangeState, CommentAnchor, CommentKind, DiffAddressedReq, DiffCaptureReq, DiffConfig,
    DiffFileReq, DiffListReq, DiffProviderCaps, DiffReplyReq, DiffResolveReq, DiffSnapshotReq,
    DiffSubmitReviewReq, DraftCommentInput, PublishState, SubmitGrouping, MAX_INLINE_BLOB_BYTES,
};
use impromptu_core::state::{
    is_human_principal, is_multi_user_backend, resolve_command_backend,
    resolve_store_members_caller_auth, sha256_hex_json, store_members_is_populated,
    verify_one_way_approval_backend, AgentCommandError, AgentCommandNode, AgentCommandResult,
    Caller, CommandContext, CommandHandler, CommandHandlerRegistry, CommitPrivilege,
    CommitProvenance, EventFilter, EventQuery, Node, StoreBackend, StoreBackendExt, StoreEvent,
    StoreEventKind, DEFAULT_HUMAN_PRINCIPAL, E_APPROVAL_REQUIRED, E_HANDLER_FAILED,
    E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use serde_json::{json, Map, Value};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

pub const OP_DIFF_STATUS: &str = "diff.status";
pub const OP_DIFF_SHOW: &str = "diff.show";
pub const OP_DIFF_CAPTURE_SNAPSHOT: &str = "diff.capture_snapshot";
pub const OP_DIFF_COMMENT: &str = "diff.comment";
pub const OP_DIFF_REVIEW_SUBMIT: &str = "diff.review.submit";
pub const OP_DIFF_STAGE: &str = "diff.stage";
pub const OP_DIFF_REVERT: &str = "diff.revert";

const MAX_STAGE_REVERT_PATHS: usize = 200;
const MAX_PORCELAIN_ENTRIES: usize = 2000;
const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(15);

/// Host runtime configuration for `diff.*` [`CommandHandler`]s.
#[derive(Debug, Clone)]
pub struct DiffCommandRuntime {
    pub config: DiffConfig,
    /// Optional allow-list of workspace root directories. When non-empty, any
    /// `repo_root` parameter must canonicalize inside one of these directories.
    pub allowed_workspace_roots: Vec<PathBuf>,
    pub git_bin: PathBuf,
    pub command_timeout: Duration,
}

impl Default for DiffCommandRuntime {
    fn default() -> Self {
        Self {
            config: DiffConfig::default(),
            allowed_workspace_roots: Vec::new(),
            git_bin: PathBuf::from("git"),
            command_timeout: DEFAULT_GIT_TIMEOUT,
        }
    }
}

impl DiffCommandRuntime {
    pub fn new(config: DiffConfig) -> Self {
        Self {
            config,
            ..Default::default()
        }
    }

    pub fn with_allowed_workspace_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.allowed_workspace_roots = roots;
        self
    }
}

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, msg)
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_HANDLER_FAILED, msg)
}

fn err_approval(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, msg)
}

fn map_diff_err(err: DiffError) -> AgentCommandError {
    match err {
        DiffError::Invalid(m) => err_invalid(m),
        DiffError::Forbidden(m) => err_approval(m),
        DiffError::NotFound(m) | DiffError::Conflict(m) | DiffError::Internal(m) => err_failed(m),
    }
}

async fn run_cmd_blocking<T, F>(f: F) -> Result<T, AgentCommandError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AgentCommandError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| err_failed(format!("diff command worker join: {e}")))?
}

fn parse_params_object(params: &Value) -> Result<&Map<String, Value>, AgentCommandError> {
    params
        .as_object()
        .ok_or_else(|| err_invalid("command params must be a JSON object"))
}

fn opt_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn req_str(obj: &Map<String, Value>, key: &str) -> Result<String, AgentCommandError> {
    opt_str(obj, key).ok_or_else(|| err_invalid(format!("missing required '{key}' parameter")))
}

fn opt_bool(obj: &Map<String, Value>, key: &str) -> Result<Option<bool>, AgentCommandError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(err_invalid(format!("'{key}' must be a boolean"))),
    }
}

fn req_rel_paths(
    obj: &Map<String, Value>,
    canon_root: &Path,
) -> Result<Vec<String>, AgentCommandError> {
    let raw_arr = obj
        .get("paths")
        .and_then(Value::as_array)
        .ok_or_else(|| err_invalid("missing required 'paths' array"))?;
    if raw_arr.is_empty() || raw_arr.len() > MAX_STAGE_REVERT_PATHS {
        return Err(err_invalid(format!(
            "'paths' must contain 1..={MAX_STAGE_REVERT_PATHS} entries"
        )));
    }
    let mut out = Vec::with_capacity(raw_arr.len());
    for item in raw_arr {
        let s = item
            .as_str()
            .ok_or_else(|| err_invalid("every entry in 'paths' must be a string"))?;
        let rel = validate_workspace_rel_path(canon_root, s)?;
        if !out.contains(&rel) {
            out.push(rel);
        }
    }
    Ok(out)
}

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn query_target_events_bounded(
    store: &dyn StoreBackend,
    target_id: &str,
) -> Result<Vec<StoreEvent>, AgentCommandError> {
    const PAGE_LIMIT: usize = 500;
    const MAX_PAGES: usize = 20;
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..MAX_PAGES {
        let batch = store
            .events_query(EventQuery {
                since_seq,
                any_of: vec![EventFilter {
                    targets: vec![target_id.to_string()],
                    ..Default::default()
                }],
                limit: Some(PAGE_LIMIT),
                ..Default::default()
            })
            .map_err(|e| err_approval(format!("command provenance lookup failed: {e}")))?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(err_approval(format!(
        "event history for '{target_id}' exceeded maximum bounded pages"
    )))
}

const REVOKED_ACTOR_TAGS: &[&str] =
    &["disabled", "status:suspended", "role:revoked", "rbac:denied"];

fn is_actor_node_revoked(node: &Node) -> bool {
    REVOKED_ACTOR_TAGS.iter().any(|tag| node.has_tag(tag))
}

fn verify_active_human_owner(
    store: &dyn StoreBackend,
    principal: &str,
) -> Result<(), AgentCommandError> {
    let p = principal.trim();
    if !is_human_principal(p) {
        return Err(err_approval(format!(
            "principal '{p}' is not a canonical human:* principal"
        )));
    }
    let actor_node = store
        .node_get(p)
        .map_err(|e| err_approval(format!("actor lookup failed: {e}")))?
        .filter(|n| !n.deleted);
    if actor_node.as_ref().is_some_and(is_actor_node_revoked) {
        return Err(err_approval(format!("human principal '{p}' is disabled/revoked")));
    }
    let has_members = store_members_is_populated(store)
        .map_err(|e| err_approval(format!("tenancy lookup failed: {e}")))?;
    let multi_user = has_members
        || is_multi_user_backend(store)
            .map_err(|e| err_approval(format!("tenancy lookup failed: {e}")))?;
    if multi_user {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(err_approval(
                "multi-user Store forbids implicit human:owner principal",
            ));
        }
        if let Some(auth) = resolve_store_members_caller_auth(store, p)
            .map_err(|e| err_approval(format!("owner authorization failed: {e}")))?
        {
            let ok = auth.multi_user
                && auth.privilege == CommitPrivilege::Owner
                && auth.provenance == Some(CommitProvenance::Directive);
            if !ok {
                return Err(err_approval(format!(
                    "human principal '{p}' is not an active Store Owner"
                )));
            }
            return Ok(());
        }
        if has_members || !actor_node.is_some_and(|n| n.has_tag("role:owner")) {
            return Err(err_approval(format!(
                "human principal '{p}' is not an active Store Owner"
            )));
        }
    }
    Ok(())
}

/// Loads `ctx.command_id`, verifies server-stamped `StoreEvent` provenance for `cmd.owner`
/// (preventing peer `agent:*` spoofing or claim-time tampering), and returns `(cmd, Caller)`
/// with `cmd.version` normalized to the verified pre-claim version.
async fn load_and_verify_command_async(
    ctx: &CommandContext,
) -> Result<(AgentCommandNode, Caller), AgentCommandError> {
    let ctx_c = ctx.clone();
    let ctx_store = resolve_command_backend(&ctx.store);
    run_cmd_blocking(move || load_and_verify_command(&ctx_c, ctx_store.as_ref())).await
}

fn load_and_verify_command(
    ctx: &CommandContext,
    ctx_store: &dyn StoreBackend,
) -> Result<(AgentCommandNode, Caller), AgentCommandError> {
    let node = ctx_store
        .node_get(&ctx.command_id)
        .map_err(|e| err_approval(format!("command lookup failed: {e}")))?
        .ok_or_else(|| err_approval(format!("command '{}' not found", ctx.command_id)))?;
    let mut cmd = AgentCommandNode::from_node_and_edges(&node, &[]).map_err(err_approval)?;
    let owner = cmd.owner.trim().to_string();
    if owner.is_empty() {
        return Err(err_approval(format!("command '{}' has empty owner", cmd.id)));
    }
    if let Some(actor_node) = ctx_store
        .node_get(&owner)
        .map_err(|e| err_approval(format!("owner lookup failed: {e}")))?
        .filter(|n| !n.deleted)
    {
        if is_actor_node_revoked(&actor_node) {
            return Err(err_approval(format!("command owner '{owner}' is disabled/revoked")));
        }
    }

    let events = query_target_events_bounded(ctx_store, &cmd.id)?;
    let mut mutating: Vec<&StoreEvent> = events
        .iter()
        .filter(|ev| {
            is_mutating_node_event(ev)
                && ev
                    .payload
                    .get("version")
                    .and_then(Value::as_u64)
                    .is_none_or(|v| v <= cmd.version)
        })
        .collect();
    if mutating.is_empty() {
        return Err(err_approval(format!(
            "command '{}' lacks server-stamped commit provenance",
            cmd.id
        )));
    }
    mutating.sort_by_key(|ev| {
        (
            ev.payload.get("version").and_then(Value::as_u64).unwrap_or(0),
            ev.seq,
        )
    });

    let put_events: Vec<&StoreEvent> = mutating
        .iter()
        .copied()
        .filter(|ev| ev.kind == StoreEventKind::NodePut.as_str())
        .collect();
    let Some(create_ev) = put_events.first().copied() else {
        return Err(err_approval(format!(
            "command '{}' lacks NodePut creation event",
            cmd.id
        )));
    };
    if create_ev.actor != owner
        || create_ev.payload.get("version").and_then(Value::as_u64) != Some(1)
    {
        return Err(err_approval(format!(
            "command '{}' creation event actor does not match owner '{owner}'",
            cmd.id
        )));
    }

    let mut pre_claim_version = 1u64;
    let mut pre_claim_pinned: Option<(Value, Value, Value, Value)> = None;
    for ev in &put_events {
        let ver = ev.payload.get("version").and_then(Value::as_u64).unwrap_or(0);
        let body = ev.payload.get("body").unwrap_or(&Value::Null);
        let has_claimed_by = body
            .get("claimed_by")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_claimed_by {
            pre_claim_version = pre_claim_version.max(ver);
            pre_claim_pinned = Some((
                body.get("op").cloned().unwrap_or(Value::Null),
                body.get("door").cloned().unwrap_or(Value::Null),
                body.get("params").cloned().unwrap_or(Value::Null),
                body.get("approval").cloned().unwrap_or(Value::Null),
            ));
        }
    }

    let executor_actor = ctx.agent_principal.trim();
    for ev in &mutating {
        let ver = ev.payload.get("version").and_then(Value::as_u64).unwrap_or(0);
        if ver <= pre_claim_version {
            if is_human_principal(&owner) {
                if ev.actor != owner {
                    return Err(err_approval(format!(
                        "human command '{}' was mutated by non-owner actor before claim",
                        cmd.id
                    )));
                }
            } else if ev.actor != owner && !is_human_principal(&ev.actor) {
                return Err(err_approval(format!(
                    "command '{}' was mutated by third-party agent before claim",
                    cmd.id
                )));
            }
        } else {
            if ev.actor != executor_actor {
                return Err(err_approval(format!(
                    "command '{}' was mutated by non-executor actor '{}' during execution",
                    cmd.id, ev.actor
                )));
            }
            if ev.kind == StoreEventKind::NodePut.as_str() {
                let body = ev.payload.get("body").unwrap_or(&Value::Null);
                let pinned = (
                    body.get("op").cloned().unwrap_or(Value::Null),
                    body.get("door").cloned().unwrap_or(Value::Null),
                    body.get("params").cloned().unwrap_or(Value::Null),
                    body.get("approval").cloned().unwrap_or(Value::Null),
                );
                if pre_claim_pinned.as_ref() != Some(&pinned) {
                    return Err(err_approval(format!(
                        "command '{}' executor altered pinned command fields during claim/run",
                        cmd.id
                    )));
                }
            } else if ev.kind == StoreEventKind::NodeTagsAdded.as_str()
                || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
            {
                let key = if ev.kind == StoreEventKind::NodeTagsAdded.as_str() {
                    "added"
                } else {
                    "removed"
                };
                if let Some(arr) = ev.payload.get(key).and_then(Value::as_array) {
                    if arr
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|t| !t.starts_with("status:"))
                    {
                        return Err(err_approval(format!(
                            "command '{}' executor altered non-status tags during claim/run",
                            cmd.id
                        )));
                    }
                }
            } else {
                return Err(err_approval(format!(
                    "command '{}' unexpected event kind '{}' during claim/run",
                    cmd.id, ev.kind
                )));
            }
        }
    }

    if is_human_principal(&owner) {
        verify_active_human_owner(ctx_store, &owner)?;
    }
    cmd.version = pre_claim_version;
    let caller = Caller::new(&owner);
    Ok((cmd, caller))
}

fn verify_pinned_one_way_approval(
    ctx: &CommandContext,
    ctx_store: &dyn StoreBackend,
    cmd: &AgentCommandNode,
    params: &Value,
) -> Result<(), AgentCommandError> {
    if ctx.door != DoorClass::OneWay || cmd.door != DoorClass::OneWay {
        return Err(err_approval(format!(
            "command '{}' op '{}' requires door='one_way'",
            cmd.id, ctx.op
        )));
    }
    verify_one_way_approval_backend(ctx_store, cmd, ctx.now_ms)?;
    let appr = cmd
        .approval
        .as_ref()
        .ok_or_else(|| err_approval("missing verified human approval"))?;
    verify_active_human_owner(ctx_store, &appr.approved_by)?;

    let raw_ref = appr.approval_ref.trim();
    let lookup_id = raw_ref.strip_prefix("node:").unwrap_or(raw_ref);
    let ref_is_store_node = raw_ref.starts_with("inbox:")
        || raw_ref.starts_with("approval:")
        || raw_ref.starts_with("node:");
    if let Some(anode) = ctx_store
        .node_get(lookup_id)
        .map_err(|e| err_approval(format!("approval node lookup failed: {e}")))?
    {
        let op_pinned = anode
            .body
            .get("op")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if op_pinned != Some(ctx.op.as_str()) {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' must pin op '{}'",
                ctx.op
            )));
        }
        let expected_sha = sha256_hex_json(params);
        let psha = anode
            .body
            .get("params_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err_approval(format!(
                    "approval node '{lookup_id}' missing mandatory params_sha256 pin"
                ))
            })?;
        if !psha.eq_ignore_ascii_case(&expected_sha) {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' params_sha256 mismatch"
            )));
        }
    } else if ref_is_store_node || !is_human_principal(&cmd.owner) {
        return Err(err_approval(format!(
            "missing required Store approval node '{lookup_id}'"
        )));
    }
    Ok(())
}

/// Validates and canonicalizes `raw_root`, enforcing optional `allowed_workspace_roots`
/// containment and rejecting relative `..`, `-`-prefixed paths, or control characters.
fn resolve_workspace_root(
    runtime: &DiffCommandRuntime,
    raw_root: &str,
) -> Result<PathBuf, AgentCommandError> {
    let trimmed = raw_root.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.bytes().any(|b| b.is_ascii_control())
        || trimmed.chars().any(char::is_control)
    {
        return Err(err_invalid(format!("invalid repo_root '{raw_root}'")));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(err_invalid(format!(
            "repo_root '{trimmed}' must be an absolute path"
        )));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(err_invalid(format!(
            "repo_root '{trimmed}' must not contain '..'"
        )));
    }
    let canon = std::fs::canonicalize(path)
        .map_err(|e| err_invalid(format!("repo_root '{trimmed}' cannot be resolved: {e}")))?;
    if !canon.is_dir() {
        return Err(err_invalid(format!(
            "repo_root '{}' is not a directory",
            canon.display()
        )));
    }
    if runtime.allowed_workspace_roots.is_empty() {
        return Err(err_approval(
            "diff workspace operations require non-empty allowed_workspace_roots",
        ));
    }
    let mut allowed = false;
    for root in &runtime.allowed_workspace_roots {
        if let Ok(canon_allowed) = std::fs::canonicalize(root) {
            if canon.starts_with(&canon_allowed) {
                allowed = true;
                break;
            }
        }
    }
    if !allowed {
        return Err(err_approval(format!(
            "repo_root '{}' is outside allowed workspace roots",
            canon.display()
        )));
    }
    Ok(canon)
}

/// Validates a workspace-relative path against traversal (`..`), Windows/NUL/control chars,
/// `.git`/`.jj` internal directories, and symlink escapes outside `canon_root`.
fn validate_workspace_rel_path(
    canon_root: &Path,
    raw_path: &str,
) -> Result<String, AgentCommandError> {
    let rel = validate_rel_path(raw_path).map_err(err_invalid)?;
    if rel == ".git"
        || rel.starts_with(".git/")
        || rel == ".jj"
        || rel.starts_with(".jj/")
    {
        return Err(err_invalid(format!(
            "path '{rel}' targets protected VCS metadata directory"
        )));
    }
    let mut cur = canon_root.to_path_buf();
    for seg in rel.split('/') {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let target = std::fs::canonicalize(&cur).map_err(|e| {
                        err_invalid(format!(
                            "symlink path '{rel}' cannot be safely resolved inside workspace: {e}"
                        ))
                    })?;
                    if !target.starts_with(canon_root) {
                        return Err(err_invalid(format!(
                            "path '{rel}' escapes workspace root via symlink"
                        )));
                    }
                } else {
                    let canon_cur = std::fs::canonicalize(&cur)
                        .map_err(|e| err_invalid(format!("path '{rel}' resolve failed: {e}")))?;
                    if !canon_cur.starts_with(canon_root) {
                        return Err(err_invalid(format!(
                            "path '{rel}' resolves outside workspace root"
                        )));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(err_invalid(format!(
                    "failed to inspect path '{rel}' in workspace: {e}"
                )));
            }
        }
    }
    Ok(rel)
}

async fn run_git(
    runtime: &DiffCommandRuntime,
    canon_root: &Path,
    args: &[&str],
) -> Result<Vec<u8>, AgentCommandError> {
    if !canon_root.join(".git").exists() {
        return Err(err_invalid(format!(
            "workspace '{}' is not a git repository",
            canon_root.display()
        )));
    }
    let mut cmd = Command::new(&runtime.git_bin);
    scrub_std_child_env(&mut cmd);
    cmd.args(args)
        .current_dir(canon_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C");
    match run_command_pgid(cmd, runtime.command_timeout, None).await {
        Ok(CommandRunOutcome::Exited { code: 0, stdout, .. }) => Ok(stdout),
        Ok(CommandRunOutcome::Exited {
            code,
            stdout,
            stderr,
        }) => {
            let err = String::from_utf8_lossy(&stderr).trim().to_string();
            let detail = if !err.is_empty() {
                err
            } else {
                String::from_utf8_lossy(&stdout).trim().to_string()
            };
            Err(err_failed(format!("git exited with status {code}: {detail}")))
        }
        Ok(CommandRunOutcome::TimedOut) => Err(err_failed(format!(
            "git timed out after {}ms",
            runtime.command_timeout.as_millis()
        ))),
        Ok(CommandRunOutcome::Cancelled) => Err(err_failed("git command cancelled")),
        Err(e) => Err(err_failed(format!(
            "failed to spawn git '{}': {e}",
            runtime.git_bin.display()
        ))),
    }
}

fn parse_git_porcelain_v1_z(bytes: &[u8]) -> Vec<Value> {
    let mut files = Vec::new();
    let mut iter = bytes.split(|&b| b == 0);
    while let Some(entry) = iter.next() {
        if entry.is_empty() || files.len() >= MAX_PORCELAIN_ENTRIES {
            continue;
        }
        if entry.len() < 4 || entry[2] != b' ' {
            continue;
        }
        let x = entry[0] as char;
        let y = entry[1] as char;
        let path = String::from_utf8_lossy(&entry[3..]).to_string();
        let renamed_from = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            iter.next()
                .map(|r| String::from_utf8_lossy(r).to_string())
        } else {
            None
        };
        let mut obj = Map::new();
        obj.insert("path".into(), json!(path));
        obj.insert("index_status".into(), json!(x.to_string()));
        obj.insert("worktree_status".into(), json!(y.to_string()));
        obj.insert("staged".into(), json!(x != ' ' && x != '?'));
        obj.insert("untracked".into(), json!(x == '?' && y == '?'));
        if let Some(rf) = renamed_from {
            obj.insert("renamed_from".into(), json!(rf));
        }
        files.push(Value::Object(obj));
    }
    files
}

async fn git_status_for_paths(
    runtime: &DiffCommandRuntime,
    canon_root: &Path,
    paths: &[String],
) -> Result<Vec<Value>, AgentCommandError> {
    let mut args: Vec<&str> = vec!["status", "--porcelain=v1", "-z"];
    if !paths.is_empty() {
        args.push("--");
        for p in paths {
            args.push(p.as_str());
        }
    }
    let out = run_git(runtime, canon_root, &args).await?;
    Ok(parse_git_porcelain_v1_z(&out))
}

fn bound_utf8_patch(raw: &[u8]) -> (String, bool) {
    let max_bytes = MAX_INLINE_BLOB_BYTES as usize;
    if raw.len() <= max_bytes {
        return (String::from_utf8_lossy(raw).into_owned(), false);
    }
    let cut = raw[..max_bytes]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(max_bytes, |idx| idx + 1);
    (String::from_utf8_lossy(&raw[..cut]).into_owned(), true)
}

// ---------------------------------------------------------------------------
// 1. `diff.status` (DoorClass::Read)
// ---------------------------------------------------------------------------

struct DiffStatusHandler {
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffStatusHandler {
    fn op(&self) -> &str {
        OP_DIFF_STATUS
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let (_cmd, caller) = load_and_verify_command_async(ctx).await?;
            let obj = parse_params_object(&params)?;
            let repo_root_opt = opt_str(obj, "repo_root").or_else(|| opt_str(obj, "workspace_root"));
            let include_changes = opt_bool(obj, "include_changes")?.unwrap_or(repo_root_opt.is_none());

            let mut out = Map::new();
            if let Some(raw_root) = repo_root_opt {
                let canon_root = resolve_workspace_root(&self.runtime, &raw_root)?;
                if canon_root.join(".git").exists() {
                    let files = git_status_for_paths(&self.runtime, &canon_root, &[]).await?;
                    let branch = run_git(
                        &self.runtime,
                        &canon_root,
                        &["rev-parse", "--abbrev-ref", "HEAD"],
                    )
                    .await
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).trim().to_string())
                    .filter(|s| !s.is_empty());
                    out.insert("vcs".into(), json!("git"));
                    out.insert("repo_root".into(), json!(canon_root.to_string_lossy()));
                    if let Some(br) = branch {
                        out.insert("branch".into(), json!(br));
                    }
                    out.insert("clean".into(), json!(files.is_empty()));
                    out.insert("files".into(), Value::Array(files));
                } else {
                    return Err(err_invalid(format!(
                        "workspace '{}' does not contain a .git directory",
                        canon_root.display()
                    )));
                }
            }

            if include_changes {
                let list_req = DiffListReq {
                    store: None,
                    scope: obj
                        .get("scope")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()
                        .map_err(|e| err_invalid(format!("invalid 'scope': {e}")))?,
                    state: obj
                        .get("state")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()
                        .map_err(|e| err_invalid(format!("invalid 'state': {e}")))?,
                    attention_only: opt_bool(obj, "attention_only")?,
                    limit: obj
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map(|v| usize::try_from(v).unwrap_or(usize::MAX)),
                    cursor: opt_str(obj, "cursor"),
                };
                let engine = DiffEngine::new(Arc::clone(&ctx_store));
                let resp = run_cmd_blocking(move || {
                    engine.list(&caller, &list_req).map_err(map_diff_err)
                })
                .await?;
                let resp_val = serde_json::to_value(resp).map_err(|e| err_failed(e.to_string()))?;
                if out.is_empty() {
                    return Ok(resp_val);
                }
                out.insert("changes".into(), resp_val);
            }

            Ok(Value::Object(out))
        })
    }
}

// ---------------------------------------------------------------------------
// 2. `diff.show` (DoorClass::Read)
// ---------------------------------------------------------------------------

struct DiffShowHandler {
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffShowHandler {
    fn op(&self) -> &str {
        OP_DIFF_SHOW
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let (_cmd, caller) = load_and_verify_command_async(ctx).await?;
            let obj = parse_params_object(&params)?;
            let repo_root_opt = opt_str(obj, "repo_root").or_else(|| opt_str(obj, "workspace_root"));
            let canon_root = repo_root_opt
                .as_deref()
                .map(|r| resolve_workspace_root(&self.runtime, r))
                .transpose()?;
            let raw_path = opt_str(obj, "path");
            let clean_path = match (&canon_root, raw_path.as_deref()) {
                (Some(root), Some(p)) => Some(validate_workspace_rel_path(root, p)?),
                (None, Some(p)) => Some(validate_rel_path(p).map_err(err_invalid)?),
                (_, None) => None,
            };

            let raw_ref = opt_str(obj, "change_ref");
            let staged = opt_bool(obj, "staged")?.unwrap_or(false)
                || raw_ref.as_deref() == Some("git:@staged");
            let is_live_git_ref = matches!(raw_ref.as_deref(), None | Some("git:@worktree" | "git:@staged"));

            if is_live_git_ref {
                let root = canon_root.ok_or_else(|| {
                    err_invalid("diff.show without a non-git change_ref requires 'repo_root'")
                })?;
                let mut args: Vec<&str> = vec!["diff", "--no-ext-diff", "--no-color"];
                if staged {
                    args.push("--cached");
                }
                if opt_bool(obj, "ignore_whitespace")?.unwrap_or(false) {
                    args.push("-w");
                }
                if let Some(ref p) = clean_path {
                    args.push("--");
                    args.push(p.as_str());
                }
                let raw_bytes = run_git(&self.runtime, &root, &args).await?;
                let (patch_text, truncated) = bound_utf8_patch(&raw_bytes);
                let cref_str = if staged {
                    "patch:git-staged"
                } else {
                    "patch:git-worktree"
                };
                let cref = ChangeRef::parse(cref_str).map_err(err_invalid)?;
                let (snapshot, file_diffs) = parse_unified_diff_with_meta(
                    UnifiedDiffMeta {
                        change_ref: &cref,
                        provider: "git",
                        title: if staged {
                            "Staged working tree diff"
                        } else {
                            "Unstaged working tree diff"
                        },
                        description: "",
                        state: ChangeState::Pending,
                        mutable: true,
                        rev_id: "r1",
                        ordinal: 1,
                        base_rev: None,
                        parent_revs: Vec::new(),
                        author: Some(caller.principal.clone()),
                        timestamp_ms: Some(ctx.now_ms),
                        caps: DiffProviderCaps::default(),
                    },
                    patch_text.as_bytes(),
                    ParseLimits::default(),
                )
                .map_err(err_failed)?;
                return Ok(json!({
                    "repo_root": root.to_string_lossy(),
                    "staged": staged,
                    "truncated": truncated,
                    "snapshot": snapshot,
                    "file_diffs": file_diffs,
                    "patch": patch_text,
                }));
            }

            let change_ref = raw_ref.expect("is_live_git_ref checked None");
            let root_str = canon_root.as_ref().map(|p| p.to_string_lossy().into_owned());
            let engine = DiffEngine::new(Arc::clone(&ctx_store));
            if let Some(path) = clean_path {
                let req = DiffFileReq {
                    store: None,
                    change_ref,
                    snapshot_hash: opt_str(obj, "snapshot_hash"),
                    path,
                    ignore_whitespace: opt_bool(obj, "ignore_whitespace")?,
                    cursor: opt_str(obj, "cursor"),
                    limit: obj
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map(|v| usize::try_from(v).unwrap_or(usize::MAX)),
                    repo_root: root_str,
                };
                let fd = engine
                    .file(&caller, &self.runtime.config, &req)
                    .await
                    .map_err(map_diff_err)?;
                serde_json::to_value(fd).map_err(|e| err_failed(e.to_string()))
            } else {
                let req = DiffSnapshotReq {
                    store: None,
                    change_ref,
                    rev: opt_str(obj, "rev"),
                    base: opt_str(obj, "base"),
                    scope: opt_str(obj, "scope"),
                    patch: opt_str(obj, "patch"),
                    repo_root: root_str,
                };
                let snap = engine
                    .snapshot(&caller, &self.runtime.config, &req)
                    .await
                    .map_err(map_diff_err)?;
                serde_json::to_value(snap).map_err(|e| err_failed(e.to_string()))
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 3. `diff.capture_snapshot` (DoorClass::TwoWay)
// ---------------------------------------------------------------------------

struct DiffCaptureSnapshotHandler {
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffCaptureSnapshotHandler {
    fn op(&self) -> &str {
        OP_DIFF_CAPTURE_SNAPSHOT
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let (_cmd, caller) = load_and_verify_command_async(ctx).await?;
            let obj = parse_params_object(&params)?;
            let change_ref = req_str(obj, "change_ref")?;
            let cref = ChangeRef::parse(&change_ref).map_err(err_invalid)?;
            let label = opt_str(obj, "label");
            let include_untracked = opt_bool(obj, "include_untracked")?;
            let title = opt_str(obj, "title");
            let mut patch = opt_str(obj, "patch");
            if patch.as_ref().is_some_and(|p| p.len() > MAX_INLINE_BLOB_BYTES as usize) {
                return Err(err_invalid("patch exceeds 2 MiB limit"));
            }

            let repo_root_opt = opt_str(obj, "repo_root").or_else(|| opt_str(obj, "workspace_root"));
            if let Some(raw_root) = repo_root_opt {
                let canon_root = resolve_workspace_root(&self.runtime, &raw_root)?;
                if patch.is_none() && cref.scheme == ChangeScheme::Patch {
                    let has_head = run_git(&self.runtime, &canon_root, &["rev-parse", "--verify", "HEAD"])
                        .await
                        .is_ok();
                    let diff_args: &[&str] = if has_head {
                        &["diff", "HEAD", "--no-ext-diff", "--no-color"]
                    } else {
                        &["diff", "--cached", "--no-ext-diff", "--no-color"]
                    };
                    let raw_bytes = run_git(&self.runtime, &canon_root, diff_args).await?;
                    if raw_bytes.len() > MAX_INLINE_BLOB_BYTES as usize {
                        return Err(err_invalid("captured git diff exceeds 2 MiB limit"));
                    }
                    patch = Some(String::from_utf8_lossy(&raw_bytes).into_owned());
                }
            }

            let engine = DiffEngine::new(Arc::clone(&ctx_store));
            let req = DiffCaptureReq {
                store: None,
                change_ref,
                label,
                include_untracked,
                patch,
                title,
            };
            let resp = run_cmd_blocking(move || {
                engine.capture(&caller, &req).map_err(map_diff_err)
            })
            .await?;
            serde_json::to_value(resp).map_err(|e| err_failed(e.to_string()))
        })
    }
}

// ---------------------------------------------------------------------------
// 4. `diff.comment` (DoorClass::TwoWay)
// ---------------------------------------------------------------------------

struct DiffCommentHandler {
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffCommentHandler {
    fn op(&self) -> &str {
        OP_DIFF_COMMENT
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let (cmd, caller) = load_and_verify_command_async(ctx).await?;
            let obj = parse_params_object(&params)?;
            let engine = DiffEngine::new(Arc::clone(&ctx_store));

            let action = opt_str(obj, "action").unwrap_or_else(|| {
                if obj.get("resolved").is_some_and(|v| !v.is_null()) {
                    "resolve".into()
                } else if obj.get("to_snapshot_hash").is_some_and(|v| !v.is_null()) {
                    "addressed".into()
                } else if opt_str(obj, "comment_id").is_some() {
                    "reply".into()
                } else {
                    "create".into()
                }
            });

            match action.as_str() {
                "reply" => {
                    let req = DiffReplyReq {
                        store: None,
                        comment_id: req_str(obj, "comment_id")?,
                        body: req_str(obj, "body")?,
                        reply_id: opt_str(obj, "reply_id"),
                        publish_state: obj
                            .get("publish_state")
                            .filter(|v| !v.is_null())
                            .map(|v| serde_json::from_value(v.clone()))
                            .transpose()
                            .map_err(|e| err_invalid(format!("invalid 'publish_state': {e}")))?,
                        reopen: opt_bool(obj, "reopen")?,
                        propose_resolve: opt_bool(obj, "propose_resolve")?,
                        await_targets: obj
                            .get("await_targets")
                            .filter(|v| !v.is_null())
                            .map(|v| serde_json::from_value(v.clone()))
                            .transpose()
                            .map_err(|e| err_invalid(format!("invalid 'await_targets': {e}")))?
                            .unwrap_or_default(),
                        expected_version: obj.get("expected_version").and_then(Value::as_u64),
                    };
                    let resp = run_cmd_blocking(move || {
                        engine.reply(&caller, &req).map_err(map_diff_err)
                    })
                    .await?;
                    serde_json::to_value(resp).map_err(|e| err_failed(e.to_string()))
                }
                "addressed" => {
                    let req = DiffAddressedReq {
                        store: None,
                        comment_id: req_str(obj, "comment_id")?,
                        task_id: req_str(obj, "task_id")?,
                        from_rev: req_str(obj, "from_rev")?,
                        from_snapshot_hash: opt_str(obj, "from_snapshot_hash"),
                        to_rev: req_str(obj, "to_rev")?,
                        to_snapshot_hash: req_str(obj, "to_snapshot_hash")?,
                        summary: req_str(obj, "summary")?,
                        touched_anchor: opt_bool(obj, "touched_anchor")?.unwrap_or(true),
                        propose_resolve: opt_bool(obj, "propose_resolve")?,
                        stage_draft_reply: opt_bool(obj, "stage_draft_reply")?,
                        await_targets: obj
                            .get("await_targets")
                            .filter(|v| !v.is_null())
                            .map(|v| serde_json::from_value(v.clone()))
                            .transpose()
                            .map_err(|e| err_invalid(format!("invalid 'await_targets': {e}")))?
                            .unwrap_or_default(),
                        expected_version: obj.get("expected_version").and_then(Value::as_u64),
                    };
                    let resp = run_cmd_blocking(move || {
                        engine.mark_addressed(&caller, &req).map_err(map_diff_err)
                    })
                    .await?;
                    serde_json::to_value(resp).map_err(|e| err_failed(e.to_string()))
                }
                "resolve" | "reopen" => {
                    let resolved = if action == "reopen" {
                        false
                    } else {
                        opt_bool(obj, "resolved")?.unwrap_or(true)
                    };
                    let req = DiffResolveReq {
                        store: None,
                        comment_id: req_str(obj, "comment_id")?,
                        resolved,
                        await_targets: obj
                            .get("await_targets")
                            .filter(|v| !v.is_null())
                            .map(|v| serde_json::from_value(v.clone()))
                            .transpose()
                            .map_err(|e| err_invalid(format!("invalid 'await_targets': {e}")))?
                            .unwrap_or_default(),
                        expected_version: obj.get("expected_version").and_then(Value::as_u64),
                    };
                    let resp = run_cmd_blocking(move || {
                        engine.resolve(&caller, &req).map_err(map_diff_err)
                    })
                    .await?;
                    serde_json::to_value(resp).map_err(|e| err_failed(e.to_string()))
                }
                "create" => {
                    let change_ref = req_str(obj, "change_ref")?;
                    let body = req_str(obj, "body")?;
                    let anchor: CommentAnchor = serde_json::from_value(
                        obj.get("anchor")
                            .cloned()
                            .ok_or_else(|| err_invalid("diff.comment create requires 'anchor'"))?,
                    )
                    .map_err(|e| err_invalid(format!("invalid 'anchor': {e}")))?;
                    let kind: CommentKind = obj
                        .get("kind")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()
                        .map_err(|e| err_invalid(format!("invalid 'kind': {e}")))?
                        .unwrap_or(CommentKind::Note);
                    let publish_state: Option<PublishState> = obj
                        .get("publish_state")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()
                        .map_err(|e| err_invalid(format!("invalid 'publish_state': {e}")))?;
                    let spawn_task = opt_bool(obj, "spawn_task")?.or(Some(false));
                    let client_op_id = opt_str(obj, "client_op_id")
                        .or_else(|| cmd.client_op_id.clone())
                        .unwrap_or_else(|| format!("diffcmt:{}", ctx.command_id));
                    let req = DiffSubmitReviewReq {
                        store: None,
                        change_ref,
                        client_op_id,
                        drafts: vec![DraftCommentInput {
                            id: opt_str(obj, "id"),
                            anchor,
                            body,
                            kind,
                            publish_state,
                            spawn_task,
                            user_intent: opt_str(obj, "user_intent"),
                            await_targets: obj
                                .get("await_targets")
                                .filter(|v| !v.is_null())
                                .map(|v| serde_json::from_value(v.clone()))
                                .transpose()
                                .map_err(|e| err_invalid(format!("invalid 'await_targets': {e}")))?
                                .unwrap_or_default(),
                        }],
                        selected_comments: Vec::new(),
                        grouping: SubmitGrouping::default(),
                        mode: None,
                        channel: opt_str(obj, "channel"),
                        workspace_id: opt_str(obj, "workspace_id"),
                        reviewed_task_id: opt_str(obj, "reviewed_task_id"),
                        priority: obj
                            .get("priority")
                            .and_then(Value::as_u64)
                            .map(|p| u8::try_from(p).unwrap_or(u8::MAX)),
                    };
                    let cfg = self.runtime.config.clone();
                    let resp = run_cmd_blocking(move || {
                        engine.submit_review(&caller, &cfg, &req).map_err(map_diff_err)
                    })
                    .await?;
                    serde_json::to_value(resp).map_err(|e| err_failed(e.to_string()))
                }
                other => Err(err_invalid(format!(
                    "invalid diff.comment action '{other}': expected create, reply, addressed, resolve, or reopen"
                ))),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 5. `diff.review.submit` (DoorClass::TwoWay)
// ---------------------------------------------------------------------------

struct DiffReviewSubmitHandler {
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffReviewSubmitHandler {
    fn op(&self) -> &str {
        OP_DIFF_REVIEW_SUBMIT
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_store = resolve_command_backend(&ctx.store);
            let (cmd, caller) = load_and_verify_command_async(ctx).await?;
            let mut obj = parse_params_object(&params)?.clone();
            if obj
                .get("client_op_id")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                let fallback = cmd
                    .client_op_id
                    .clone()
                    .unwrap_or_else(|| format!("diffrev:{}", ctx.command_id));
                obj.insert("client_op_id".into(), json!(fallback));
            }
            let req: DiffSubmitReviewReq = serde_json::from_value(Value::Object(obj))
                .map_err(|e| err_invalid(format!("invalid diff.review.submit params: {e}")))?;
            let engine = DiffEngine::new(Arc::clone(&ctx_store));
            let cfg = self.runtime.config.clone();
            let resp = run_cmd_blocking(move || {
                engine.submit_review(&caller, &cfg, &req).map_err(map_diff_err)
            })
            .await?;
            serde_json::to_value(resp).map_err(|e| err_failed(e.to_string()))
        })
    }
}

// ---------------------------------------------------------------------------
// 6. `diff.stage` (DoorClass::TwoWay)
// ---------------------------------------------------------------------------

struct DiffStageHandler {
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffStageHandler {
    fn op(&self) -> &str {
        OP_DIFF_STAGE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let (_cmd, _caller) = load_and_verify_command_async(ctx).await?;
            let obj = parse_params_object(&params)?;
            let raw_root = opt_str(obj, "repo_root")
                .or_else(|| opt_str(obj, "workspace_root"))
                .ok_or_else(|| err_invalid("diff.stage requires 'repo_root'"))?;
            let canon_root = resolve_workspace_root(&self.runtime, &raw_root)?;
            let paths = req_rel_paths(obj, &canon_root)?;
            let unstage = opt_bool(obj, "unstage")?.unwrap_or(false);

            let mut args: Vec<&str> = if unstage {
                vec!["reset", "-q", "HEAD", "--"]
            } else {
                vec!["add", "--"]
            };
            for p in &paths {
                args.push(p.as_str());
            }
            run_git(&self.runtime, &canon_root, &args).await?;
            let files = git_status_for_paths(&self.runtime, &canon_root, &paths).await?;

            Ok(json!({
                "ok": true,
                "repo_root": canon_root.to_string_lossy(),
                "action": if unstage { "unstage" } else { "stage" },
                "paths": paths,
                "files": files,
            }))
        })
    }
}

// ---------------------------------------------------------------------------
// 7. `diff.revert` (DoorClass::OneWay)
// ---------------------------------------------------------------------------

struct DiffRevertHandler {
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffRevertHandler {
    fn op(&self) -> &str {
        OP_DIFF_REVERT
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let ctx_c = ctx.clone();
            let ctx_store = resolve_command_backend(&ctx.store);
            let params_c = params.clone();
            run_cmd_blocking(move || {
                let (cmd, _caller) = load_and_verify_command(&ctx_c, ctx_store.as_ref())?;
                verify_pinned_one_way_approval(&ctx_c, ctx_store.as_ref(), &cmd, &params_c)
            })
            .await?;
            let obj = parse_params_object(&params)?;
            let raw_root = opt_str(obj, "repo_root")
                .or_else(|| opt_str(obj, "workspace_root"))
                .ok_or_else(|| err_invalid("diff.revert requires 'repo_root'"))?;
            let canon_root = resolve_workspace_root(&self.runtime, &raw_root)?;
            let paths = req_rel_paths(obj, &canon_root)?;
            let restore_staged = opt_bool(obj, "restore_staged")?.unwrap_or(false);
            let remove_untracked = opt_bool(obj, "remove_untracked")?.unwrap_or(false);

            let before = git_status_for_paths(&self.runtime, &canon_root, &paths).await?;
            let mut untracked_paths = Vec::new();
            let mut staged_paths = Vec::new();
            let mut tracked_paths = Vec::new();
            for item in &before {
                let Some(p) = item.get("path").and_then(Value::as_str) else {
                    continue;
                };
                let is_untracked = item.get("untracked").and_then(Value::as_bool) == Some(true);
                let x = item
                    .get("index_status")
                    .and_then(Value::as_str)
                    .unwrap_or(" ");
                let y = item
                    .get("worktree_status")
                    .and_then(Value::as_str)
                    .unwrap_or(" ");
                if is_untracked {
                    untracked_paths.push(p.to_string());
                } else {
                    if x != " " && (restore_staged || x == "A") {
                        staged_paths.push(p.to_string());
                    }
                    if x != "A" && (y != " " || restore_staged) {
                        tracked_paths.push(p.to_string());
                    }
                }
            }
            if !untracked_paths.is_empty() && !remove_untracked {
                return Err(err_failed(format!(
                    "refusing to delete untracked path(s) {:?} without remove_untracked=true",
                    untracked_paths
                )));
            }

            if !staged_paths.is_empty() {
                let has_head = run_git(&self.runtime, &canon_root, &["rev-parse", "--verify", "HEAD"])
                    .await
                    .is_ok();
                let mut args: Vec<&str> = if has_head {
                    vec!["reset", "-q", "HEAD", "--"]
                } else {
                    vec!["rm", "--cached", "-q", "--"]
                };
                for p in &staged_paths {
                    args.push(p.as_str());
                }
                run_git(&self.runtime, &canon_root, &args).await?;
            }
            if !tracked_paths.is_empty() {
                let mut args: Vec<&str> = vec!["checkout", "--"];
                for p in &tracked_paths {
                    args.push(p.as_str());
                }
                run_git(&self.runtime, &canon_root, &args).await?;
            }
            for rel in &untracked_paths {
                let safe_rel = validate_workspace_rel_path(&canon_root, rel)?;
                let full = canon_root.join(&safe_rel);
                if let Ok(meta) = std::fs::symlink_metadata(&full) {
                    if meta.file_type().is_symlink() {
                        return Err(err_invalid(format!(
                            "refusing to delete symlink '{safe_rel}' during diff.revert"
                        )));
                    }
                    let canon_file = std::fs::canonicalize(&full)
                        .map_err(|e| err_failed(format!("canonicalize '{safe_rel}': {e}")))?;
                    if !canon_file.starts_with(&canon_root) {
                        return Err(err_invalid(format!(
                            "path '{safe_rel}' resolves outside workspace root"
                        )));
                    }
                    if meta.is_dir() {
                        std::fs::remove_dir_all(&canon_file)
                            .map_err(|e| err_failed(format!("remove dir '{safe_rel}': {e}")))?;
                    } else {
                        std::fs::remove_file(&canon_file)
                            .map_err(|e| err_failed(format!("remove file '{safe_rel}': {e}")))?;
                    }
                }
            }

            let after = git_status_for_paths(&self.runtime, &canon_root, &paths).await?;
            Ok(json!({
                "ok": true,
                "repo_root": canon_root.to_string_lossy(),
                "reverted_paths": paths,
                "restore_staged": restore_staged,
                "remove_untracked": remove_untracked,
                "files": after,
            }))
        })
    }
}

/// Registers all `diff.*` `CommandHandler`s (`diff.status`, `diff.show`,
/// `diff.capture_snapshot`, `diff.comment`, `diff.review.submit`, `diff.stage`, `diff.revert`)
/// on `registry`.
pub fn register_diff_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
    runtime: Arc<DiffCommandRuntime>,
) -> Result<(), String> {
    registry.register(Arc::new(DiffStatusHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(DiffShowHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(DiffCaptureSnapshotHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(DiffCommentHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(DiffReviewSubmitHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(DiffStageHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(DiffRevertHandler { runtime }))?;
    Ok(())
}

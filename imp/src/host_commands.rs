//! Host-level `W3f` `agent_command` implementations (`attachments.*`, `inspect.*`,
//! `upgrade.*`) wired into [`impromptu_agents::CommandHandlerRegistry`] strictly
//! inside [`crate::builtins`].
//!
//! Keeps this module and [`crate::agent_cli`] free of `impromptu_agents` imports
//! per `architecture_test` and `doctor.sh`.

use crate::default_config::oss_embedded_plugin_manifests;
use crate::runtime::{default_state_dir, scrub_child_env};
#[cfg(feature = "pkg-agents")]
use crate::supervise::{is_unstamped_dev_version, read_cached_update_catalog};
use crate::supervise::{
    append_upgrade_log_line, apply_fast_cargo_tuning, apply_oss_release_update,
    bound_upgrade_log_tail, detect_postgres_pre_migrate_backup, ensure_private_dir_strict,
    env_release_base_url, evaluate_server_apply_readiness, has_command_updater,
    is_external_binary_drifted_from_current_slot, is_oss_release_apply_channel,
    is_release_channel_without_custom_updater, load_server_upgrade_config, now_epoch_ms,
    probe_release_base_url_for_version, read_upgrade_log_tail, resolve_active_imp_binary,
    resolve_fast_cargo_build_async, resolve_release_base_url, resolve_runtime_cli_sync_target,
    resolve_runtime_supervise_layout, resolve_server_pg_bin_dir, run_postgres_pre_migrate_backup,
    run_sqlite_backup, scrub_update_probe_error, scrub_upgrade_log_entry, send_supervise_request,
    spawn_detached_supervisor_apply, sync_active_slot_from_binary, sync_slot_id_for_rev,
    updater_reload_target, write_cached_update_catalog, DetachedApplySource,
    DetachedSupervisorApplySpec, OssReleaseApplyError, OssReleaseApplyRequest, SuperviseLayout,
    SuperviseRequest, MAX_UPGRADE_LOG_TAIL_LINES,
};
use impromptu_core::plugin::PluginManifest;
use impromptu_core::redact::redact_secrets;
use impromptu_postgres_store::migrate::{
    derive_mirror_id, parse_endpoint_uri, read_migration_state, read_mirror_status,
    request_mirror_stop, validate_mirror_id, MigrateRollbackMode, SecretsMode,
    DEFAULT_DRAIN_TIMEOUT_SECS, DEFAULT_MAX_PREFLIGHT_LAG_EVENTS, DEFAULT_MIRROR_POLL_MS,
    EXIT_AUTH, EXIT_DRAIN_TIMEOUT, EXIT_PARITY_MISMATCH, EXIT_PREFLIGHT, EXIT_READYZ_FAILED,
    EXIT_USAGE, E_MIGRATION_IN_PROGRESS, E_PARITY_MISMATCH, E_PREFLIGHT_FAILED, E_READYZ_FAILED,
    E_USAGE,
};
use impromptu_postgres_store::{
    redact_endpoint_uri, validate_argv_url_no_password, BackupDefaults, BackupPostgresArgs,
    DEFAULT_BACKUP_KEEP, DEFAULT_MIRROR_BATCH_SIZE, E_SECRET_IN_ARGV,
};
use impromptu_services::auto_update::{
    acquire_head_sync_lock_async, build_catalog_snapshot_from_probe, build_detector,
    build_oss_pipeline, build_version, collect_cloud_health, load_upgrade_config,
    probe_cloud_target, read_active_head_sync_lock, sync_cloud_health_to_store,
    sync_update_catalog_to_store, update_cloud_prefs, validate_cloud_launch_catalog,
    validate_cloud_target_url, validate_version_token, BuildInfo, CatalogProbeInput,
    CloudHealthCollectOpts, EgressTrafficClass, PackageUpdateCatalogEntry, SourceBuildUpdater,
    SyncRunReport, UpdateCandidate, UpdateCatalogSnapshot, UpdateDetector, UpdateInvasivenessTier,
    UpdateOutcome, UpdateSourceMode, UpdaterConfig, UpgradeConfig, VersionUpdateState,
    E_CLOUD_TARGET_BLOCKED, E_CLOUD_TARGET_INVALID_INPUT, E_SEALED_ENVELOPE_UNAVAILABLE,
};
use impromptu_services::blobs::{
    delete_blob_in_store, get_blob_from_store, get_blob_meta_from_store, list_blob_ids_in_store,
    validate_blob_id, DEFAULT_MAX_BLOB_BYTES,
};
use impromptu_store::policy::ALL_POLICY_NODE_IDS;
use impromptu_store::{
    is_human_principal, sha256_hex_json, validate_store_relative_path, Caller,
    DeclarativePolicyEngine, EventFilter, EventQuery, Node, ReadAuthContext, ReadAuthorizer, Store,
    StoreEvent, StoreEventKind, StoreRead,
};
use impromptu_turn::DoorClass;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;

const ENV_ATTACHMENTS_DIR: &str = "IMP_ATTACHMENTS_DIR";
const MAX_ATTACHMENT_LIST_LIMIT: usize = 100;
const MAX_ATTACHMENT_READ_BYTES: usize = DEFAULT_MAX_BLOB_BYTES;
const MAX_TOOLS_LIST_LIMIT: usize = 200;

/// Error returned by [`execute_host_command`], mapped to `impromptu_agents::AgentCommandError`
/// inside [`crate::builtins`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostCommandErrKind {
    InvalidCommand,
    HandlerFailed,
    ApprovalRequired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostCommandError {
    pub kind: HostCommandErrKind,
    pub message: String,
    pub details: Option<Value>,
}

impl HostCommandError {
    fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

#[derive(Clone)]
pub(crate) struct HostCommandCtx {
    pub store_id: String,
    pub store: Store,
    pub agent_name: String,
    pub agent_principal: String,
    pub role: Option<String>,
    pub boot_id: String,
    pub command_id: String,
    pub door: DoorClass,
    pub now_ms: i64,
    pub config_path: Option<PathBuf>,
}

/// Embedded `tools/deploy/cloud/manifest.json` served by `cloud.launch_catalog`.
pub const EMBEDDED_CLOUD_MANIFEST_JSON: &str = include_str!("../../tools/deploy/cloud/manifest.json");

/// All host-level `W3f` / `Cloud C5` `agent_command` operation names registered by [`crate::builtins`].
pub const HOST_COMMAND_OPS: &[&str] = &[
    "attachments.list",
    "attachments.read",
    "attachments.delete",
    "inspect.status",
    "inspect.tools",
    "inspect.schemas",
    "inspect.hooks",
    "upgrade.check",
    "upgrade.status",
    "upgrade.plan",
    "upgrade.apply",
    "cloud.launch_catalog",
    "cloud.health",
    "cloud.target_probe",
    "cloud.target_connect",
    "state.mirror_start",
    "state.mirror_status",
    "state.mirror_stop",
    "state.migrate_plan",
    "state.migrate_cutover",
    "state.migrate_rollback",
    "state.backup",
];

fn invalid_params(msg: impl Into<String>) -> HostCommandError {
    HostCommandError {
        kind: HostCommandErrKind::InvalidCommand,
        message: msg.into(),
        details: None,
    }
}

fn handler_err(msg: impl Into<String>) -> HostCommandError {
    HostCommandError {
        kind: HostCommandErrKind::HandlerFailed,
        message: msg.into(),
        details: None,
    }
}

fn approval_err(msg: impl Into<String>) -> HostCommandError {
    HostCommandError {
        kind: HostCommandErrKind::ApprovalRequired,
        message: msg.into(),
        details: None,
    }
}

fn parse_params<T: serde::de::DeserializeOwned + Default>(
    params: Value,
) -> Result<T, HostCommandError> {
    if params.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(params).map_err(|e| invalid_params(format!("invalid command params: {e}")))
}

pub(crate) fn host_command_min_door(op: &str) -> DoorClass {
    match op {
        "attachments.list"
        | "attachments.read"
        | "inspect.status"
        | "inspect.tools"
        | "inspect.schemas"
        | "inspect.hooks"
        | "upgrade.check"
        | "upgrade.status"
        | "upgrade.plan"
        | "cloud.launch_catalog"
        | "cloud.health"
        | "cloud.target_probe"
        | "state.mirror_status"
        | "state.migrate_plan" => DoorClass::Read,
        "attachments.delete" | "cloud.target_connect" | "state.mirror_stop" | "state.backup" => {
            DoorClass::TwoWay
        }
        "upgrade.apply"
        | "state.mirror_start"
        | "state.migrate_cutover"
        | "state.migrate_rollback" => DoorClass::OneWay,
        _ => DoorClass::OneWay,
    }
}

/// Execution timeout for `upgrade.apply` (covers release archive download/extraction/soak as well
/// as `head`-channel source builds; capped at `MAX_COMMAND_TIMEOUT_MS`).
const UPGRADE_APPLY_COMMAND_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(impromptu_core::state::MAX_COMMAND_TIMEOUT_MS);
/// Source-build subprocess timeout inside `upgrade.apply`, kept 30s below
/// [`UPGRADE_APPLY_COMMAND_TIMEOUT`] so `run_command_streaming` kills the child process group and
/// returns structured error logs before `CommandExecutor` cancels the command future.
const UPGRADE_APPLY_SOURCE_BUILD_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(570);
/// Brief delay before invoking a self-replacing `exec`/`systemd` autoreloader so
/// `CommandExecutor::finish_terminal` can persist `status:succeeded` (`restarting: true`) first.
const DEFERRED_AUTORELOAD_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

pub(crate) fn host_command_timeout(op: &str) -> std::time::Duration {
    match op {
        "upgrade.apply" => UPGRADE_APPLY_COMMAND_TIMEOUT,
        _ => std::time::Duration::from_millis(impromptu_core::state::DEFAULT_COMMAND_TIMEOUT_MS),
    }
}

fn attachments_root_dir() -> PathBuf {
    if let Ok(raw) = std::env::var(ENV_ATTACHMENTS_DIR) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_state_dir().join("attachments")
}

/// Validates a relative attachment path strictly: rejects empty paths, NUL
/// bytes, Windows/Unix root prefixes, `.`/`..` traversal, and any symlink that
/// resolves outside the bounded `root` directory (or any symlink at all when
/// `reject_symlinks` is true, e.g. for `attachments.delete`).
fn resolve_safe_attachment_path(
    root: &Path,
    raw_rel: &str,
    must_exist: bool,
    reject_symlinks: bool,
) -> Result<(String, PathBuf), HostCommandError> {
    let rel = validate_store_relative_path(raw_rel)
        .map_err(|e| invalid_params(format!("unsafe attachment path: {e}")))?;
    let p = Path::new(&rel);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::CurDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(invalid_params("attachment path must be clean and relative"));
    }

    let root_canon = fs::canonicalize(root)
        .map_err(|e| invalid_params(format!("attachments root unavailable: {e}")))?;
    let joined = root_canon.join(p);

    // Walk existing path components without following an escaping symlink.
    let mut probe = root_canon.clone();
    for comp in p.components() {
        if let Component::Normal(seg) = comp {
            probe.push(seg);
            match fs::symlink_metadata(&probe) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        if reject_symlinks {
                            return Err(invalid_params(
                                "attachment symlink is not permitted for this operation",
                            ));
                        }
                        let target_canon = fs::canonicalize(&probe).map_err(|e| {
                            invalid_params(format!("unresolvable attachment symlink: {e}"))
                        })?;
                        if !target_canon.starts_with(&root_canon) {
                            return Err(invalid_params(
                                "attachment symlink escapes bounded root directory",
                            ));
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if must_exist {
                        return Err(handler_err(format!("attachment path '{rel}' not found")));
                    }
                    break;
                }
                Err(e) => return Err(handler_err(format!("attachment stat failed: {e}"))),
            }
        }
    }

    if must_exist {
        if reject_symlinks {
            let leaf_meta = fs::symlink_metadata(&joined)
                .map_err(|e| handler_err(format!("attachment path '{rel}' unavailable: {e}")))?;
            if leaf_meta.file_type().is_symlink() {
                return Err(invalid_params(
                    "attachment symlink is not permitted for this operation",
                ));
            }
            if let Some(parent) = joined.parent() {
                let parent_canon = fs::canonicalize(parent).map_err(|e| {
                    handler_err(format!("attachment parent '{rel}' unavailable: {e}"))
                })?;
                if !parent_canon.starts_with(&root_canon) {
                    return Err(invalid_params("attachment path escapes bounded root directory"));
                }
            }
            return Ok((rel, joined));
        }
        let canon = fs::canonicalize(&joined)
            .map_err(|e| handler_err(format!("attachment path '{rel}' unavailable: {e}")))?;
        if !canon.starts_with(&root_canon) {
            return Err(invalid_params("attachment path escapes bounded root directory"));
        }
        return Ok((rel, canon));
    }

    Ok((rel, joined))
}

fn load_command_owner_and_blob_auth(
    store: &Store,
    command_id: &str,
) -> Result<(String, Arc<dyn ReadAuthorizer>, ReadAuthContext), HostCommandError> {
    let cmd_node = store
        .node_get(command_id)
        .map_err(|e| handler_err(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            approval_err(format!("command '{command_id}' missing or deleted"))
        })?;
    let owner = cmd_node.owner.trim().to_string();
    let authz = store
        .declarative_policy_read_authorizer()
        .unwrap_or_else(|| Arc::new(DeclarativePolicyEngine::new()).read_authorizer());
    let rctx = ReadAuthContext {
        principal: owner.clone(),
        is_human: is_human_principal(&owner),
    };
    Ok((owner, authz, rctx))
}

fn authorize_blob_read_for_owner(
    store: &Store,
    authz: &dyn ReadAuthorizer,
    rctx: &ReadAuthContext,
    sha: &str,
) -> Result<Option<Node>, HostCommandError> {
    let blob_node_id = format!("blob:{sha}");
    let Some(node) = store
        .node_get(&blob_node_id)
        .map_err(|e| handler_err(format!("blob node lookup failed: {e}")))?
        .filter(|n| !n.deleted)
    else {
        return Ok(None);
    };
    let read_fn = |req: StoreRead| store.backend().read(req);
    let allowed = authz
        .can_read_node(rctx, &node, Some(&read_fn))
        .map_err(|e| handler_err(format!("blob ACL check failed: {e}")))?;
    if !allowed {
        return Err(approval_err(format!(
            "permission denied: caller '{}' cannot access attachment blob '{sha}'",
            rctx.principal
        )));
    }
    Ok(Some(node))
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn encode_payload(bytes: &[u8]) -> (&'static str, String) {
    match std::str::from_utf8(bytes) {
        Ok(text) => ("utf8", text.to_string()),
        Err(_) => ("base64", encode_base64(bytes)),
    }
}

// ---------------------------------------------------------------------------
// attachments.list | attachments.read | attachments.delete
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AttachmentsListParams {
    path: Option<String>,
    limit: Option<usize>,
}

async fn run_attachments_list(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
        let p: AttachmentsListParams = parse_params(params)?;
        let limit = p.limit.unwrap_or(50).clamp(1, MAX_ATTACHMENT_LIST_LIMIT);
        let store = ctx.store.clone();
        let command_id = ctx.command_id.clone();
        tokio::task::spawn_blocking(move || {
            let (_, authz, rctx) = load_command_owner_and_blob_auth(&store, &command_id)?;
            let mut items = Vec::new();
            if let Some(ref rel_dir) = p.path {
                let root = attachments_root_dir();
                let (clean_rel, dir_path) = resolve_safe_attachment_path(&root, rel_dir, true, false)?;
                if !dir_path.is_dir() {
                    return Err(invalid_params(format!(
                        "attachment path '{clean_rel}' is not a directory"
                    )));
                }
                let entries = fs::read_dir(&dir_path)
                    .map_err(|e| handler_err(format!("read_dir failed: {e}")))?;
                let mut rel_names = Vec::new();
                for entry in entries {
                    let entry = entry.map_err(|e| handler_err(format!("read_dir entry: {e}")))?;
                    let ft = entry.file_type().map_err(|e| handler_err(format!("stat: {e}")))?;
                    if ft.is_symlink() || !ft.is_file() {
                        continue;
                    }
                    let meta = entry.metadata().map_err(|e| handler_err(format!("stat: {e}")))?;
                    let name = entry.file_name().to_string_lossy().to_string();
                    rel_names.push((format!("{clean_rel}/{name}"), meta.len()));
                    if rel_names.len() >= limit {
                        break;
                    }
                }
                rel_names.sort_by(|a, b| a.0.cmp(&b.0));
                for (path, size_bytes) in rel_names {
                    items.push(json!({
                        "kind": "file",
                        "path": path,
                        "size_bytes": size_bytes,
                    }));
                }
                return Ok(json!({
                    "ok": true,
                    "source": "directory",
                    "count": items.len(),
                    "items": items,
                }));
            }

            let blob_ids = list_blob_ids_in_store(&store, limit).map_err(handler_err)?;
            for id in blob_ids {
                match authorize_blob_read_for_owner(&store, authz.as_ref(), &rctx, &id) {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => continue,
                }
                if let Some(meta) = get_blob_meta_from_store(&store, &id).map_err(handler_err)? {
                    items.push(json!({
                        "kind": "blob",
                        "id": meta.id,
                        "mime_type": meta.mime_type,
                        "filename": meta.filename,
                        "size_bytes": meta.size_bytes,
                    }));
                }
            }
            let root = attachments_root_dir();
            if root.is_dir() && items.len() < limit {
                if let Ok(root_canon) = fs::canonicalize(&root) {
                    let mut file_items = Vec::new();
                    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root_canon, String::new(), 0)];
                    while let Some((dir, rel_prefix, depth)) = stack.pop() {
                        if items.len() + file_items.len() >= limit || depth > 16 {
                            continue;
                        }
                        if let Ok(entries) = fs::read_dir(&dir) {
                            for entry in entries.flatten() {
                                if items.len() + file_items.len() >= limit {
                                    break;
                                }
                                let Ok(ft) = entry.file_type() else {
                                    continue;
                                };
                                if ft.is_symlink() {
                                    continue;
                                }
                                let name = entry.file_name().to_string_lossy().to_string();
                                let rel = if rel_prefix.is_empty() {
                                    name
                                } else {
                                    format!("{rel_prefix}/{name}")
                                };
                                if ft.is_dir() {
                                    stack.push((entry.path(), rel, depth + 1));
                                } else if ft.is_file() {
                                    if let Ok(meta) = entry.metadata() {
                                        file_items.push((rel, meta.len()));
                                    }
                                }
                            }
                        }
                    }
                    file_items.sort_by(|a, b| a.0.cmp(&b.0));
                    for (rel, size_bytes) in file_items {
                        items.push(json!({
                            "kind": "file",
                            "path": rel,
                            "size_bytes": size_bytes,
                        }));
                    }
                }
            }
            Ok(json!({
                "ok": true,
                "count": items.len(),
                "items": items,
            }))
        })
        .await
        .map_err(|e| handler_err(format!("attachments.list task failed: {e}")))?
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AttachmentsReadParams {
    id: Option<String>,
    path: Option<String>,
    max_bytes: Option<usize>,
}

async fn run_attachments_read(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
        let p: AttachmentsReadParams = parse_params(params)?;
        let max_bytes = p.max_bytes.unwrap_or(MAX_ATTACHMENT_READ_BYTES).clamp(1, MAX_ATTACHMENT_READ_BYTES);
        match (p.id, p.path) {
            (Some(raw_id), None) => {
                let sha = validate_blob_id(&raw_id)
                    .map_err(|e| invalid_params(format!("invalid attachment id: {e}")))?;
                let store = ctx.store.clone();
                let command_id = ctx.command_id.clone();
                tokio::task::spawn_blocking(move || {
                    let (_, authz, rctx) = load_command_owner_and_blob_auth(&store, &command_id)?;
                    if authorize_blob_read_for_owner(&store, authz.as_ref(), &rctx, &sha)?.is_none() {
                        return Err(handler_err(format!("attachment blob '{sha}' not found")));
                    }
                    let blob = get_blob_from_store(&store, &sha)
                        .map_err(handler_err)?
                        .ok_or_else(|| handler_err(format!("attachment blob '{sha}' not found")))?;
                    if blob.data.len() > max_bytes {
                        return Err(invalid_params(format!(
                            "attachment blob '{sha}' ({} bytes) exceeds max_bytes ({max_bytes})",
                            blob.data.len()
                        )));
                    }
                    let (encoding, data) = encode_payload(&blob.data);
                    Ok(json!({
                        "ok": true,
                        "id": blob.meta.id,
                        "mime_type": blob.meta.mime_type,
                        "filename": blob.meta.filename,
                        "size_bytes": blob.meta.size_bytes,
                        "encoding": encoding,
                        "data": data,
                    }))
                })
                .await
                .map_err(|e| handler_err(format!("attachments.read task failed: {e}")))?
            }
            (None, Some(raw_path)) => {
                tokio::task::spawn_blocking(move || {
                    let root = attachments_root_dir();
                    let (rel, full) = resolve_safe_attachment_path(&root, &raw_path, true, false)?;
                    let meta = fs::metadata(&full)
                        .map_err(|e| handler_err(format!("stat '{rel}' failed: {e}")))?;
                    if !meta.is_file() {
                        return Err(invalid_params(format!("attachment '{rel}' is not a file")));
                    }
                    if meta.len() > max_bytes as u64 {
                        return Err(invalid_params(format!(
                            "attachment '{rel}' ({} bytes) exceeds max_bytes ({max_bytes})",
                            meta.len()
                        )));
                    }
                    let file = fs::File::open(&full)
                        .map_err(|e| handler_err(format!("open '{rel}' failed: {e}")))?;
                    let mut buf = Vec::new();
                    file.take((max_bytes + 1) as u64)
                        .read_to_end(&mut buf)
                        .map_err(|e| handler_err(format!("read '{rel}' failed: {e}")))?;
                    if buf.len() > max_bytes {
                        return Err(invalid_params(format!(
                            "attachment '{rel}' exceeds max_bytes ({max_bytes})"
                        )));
                    }
                    let (encoding, data) = encode_payload(&buf);
                    Ok(json!({
                        "ok": true,
                        "path": rel,
                        "size_bytes": buf.len(),
                        "encoding": encoding,
                        "data": data,
                    }))
                })
                .await
                .map_err(|e| handler_err(format!("attachments.read task failed: {e}")))?
            }
            (Some(_), Some(_)) => Err(invalid_params("pass either 'id' or 'path', not both")),
            (None, None) => Err(invalid_params("attachments.read requires 'id' or 'path'")),
        }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AttachmentsDeleteParams {
    id: Option<String>,
    path: Option<String>,
}

async fn run_attachments_delete(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
        let p: AttachmentsDeleteParams = parse_params(params)?;
        let store_check = ctx.store.clone();
        let command_id = ctx.command_id.clone();
        let (cmd_owner, authz, rctx) = tokio::task::spawn_blocking(move || {
            let (owner, authz, rctx) = load_command_owner_and_blob_auth(&store_check, &command_id)?;
            if !is_human_principal(&owner) {
                return Err(approval_err(format!(
                    "attachments.delete command '{command_id}' must be owned by a human principal, not '{owner}'"
                )));
            }
            Ok((owner, authz, rctx))
        })
        .await
        .map_err(|e| handler_err(format!("attachments.delete auth task failed: {e}")))??;

        match (p.id, p.path) {
            (Some(raw_id), None) => {
                let sha = validate_blob_id(&raw_id)
                    .map_err(|e| invalid_params(format!("invalid attachment id: {e}")))?;
                let store = ctx.store.clone();
                let agent_principal = ctx.agent_principal.clone();
                tokio::task::spawn_blocking(move || {
                    let Some(blob_node) = authorize_blob_read_for_owner(&store, authz.as_ref(), &rctx, &sha)? else {
                        return Ok(json!({ "ok": true, "id": sha, "deleted": false }));
                    };
                    if blob_node.owner != cmd_owner {
                        return Err(approval_err(format!(
                            "permission denied: caller '{cmd_owner}' cannot delete blob '{sha}' owned by '{}'",
                            blob_node.owner
                        )));
                    }
                    let caller = if store.backend().is_remote_rpc() {
                        Caller::new(&agent_principal)
                    } else {
                        Caller::new(&cmd_owner)
                    };
                    let deleted = delete_blob_in_store(&store, &caller, &sha).map_err(handler_err)?;
                    Ok(json!({ "ok": true, "id": sha, "deleted": deleted }))
                })
                .await
                .map_err(|e| handler_err(format!("attachments.delete task failed: {e}")))?
            }
            (None, Some(raw_path)) => {
                tokio::task::spawn_blocking(move || {
                    let root = attachments_root_dir();
                    let (rel, full) = resolve_safe_attachment_path(&root, &raw_path, true, true)?;
                    let meta = fs::symlink_metadata(&full)
                        .map_err(|e| handler_err(format!("stat '{rel}' failed: {e}")))?;
                    if meta.file_type().is_symlink() {
                        return Err(invalid_params(format!("cannot delete symlink attachment '{rel}'")));
                    }
                    if !meta.is_file() {
                        return Err(invalid_params(format!("attachment '{rel}' is not a regular file")));
                    }
                    fs::remove_file(&full)
                        .map_err(|e| handler_err(format!("remove '{rel}' failed: {e}")))?;
                    Ok(json!({ "ok": true, "path": rel, "deleted": true }))
                })
                .await
                .map_err(|e| handler_err(format!("attachments.delete task failed: {e}")))?
            }
            (Some(_), Some(_)) => Err(invalid_params("pass either 'id' or 'path', not both")),
            (None, None) => Err(invalid_params("attachments.delete requires 'id' or 'path'")),
        }
}

// ---------------------------------------------------------------------------
// inspect.status | inspect.tools | inspect.schemas | inspect.hooks
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InspectStatusParams {
    include_policy: bool,
}

async fn run_inspect_status(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
        let p: InspectStatusParams = parse_params(params)?;
        let store = ctx.store.clone();
        let meta = tokio::task::spawn_blocking(move || -> Result<Value, String> {
            let sync = store.sync_meta().map_err(|e| e.to_string())?;
            let shared = impromptu_core::state::inspect_sovereign_roster(store.backend().as_ref())?.is_shared();
            let mut present_policies = Vec::new();
            if p.include_policy {
                for id in ALL_POLICY_NODE_IDS.iter().copied() {
                    if store.node_get(id).map_err(|e| e.to_string())?.is_some_and(|n| !n.deleted) {
                        present_policies.push(id);
                    }
                }
            }
            Ok(json!({
                "store_uid": sync.store_uid,
                "head_seq": sync.head_seq,
                "schema_version": sync.schema_version,
                "shared": shared,
                "present_policies": present_policies,
            }))
        })
        .await
        .map_err(|e| handler_err(format!("inspect.status task failed: {e}")))?
        .map_err(handler_err)?;

        Ok(json!({
            "ok": true,
            "version": build_version(),
            "agent": ctx.agent_name,
            "principal": ctx.agent_principal,
            "role": ctx.role,
            "boot_id": ctx.boot_id,
            "store_id": ctx.store_id,
            "pid": std::process::id(),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "now_ms": ctx.now_ms,
            "store": meta,
            "host_command_ops": HOST_COMMAND_OPS,
        }))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InspectToolsParams {
    name: Option<String>,
    include_schema: bool,
    limit: Option<usize>,
}

async fn run_inspect_tools(params: Value) -> Result<Value, HostCommandError> {
        let p: InspectToolsParams = parse_params(params)?;
        let limit = p.limit.unwrap_or(MAX_TOOLS_LIST_LIMIT).clamp(1, MAX_TOOLS_LIST_LIMIT);
        let filter = p.name.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let mut tools = Vec::new();
        for (plugin, raw_toml) in oss_embedded_plugin_manifests() {
            let Ok(manifest) = toml::from_str::<PluginManifest>(raw_toml) else {
                continue;
            };
            for tool in manifest.tools {
                if let Some(needle) = filter {
                    if !tool.name.contains(needle) && plugin != needle {
                        continue;
                    }
                }
                let mut entry = json!({
                    "plugin": plugin,
                    "name": tool.name,
                    "description": tool.description,
                    "door": tool.door,
                });
                if p.include_schema {
                    entry["parameters"] = tool.parameters;
                }
                tools.push(entry);
                if tools.len() >= limit {
                    break;
                }
            }
            if tools.len() >= limit {
                break;
            }
        }
        Ok(json!({
            "ok": true,
            "count": tools.len(),
            "tools": tools,
        }))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InspectSchemasParams {
    kind: Option<String>,
}

async fn run_inspect_schemas(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
        let p: InspectSchemasParams = parse_params(params)?;
        let store = ctx.store.clone();
        let filter = p.kind.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        tokio::task::spawn_blocking(move || {
            let doc = store
                .node_get(impromptu_store::policy::POLICY_GRAPH_SCHEMA)
                .map_err(|e| handler_err(format!("node_get failed: {e}")))?;
            let Some(node) = doc.filter(|n| !n.deleted) else {
                return Ok(json!({
                    "ok": true,
                    "seeded": false,
                    "nodes": [],
                    "edges": [],
                }));
            };
            let nodes: Vec<Value> = node
                .body
                .get("nodes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|v| {
                            filter.as_deref().is_none_or(|k| {
                                v.get("kind").and_then(Value::as_str) == Some(k)
                            })
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let edges: Vec<Value> = node
                .body
                .get("edges")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter(|v| {
                            filter.as_deref().is_none_or(|k| {
                                v.get("kind").and_then(Value::as_str) == Some(k)
                            })
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "ok": true,
                "seeded": true,
                "nodes": nodes,
                "edges": edges,
            }))
        })
        .await
        .map_err(|e| handler_err(format!("inspect.schemas task failed: {e}")))?
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InspectHooksParams {
    event: Option<String>,
}

async fn run_inspect_hooks(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
        let p: InspectHooksParams = parse_params(params)?;
        let store = ctx.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut present_policies = BTreeSet::new();
            for id in ALL_POLICY_NODE_IDS.iter().copied() {
                if store
                    .node_get(id)
                    .map_err(|e| handler_err(format!("node_get failed: {e}")))?
                    .is_some_and(|n| !n.deleted)
                {
                    present_policies.insert(id.to_string());
                }
            }
            let validators = store.commit_validator_names();
            Ok(json!({
                "ok": true,
                "event_filter": p.event,
                "commit_validators": validators,
                "present_policies": present_policies,
                "host_command_ops": HOST_COMMAND_OPS,
            }))
        })
        .await
        .map_err(|e| handler_err(format!("inspect.hooks task failed: {e}")))?
}

// ---------------------------------------------------------------------------
// upgrade.check | upgrade.status | upgrade.plan | upgrade.apply (OneWay)
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UpgradeStatusParams {
    probe: bool,
}

fn collect_embedded_package_catalog_entries() -> Vec<PackageUpdateCatalogEntry> {
    let mut entries = Vec::new();
    for (plugin, raw_toml) in oss_embedded_plugin_manifests() {
        let version = toml::from_str::<PluginManifest>(raw_toml)
            .ok()
            .and_then(|m| m.version)
            .and_then(|v| validate_version_token(&v).ok());
        entries.push(PackageUpdateCatalogEntry {
            name: (*plugin).to_string(),
            enabled: true,
            version,
            available_version: None,
            status: VersionUpdateState::UpToDate,
            reload_tier: UpdateInvasivenessTier::PackageSlotReload,
            summary: None,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

#[cfg(feature = "pkg-agents")]
const OSS_UPDATE_POLL_INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(feature = "pkg-agents")]
const OSS_UPDATE_POLL_MIN_INTERVAL_SECS: u64 = 30;
#[cfg(feature = "pkg-agents")]
const OSS_UPDATE_POLL_DISABLED_RECHECK: std::time::Duration = std::time::Duration::from_secs(60);

struct UpgradeProbeOutcome {
    detector_kind: Option<String>,
    detector_channel: Option<String>,
    probed_catalog: Option<UpdateCatalogSnapshot>,
    candidate: Option<UpdateCandidate>,
    probe_error: Option<String>,
}

fn load_host_upgrade_config(
    cfg_path: Option<&Path>,
    oss_default: bool,
) -> Result<(UpgradeConfig, Option<SuperviseLayout>), String> {
    if oss_default {
        let layout = resolve_runtime_supervise_layout(cfg_path)?;
        let cfg = load_server_upgrade_config(cfg_path, &layout, true)?;
        Ok((cfg, Some(layout)))
    } else {
        Ok((load_upgrade_config(cfg_path)?, None))
    }
}

async fn probe_upgrade_source(
    cfg: &UpgradeConfig,
    detector: Option<&dyn UpdateDetector>,
    env_base: Option<&str>,
    current_version: &str,
    now_ms: i64,
    do_probe: bool,
) -> UpgradeProbeOutcome {
    if !cfg.enabled {
        return UpgradeProbeOutcome {
            detector_kind: None,
            detector_channel: None,
            probed_catalog: None,
            candidate: None,
            probe_error: None,
        };
    }
    if let Some(base) = env_base {
        let (candidate, probe_error) = if do_probe {
            match probe_release_base_url_for_version(base, true, current_version).await {
                Ok(c) => (c, None),
                Err(e) => (None, Some(scrub_update_probe_error(&e))),
            }
        } else {
            (None, None)
        };
        return UpgradeProbeOutcome {
            detector_kind: Some("release".to_string()),
            detector_channel: Some("release".to_string()),
            probed_catalog: None,
            candidate,
            probe_error,
        };
    }
    if let Some(d) = detector {
        let detector_kind = Some(d.kind().to_string());
        let detector_channel = Some(d.channel().to_string());
        let (probed_catalog, candidate, probe_error) = if do_probe {
            match d.probe_catalog(now_ms).await {
                Ok(Some(rich)) => {
                    let cand = (rich.server.status == VersionUpdateState::UpdateAvailable).then(|| {
                        UpdateCandidate {
                            source: rich.server.channel.clone(),
                            current_rev: rich.server.current_rev.clone(),
                            target_rev: rich
                                .server
                                .available_rev
                                .clone()
                                .or_else(|| rich.server.available_version.clone())
                                .unwrap_or_else(|| rich.build_info.version.clone()),
                            summary: rich.server.summary.clone(),
                            metadata: serde_json::to_value(&rich).unwrap_or(Value::Null),
                        }
                    });
                    (Some(rich), cand, None)
                }
                Ok(None) => match d.probe().await {
                    Ok(c) => (None, c, None),
                    Err(e) => (None, None, Some(scrub_update_probe_error(&e))),
                },
                Err(e) => (None, None, Some(scrub_update_probe_error(&e))),
            }
        } else {
            (None, None, None)
        };
        return UpgradeProbeOutcome {
            detector_kind,
            detector_channel,
            probed_catalog,
            candidate,
            probe_error,
        };
    }
    if crate::oss_default_update_checker_enabled()
        && (cfg.is_release_artifact_mode() || is_release_channel_without_custom_updater(cfg))
    {
        let (candidate, probe_error) = if do_probe {
            let base = resolve_release_base_url(cfg);
            match probe_release_base_url_for_version(&base, false, current_version).await {
                Ok(c) => (c, None),
                Err(e) => (None, Some(scrub_update_probe_error(&e))),
            }
        } else {
            (None, None)
        };
        return UpgradeProbeOutcome {
            detector_kind: Some("release".to_string()),
            detector_channel: Some("release".to_string()),
            probed_catalog: None,
            candidate,
            probe_error,
        };
    }
    UpgradeProbeOutcome {
        detector_kind: None,
        detector_channel: None,
        probed_catalog: None,
        candidate: None,
        probe_error: None,
    }
}

struct AssembleSnapshotInput<'a> {
    cfg: &'a UpgradeConfig,
    layout: Option<&'a SuperviseLayout>,
    cfg_path: Option<&'a Path>,
    current_version: &'a str,
    exe_path: Option<&'a Path>,
    env_base: Option<&'a str>,
    oss_default: bool,
    do_probe: bool,
    schema_version: u64,
    now_ms: i64,
    outcome: &'a UpgradeProbeOutcome,
}

fn assemble_upgrade_snapshot(inp: AssembleSnapshotInput<'_>) -> UpdateCatalogSnapshot {
    let mut build_info = BuildInfo::current(inp.schema_version, None);
    if let Ok(ver) = validate_version_token(inp.current_version.trim().trim_start_matches('v')) {
        build_info.version = ver;
    }
    let packages = collect_embedded_package_catalog_entries();
    let mut snapshot = match inp.outcome.probed_catalog.clone() {
        Some(mut cat) => {
            cat.checked_at_ms = inp.now_ms.max(0);
            cat.read_only = false;
            cat.build_info.schema_version = inp.schema_version;
            if !packages.is_empty() {
                cat.packages = packages;
            }
            cat
        }
        None => build_catalog_snapshot_from_probe(
            inp.cfg,
            CatalogProbeInput {
                detector_channel: inp.outcome.detector_channel.as_deref(),
                probed: inp.do_probe,
                candidate: inp.outcome.candidate.as_ref(),
                build_info,
                packages,
                checked_at_ms: inp.now_ms,
                read_only: false,
            },
        ),
    };
    if let Some(ref err) = inp.outcome.probe_error {
        snapshot.server.status = VersionUpdateState::Error;
        snapshot.server.summary = Some(err.clone());
    }
    if inp.oss_default && is_oss_release_apply_channel(inp.cfg, inp.env_base) {
        snapshot.mode = UpdateSourceMode::ReleaseArtifact;
        if let Some(layout) = inp.layout {
            let readiness = evaluate_server_apply_readiness(
                inp.cfg,
                layout,
                inp.cfg_path,
                inp.current_version,
                inp.exe_path,
                true,
            );
            snapshot.server.can_apply = readiness.can_apply;
            snapshot.server.disabled_reason = readiness.disabled_reason;
        }
    }
    snapshot.normalize();
    snapshot
}

/// Spawns the periodic background OSS update-check loop for the primary `imp agent`.
///
/// Returns `None` for downstream binaries that did not call
/// [`crate::enable_oss_default_update_checker`], and for debug builds (`cfg!(debug_assertions)`)
/// or unstamped local dev builds (`0.0.0` / `0.0.1` / non-canonical) unless
/// `IMP_RELEASE_BASE_URL` is explicitly set (keeping tests and dev runs offline, including on
/// version-stamped OSS checkouts).
#[cfg(feature = "pkg-agents")]
pub(crate) fn spawn_oss_update_check_loop(
    store: Store,
    agent_principal: String,
    config_path: Option<PathBuf>,
    shutdown: tokio_util::sync::CancellationToken,
) -> Option<tokio::task::JoinHandle<()>> {
    if !crate::oss_default_update_checker_enabled() {
        return None;
    }
    let current_version = build_version();
    if (cfg!(debug_assertions) || is_unstamped_dev_version(current_version))
        && env_release_base_url().is_none()
    {
        return None;
    }
    Some(tokio::spawn(async move {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(OSS_UPDATE_POLL_INITIAL_DELAY) => {}
        }
        let mut cached_detector: Option<(UpgradeConfig, Box<dyn UpdateDetector>)> = None;
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            let cfg_p = config_path.clone();
            let loaded = tokio::task::spawn_blocking(move || {
                load_host_upgrade_config(cfg_p.as_deref(), true)
            })
            .await
            .ok()
            .and_then(Result::ok);
            let Some((cfg, Some(layout))) = loaded else {
                cached_detector = None;
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(OSS_UPDATE_POLL_DISABLED_RECHECK) => continue,
                }
            };
            if !cfg.enabled || cfg.poll_secs == 0 {
                cached_detector = None;
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(OSS_UPDATE_POLL_DISABLED_RECHECK) => continue,
                }
            }
            let interval =
                std::time::Duration::from_secs(cfg.poll_secs.max(OSS_UPDATE_POLL_MIN_INTERVAL_SECS));
            let now_ms = i64::try_from(now_epoch_ms()).unwrap_or(i64::MAX);
            let prior_layout = layout.clone();
            let prior = tokio::task::spawn_blocking(move || {
                read_cached_update_catalog(&prior_layout, current_version)
            })
            .await
            .ok()
            .flatten();
            if let Some(ref prev) = prior {
                let age_ms = now_ms.saturating_sub(prev.checked_at_ms);
                let interval_ms = i64::try_from(interval.as_millis()).unwrap_or(i64::MAX);
                if prev.server.status != VersionUpdateState::Error
                    && age_ms >= 0
                    && age_ms < interval_ms
                {
                    let wait_ms = u64::try_from(interval_ms.saturating_sub(age_ms)).unwrap_or(0);
                    tokio::select! {
                        biased;
                        () = shutdown.cancelled() => break,
                        () = tokio::time::sleep(std::time::Duration::from_millis(wait_ms.max(1_000))) => continue,
                    }
                }
            }
            let env_base = env_release_base_url();
            if env_base.is_none() {
                if cached_detector.as_ref().is_none_or(|(prev_cfg, _)| prev_cfg != &cfg) {
                    cached_detector = build_detector(&cfg).map(|d| (cfg.clone(), d));
                }
            } else {
                cached_detector = None;
            }
            let det_ref = cached_detector.as_ref().map(|(_, d)| d.as_ref());
            let outcome = tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                out = probe_upgrade_source(
                    &cfg,
                    det_ref,
                    env_base.as_deref(),
                    current_version,
                    now_ms,
                    true,
                ) => out,
            };
            let keep_prior_available = outcome.probe_error.is_some()
                && prior
                    .as_ref()
                    .is_some_and(|p| p.server.status == VersionUpdateState::UpdateAvailable);
            if !keep_prior_available && outcome.detector_channel.is_some() {
                let s = store.clone();
                let principal = agent_principal.clone();
                let cfg_p = config_path.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let schema_version = s.sync_meta().map(|m| m.schema_version).unwrap_or(1).max(1);
                    let exe_path = std::env::current_exe().ok();
                    let snapshot = assemble_upgrade_snapshot(AssembleSnapshotInput {
                        cfg: &cfg,
                        layout: Some(&layout),
                        cfg_path: cfg_p.as_deref(),
                        current_version,
                        exe_path: exe_path.as_deref(),
                        env_base: env_base.as_deref(),
                        oss_default: true,
                        do_probe: true,
                        schema_version,
                        now_ms,
                        outcome: &outcome,
                    });
                    let _ = write_cached_update_catalog(&layout, &snapshot);
                    let _ = sync_update_catalog_to_store(&s, &Caller::new(&principal), &snapshot);
                })
                .await;
            }
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(interval) => {}
            }
        }
    }))
}

async fn run_upgrade_status(
    ctx: &HostCommandCtx,
    params: Value,
    force_probe: bool,
) -> Result<Value, HostCommandError> {
    let p: UpgradeStatusParams = parse_params(params)?;
    let do_probe = force_probe || p.probe;
    let oss_default = crate::oss_default_update_checker_enabled();
    let cfg_path = ctx.config_path.clone();
    let (cfg, layout) =
        load_host_upgrade_config(cfg_path.as_deref(), oss_default).map_err(handler_err)?;
    let env_base = if oss_default { env_release_base_url() } else { None };
    let detector = if cfg.enabled && env_base.is_none() {
        build_detector(&cfg)
    } else {
        None
    };
    let current_version = build_version();
    let outcome = probe_upgrade_source(
        &cfg,
        detector.as_deref(),
        env_base.as_deref(),
        current_version,
        ctx.now_ms,
        do_probe,
    )
    .await;
    let detector_kind = outcome.detector_kind.clone();
    let candidate = outcome.candidate.clone();
    let probe_error = outcome.probe_error.clone();

    let store = ctx.store.clone();
    let agent_principal = ctx.agent_principal.clone();
    let now_ms = ctx.now_ms;
    let cfg_clone = cfg.clone();
    let (snapshot, synced, log_tail) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let schema_version = store
            .sync_meta()
            .map(|m| m.schema_version)
            .unwrap_or(1)
            .max(1);
        let exe_path = std::env::current_exe().ok();
        let snapshot = assemble_upgrade_snapshot(AssembleSnapshotInput {
            cfg: &cfg_clone,
            layout: layout.as_ref(),
            cfg_path: cfg_path.as_deref(),
            current_version,
            exe_path: exe_path.as_deref(),
            env_base: env_base.as_deref(),
            oss_default,
            do_probe,
            schema_version,
            now_ms,
            outcome: &outcome,
        });
        let synced = if do_probe {
            if let Some(ref lay) = layout {
                if cfg_clone.enabled && snapshot.server.configured {
                    let _ = write_cached_update_catalog(lay, &snapshot);
                }
            }
            sync_update_catalog_to_store(&store, &Caller::new(&agent_principal), &snapshot)?
        } else {
            false
        };
        let log_tail = layout.as_ref().map_or_else(Vec::new, |lay| {
            read_upgrade_log_tail(lay, MAX_UPGRADE_LOG_TAIL_LINES)
        });
        Ok((snapshot, synced, log_tail))
    })
    .await
    .map_err(|e| handler_err(format!("upgrade status sync task failed: {e}")))?
    .map_err(handler_err)?;

    let mut out = json!({
        "ok": true,
        "current_version": current_version,
        "enabled": cfg.enabled,
        "auto_apply": cfg.auto_apply,
        "allow_remote": cfg.allow_remote,
        "detector": detector_kind,
        "available": candidate.is_some() || snapshot.has_updates(),
        "candidate": candidate,
        "synced": synced,
        "catalog": snapshot,
    });
    if let Some(err) = probe_error {
        out["probe_error"] = Value::String(err);
    }
    if !log_tail.is_empty() {
        out["logs"] = json!(log_tail);
    }
    Ok(out)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UpgradePlanParams {
    force: bool,
}

async fn run_upgrade_plan(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
    let p: UpgradePlanParams = parse_params(params)?;
    let oss_default = crate::oss_default_update_checker_enabled();
    let cfg_path = ctx.config_path.as_deref();
    let (mut cfg, layout) = load_host_upgrade_config(cfg_path, oss_default).map_err(handler_err)?;
    let was_enabled = cfg.enabled;
    if p.force {
        cfg.enabled = true;
    }
    let env_base = if oss_default { env_release_base_url() } else { None };
    let current_version = build_version();
    if oss_default && was_enabled && is_oss_release_apply_channel(&cfg, env_base.as_deref()) {
        let detector = if env_base.is_none() { build_detector(&cfg) } else { None };
        let outcome = probe_upgrade_source(
            &cfg,
            detector.as_deref(),
            env_base.as_deref(),
            current_version,
            ctx.now_ms,
            true,
        )
        .await;
        if let Some(err) = outcome.probe_error {
            return Err(handler_err(err));
        }
        let exe_path = std::env::current_exe().ok();
        let readiness = layout.as_ref().map(|lay| {
            evaluate_server_apply_readiness(
                &cfg,
                lay,
                cfg_path,
                current_version,
                exe_path.as_deref(),
                true,
            )
        });
        return Ok(json!({
            "ok": true,
            "dry_run": true,
            "current_version": current_version,
            "enabled": cfg.enabled,
            "configured": true,
            "detector": outcome.detector_kind,
            "updater": "github_release",
            "autoreloader": "supervisor",
            "can_apply": readiness.as_ref().is_some_and(|r| r.can_apply),
            "disabled_reason": readiness.and_then(|r| r.disabled_reason),
            "candidate": outcome.candidate,
        }));
    }
    let runner = build_oss_pipeline(&cfg);
    let (configured, detector, updater, autoreloader, candidate) = match runner {
        Some(r) => {
            let det = r.detector.kind().to_string();
            let upd = r.updater.kind().to_string();
            let rel = r.autoreloader.kind().to_string();
            let cand = r.detector.probe().await.map_err(handler_err)?;
            (true, Some(det), Some(upd), Some(rel), cand)
        }
        None => (false, None, None, None, None),
    };
    Ok(json!({
        "ok": true,
        "dry_run": true,
        "current_version": current_version,
        "enabled": cfg.enabled,
        "configured": configured,
        "detector": detector,
        "updater": updater,
        "autoreloader": autoreloader,
        "candidate": candidate,
    }))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UpgradeApplyParams {
    target_rev: Option<String>,
    force: bool,
}

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn query_all_target_events(
    store: &Store,
    target_id: &str,
) -> Result<Vec<StoreEvent>, HostCommandError> {
    const PAGE_LIMIT: usize = 500;
    const MAX_PAGES: usize = 20;
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..MAX_PAGES {
        let q = EventQuery {
            since_seq,
            any_of: vec![EventFilter {
                targets: vec![target_id.to_string()],
                ..Default::default()
            }],
            limit: Some(PAGE_LIMIT),
            ..Default::default()
        };
        let batch = store
            .events_query(q)
            .map_err(|e| approval_err(format!("approval event lookup failed: {e}")))?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(approval_err(format!(
        "approval event history for '{target_id}' exceeded maximum bounded pages"
    )))
}

fn claim_tx_start_seq(events: &[StoreEvent], executor_principal: &str) -> Option<u64> {
    let claim_add_seq = events
        .iter()
        .filter(|ev| {
            ev.actor == executor_principal
                && ev.kind == StoreEventKind::NodeTagsAdded.as_str()
                && ev
                    .payload
                    .get("delta")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| arr.iter().any(|t| t.as_str() == Some("status:claimed")))
        })
        .map(|ev| ev.seq)
        .min()?;
    let has_paired_remove = events.iter().any(|ev| {
        ev.seq + 1 == claim_add_seq
            && ev.actor == executor_principal
            && ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
            && ev
                .payload
                .get("delta")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.as_slice() == [Value::String("status:queued".to_string())])
    });
    Some(if has_paired_remove {
        claim_add_seq - 1
    } else {
        claim_add_seq
    })
}

fn immutable_command_core_digest(body: &Value) -> String {
    sha256_hex_json(&json!({
        "op": body.get("op").cloned().unwrap_or(Value::Null),
        "door": body.get("door").cloned().unwrap_or(Value::Null),
        "params": body.get("params").cloned().unwrap_or(Value::Null),
        "approval": body.get("approval").cloned().unwrap_or(Value::Null),
    }))
}

fn verify_command_provenance(
    store: &Store,
    cmd_node: &Node,
    expected_human_owner: Option<&str>,
    executor_principal: &str,
) -> Result<(), HostCommandError> {
    let events = query_all_target_events(store, &cmd_node.id)?;
    let mutating: Vec<&StoreEvent> = events.iter().filter(|ev| is_mutating_node_event(ev)).collect();
    if mutating.is_empty() {
        return Err(approval_err(format!(
            "one_way command '{}' lacks server-stamped commit provenance",
            cmd_node.id
        )));
    }
    let claim_seq = claim_tx_start_seq(&events, executor_principal);
    let pre_claim: Vec<&StoreEvent> = mutating
        .iter()
        .copied()
        .filter(|ev| claim_seq.is_none_or(|c| ev.seq < c))
        .collect();
    if pre_claim.is_empty() {
        return Err(approval_err(format!(
            "one_way command '{}' lacks pre-claim provenance",
            cmd_node.id
        )));
    }

    let initial_put = pre_claim.iter().find(|ev| {
        ev.kind == StoreEventKind::NodePut.as_str()
            && ev.payload.get("version").and_then(Value::as_u64) == Some(1)
    });
    let initial_body = initial_put
        .and_then(|ev| ev.payload.get("body"))
        .ok_or_else(|| {
            approval_err(format!(
                "one_way command '{}' lacks version-1 NodePut provenance",
                cmd_node.id
            ))
        })?;
    let expected_core_digest = immutable_command_core_digest(initial_body);
    if immutable_command_core_digest(&cmd_node.body) != expected_core_digest {
        return Err(approval_err(format!(
            "one_way command '{}' immutable fields (op/door/params/approval) changed after creation",
            cmd_node.id
        )));
    }

    if let Some(human) = expected_human_owner {
        if initial_put.is_none_or(|ev| ev.actor != human) {
            return Err(approval_err(format!(
                "inline human one_way command '{}' was not authored by '{human}'",
                cmd_node.id
            )));
        }
        if pre_claim.iter().any(|ev| ev.actor != human) {
            return Err(approval_err(format!(
                "inline human one_way command '{}' has non-human/unexpected mutation before claim",
                cmd_node.id
            )));
        }
    } else if is_human_principal(&cmd_node.owner) {
        if pre_claim.iter().any(|ev| ev.actor != cmd_node.owner) {
            return Err(approval_err(format!(
                "human-owned one_way command '{}' has non-owner mutation before claim",
                cmd_node.id
            )));
        }
    } else if pre_claim
        .iter()
        .any(|ev| ev.actor != cmd_node.owner && !is_human_principal(&ev.actor))
    {
        return Err(approval_err(format!(
            "one_way command '{}' was mutated by third-party agent before claim",
            cmd_node.id
        )));
    }

    if let Some(cseq) = claim_seq {
        for ev in mutating.into_iter().filter(|ev| ev.seq >= cseq) {
            if ev.kind == StoreEventKind::NodeDeleted.as_str() {
                return Err(approval_err(format!(
                    "one_way command '{}' had unexpected post-claim delete event",
                    cmd_node.id
                )));
            }
            if ev.kind == StoreEventKind::NodePut.as_str() {
                let put_body = ev.payload.get("body").unwrap_or(&Value::Null);
                if immutable_command_core_digest(put_body) != expected_core_digest {
                    return Err(approval_err(format!(
                        "one_way command '{}' immutable fields were tampered post-claim",
                        cmd_node.id
                    )));
                }
            }
            if ev.actor != executor_principal && !is_human_principal(&ev.actor) {
                return Err(approval_err(format!(
                    "one_way command '{}' was mutated post-claim by unexpected actor '{}'",
                    cmd_node.id, ev.actor
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn verify_one_way_post_claim(
    store: &Store,
    ctx: &HostCommandCtx,
    expected_op: &str,
    runtime_params: &Value,
) -> Result<(), HostCommandError> {
    if ctx.door != DoorClass::OneWay {
        return Err(approval_err(format!("{expected_op} strictly requires door == one_way")));
    }
    let node = store
        .node_get(&ctx.command_id)
        .map_err(|e| approval_err(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            approval_err(format!(
                "command '{}' missing or deleted during one_way approval check",
                ctx.command_id
            ))
        })?;
    let op = node.body.get("op").and_then(Value::as_str).unwrap_or("").trim();
    if op != expected_op {
        return Err(approval_err(format!(
            "command '{}' op '{op}' != '{expected_op}'",
            ctx.command_id
        )));
    }
    let stored_params = node.body.get("params").cloned().unwrap_or(Value::Null);
    let actual_params_hash = sha256_hex_json(runtime_params);
    let stored_params_hash = sha256_hex_json(&stored_params);
    if actual_params_hash != stored_params_hash {
        return Err(approval_err(format!(
            "{expected_op} runtime params do not match stored command params"
        )));
    }

    let approval = node
        .body
        .get("approval")
        .and_then(Value::as_object)
        .ok_or_else(|| approval_err(format!("{expected_op} requires verified human approval")))?;
    let ref_id = approval
        .get("approval_ref")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(|| approval_err(format!("{expected_op} has invalid approval_ref")))?;
    let approved_by = approval
        .get("approved_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_human_principal(s))
        .ok_or_else(|| {
            approval_err(format!(
                "{expected_op} approved_by must be canonical human:* principal"
            ))
        })?;

    let owner_is_human = is_human_principal(&node.owner);
    let ref_is_store_node = ref_id.starts_with("inbox:")
        || ref_id.starts_with("approval:")
        || ref_id.starts_with("node:");
    let lookup_id = ref_id.strip_prefix("node:").unwrap_or(ref_id);
    let ref_node = store
        .node_get(lookup_id)
        .map_err(|e| approval_err(format!("approval lookup failed: {e}")))?;

    let Some(anode) = ref_node else {
        if ref_is_store_node {
            return Err(approval_err(format!(
                "{expected_op} missing referenced approval node '{lookup_id}'"
            )));
        }
        if !owner_is_human {
            return Err(approval_err(format!(
                "{expected_op} owned by '{}' requires live human approval node '{lookup_id}'",
                node.owner
            )));
        }
        if node.owner != approved_by {
            return Err(approval_err(format!(
                "inline human {expected_op} owner '{}' != approved_by '{approved_by}'",
                node.owner
            )));
        }
        return verify_command_provenance(store, &node, Some(approved_by), &ctx.agent_principal);
    };

    if anode.deleted {
        return Err(approval_err(format!("approval node '{lookup_id}' is deleted")));
    }
    for bad_tag in [
        "status:rejected",
        "status:denied",
        "status:cancelled",
        "status:expired",
        "status:pending",
    ] {
        if anode.has_tag(bad_tag) {
            return Err(approval_err(format!(
                "approval node '{lookup_id}' is '{bad_tag}'"
            )));
        }
    }
    let verdict = anode
        .body
        .get("verdict")
        .or_else(|| anode.body.get("decision"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(ref v) = verdict {
        if matches!(v.as_str(), "deny" | "denied" | "reject" | "rejected" | "cancel") {
            return Err(approval_err(format!(
                "approval node '{lookup_id}' has negative verdict '{v}'"
            )));
        }
    }

    let is_approval_node = anode.has_tag("approval") && anode.has_tag("status:approved");
    let has_positive_verdict = verdict
        .as_deref()
        .is_some_and(|v| matches!(v, "approve" | "approved" | "allow" | "allowed"));
    let is_resolved_inbox =
        anode.has_tag("inbox") && anode.has_tag("status:resolved") && has_positive_verdict;
    if !is_approval_node && !is_resolved_inbox {
        return Err(approval_err(format!(
            "approval node '{lookup_id}' lacks positive approval tags/verdict"
        )));
    }
    if is_approval_node && anode.owner != approved_by {
        return Err(approval_err(format!(
            "approval node '{lookup_id}' owner '{}' != approved_by '{approved_by}'",
            anode.owner
        )));
    }

    let target_cmd = anode
        .body
        .get("command_id")
        .or_else(|| anode.body.get("cmd_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            approval_err(format!("approval node '{lookup_id}' is missing mandatory command_id"))
        })?;
    if target_cmd != ctx.command_id {
        return Err(approval_err(format!(
            "approval node '{lookup_id}' targets '{target_cmd}', not '{}'",
            ctx.command_id
        )));
    }

    let approval_op = anode
        .body
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            approval_err(format!("approval node '{lookup_id}' is missing mandatory op"))
        })?;
    if approval_op != expected_op {
        return Err(approval_err(format!(
            "approval node '{lookup_id}' op '{approval_op}' != '{expected_op}'"
        )));
    }

    let expected_hash = anode
        .body
        .get("params_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            approval_err(format!(
                "approval node '{lookup_id}' is missing mandatory params_sha256"
            ))
        })?;
    if !expected_hash.eq_ignore_ascii_case(&actual_params_hash) {
        return Err(approval_err(format!(
            "{expected_op} params_sha256 does not match approval record"
        )));
    }

    if let Some(exp_val) = anode.body.get("expires_at_ms") {
        let Some(exp_ms) = exp_val.as_i64() else {
            return Err(approval_err(format!(
                "approval node '{lookup_id}' has non-integer expires_at_ms"
            )));
        };
        if exp_ms <= ctx.now_ms {
            return Err(approval_err(format!(
                "approval node '{lookup_id}' expired ({exp_ms} <= {})",
                ctx.now_ms
            )));
        }
    }

    let events = query_all_target_events(store, lookup_id)?;
    let mutating: Vec<&StoreEvent> = events.iter().filter(|ev| is_mutating_node_event(ev)).collect();
    if mutating.is_empty() {
        return Err(approval_err(format!(
            "approval node '{lookup_id}' lacks server-stamped commit events"
        )));
    }
    let last_human_seq = mutating
        .iter()
        .filter(|ev| ev.actor == approved_by)
        .map(|ev| ev.seq)
        .max()
        .ok_or_else(|| {
            approval_err(format!(
                "approval node '{lookup_id}' has no server-stamped event authored by '{approved_by}'"
            ))
        })?;
    if is_approval_node && mutating.iter().any(|ev| !is_human_principal(&ev.actor)) {
        return Err(approval_err(format!(
            "approval node '{lookup_id}' has non-human mutation event"
        )));
    }
    if mutating
        .iter()
        .any(|ev| ev.seq > last_human_seq && !is_human_principal(&ev.actor))
    {
        return Err(approval_err(format!(
            "approval node '{lookup_id}' was mutated by non-human actor after human approval"
        )));
    }

    verify_command_provenance(store, &node, None, &ctx.agent_principal)
}

async fn run_upgrade_apply(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
        let p: UpgradeApplyParams = parse_params(params.clone())?;
        let store = ctx.store.clone();
        let ctx_clone = ctx.clone();
        tokio::task::spawn_blocking(move || {
            verify_one_way_post_claim(&store, &ctx_clone, "upgrade.apply", &params)
        })
            .await
            .map_err(|e| handler_err(format!("approval check task failed: {e}")))??;

        let oss_default = crate::oss_default_update_checker_enabled();
        let cfg_path = ctx.config_path.as_deref();
        let (mut cfg, layout) =
            load_host_upgrade_config(cfg_path, oss_default).map_err(handler_err)?;
        let was_enabled = cfg.enabled;
        if p.force {
            cfg.enabled = true;
        }
        let env_base = if oss_default { env_release_base_url() } else { None };
        if oss_default && was_enabled && is_oss_release_apply_channel(&cfg, env_base.as_deref()) {
            let layout = match layout {
                Some(l) => l,
                None => resolve_runtime_supervise_layout(cfg_path).map_err(handler_err)?,
            };
            let exe_path = std::env::current_exe().ok();
            let cli_target =
                resolve_runtime_cli_sync_target(&layout, cfg_path, exe_path.as_deref());
            let res = apply_oss_release_update(OssReleaseApplyRequest {
                cfg: &cfg,
                layout: &layout,
                cfg_path,
                current_version: build_version(),
                exe_path: exe_path.as_deref(),
                cli_target: cli_target.as_deref(),
                release_base_url_override: env_base.as_deref(),
                target_rev: p.target_rev.as_deref(),
                soak_secs: None,
                force: p.force,
            })
            .await
            .map_err(|err| {
                let (is_invalid, raw_msg) = match err {
                    OssReleaseApplyError::InvalidTarget(msg) => (true, msg),
                    OssReleaseApplyError::Failed(msg) => (false, msg),
                };
                let clean_msg = scrub_upgrade_log_entry(&raw_msg);
                let mut logs = read_upgrade_log_tail(&layout, MAX_UPGRADE_LOG_TAIL_LINES);
                if logs.is_empty() && !clean_msg.is_empty() {
                    logs.push(format!("[failed] {clean_msg}"));
                }
                let base = if is_invalid {
                    invalid_params(clean_msg)
                } else {
                    handler_err(clean_msg)
                };
                if logs.is_empty() {
                    base
                } else {
                    base.with_details(json!({ "logs": logs }))
                }
            })?;
            return Ok(json!({
                "ok": true,
                "restarting": res.restarting,
                "restart_required": res.restart_required,
                "target_rev": res.target_rev,
                "slot_id": res.slot_id,
                "report": {
                    "changed": res.changed,
                    "new_rev": res.target_rev,
                    "reloaded": res.restarting,
                },
                "logs": res.logs,
            }));
        }
        let exe_path = std::env::current_exe().ok();
        run_pipeline_upgrade_apply(PipelineUpgradeApplySpec {
            cfg: &cfg,
            layout: layout.as_ref(),
            cfg_path,
            exe_path: exe_path.as_deref(),
            target_rev: p.target_rev.as_deref(),
            force: p.force,
        })
        .await
}

struct PipelineUpgradeApplySpec<'a> {
    cfg: &'a UpgradeConfig,
    layout: Option<&'a SuperviseLayout>,
    cfg_path: Option<&'a Path>,
    exe_path: Option<&'a Path>,
    target_rev: Option<&'a str>,
    force: bool,
}

fn updater_lock_file(cfg: &UpgradeConfig) -> Option<&Path> {
    match cfg.updater.as_ref() {
        Some(
            UpdaterConfig::SourceBuild { lock_file, .. }
            | UpdaterConfig::PrecompiledBinary { lock_file, .. },
        ) => lock_file.as_deref(),
        _ => None,
    }
}

fn pipeline_err_with_logs(
    layout: Option<&SuperviseLayout>,
    raw_err: &str,
    logs: Vec<String>,
) -> HostCommandError {
    let clean_err = scrub_upgrade_log_entry(raw_err);
    if let Some(lay) = layout {
        append_upgrade_log_line(lay, &format!("[failed] {clean_err}"));
    }
    let mut clean_logs = bound_upgrade_log_tail(logs, MAX_UPGRADE_LOG_TAIL_LINES);
    if clean_logs.is_empty() && !clean_err.is_empty() {
        clean_logs.push(format!("[failed] {clean_err}"));
    }
    let base = handler_err(clean_err);
    if clean_logs.is_empty() {
        base
    } else {
        base.with_details(json!({ "logs": clean_logs }))
    }
}

struct SyncedBinaryHandoff {
    restarting: bool,
    restart_required: bool,
    slot_id: Option<String>,
    note: Option<String>,
}

async fn handoff_synced_binary(
    spec: &PipelineUpgradeApplySpec<'_>,
    layout: &SuperviseLayout,
    updated_bin: &Path,
    target_rev: Option<&str>,
) -> Result<SyncedBinaryHandoff, String> {
    let supervisor_live = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        send_supervise_request(&layout.supervise_sock, &SuperviseRequest::Status),
    )
    .await
    .is_ok_and(|res| res.is_ok_and(|r| r.ok));
    if supervisor_live {
        if let Some(exe) = spec.exe_path {
            let slot_id = sync_slot_id_for_rev(layout, target_rev, now_epoch_ms());
            let rev_label = target_rev.unwrap_or("latest");
            let note = format!(
                "[restarting] built {rev_label}; launching detached `imp upgrade apply` for {slot_id}"
            );
            append_upgrade_log_line(layout, &note);
            spawn_detached_supervisor_apply(DetachedSupervisorApplySpec {
                exe,
                layout,
                cfg_path: spec.cfg_path,
                slot_id: &slot_id,
                source: DetachedApplySource::Binary(updated_bin),
                target_rev,
                soak_secs: None,
                force: spec.force,
            })?;
            return Ok(SyncedBinaryHandoff {
                restarting: true,
                restart_required: false,
                slot_id: Some(slot_id),
                note: Some(note),
            });
        }
    }
    let lay = layout.clone();
    let bin = updated_bin.to_path_buf();
    let rev = target_rev.map(str::to_string);
    let retain = spec.cfg.retain_slots;
    let slot_id = tokio::task::spawn_blocking(move || {
        sync_active_slot_from_binary(&lay, &bin, rev.as_deref(), retain)
    })
    .await
    .map_err(|e| format!("slot sync task failed: {e}"))??;
    let note = match slot_id.as_deref() {
        Some(slot) => format!("[complete] synced active slot {slot}; restart server to load it"),
        None => "[complete] update installed; restart server to load it".to_string(),
    };
    append_upgrade_log_line(layout, &note);
    Ok(SyncedBinaryHandoff {
        restarting: false,
        restart_required: true,
        slot_id,
        note: Some(note),
    })
}

async fn run_pipeline_upgrade_apply(
    spec: PipelineUpgradeApplySpec<'_>,
) -> Result<Value, HostCommandError> {
    let cfg = spec.cfg;
    let runner = build_oss_pipeline(cfg).ok_or_else(|| {
        handler_err("upgrade.apply unavailable: no [upgrade] pipeline configured or enabled")
    })?;
    let sync_lock = if let Some(lay) = spec.layout {
        if read_active_head_sync_lock(&lay.head_sync_lock_path).is_some() {
            return Err(handler_err(
                "upgrade.apply unavailable: another update is already in progress",
            ));
        }
        if updater_lock_file(cfg) == Some(lay.head_sync_lock_path.as_path()) {
            None
        } else {
            if let Some(parent) = lay.head_sync_lock_path.parent() {
                ensure_private_dir_strict(parent).map_err(handler_err)?;
            }
            let guard = acquire_head_sync_lock_async(
                &lay.head_sync_lock_path,
                "imp-host-upgrade-apply",
                std::time::Duration::ZERO,
            )
            .await
            .map_err(|_| {
                handler_err("upgrade.apply unavailable: another update is already in progress")
            })?;
            Some(guard)
        }
    } else {
        None
    };

    // Single probe shared between target_rev verification and apply (avoids TOCTOU & double fetch).
    let cand = runner
        .detector
        .probe()
        .await
        .map_err(|e| pipeline_err_with_logs(spec.layout, &e, Vec::new()))?;
    if let Some(expected_rev) = spec.target_rev {
        let matches = cand.as_ref().is_some_and(|c| c.target_rev.trim() == expected_rev.trim());
        if !matches {
            return Err(invalid_params(format!(
                "upgrade.apply target_rev '{expected_rev}' does not match probed candidate"
            )));
        }
    }
    let Some(candidate) = cand else {
        drop(sync_lock);
        if cfg.autoreload.is_none() {
            if let (Some(lay), Some(target)) = (spec.layout, updater_reload_target(cfg)) {
                let lay_c = lay.clone();
                let target_c = target.to_path_buf();
                let drifted = tokio::task::spawn_blocking(move || {
                    is_external_binary_drifted_from_current_slot(&lay_c, &target_c)
                })
                .await
                .map_err(|e| handler_err(format!("slot drift check failed: {e}")))?
                .map_err(handler_err)?;
                if drifted {
                    let handoff = handoff_synced_binary(&spec, lay, target, None)
                        .await
                        .map_err(|e| pipeline_err_with_logs(Some(lay), &e, Vec::new()))?;
                    let logs = bound_upgrade_log_tail(handoff.note, MAX_UPGRADE_LOG_TAIL_LINES);
                    return Ok(json!({
                        "ok": true,
                        "restarting": handoff.restarting,
                        "restart_required": handoff.restart_required,
                        "slot_id": handoff.slot_id,
                        "report": SyncRunReport {
                            changed: false,
                            deferred_busy: false,
                            busy_agents: Vec::new(),
                            candidate: None,
                            new_rev: None,
                            reloaded: handoff.restarting,
                        },
                        "logs": logs,
                    }));
                }
            }
        }
        return Ok(json!({
            "ok": true,
            "restarting": false,
            "restart_required": false,
            "report": SyncRunReport {
                changed: false,
                deferred_busy: false,
                busy_agents: Vec::new(),
                candidate: None,
                new_rev: None,
                reloaded: false,
            },
            "logs": ["Already up to date"],
        }));
    };

    let mut active_runner = if has_command_updater(cfg) {
        let tuning = resolve_fast_cargo_build_async(false).await;
        let mut tuned_cfg = cfg.clone();
        apply_fast_cargo_tuning(&mut tuned_cfg, &tuning);
        let mut tuned = build_oss_pipeline(&tuned_cfg).ok_or_else(|| {
            handler_err("upgrade.apply unavailable: no [upgrade] pipeline configured or enabled")
        })?;
        if let Some(UpdaterConfig::SourceBuild {
            argv,
            workdir,
            lock_file,
            stamp_file,
            reload_target,
        }) = tuned_cfg.updater.as_ref()
        {
            if tuned_cfg.require_source_build_allowed().is_ok() {
                tuned.updater = Box::new(SourceBuildUpdater {
                    argv: argv.clone(),
                    workdir: workdir.clone(),
                    lock_file: lock_file.clone(),
                    stamp_file: stamp_file.clone(),
                    reload_target: reload_target.clone(),
                    timeout: UPGRADE_APPLY_SOURCE_BUILD_TIMEOUT,
                });
            }
        }
        tuned
    } else {
        runner
    };
    let updater_kind = active_runner.updater.kind().to_string();
    let autoreloader_kind = active_runner.autoreloader.kind().to_string();
    if let Some(lay) = spec.layout {
        append_upgrade_log_line(
            lay,
            &format!(
                "[building] starting {updater_kind} update to {}",
                candidate.target_rev
            ),
        );
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let log_layout = spec.layout.cloned();
    let drain = tokio::spawn(async move {
        let mut tail = VecDeque::with_capacity(MAX_UPGRADE_LOG_TAIL_LINES);
        while let Some(line) = rx.recv().await {
            let clean = scrub_upgrade_log_entry(&line);
            if clean.is_empty() {
                continue;
            }
            if let Some(ref lay) = log_layout {
                append_upgrade_log_line(lay, &clean);
            }
            if tail.len() >= MAX_UPGRADE_LOG_TAIL_LINES {
                tail.pop_front();
            }
            tail.push_back(clean);
        }
        tail.into_iter().collect::<Vec<_>>()
    });

    let defer_self_reload = matches!(autoreloader_kind.as_str(), "exec" | "systemd");
    let mut deferred_reload: Option<(
        Box<dyn impromptu_services::auto_update::Autoreloader>,
        UpdateOutcome,
    )> = None;
    let run_res = if defer_self_reload {
        let pre_busy = if active_runner.defer_when_busy && !spec.force {
            active_runner.autoreloader.is_busy().await
        } else {
            Ok(Vec::new())
        };
        match pre_busy {
            Err(e) => {
                drop(tx);
                Err(e)
            }
            Ok(busy) if !busy.is_empty() => {
                drop(tx);
                Ok(SyncRunReport {
                    changed: true,
                    deferred_busy: true,
                    busy_agents: busy,
                    candidate: Some(candidate),
                    new_rev: None,
                    reloaded: false,
                })
            }
            Ok(_) => match active_runner.updater.apply(&candidate, tx).await {
                Err(e) => Err(e),
                Ok(UpdateOutcome::UpToDate) => Ok(SyncRunReport {
                    changed: false,
                    deferred_busy: false,
                    busy_agents: Vec::new(),
                    candidate: Some(candidate),
                    new_rev: None,
                    reloaded: false,
                }),
                Ok(outcome) => {
                    let (new_rev, restart_needed) = match &outcome {
                        UpdateOutcome::Applied { new_rev, restart_needed, .. } => {
                            (Some(new_rev.clone()), *restart_needed)
                        }
                        UpdateOutcome::UpToDate => (None, false),
                    };
                    let post_busy = if restart_needed && active_runner.defer_when_busy && !spec.force {
                        active_runner.autoreloader.is_busy().await
                    } else {
                        Ok(Vec::new())
                    };
                    match post_busy {
                        Err(e) => Err(e),
                        Ok(busy) if !busy.is_empty() => Ok(SyncRunReport {
                            changed: true,
                            deferred_busy: true,
                            busy_agents: busy,
                            candidate: Some(candidate),
                            new_rev,
                            reloaded: false,
                        }),
                        Ok(_) => {
                            if restart_needed {
                                let reloader = std::mem::replace(
                                    &mut active_runner.autoreloader,
                                    Box::new(impromptu_services::auto_update::NoopAutoreloader),
                                );
                                deferred_reload = Some((reloader, outcome));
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
                    }
                }
            },
        }
    } else {
        active_runner.apply_candidate(candidate, spec.force, tx).await
    };
    let mut logs = drain.await.unwrap_or_else(|_| Vec::new());
    let report = match run_res {
        Ok(r) => r,
        Err(err) => return Err(pipeline_err_with_logs(spec.layout, &err, logs)),
    };

    // Release the head-sync lock before launching a detached `imp upgrade apply` child, which
    // acquires the same lock through the supervisor.
    drop(sync_lock);

    let mut restarting = false;
    let mut restart_required = false;
    let mut slot_id: Option<String> = None;
    if report.changed && !report.deferred_busy {
        if let Some((reloader, outcome)) = deferred_reload {
            let err_layout = spec.layout.cloned();
            tokio::spawn(async move {
                tokio::time::sleep(DEFERRED_AUTORELOAD_DELAY).await;
                if let Err(err) = reloader.reload(&outcome).await {
                    let clean = scrub_upgrade_log_entry(&err);
                    if let Some(ref lay) = err_layout {
                        append_upgrade_log_line(lay, &format!("[failed] deferred reload: {clean}"));
                    }
                    eprintln!("[upgrade.apply] deferred reload failed: {clean}");
                }
            });
            restarting = true;
        } else if cfg.autoreload.is_none() {
            if let Some(lay) = spec.layout {
                let updated_bin = updater_reload_target(cfg)
                    .filter(|p| p.is_file())
                    .map(Path::to_path_buf)
                    .or_else(|| {
                        resolve_runtime_cli_sync_target(lay, spec.cfg_path, spec.exe_path)
                            .filter(|p| p.is_file())
                    });
                if let Some(ref bin) = updated_bin {
                    let handoff = handoff_synced_binary(
                        &spec,
                        lay,
                        bin,
                        report.new_rev.as_deref(),
                    )
                    .await
                    .map_err(|e| pipeline_err_with_logs(Some(lay), &e, logs.clone()))?;
                    restarting = handoff.restarting;
                    restart_required = handoff.restart_required;
                    slot_id = handoff.slot_id;
                    if let Some(note) = handoff.note {
                        logs.push(note);
                    }
                } else {
                    restart_required = true;
                }
            } else {
                restart_required = true;
            }
        } else if autoreloader_kind == "noop" {
            restart_required = true;
        }
    }

    let clean_logs = bound_upgrade_log_tail(logs, MAX_UPGRADE_LOG_TAIL_LINES);
    let mut out = json!({
        "ok": true,
        "restarting": restarting,
        "restart_required": restart_required,
        "target_rev": report.new_rev,
        "report": report,
        "logs": clean_logs,
    });
    if let Some(slot) = slot_id {
        out["slot_id"] = Value::String(slot);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Cloud C5: `cloud.*` and `state.*` host commands (`specs/cloud.md`, `INV-CLOUD-03`)
// ---------------------------------------------------------------------------

const CLOUD_CMD_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const STATE_CLI_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
const MAX_STATE_CLI_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
/// Structured error code when plaintext credentials are passed inside a Store `agent_command`.
pub const E_PLAINTEXT_SECRET_FORBIDDEN: &str = "E_PLAINTEXT_SECRET_FORBIDDEN";

/// Structured error returned by [`dispatch_cloud_state_op`] for both `agent_command` and
/// `/api/state/*` HTTP callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudStateOpError {
    pub http_status: u16,
    pub code: String,
    pub message: String,
}

impl CloudStateOpError {
    fn new(http_status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        let raw = message.into();
        let redacted = redact_secrets(&impromptu_store::redact_uri_passwords_in_text(&raw));
        Self {
            http_status,
            code: code.into(),
            message: redacted,
        }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self::new(400, E_USAGE, message)
    }

    fn into_host_err(self) -> HostCommandError {
        let msg = format!("{}: {}", self.code, self.message);
        match self.http_status {
            400 => invalid_params(msg),
            403 => approval_err(msg),
            _ => handler_err(msg),
        }
    }
}

fn parse_state_params<T: serde::de::DeserializeOwned>(
    params: Value,
) -> Result<T, CloudStateOpError> {
    let val = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(val)
        .map_err(|e| CloudStateOpError::usage(format!("invalid state command params: {e}")))
}

fn validate_endpoint_arg(flag: &str, raw: &str, env_hint: &str) -> Result<String, CloudStateOpError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(CloudStateOpError::usage(format!(
            "{flag} must not contain control characters"
        )));
    }
    if let Err(msg) = validate_argv_url_no_password(flag, trimmed, env_hint) {
        let code = if msg.contains(E_SECRET_IN_ARGV) || msg.to_ascii_lowercase().contains("password")
        {
            E_SECRET_IN_ARGV
        } else {
            E_USAGE
        };
        return Err(CloudStateOpError::new(400, code, msg));
    }
    parse_endpoint_uri(flag, trimmed, env_hint)
        .map_err(|e| CloudStateOpError::usage(format!("invalid {flag}: {}", e.message)))?;
    Ok(trimmed.to_string())
}

fn validate_readyz_url_arg(raw: &str) -> Result<String, CloudStateOpError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(CloudStateOpError::usage(
            "readyz_url must not contain control characters",
        ));
    }
    validate_argv_url_no_password("--readyz-url", trimmed, "env file")
        .map_err(|e| CloudStateOpError::new(400, E_SECRET_IN_ARGV, e))?;
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| CloudStateOpError::usage(format!("invalid readyz_url: {e}")))?;
    let is_loopback_http = matches!(parsed.scheme(), "http" | "https")
        && parsed
            .host_str()
            .is_some_and(impromptu_core::pkg::runtime::is_loopback_host);
    if !is_loopback_http {
        validate_cloud_target_url(trimmed)
            .map_err(|e| CloudStateOpError::new(400, E_CLOUD_TARGET_BLOCKED, e))?;
    }
    Ok(trimmed.to_string())
}

fn validate_no_ctrl_path(field: &str, path: &Path) -> Result<String, CloudStateOpError> {
    let s = path
        .to_str()
        .ok_or_else(|| CloudStateOpError::usage(format!("{field} must be valid UTF-8")))?;
    if s.trim().is_empty() || s.chars().any(char::is_control) {
        return Err(CloudStateOpError::usage(format!(
            "{field} must be non-empty without control characters"
        )));
    }
    Ok(s.to_string())
}

fn validate_no_ctrl_str(field: &str, raw: &str) -> Result<String, CloudStateOpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(CloudStateOpError::usage(format!(
            "{field} must be non-empty without control characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_confined_path(
    field: &str,
    path: &Path,
    layout: &SuperviseLayout,
) -> Result<PathBuf, CloudStateOpError> {
    let _ = validate_no_ctrl_path(field, path)?;
    if !path.is_absolute() {
        return Err(CloudStateOpError::usage(format!(
            "{field} must be an absolute path inside state_dir or config_dir"
        )));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CloudStateOpError::usage(format!(
            "{field} must not contain '..' path segments"
        )));
    }
    let mut probe = path;
    let mut tail = Vec::new();
    let canon_base = loop {
        match fs::symlink_metadata(probe) {
            Ok(_) => {
                break fs::canonicalize(probe).map_err(|e| {
                    CloudStateOpError::usage(format!("{field} cannot be resolved: {e}"))
                })?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (probe.file_name(), probe.parent()) else {
                    return Err(CloudStateOpError::usage(format!(
                        "{field} has no existing parent directory"
                    )));
                };
                tail.push(name.to_os_string());
                probe = parent;
            }
            Err(e) => {
                return Err(CloudStateOpError::usage(format!(
                    "{field} cannot be inspected: {e}"
                )));
            }
        }
    };
    let mut resolved = canon_base;
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }
    let allowed = [&layout.state_dir, &layout.config_dir]
        .into_iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .any(|root| resolved.starts_with(&root));
    if !allowed {
        return Err(CloudStateOpError::usage(format!(
            "{field} must stay within state_dir or config_dir"
        )));
    }
    Ok(resolved)
}

fn push_opt_confined_path(
    args: &mut Vec<String>,
    flag: &str,
    path: Option<&Path>,
    layout: &SuperviseLayout,
) -> Result<(), CloudStateOpError> {
    if let Some(p) = path {
        let confined = validate_confined_path(flag, p, layout)?;
        args.push(flag.to_string());
        args.push(validate_no_ctrl_path(flag, &confined)?);
    }
    Ok(())
}

fn push_opt_str(
    args: &mut Vec<String>,
    flag: &str,
    val: Option<&str>,
) -> Result<(), CloudStateOpError> {
    if let Some(v) = val {
        args.push(flag.to_string());
        args.push(validate_no_ctrl_str(flag, v)?);
    }
    Ok(())
}

fn state_layout(
    state_dir: &Path,
    config_path: Option<&Path>,
    store_path: Option<&Path>,
) -> SuperviseLayout {
    let config_dir = config_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| state_dir.join("config"), Path::to_path_buf);
    let store = store_path.map_or_else(|| state_dir.join("store.db"), Path::to_path_buf);
    SuperviseLayout::from_dirs(
        config_dir,
        config_path.map(Path::to_path_buf),
        state_dir.to_path_buf(),
        store,
        "127.0.0.1".to_string(),
        7700,
    )
}

fn map_state_cli_exit(code: Option<i32>, stderr_text: &str, stdout_text: &str) -> CloudStateOpError {
    let combined = if !stderr_text.trim().is_empty() {
        stderr_text.trim()
    } else if !stdout_text.trim().is_empty() {
        stdout_text.trim()
    } else {
        "imp state subprocess failed"
    };
    let (http_status, err_code) = match code {
        Some(EXIT_USAGE) => (400, E_USAGE),
        Some(EXIT_PREFLIGHT) if combined.contains(E_MIGRATION_IN_PROGRESS) => {
            (409, E_MIGRATION_IN_PROGRESS)
        }
        Some(EXIT_PREFLIGHT) => (400, E_PREFLIGHT_FAILED),
        Some(EXIT_AUTH) => (403, "E_AUTH_FAILED"),
        Some(EXIT_DRAIN_TIMEOUT) => (504, "E_DRAIN_TIMEOUT"),
        Some(EXIT_PARITY_MISMATCH) => (409, E_PARITY_MISMATCH),
        Some(EXIT_READYZ_FAILED) => (502, E_READYZ_FAILED),
        _ => (500, "E_STATE_COMMAND_FAILED"),
    };
    CloudStateOpError::new(http_status, err_code, combined)
}

async fn run_imp_state_cli(
    layout: &SuperviseLayout,
    config_path: Option<&Path>,
    sub_args: Vec<String>,
) -> Result<Value, CloudStateOpError> {
    let bin = resolve_active_imp_binary(layout)
        .map_err(|e| CloudStateOpError::new(500, "E_BINARY_RESOLVE", e))?;
    let mut cmd = tokio::process::Command::new(&bin);
    scrub_child_env(&mut cmd, &[]);
    if let Some(cfg) = config_path {
        cmd.arg("--config")
            .arg(validate_no_ctrl_path("--config", cfg)?);
    }
    cmd.args(&sub_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|e| CloudStateOpError::new(500, "E_SPAWN_FAILED", format!("spawn imp state: {e}")))?;
    let output = tokio::time::timeout(STATE_CLI_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| {
            CloudStateOpError::new(
                504,
                "E_STATE_TIMEOUT",
                format!("imp state timed out after {}s", STATE_CLI_TIMEOUT.as_secs()),
            )
        })?
        .map_err(|e| CloudStateOpError::new(500, "E_SPAWN_FAILED", format!("wait imp state: {e}")))?;
    let stdout_slice = &output.stdout[..output.stdout.len().min(MAX_STATE_CLI_OUTPUT_BYTES)];
    let stderr_slice = &output.stderr[..output.stderr.len().min(MAX_STATE_CLI_OUTPUT_BYTES)];
    let stdout_text = String::from_utf8_lossy(stdout_slice);
    let stderr_text = String::from_utf8_lossy(stderr_slice);
    if !output.status.success() {
        return Err(map_state_cli_exit(
            output.status.code(),
            &stderr_text,
            &stdout_text,
        ));
    }
    let trimmed = stdout_text.trim();
    if trimmed.is_empty() {
        return Ok(json!({ "ok": true }));
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        return Ok(parsed);
    }
    if let Some(last_line) = trimmed.lines().rev().find(|l| !l.trim().is_empty()) {
        if let Ok(parsed) = serde_json::from_str::<Value>(last_line.trim()) {
            return Ok(parsed);
        }
    }
    Err(CloudStateOpError::new(
        500,
        "E_STATE_OUTPUT_INVALID",
        "imp state --json returned non-JSON output",
    ))
}

fn spawn_detached_imp_state_cli(
    layout: &SuperviseLayout,
    config_path: Option<&Path>,
    sub_args: &[String],
) -> Result<u32, CloudStateOpError> {
    let bin = resolve_active_imp_binary(layout)
        .map_err(|e| CloudStateOpError::new(500, "E_BINARY_RESOLVE", e))?;
    let mut cmd = tokio::process::Command::new(&bin);
    scrub_child_env(&mut cmd, &[]);
    if let Some(cfg) = config_path {
        cmd.arg("--config")
            .arg(validate_no_ctrl_path("--config", cfg)?);
    }
    cmd.args(sub_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| CloudStateOpError::new(500, "E_SPAWN_FAILED", format!("spawn imp state: {e}")))?;
    let pid = child.id().unwrap_or(0);
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(pid)
}

fn attach_migration_egress_guard(
    state_dir: &Path,
    config_path: Option<&Path>,
    estimated_bytes: u64,
    out: &mut Value,
) {
    let Ok(snap) = collect_cloud_health(&CloudHealthCollectOpts::for_state_dir(
        state_dir,
        config_path.map(Path::to_path_buf),
    )) else {
        return;
    };
    let decision = snap.check_egress(EgressTrafficClass::UserInitiatedMigration, estimated_bytes);
    if let Some(obj) = out.as_object_mut() {
        if let Some(ref warn) = decision.warning {
            obj.insert("egress_warning".into(), json!(warn));
        }
        obj.insert("egress_guard".into(), json!(decision));
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StateMirrorStartParams {
    from: String,
    to: String,
    from_env_file: Option<PathBuf>,
    to_env_file: Option<PathBuf>,
    scope: Option<String>,
    schema: Option<String>,
    include_blobs: Option<bool>,
    redact_secrets: bool,
    batch_size: Option<usize>,
    follow: bool,
    once: bool,
    poll_ms: Option<u64>,
    mirror_id: Option<String>,
    reset_target: bool,
    dry_run: bool,
    estimated_bytes: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StateMirrorStatusParams {
    mirror_id: Option<String>,
    verify_digest: bool,
    from: Option<String>,
    to: Option<String>,
    from_env_file: Option<PathBuf>,
    to_env_file: Option<PathBuf>,
    scope: Option<String>,
    schema: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StateMirrorStopParams {
    mirror_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StateMigrateCutoverParams {
    mirror_id: Option<String>,
    from: Option<String>,
    to: Option<String>,
    from_env_file: Option<PathBuf>,
    to_env_file: Option<PathBuf>,
    scope: Option<String>,
    schema: Option<String>,
    backup_dir: Option<PathBuf>,
    drain_timeout_secs: Option<u64>,
    max_preflight_lag_events: Option<u64>,
    batch_size: Option<usize>,
    secrets: Option<SecretsMode>,
    secret_keys: Vec<String>,
    include_provider_auth: Vec<String>,
    readyz_url: Option<String>,
    estimated_bytes: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StateMigrateRollbackParams {
    manifest: Option<PathBuf>,
    mode: Option<MigrateRollbackMode>,
    from_env_file: Option<PathBuf>,
    to_env_file: Option<PathBuf>,
    scope: Option<String>,
    schema: Option<String>,
    drain_timeout_secs: Option<u64>,
    batch_size: Option<usize>,
    readyz_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StateBackupParams {
    backend: Option<String>,
    env_file: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    keep: Option<usize>,
    dry_run: bool,
    expected_schema: Option<String>,
}

fn build_cutover_args(
    p: &StateMigrateCutoverParams,
    layout: &SuperviseLayout,
    dry_run: bool,
) -> Result<Vec<String>, CloudStateOpError> {
    let mut args = vec!["state".into(), "migrate".into(), "--cutover".into()];
    if let Some(ref id) = p.mirror_id {
        let valid = validate_mirror_id(id).map_err(|e| CloudStateOpError::usage(e.message))?;
        args.extend(["--mirror-id".into(), valid]);
    }
    if let Some(ref from) = p.from {
        args.extend([
            "--from".into(),
            validate_endpoint_arg("--from", from, "--from-env-file")?,
        ]);
    }
    if let Some(ref to) = p.to {
        args.extend([
            "--to".into(),
            validate_endpoint_arg("--to", to, "--to-env-file")?,
        ]);
    }
    push_opt_confined_path(&mut args, "--from-env-file", p.from_env_file.as_deref(), layout)?;
    push_opt_confined_path(&mut args, "--to-env-file", p.to_env_file.as_deref(), layout)?;
    push_opt_str(&mut args, "--scope", p.scope.as_deref())?;
    push_opt_str(&mut args, "--schema", p.schema.as_deref())?;
    push_opt_confined_path(&mut args, "--backup-dir", p.backup_dir.as_deref(), layout)?;
    args.extend([
        "--drain-timeout-secs".into(),
        p.drain_timeout_secs
            .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS)
            .to_string(),
        "--max-preflight-lag-events".into(),
        p.max_preflight_lag_events
            .unwrap_or(DEFAULT_MAX_PREFLIGHT_LAG_EVENTS)
            .to_string(),
        "--batch-size".into(),
        p.batch_size.unwrap_or(DEFAULT_MIRROR_BATCH_SIZE).to_string(),
        "--secrets".into(),
        match p.secrets.unwrap_or(SecretsMode::Skip) {
            SecretsMode::Skip => "skip",
            SecretsMode::Transfer => "transfer",
        }
        .into(),
    ]);
    if !p.secret_keys.is_empty() {
        let joined = p
            .secret_keys
            .iter()
            .map(|k| validate_no_ctrl_str("secret_keys", k))
            .collect::<Result<Vec<_>, _>>()?
            .join(",");
        args.extend(["--secret-keys".into(), joined]);
    }
    if !p.include_provider_auth.is_empty() {
        let joined = p
            .include_provider_auth
            .iter()
            .map(|k| validate_no_ctrl_str("include_provider_auth", k))
            .collect::<Result<Vec<_>, _>>()?
            .join(",");
        args.extend(["--include-provider-auth".into(), joined]);
    }
    if let Some(ref url) = p.readyz_url {
        args.extend(["--readyz-url".into(), validate_readyz_url_arg(url)?]);
    }
    let server_pg_bin = resolve_server_pg_bin_dir();
    args.extend([
        "--pg-bin-dir".into(),
        validate_no_ctrl_path("--pg-bin-dir", &server_pg_bin)?,
        "--data-dir".into(),
        validate_no_ctrl_path("--data-dir", &layout.state_dir)?,
    ]);
    if dry_run {
        args.push("--dry-run".into());
    } else {
        args.push("--yes".into());
    }
    args.push("--json".into());
    Ok(args)
}

fn execute_state_backup_sync(
    layout: &SuperviseLayout,
    p: StateBackupParams,
) -> Result<Value, CloudStateOpError> {
    let explicit_backend = p
        .backend
        .as_deref()
        .map(|b| b.trim().to_ascii_lowercase())
        .filter(|b| !b.is_empty());
    if let Some(ref b) = explicit_backend {
        if b != "postgres" && b != "sqlite" {
            return Err(CloudStateOpError::usage(format!(
                "unsupported backup backend '{b}' (expected 'postgres' or 'sqlite')"
            )));
        }
    }
    let env_file = p
        .env_file
        .as_deref()
        .map(|ep| validate_confined_path("env_file", ep, layout))
        .transpose()?;
    let out_dir = p
        .out_dir
        .as_deref()
        .map(|op| validate_confined_path("out_dir", op, layout))
        .transpose()?;
    let detected_pg = if explicit_backend.as_deref() == Some("sqlite") || env_file.is_some() {
        None
    } else {
        detect_postgres_pre_migrate_backup(layout)
            .map_err(|e| CloudStateOpError::new(400, E_PREFLIGHT_FAILED, e))?
    };
    let use_pg = match explicit_backend.as_deref() {
        Some("postgres") => true,
        Some("sqlite") => false,
        _ => env_file.is_some() || detected_pg.is_some(),
    };
    if use_pg {
        let defaults = BackupDefaults {
            env_file: detected_pg.as_ref().map(|d| d.env_file.clone()),
            pg_bin_dir: Some(
                detected_pg
                    .as_ref()
                    .map_or_else(resolve_server_pg_bin_dir, |d| d.pg_bin_dir.clone()),
            ),
            out_dir: Some(
                detected_pg
                    .as_ref()
                    .map_or_else(|| layout.backups_dir.join("postgres"), |d| d.out_dir.clone()),
            ),
            config_path: layout.config_path.clone(),
        };
        let args = BackupPostgresArgs {
            env_file,
            pg_bin_dir: None,
            out_dir,
            keep: p.keep.unwrap_or(DEFAULT_BACKUP_KEEP),
            dry_run: p.dry_run,
            expected_schema: p.expected_schema,
        };
        let opts = args.resolve(&defaults).map_err(CloudStateOpError::usage)?;
        let report = run_postgres_pre_migrate_backup(&opts)
            .map_err(|e| CloudStateOpError::new(500, "E_BACKUP_FAILED", e))?;
        return Ok(json!({
            "ok": true,
            "backend": "postgres",
            "report": report,
        }));
    }

    if !layout.store_path.is_file() {
        return Err(CloudStateOpError::new(
            400,
            E_PREFLIGHT_FAILED,
            format!("SQLite store file '{}' does not exist", layout.store_path.display()),
        ));
    }
    let out_dir = out_dir.unwrap_or_else(|| layout.backups_dir.clone());
    let dst = out_dir.join(format!("store-backup-{}.db", now_epoch_ms()));
    if p.dry_run {
        return Ok(json!({
            "ok": true,
            "backend": "sqlite",
            "dry_run": true,
            "source_path": layout.store_path,
            "backup_path": dst,
        }));
    }
    ensure_private_dir_strict(&out_dir)
        .map_err(|e| CloudStateOpError::new(500, "E_BACKUP_FAILED", e))?;
    let sha256 = run_sqlite_backup(&layout.store_path, &dst)
        .map_err(|e| CloudStateOpError::new(500, "E_BACKUP_FAILED", e))?;
    let size_bytes = fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
    Ok(json!({
        "ok": true,
        "backend": "sqlite",
        "dry_run": false,
        "backup_path": dst,
        "sha256": sha256,
        "size_bytes": size_bytes,
    }))
}

/// Dispatches a validated `state.*` cloud operation (`specs/cloud.md` §6.3) after the caller
/// has enforced Owner RBAC, CSRF (HTTP), and `OneWay` approval binding.
pub async fn dispatch_cloud_state_op(
    op: &str,
    state_dir: &Path,
    config_path: Option<&Path>,
    store_path: Option<&Path>,
    params: Value,
) -> Result<Value, CloudStateOpError> {
    let layout = state_layout(state_dir, config_path, store_path);
    match op {
        "state.mirror_status" => {
            let p: StateMirrorStatusParams = parse_state_params(params)?;
            let mirror_id = p
                .mirror_id
                .as_deref()
                .map(|id| validate_mirror_id(id).map_err(|e| CloudStateOpError::usage(e.message)))
                .transpose()?;
            if !p.verify_digest {
                let run_dir = layout.run_dir.clone();
                let status = tokio::task::spawn_blocking(move || {
                    read_mirror_status(&run_dir, mirror_id.as_deref())
                })
                .await
                .map_err(|e| CloudStateOpError::new(500, "E_INTERNAL", e.to_string()))?
                .map_err(|e| CloudStateOpError::new(500, "E_MIRROR_STATE", e))?;
                return Ok(json!({ "ok": true, "status": status }));
            }
            let mut args = vec![
                "state".into(),
                "mirror".into(),
                "--status".into(),
                "--verify-digest".into(),
            ];
            if let Some(id) = mirror_id {
                args.extend(["--mirror-id".into(), id]);
            }
            if let Some(ref from) = p.from {
                args.extend([
                    "--from".into(),
                    validate_endpoint_arg("--from", from, "--from-env-file")?,
                ]);
            }
            if let Some(ref to) = p.to {
                args.extend([
                    "--to".into(),
                    validate_endpoint_arg("--to", to, "--to-env-file")?,
                ]);
            }
            push_opt_confined_path(&mut args, "--from-env-file", p.from_env_file.as_deref(), &layout)?;
            push_opt_confined_path(&mut args, "--to-env-file", p.to_env_file.as_deref(), &layout)?;
            push_opt_str(&mut args, "--scope", p.scope.as_deref())?;
            push_opt_str(&mut args, "--schema", p.schema.as_deref())?;
            args.extend([
                "--data-dir".into(),
                validate_no_ctrl_path("--data-dir", state_dir)?,
                "--json".into(),
            ]);
            run_imp_state_cli(&layout, config_path, args).await
        }
        "state.mirror_stop" => {
            let p: StateMirrorStopParams = parse_state_params(params)?;
            let mirror_id = p
                .mirror_id
                .as_deref()
                .map(|id| validate_mirror_id(id).map_err(|e| CloudStateOpError::usage(e.message)))
                .transpose()?;
            let run_dir = layout.run_dir.clone();
            let stopped = tokio::task::spawn_blocking(move || {
                request_mirror_stop(&run_dir, mirror_id.as_deref())
            })
            .await
            .map_err(|e| CloudStateOpError::new(500, "E_INTERNAL", e.to_string()))?
            .map_err(|e| CloudStateOpError::new(400, E_PREFLIGHT_FAILED, e.message))?;
            Ok(json!({ "ok": true, "status": stopped }))
        }
        "state.mirror_start" => {
            let p: StateMirrorStartParams = parse_state_params(params)?;
            if p.follow && p.once {
                return Err(CloudStateOpError::usage(
                    "follow and once are mutually exclusive",
                ));
            }
            let from = validate_endpoint_arg("--from", &p.from, "--from-env-file")?;
            let to = validate_endpoint_arg("--to", &p.to, "--to-env-file")?;
            let mirror_id = match p.mirror_id.as_deref() {
                Some(id) => validate_mirror_id(id).map_err(|e| CloudStateOpError::usage(e.message))?,
                None => derive_mirror_id(&from, &to, p.scope.as_deref().unwrap_or("")),
            };
            let mut args = vec![
                "state".into(),
                "mirror".into(),
                "--from".into(),
                from.clone(),
                "--to".into(),
                to.clone(),
                "--mirror-id".into(),
                mirror_id.clone(),
            ];
            push_opt_confined_path(&mut args, "--from-env-file", p.from_env_file.as_deref(), &layout)?;
            push_opt_confined_path(&mut args, "--to-env-file", p.to_env_file.as_deref(), &layout)?;
            push_opt_str(&mut args, "--scope", p.scope.as_deref())?;
            push_opt_str(&mut args, "--schema", p.schema.as_deref())?;
            match p.include_blobs {
                Some(true) => args.push("--include-blobs".into()),
                Some(false) => args.push("--no-blobs".into()),
                None => {}
            }
            if p.redact_secrets {
                args.push("--redact-secrets".into());
            }
            args.extend([
                "--batch-size".into(),
                p.batch_size.unwrap_or(DEFAULT_MIRROR_BATCH_SIZE).to_string(),
                "--poll-ms".into(),
                p.poll_ms.unwrap_or(DEFAULT_MIRROR_POLL_MS).to_string(),
            ]);
            if p.reset_target {
                args.extend(["--reset-target".into(), "--yes".into()]);
            }
            if p.dry_run {
                args.push("--dry-run".into());
            }
            args.extend([
                "--data-dir".into(),
                validate_no_ctrl_path("--data-dir", state_dir)?,
                "--json".into(),
            ]);
            let estimated = p.estimated_bytes.unwrap_or(0);
            if p.follow && !p.dry_run {
                args.push("--follow".into());
                let pid = spawn_detached_imp_state_cli(&layout, config_path, &args)?;
                let mut out = json!({
                    "ok": true,
                    "started": true,
                    "mirror_id": mirror_id,
                    "pid": pid,
                    "from": redact_endpoint_uri(&from),
                    "to": redact_endpoint_uri(&to),
                });
                attach_migration_egress_guard(state_dir, config_path, estimated, &mut out);
                return Ok(out);
            }
            args.push("--once".into());
            let mut out = run_imp_state_cli(&layout, config_path, args).await?;
            attach_migration_egress_guard(state_dir, config_path, estimated, &mut out);
            Ok(out)
        }
        "state.migrate_plan" => {
            let p: StateMigrateCutoverParams = parse_state_params(params)?;
            let estimated = p.estimated_bytes.unwrap_or(0);
            let args = build_cutover_args(&p, &layout, true)?;
            let mut out = run_imp_state_cli(&layout, config_path, args).await?;
            attach_migration_egress_guard(state_dir, config_path, estimated, &mut out);
            Ok(out)
        }
        "state.migrate_cutover" => {
            let p: StateMigrateCutoverParams = parse_state_params(params)?;
            let args = build_cutover_args(&p, &layout, false)?;
            run_imp_state_cli(&layout, config_path, args).await
        }
        "state.migrate_rollback" => {
            let p: StateMigrateRollbackParams = parse_state_params(params)?;
            let mut args = vec!["state".into(), "migrate".into(), "--rollback".into()];
            push_opt_confined_path(&mut args, "--manifest", p.manifest.as_deref(), &layout)?;
            args.extend([
                "--mode".into(),
                match p.mode.unwrap_or(MigrateRollbackMode::Auto) {
                    MigrateRollbackMode::Auto => "auto",
                    MigrateRollbackMode::SourceResume => "source-resume",
                    MigrateRollbackMode::FreezeReverse => "freeze-reverse",
                    MigrateRollbackMode::Snapshot => "snapshot",
                }
                .into(),
            ]);
            push_opt_confined_path(&mut args, "--from-env-file", p.from_env_file.as_deref(), &layout)?;
            push_opt_confined_path(&mut args, "--to-env-file", p.to_env_file.as_deref(), &layout)?;
            push_opt_str(&mut args, "--scope", p.scope.as_deref())?;
            push_opt_str(&mut args, "--schema", p.schema.as_deref())?;
            args.extend([
                "--drain-timeout-secs".into(),
                p.drain_timeout_secs
                    .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS)
                    .to_string(),
                "--batch-size".into(),
                p.batch_size.unwrap_or(DEFAULT_MIRROR_BATCH_SIZE).to_string(),
            ]);
            if let Some(ref url) = p.readyz_url {
                args.extend(["--readyz-url".into(), validate_readyz_url_arg(url)?]);
            }
            let server_pg_bin = resolve_server_pg_bin_dir();
            args.extend([
                "--pg-bin-dir".into(),
                validate_no_ctrl_path("--pg-bin-dir", &server_pg_bin)?,
                "--data-dir".into(),
                validate_no_ctrl_path("--data-dir", state_dir)?,
                "--yes".into(),
                "--json".into(),
            ]);
            run_imp_state_cli(&layout, config_path, args).await
        }
        "state.migrate_status" => {
            let run_dir = layout.run_dir.clone();
            let mig = tokio::task::spawn_blocking(move || read_migration_state(&run_dir))
                .await
                .map_err(|e| CloudStateOpError::new(500, "E_INTERNAL", e.to_string()))?
                .map_err(|e| CloudStateOpError::new(500, "E_MIGRATION_STATE", e))?;
            Ok(json!({ "ok": true, "migration": mig }))
        }
        "state.backup" => {
            let p: StateBackupParams = parse_state_params(params)?;
            tokio::task::spawn_blocking(move || execute_state_backup_sync(&layout, p))
                .await
                .map_err(|e| CloudStateOpError::new(500, "E_INTERNAL", e.to_string()))?
        }
        _ => Err(CloudStateOpError::usage(format!(
            "unknown state command op '{op}'"
        ))),
    }
}

fn verify_human_command_owner(
    store: &Store,
    command_id: &str,
    executor_principal: &str,
    op: &str,
) -> Result<String, HostCommandError> {
    let node = store
        .node_get(command_id)
        .map_err(|e| handler_err(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted && is_human_principal(&n.owner))
        .ok_or_else(|| {
            approval_err(format!(
                "{op} requires a command owned by a canonical human:* owner principal"
            ))
        })?;
    verify_command_provenance(store, &node, Some(&node.owner), executor_principal)?;
    Ok(node.owner)
}

async fn require_human_command_owner(
    ctx: &HostCommandCtx,
    op: &'static str,
) -> Result<String, HostCommandError> {
    let store = ctx.store.clone();
    let cmd_id = ctx.command_id.clone();
    let executor = ctx.agent_principal.clone();
    tokio::task::spawn_blocking(move || {
        verify_human_command_owner(&store, &cmd_id, &executor, op)
    })
    .await
    .map_err(|e| handler_err(format!("command owner lookup failed: {e}")))?
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CloudHealthParams {
    sync: bool,
    egress_conserve_enabled: Option<bool>,
    dismiss_free_tier_notice: Option<bool>,
    traffic_class: Option<EgressTrafficClass>,
    estimated_bytes: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CloudTargetProbeParams {
    target_url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloudTargetConnectParams {
    target_url: String,
    #[serde(default)]
    pairing_token: Option<String>,
    #[serde(default)]
    bearer_token: Option<String>,
    #[serde(default)]
    sealed_envelope: Option<Value>,
    #[serde(default)]
    expected_instance_id: Option<String>,
    #[serde(default)]
    expected_store_uid: Option<String>,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct EmptyCloudParams {}

fn run_cloud_launch_catalog(params: Value) -> Result<Value, HostCommandError> {
    let _: EmptyCloudParams = parse_params(params)?;
    let catalog = validate_cloud_launch_catalog(EMBEDDED_CLOUD_MANIFEST_JSON).map_err(handler_err)?;
    Ok(json!({ "ok": true, "catalog": catalog }))
}

async fn run_cloud_health(ctx: &HostCommandCtx, params: Value) -> Result<Value, HostCommandError> {
    let p: CloudHealthParams = parse_params(params)?;
    let store = ctx.store.clone();
    let cmd_id = ctx.command_id.clone();
    let is_owner_role = ctx.role.as_deref() == Some("owner");
    let mutates_prefs =
        p.egress_conserve_enabled.is_some() || p.dismiss_free_tier_notice.is_some();
    if mutates_prefs && ctx.door == DoorClass::Read {
        return Err(approval_err(
            "updating cloud health preferences requires door >= two_way",
        ));
    }
    let state_dir = default_state_dir();
    let agent_principal = ctx.agent_principal.clone();
    tokio::task::spawn_blocking(move || {
        let human_owner =
            verify_human_command_owner(&store, &cmd_id, &agent_principal, "cloud.health").ok();
        let is_owner = human_owner.is_some() || is_owner_role;
        if mutates_prefs && human_owner.is_none() {
            return Err(approval_err(
                "updating cloud health preferences requires a canonical human:* owner principal",
            ));
        }
        if mutates_prefs {
            update_cloud_prefs(
                &state_dir.join("run"),
                p.egress_conserve_enabled,
                p.dismiss_free_tier_notice,
                None,
            )
            .map_err(handler_err)?;
        }
        let snap = collect_cloud_health(&CloudHealthCollectOpts::for_state_dir(&state_dir, None))
            .map_err(handler_err)?;
        if !is_owner {
            return Ok(json!({ "ok": true, "health": snap.topology_summary() }));
        }
        let sync_report = if p.sync {
            let caller = if store.backend().is_remote_rpc() {
                Caller::new(&agent_principal)
            } else {
                Caller::new(human_owner.unwrap_or(agent_principal))
            };
            Some(sync_cloud_health_to_store(&store, &caller, &snap).map_err(handler_err)?)
        } else {
            None
        };
        let mut health = serde_json::to_value(&snap).map_err(|e| handler_err(e.to_string()))?;
        if let Some(obj) = health.as_object_mut() {
            obj.insert("full_metrics".into(), json!(true));
            if let Some(tc) = p.traffic_class {
                obj.insert(
                    "egress_guard".into(),
                    json!(snap.check_egress(tc, p.estimated_bytes.unwrap_or(0))),
                );
            }
        }
        Ok(json!({
            "ok": true,
            "health": health,
            "sync": sync_report,
        }))
    })
    .await
    .map_err(|e| handler_err(format!("cloud.health task failed: {e}")))?
}

async fn run_cloud_target_probe(
    ctx: &HostCommandCtx,
    params: Value,
) -> Result<Value, HostCommandError> {
    require_human_command_owner(ctx, "cloud.target_probe").await?;
    let p: CloudTargetProbeParams = parse_params(params)?;
    let report = probe_cloud_target(&p.target_url, CLOUD_CMD_PROBE_TIMEOUT)
        .await
        .map_err(|e| {
            if e.starts_with(E_CLOUD_TARGET_BLOCKED) {
                invalid_params(e)
            } else {
                handler_err(e)
            }
        })?;
    Ok(json!({ "ok": true, "probe": report }))
}

async fn run_cloud_target_connect(
    ctx: &HostCommandCtx,
    params: Value,
) -> Result<Value, HostCommandError> {
    require_human_command_owner(ctx, "cloud.target_connect").await?;
    let p: CloudTargetConnectParams = serde_json::from_value(if params.is_null() {
        json!({})
    } else {
        params
    })
    .map_err(|_| invalid_params("invalid cloud.target_connect params"))?;
    if p.pairing_token.is_some() || p.bearer_token.is_some() {
        return Err(invalid_params(format!(
            "{E_PLAINTEXT_SECRET_FORBIDDEN}: plaintext pairing/bearer tokens are forbidden in Store agent_command params; use POST /api/cloud/targets/connect or sealed_envelope"
        )));
    }
    if p.sealed_envelope.is_some() {
        return Err(handler_err(format!(
            "{E_SEALED_ENVELOPE_UNAVAILABLE}: HPKE-sealed target connect requires system:host_seal_key unsealer"
        )));
    }
    let _ = (&p.expected_instance_id, &p.expected_store_uid, &p.label);
    validate_cloud_target_url(&p.target_url).map_err(invalid_params)?;
    Err(invalid_params(format!(
        "{E_CLOUD_TARGET_INVALID_INPUT}: cloud.target_connect requires sealed_envelope (or use POST /api/cloud/targets/connect over HTTPS)"
    )))
}

async fn run_state_host_command(
    op: &'static str,
    ctx: &HostCommandCtx,
    params: Value,
    one_way: bool,
) -> Result<Value, HostCommandError> {
    require_human_command_owner(ctx, op).await?;
    if one_way {
        let store = ctx.store.clone();
        let ctx_clone = ctx.clone();
        let params_clone = params.clone();
        tokio::task::spawn_blocking(move || {
            verify_one_way_post_claim(&store, &ctx_clone, op, &params_clone)
        })
        .await
        .map_err(|e| handler_err(format!("approval check task failed: {e}")))??;
    }
    let state_dir = default_state_dir();
    dispatch_cloud_state_op(op, &state_dir, None, None, params)
        .await
        .map_err(CloudStateOpError::into_host_err)
}

/// Dispatches a `W3f` / `Cloud C5` host-level `agent_command` op without importing `impromptu_agents`.
pub(crate) async fn execute_host_command(
    op: &str,
    ctx: &HostCommandCtx,
    params: Value,
) -> Result<Value, HostCommandError> {
    match op {
        "attachments.list" => run_attachments_list(ctx, params).await,
        "attachments.read" => run_attachments_read(ctx, params).await,
        "attachments.delete" => run_attachments_delete(ctx, params).await,
        "inspect.status" => run_inspect_status(ctx, params).await,
        "inspect.tools" => run_inspect_tools(params).await,
        "inspect.schemas" => run_inspect_schemas(ctx, params).await,
        "inspect.hooks" => run_inspect_hooks(ctx, params).await,
        "upgrade.check" => run_upgrade_status(ctx, params, true).await,
        "upgrade.status" => run_upgrade_status(ctx, params, false).await,
        "upgrade.plan" => run_upgrade_plan(ctx, params).await,
        "upgrade.apply" => run_upgrade_apply(ctx, params).await,
        "cloud.launch_catalog" => run_cloud_launch_catalog(params),
        "cloud.health" => run_cloud_health(ctx, params).await,
        "cloud.target_probe" => run_cloud_target_probe(ctx, params).await,
        "cloud.target_connect" => run_cloud_target_connect(ctx, params).await,
        "state.mirror_start" => run_state_host_command("state.mirror_start", ctx, params, true).await,
        "state.mirror_status" => {
            run_state_host_command("state.mirror_status", ctx, params, false).await
        }
        "state.mirror_stop" => run_state_host_command("state.mirror_stop", ctx, params, false).await,
        "state.migrate_plan" => {
            run_state_host_command("state.migrate_plan", ctx, params, false).await
        }
        "state.migrate_cutover" => {
            run_state_host_command("state.migrate_cutover", ctx, params, true).await
        }
        "state.migrate_rollback" => {
            run_state_host_command("state.migrate_rollback", ctx, params, true).await
        }
        "state.backup" => run_state_host_command("state.backup", ctx, params, false).await,
        _ => Err(invalid_params(format!("unknown host command op '{op}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{CommitMeta, CommitOp, MemoryBackend, Store};
    use std::sync::Arc;

    fn mem_store() -> Store {
        Store::from_backend(Arc::new(MemoryBackend::new()))
    }

    fn test_ctx(store: Store, door: DoorClass) -> HostCommandCtx {
        HostCommandCtx {
            store_id: "primary".to_string(),
            now_ms: store.now_ms(),
            store,
            agent_name: "alice--worker-1".to_string(),
            agent_principal: "agent:alice--worker-1".to_string(),
            role: Some("worker".to_string()),
            boot_id: "boot_test_1".to_string(),
            command_id: "cmd:host-test-1".to_string(),
            door,
            config_path: None,
        }
    }

    #[tokio::test]
    async fn host_handlers_inspect_and_delete_attachment_safely() {
        let store = mem_store();
        store
            .commit_with_meta(
                &Caller::new("human:alice"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:host-test-1".into()),
                    tags: vec!["agent_command".into(), "status:running".into()],
                    owner: "human:alice".into(),
                    body: json!({ "op": "inspect.tools", "door": "read" }),
                }],
                CommitMeta::default(),
            )
            .expect("commit cmd node");
        let ctx = test_ctx(store.clone(), DoorClass::Read);
        for op in ["inspect.tools", "inspect.schemas", "inspect.hooks"] {
            let res = execute_host_command(op, &ctx, json!({}))
                .await
                .unwrap_or_else(|e| panic!("{op} failed: {e:?}"));
            assert_eq!(res["ok"], true);
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("att");
        fs::create_dir_all(root.join("sub")).unwrap();
        let target_file = root.join("sub/ephemeral.txt");
        fs::write(&target_file, b"bye").unwrap();
        let (rel, resolved) =
            resolve_safe_attachment_path(&root, "sub/ephemeral.txt", true, false).expect("safe path");
        assert_eq!(rel, "sub/ephemeral.txt");
        assert!(resolved.is_file());
        let bad = resolve_safe_attachment_path(&root, "../escape.txt", false, false).unwrap_err();
        assert_eq!(bad.kind, HostCommandErrKind::InvalidCommand);

        #[cfg(unix)]
        {
            let link_path = root.join("sub/link.txt");
            std::os::unix::fs::symlink(&target_file, &link_path).unwrap();
            let sym_err =
                resolve_safe_attachment_path(&root, "sub/link.txt", true, true).unwrap_err();
            assert_eq!(sym_err.kind, HostCommandErrKind::InvalidCommand);
            assert!(target_file.exists(), "target file must remain intact");
        }

        // Agent-owned attachments.delete must fail closed.
        store
            .commit_with_meta(
                &Caller::new("agent:alice--worker-1"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:agent-del".into()),
                    tags: vec!["agent_command".into(), "status:running".into()],
                    owner: "agent:alice--worker-1".into(),
                    body: json!({ "op": "attachments.delete", "door": "two_way" }),
                }],
                CommitMeta::default(),
            )
            .expect("commit agent delete cmd");
        let mut del_ctx = test_ctx(store, DoorClass::TwoWay);
        del_ctx.command_id = "cmd:agent-del".to_string();
        let del_err = execute_host_command(
            "attachments.delete",
            &del_ctx,
            json!({ "path": "sub/ephemeral.txt" }),
        )
        .await
        .unwrap_err();
        assert_eq!(del_err.kind, HostCommandErrKind::ApprovalRequired, "{del_err:?}");
    }

    #[tokio::test]
    async fn upgrade_apply_enforces_approval_node_and_inline_post_claim() {
        let store = mem_store();
        let approved_params = json!({ "force": false, "target_rev": "v2" });
        let params_hash = sha256_hex_json(&approved_params);
        let now_ms = store.now_ms();

        // 1. Tampered params_sha256 rejected.
        // 2. Cross-op approval rejected.
        // 3. Omitted params_sha256 rejected.
        // 4. Missing/deleted approval:* rejected.
        // 5. Valid approval:* post-claim reaches unconfigured-pipeline error (NOT ApprovalRequired).
        // 6. Valid inline human-owned post-claim reaches unconfigured-pipeline error.
        store
            .commit_with_meta(
                &Caller::new("human:alice"),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("approval:1".into()),
                        tags: vec!["approval".into(), "status:approved".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "approved_by": "human:alice",
                            "command_id": "cmd:upg-tamper",
                            "op": "upgrade.apply",
                            "params_sha256": params_hash,
                            "expires_at_ms": now_ms + 60_000,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("cmd:upg-tamper".into()),
                        tags: vec!["agent_command".into(), "status:running".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "op": "upgrade.apply",
                            "door": "one_way",
                            "params": { "force": true, "target_rev": "v2" },
                            "approval": {
                                "approval_ref": "approval:1",
                                "approved_by": "human:alice",
                                "approved_at_ms": now_ms,
                            }
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("approval:cross-op".into()),
                        tags: vec!["approval".into(), "status:approved".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "approved_by": "human:alice",
                            "command_id": "cmd:upg-cross",
                            "op": "plugin.delete",
                            "params_sha256": params_hash,
                            "expires_at_ms": now_ms + 60_000,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("cmd:upg-cross".into()),
                        tags: vec!["agent_command".into(), "status:running".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "op": "upgrade.apply",
                            "door": "one_way",
                            "params": approved_params.clone(),
                            "approval": {
                                "approval_ref": "approval:cross-op",
                                "approved_by": "human:alice",
                                "approved_at_ms": now_ms,
                            }
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("approval:no-hash".into()),
                        tags: vec!["approval".into(), "status:approved".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "approved_by": "human:alice",
                            "command_id": "cmd:upg-no-hash",
                            "op": "upgrade.apply",
                            "expires_at_ms": now_ms + 60_000,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("cmd:upg-no-hash".into()),
                        tags: vec!["agent_command".into(), "status:running".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "op": "upgrade.apply",
                            "door": "one_way",
                            "params": approved_params.clone(),
                            "approval": {
                                "approval_ref": "approval:no-hash",
                                "approved_by": "human:alice",
                                "approved_at_ms": now_ms,
                            }
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("cmd:upg-missing-ref".into()),
                        tags: vec!["agent_command".into(), "status:running".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "op": "upgrade.apply",
                            "door": "one_way",
                            "params": approved_params.clone(),
                            "approval": {
                                "approval_ref": "approval:does-not-exist",
                                "approved_by": "human:alice",
                                "approved_at_ms": now_ms,
                            }
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("approval:valid".into()),
                        tags: vec!["approval".into(), "status:approved".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "approved_by": "human:alice",
                            "command_id": "cmd:upg-valid-node",
                            "op": "upgrade.apply",
                            "params_sha256": params_hash,
                            "expires_at_ms": now_ms + 60_000,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("cmd:upg-valid-node".into()),
                        tags: vec!["agent_command".into(), "status:queued".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "op": "upgrade.apply",
                            "door": "one_way",
                            "params": approved_params.clone(),
                            "approval": {
                                "approval_ref": "approval:valid",
                                "approved_by": "human:alice",
                                "approved_at_ms": now_ms,
                            }
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("cmd:upg-valid-inline".into()),
                        tags: vec!["agent_command".into(), "status:queued".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "op": "upgrade.apply",
                            "door": "one_way",
                            "params": approved_params.clone(),
                            "approval": {
                                "approval_ref": "inline-human-ui-1",
                                "approved_by": "human:alice",
                                "approved_at_ms": now_ms,
                            }
                        }),
                    },
                ],
                CommitMeta::default(),
            )
            .expect("commit fixtures");

        // Simulate CommandExecutor transitions (`Queued -> Claimed -> Running`) by the agent.
        for id in ["cmd:upg-valid-node", "cmd:upg-valid-inline"] {
            store
                .commit_with_meta(
                    &Caller::new("agent:alice--worker-1"),
                    &[],
                    &[
                        CommitOp::RemoveTags {
                            id: id.into(),
                            tags: vec!["status:queued".into()],
                            actor: "agent:alice--worker-1".into(),
                        },
                        CommitOp::AddTags {
                            id: id.into(),
                            tags: vec!["status:claimed".into()],
                            actor: "agent:alice--worker-1".into(),
                        },
                    ],
                    CommitMeta::default(),
                )
                .expect("claim transition");
        }

        for (cid, params) in [
            ("cmd:upg-tamper", json!({ "force": true, "target_rev": "v2" })),
            ("cmd:upg-cross", approved_params.clone()),
            ("cmd:upg-no-hash", approved_params.clone()),
            ("cmd:upg-missing-ref", approved_params.clone()),
        ] {
            let mut ctx = test_ctx(store.clone(), DoorClass::OneWay);
            ctx.command_id = cid.to_string();
            let err = execute_host_command("upgrade.apply", &ctx, params)
                .await
                .unwrap_err();
            assert_eq!(err.kind, HostCommandErrKind::ApprovalRequired, "{cid}: {err:?}");
        }

        for cid in ["cmd:upg-valid-node", "cmd:upg-valid-inline"] {
            let mut ctx = test_ctx(store.clone(), DoorClass::OneWay);
            ctx.command_id = cid.to_string();
            let err = execute_host_command("upgrade.apply", &ctx, approved_params.clone())
                .await
                .unwrap_err();
            assert_ne!(
                err.kind,
                HostCommandErrKind::ApprovalRequired,
                "{cid} should pass approval gate and hit pipeline-unconfigured: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn attachments_enforce_multi_user_blob_acl_and_human_delete() {
        let store = mem_store();
        let docs = crate::store_seed::compose_policy_docs("oss", &[]).expect("oss policy docs");
        crate::store_seed::seed_policy_docs_into_store(
            &store,
            &Caller::raw("store"),
            &docs,
            &crate::store_seed::SeedApplyOpts {
                profile: "oss".to_string(),
                dry_run: false,
                owner: Some("human:alice".to_string()),
            },
        )
        .expect("seed oss policies");
        let bob_member = impromptu_services::StoreMember::new(
            "human:bob",
            impromptu_services::StoreMemberRole::Member,
            impromptu_services::StoreMemberStatus::Active,
            store.now_ms(),
        );
        store
            .table_put(&Caller::new("human:alice"), &bob_member, None, false)
            .expect("seed bob member");
        store
            .commit_with_meta(
                &Caller::new("human:alice"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:alice-att".into()),
                    tags: vec!["agent_command".into(), "status:running".into()],
                    owner: "human:alice".into(),
                    body: json!({ "op": "attachments.read", "door": "two_way" }),
                }],
                CommitMeta::default(),
            )
            .expect("seed alice cmd");

        let (alice_meta, _) = impromptu_services::blobs::put_blob_in_store(
            &store,
            &Caller::new("human:alice"),
            Some("text/plain"),
            Some("alice.txt"),
            b"alice-secret",
            DEFAULT_MAX_BLOB_BYTES,
        )
        .expect("alice blob");
        let (bob_meta, _) = impromptu_services::blobs::put_blob_in_store(
            &store,
            &Caller::new("human:bob"),
            Some("text/plain"),
            Some("bob.txt"),
            b"bob-secret",
            DEFAULT_MAX_BLOB_BYTES,
        )
        .expect("bob blob");
        // Mark bob's blob private so ACL check rejects Alice's read/list too.
        store
            .commit_with_meta(
                &Caller::new("human:bob"),
                &[],
                &[CommitOp::AddTags {
                    id: format!("blob:{}", bob_meta.id),
                    tags: vec!["visibility:private".into()],
                    actor: "human:bob".into(),
                }],
                CommitMeta::default(),
            )
            .expect("mark bob blob private");

        let mut ctx = test_ctx(store.clone(), DoorClass::TwoWay);
        ctx.command_id = "cmd:alice-att".to_string();

        let listed = execute_host_command("attachments.list", &ctx, json!({}))
            .await
            .expect("attachments.list");
        let items = listed["items"].as_array().unwrap();
        assert!(items.iter().any(|it| it["id"] == alice_meta.id));
        assert!(!items.iter().any(|it| it["id"] == bob_meta.id));

        let read_bob =
            execute_host_command("attachments.read", &ctx, json!({ "id": bob_meta.id }))
                .await
                .unwrap_err();
        assert_eq!(read_bob.kind, HostCommandErrKind::ApprovalRequired, "{read_bob:?}");

        let del_bob =
            execute_host_command("attachments.delete", &ctx, json!({ "id": bob_meta.id }))
                .await
                .unwrap_err();
        assert_eq!(del_bob.kind, HostCommandErrKind::ApprovalRequired, "{del_bob:?}");

        let del_alice =
            execute_host_command("attachments.delete", &ctx, json!({ "id": alice_meta.id }))
                .await
                .expect("alice deletes own blob");
        assert_eq!(del_alice["deleted"], true);
    }

    #[tokio::test]
    async fn upgrade_check_returns_unified_catalog_and_syncs_store_node() {
        use impromptu_services::auto_update::{
            read_update_catalog_from_store, UpdateCatalogSnapshot, SYSTEM_UPDATE_STATUS_NODE_ID,
        };
        assert_eq!(host_command_min_door("upgrade.check"), DoorClass::Read);
        assert!(HOST_COMMAND_OPS.contains(&"upgrade.check"));

        let store = mem_store();
        let ctx = test_ctx(store.clone(), DoorClass::Read);

        let first = execute_host_command("upgrade.check", &ctx, json!({}))
            .await
            .expect("upgrade.check");
        assert_eq!(first["ok"], true);
        assert_eq!(first["synced"], true);
        let snap: UpdateCatalogSnapshot =
            serde_json::from_value(first["catalog"].clone()).expect("UpdateCatalogSnapshot");
        assert_eq!(snap.schema_version, 1);
        assert_eq!(snap.build_info.version, build_version());
        assert!(!snap.packages.is_empty());

        let persisted = read_update_catalog_from_store(&store)
            .expect("read system_update_status")
            .expect("system_update_status node present");
        assert_eq!(persisted, snap);
        let node = store
            .node_get(SYSTEM_UPDATE_STATUS_NODE_ID)
            .expect("node_get")
            .expect("node");
        assert_eq!(node.version, 1);

        // Second identical upgrade.check is idempotent (synced == false, node version unchanged).
        let second = execute_host_command("upgrade.check", &ctx, json!({}))
            .await
            .expect("second upgrade.check");
        assert_eq!(second["synced"], false);
        let node2 = store
            .node_get(SYSTEM_UPDATE_STATUS_NODE_ID)
            .expect("node_get 2")
            .expect("node 2");
        assert_eq!(node2.version, 1);
    }

    #[tokio::test]
    async fn cloud_and_state_host_commands_enforce_doors_owner_and_no_plaintext_secrets() {
        for (op, expected_door) in [
            ("cloud.launch_catalog", DoorClass::Read),
            ("cloud.health", DoorClass::Read),
            ("cloud.target_probe", DoorClass::Read),
            ("cloud.target_connect", DoorClass::TwoWay),
            ("state.mirror_start", DoorClass::OneWay),
            ("state.mirror_status", DoorClass::Read),
            ("state.mirror_stop", DoorClass::TwoWay),
            ("state.migrate_plan", DoorClass::Read),
            ("state.migrate_cutover", DoorClass::OneWay),
            ("state.migrate_rollback", DoorClass::OneWay),
            ("state.backup", DoorClass::TwoWay),
        ] {
            assert!(HOST_COMMAND_OPS.contains(&op), "missing {op}");
            assert_eq!(host_command_min_door(op), expected_door, "door for {op}");
        }

        let store = mem_store();
        let cat_ctx = test_ctx(store.clone(), DoorClass::Read);
        let cat = execute_host_command("cloud.launch_catalog", &cat_ctx, json!({}))
            .await
            .expect("cloud.launch_catalog");
        assert_eq!(cat["ok"], true);
        assert_eq!(cat["catalog"]["schema_version"], 1);

        // Non-human command gets topology summary only on cloud.health and is rejected on state.*.
        let mut agent_ctx = test_ctx(store.clone(), DoorClass::Read);
        agent_ctx.command_id = "cmd:agent-1".to_string();
        store
            .commit_with_meta(
                &Caller::new("agent:owner--worker"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:agent-1".into()),
                    tags: vec!["agent_command".into()],
                    owner: "agent:owner--worker".into(),
                    body: json!({ "op": "cloud.health", "params": {} }),
                }],
                CommitMeta::default(),
            )
            .expect("put agent cmd");
        let non_owner_health = execute_host_command("cloud.health", &agent_ctx, json!({}))
            .await
            .expect("cloud.health non-owner");
        assert_eq!(non_owner_health["health"]["full_metrics"], false);
        assert!(non_owner_health["health"].get("mem_total_bytes").is_none());

        let denied = execute_host_command("state.mirror_status", &agent_ctx, json!({}))
            .await
            .expect_err("non-human state.mirror_status must fail");
        assert_eq!(denied.kind, HostCommandErrKind::ApprovalRequired);

        // Human-owned cloud.target_connect rejects plaintext tokens in Store agent_command params.
        let mut human_ctx = test_ctx(store.clone(), DoorClass::TwoWay);
        human_ctx.command_id = "cmd:human-connect".to_string();
        store
            .commit_with_meta(
                &Caller::new("human:owner"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:human-connect".into()),
                    tags: vec!["agent_command".into()],
                    owner: "human:owner".into(),
                    body: json!({ "op": "cloud.target_connect", "params": {} }),
                }],
                CommitMeta::default(),
            )
            .expect("put human cmd");
        let secret_err = execute_host_command(
            "cloud.target_connect",
            &human_ctx,
            json!({
                "target_url": "https://imp.example.ts.net",
                "pairing_token": "tok-should-never-echo-999"
            }),
        )
        .await
        .expect_err("plaintext pairing_token must be rejected");
        assert!(secret_err.message.contains(E_PLAINTEXT_SECRET_FORBIDDEN));
        assert!(!secret_err.message.contains("tok-should-never-echo-999"));

        let sealed_err = execute_host_command(
            "cloud.target_connect",
            &human_ctx,
            json!({
                "target_url": "https://imp.example.ts.net",
                "sealed_envelope": { "v": 1 }
            }),
        )
        .await
        .expect_err("sealed_envelope currently unavailable");
        assert!(sealed_err.message.contains(E_SEALED_ENVELOPE_UNAVAILABLE));

        // Human-owned state.migrate_cutover without OneWay approval fails closed.
        let mut cut_ctx = test_ctx(store.clone(), DoorClass::OneWay);
        cut_ctx.command_id = "cmd:human-cutover".to_string();
        let cut_params = json!({ "mirror_id": "mir_12345678" });
        store
            .commit_with_meta(
                &Caller::new("human:owner"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:human-cutover".into()),
                    tags: vec!["agent_command".into()],
                    owner: "human:owner".into(),
                    body: json!({ "op": "state.migrate_cutover", "params": cut_params }),
                }],
                CommitMeta::default(),
            )
            .expect("put cutover cmd");
        let cut_err = execute_host_command("state.migrate_cutover", &cut_ctx, cut_params)
            .await
            .expect_err("unapproved cutover must fail");
        assert_eq!(cut_err.kind, HostCommandErrKind::ApprovalRequired);

        // Human-owned command whose immutable params changed after v1 creation fails provenance check.
        let mut tamper_ctx = test_ctx(store.clone(), DoorClass::TwoWay);
        tamper_ctx.command_id = "cmd:tamper-1".to_string();
        store
            .commit_with_meta(
                &Caller::new("human:owner"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:tamper-1".into()),
                    tags: vec!["agent_command".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "op": "state.backup",
                        "params": { "backend": "sqlite", "dry_run": true }
                    }),
                }],
                CommitMeta::default(),
            )
            .expect("put v1 cmd");
        store
            .commit_with_meta(
                &Caller::new("human:owner"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("cmd:tamper-1".into()),
                    tags: vec!["agent_command".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "op": "state.backup",
                        "params": { "backend": "sqlite", "dry_run": false }
                    }),
                }],
                CommitMeta::default(),
            )
            .expect("put tampered v2 cmd");
        let tamper_err = execute_host_command(
            "state.backup",
            &tamper_ctx,
            json!({ "backend": "sqlite", "dry_run": false }),
        )
        .await
        .expect_err("tampered human command must fail provenance check");
        assert_eq!(tamper_err.kind, HostCommandErrKind::ApprovalRequired);
        let tamper_health = execute_host_command("cloud.health", &tamper_ctx, json!({}))
            .await
            .expect("tampered cloud.health degrades to topology");
        assert_eq!(tamper_health["health"]["full_metrics"], false);

        // cloud.target_connect with no credentials fails immediately without probing.
        let empty_conn = execute_host_command(
            "cloud.target_connect",
            &human_ctx,
            json!({ "target_url": "https://imp.example.ts.net" }),
        )
        .await
        .expect_err("missing credential must fail");
        assert_eq!(empty_conn.kind, HostCommandErrKind::InvalidCommand);
        assert!(empty_conn.message.contains(E_CLOUD_TARGET_INVALID_INPUT));

        // Caller-controlled pg_bin_dir is rejected on all remote state ops.
        let tmp = tempfile::tempdir().expect("tempdir");
        for op in [
            "state.backup",
            "state.migrate_plan",
            "state.migrate_cutover",
            "state.migrate_rollback",
        ] {
            let err = dispatch_cloud_state_op(
                op,
                tmp.path(),
                None,
                None,
                json!({ "pg_bin_dir": "/tmp/evil" }),
            )
            .await
            .expect_err("pg_bin_dir must be rejected");
            assert_eq!(err.http_status, 400, "{op}: {err:?}");
            assert!(err.message.contains("pg_bin_dir"), "{op}: {err:?}");
        }

        // Remote paths outside state_dir / config_dir are rejected.
        let state_dir = tmp.path().join("state");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let out_err = dispatch_cloud_state_op(
            "state.backup",
            &state_dir,
            None,
            None,
            json!({ "backend": "sqlite", "out_dir": outside }),
        )
        .await
        .expect_err("out_dir outside state_dir must be rejected");
        assert_eq!(out_err.http_status, 400);
        assert!(out_err.message.contains("state_dir or config_dir"), "{out_err:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dispatch_cloud_state_op_invokes_parseable_serve_state_argv() {
        use clap::Parser;
        use std::os::unix::fs::{symlink, PermissionsExt};

        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let slot_bin_dir = state_dir.join("slots/slot-test/bin");
        fs::create_dir_all(&slot_bin_dir).unwrap();
        symlink("slot-test", state_dir.join("slots/current")).unwrap();
        let log_path = tmp.path().join("argv.log");
        let stub = slot_bin_dir.join("imp");
        fs::write(
            &stub,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done > '{p}.tmp'\nmv '{p}.tmp' '{p}'\nprintf '{{\"ok\":true}}\\n'\n",
                p = log_path.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();

        let src = format!("sqlite://{}", tmp.path().join("src.db").display());
        let dst = format!("sqlite://{}", tmp.path().join("dst.db").display());
        let cases = [
            ("state.mirror_status", json!({ "verify_digest": true, "from": src, "to": dst })),
            ("state.mirror_start", json!({ "from": src, "to": dst, "once": true })),
            ("state.mirror_start", json!({ "from": src, "to": dst, "follow": true })),
            ("state.migrate_plan", json!({ "from": src, "to": dst })),
            ("state.migrate_cutover", json!({ "from": src, "to": dst })),
            ("state.migrate_rollback", json!({ "mode": "auto" })),
        ];
        for (op, params) in cases {
            let _ = fs::remove_file(&log_path);
            let res = dispatch_cloud_state_op(op, &state_dir, None, None, params)
                .await
                .unwrap_or_else(|e| panic!("{op} failed: {e:?}"));
            assert_eq!(res["ok"], true, "{op}: {res}");
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            while !log_path.exists() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let raw = fs::read(&log_path).unwrap_or_else(|e| panic!("{op} missing argv log: {e}"));
            let mut argv = vec!["imp".to_string()];
            argv.extend(
                raw.split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8(s.to_vec()).unwrap()),
            );
            assert_eq!(
                argv.get(1).map(String::as_str),
                Some("state"),
                "{op} must invoke `imp state`, got {argv:?}"
            );
            let parsed = crate::AgentCli::try_parse_from(&argv)
                .unwrap_or_else(|e| panic!("{op} argv failed to parse ({argv:?}): {e}"));
            assert!(
                matches!(parsed.command, Some(crate::EngineCommand::State(_))),
                "{op} parsed to unexpected command: {:?}",
                parsed.command
            );
        }
    }

    #[test]
    fn upgrade_apply_timeout_covers_source_build_and_soak_within_command_cap() {
        let apply_timeout = host_command_timeout("upgrade.apply");
        assert_eq!(apply_timeout, std::time::Duration::from_secs(600));
        assert!(apply_timeout > crate::supervise::DEFAULT_SOAK_DURATION);
        assert!(UPGRADE_APPLY_SOURCE_BUILD_TIMEOUT < apply_timeout);
        assert!(
            apply_timeout
                <= std::time::Duration::from_millis(impromptu_core::state::MAX_COMMAND_TIMEOUT_MS)
        );
        assert_eq!(
            host_command_timeout("upgrade.status"),
            std::time::Duration::from_millis(impromptu_core::state::DEFAULT_COMMAND_TIMEOUT_MS)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pipeline_upgrade_apply_head_channel_probes_once_keeps_tail_and_hands_off_slot() {
        use crate::supervise::{
            atomic_symlink_replace, ensure_initial_slot_seeded_from, read_slot_symlink,
        };
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let write_sh = |path: &Path, body: &str| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };

        let tmp = tempfile::Builder::new()
            .prefix("imp-hc-head-")
            .tempdir_in("/tmp")
            .expect("short /tmp dir");
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        let cfg_path = cfg_dir.join("config.toml");
        let layout = SuperviseLayout::from_dirs(
            cfg_dir,
            Some(cfg_path.clone()),
            state_dir.clone(),
            state_dir.join("store.db"),
            "127.0.0.1".into(),
            0,
        );
        fs::create_dir_all(&layout.run_dir).unwrap();

        let installed_bin = bin_dir.join("imp");
        write_sh(&installed_bin, "#!/bin/sh\necho 0.0.2713\n");
        ensure_initial_slot_seeded_from(&layout, &installed_bin).unwrap();
        let rel_dir = layout.slots_dir.join("slot-v0.0.2713/bin");
        fs::create_dir_all(&rel_dir).unwrap();
        write_sh(&rel_dir.join("imp"), "#!/bin/sh\necho 0.0.2713-rel\n");
        atomic_symlink_replace(Path::new("slot-v0.0.2713"), &layout.current_slot_link()).unwrap();

        let probe_count = tmp.path().join("probes.txt");
        let rev_file = tmp.path().join("rev.txt");
        let mode_file = tmp.path().join("mode.txt");
        let check_sh = tmp.path().join("check.sh");
        let build_sh = tmp.path().join("build.sh");
        let fake_exe = tmp.path().join("fake_imp.sh");
        let spawn_args = tmp.path().join("spawn_args.txt");

        write_sh(
            &check_sh,
            &format!(
                "#!/bin/sh\necho x >> '{}'\nr=$(cat '{}')\nprintf '{{\"available\":true,\"current\":\"5e95bb6d\",\"latest\":\"%s\"}}\\n' \"$r\"\n",
                probe_count.display(),
                rev_file.display(),
            ),
        );
        write_sh(
            &build_sh,
            &format!(
                "#!/bin/sh\nset -e\nm=$(cat '{}')\nif [ \"$m\" = \"fail\" ]; then\n  i=0; while [ \"$i\" -lt 80 ]; do echo \"build-line-$i\"; i=$((i+1)); done\n  printf 'final-err https://u:se\\033[0mcret99@example.com/x\\n'\n  exit 2\nfi\necho \"color=${{CARGO_TERM_COLOR:-unset}}\"\nprintf '#!/bin/sh\\necho %s\\n' \"$m\" > '{}'\nchmod 0755 '{}'\n",
                mode_file.display(),
                installed_bin.display(),
                installed_bin.display(),
            ),
        );
        write_sh(
            &fake_exe,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.tmp'\nmv -f '{0}.tmp' '{0}'\n",
                spawn_args.display()
            ),
        );

        let rev1 = "56f7fdca09ce583fc01b5bfd1d587523dd5d0d35";
        fs::write(&rev_file, rev1).unwrap();
        fs::write(
            &cfg_path,
            format!(
                "[upgrade]\nenabled = true\nchannel = \"head\"\nallow_source_build = true\n\
                 [upgrade.detector]\nkind = \"command\"\nargv = [\"/bin/sh\", \"{}\"]\npoll_secs = 60\n\
                 [upgrade.updater]\nkind = \"source_build\"\nargv = [\"/bin/sh\", \"{}\"]\nreload_target = \"{}\"\n",
                check_sh.display(),
                build_sh.display(),
                installed_bin.display(),
            ),
        )
        .unwrap();
        let cfg = load_upgrade_config(Some(&cfg_path)).unwrap();

        // 1. Failing 80-line build probes once, keeps the TAIL (not first 64 lines), redacts
        //    ANSI-split URI password, and writes upgrade.log.
        fs::write(&mode_file, "fail").unwrap();
        let err = run_pipeline_upgrade_apply(PipelineUpgradeApplySpec {
            cfg: &cfg,
            layout: Some(&layout),
            cfg_path: Some(&cfg_path),
            exe_path: Some(&fake_exe),
            target_rev: Some(rev1),
            force: false,
        })
        .await
        .unwrap_err();
        assert_eq!(fs::read_to_string(&probe_count).unwrap().lines().count(), 1);
        let err_logs: Vec<String> = err.details.unwrap()["logs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(err_logs.len(), MAX_UPGRADE_LOG_TAIL_LINES);
        assert!(!err_logs.iter().any(|l| l == "build-line-0"), "kept head instead of tail");
        assert!(err_logs.iter().any(|l| l == "build-line-79"), "{err_logs:?}");
        let last = err_logs.last().unwrap();
        assert!(last.starts_with("final-err") && !last.contains("secret99"), "{last}");
        let disk_tail = read_upgrade_log_tail(&layout, 10);
        assert!(disk_tail.iter().any(|l| l.starts_with("[failed]")), "{disk_tail:?}");

        // 2. Concurrent active head_sync_lock fails fast without probing.
        let held = acquire_head_sync_lock_async(
            &layout.head_sync_lock_path,
            "other",
            std::time::Duration::ZERO,
        )
        .await
        .unwrap();
        let busy_err = run_pipeline_upgrade_apply(PipelineUpgradeApplySpec {
            cfg: &cfg,
            layout: Some(&layout),
            cfg_path: Some(&cfg_path),
            exe_path: Some(&fake_exe),
            target_rev: Some(rev1),
            force: false,
        })
        .await
        .unwrap_err();
        assert!(busy_err.message.contains("already in progress"), "{busy_err:?}");
        assert_eq!(fs::read_to_string(&probe_count).unwrap().lines().count(), 1);
        drop(held);

        // 3. Offline promoted slot: applies FastCargoBuild tuning, promotes slot-sync-<rev>,
        //    preserves slot-v0.0.2713 as LKG, and returns restart_required=true.
        fs::write(&mode_file, "0.0.2749").unwrap();
        let ok_off = run_pipeline_upgrade_apply(PipelineUpgradeApplySpec {
            cfg: &cfg,
            layout: Some(&layout),
            cfg_path: Some(&cfg_path),
            exe_path: Some(&fake_exe),
            target_rev: Some(rev1),
            force: false,
        })
        .await
        .unwrap();
        assert_eq!(ok_off["restarting"], false);
        assert_eq!(ok_off["restart_required"], true);
        assert_eq!(ok_off["slot_id"], "slot-sync-56f7fdca09ce");
        assert_eq!(
            read_slot_symlink(&layout.lkg_slot_link()).unwrap().as_deref(),
            Some("slot-v0.0.2713")
        );
        assert!(ok_off["logs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some("color=never")));

        // 4. Live supervisor: spawns detached `imp --json upgrade apply --bin <installed_bin>`
        //    and returns restarting=true after releasing head_sync_lock.
        let listener = UnixListener::bind(&layout.supervise_sock).unwrap();
        let sup = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                let _ = BufReader::new(r).read_line(&mut line).await;
                let _ = w.write_all(b"{\"ok\":true,\"op\":\"status\"}\n").await;
            }
        });
        let rev2 = "abcdef0123456789abcdef0123456789abcdef01";
        fs::write(&rev_file, rev2).unwrap();
        fs::write(&mode_file, "0.0.2750").unwrap();
        let ok_live = run_pipeline_upgrade_apply(PipelineUpgradeApplySpec {
            cfg: &cfg,
            layout: Some(&layout),
            cfg_path: Some(&cfg_path),
            exe_path: Some(&fake_exe),
            target_rev: Some(rev2),
            force: false,
        })
        .await
        .unwrap();
        sup.abort();
        assert_eq!(ok_live["restarting"], true);
        assert_eq!(ok_live["restart_required"], false);
        assert_eq!(ok_live["slot_id"], "slot-sync-abcdef012345");
        assert!(read_active_head_sync_lock(&layout.head_sync_lock_path).is_none());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !spawn_args.is_file() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let argv: Vec<String> = fs::read_to_string(&spawn_args)
            .expect("detached apply spawned")
            .lines()
            .map(str::to_string)
            .collect();
        assert!(argv.windows(2).any(|w| w == ["--bin", installed_bin.to_str().unwrap()]), "{argv:?}");
        assert!(argv.windows(2).any(|w| w == ["--slot", "slot-sync-abcdef012345"]), "{argv:?}");
        assert!(argv.windows(2).any(|w| w == ["--target-rev", rev2]), "{argv:?}");
    }
}

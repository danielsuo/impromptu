//! Single-use `#invite=` creation, listing, revocation, and atomic redemption
//! (`POST /api/v1/invites`, `POST /api/v1/invites/redeem`,
//! `DELETE /api/v1/invites/:id`), plus `auth_dir` boundary verification.

use crate::auth::{
    ct_eq, is_hex128, lookup_store_member_row, resolve_request_origin_with, AuthContext,
    Principal, TrustedProxy,
};
use crate::config::ApiError;
use crate::device_auth::{
    clean_opt_meta, enforce_mode_0600, hash_domain, mint_b64url, mint_prefixed_id, open_lock_file,
    verify_auth_dir, MAX_DB_BYTES, MAX_LABEL_CHARS, OPAQUE_TOKEN_BYTES,
};
use crate::device_auth_handlers::parse_optional_signup_profile;
use crate::handlers::{extract_json, json_no_store};
use crate::scoped_tokens::{
    full_store_members_table_spec, node_has_revocation_tag, parse_member_role,
    parse_uid_bound_token, read_live_node, require_active_owner_or_admin,
    resolve_checked_store_uid, validate_human_member_principal, ScopedTokenPairOutput,
    TokenAccessMode, INVITE_TOKEN_PREFIX,
};
use crate::server::{run_blocking, AppState};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Json;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    epoch_now_ms, validate_caller_principal, Caller, CommitOp, Precondition, SqlVal,
};
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::{
    generate_store_secret, is_memory_target, is_remote_store_target, ClockFn,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const INVITES_DB_FILENAME: &str = "invites.db";
const INVITES_LOCK_FILENAME: &str = ".invites.db.lock";
const INVITES_DB_SCHEMA_VERSION: u32 = 1;

pub const DEFAULT_INVITE_TTL_SECS: u64 = 7 * 86_400;
pub const MAX_INVITE_TTL_SECS: u64 = 30 * 86_400;
pub const MAX_INVITE_USES: u32 = 100;

const INSTANCE_ID_PREFIX: &str = "inst_";
const INSTANCE_ID_FILENAME: &str = "instance_id";
const MAX_SYMLINK_HOPS: usize = 40;
const MAX_INVITES: usize = 1_024;
const DOMAIN_INVITE: &[u8] = b"imp-store-invite-v1:";

enum PathSeg {
    Parent,
    Normal(OsString),
}

fn push_path_segments(path: &Path, out: &mut Vec<PathSeg>) -> PathBuf {
    let mut root = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => root.push(p.as_os_str()),
            Component::RootDir => root.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => out.push(PathSeg::Parent),
            Component::Normal(s) => out.push(PathSeg::Normal(s.to_os_string())),
        }
    }
    root
}

fn canonicalize_with_missing(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("path must not be empty".into());
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve current directory: {e}"))?
            .join(path)
    };
    let mut initial = Vec::new();
    let mut cur = push_path_segments(&abs, &mut initial);
    let mut queue: VecDeque<PathSeg> = initial.into();
    let mut hops = 0usize;
    while let Some(seg) = queue.pop_front() {
        match seg {
            PathSeg::Parent => {
                cur.pop();
            }
            PathSeg::Normal(name) => {
                let candidate = cur.join(&name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(format!(
                                "too many symlink levels resolving '{}'",
                                path.display()
                            ));
                        }
                        let target = std::fs::read_link(&candidate).map_err(|e| {
                            format!("failed to read symlink '{}': {e}", candidate.display())
                        })?;
                        let mut target_segs = Vec::new();
                        let target_root = push_path_segments(&target, &mut target_segs);
                        if target.is_absolute() {
                            cur = target_root;
                        }
                        for ts in target_segs.into_iter().rev() {
                            queue.push_front(ts);
                        }
                    }
                    Ok(_) => cur = candidate,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => cur = candidate,
                    Err(e) => {
                        return Err(format!(
                            "failed to inspect path '{}': {e}",
                            candidate.display()
                        ));
                    }
                }
            }
        }
    }
    Ok(cur)
}

fn validate_auth_dir_path(raw: &Path) -> Result<PathBuf, String> {
    let s = raw.to_string_lossy();
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("auth_dir must be a non-empty path without control characters".into());
    }
    Ok(PathBuf::from(trimmed))
}

/// Validates that `auth_dir` does not equal and is not nested inside the parent
/// directory tree of any mounted on-disk Store (resolving relative paths, `..`,
/// and symlinks). Returns the canonicalized `auth_dir` path.
pub fn validate_auth_dir_outside_stores<'a>(
    auth_dir: &Path,
    store_paths: impl IntoIterator<Item = &'a Path>,
) -> Result<PathBuf, String> {
    let clean_auth = validate_auth_dir_path(auth_dir)?;
    let canon_auth =
        canonicalize_with_missing(&clean_auth).map_err(|e| format!("invalid auth_dir: {e}"))?;
    let link_entry_auth = match std::fs::symlink_metadata(&clean_auth) {
        Ok(meta) if meta.file_type().is_symlink() => clean_auth
            .file_name()
            .map(|name| {
                let parent = clean_auth
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                canonicalize_with_missing(parent).map(|cp| cp.join(name))
            })
            .transpose()
            .map_err(|e| format!("invalid auth_dir: {e}"))?,
        _ => None,
    };
    for store_path in store_paths {
        let raw = store_path.to_string_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() || is_memory_target(trimmed) || is_remote_store_target(trimmed) {
            continue;
        }
        let parent = store_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canon_parent = canonicalize_with_missing(parent).map_err(|e| {
            format!(
                "failed to resolve store parent directory for '{}': {e}",
                store_path.display()
            )
        })?;
        let mut parents = vec![canon_parent];
        if let Ok(canon_store) = canonicalize_with_missing(store_path) {
            if let Some(target_parent) = canon_store.parent() {
                if !parents.iter().any(|p| p == target_parent) {
                    parents.push(target_parent.to_path_buf());
                }
            }
        }
        for sp in parents {
            let entry_inside = link_entry_auth
                .as_ref()
                .is_some_and(|le| le == &sp || le.starts_with(&sp));
            if canon_auth == sp || canon_auth.starts_with(&sp) || entry_inside {
                return Err(format!(
                    "auth_dir ('{}') must be outside mounted store parent directory ('{}')",
                    canon_auth.display(),
                    sp.display()
                ));
            }
        }
    }
    Ok(canon_auth)
}

fn is_valid_instance_id(s: &str) -> bool {
    s.strip_prefix(INSTANCE_ID_PREFIX).is_some_and(is_hex128)
}

fn mint_instance_id_hex128() -> Result<String, String> {
    let bytes = generate_store_secret()?;
    Ok(format!("{INSTANCE_ID_PREFIX}{}", hex::encode(&bytes[..16])))
}

fn read_existing_instance_id(id_path: &Path) -> Result<Option<String>, String> {
    let meta = match std::fs::symlink_metadata(id_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to inspect instance_id '{}': {e}",
                id_path.display()
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "refusing non-regular or symlinked instance_id file '{}'",
            id_path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            std::fs::set_permissions(id_path, std::fs::Permissions::from_mode(0o600)).map_err(
                |e| {
                    format!(
                        "failed to enforce 0600 mode on '{}': {e}",
                        id_path.display()
                    )
                },
            )?;
        }
    }
    let raw = std::fs::read_to_string(id_path)
        .map_err(|e| format!("failed to read instance_id '{}': {e}", id_path.display()))?;
    let trimmed = raw.trim();
    if !is_valid_instance_id(trimmed) {
        return Err(format!(
            "corrupt instance_id in '{}' (expected inst_<32 lowercase hex>)",
            id_path.display()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Ensures `auth_dir` exists outside every mounted store parent tree with mode
/// `0700` and loads or atomically persists a stable `0600`
/// `<auth_dir>/instance_id` (`inst_<32 lowercase hex>`).
pub fn ensure_auth_dir_and_instance_id(
    auth_dir: &Path,
    store_paths: &[&Path],
) -> Result<(PathBuf, String), String> {
    let canon_dir = validate_auth_dir_outside_stores(auth_dir, store_paths.iter().copied())?;
    if let Some(parent) = canon_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create parent directory for auth_dir '{}': {e}",
                canon_dir.display()
            )
        })?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&canon_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(format!(
                "failed to create auth_dir '{}': {e}",
                canon_dir.display()
            ));
        }
    }
    let dir_meta = std::fs::symlink_metadata(&canon_dir)
        .map_err(|e| format!("failed to inspect auth_dir '{}': {e}", canon_dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(format!(
            "auth_dir '{}' must be a real directory (not a symlink or file)",
            canon_dir.display()
        ));
    }
    let verified_dir = validate_auth_dir_outside_stores(&canon_dir, store_paths.iter().copied())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if dir_meta.permissions().mode() & 0o777 != 0o700 {
            std::fs::set_permissions(&verified_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| {
                    format!(
                        "failed to enforce 0700 mode on auth_dir '{}': {e}",
                        verified_dir.display()
                    )
                })?;
        }
    }

    let id_path = verified_dir.join(INSTANCE_ID_FILENAME);
    if let Some(existing) = read_existing_instance_id(&id_path)? {
        return Ok((verified_dir, existing));
    }

    let candidate = mint_instance_id_hex128()?;
    let mut tmp = tempfile::NamedTempFile::new_in(&verified_dir).map_err(|e| {
        format!(
            "failed to create temp instance_id in '{}': {e}",
            verified_dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 mode on temp instance_id: {e}"))?;
    }
    writeln!(tmp, "{candidate}")
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("failed to write temp instance_id: {e}"))?;
    match tmp.persist_noclobber(&id_path) {
        Ok(_) => Ok((verified_dir, candidate)),
        Err(pe) if pe.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = read_existing_instance_id(&id_path)?.ok_or_else(|| {
                format!(
                    "instance_id '{}' disappeared during concurrent initialization",
                    id_path.display()
                )
            })?;
            Ok((verified_dir, existing))
        }
        Err(pe) => Err(format!(
            "failed to persist instance_id '{}': {}",
            id_path.display(),
            pe.error
        )),
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct InviteRecord {
    invite_id: String,
    store_uid: String,
    token_hash: String,
    role: String,
    max_uses: u32,
    uses_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    allowed_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bound_principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    created_by: String,
    created_at_ms: i64,
    expires_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revoked_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_used_at_ms: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct InviteDb {
    version: u32,
    store_uid: String,
    #[serde(default)]
    invites: Vec<InviteRecord>,
}

impl InviteDb {
    fn new(store_uid: String) -> Self {
        Self {
            version: INVITES_DB_SCHEMA_VERSION,
            store_uid,
            invites: Vec::new(),
        }
    }
}

/// Parameters for creating a bounded-use `#invite=` token.
#[derive(Debug, Clone)]
pub struct CreateInviteInput {
    pub role: String,
    pub ttl_secs: u64,
    pub max_uses: u32,
    pub allowed_domain: Option<String>,
    pub bound_principal: Option<String>,
    pub label: Option<String>,
    pub base_url: Option<String>,
    pub created_by: String,
}

/// Newly minted invite output (raw `invite_token` is returned once and never persisted).
#[derive(Clone, Serialize, Deserialize)]
pub struct CreateInviteOutput {
    pub ok: bool,
    pub invite_id: String,
    pub store_uid: String,
    pub role: String,
    pub max_uses: u32,
    pub uses_remaining: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub invite_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite_url: Option<String>,
    pub created_by: String,
    pub expires_in: u64,
    pub expires_at_ms: i64,
}

impl fmt::Debug for CreateInviteOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateInviteOutput")
            .field("invite_id", &self.invite_id)
            .field("store_uid", &self.store_uid)
            .field("role", &self.role)
            .field("max_uses", &self.max_uses)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

/// Secret-free invite summary returned by `GET /api/v1/invites`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteSummary {
    pub invite_id: String,
    pub store_uid: String,
    pub role: String,
    pub max_uses: u32,
    pub uses_count: u32,
    pub uses_remaining: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_by: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at_ms: Option<i64>,
}

/// Output returned when redeeming a `#invite=` token into `store_members` + scoped tokens.
#[derive(Clone, Serialize, Deserialize)]
pub struct RedeemInviteOutput {
    pub ok: bool,
    pub invite_id: String,
    pub store_uid: String,
    pub principal: String,
    pub role: String,
    pub mode: TokenAccessMode,
    pub token_type: String,
    pub token_id: String,
    pub family_id: String,
    pub token_epoch: u64,
    pub access_token: String,
    pub access_expires_in: u64,
    pub access_expires_at_ms: i64,
    pub refresh_token: String,
    pub refresh_expires_in: u64,
    pub refresh_expires_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<BTreeMap<String, String>>,
}

impl fmt::Debug for RedeemInviteOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedeemInviteOutput")
            .field("invite_id", &self.invite_id)
            .field("store_uid", &self.store_uid)
            .field("principal", &self.principal)
            .field("role", &self.role)
            .field("token_id", &self.token_id)
            .finish_non_exhaustive()
    }
}

struct InviteDiskBackend {
    auth_dir: PathBuf,
    db_path: PathBuf,
    lock_path: PathBuf,
}

struct InviteStoreInner {
    store_uid: String,
    clock: ClockFn,
    disk: Option<InviteDiskBackend>,
    db: Mutex<InviteDb>,
}

/// Store-isolated, digest-only single-use `#invite=` registry.
#[derive(Clone)]
pub struct InviteStore {
    inner: Arc<InviteStoreInner>,
}

impl fmt::Debug for InviteStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InviteStore")
            .field("store_uid", &self.inner.store_uid)
            .finish_non_exhaustive()
    }
}

fn read_invite_db_file(db_path: &Path) -> Result<InviteDb, String> {
    let meta = std::fs::symlink_metadata(db_path)
        .map_err(|e| format!("failed to inspect invites.db: {e}"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("refusing non-regular or symlinked invites.db".into());
    }
    if meta.len() > MAX_DB_BYTES {
        return Err("invites.db exceeds maximum size".into());
    }
    enforce_mode_0600(db_path, &meta)?;
    let raw = std::fs::read(db_path)
        .map_err(|e| format!("failed to read invites.db '{}': {e}", db_path.display()))?;
    if raw.len() as u64 > MAX_DB_BYTES {
        return Err("invites.db exceeds maximum size".into());
    }
    let db: InviteDb =
        serde_json::from_slice(&raw).map_err(|_| "corrupt invites.db".to_string())?;
    if db.version != INVITES_DB_SCHEMA_VERSION {
        return Err(format!(
            "unsupported invites.db version {} (expected {INVITES_DB_SCHEMA_VERSION})",
            db.version
        ));
    }
    if !is_hex128(&db.store_uid) {
        return Err("corrupt invites.db store_uid".into());
    }
    Ok(db)
}

fn write_invite_db_atomic(auth_dir: &Path, db_path: &Path, db: &InviteDb) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(db_path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err("refusing non-regular or symlinked invites.db".into());
        }
        enforce_mode_0600(db_path, &meta)?;
    }
    let encoded = serde_json::to_vec(db).map_err(|e| format!("serialize invites.db: {e}"))?;
    if encoded.len() as u64 > MAX_DB_BYTES {
        return Err("invites.db payload exceeds maximum size".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(auth_dir)
        .map_err(|e| format!("failed to create temp invites.db: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 on invites.db: {e}"))?;
    }
    tmp.write_all(&encoded)
        .and_then(|()| tmp.write_all(b"\n"))
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("failed to write temp invites.db: {e}"))?;
    let persisted = tmp
        .persist(db_path)
        .map_err(|pe| format!("failed to persist invites.db: {}", pe.error))?;
    let meta = persisted
        .metadata()
        .map_err(|e| format!("failed to stat invites.db: {e}"))?;
    enforce_mode_0600(db_path, &meta)?;
    if let Ok(dir_file) = File::open(auth_dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

fn strip_invite_fragment_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((_, frag)) = trimmed.split_once("#invite=") {
        frag.trim()
    } else if let Some(rest) = trimmed.strip_prefix("invite=") {
        rest.trim()
    } else {
        trimmed
    }
}

fn normalize_opt_domain(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let norm = s.to_ascii_lowercase();
    if norm.len() > 253
        || norm.contains('@')
        || norm.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(ApiError::bad_request("invalid allowed_domain"));
    }
    Ok(Some(norm))
}

impl InviteStore {
    pub fn in_memory(store_uid: impl Into<String>) -> Result<Self, String> {
        Self::in_memory_with_clock(store_uid, Arc::new(epoch_now_ms))
    }

    pub fn in_memory_with_clock(
        store_uid: impl Into<String>,
        clock: ClockFn,
    ) -> Result<Self, String> {
        let uid = store_uid.into().trim().to_string();
        if !is_hex128(&uid) {
            return Err("store_uid must be 32 lowercase hex chars".into());
        }
        Ok(Self {
            inner: Arc::new(InviteStoreInner {
                store_uid: uid.clone(),
                clock,
                disk: None,
                db: Mutex::new(InviteDb::new(uid)),
            }),
        })
    }

    pub fn open(auth_dir: &Path, store_uid: impl Into<String>) -> Result<Self, String> {
        Self::open_with_clock(auth_dir, store_uid, Arc::new(epoch_now_ms))
    }

    pub fn open_with_clock(
        auth_dir: &Path,
        store_uid: impl Into<String>,
        clock: ClockFn,
    ) -> Result<Self, String> {
        let uid = store_uid.into().trim().to_string();
        if !is_hex128(&uid) {
            return Err("store_uid must be 32 lowercase hex chars".into());
        }
        verify_auth_dir(auth_dir)?;
        let db_path = auth_dir.join(INVITES_DB_FILENAME);
        let lock_path = auth_dir.join(INVITES_LOCK_FILENAME);
        let _lock = open_lock_file(&lock_path, true)?;
        let db = if db_path.exists() {
            read_invite_db_file(&db_path)?
        } else {
            let fresh = InviteDb::new(uid.clone());
            write_invite_db_atomic(auth_dir, &db_path, &fresh)?;
            fresh
        };
        Ok(Self {
            inner: Arc::new(InviteStoreInner {
                store_uid: uid,
                clock,
                disk: Some(InviteDiskBackend {
                    auth_dir: auth_dir.to_path_buf(),
                    db_path,
                    lock_path,
                }),
                db: Mutex::new(db),
            }),
        })
    }

    pub fn store_uid(&self) -> &str {
        &self.inner.store_uid
    }

    fn reload_locked(&self, guard: &mut InviteDb) -> Result<Option<File>, String> {
        let Some(ref disk) = self.inner.disk else {
            return Ok(None);
        };
        let lock = open_lock_file(&disk.lock_path, true)?;
        if disk.db_path.exists() {
            *guard = read_invite_db_file(&disk.db_path)?;
        }
        Ok(Some(lock))
    }

    fn persist_locked(&self, guard: &mut InviteDb) -> Result<(), String> {
        if guard.invites.len() > MAX_INVITES {
            let excess = guard.invites.len() - MAX_INVITES;
            guard.invites.drain(0..excess);
        }
        if let Some(ref disk) = self.inner.disk {
            write_invite_db_atomic(&disk.auth_dir, &disk.db_path, guard)?;
        }
        Ok(())
    }

    /// Creates a bounded-use, TTL-bounded `#invite=` capability bound to `store_uid`.
    pub(crate) fn create_invite(&self, input: CreateInviteInput) -> Result<CreateInviteOutput, ApiError> {
        let role = parse_member_role(&input.role)
            .ok_or_else(|| {
                ApiError::bad_request("invite role must be 'owner', 'admin', 'member', or 'guest'")
            })?
            .to_string();
        if input.ttl_secs == 0 || input.ttl_secs > MAX_INVITE_TTL_SECS {
            return Err(ApiError::bad_request(format!(
                "invite ttl_secs must be in 1..={MAX_INVITE_TTL_SECS}"
            )));
        }
        if input.max_uses == 0 || input.max_uses > MAX_INVITE_USES {
            return Err(ApiError::bad_request(format!(
                "invite max_uses must be in 1..={MAX_INVITE_USES}"
            )));
        }
        let allowed_domain = normalize_opt_domain(input.allowed_domain.as_deref())?;
        let bound_principal = match input.bound_principal.as_deref() {
            Some(raw) if !raw.trim().is_empty() => Some(validate_human_member_principal(
                "bound_principal",
                raw,
                || ApiError::bad_request("bound_principal must be canonical 'human:<id>'"),
            )?),
            _ => None,
        };
        let label = clean_opt_meta(input.label.as_deref(), MAX_LABEL_CHARS, "invalid label")
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        let created_by = validate_caller_principal("created_by", &input.created_by)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;

        let now_ms = (self.inner.clock)();
        let expires_at_ms = now_ms.saturating_add((input.ttl_secs as i64).saturating_mul(1000));
        let invite_id = mint_prefixed_id("inv_").map_err(|_| ApiError::internal())?;
        let secret = mint_b64url::<OPAQUE_TOKEN_BYTES>().map_err(|_| ApiError::internal())?;
        let invite_token = format!("{INVITE_TOKEN_PREFIX}{}.{secret}", self.inner.store_uid);
        let token_hash = hash_domain(DOMAIN_INVITE, invite_token.as_bytes());
        let invite_url = input
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|b| format!("{}/#invite={invite_token}", b.trim_end_matches('/')));

        let mut guard = lock_or_recover(&self.inner.db);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        guard.invites.push(InviteRecord {
            invite_id: invite_id.clone(),
            store_uid: self.inner.store_uid.clone(),
            token_hash,
            role: role.clone(),
            max_uses: input.max_uses,
            uses_count: 0,
            allowed_domain: allowed_domain.clone(),
            bound_principal: bound_principal.clone(),
            label: label.clone(),
            created_by: created_by.clone(),
            created_at_ms: now_ms,
            expires_at_ms,
            revoked_at_ms: None,
            last_used_at_ms: None,
        });
        self.persist_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;

        Ok(CreateInviteOutput {
            ok: true,
            invite_id,
            store_uid: self.inner.store_uid.clone(),
            role,
            max_uses: input.max_uses,
            uses_remaining: input.max_uses,
            allowed_domain,
            bound_principal,
            label,
            invite_token,
            invite_url,
            created_by,
            expires_in: input.ttl_secs,
            expires_at_ms,
        })
    }

    pub(crate) fn revoke_invite(&self, invite_id: &str, caller_role: &str) -> Result<bool, ApiError> {
        let id = invite_id.trim();
        if id.is_empty() {
            return Err(ApiError::bad_request("invite_id must not be empty"));
        }
        let now_ms = (self.inner.clock)();
        let mut guard = lock_or_recover(&self.inner.db);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        let Some(rec) = guard
            .invites
            .iter_mut()
            .find(|i| i.invite_id == id && i.store_uid == self.inner.store_uid)
        else {
            return Err(ApiError::not_found("invite not found"));
        };
        if caller_role == "admin" && matches!(rec.role.as_str(), "owner" | "admin") {
            return Err(ApiError::forbidden_reason(
                "admin cannot revoke an owner or admin invite",
            ));
        }
        let already = rec.revoked_at_ms.is_some();
        if !already {
            rec.revoked_at_ms = Some(now_ms);
            self.persist_locked(&mut guard)
                .map_err(|_| ApiError::internal())?;
        }
        Ok(already)
    }

    pub(crate) fn list_invites(&self) -> Result<Vec<InviteSummary>, ApiError> {
        let mut guard = lock_or_recover(&self.inner.db);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;
        let mut out: Vec<InviteSummary> = guard
            .invites
            .iter()
            .filter(|r| r.store_uid == self.inner.store_uid)
            .map(|r| InviteSummary {
                invite_id: r.invite_id.clone(),
                store_uid: r.store_uid.clone(),
                role: r.role.clone(),
                max_uses: r.max_uses,
                uses_count: r.uses_count,
                uses_remaining: r.max_uses.saturating_sub(r.uses_count),
                allowed_domain: r.allowed_domain.clone(),
                bound_principal: r.bound_principal.clone(),
                label: r.label.clone(),
                created_by: r.created_by.clone(),
                created_at_ms: r.created_at_ms,
                expires_at_ms: r.expires_at_ms,
                revoked_at_ms: r.revoked_at_ms,
                last_used_at_ms: r.last_used_at_ms,
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        Ok(out)
    }

    /// Atomically redeems an invite, adds the redeeming `human:<id>` to
    /// `store_members` (+ `node:human:<id>`), and issues a `store_uid`-pinned
    /// `(access_token, refresh_token)` pair.
    pub(crate) fn redeem_invite(
        &self,
        state: &AppState,
        input: RedeemInviteInput<'_>,
    ) -> Result<RedeemInviteOutput, ApiError> {
        if state.config.read_only {
            return Err(ApiError::forbidden_reason("store is read-only"));
        }
        let RedeemInviteInput {
            raw_invite,
            raw_principal,
            expected_store_uid,
            verified_email_domain,
            external_identity,
            requested_mode,
            requested_ttl_secs,
            profile,
        } = input;
        let store_meta = state.store.sync_meta().map_err(|_| ApiError::internal())?;
        let live_uid = store_meta.store_uid.as_str();
        if live_uid != self.inner.store_uid
            || expected_store_uid.is_some_and(|u| u.trim() != live_uid)
        {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }

        let clean_tok = strip_invite_fragment_prefix(raw_invite);
        let Some((tok_uid, _)) = parse_uid_bound_token(clean_tok, INVITE_TOKEN_PREFIX) else {
            return Err(ApiError::unauthorized("invalid invite token"));
        };
        if tok_uid != live_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }

        let redeeming = validate_human_member_principal("principal", raw_principal, || {
            ApiError::bad_request("invite redemption requires canonical 'human:<id>' principal")
        })?;
        let access_ttl = state
            .scoped_tokens
            .config()
            .effective_access_ttl(requested_ttl_secs)?;

        let supplied_hash = hash_domain(DOMAIN_INVITE, clean_tok.as_bytes());
        let now_ms = (self.inner.clock)();

        let mut guard = lock_or_recover(&self.inner.db);
        let _flock = self
            .reload_locked(&mut guard)
            .map_err(|_| ApiError::internal())?;

        let mut matched_idx = None;
        for (idx, rec) in guard.invites.iter().enumerate() {
            if ct_eq(rec.token_hash.as_bytes(), supplied_hash.as_bytes()) {
                matched_idx = Some(idx);
            }
        }
        let Some(idx) = matched_idx else {
            return Err(ApiError::unauthorized("unknown invite token"));
        };

        let (
            inv_id,
            inv_uid,
            inv_role_raw,
            inv_max,
            inv_uses,
            inv_dom,
            inv_bound,
            inv_by,
            inv_exp,
            inv_rev,
            inv_last_used,
        ) = {
            let r = &guard.invites[idx];
            (
                r.invite_id.clone(),
                r.store_uid.clone(),
                r.role.clone(),
                r.max_uses,
                r.uses_count,
                r.allowed_domain.clone(),
                r.bound_principal.clone(),
                r.created_by.clone(),
                r.expires_at_ms,
                r.revoked_at_ms,
                r.last_used_at_ms,
            )
        };
        if inv_uid != live_uid {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        if inv_rev.is_some() {
            return Err(ApiError::forbidden_reason("invite revoked"));
        }
        if now_ms >= inv_exp {
            return Err(ApiError::forbidden_reason("invite expired"));
        }
        if inv_uses >= inv_max {
            return Err(ApiError::conflict("invite already used"));
        }
        if let Some(ref bp) = inv_bound {
            if bp != &redeeming {
                return Err(ApiError::forbidden_reason(
                    "invite is bound to a different principal",
                ));
            }
        }
        if let Some(ref dom) = inv_dom {
            let got = verified_email_domain.map(|d| d.trim().to_ascii_lowercase());
            if got.as_deref() != Some(dom.as_str()) {
                return Err(ApiError::forbidden_reason(
                    "invite domain restriction requires matching verified identity domain",
                ));
            }
        }
        let inv_role = parse_member_role(&inv_role_raw)
            .ok_or_else(ApiError::internal)?
            .to_string();
        if inv_role == "guest" && !profile.is_empty() {
            return Err(ApiError::forbidden_reason(
                "guest callers cannot modify user profiles",
            ));
        }

        let backend = state.store.backend().as_ref();
        let has_members = store_members_is_populated(backend).map_err(|_| ApiError::internal())?;
        if !has_members && inv_role != "owner" {
            return Err(ApiError::conflict(
                "cannot redeem non-owner invite on a Store with no active owner",
            ));
        }

        // Fail closed if `redeeming` already exists in `store_members`: never mint
        // tokens for or overwrite an existing member via unauthenticated redemption.
        if let Some((_, status)) =
            lookup_store_member_row(backend, &redeeming).map_err(|_| ApiError::internal())?
        {
            if status != "active" {
                return Err(ApiError::forbidden_reason("member_revoked"));
            }
            return Err(ApiError::conflict(
                "principal is already an active store member",
            ));
        }

        // Check `agent:<id>` and `human:<id>` collisions only after verifying the
        // invite (preventing pre-auth enumeration) and before consuming a use.
        let bare_id = redeeming
            .strip_prefix("human:")
            .ok_or_else(ApiError::internal)?;
        let colliding_agent = format!("agent:{bare_id}");
        if read_live_node(backend, &colliding_agent)?.is_some() {
            return Err(ApiError::conflict(
                "principal collides with existing team agent ID",
            ));
        }
        if let Some(existing_node) = read_live_node(backend, &redeeming)? {
            if node_has_revocation_tag(&existing_node) {
                return Err(ApiError::forbidden_reason("member_revoked"));
            }
            return Err(ApiError::conflict("principal node already exists"));
        }

        // Atomically consume 1 use before committing to the Store so concurrent
        // redemptions of a single-use invite never both succeed.
        let restore_use = |db: &mut InviteDb| {
            if let Some(rec) = db
                .invites
                .iter_mut()
                .find(|r| r.invite_id == inv_id && r.store_uid == self.inner.store_uid)
            {
                rec.uses_count = inv_uses;
                rec.last_used_at_ms = inv_last_used;
            }
        };
        guard.invites[idx].uses_count = inv_uses.saturating_add(1);
        guard.invites[idx].last_used_at_ms = Some(now_ms);
        if self.persist_locked(&mut guard).is_err() {
            restore_use(&mut guard);
            return Err(ApiError::internal());
        }

        // Persist `store_members` row + `node:human:<id>` atomically.
        let members_spec = full_store_members_table_spec();
        if state.store.ensure_table_spec(&members_spec).is_err() {
            restore_use(&mut guard);
            let _ = self.persist_locked(&mut guard);
            return Err(ApiError::internal());
        }
        let (ext_iss, ext_sub) = match external_identity {
            Some((iss, sub)) => (
                SqlVal::Text(iss.to_string()),
                SqlVal::Text(sub.to_string()),
            ),
            None => (SqlVal::Null, SqlVal::Null),
        };
        let mut values = BTreeMap::new();
        values.insert("principal".into(), SqlVal::Text(redeeming.clone()));
        values.insert("external_iss".into(), ext_iss);
        values.insert("external_sub".into(), ext_sub);
        values.insert("role".into(), SqlVal::Text(inv_role.clone()));
        values.insert("status".into(), SqlVal::Text("active".into()));
        values.insert("invited_by".into(), SqlVal::Text(inv_by));
        values.insert("joined_at_ms".into(), SqlVal::Int(now_ms));
        values.insert("updated_at_ms".into(), SqlVal::Int(now_ms));

        let mut node_body = serde_json::Map::with_capacity(2 + profile.len());
        node_body.insert("principal".into(), serde_json::Value::String(redeeming.clone()));
        node_body.insert("role".into(), serde_json::Value::String(inv_role.clone()));
        for (k, v) in profile {
            node_body.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        let ops = vec![
            CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(redeeming.clone()),
                values,
                actor: redeeming.clone(),
                silent: false,
            },
            CommitOp::PutNode {
                id: Some(redeeming.clone()),
                tags: vec!["actor".into(), "human".into(), format!("role:{inv_role}")],
                owner: redeeming.clone(),
                body: serde_json::Value::Object(node_body),
            },
        ];
        // Deleted tombstones evaluate to version 0 for `NodeVersion` CAS across backends.
        let pre = vec![
            Precondition::TableVersion {
                table: "store_members".into(),
                pk: SqlVal::Text(redeeming.clone()),
                expected: 0,
            },
            Precondition::NodeVersion {
                id: colliding_agent,
                expected: 0,
            },
            Precondition::NodeVersion {
                id: redeeming.clone(),
                expected: 0,
            },
        ];

        if let Err(err) = state.store.commit_as(&Caller::store(), &pre, &ops) {
            restore_use(&mut guard);
            let _ = self.persist_locked(&mut guard);
            return Err(ApiError::from_commit_error(err));
        }
        state.invalidate_and_bump_acl();

        let mode = requested_mode.unwrap_or(TokenAccessMode::Rw);
        let pair: ScopedTokenPairOutput = state.scoped_tokens.issue_member_tokens(
            &redeeming,
            &inv_role,
            mode,
            Some(access_ttl),
        )?;
        Ok(RedeemInviteOutput {
            ok: true,
            invite_id: inv_id,
            store_uid: pair.store_uid,
            principal: pair.principal,
            role: pair.role,
            mode: pair.mode,
            token_type: pair.token_type,
            token_id: pair.token_id,
            family_id: pair.family_id,
            token_epoch: pair.token_epoch,
            access_token: pair.access_token,
            access_expires_in: pair.access_expires_in,
            access_expires_at_ms: pair.access_expires_at_ms,
            refresh_token: pair.refresh_token,
            refresh_expires_in: pair.refresh_expires_in,
            refresh_expires_at_ms: pair.refresh_expires_at_ms,
            profile: (!profile.is_empty()).then(|| profile.clone()),
        })
    }
}

pub(crate) struct RedeemInviteInput<'a> {
    pub(crate) raw_invite: &'a str,
    pub(crate) raw_principal: &'a str,
    pub(crate) expected_store_uid: Option<&'a str>,
    pub(crate) verified_email_domain: Option<&'a str>,
    pub(crate) external_identity: Option<(&'a str, &'a str)>,
    pub(crate) requested_mode: Option<TokenAccessMode>,
    pub(crate) requested_ttl_secs: Option<u64>,
    pub(crate) profile: &'a BTreeMap<String, String>,
}

fn require_invite_admin_role(
    state: &AppState,
    auth: &AuthContext,
) -> Result<(String, String), ApiError> {
    auth.require_unscoped()?;
    auth.require_write(state.config.read_only)?;
    let Principal::Human(ref human_id) = auth.identity.principal else {
        return Err(ApiError::forbidden_reason(
            "only a human Owner or Admin can manage invites",
        ));
    };
    let (role, _) = require_active_owner_or_admin(
        state.store.backend().as_ref(),
        &auth.identity,
        "invite management requires active Owner or Admin role",
        Some("invite management requires Owner or Admin scope"),
    )?;
    Ok((human_id.clone(), role))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateInviteReq {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    max_uses: Option<u32>,
    #[serde(default)]
    allowed_domain: Option<String>,
    #[serde(default, alias = "principal")]
    bound_principal: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

/// `POST /api/v1/invites` — Owner/Admin-gated single-use (or bounded-use) `#invite=` creation.
pub(crate) async fn handle_create_invite(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    payload: Result<Json<CreateInviteReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    let req = extract_json(payload)?;
    let st_clone = state.clone();
    let auth_clone = auth.clone();
    let headers_clone = headers.clone();
    let (caller_human, caller_role) = run_blocking(move || {
        resolve_checked_store_uid(&st_clone.store, &headers_clone, None)?;
        require_invite_admin_role(&st_clone, &auth_clone)
    })
    .await?;

    let target_role = req
        .role
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "member".to_string());
    if caller_role == "admin" && matches!(target_role.as_str(), "owner" | "admin") {
        return Err(ApiError::forbidden_reason(
            "admin cannot create owner or admin invites",
        ));
    }

    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let base_url = req
        .url
        .or_else(|| state.config.public_url_opt().map(str::to_string))
        .or_else(|| {
            resolve_request_origin_with(&headers, is_trusted)
                .ok()
                .map(|origin| format!("{origin}{}", state.config.base_path))
        });

    let invites = state.invites.clone();
    let out = run_blocking(move || {
        invites.create_invite(CreateInviteInput {
            role: target_role,
            ttl_secs: req.ttl_secs.unwrap_or(DEFAULT_INVITE_TTL_SECS),
            max_uses: req.max_uses.unwrap_or(1),
            allowed_domain: req.allowed_domain,
            bound_principal: req.bound_principal,
            label: req.label,
            base_url,
            created_by: caller_human,
        })
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, out))
}

/// `GET /api/v1/invites` — Owner/Admin-gated listing of scrubbed invite metadata.
pub(crate) async fn handle_list_invites(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let st_clone = state.clone();
    let auth_clone = auth.clone();
    run_blocking(move || require_invite_admin_role(&st_clone, &auth_clone)).await?;
    let invites = state.invites.clone();
    let list = run_blocking(move || invites.list_invites()).await?;
    Ok(json_no_store(
        StatusCode::OK,
        json!({ "ok": true, "invites": list }),
    ))
}

/// `DELETE /api/v1/invites/{invite_id}` — Owner/Admin-gated invite revocation.
pub(crate) async fn handle_revoke_invite(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(invite_id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let st_clone = state.clone();
    let auth_clone = auth.clone();
    let (_, caller_role) =
        run_blocking(move || require_invite_admin_role(&st_clone, &auth_clone)).await?;
    let invites = state.invites.clone();
    let id_for_log = invite_id.clone();
    let already_revoked =
        run_blocking(move || invites.revoke_invite(&invite_id, &caller_role)).await?;
    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "invite_id": id_for_log,
            "revoked": true,
            "already_revoked": already_revoked,
        }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RedeemInviteReq {
    #[serde(alias = "invite", alias = "token")]
    invite_token: String,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default)]
    store_uid: Option<String>,
    #[serde(default)]
    mode: Option<TokenAccessMode>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    profile: Option<serde_json::Value>,
}

/// `POST /api/v1/invites/redeem` — atomic single-use `#invite=` redemption
/// inserting `store_members` + `node:human:<id>` and returning `store_uid`-pinned tokens.
/// When redeemed over a `SO_PEERCRED`-verified [`TailscaleServeUnixListener`] with
/// `tailscale.identity_auth` enabled, verifies live `tailscaled` `whois` and atomically
/// pins `external_iss = "tailscale"` + `external_sub = <login_name>` on the new member row.
pub(crate) async fn handle_redeem_invite(
    State(state): State<AppState>,
    ts_peer: Option<Extension<axum::extract::ConnectInfo<crate::tailscale::TailscaleUnixPeerCred>>>,
    headers: HeaderMap,
    payload: Result<Json<RedeemInviteReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    if state.config.read_only {
        return Err(ApiError::forbidden_reason("store is read-only"));
    }
    let req = extract_json(payload)?;
    let profile = parse_optional_signup_profile(req.profile.as_ref())?;
    let ts_verified = if state.config.auth.tailscale.identity_auth {
        if let Some(Extension(axum::extract::ConnectInfo(peer_cred))) = ts_peer {
            let identity = crate::tailscale::verify_tailscale_unix_whois(
                peer_cred,
                &state.config.auth.tailscale,
                &headers,
            )
            .await?;
            let mapped =
                crate::tailscale::map_tailscale_login_to_member_principal(&identity.login_name)?;
            Some((identity.login_name, mapped))
        } else {
            None
        }
    } else {
        None
    };

    let principal = match req
        .principal
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if let Some((_, ref expected_principal)) = ts_verified {
                if raw != expected_principal.as_str() {
                    return Err(ApiError::forbidden_reason(
                        "redeeming principal does not match verified Tailscale login",
                    ));
                }
            }
            raw.to_string()
        }
        None => match ts_verified.as_ref() {
            Some((_, mapped)) => mapped.as_str().to_string(),
            None => return Err(ApiError::bad_request("principal is required")),
        },
    };
    let verified_login = ts_verified.map(|(login, _)| login);
    let verified_domain = verified_login
        .as_deref()
        .and_then(|l| l.split_once('@'))
        .map(|(_, d)| d.trim().to_ascii_lowercase())
        .filter(|d| !d.is_empty());

    let st_clone = state.clone();
    let invites = state.invites.clone();
    let out = run_blocking(move || {
        resolve_checked_store_uid(&st_clone.store, &headers, None)?;
        invites.redeem_invite(
            &st_clone,
            RedeemInviteInput {
                raw_invite: &req.invite_token,
                raw_principal: &principal,
                expected_store_uid: req.store_uid.as_deref(),
                verified_email_domain: verified_domain.as_deref(),
                external_identity: verified_login.as_deref().map(|sub| ("tailscale", sub)),
                requested_mode: req.mode,
                requested_ttl_secs: req.ttl_secs,
                profile: &profile,
            },
        )
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, out))
}

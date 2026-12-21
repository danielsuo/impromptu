//! Fail-closed workspace & local-upload attachment source (`attachments/{list,read,upload}`) for
//! `plugins/fs`.
//!
//! Declared in `plugins/fs/plugin.toml` under `[[ui.attachment_sources]]` (`id = "files"`).
//! Enforces canonical workspace-root confinement, rejects `..` traversal, symlink escapes,
//! sensitive credential files (reusing [`impromptu_shell::path_guard`] plus strict `.env*`/token
//! guards), directories/non-regular files, empty/oversize files, and non-image binary payloads.

use crate::fs::sniff_media_mime;
use crate::policy::SafeFs;
use crate::Fs;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ignore::WalkBuilder;
use impromptu_shell::path_guard::{check_credential_path, is_sensitive_entry};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Declarative source ID matching `plugins/fs/plugin.toml` `[[ui.attachment_sources]]`.
pub const ATTACHMENT_SOURCE_FILES: &str = "files";

/// Standard generic `core::rpc` method names for plugin-provided attachment sources.
pub const METHOD_ATTACHMENTS_LIST: &str = "attachments/list";
pub const METHOD_ATTACHMENTS_READ: &str = "attachments/read";
pub const METHOD_ATTACHMENTS_UPLOAD: &str = "attachments/upload";

/// Maximum attachment payload size (2 MiB, aligned with the UI blob store cap).
pub const MAX_FS_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;

const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 200;
const MAX_SEARCH_SCAN_ENTRIES: usize = 8_000;
const MAX_SEARCH_DEPTH: usize = 12;
const SEARCH_DEADLINE: Duration = Duration::from_secs(2);

/// Generic HTTP-mappable error category returned in `attachments/*` RPC outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentErrorCode {
    InvalidRequest,
    Forbidden,
    NotFound,
    TooLarge,
    UnsupportedMediaType,
    Disabled,
    Unavailable,
}

/// Fine-grained typed reason for `plugins/fs` attachment rejections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsAttachmentErrorReason {
    Disabled,
    UnknownSource,
    InvalidPath,
    PathTraversal,
    OutsideWorkspace,
    SymlinkEscape,
    SensitiveFile,
    IsDirectory,
    NotDirectory,
    NotRegularFile,
    NotFound,
    EmptyFile,
    TooLarge,
    UnsupportedBinary,
    InvalidEncoding,
    IoError,
}

/// Structured error carried inside an `ok: false` `attachments/*` RPC response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
pub struct AttachmentRpcError {
    pub code: AttachmentErrorCode,
    pub reason: FsAttachmentErrorReason,
    pub message: String,
}

impl AttachmentRpcError {
    fn new(
        code: AttachmentErrorCode,
        reason: FsAttachmentErrorReason,
        message: impl Into<String>,
    ) -> Self {
        Self { code, reason, message: message.into() }
    }

    pub fn disabled() -> Self {
        Self::new(
            AttachmentErrorCode::Disabled,
            FsAttachmentErrorReason::Disabled,
            "The filesystem attachment source is disabled.",
        )
    }

    fn unknown_source(source_id: &str) -> Self {
        Self::new(
            AttachmentErrorCode::NotFound,
            FsAttachmentErrorReason::UnknownSource,
            format!("Unknown attachment source '{source_id}'."),
        )
    }

    fn from_io(err: &std::io::Error, label: &str) -> Self {
        match err.kind() {
            ErrorKind::NotFound => Self::new(
                AttachmentErrorCode::NotFound,
                FsAttachmentErrorReason::NotFound,
                format!("'{label}' was not found."),
            ),
            ErrorKind::PermissionDenied => Self::new(
                AttachmentErrorCode::Forbidden,
                FsAttachmentErrorReason::IoError,
                format!("Permission denied reading '{label}'."),
            ),
            _ => Self::new(
                AttachmentErrorCode::Unavailable,
                FsAttachmentErrorReason::IoError,
                format!("Could not read '{label}': {err}"),
            ),
        }
    }
}

/// Kind of entry returned by `attachments/list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentItemKind {
    File,
    Dir,
}

/// Single browsable or attachable entry returned by `attachments/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
pub struct AttachmentItem {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub kind: AttachmentItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Parameters for `attachments/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, impromptu_turn::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentListParams {
    pub source_id: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Response for `attachments/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
pub struct AttachmentListResponse {
    pub ok: bool,
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    #[serde(default)]
    pub items: Vec<AttachmentItem>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AttachmentRpcError>,
}

impl AttachmentListResponse {
    fn ok(
        path: String,
        parent_path: Option<String>,
        items: Vec<AttachmentItem>,
        truncated: bool,
    ) -> Self {
        Self { ok: true, path, parent_path, items, truncated, error: None }
    }

    pub fn err(error: AttachmentRpcError) -> Self {
        Self {
            ok: false,
            path: String::new(),
            parent_path: None,
            items: Vec::new(),
            truncated: false,
            error: Some(error),
        }
    }
}

/// Parameters for `attachments/read`.
#[derive(Debug, Clone, Serialize, Deserialize, impromptu_turn::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentReadParams {
    pub source_id: String,
    pub item_id: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

/// Parameters for `attachments/upload`.
#[derive(Debug, Clone, Serialize, Deserialize, impromptu_turn::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttachmentUploadParams {
    pub source_id: String,
    pub filename: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    pub data_base64: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

/// Validated attachment bytes returned by `attachments/read` and `attachments/upload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
pub struct AttachmentPayload {
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: usize,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Response for `attachments/read` and `attachments/upload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, impromptu_turn::JsonSchema)]
pub struct AttachmentDataResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<AttachmentPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AttachmentRpcError>,
}

impl AttachmentDataResponse {
    fn ok(attachment: AttachmentPayload) -> Self {
        Self { ok: true, attachment: Some(attachment), error: None }
    }

    pub fn err(error: AttachmentRpcError) -> Self {
        Self { ok: false, attachment: None, error: Some(error) }
    }
}

/// Snapshot of runtime settings governing `plugins/fs` attachment RPCs.
#[derive(Debug, Clone)]
pub struct FsAttachmentScope {
    pub enabled: bool,
    pub root_dir: Option<PathBuf>,
    pub safe_fs: Option<SafeFs>,
    pub host_cwd: Option<PathBuf>,
}

impl FsAttachmentScope {
    pub fn from_runtime(
        enabled: bool,
        fs_base: &Fs,
        safe_fs: Option<&SafeFs>,
        host_cwd: Option<&Path>,
    ) -> Self {
        Self {
            enabled,
            root_dir: fs_base.root_dir.clone(),
            safe_fs: safe_fs.cloned(),
            host_cwd: host_cwd.map(Path::to_path_buf),
        }
    }

    pub fn for_root(root: impl Into<PathBuf>) -> Self {
        Self {
            enabled: true,
            root_dir: Some(root.into()),
            safe_fs: None,
            host_cwd: None,
        }
    }
}

struct ResolvedRoot {
    canon_root: PathBuf,
    jail_roots: Vec<PathBuf>,
}

impl ResolvedRoot {
    fn allows(&self, canon: &Path) -> bool {
        canon.starts_with(&self.canon_root)
            && (self.jail_roots.is_empty()
                || self.jail_roots.iter().any(|jr| canon.starts_with(jr)))
    }
}

fn check_source(scope: &FsAttachmentScope, source_id: &str) -> Result<(), AttachmentRpcError> {
    if !scope.enabled {
        return Err(AttachmentRpcError::disabled());
    }
    if source_id.trim() != ATTACHMENT_SOURCE_FILES {
        return Err(AttachmentRpcError::unknown_source(source_id.trim()));
    }
    Ok(())
}

fn effective_cap(requested: Option<usize>) -> usize {
    requested
        .map(|n| n.clamp(1, MAX_FS_ATTACHMENT_BYTES))
        .unwrap_or(MAX_FS_ATTACHMENT_BYTES)
}

fn format_size_limit(bytes: usize) -> String {
    if bytes.is_multiple_of(1024 * 1024) {
        format!("{} MiB", bytes / (1024 * 1024))
    } else if bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{bytes} bytes")
    }
}

fn resolve_workspace_root(scope: &FsAttachmentScope) -> Result<ResolvedRoot, AttachmentRpcError> {
    let raw_root = scope
        .root_dir
        .clone()
        .or_else(|| scope.safe_fs.as_ref().and_then(|s| s.working_dir.clone()))
        .or_else(|| scope.safe_fs.as_ref().and_then(|s| s.jail_roots.first().cloned()))
        .or_else(|| scope.host_cwd.clone())
        .or_else(|| std::env::current_dir().ok())
        .ok_or_else(|| {
            AttachmentRpcError::new(
                AttachmentErrorCode::Unavailable,
                FsAttachmentErrorReason::IoError,
                "Workspace root is unavailable.",
            )
        })?;
    let canon_root = fs::canonicalize(&raw_root).map_err(|e| {
        AttachmentRpcError::new(
            AttachmentErrorCode::Unavailable,
            FsAttachmentErrorReason::IoError,
            format!("Workspace root could not be resolved: {e}"),
        )
    })?;
    if !canon_root.is_dir() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::Unavailable,
            FsAttachmentErrorReason::NotDirectory,
            "Workspace root is not a directory.",
        ));
    }
    let mut jail_roots = Vec::new();
    if let Some(sf) = scope.safe_fs.as_ref() {
        if !sf.jail_roots.is_empty() {
            for jr in &sf.jail_roots {
                if let Ok(c) = fs::canonicalize(jr) {
                    jail_roots.push(c);
                }
            }
            if jail_roots.is_empty() || !jail_roots.iter().any(|jr| canon_root.starts_with(jr)) {
                return Err(AttachmentRpcError::new(
                    AttachmentErrorCode::Forbidden,
                    FsAttachmentErrorReason::OutsideWorkspace,
                    "Workspace root is outside the configured allowed roots.",
                ));
            }
        }
    }
    Ok(ResolvedRoot { canon_root, jail_roots })
}

fn is_extra_sensitive_component(name: &str) -> bool {
    let lc = name.trim().to_ascii_lowercase();
    if lc.is_empty() {
        return false;
    }
    if lc == ".git"
        || lc == ".env"
        || lc == ".envrc"
        || lc.starts_with(".env.")
        || lc.starts_with(".env_")
        || lc.starts_with(".env-")
    {
        return true;
    }
    if matches!(
        lc.as_str(),
        "token"
            | ".token"
            | "token.txt"
            | "token.json"
            | "tokens"
            | ".tokens"
            | "tokens.txt"
            | "access_token"
            | "refresh_token"
            | "api_token"
            | "api_key"
            | "secret"
            | ".secret"
            | "secret.txt"
            | "secrets"
            | "secrets.txt"
            | ".htpasswd"
            | ".pgpass"
    ) {
        return true;
    }
    lc.ends_with(".token")
        || lc.ends_with(".tokens")
        || lc.ends_with(".secret")
        || lc.ends_with(".secrets")
}

fn has_extra_sensitive_component(rel: &Path) -> bool {
    rel.components().any(|c| match c {
        Component::Normal(os) => is_extra_sensitive_component(&os.to_string_lossy()),
        _ => false,
    })
}

fn sensitive_err(label: &str) -> AttachmentRpcError {
    AttachmentRpcError::new(
        AttachmentErrorCode::Forbidden,
        FsAttachmentErrorReason::SensitiveFile,
        format!("Cannot attach '{label}': sensitive or credential files are blocked."),
    )
}

fn check_not_sensitive(
    raw_label: &str,
    rel_or_name: &Path,
    full: Option<&Path>,
    root: Option<&Path>,
) -> Result<(), AttachmentRpcError> {
    if has_extra_sensitive_component(rel_or_name) {
        return Err(sensitive_err(raw_label));
    }
    let resolved = full.unwrap_or(rel_or_name);
    if check_credential_path(raw_label, resolved, root).is_err() {
        return Err(sensitive_err(raw_label));
    }
    if let Some(f) = full {
        if is_sensitive_entry(f) {
            return Err(sensitive_err(raw_label));
        }
    }
    Ok(())
}

fn check_raw_path_syntax(raw: &str) -> Result<(), AttachmentRpcError> {
    if raw.is_empty() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::InvalidPath,
            "File path must not be empty.",
        ));
    }
    if raw.contains('\0') {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::InvalidPath,
            "File path contains invalid NUL bytes.",
        ));
    }
    if raw.contains('\\') {
        let reason = if raw.contains("..") {
            FsAttachmentErrorReason::PathTraversal
        } else {
            FsAttachmentErrorReason::InvalidPath
        };
        let code = if reason == FsAttachmentErrorReason::PathTraversal {
            AttachmentErrorCode::Forbidden
        } else {
            AttachmentErrorCode::InvalidRequest
        };
        return Err(AttachmentRpcError::new(
            code,
            reason,
            "File path must use forward slashes without traversal segments.",
        ));
    }
    if raw == "~" || raw.starts_with("~/") {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::Forbidden,
            FsAttachmentErrorReason::OutsideWorkspace,
            "Home-directory paths outside the workspace root are not allowed.",
        ));
    }
    for comp in Path::new(raw).components() {
        match comp {
            Component::ParentDir | Component::Prefix(_) => {
                return Err(AttachmentRpcError::new(
                    AttachmentErrorCode::Forbidden,
                    FsAttachmentErrorReason::PathTraversal,
                    "Path traversal ('..') is not allowed.",
                ));
            }
            Component::RootDir | Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

fn has_symlink_under(canon_root: &Path, candidate: &Path) -> bool {
    let Ok(rel) = candidate.strip_prefix(canon_root) else {
        return false;
    };
    let mut cur = canon_root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            if let Ok(meta) = fs::symlink_metadata(&cur) {
                if meta.file_type().is_symlink() {
                    return true;
                }
            } else {
                break;
            }
        }
    }
    false
}

fn rel_to_slash(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn parent_rel_path(rel: &str) -> Option<String> {
    if rel.is_empty() {
        return None;
    }
    match rel.rsplit_once('/') {
        Some((parent, _)) => Some(parent.to_string()),
        None => Some(String::new()),
    }
}

fn resolve_confined_path(
    root: &ResolvedRoot,
    raw: &str,
) -> Result<(PathBuf, String), AttachmentRpcError> {
    let trimmed = raw.trim();
    check_raw_path_syntax(trimmed)?;
    let raw_path = Path::new(trimmed);
    let is_abs = raw_path.is_absolute();
    let candidate = if is_abs {
        raw_path.to_path_buf()
    } else {
        root.canon_root.join(raw_path)
    };

    if is_abs && !candidate.starts_with(&root.canon_root) {
        // Allow platform alias prefixes (e.g. symlinked parent of workspace root) only if the
        // canonical target genuinely lands inside the workspace root; never leak outside existence.
        match fs::canonicalize(&candidate) {
            Ok(c) if root.allows(&c) => {}
            _ => {
                return Err(AttachmentRpcError::new(
                    AttachmentErrorCode::Forbidden,
                    FsAttachmentErrorReason::OutsideWorkspace,
                    "Absolute paths outside the workspace root are not allowed.",
                ));
            }
        }
    }

    let lexical_rel = candidate
        .strip_prefix(&root.canon_root)
        .unwrap_or(raw_path);
    let label = if is_abs {
        rel_to_slash(lexical_rel)
    } else {
        trimmed.to_string()
    };
    let display_label = if label.is_empty() { trimmed } else { label.as_str() };
    check_not_sensitive(display_label, lexical_rel, Some(&candidate), Some(&root.canon_root))?;

    let saw_symlink = has_symlink_under(&root.canon_root, &candidate);
    let sym_meta = fs::symlink_metadata(&candidate).map_err(|e| {
        if saw_symlink && e.kind() == ErrorKind::NotFound {
            AttachmentRpcError::new(
                AttachmentErrorCode::Forbidden,
                FsAttachmentErrorReason::SymlinkEscape,
                format!("Cannot attach '{display_label}': symlink target is outside the workspace or missing."),
            )
        } else {
            AttachmentRpcError::from_io(&e, display_label)
        }
    })?;
    let is_symlink = saw_symlink || sym_meta.file_type().is_symlink();

    let canon = match fs::canonicalize(&candidate) {
        Ok(c) => c,
        Err(e) if is_symlink && e.kind() == ErrorKind::NotFound => {
            if let Ok(target) = fs::read_link(&candidate) {
                let joined = if target.is_absolute() {
                    target
                } else {
                    candidate.parent().unwrap_or(&root.canon_root).join(target)
                };
                if !joined.starts_with(&root.canon_root)
                    || joined.components().any(|c| matches!(c, Component::ParentDir))
                {
                    return Err(AttachmentRpcError::new(
                        AttachmentErrorCode::Forbidden,
                        FsAttachmentErrorReason::SymlinkEscape,
                        format!("Cannot attach '{display_label}': symlink escapes the workspace root."),
                    ));
                }
            }
            return Err(AttachmentRpcError::from_io(&e, display_label));
        }
        Err(e) => return Err(AttachmentRpcError::from_io(&e, display_label)),
    };

    if !root.allows(&canon) {
        let (reason, msg) = if is_symlink {
            (
                FsAttachmentErrorReason::SymlinkEscape,
                format!("Cannot attach '{display_label}': symlink escapes the workspace root."),
            )
        } else {
            (
                FsAttachmentErrorReason::OutsideWorkspace,
                format!("Cannot attach '{display_label}': path is outside the workspace root."),
            )
        };
        return Err(AttachmentRpcError::new(AttachmentErrorCode::Forbidden, reason, msg));
    }

    let canon_rel = canon.strip_prefix(&root.canon_root).map_err(|_| {
        AttachmentRpcError::new(
            AttachmentErrorCode::Forbidden,
            FsAttachmentErrorReason::OutsideWorkspace,
            "Path is outside the workspace root.",
        )
    })?;
    let rel_str = rel_to_slash(canon_rel);
    if !rel_str.is_empty() {
        check_not_sensitive(&rel_str, canon_rel, Some(&canon), Some(&root.canon_root))?;
    }
    Ok((canon, rel_str))
}

fn is_safe_raster_image(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
}

fn infer_text_mime(filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("json" | "jsonl") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("csv") => "text/csv",
        Some("tsv") => "text/tab-separated-values",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs" | "cjs" | "jsx") => "text/javascript",
        Some("ts" | "mts" | "cts" | "tsx") => "text/typescript",
        Some("xml" | "svg") => "application/xml",
        Some("rs") => "text/x-rust",
        Some("py") => "text/x-python",
        Some("sh" | "bash" | "zsh") => "text/x-shellscript",
        Some("sql") => "application/sql",
        _ => "text/plain",
    }
}

fn infer_list_mime_hint(filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => infer_text_mime(filename),
    }
}

fn classify_and_validate_bytes(
    filename: &str,
    bytes: &[u8],
) -> Result<String, AttachmentRpcError> {
    if bytes.is_empty() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::EmptyFile,
            format!("Cannot attach '{filename}': file is empty."),
        ));
    }
    if let Some(mime) = sniff_media_mime(bytes) {
        if is_safe_raster_image(mime) {
            return Ok(mime.to_string());
        }
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::UnsupportedMediaType,
            FsAttachmentErrorReason::UnsupportedBinary,
            format!("Cannot attach '{filename}': binary format ({mime}) is not supported."),
        ));
    }
    if bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::UnsupportedMediaType,
            FsAttachmentErrorReason::UnsupportedBinary,
            format!(
                "Cannot attach '{filename}': binary files are not supported (attach UTF-8 text or PNG/JPEG/GIF/WebP images)."
            ),
        ));
    }
    Ok(infer_text_mime(filename).to_string())
}

fn inspect_list_entry(
    root: &ResolvedRoot,
    entry_path: &Path,
    file_type: fs::FileType,
    show_subtitle: bool,
) -> Option<AttachmentItem> {
    let rel = entry_path.strip_prefix(&root.canon_root).ok()?;
    let rel_str = rel_to_slash(rel);
    if rel_str.is_empty() {
        return None;
    }
    let name = entry_path.file_name()?.to_string_lossy().into_owned();
    if check_not_sensitive(&rel_str, rel, Some(entry_path), Some(&root.canon_root)).is_err() {
        return None;
    }
    let (kind, size_bytes) = if file_type.is_symlink() {
        let canon = fs::canonicalize(entry_path).ok()?;
        if !root.allows(&canon) {
            return None;
        }
        let canon_rel = canon.strip_prefix(&root.canon_root).ok()?;
        let canon_rel_str = rel_to_slash(canon_rel);
        if check_not_sensitive(&canon_rel_str, canon_rel, Some(&canon), Some(&root.canon_root))
            .is_err()
        {
            return None;
        }
        let meta = fs::metadata(&canon).ok()?;
        if meta.is_dir() {
            (AttachmentItemKind::Dir, None)
        } else if meta.is_file() {
            (AttachmentItemKind::File, Some(meta.len()))
        } else {
            return None;
        }
    } else if file_type.is_dir() {
        (AttachmentItemKind::Dir, None)
    } else if file_type.is_file() {
        let size = fs::symlink_metadata(entry_path).ok().map(|m| m.len());
        (AttachmentItemKind::File, size)
    } else {
        return None;
    };
    let subtitle = if show_subtitle && rel_str != name {
        Some(rel_str.clone())
    } else {
        None
    };
    let mime_type = (kind == AttachmentItemKind::File).then(|| infer_list_mime_hint(&name).into());
    Some(AttachmentItem {
        id: rel_str,
        label: name,
        subtitle,
        kind,
        size_bytes,
        mime_type,
    })
}

fn list_directory(
    root: &ResolvedRoot,
    base_dir: &Path,
    rel_base: &str,
    limit: usize,
) -> Result<(Vec<AttachmentItem>, bool), AttachmentRpcError> {
    let rd = fs::read_dir(base_dir).map_err(|e| {
        AttachmentRpcError::from_io(&e, if rel_base.is_empty() { "." } else { rel_base })
    })?;
    let mut items = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if let Some(item) = inspect_list_entry(root, &entry.path(), ft, false) {
            items.push(item);
        }
    }
    items.sort_by(|a, b| {
        let rank_a = u8::from(a.kind != AttachmentItemKind::Dir);
        let rank_b = u8::from(b.kind != AttachmentItemKind::Dir);
        rank_a
            .cmp(&rank_b)
            .then_with(|| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()))
            .then_with(|| a.label.cmp(&b.label))
    });
    let truncated = items.len() > limit;
    items.truncate(limit);
    Ok((items, truncated))
}

fn search_workspace(
    root: &ResolvedRoot,
    base_dir: &Path,
    query: &str,
    limit: usize,
) -> (Vec<AttachmentItem>, bool) {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return (Vec::new(), false);
    }
    let query_lc = query.to_ascii_lowercase();
    let canon_root_filter = root.canon_root.clone();
    let mut wb = WalkBuilder::new(base_dir);
    wb.hidden(false)
        .follow_links(false)
        .max_depth(Some(MAX_SEARCH_DEPTH))
        .require_git(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .ignore(true)
        .parents(false);
    if base_dir != root.canon_root {
        let root_gi = root.canon_root.join(".gitignore");
        if root_gi.is_file() {
            let _ = wb.add_ignore(root_gi);
        }
    }
    let walker = wb
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().is_some_and(|t| t.is_dir())
                && crate::fs::SKIP_DIRS.contains(&name.as_ref())
            {
                return false;
            }
            if is_extra_sensitive_component(&name) {
                return false;
            }
            let path = entry.path();
            let rel = path.strip_prefix(&canon_root_filter).unwrap_or(path);
            !has_extra_sensitive_component(rel) && !is_sensitive_entry(path)
        })
        .build();

    let deadline = Instant::now() + SEARCH_DEADLINE;
    let mut scanned = 0usize;
    let mut truncated = false;
    let mut scored: Vec<(u8, usize, AttachmentItem)> = Vec::new();

    for entry in walker {
        scanned += 1;
        if scanned > MAX_SEARCH_SCAN_ENTRIES
            || (scanned.is_multiple_of(128) && Instant::now() >= deadline)
        {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let Some(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&root.canon_root) else {
            continue;
        };
        let rel_str = rel_to_slash(rel);
        let rel_lc = rel_str.to_ascii_lowercase();
        if !tokens.iter().all(|tok| rel_lc.contains(tok)) {
            continue;
        }
        let Some(item) = inspect_list_entry(root, entry.path(), ft, true) else {
            continue;
        };
        if item.kind != AttachmentItemKind::File {
            continue;
        }
        let name_lc = item.label.to_ascii_lowercase();
        let rank = if name_lc == query_lc {
            0
        } else if name_lc.starts_with(&query_lc) {
            1
        } else if name_lc.contains(&query_lc) {
            2
        } else {
            3
        };
        scored.push((rank, item.id.len(), item));
    }

    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.id.to_ascii_lowercase().cmp(&b.2.id.to_ascii_lowercase()))
            .then_with(|| a.2.id.cmp(&b.2.id))
    });
    if scored.len() > limit {
        truncated = true;
        scored.truncate(limit);
    }
    (scored.into_iter().map(|(_, _, item)| item).collect(), truncated)
}

/// Lists or searches workspace files inside `scope`.
pub fn list_attachments(
    scope: &FsAttachmentScope,
    params: &AttachmentListParams,
) -> AttachmentListResponse {
    match list_attachments_inner(scope, params) {
        Ok(resp) => resp,
        Err(err) => AttachmentListResponse::err(err),
    }
}

fn list_attachments_inner(
    scope: &FsAttachmentScope,
    params: &AttachmentListParams,
) -> Result<AttachmentListResponse, AttachmentRpcError> {
    check_source(scope, &params.source_id)?;
    let root = resolve_workspace_root(scope)?;
    let limit = params
        .limit
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);
    let raw_path = params.path.as_deref().map(str::trim).unwrap_or("");
    let (base_dir, rel_base) = if raw_path.is_empty() || raw_path == "." {
        (root.canon_root.clone(), String::new())
    } else {
        resolve_confined_path(&root, raw_path)?
    };
    if !base_dir.is_dir() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::NotDirectory,
            format!("'{rel_base}' is not a directory."),
        ));
    }
    let query = params.query.as_deref().map(str::trim).unwrap_or("");
    let (items, truncated) = if query.is_empty() {
        list_directory(&root, &base_dir, &rel_base, limit)?
    } else {
        search_workspace(&root, &base_dir, query, limit)
    };
    let parent_path = parent_rel_path(&rel_base);
    Ok(AttachmentListResponse::ok(rel_base, parent_path, items, truncated))
}

/// Reads and validates a single workspace file inside `scope`.
pub fn read_attachment(
    scope: &FsAttachmentScope,
    params: &AttachmentReadParams,
) -> AttachmentDataResponse {
    match read_attachment_inner(scope, params) {
        Ok(payload) => AttachmentDataResponse::ok(payload),
        Err(err) => AttachmentDataResponse::err(err),
    }
}

fn read_attachment_inner(
    scope: &FsAttachmentScope,
    params: &AttachmentReadParams,
) -> Result<AttachmentPayload, AttachmentRpcError> {
    check_source(scope, &params.source_id)?;
    let root = resolve_workspace_root(scope)?;
    let cap = effective_cap(params.max_bytes);
    let (canon, rel_str) = resolve_confined_path(&root, &params.item_id)?;
    let display = if rel_str.is_empty() { "." } else { rel_str.as_str() };

    let meta = fs::symlink_metadata(&canon).map_err(|e| AttachmentRpcError::from_io(&e, display))?;
    if meta.is_dir() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::IsDirectory,
            format!("Cannot attach '{display}': directories cannot be attached."),
        ));
    }
    if !meta.file_type().is_file() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::NotRegularFile,
            format!("Cannot attach '{display}': only regular files can be attached."),
        ));
    }
    if meta.len() > cap as u64 {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::TooLarge,
            FsAttachmentErrorReason::TooLarge,
            format!("Cannot attach '{display}': file exceeds {} limit.", format_size_limit(cap)),
        ));
    }
    if meta.len() == 0 {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::EmptyFile,
            format!("Cannot attach '{display}': file is empty."),
        ));
    }

    let file = File::open(&canon).map_err(|e| AttachmentRpcError::from_io(&e, display))?;
    let fmeta = file.metadata().map_err(|e| AttachmentRpcError::from_io(&e, display))?;
    if !fmeta.file_type().is_file() {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::NotRegularFile,
            format!("Cannot attach '{display}': only regular files can be attached."),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (fmeta.dev(), fmeta.ino()) {
            return Err(AttachmentRpcError::new(
                AttachmentErrorCode::Forbidden,
                FsAttachmentErrorReason::SymlinkEscape,
                format!("Cannot attach '{display}': file changed while verifying workspace boundary."),
            ));
        }
    }
    if fmeta.len() > cap as u64 {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::TooLarge,
            FsAttachmentErrorReason::TooLarge,
            format!("Cannot attach '{display}': file exceeds {} limit.", format_size_limit(cap)),
        ));
    }

    let mut buf = Vec::with_capacity(fmeta.len().min(cap as u64) as usize);
    file.take((cap as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|e| AttachmentRpcError::from_io(&e, display))?;
    if buf.len() > cap {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::TooLarge,
            FsAttachmentErrorReason::TooLarge,
            format!("Cannot attach '{display}': file exceeds {} limit.", format_size_limit(cap)),
        ));
    }

    let filename = canon
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            AttachmentRpcError::new(
                AttachmentErrorCode::InvalidRequest,
                FsAttachmentErrorReason::InvalidPath,
                "File has no valid name.",
            )
        })?;
    let mime_type = classify_and_validate_bytes(&filename, &buf)?;
    let size_bytes = buf.len();
    Ok(AttachmentPayload {
        filename,
        mime_type,
        size_bytes,
        data_base64: B64.encode(&buf),
        path: Some(rel_str),
    })
}

/// Validates and normalizes a browser-uploaded local file using the same credential, size, and
/// binary/MIME rules as workspace file reads.
pub fn upload_attachment(
    scope: &FsAttachmentScope,
    params: &AttachmentUploadParams,
) -> AttachmentDataResponse {
    match upload_attachment_inner(scope, params) {
        Ok(payload) => AttachmentDataResponse::ok(payload),
        Err(err) => AttachmentDataResponse::err(err),
    }
}

fn upload_attachment_inner(
    scope: &FsAttachmentScope,
    params: &AttachmentUploadParams,
) -> Result<AttachmentPayload, AttachmentRpcError> {
    check_source(scope, &params.source_id)?;
    let cap = effective_cap(params.max_bytes);
    let filename = params.filename.trim();
    if filename.is_empty() || filename == "." || filename.contains('\0') {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::InvalidPath,
            "Uploaded file must have a valid filename.",
        ));
    }
    if filename == ".." || filename.contains('/') || filename.contains('\\') {
        let is_trav = filename == ".." || filename.contains("..");
        return Err(AttachmentRpcError::new(
            if is_trav {
                AttachmentErrorCode::Forbidden
            } else {
                AttachmentErrorCode::InvalidRequest
            },
            if is_trav {
                FsAttachmentErrorReason::PathTraversal
            } else {
                FsAttachmentErrorReason::InvalidPath
            },
            "Uploaded filename must not contain path separators or traversal segments.",
        ));
    }
    check_not_sensitive(filename, Path::new(filename), None, None)?;

    let max_b64_len = cap.div_ceil(3).saturating_mul(4);
    if params.data_base64.len() > max_b64_len {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::TooLarge,
            FsAttachmentErrorReason::TooLarge,
            format!("Cannot attach '{filename}': file exceeds {} limit.", format_size_limit(cap)),
        ));
    }
    let bytes = B64.decode(params.data_base64.as_bytes()).map_err(|_| {
        AttachmentRpcError::new(
            AttachmentErrorCode::InvalidRequest,
            FsAttachmentErrorReason::InvalidEncoding,
            "Uploaded attachment payload is not valid base64.",
        )
    })?;
    if bytes.len() > cap {
        return Err(AttachmentRpcError::new(
            AttachmentErrorCode::TooLarge,
            FsAttachmentErrorReason::TooLarge,
            format!("Cannot attach '{filename}': file exceeds {} limit.", format_size_limit(cap)),
        ));
    }
    let mime_type = classify_and_validate_bytes(filename, &bytes)?;
    Ok(AttachmentPayload {
        filename: filename.to_string(),
        mime_type,
        size_bytes: bytes.len(),
        data_base64: B64.encode(&bytes),
        path: None,
    })
}

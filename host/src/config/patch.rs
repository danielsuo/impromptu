//! Comment-preserving sparse `toml_edit::DocumentMut` patcher (`patch_user_config_toml`),
//! SHA-256 optimistic concurrency CAS, atomic `0600` writer, and AST-level TOML redaction.

use super::redact::{redact_secrets, REDACTED, REDACTED_PEM};
use super::resolve::fold_lex_path;
use super::settings::{
    canonical_value_eq, format_setting_segment, is_plugin_host_policy_key, is_secret_setting_key,
    join_setting_path, ConfigProvenance, ResolvedSettingTarget, SettingControlKind,
    SettingFieldSpec, SettingsCatalog,
};
use super::{reject_legacy_plugin_config_keys, state_dir, write_file_atomic_mode};
use crate::plugin::{validate_plugins_group_entries, RESERVED_PLUGINS_TABLE_KEYS};
use crate::rpc::validate_json_schema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use toml_edit::{Array, Decor, DocumentMut, Formatted, InlineTable, Item, Table, Value as TomlVal};

/// SHA-256 hex digest of an empty (`0`-byte / not-yet-created) `config.toml`.
pub const EMPTY_CONFIG_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Maximum atomic operations permitted in a single `SettingsPatchRequest` (§3.3).
pub const MAX_SETTINGS_PATCH_OPS: usize = 64;

/// Maximum byte length of a single secret value.
pub const MAX_SECRET_VALUE_BYTES: usize = 4096;

/// Maximum byte size of `user config.toml` handled by the settings patcher.
pub const MAX_USER_CONFIG_BYTES: usize = 256 * 1024;

const MAX_SYMLINK_HOPS: usize = 16;

/// Canonical machine-readable error codes returned by settings validation and patching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingsErrorCode {
    #[serde(rename = "E_CONFIG_CHANGED")]
    ConfigChanged,
    #[serde(rename = "E_CONFIG_READ_ONLY")]
    ConfigReadOnly,
    #[serde(rename = "E_TOML_SYNTAX")]
    TomlSyntax,
    #[serde(rename = "E_SETTING_LOCKED")]
    SettingLocked,
    #[serde(rename = "E_SETTING_UNKNOWN")]
    SettingUnknown,
    #[serde(rename = "E_SETTING_INVALID")]
    SettingInvalid,
    #[serde(rename = "E_REDACTED_PLACEHOLDER")]
    RedactedPlaceholder,
    #[serde(rename = "E_FORBIDDEN")]
    Forbidden,
}

impl SettingsErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConfigChanged => "E_CONFIG_CHANGED",
            Self::ConfigReadOnly => "E_CONFIG_READ_ONLY",
            Self::TomlSyntax => "E_TOML_SYNTAX",
            Self::SettingLocked => "E_SETTING_LOCKED",
            Self::SettingUnknown => "E_SETTING_UNKNOWN",
            Self::SettingInvalid => "E_SETTING_INVALID",
            Self::RedactedPlaceholder => "E_REDACTED_PLACEHOLDER",
            Self::Forbidden => "E_FORBIDDEN",
        }
    }

    pub const fn is_conflict(self) -> bool {
        matches!(self, Self::ConfigChanged | Self::SettingLocked)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingDiagnostic {
    pub path: String,
    pub code: SettingsErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
}

impl SettingDiagnostic {
    pub fn new(path: impl Into<String>, code: SettingsErrorCode, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            code,
            message: redact_secrets(&message.into()),
            line: None,
            column: None,
            lock_reason: None,
        }
    }

    pub fn locked(path: impl Into<String>, lock_reason: impl Into<String>) -> Self {
        let reason = redact_secrets(&lock_reason.into());
        let p = path.into();
        Self {
            message: format!("setting '{p}' is locked ({reason})"),
            path: p,
            code: SettingsErrorCode::SettingLocked,
            line: None,
            column: None,
            lock_reason: Some(reason),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsPatchError {
    pub code: SettingsErrorCode,
    pub message: String,
    pub diagnostics: Vec<SettingDiagnostic>,
    pub current_base_hash: Option<String>,
}

impl SettingsPatchError {
    pub fn single(diag: SettingDiagnostic) -> Self {
        Self {
            code: diag.code,
            message: diag.message.clone(),
            diagnostics: vec![diag],
            current_base_hash: None,
        }
    }

    pub fn from_diagnostics(diagnostics: Vec<SettingDiagnostic>) -> Self {
        // Priority: Forbidden > SettingLocked > ConfigReadOnly > RedactedPlaceholder > SettingUnknown > SettingInvalid.
        let priority = |c: SettingsErrorCode| -> u8 {
            match c {
                SettingsErrorCode::Forbidden => 0,
                SettingsErrorCode::ConfigChanged => 1,
                SettingsErrorCode::SettingLocked => 2,
                SettingsErrorCode::ConfigReadOnly => 3,
                SettingsErrorCode::TomlSyntax => 4,
                SettingsErrorCode::RedactedPlaceholder => 5,
                SettingsErrorCode::SettingUnknown => 6,
                SettingsErrorCode::SettingInvalid => 7,
            }
        };
        let primary = diagnostics
            .iter()
            .min_by_key(|d| priority(d.code))
            .cloned()
            .unwrap_or_else(|| {
                SettingDiagnostic::new("", SettingsErrorCode::SettingInvalid, "invalid settings patch")
            });
        Self {
            code: primary.code,
            message: primary.message,
            diagnostics,
            current_base_hash: None,
        }
    }

    pub fn config_changed(current_base_hash: String) -> Self {
        Self {
            code: SettingsErrorCode::ConfigChanged,
            message: "config.toml changed on disk since baseHash was read; reload and retry".into(),
            diagnostics: Vec::new(),
            current_base_hash: Some(current_base_hash),
        }
    }

    pub fn read_only(message: impl Into<String>) -> Self {
        let msg = redact_secrets(&message.into());
        Self {
            code: SettingsErrorCode::ConfigReadOnly,
            message: msg,
            diagnostics: Vec::new(),
            current_base_hash: None,
        }
    }

    pub fn forbidden(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self::single(SettingDiagnostic::new(
            path,
            SettingsErrorCode::Forbidden,
            message,
        ))
    }

    pub fn syntax(raw: &str, err: &toml_edit::TomlError) -> Self {
        let (line, column) = match err.span() {
            Some(span) => {
                let mut idx = span.start.min(raw.len());
                while idx > 0 && !raw.is_char_boundary(idx) {
                    idx -= 1;
                }
                let prefix = &raw[..idx];
                let l = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
                let last_nl = prefix.rfind('\n').map_or(0, |p| p + 1);
                let c = prefix[last_nl..].chars().count() + 1;
                (Some(l), Some(c))
            }
            None => (None, None),
        };
        let loc = match (line, column) {
            (Some(l), Some(c)) => format!(" at line {l}, column {c}"),
            _ => String::new(),
        };
        let detail = err.message().trim();
        let msg = if detail.is_empty() {
            format!("user config.toml has a TOML syntax error{loc}")
        } else {
            redact_secrets(&format!(
                "user config.toml has a TOML syntax error{loc}: {detail}"
            ))
        };
        let diag = SettingDiagnostic {
            path: String::new(),
            code: SettingsErrorCode::TomlSyntax,
            message: msg.clone(),
            line,
            column,
            lock_reason: None,
        };
        Self {
            code: SettingsErrorCode::TomlSyntax,
            message: msg,
            diagnostics: vec![diag],
            current_base_hash: None,
        }
    }
}

impl std::fmt::Display for SettingsPatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for SettingsPatchError {}

/// Single atomic operation inside [`SettingsPatchRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SettingsPatchOp {
    Set { path: String, value: Value },
    Unset { path: String },
}

impl SettingsPatchOp {
    pub fn path(&self) -> &str {
        match self {
            Self::Set { path, .. } | Self::Unset { path } => path,
        }
    }
}

/// Wire payload for `PATCH /api/settings` and [`patch_user_config_toml`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatchRequest {
    #[serde(default)]
    pub client_op_id: Option<String>,
    pub base_hash: String,
    pub ops: Vec<SettingsPatchOp>,
    #[serde(default)]
    pub validate_only: bool,
}

/// Successful outcome of [`patch_user_config_toml`].
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsPatchOutcome {
    pub base_hash: String,
    pub exists: bool,
    pub wrote: bool,
    pub changed_paths: Vec<String>,
    pub hot_reload_needed: bool,
    pub candidate_user_config: Value,
}

/// Cross-field validator invoked on the merged candidate user config before writing.
pub type MergedConfigValidator<'a> = &'a (dyn Fn(&Value) -> Result<(), SettingDiagnostic> + Sync);

/// Optional validation/policy hooks for [`patch_user_config_toml`].
#[derive(Default)]
pub struct PatchOptions<'a> {
    /// Additional bundle-default paths that MUST never be mutated.
    pub protected_paths: &'a [PathBuf],
    /// When `false`, secret writes/clears are rejected with `E_FORBIDDEN` (e.g. WebMCP/agent caller).
    pub allow_secret_writes: bool,
    /// Optional caller-supplied cross-field validator run on the merged candidate config
    /// (for example `ui`'s `validate_combined_config` + `validate_shortcuts`).
    pub validate_merged: Option<MergedConfigValidator<'a>>,
}

impl<'a> PatchOptions<'a> {
    pub fn human_default() -> Self {
        Self {
            protected_paths: &[],
            allow_secret_writes: true,
            validate_merged: None,
        }
    }
}

/// Raw on-disk state of `user_config_path` (following symlinks without replacing them).
#[derive(Debug, Clone)]
pub struct RawUserConfigFile {
    pub resolved_path: PathBuf,
    pub exists: bool,
    pub writable: bool,
    pub raw: String,
    pub base_hash: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Normalizes `path` for physical identity comparison even when the final file or intermediate
/// directories do not exist yet: canonicalizes the deepest existing ancestor and appends the
/// remaining lexically folded components (resolving `..` and `.`).
fn normalize_physical_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let abs = fold_lex_path(path, None).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = abs.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut rebuilt = canon_parent;
            for seg in tail.into_iter().rev() {
                rebuilt.push(seg);
            }
            return fold_lex_path(&rebuilt, None).unwrap_or(rebuilt);
        }
        cur = parent;
    }
    abs
}

fn path_lock(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = normalize_physical_path(path);
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Follows symlinks on `path` (even when the final target does not exist yet), returning
/// the underlying regular-file path so atomic rename replaces the target without clobbering
/// a dotfile symlink.
pub fn resolve_symlink_target(path: &Path) -> Result<PathBuf, String> {
    let mut cur = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&cur)
                    .map_err(|e| format!("failed to read symlink {}: {e}", cur.display()))?;
                cur = if link.is_absolute() {
                    link
                } else {
                    cur.parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link)
                };
            }
            Ok(_) => return Ok(cur),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(cur),
            Err(e) => {
                return Err(format!(
                    "failed to stat config path {}: {e}",
                    cur.display()
                ));
            }
        }
    }
    Err(format!(
        "too many symlink levels resolving {}",
        path.display()
    ))
}

/// Returns `true` when `path` is an auto-generated `*.default.toml` bundle default under `state_dir()`
/// (or matches an explicitly protected bundle-default path).
pub fn is_bundle_default_config_path(path: &Path, extra_protected: &[PathBuf]) -> bool {
    let fname_is_default = |p: &Path| {
        p.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".default.toml"))
    };
    let sd_norm = normalize_physical_path(&state_dir());
    let protected_norm: Vec<PathBuf> = extra_protected
        .iter()
        .map(|p| normalize_physical_path(p))
        .collect();
    for candidate in [Some(path.to_path_buf()), resolve_symlink_target(path).ok()]
        .into_iter()
        .flatten()
    {
        let cand_norm = normalize_physical_path(&candidate);
        if fname_is_default(&cand_norm) && cand_norm.starts_with(&sd_norm) {
            return true;
        }
        if protected_norm.iter().any(|p| p == &cand_norm) {
            return true;
        }
    }
    false
}

/// Returns `true` when `user_config_path` (or its nearest existing ancestor directory when not
/// yet created) permits atomic temp-file write + rename and is not a protected bundle default.
pub fn is_user_config_writable(path: &Path, protected_paths: &[PathBuf]) -> bool {
    if is_bundle_default_config_path(path, protected_paths) {
        return false;
    }
    let Ok(resolved) = resolve_symlink_target(path) else {
        return false;
    };
    // Only TOML user config files are writable via sparse `toml_edit`.
    if let Some(ext) = resolved.extension().and_then(|s| s.to_str()) {
        if !ext.eq_ignore_ascii_case("toml") {
            return false;
        }
    }
    match std::fs::metadata(&resolved) {
        Ok(meta) => {
            if !meta.is_file() || meta.permissions().readonly() {
                return false;
            }
            #[cfg(unix)]
            {
                use nix::unistd::{access, AccessFlags};
                use std::os::unix::fs::PermissionsExt;
                if (meta.permissions().mode() & 0o222) == 0 {
                    return false;
                }
                if access(&resolved, AccessFlags::W_OK).is_err() {
                    return false;
                }
            }
            let parent = normalized_parent(&resolved);
            dir_allows_write(&parent)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let mut cur = normalized_parent(&resolved);
            loop {
                match std::fs::metadata(&cur) {
                    Ok(meta) => return meta.is_dir() && dir_allows_write(&cur),
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        let Some(p) = cur.parent() else {
                            return false;
                        };
                        if p == cur || p.as_os_str().is_empty() {
                            return dir_allows_write(Path::new("."));
                        }
                        cur = p.to_path_buf();
                    }
                    Err(_) => return false,
                }
            }
        }
        Err(_) => false,
    }
}

fn normalized_parent(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn dir_allows_write(dir: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use nix::unistd::{access, AccessFlags};
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o222) == 0 {
            return false;
        }
        access(dir, AccessFlags::W_OK | AccessFlags::X_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Reads the raw on-disk UTF-8 text and SHA-256 `baseHash` of `user_config_path`
/// (returning `exists: false` and [`EMPTY_CONFIG_SHA256`] when missing).
pub fn read_user_config_raw(
    user_config_path: &Path,
    protected_paths: &[PathBuf],
) -> Result<RawUserConfigFile, SettingsPatchError> {
    let resolved_path =
        resolve_symlink_target(user_config_path).map_err(SettingsPatchError::read_only)?;
    let writable = is_user_config_writable(user_config_path, protected_paths);
    match std::fs::File::open(&resolved_path) {
        Ok(file) => {
            let cap = (MAX_USER_CONFIG_BYTES as u64).saturating_add(1);
            let mut bytes = Vec::new();
            file.take(cap).read_to_end(&mut bytes).map_err(|e| {
                SettingsPatchError::read_only(format!(
                    "failed to read {}: {e}",
                    resolved_path.display()
                ))
            })?;
            if bytes.len() > MAX_USER_CONFIG_BYTES {
                return Err(SettingsPatchError::single(SettingDiagnostic::new(
                    "",
                    SettingsErrorCode::SettingInvalid,
                    format!(
                        "user config.toml exceeds maximum supported size ({MAX_USER_CONFIG_BYTES} bytes)"
                    ),
                )));
            }
            let base_hash = sha256_hex(&bytes);
            let raw = String::from_utf8(bytes).map_err(|_| {
                SettingsPatchError::single(SettingDiagnostic::new(
                    "",
                    SettingsErrorCode::TomlSyntax,
                    "user config.toml is not valid UTF-8",
                ))
            })?;
            Ok(RawUserConfigFile {
                resolved_path,
                exists: true,
                writable,
                raw,
                base_hash,
            })
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(RawUserConfigFile {
            resolved_path,
            exists: false,
            writable,
            raw: String::new(),
            base_hash: EMPTY_CONFIG_SHA256.to_string(),
        }),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Err(SettingsPatchError::read_only(
            format!("permission denied reading {}", resolved_path.display()),
        )),
        Err(e) => Err(SettingsPatchError::read_only(format!(
            "failed to read {}: {e}",
            resolved_path.display()
        ))),
    }
}

/// Parses a raw TOML string strictly into `(DocumentMut, serde_json::Value)` — never `.unwrap_or_default()`.
pub fn parse_user_config_toml(raw: &str) -> Result<(DocumentMut, Value), SettingsPatchError> {
    let doc: DocumentMut = raw
        .parse()
        .map_err(|e: toml_edit::TomlError| SettingsPatchError::syntax(raw, &e))?;
    let tv: toml::Value = toml::from_str(raw).map_err(|e| {
        SettingsPatchError::single(SettingDiagnostic::new(
            "",
            SettingsErrorCode::TomlSyntax,
            format!("user config.toml parse error: {}", e.message()),
        ))
    })?;
    let json_val = serde_json::to_value(tv).map_err(|e| {
        SettingsPatchError::single(SettingDiagnostic::new(
            "",
            SettingsErrorCode::TomlSyntax,
            format!("failed to project config.toml: {e}"),
        ))
    })?;
    Ok((doc, json_val))
}

/// Renders a read-only copy of raw `config.toml` preserving comments and layout while
/// replacing every secret key's value with `"[REDACTED]"` (and scrubbing any leaked inline secrets).
pub fn redact_user_config_toml(
    raw: &str,
    catalog: &SettingsCatalog,
) -> Result<String, SettingsPatchError> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    let mut doc: DocumentMut = raw
        .parse()
        .map_err(|e: toml_edit::TomlError| SettingsPatchError::syntax(raw, &e))?;
    let mut prefix = Vec::new();
    redact_table(doc.as_table_mut(), false, &mut prefix, catalog);
    Ok(redact_secrets(&doc.to_string()))
}

fn redact_table(
    tbl: &mut Table,
    force_secret: bool,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) {
    let keys: Vec<String> = tbl.iter().map(|(k, _)| k.to_string()).collect();
    for key in keys {
        prefix.push(key.clone());
        let is_secret =
            force_secret || is_secret_setting_key(&key) || catalog.is_secret_segments(prefix);
        if let Some(item) = tbl.get_mut(&key) {
            redact_item(item, is_secret, prefix, catalog);
        }
        prefix.pop();
    }
}

fn redact_inline_table(
    itbl: &mut InlineTable,
    force_secret: bool,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) {
    let keys: Vec<String> = itbl.iter().map(|(k, _)| k.to_string()).collect();
    for key in keys {
        prefix.push(key.clone());
        let is_secret =
            force_secret || is_secret_setting_key(&key) || catalog.is_secret_segments(prefix);
        if let Some(v) = itbl.get_mut(&key) {
            redact_toml_value(v, is_secret, prefix, catalog);
        }
        prefix.pop();
    }
}

fn redact_toml_value(
    v: &mut TomlVal,
    is_secret: bool,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) {
    match v {
        TomlVal::InlineTable(sub) => {
            redact_inline_table(sub, is_secret, prefix, catalog);
        }
        TomlVal::Array(arr) => {
            for elem in arr.iter_mut() {
                redact_toml_value(elem, is_secret, prefix, catalog);
            }
        }
        _ if is_secret => {
            if v.as_str().is_none_or(|s| !s.is_empty()) {
                replace_toml_value_in_place(v, TomlVal::from(REDACTED));
            }
        }
        _ => {}
    }
}

fn redact_item(
    item: &mut Item,
    is_secret: bool,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) {
    match item {
        Item::Value(v) => redact_toml_value(v, is_secret, prefix, catalog),
        Item::Table(sub) => redact_table(sub, is_secret, prefix, catalog),
        Item::ArrayOfTables(aot) => {
            for sub in aot.iter_mut() {
                redact_table(sub, is_secret, prefix, catalog);
            }
        }
        Item::None => {}
    }
}

/// Atomically applies `req.ops` (`1..=64` `set`/`unset` operations) to `user_config_path`
/// using `toml_edit::DocumentMut`, enforcing:
/// - hard refusal to mutate `state_dir()/*.default.toml`,
/// - SHA-256 `baseHash` optimistic concurrency CAS (`E_CONFIG_CHANGED`),
/// - `env`/`cli` and `pinned`-group lock checks (`E_SETTING_LOCKED`; `unset` under `env`/`cli` allowed),
/// - JSON Schema + cross-field + round-trip TOML validation (`E_SETTING_INVALID` / `E_REDACTED_PLACEHOLDER`),
/// - sparse default omission & comment-safe empty-table pruning,
/// - 100% preservation of user comments, blank lines, ordering, untouched secrets, and unknown keys,
/// - atomic sibling temp-file write + `0600` permissions + `sync_all()` + `rename()` (symlink-preserving).
pub fn patch_user_config_toml(
    user_config_path: &Path,
    catalog: &SettingsCatalog,
    provenance: &ConfigProvenance,
    req: &SettingsPatchRequest,
    options: &PatchOptions<'_>,
) -> Result<SettingsPatchOutcome, SettingsPatchError> {
    if is_bundle_default_config_path(user_config_path, options.protected_paths) {
        return Err(SettingsPatchError::read_only(format!(
            "refusing to mutate auto-generated bundle default config {}",
            user_config_path.display()
        )));
    }
    if let Some(ref cid) = req.client_op_id {
        if cid.len() > 128 {
            return Err(SettingsPatchError::single(SettingDiagnostic::new(
                "clientOpId",
                SettingsErrorCode::SettingInvalid,
                "clientOpId must be <= 128 bytes",
            )));
        }
    }
    if req.ops.is_empty() || req.ops.len() > MAX_SETTINGS_PATCH_OPS {
        return Err(SettingsPatchError::single(SettingDiagnostic::new(
            "ops",
            SettingsErrorCode::SettingInvalid,
            format!("ops must contain between 1 and {MAX_SETTINGS_PATCH_OPS} operations"),
        )));
    }

    let resolved_path =
        resolve_symlink_target(user_config_path).map_err(SettingsPatchError::read_only)?;
    if let Some(ext) = resolved_path.extension().and_then(|s| s.to_str()) {
        if !ext.eq_ignore_ascii_case("toml") {
            return Err(SettingsPatchError::read_only(format!(
                "sparse TOML settings patcher requires a .toml file, got {}",
                resolved_path.display()
            )));
        }
    }

    let mutex = path_lock(&resolved_path);
    let _guard = mutex.lock().unwrap_or_else(|p| p.into_inner());

    let current = read_user_config_raw(user_config_path, options.protected_paths)?;
    if is_bundle_default_config_path(&current.resolved_path, options.protected_paths) {
        return Err(SettingsPatchError::read_only(format!(
            "refusing to mutate auto-generated bundle default config {}",
            current.resolved_path.display()
        )));
    }
    if !req.validate_only && !current.writable {
        return Err(SettingsPatchError::read_only(format!(
            "config file {} is not writable",
            current.resolved_path.display()
        )));
    }
    if req.base_hash.trim() != current.base_hash {
        return Err(SettingsPatchError::config_changed(current.base_hash));
    }

    let (mut doc, _initial_val) = parse_user_config_toml(&current.raw)?;
    let mut diagnostics: Vec<SettingDiagnostic> = Vec::new();
    let mut touched: BTreeMap<String, bool> = BTreeMap::new(); // canonical path -> is_hot

    for op in &req.ops {
        match apply_single_op(&mut doc, catalog, provenance, op, options, &mut touched) {
            Ok(()) => {}
            Err(diag) => diagnostics.push(diag),
        }
    }
    if !diagnostics.is_empty() {
        return Err(SettingsPatchError::from_diagnostics(diagnostics));
    }
    detach_orphan_file_header_if_sole_empty_table(&mut doc);

    let rendered = doc.to_string();
    if rendered.len() > MAX_USER_CONFIG_BYTES {
        return Err(SettingsPatchError::single(SettingDiagnostic::new(
            "",
            SettingsErrorCode::SettingInvalid,
            format!(
                "resulting config.toml exceeds maximum size ({MAX_USER_CONFIG_BYTES} bytes)"
            ),
        )));
    }

    // Full TOML round-trip verification before touching disk (§3.3.4c).
    let round_trip_toml: toml::Value = toml::from_str(&rendered).map_err(|e| {
        SettingsPatchError::single(SettingDiagnostic::new(
            "",
            SettingsErrorCode::SettingInvalid,
            format!("serialized TOML failed round-trip validation: {}", e.message()),
        ))
    })?;
    let candidate_user = serde_json::to_value(round_trip_toml).map_err(|e| {
        SettingsPatchError::single(SettingDiagnostic::new(
            "",
            SettingsErrorCode::SettingInvalid,
            format!("failed to serialize candidate config: {e}"),
        ))
    })?;

    // Cross-field invariant verification over schema + bundle defaults + candidate user config (§3.3.4b).
    let merged = build_merged_candidate(catalog, provenance, &candidate_user);
    if let Some(root_obj) = candidate_user.as_object() {
        if let Err(e) = reject_legacy_plugin_config_keys(root_obj, None) {
            return Err(SettingsPatchError::single(SettingDiagnostic::new(
                "plugins",
                SettingsErrorCode::SettingInvalid,
                e,
            )));
        }
        if let Err(e) = validate_plugins_group_entries(root_obj, "agent") {
            return Err(SettingsPatchError::single(SettingDiagnostic::new(
                "plugins",
                SettingsErrorCode::SettingInvalid,
                e,
            )));
        }
    }
    if let Some(validate_fn) = options.validate_merged {
        if let Err(diag) = validate_fn(&merged) {
            return Err(SettingsPatchError::single(diag));
        }
    }

    let content_changed = rendered != current.raw;
    if !content_changed {
        return Ok(SettingsPatchOutcome {
            base_hash: current.base_hash,
            exists: current.exists,
            wrote: false,
            changed_paths: Vec::new(),
            hot_reload_needed: false,
            candidate_user_config: candidate_user,
        });
    }

    let new_hash = sha256_hex(rendered.as_bytes());
    let changed_paths: Vec<String> = touched.keys().cloned().collect();
    let hot_reload_needed = touched.values().any(|&is_hot| is_hot);

    if req.validate_only {
        return Ok(SettingsPatchOutcome {
            base_hash: current.base_hash,
            exists: current.exists,
            wrote: false,
            changed_paths,
            hot_reload_needed: false,
            candidate_user_config: candidate_user,
        });
    }

    write_file_atomic_mode(&current.resolved_path, rendered.as_bytes(), true).map_err(|e| {
        SettingsPatchError::read_only(format!(
            "failed to write {}: {e}",
            current.resolved_path.display()
        ))
    })?;

    Ok(SettingsPatchOutcome {
        base_hash: new_hash,
        exists: true,
        wrote: true,
        changed_paths,
        hot_reload_needed,
        candidate_user_config: candidate_user,
    })
}

fn build_merged_candidate(
    catalog: &SettingsCatalog,
    provenance: &ConfigProvenance,
    candidate_user: &Value,
) -> Value {
    let mut base = catalog.default_values_object();
    if let Some(bundle) = provenance.layer(super::settings::ProvenanceLayerKind::BundleDefault) {
        deep_merge_json(&mut base, &bundle.values);
    }
    deep_merge_json(&mut base, candidate_user);
    base
}

fn deep_merge_json(dst: &mut Value, overlay: &Value) {
    match (dst, overlay) {
        (Value::Object(dm), Value::Object(om)) => {
            for (k, v) in om {
                match dm.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        deep_merge_json(existing, v);
                    }
                    _ => {
                        dm.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (d, o) => *d = o.clone(),
    }
}

/// Returns `true` when `segments` targets a host-owned plugin policy attribute under
/// `[plugins.<group>.<policy_key>]` (or any descendant such as `plugins.<group>.env.FOO`).
/// `declared_field` is `Some(field)` only for explicitly declared catalog fields: permits
/// `is_group_toggle` (`[plugins.<group>].enabled`) and the built-in in-process
/// `[plugins.tool_policy]` (`ToolPolicyConfig`) `enabled`/`allow` tool-authorization fields,
/// while still locking every host `PluginPolicyConfig` key on all OOP plugin/group tables and
/// dynamic sub-paths.
fn is_locked_plugin_policy_segments(
    segments: &[String],
    declared_field: Option<&SettingFieldSpec>,
) -> bool {
    if segments.len() < 3
        || segments[0] != "plugins"
        || RESERVED_PLUGINS_TABLE_KEYS.contains(&segments[1].as_str())
    {
        return false;
    }
    if let Some(field) = declared_field {
        if field.is_group_toggle && segments.len() == 3 && segments[2] == "enabled" {
            return false;
        }
        if segments.len() == 3
            && segments[1] == "tool_policy"
            && matches!(field.owner.id.as_str(), "rbac" | "services" | "tool_policy")
            && matches!(segments[2].as_str(), "enabled" | "allow")
        {
            return false;
        }
    }
    is_plugin_host_policy_key(&segments[2])
}

/// Validates `op: "set"` on `plugins.disabled`, rejecting any entry that disables a pinned plugin
/// or group (or an `env`/`cli`-locked `plugins.<name>.enabled` toggle) with `E_SETTING_LOCKED`.
fn check_plugins_disabled_locks(
    catalog: &SettingsCatalog,
    provenance: &ConfigProvenance,
    value: &Value,
) -> Result<(), SettingDiagnostic> {
    let Some(arr) = value.as_array() else {
        return Ok(());
    };
    for elem in arr {
        let Some(name) = elem.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if catalog.is_pinned_group(name) {
            return Err(SettingDiagnostic::locked(
                "plugins.disabled",
                format!("Pinned core group '{name}'"),
            ));
        }
        let toggle_segs = vec![
            "plugins".to_string(),
            name.to_string(),
            "enabled".to_string(),
        ];
        let toggle_path = join_setting_path(&toggle_segs);
        if let Some((_, _, reason)) =
            provenance.immutable_lock_for_segments(&toggle_path, &toggle_segs)
        {
            return Err(SettingDiagnostic::locked("plugins.disabled", reason));
        }
    }
    Ok(())
}

fn apply_single_op(
    doc: &mut DocumentMut,
    catalog: &SettingsCatalog,
    provenance: &ConfigProvenance,
    op: &SettingsPatchOp,
    options: &PatchOptions<'_>,
    touched: &mut BTreeMap<String, bool>,
) -> Result<(), SettingDiagnostic> {
    let raw_path = op.path().trim();
    // Per-section `unset` (`{ op: "unset", path: "ui" }`) resets non-pinned, non-policy-locked
    // keys in that section while preserving child sections, host policy keys, and unknown user keys.
    if let SettingsPatchOp::Unset { .. } = op {
        if catalog.field(raw_path).is_none() {
            if let Some(sec) = catalog.section(raw_path) {
                let is_pure_dynamic = sec.fields.is_empty()
                    && sec.enabled_field.is_none()
                    && sec.additional_entry_schema.is_some()
                    && !sec.segments.is_empty();
                let child_sections = catalog.child_section_keys(&sec.segments);

                // Pre-check non-human secret restriction across every field/entry that would be
                // touched before mutating `doc`.
                if !options.allow_secret_writes {
                    for f in &sec.fields {
                        if !is_locked_plugin_policy_segments(&f.segments, Some(f))
                            && (f.control == SettingControlKind::Secret
                                || doc_subtree_contains_secret(
                                    doc.as_table(),
                                    &f.segments,
                                    catalog,
                                ))
                            && doc_has_segments(doc.as_table(), &f.segments)
                        {
                            return Err(SettingDiagnostic::new(
                                &f.path,
                                SettingsErrorCode::Forbidden,
                                "secret settings require a direct human request",
                            ));
                        }
                    }
                    if is_pure_dynamic
                        && dynamic_section_entries_contain_secret(
                            doc.as_table(),
                            &sec.segments,
                            &child_sections,
                            catalog,
                        )
                    {
                        return Err(SettingDiagnostic::new(
                            &sec.id,
                            SettingsErrorCode::Forbidden,
                            "secret settings require a direct human request",
                        ));
                    }
                }

                if let Some(ref ef) = sec.enabled_field {
                    if !ef.owner.is_pinned() && remove_field_from_doc(doc, ef) {
                        touched.insert(
                            ef.path.clone(),
                            ef.reload == super::settings::ReloadMode::Hot,
                        );
                    }
                }
                for f in &sec.fields {
                    if is_locked_plugin_policy_segments(&f.segments, Some(f)) {
                        continue;
                    }
                    if remove_field_from_doc(doc, f) {
                        touched.insert(
                            f.path.clone(),
                            f.reload == super::settings::ReloadMode::Hot,
                        );
                    }
                }
                // For pure open-map sections (e.g. `models.entries`, `roles`), remove dynamic
                // entries while preserving any nested child sections and host `PLUGIN_POLICY_KEYS`.
                if is_pure_dynamic
                    && clear_pure_dynamic_section_entries(
                        doc.as_table_mut(),
                        &sec.segments,
                        &child_sections,
                    )
                {
                    touched.insert(
                        sec.id.clone(),
                        sec.default_reload == super::settings::ReloadMode::Hot,
                    );
                }
                return Ok(());
            }
        }
    }

    let target = catalog
        .resolve_target(raw_path)
        .map_err(|e| SettingDiagnostic::new(raw_path, SettingsErrorCode::SettingUnknown, e))?
        .ok_or_else(|| {
            SettingDiagnostic::new(
                raw_path,
                SettingsErrorCode::SettingUnknown,
                format!("unknown setting path '{raw_path}'"),
            )
        })?;

    match (op, target) {
        (SettingsPatchOp::Unset { .. }, ResolvedSettingTarget::Field(field)) => {
            if field.is_group_toggle && field.owner.is_pinned() {
                return Err(SettingDiagnostic::locked(&field.path, "Pinned core group"));
            }
            if is_locked_plugin_policy_segments(&field.segments, Some(&field)) {
                return Err(SettingDiagnostic::locked(
                    &field.path,
                    "Reserved plugin host policy attribute",
                ));
            }
            if !options.allow_secret_writes
                && (field.control == SettingControlKind::Secret
                    || doc_subtree_contains_secret(doc.as_table(), &field.segments, catalog))
            {
                return Err(SettingDiagnostic::new(
                    &field.path,
                    SettingsErrorCode::Forbidden,
                    "secret settings require a direct human request",
                ));
            }
            // Note: per §3.3.1, `op: "unset"` clearing a shadowed user value under an `env`/`cli`
            // lock IS permitted.
            if remove_field_from_doc(doc, &field) {
                touched.insert(
                    field.path.clone(),
                    field.reload == super::settings::ReloadMode::Hot,
                );
            }
            Ok(())
        }
        (
            SettingsPatchOp::Unset { .. },
            ResolvedSettingTarget::DynamicLeaf {
                path,
                segments,
                control,
                reload,
                ..
            },
        ) => {
            if is_locked_plugin_policy_segments(&segments, None) {
                return Err(SettingDiagnostic::locked(
                    &path,
                    "Reserved plugin host policy attribute",
                ));
            }
            if !options.allow_secret_writes
                && (control == SettingControlKind::Secret
                    || catalog.is_secret_segments(&segments)
                    || doc_subtree_contains_secret(doc.as_table(), &segments, catalog))
            {
                return Err(SettingDiagnostic::new(
                    &path,
                    SettingsErrorCode::Forbidden,
                    "secret settings require a direct human request",
                ));
            }
            if remove_segments_from_table(doc.as_table_mut(), &segments) {
                touched.insert(path, reload == super::settings::ReloadMode::Hot);
            }
            Ok(())
        }
        (SettingsPatchOp::Set { value, .. }, ResolvedSettingTarget::Field(field)) => {
            // Check immutable `env`/`cli` lock first.
            if let Some((_, _, reason)) =
                provenance.immutable_lock_for_segments(&field.path, &field.segments)
            {
                return Err(SettingDiagnostic::locked(&field.path, reason));
            }
            // Pinned core groups cannot be disabled.
            if field.is_group_toggle && field.owner.is_pinned() {
                return Err(SettingDiagnostic::locked(&field.path, "Pinned core group"));
            }
            // Reject reserved `[plugins.<g>]` host policy keys (and descendants).
            if is_locked_plugin_policy_segments(&field.segments, Some(&field)) {
                return Err(SettingDiagnostic::locked(
                    &field.path,
                    "Reserved plugin host policy attribute",
                ));
            }
            // Prevent bypassing pinned or `env`/`cli`-locked group toggles via `plugins.disabled`.
            if field.path == "plugins.disabled" {
                check_plugins_disabled_locks(catalog, provenance, value)?;
            }

            let is_hot = field.reload == super::settings::ReloadMode::Hot;
            if field.control == SettingControlKind::Secret {
                if !options.allow_secret_writes {
                    return Err(SettingDiagnostic::new(
                        &field.path,
                        SettingsErrorCode::Forbidden,
                        "secret settings require a direct human request",
                    ));
                }
                match validate_secret_set_value(&field.path, value)? {
                    None => {
                        if remove_segments_from_table(doc.as_table_mut(), &field.segments) {
                            touched.insert(field.path.clone(), is_hot);
                        }
                    }
                    Some(secret_str) => {
                        let tv = TomlVal::from(secret_str);
                        if set_segments_in_doc(doc, &field.segments, tv).map_err(|e| {
                            SettingDiagnostic::new(&field.path, SettingsErrorCode::SettingInvalid, e)
                        })? {
                            touched.insert(field.path.clone(), is_hot);
                        }
                    }
                }
                return Ok(());
            }

            // Reject `[REDACTED]` sentinel inside nested `record_map` values too.
            if contains_redacted_placeholder(value) {
                return Err(SettingDiagnostic::new(
                    &field.path,
                    SettingsErrorCode::RedactedPlaceholder,
                    "refusing to persist '[REDACTED]' placeholder literal",
                ));
            }
            if !options.allow_secret_writes
                && (json_subtree_contains_secret(value, &field.segments, catalog)
                    || doc_subtree_contains_secret(doc.as_table(), &field.segments, catalog))
            {
                return Err(SettingDiagnostic::new(
                    &field.path,
                    SettingsErrorCode::Forbidden,
                    "secret settings require a direct human request",
                ));
            }

            validate_field_value(&field.path, &field.schema, value)?;

            // Sparse default rule (§3.3.3): if `value == effective_base_default` (Layer 1 bundle
            // default if present, else Layer 0 schema default), omit when absent and remove when present.
            let effective_base_default = provenance
                .bundle_default_for_segments(&field.segments)
                .unwrap_or(&field.default_value);
            if canonical_value_eq(value, effective_base_default) || value.is_null() {
                if remove_field_from_doc(doc, &field) {
                    touched.insert(field.path.clone(), is_hot);
                }
                return Ok(());
            }

            // When explicitly enabling a plugin group, clean any contradicting entry in `[plugins].disabled`.
            if field.is_group_toggle && value.as_bool() == Some(true) {
                let _ = remove_from_plugins_disabled(doc.as_table_mut(), &field.segments[1]);
            }

            // RecordMap values (non-empty objects) update/write the TOML item cleanly while keeping comments.
            let item = json_to_toml_item(value).map_err(|e| {
                SettingDiagnostic::new(&field.path, SettingsErrorCode::SettingInvalid, e)
            })?;
            if set_item_in_doc(doc, &field.segments, item).map_err(|e| {
                SettingDiagnostic::new(&field.path, SettingsErrorCode::SettingInvalid, e)
            })? {
                touched.insert(field.path.clone(), is_hot);
            }
            Ok(())
        }
        (
            SettingsPatchOp::Set { value, .. },
            ResolvedSettingTarget::DynamicLeaf {
                path,
                segments,
                control,
                value_schema,
                reload,
                ..
            },
        ) => {
            if is_locked_plugin_policy_segments(&segments, None) {
                return Err(SettingDiagnostic::locked(
                    &path,
                    "Reserved plugin host policy attribute",
                ));
            }
            if let Some((_, _, reason)) = provenance.immutable_lock_for_segments(&path, &segments) {
                return Err(SettingDiagnostic::locked(&path, reason));
            }
            let is_hot = reload == super::settings::ReloadMode::Hot;
            if control == SettingControlKind::Secret {
                if !options.allow_secret_writes {
                    return Err(SettingDiagnostic::new(
                        &path,
                        SettingsErrorCode::Forbidden,
                        "secret settings require a direct human request",
                    ));
                }
                match validate_secret_set_value(&path, value)? {
                    None => {
                        if remove_segments_from_table(doc.as_table_mut(), &segments) {
                            touched.insert(path, is_hot);
                        }
                    }
                    Some(secret_str) => {
                        if set_segments_in_doc(doc, &segments, TomlVal::from(secret_str)).map_err(
                            |e| SettingDiagnostic::new(&path, SettingsErrorCode::SettingInvalid, e),
                        )? {
                            touched.insert(path, is_hot);
                        }
                    }
                }
                return Ok(());
            }
            if contains_redacted_placeholder(value) {
                return Err(SettingDiagnostic::new(
                    &path,
                    SettingsErrorCode::RedactedPlaceholder,
                    "refusing to persist '[REDACTED]' placeholder literal",
                ));
            }
            if !options.allow_secret_writes
                && (catalog.is_secret_segments(&segments)
                    || json_subtree_contains_secret(value, &segments, catalog)
                    || doc_subtree_contains_secret(doc.as_table(), &segments, catalog))
            {
                return Err(SettingDiagnostic::new(
                    &path,
                    SettingsErrorCode::Forbidden,
                    "secret settings require a direct human request",
                ));
            }
            if let Some(ref sch) = value_schema {
                if sch.is_object() {
                    validate_field_value(&path, sch, value)?;
                }
            }
            let dynamic_base_default = provenance
                .bundle_default_for_segments(&segments)
                .or_else(|| {
                    value_schema
                        .as_ref()
                        .and_then(Value::as_object)
                        .and_then(|o| o.get("default"))
                });
            if value.is_null()
                || dynamic_base_default.is_some_and(|d| canonical_value_eq(value, d))
            {
                if remove_segments_from_table(doc.as_table_mut(), &segments) {
                    touched.insert(path, is_hot);
                }
                return Ok(());
            }
            let item = json_to_toml_item(value)
                .map_err(|e| SettingDiagnostic::new(&path, SettingsErrorCode::SettingInvalid, e))?;
            if set_item_in_doc(doc, &segments, item)
                .map_err(|e| SettingDiagnostic::new(&path, SettingsErrorCode::SettingInvalid, e))?
            {
                touched.insert(path, is_hot);
            }
            Ok(())
        }
    }
}

/// Validates a secret `op: "set"` value WITHOUT ever echoing the raw value into error messages.
/// Returns `Ok(None)` when `value == ""` (explicit clear), `Ok(Some(str))` when valid non-empty.
fn validate_secret_set_value<'a>(
    path: &str,
    value: &'a Value,
) -> Result<Option<&'a str>, SettingDiagnostic> {
    let Some(s) = value.as_str() else {
        return Err(SettingDiagnostic::new(
            path,
            SettingsErrorCode::SettingInvalid,
            "secret setting value must be a string",
        ));
    };
    if s.is_empty() {
        return Ok(None);
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(SettingDiagnostic::new(
            path,
            SettingsErrorCode::SettingInvalid,
            "secret setting value must not be whitespace-only",
        ));
    }
    if trimmed == REDACTED
        || trimmed == REDACTED_PEM
        || s.contains(REDACTED)
        || s.contains(REDACTED_PEM)
    {
        return Err(SettingDiagnostic::new(
            path,
            SettingsErrorCode::RedactedPlaceholder,
            "refusing to persist '[REDACTED]' placeholder literal as secret value",
        ));
    }
    if s.len() > MAX_SECRET_VALUE_BYTES {
        return Err(SettingDiagnostic::new(
            path,
            SettingsErrorCode::SettingInvalid,
            format!("secret setting value exceeds maximum length ({MAX_SECRET_VALUE_BYTES} bytes)"),
        ));
    }
    if s.chars().any(|c| c == '\0') {
        return Err(SettingDiagnostic::new(
            path,
            SettingsErrorCode::SettingInvalid,
            "secret setting value must not contain NUL bytes",
        ));
    }
    Ok(Some(s))
}

fn contains_redacted_placeholder(val: &Value) -> bool {
    match val {
        Value::String(s) => s.trim() == REDACTED || s.trim() == REDACTED_PEM,
        Value::Array(arr) => arr.iter().any(contains_redacted_placeholder),
        Value::Object(map) => map.values().any(contains_redacted_placeholder),
        _ => false,
    }
}

fn json_subtree_contains_secret(
    val: &Value,
    prefix: &[String],
    catalog: &SettingsCatalog,
) -> bool {
    let mut buf = prefix.to_vec();
    json_subtree_contains_secret_inner(val, &mut buf, catalog)
}

fn json_subtree_contains_secret_inner(
    val: &Value,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) -> bool {
    match val {
        Value::Object(map) => map.iter().any(|(k, v)| {
            prefix.push(k.clone());
            let hit = is_secret_setting_key(k)
                || catalog.is_secret_segments(prefix)
                || json_subtree_contains_secret_inner(v, prefix, catalog);
            prefix.pop();
            hit
        }),
        Value::Array(arr) => arr
            .iter()
            .any(|v| json_subtree_contains_secret_inner(v, prefix, catalog)),
        _ => false,
    }
}

fn is_schema_marked_secret(schema: &Value) -> bool {
    schema.as_object().is_some_and(|o| {
        o.get("x-secret").and_then(Value::as_bool) == Some(true)
            || o.get("x-control").and_then(Value::as_str) == Some("secret")
            || o.get("format").and_then(Value::as_str) == Some("password")
    })
}

fn scrub_value_for_schema_error(val: &Value, schema: Option<&Value>) -> Value {
    if schema.is_some_and(is_schema_marked_secret) {
        return Value::String(REDACTED.to_string());
    }
    let props = schema
        .and_then(Value::as_object)
        .and_then(|o| o.get("properties"))
        .and_then(Value::as_object);
    let ap = schema
        .and_then(Value::as_object)
        .and_then(|o| o.get("additionalProperties"))
        .filter(|v| v.is_object());
    let items = schema
        .and_then(Value::as_object)
        .and_then(|o| o.get("items"))
        .filter(|v| v.is_object());
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let child_schema = props.and_then(|p| p.get(k)).or(ap);
                if is_secret_setting_key(k) || child_schema.is_some_and(is_schema_marked_secret) {
                    out.insert(k.clone(), Value::String(REDACTED.to_string()));
                } else {
                    out.insert(k.clone(), scrub_value_for_schema_error(v, child_schema));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| scrub_value_for_schema_error(v, items))
                .collect(),
        ),
        Value::String(s) => Value::String(redact_secrets(s)),
        other => other.clone(),
    }
}

fn scrub_secret_literals_from_msg(msg: &str, val: &Value, schema: Option<&Value>) -> String {
    fn collect<'a>(
        v: &'a Value,
        schema: Option<&Value>,
        under_secret: bool,
        out: &mut Vec<&'a str>,
    ) {
        let marked = under_secret || schema.is_some_and(is_schema_marked_secret);
        match v {
            Value::String(s) if marked && !s.is_empty() => out.push(s.as_str()),
            Value::Object(map) => {
                let props = schema
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("properties"))
                    .and_then(Value::as_object);
                let ap = schema
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("additionalProperties"))
                    .filter(|s| s.is_object());
                for (k, sub) in map {
                    let cs = props.and_then(|p| p.get(k)).or(ap);
                    collect(sub, cs, marked || is_secret_setting_key(k), out);
                }
            }
            Value::Array(arr) => {
                let items = schema
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("items"))
                    .filter(|s| s.is_object());
                for sub in arr {
                    collect(sub, items, marked, out);
                }
            }
            _ => {}
        }
    }
    let mut secrets = Vec::new();
    collect(val, schema, false, &mut secrets);
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = msg.to_string();
    for s in secrets {
        out = out.replace(s, REDACTED);
    }
    redact_secrets(&out)
}

fn validate_field_value(
    path: &str,
    schema: &Value,
    value: &Value,
) -> Result<(), SettingDiagnostic> {
    if let Err(err) = validate_json_schema(schema, value) {
        let scrubbed_val = scrub_value_for_schema_error(value, Some(schema));
        let safe_err = match validate_json_schema(schema, &scrubbed_val) {
            Err(se) => scrub_secret_literals_from_msg(&se, value, Some(schema)),
            Ok(()) => scrub_secret_literals_from_msg(&err, value, Some(schema)),
        };
        return Err(SettingDiagnostic::new(
            path,
            SettingsErrorCode::SettingInvalid,
            format!("{path}: {safe_err}"),
        ));
    }
    validate_string_bounds(schema, value, path)?;
    Ok(())
}

fn validate_string_bounds(
    schema: &Value,
    value: &Value,
    path: &str,
) -> Result<(), SettingDiagnostic> {
    let Some(obj) = schema.as_object() else {
        return Ok(());
    };
    match value {
        Value::String(s) => {
            let n = s.chars().count() as u64;
            if let Some(min) = obj.get("minLength").and_then(Value::as_u64) {
                if n < min {
                    return Err(SettingDiagnostic::new(
                        path,
                        SettingsErrorCode::SettingInvalid,
                        format!("{path}: string length {n} < minLength {min}"),
                    ));
                }
            }
            if let Some(max) = obj.get("maxLength").and_then(Value::as_u64) {
                if n > max {
                    return Err(SettingDiagnostic::new(
                        path,
                        SettingsErrorCode::SettingInvalid,
                        format!("{path}: string length {n} > maxLength {max}"),
                    ));
                }
            }
        }
        Value::Array(arr) => {
            if let Some(items_schema) = obj.get("items") {
                for (i, item) in arr.iter().enumerate() {
                    validate_string_bounds(items_schema, item, &format!("{path}[{i}]"))?;
                }
            }
        }
        Value::Object(map) => {
            let props = obj.get("properties").and_then(Value::as_object);
            let ap = obj.get("additionalProperties");
            for (k, v) in map {
                let seg = format_setting_segment(k);
                let sub_path = if path.is_empty() {
                    seg
                } else {
                    format!("{path}.{seg}")
                };
                let child_schema = props
                    .and_then(|p| p.get(k))
                    .or_else(|| ap.filter(|a| a.is_object()));
                if is_secret_setting_key(k) || child_schema.is_some_and(is_schema_marked_secret) {
                    let _ = validate_secret_set_value(&sub_path, v)?;
                    continue;
                }
                if let Some(cs) = child_schema {
                    validate_string_bounds(cs, v, &sub_path)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn decor_has_comment(decor: &Decor) -> bool {
    decor.prefix().and_then(|r| r.as_str()).is_some_and(|s| s.contains('#'))
        || decor.suffix().and_then(|r| r.as_str()).is_some_and(|s| s.contains('#'))
}

fn table_can_be_pruned(tbl: &Table) -> bool {
    tbl.is_empty() && !decor_has_comment(tbl.decor())
}

fn inline_table_can_be_pruned(itbl: &InlineTable) -> bool {
    itbl.is_empty() && !decor_has_comment(itbl.decor())
}

fn replace_toml_value_in_place(slot: &mut TomlVal, mut next: TomlVal) {
    let prefix = slot
        .decor()
        .prefix()
        .and_then(|r| r.as_str())
        .map(str::to_string);
    let suffix = slot
        .decor()
        .suffix()
        .and_then(|r| r.as_str())
        .map(str::to_string);
    let d = next.decor_mut();
    if let Some(p) = prefix {
        d.set_prefix(p);
    }
    if let Some(s) = suffix {
        d.set_suffix(s);
    }
    *slot = next;
}

fn json_to_toml_value(val: &Value) -> Result<TomlVal, String> {
    match val {
        Value::Null => Err("null values cannot be encoded directly in TOML; use 'unset'".into()),
        Value::Bool(b) => Ok(TomlVal::Boolean(Formatted::new(*b))),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(TomlVal::Integer(Formatted::new(i)))
            } else if let Some(u) = n.as_u64() {
                let i = i64::try_from(u)
                    .map_err(|_| format!("integer {u} overflows TOML 64-bit signed integer"))?;
                Ok(TomlVal::Integer(Formatted::new(i)))
            } else if let Some(f) = n.as_f64().filter(|f| f.is_finite()) {
                Ok(TomlVal::Float(Formatted::new(f)))
            } else {
                Err("non-finite float cannot be encoded in TOML".into())
            }
        }
        Value::String(s) => Ok(TomlVal::from(s.as_str())),
        Value::Array(items) => {
            let mut arr = Array::new();
            for item in items {
                arr.push(json_to_toml_value(item)?);
            }
            Ok(TomlVal::Array(arr))
        }
        Value::Object(map) => {
            let mut itbl = InlineTable::new();
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                itbl.insert(k, json_to_toml_value(v)?);
            }
            Ok(TomlVal::InlineTable(itbl))
        }
    }
}

fn json_to_toml_item(val: &Value) -> Result<Item, String> {
    match val {
        Value::Object(map) => {
            let mut tbl = Table::new();
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                tbl.insert(k, Item::Value(json_to_toml_value(v)?));
            }
            Ok(Item::Table(tbl))
        }
        other => Ok(Item::Value(json_to_toml_value(other)?)),
    }
}

fn set_segments_in_doc(
    doc: &mut DocumentMut,
    segments: &[String],
    val: TomlVal,
) -> Result<bool, String> {
    set_item_in_doc(doc, segments, Item::Value(val))
}

fn set_item_in_doc(
    doc: &mut DocumentMut,
    segments: &[String],
    new_item: Item,
) -> Result<bool, String> {
    if segments.is_empty() {
        return Err("empty setting path".into());
    }
    let orphan_header = if doc.as_table().is_empty() {
        doc.trailing()
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        None
    };
    let doc_had_entries = !doc.as_table().is_empty();
    let doc_had_trailing_blank = doc_had_entries && doc.to_string().ends_with("\n\n");
    let changed = set_item_in_table(
        doc.as_table_mut(),
        segments,
        new_item,
        true,
        doc_had_entries && !doc_had_trailing_blank,
    )?;
    if changed {
        if let Some(hdr) = orphan_header {
            doc.set_trailing("");
            let sep = if hdr.ends_with('\n') {
                format!("{hdr}\n")
            } else {
                format!("{hdr}\n\n")
            };
            prepend_prefix_to_first_entry(doc.as_table_mut(), &sep);
        }
    }
    Ok(changed)
}

fn prepend_prefix_to_first_entry(tbl: &mut Table, header: &str) {
    let Some(first_key) = tbl.iter().next().map(|(k, _)| k.to_string()) else {
        return;
    };
    if let Some(Item::Table(sub)) = tbl.get_mut(&first_key) {
        if sub.is_implicit() && !sub.is_empty() {
            prepend_prefix_to_first_entry(sub, header);
            return;
        }
        let existing = sub
            .decor()
            .prefix()
            .and_then(|r| r.as_str())
            .unwrap_or("")
            .to_string();
        sub.decor_mut().set_prefix(format!("{header}{existing}"));
        return;
    }
    if let Some(mut key_mut) = tbl.key_mut(&first_key) {
        let existing = key_mut
            .leaf_decor()
            .prefix()
            .and_then(|r| r.as_str())
            .unwrap_or("")
            .to_string();
        key_mut
            .leaf_decor_mut()
            .set_prefix(format!("{header}{existing}"));
    }
}

/// If removing the last setting left a single empty table whose only comment is a blank-line-
/// detached file header (`# header\n\n[ui]`), prune the empty table while preserving `# header\n`.
fn extract_sole_empty_leaf_header(tbl: &Table) -> Option<String> {
    if tbl.is_empty() {
        let suffix_has_comment = tbl
            .decor()
            .suffix()
            .and_then(|r| r.as_str())
            .is_some_and(|s| s.contains('#'));
        if suffix_has_comment {
            return None;
        }
        let prefix = tbl.decor().prefix().and_then(|r| r.as_str())?;
        return prefix
            .ends_with("\n\n")
            .then(|| prefix[..prefix.len() - 1].to_string());
    }
    if tbl.is_implicit() && tbl.len() == 1 && !decor_has_comment(tbl.decor()) {
        let (_, child) = tbl.iter().next()?;
        return extract_sole_empty_leaf_header(child.as_table()?);
    }
    None
}

fn detach_orphan_file_header_if_sole_empty_table(doc: &mut DocumentMut) {
    if doc.as_table().len() != 1 {
        return;
    }
    let Some((key, item)) = doc.as_table().iter().next() else {
        return;
    };
    let Some(sub) = item.as_table() else {
        return;
    };
    if let Some(preserved) = extract_sole_empty_leaf_header(sub) {
        let existing_trailing = doc.trailing().as_str().unwrap_or("").to_string();
        let key_owned = key.to_string();
        doc.as_table_mut().remove(&key_owned);
        doc.set_trailing(format!("{preserved}{existing_trailing}"));
    }
}

fn toml_values_canonically_equal(a: &TomlVal, b: &TomlVal) -> bool {
    match (a, b) {
        (TomlVal::String(x), TomlVal::String(y)) => x.value() == y.value(),
        (TomlVal::Integer(x), TomlVal::Integer(y)) => x.value() == y.value(),
        (TomlVal::Boolean(x), TomlVal::Boolean(y)) => x.value() == y.value(),
        (TomlVal::Float(x), TomlVal::Float(y)) => {
            let (fx, fy) = (*x.value(), *y.value());
            (fx == 0.0 && fy == 0.0) || (fx.is_finite() && fy.is_finite() && fx == fy)
        }
        (TomlVal::Array(x), TomlVal::Array(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(ex, ey)| toml_values_canonically_equal(ex, ey))
        }
        (TomlVal::InlineTable(x), TomlVal::InlineTable(y)) => {
            x.len() == y.len()
                && x.iter().all(|(k, vx)| {
                    y.get(k).is_some_and(|vy| toml_values_canonically_equal(vx, vy))
                })
        }
        _ => false,
    }
}

fn set_item_in_table(
    tbl: &mut Table,
    segments: &[String],
    new_item: Item,
    is_root: bool,
    needs_blank_before_new_section: bool,
) -> Result<bool, String> {
    let (head, tail) = segments.split_first().expect("checked non-empty");
    if tail.is_empty() {
        match (tbl.get_mut(head), new_item) {
            (Some(Item::Value(existing)), Item::Value(next)) => {
                if toml_values_canonically_equal(existing, &next) {
                    return Ok(false);
                }
                replace_toml_value_in_place(existing, next);
                return Ok(true);
            }
            (Some(Item::Table(existing_tbl)), Item::Table(next_tbl)) => {
                return Ok(sync_table_entries_preserving_decor(existing_tbl, next_tbl));
            }
            (Some(slot), Item::Value(next)) => {
                *slot = Item::Value(next);
                return Ok(true);
            }
            (Some(slot), Item::Table(mut next_tbl)) => {
                if needs_blank_before_new_section {
                    next_tbl.decor_mut().set_prefix("\n");
                }
                *slot = Item::Table(next_tbl);
                return Ok(true);
            }
            (Some(slot), other) => {
                *slot = other;
                return Ok(true);
            }
            (None, Item::Table(mut next_tbl)) => {
                if is_root && needs_blank_before_new_section {
                    next_tbl.decor_mut().set_prefix("\n");
                }
                tbl.insert(head, Item::Table(next_tbl));
                return Ok(true);
            }
            (None, other) => {
                // Insert root-level scalar keys cleanly; table keys append in order.
                tbl.insert(head, other);
                return Ok(true);
            }
        }
    }

    // Intermediate segment: traverse existing `Table` or `InlineTable`, or create a new `Table`.
    if let Some(existing) = tbl.get_mut(head) {
        match existing {
            Item::Table(sub) => {
                let child_needs_blank =
                    needs_blank_before_new_section && sub.is_implicit() && sub.is_empty();
                return set_item_in_table(sub, tail, new_item, false, child_needs_blank);
            }
            Item::Value(TomlVal::InlineTable(itbl)) => {
                return set_item_in_inline_table(itbl, tail, new_item);
            }
            // Handle boolean shorthand `[plugins]\nfoo = false` upgraded to `[plugins.foo]\nenabled = ...`.
            Item::Value(TomlVal::Boolean(b)) if !is_root && tail == ["enabled"] => {
                let prev = *b.value();
                if let Item::Value(TomlVal::Boolean(nb)) = &new_item {
                    if *nb.value() == prev {
                        return Ok(false);
                    }
                }
                let mut sub = Table::new();
                sub.insert("enabled", new_item);
                *existing = Item::Table(sub);
                return Ok(true);
            }
            _ => {
                return Err(format!(
                    "cannot descend into non-table key '{head}' in config.toml"
                ));
            }
        }
    }

    let mut sub = Table::new();
    let is_leaf_section = tail.len() == 1 && matches!(new_item, Item::Value(_));
    if !is_leaf_section {
        sub.set_implicit(true);
    } else if needs_blank_before_new_section {
        sub.decor_mut().set_prefix("\n");
    }
    let child_needs_blank = !is_leaf_section && needs_blank_before_new_section;
    let changed = set_item_in_table(&mut sub, tail, new_item, false, child_needs_blank)?;
    tbl.insert(head, Item::Table(sub));
    Ok(changed)
}

fn set_item_in_inline_table(
    itbl: &mut InlineTable,
    segments: &[String],
    new_item: Item,
) -> Result<bool, String> {
    let (head, tail) = segments.split_first().expect("checked non-empty");
    if tail.is_empty() {
        let next_val = match new_item {
            Item::Value(v) => v,
            Item::Table(t) => t.into_inline_table().into(),
            _ => return Err(format!("unsupported inline table value at '{head}'")),
        };
        if let Some(existing) = itbl.get_mut(head) {
            if toml_values_canonically_equal(existing, &next_val) {
                return Ok(false);
            }
            replace_toml_value_in_place(existing, next_val);
        } else {
            itbl.insert(head, next_val);
        }
        return Ok(true);
    }
    if let Some(existing) = itbl.get_mut(head) {
        if let TomlVal::InlineTable(sub) = existing {
            return set_item_in_inline_table(sub, tail, new_item);
        }
        return Err(format!(
            "cannot descend into non-table inline key '{head}' in config.toml"
        ));
    }
    let mut sub = InlineTable::new();
    let changed = set_item_in_inline_table(&mut sub, tail, new_item)?;
    itbl.insert(head, TomlVal::InlineTable(sub));
    Ok(changed)
}

fn sync_table_entries_preserving_decor(dst: &mut Table, src: Table) -> bool {
    let mut changed = false;
    let desired: BTreeSet<String> = src.iter().map(|(k, _)| k.to_string()).collect();
    let stale: Vec<String> = dst
        .iter()
        .map(|(k, _)| k.to_string())
        .filter(|k| !desired.contains(k))
        .collect();
    for k in stale {
        dst.remove(&k);
        changed = true;
    }
    for (k, item) in src.iter() {
        match (dst.get_mut(k), item) {
            (Some(Item::Value(existing)), Item::Value(next)) => {
                if !toml_values_canonically_equal(existing, next) {
                    replace_toml_value_in_place(existing, next.clone());
                    changed = true;
                }
            }
            (Some(Item::Table(existing_sub)), Item::Table(next_sub)) => {
                changed |= sync_table_entries_preserving_decor(existing_sub, next_sub.clone());
            }
            _ => {
                dst.insert(k, item.clone());
                changed = true;
            }
        }
    }
    changed
}

fn remove_field_from_doc(doc: &mut DocumentMut, field: &SettingFieldSpec) -> bool {
    let mut removed = remove_segments_from_table(doc.as_table_mut(), &field.segments);
    if field.is_group_toggle {
        if field.default_value.as_bool() == Some(true) {
            removed |= remove_from_plugins_disabled(doc.as_table_mut(), &field.segments[1]);
        }
        // Always remove `[plugins]\n<group> = true|false` boolean shorthand regardless of default.
        removed |= remove_plugin_bool_shorthand(doc.as_table_mut(), &field.segments[1]);
    }
    removed
}

fn remove_from_plugins_disabled(root: &mut Table, group_name: &str) -> bool {
    let mut removed = false;
    let mut prune_disabled = false;
    if let Some(Item::Table(plugins)) = root.get_mut("plugins") {
        let key_has_comment = plugins
            .key("disabled")
            .is_some_and(|k| decor_has_comment(k.leaf_decor()));
        if let Some(Item::Value(TomlVal::Array(arr))) = plugins.get_mut("disabled") {
            let mut idx = 0;
            while idx < arr.len() {
                if arr.get(idx).and_then(TomlVal::as_str).map(str::trim) == Some(group_name) {
                    arr.remove(idx);
                    removed = true;
                } else {
                    idx += 1;
                }
            }
            prune_disabled =
                removed && arr.is_empty() && !key_has_comment && !decor_has_comment(arr.decor());
        }
        if prune_disabled {
            plugins.remove("disabled");
        }
    }
    if removed
        && root
            .get("plugins")
            .and_then(Item::as_table)
            .is_some_and(table_can_be_pruned)
    {
        root.remove("plugins");
    }
    removed
}

fn remove_plugin_bool_shorthand(root: &mut Table, group_name: &str) -> bool {
    let mut removed = false;
    if let Some(Item::Table(plugins)) = root.get_mut("plugins") {
        if plugins.get(group_name).and_then(Item::as_bool).is_some() {
            plugins.remove(group_name);
            removed = true;
        }
    }
    if removed
        && root
            .get("plugins")
            .and_then(Item::as_table)
            .is_some_and(table_can_be_pruned)
    {
        root.remove("plugins");
    }
    removed
}

fn remove_segments_from_table(tbl: &mut Table, segments: &[String]) -> bool {
    let Some((head, tail)) = segments.split_first() else {
        return false;
    };
    if tail.is_empty() {
        return match tbl.get(head) {
            Some(Item::Table(sub)) if decor_has_comment(sub.decor()) => {
                // Clear keys inside a user-commented sub-table while preserving its commented header.
                if let Some(Item::Table(sub_mut)) = tbl.get_mut(head) {
                    let was_non_empty = !sub_mut.is_empty();
                    sub_mut.clear();
                    was_non_empty
                } else {
                    false
                }
            }
            Some(_) => tbl.remove(head).is_some(),
            None => false,
        };
    }

    let (removed, should_prune) = match tbl.get_mut(head) {
        Some(Item::Table(sub)) => {
            let r = remove_segments_from_table(sub, tail);
            let p = r && table_can_be_pruned(sub);
            (r, p)
        }
        Some(Item::Value(TomlVal::InlineTable(itbl))) => {
            let r = remove_segments_from_inline_table(itbl, tail);
            let p = r && inline_table_can_be_pruned(itbl);
            (r, p)
        }
        _ => (false, false),
    };
    if should_prune {
        tbl.remove(head);
    }
    removed
}

fn remove_segments_from_inline_table(itbl: &mut InlineTable, segments: &[String]) -> bool {
    let Some((head, tail)) = segments.split_first() else {
        return false;
    };
    if tail.is_empty() {
        return itbl.remove(head).is_some();
    }
    let (removed, should_prune) = match itbl.get_mut(head) {
        Some(TomlVal::InlineTable(sub)) => {
            let r = remove_segments_from_inline_table(sub, tail);
            let p = r && inline_table_can_be_pruned(sub);
            (r, p)
        }
        _ => (false, false),
    };
    if should_prune {
        itbl.remove(head);
    }
    removed
}

fn doc_has_segments(tbl: &Table, segments: &[String]) -> bool {
    let Some((head, tail)) = segments.split_first() else {
        return false;
    };
    let Some(item) = tbl.get(head) else {
        return false;
    };
    if tail.is_empty() {
        return true;
    }
    match item {
        Item::Table(sub) => doc_has_segments(sub, tail),
        Item::Value(TomlVal::InlineTable(itbl)) => inline_has_segments(itbl, tail),
        _ => false,
    }
}

fn inline_has_segments(itbl: &InlineTable, segments: &[String]) -> bool {
    let Some((head, tail)) = segments.split_first() else {
        return false;
    };
    let Some(v) = itbl.get(head) else {
        return false;
    };
    if tail.is_empty() {
        return true;
    }
    match v {
        TomlVal::InlineTable(sub) => inline_has_segments(sub, tail),
        _ => false,
    }
}

/// Recursively checks whether the existing TOML item at `segments` (or any descendant across
/// `Table`, `InlineTable`, nested `Array`, and `ArrayOfTables`) holds a secret key/leaf.
fn doc_subtree_contains_secret(
    root: &Table,
    segments: &[String],
    catalog: &SettingsCatalog,
) -> bool {
    let mut prefix = Vec::with_capacity(segments.len() + 4);
    doc_subtree_contains_secret_in_table(root, segments, &mut prefix, catalog)
}

fn doc_subtree_contains_secret_in_table(
    tbl: &Table,
    remaining: &[String],
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) -> bool {
    let Some((head, tail)) = remaining.split_first() else {
        return table_subtree_contains_secret(tbl, prefix, catalog);
    };
    let Some(item) = tbl.get(head) else {
        return false;
    };
    prefix.push(head.clone());
    let hit = if is_secret_setting_key(head) || catalog.is_secret_segments(prefix) {
        true
    } else if tail.is_empty() {
        item_subtree_contains_secret(item, prefix, catalog)
    } else {
        match item {
            Item::Table(sub) => doc_subtree_contains_secret_in_table(sub, tail, prefix, catalog),
            Item::Value(TomlVal::InlineTable(sub)) => {
                doc_subtree_contains_secret_in_inline(sub, tail, prefix, catalog)
            }
            _ => false,
        }
    };
    prefix.pop();
    hit
}

fn doc_subtree_contains_secret_in_inline(
    itbl: &InlineTable,
    remaining: &[String],
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) -> bool {
    let Some((head, tail)) = remaining.split_first() else {
        return inline_subtree_contains_secret(itbl, prefix, catalog);
    };
    let Some(v) = itbl.get(head) else {
        return false;
    };
    prefix.push(head.clone());
    let hit = if is_secret_setting_key(head) || catalog.is_secret_segments(prefix) {
        true
    } else if tail.is_empty() {
        value_subtree_contains_secret(v, prefix, catalog)
    } else if let TomlVal::InlineTable(sub) = v {
        doc_subtree_contains_secret_in_inline(sub, tail, prefix, catalog)
    } else {
        false
    };
    prefix.pop();
    hit
}

fn item_subtree_contains_secret(
    item: &Item,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) -> bool {
    match item {
        Item::Table(sub) => table_subtree_contains_secret(sub, prefix, catalog),
        Item::ArrayOfTables(aot) => aot
            .iter()
            .any(|sub| table_subtree_contains_secret(sub, prefix, catalog)),
        Item::Value(v) => value_subtree_contains_secret(v, prefix, catalog),
        Item::None => false,
    }
}

fn value_subtree_contains_secret(
    v: &TomlVal,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) -> bool {
    match v {
        TomlVal::InlineTable(it) => inline_subtree_contains_secret(it, prefix, catalog),
        TomlVal::Array(arr) => arr
            .iter()
            .any(|elem| value_subtree_contains_secret(elem, prefix, catalog)),
        _ => false,
    }
}

fn table_subtree_contains_secret(
    tbl: &Table,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) -> bool {
    for (k, item) in tbl.iter() {
        prefix.push(k.to_string());
        let hit = is_secret_setting_key(k)
            || catalog.is_secret_segments(prefix)
            || item_subtree_contains_secret(item, prefix, catalog);
        prefix.pop();
        if hit {
            return true;
        }
    }
    false
}

fn inline_subtree_contains_secret(
    itbl: &InlineTable,
    prefix: &mut Vec<String>,
    catalog: &SettingsCatalog,
) -> bool {
    for (k, v) in itbl.iter() {
        prefix.push(k.to_string());
        let hit = is_secret_setting_key(k)
            || catalog.is_secret_segments(prefix)
            || value_subtree_contains_secret(v, prefix, catalog);
        prefix.pop();
        if hit {
            return true;
        }
    }
    false
}

fn is_protected_dynamic_section_key(
    section_segments: &[String],
    key: &str,
    child_sections: &BTreeSet<String>,
) -> bool {
    if child_sections.contains(key) {
        return true;
    }
    section_segments.len() == 2
        && section_segments[0] == "plugins"
        && !RESERVED_PLUGINS_TABLE_KEYS.contains(&section_segments[1].as_str())
        && is_plugin_host_policy_key(key)
}

fn dynamic_section_entries_contain_secret(
    root: &Table,
    section_segments: &[String],
    child_sections: &BTreeSet<String>,
    catalog: &SettingsCatalog,
) -> bool {
    let mut keys: Vec<String> = Vec::new();
    collect_dynamic_section_keys(root, section_segments, child_sections, &mut keys);
    for k in keys {
        let mut entry_segs = section_segments.to_vec();
        entry_segs.push(k);
        if doc_subtree_contains_secret(root, &entry_segs, catalog) {
            return true;
        }
    }
    false
}

fn collect_dynamic_section_keys(
    tbl: &Table,
    remaining: &[String],
    child_sections: &BTreeSet<String>,
    out: &mut Vec<String>,
) {
    fn walk(
        tbl: &Table,
        section_segments: &[String],
        remaining: &[String],
        child_sections: &BTreeSet<String>,
        out: &mut Vec<String>,
    ) {
        let Some((head, tail)) = remaining.split_first() else {
            for (k, _) in tbl.iter() {
                if !is_protected_dynamic_section_key(section_segments, k, child_sections) {
                    out.push(k.to_string());
                }
            }
            return;
        };
        match tbl.get(head) {
            Some(Item::Table(sub)) => walk(sub, section_segments, tail, child_sections, out),
            Some(Item::Value(TomlVal::InlineTable(sub))) => {
                walk_inline(sub, section_segments, tail, child_sections, out);
            }
            _ => {}
        }
    }
    fn walk_inline(
        itbl: &InlineTable,
        section_segments: &[String],
        remaining: &[String],
        child_sections: &BTreeSet<String>,
        out: &mut Vec<String>,
    ) {
        let Some((head, tail)) = remaining.split_first() else {
            for (k, _) in itbl.iter() {
                if !is_protected_dynamic_section_key(section_segments, k, child_sections) {
                    out.push(k.to_string());
                }
            }
            return;
        };
        if let Some(TomlVal::InlineTable(sub)) = itbl.get(head) {
            walk_inline(sub, section_segments, tail, child_sections, out);
        }
    }
    walk(tbl, remaining, remaining, child_sections, out);
}

fn clear_pure_dynamic_section_entries(
    root: &mut Table,
    section_segments: &[String],
    child_sections: &BTreeSet<String>,
) -> bool {
    let mut keys = Vec::new();
    collect_dynamic_section_keys(root, section_segments, child_sections, &mut keys);
    let mut removed = false;
    for k in keys {
        let mut entry_segs = section_segments.to_vec();
        entry_segs.push(k);
        removed |= remove_segments_from_table(root, &entry_segs);
    }
    removed
}

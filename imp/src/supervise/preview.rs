//! Optional `packages/imp` tool catalog, RBAC/approval gate, and isolated preview
//! process manager with fail-closed primary-triad bounds and bounded TTL reaping
//! (`specs/self-update-and-hot-reload.md` §2.3, `INV-UPD-11`, `T-UPD-11`).

use super::{
    bootstrap_layout_dirs_and_secrets, bootstrap_zero_config, build_upgrade_status_snapshot,
    ensure_private_dir_strict, now_epoch_ms, open_sqlite_store_at, prepare_self_update,
    scrub_update_log_line, send_supervise_request, spawn_agent_process, spawn_state_process,
    spawn_ui_process, CandidateSource, ManagedChild, SelfUpdateOpts, SuperviseLayout,
    SuperviseRequest, SuperviseResponse, STATE_READYZ_TIMEOUT, UI_READYZ_TIMEOUT,
};
use crate::default_config::{DEFAULT_UI_BIND, DEFAULT_UI_PORT};
use crate::pkg::{
    install_package, list_packages, read_lockfile, read_packages_config, uninstall_package,
    ImpUiManifestValidator, InstallOpts, PkgPaths, UninstallOpts,
};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::{
    is_lower_sha256_hex, parse_package_manifest_str, validate_package_manifest,
    validate_slot_submanifest, SlotKind, TrustRing, PACKAGE_MANIFEST_FILE,
};
use impromptu_core::plugin::ToolDecl;
use impromptu_core::tool::DoorClass;
use impromptu_services::auto_update::{read_update_catalog_from_store, wait_for_readyz};
use impromptu_store::{is_human_principal, sha256_hex_json};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::{Builder as TempDirBuilder, TempDir};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const IMP_PACKAGE_NAME: &str = "imp";
pub const IMP_TOOL_SLOT_ID: &str = "control";
pub const IMP_TOOL_SLOT_ADDR: &str = "tool/control";

pub const DEFAULT_PREVIEW_TTL: Duration = Duration::from_secs(300);
pub const MAX_PREVIEW_TTL: Duration = Duration::from_secs(3600);
pub const DEFAULT_MAX_PREVIEWS: usize = 8;
const MAX_APPLY_SOAK_SECS: u64 = 600;

/// Authorization tier for an optional `packages/imp` tool (`§2.3`, `INV-UPD-11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpToolAuthTier {
    /// Any authenticated principal (zero host mutation).
    ReadOnly,
    /// Non-guest principals (`Owner`, `Member`, `Agent`) scoped to isolated previews.
    IsolatedPreview,
    /// Verified human `Owner` or trusted local protocol (never `Member` or `Guest`).
    OwnerOrTrustedProtocol,
    /// Strictly verified human `Owner` + `approval_ref` + canonical `params_sha256`.
    OwnerOneWay,
}

/// Static contract entry for one `packages/imp` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImpToolSpec {
    pub name: &'static str,
    pub door: DoorClass,
    pub auth: ImpToolAuthTier,
}

/// Canonical 13-tool inventory of `packages/imp` (`specs/self-update-and-hot-reload.md` §2.3).
pub const IMP_PACKAGE_TOOLS: [ImpToolSpec; 13] = [
    ImpToolSpec { name: "imp.status", door: DoorClass::Read, auth: ImpToolAuthTier::ReadOnly },
    ImpToolSpec { name: "imp.ps", door: DoorClass::Read, auth: ImpToolAuthTier::ReadOnly },
    ImpToolSpec {
        name: "imp.update_check",
        door: DoorClass::Read,
        auth: ImpToolAuthTier::ReadOnly,
    },
    ImpToolSpec { name: "imp.pkg_list", door: DoorClass::Read, auth: ImpToolAuthTier::ReadOnly },
    ImpToolSpec {
        name: "imp.start_state",
        door: DoorClass::TwoWay,
        auth: ImpToolAuthTier::IsolatedPreview,
    },
    ImpToolSpec {
        name: "imp.start_ui",
        door: DoorClass::TwoWay,
        auth: ImpToolAuthTier::IsolatedPreview,
    },
    ImpToolSpec {
        name: "imp.start_agent",
        door: DoorClass::TwoWay,
        auth: ImpToolAuthTier::IsolatedPreview,
    },
    ImpToolSpec {
        name: "imp.stop",
        door: DoorClass::TwoWay,
        auth: ImpToolAuthTier::IsolatedPreview,
    },
    ImpToolSpec {
        name: "imp.update_stage",
        door: DoorClass::TwoWay,
        auth: ImpToolAuthTier::OwnerOrTrustedProtocol,
    },
    ImpToolSpec {
        name: "imp.restart",
        door: DoorClass::OneWay,
        auth: ImpToolAuthTier::OwnerOneWay,
    },
    ImpToolSpec {
        name: "imp.update_apply",
        door: DoorClass::OneWay,
        auth: ImpToolAuthTier::OwnerOneWay,
    },
    ImpToolSpec {
        name: "imp.pkg_install",
        door: DoorClass::OneWay,
        auth: ImpToolAuthTier::OwnerOneWay,
    },
    ImpToolSpec {
        name: "imp.pkg_uninstall",
        door: DoorClass::OneWay,
        auth: ImpToolAuthTier::OwnerOneWay,
    },
];

pub fn lookup_imp_tool(name: &str) -> Option<&'static ImpToolSpec> {
    IMP_PACKAGE_TOOLS.iter().find(|spec| spec.name == name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImpToolErrorCode {
    #[serde(rename = "E_PKG_DISABLED")]
    PackageDisabled,
    #[serde(rename = "E_UNKNOWN_TOOL")]
    UnknownTool,
    #[serde(rename = "E_FORBIDDEN")]
    Forbidden,
    #[serde(rename = "E_APPROVAL_REQUIRED")]
    ApprovalRequired,
    #[serde(rename = "E_PREVIEW_PRIMARY_REJECTED")]
    PrimaryTargetRejected,
    #[serde(rename = "E_PREVIEW_INVALID_BOUNDS")]
    InvalidBounds,
    #[serde(rename = "E_PREVIEW_CAPACITY_EXCEEDED")]
    CapacityExceeded,
    #[serde(rename = "E_PREVIEW_NOT_FOUND")]
    NotFound,
    #[serde(rename = "E_INVALID_PARAMS")]
    InvalidParams,
    #[serde(rename = "E_PREVIEW_EXEC_FAILED")]
    ExecutionFailed,
}

impl ImpToolErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PackageDisabled => "E_PKG_DISABLED",
            Self::UnknownTool => "E_UNKNOWN_TOOL",
            Self::Forbidden => "E_FORBIDDEN",
            Self::ApprovalRequired => "E_APPROVAL_REQUIRED",
            Self::PrimaryTargetRejected => "E_PREVIEW_PRIMARY_REJECTED",
            Self::InvalidBounds => "E_PREVIEW_INVALID_BOUNDS",
            Self::CapacityExceeded => "E_PREVIEW_CAPACITY_EXCEEDED",
            Self::NotFound => "E_PREVIEW_NOT_FOUND",
            Self::InvalidParams => "E_INVALID_PARAMS",
            Self::ExecutionFailed => "E_PREVIEW_EXEC_FAILED",
        }
    }

    pub const fn http_status(self) -> u16 {
        match self {
            Self::Forbidden | Self::ApprovalRequired | Self::PrimaryTargetRejected => 403,
            Self::PackageDisabled | Self::UnknownTool | Self::NotFound => 404,
            Self::InvalidBounds | Self::InvalidParams => 400,
            Self::CapacityExceeded => 429,
            Self::ExecutionFailed => 500,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpToolError {
    pub code: ImpToolErrorCode,
    pub message: String,
}

impl ImpToolError {
    pub fn new(code: ImpToolErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: scrub_update_log_line(&message.into()) }
    }
}

impl fmt::Display for ImpToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ImpToolError {}

/// Host-verified RBAC role of the caller invoking a `packages/imp` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpCallerRole {
    Owner,
    Member,
    Guest,
    Agent,
}

/// Host-verified `<imp-confirm-gate>` approval bound to a `one_way` tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneWayToolApproval {
    pub approval_ref: String,
    pub approved_by: String,
    pub params_sha256: String,
}

/// Host-authenticated caller identity (never parsed from untrusted tool arguments).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpToolCaller {
    pub principal: String,
    pub role: ImpCallerRole,
    pub trusted_local_protocol: bool,
    pub approval: Option<OneWayToolApproval>,
}

impl ImpToolCaller {
    pub fn new(principal: impl Into<String>, role: ImpCallerRole) -> Self {
        Self {
            principal: principal.into(),
            role,
            trusted_local_protocol: false,
            approval: None,
        }
    }

    pub fn with_trusted_local_protocol(mut self, trusted: bool) -> Self {
        self.trusted_local_protocol = trusted;
        self
    }

    pub fn with_approval(mut self, approval: OneWayToolApproval) -> Self {
        self.approval = Some(approval);
        self
    }

    pub fn is_verified_owner(&self) -> bool {
        self.role == ImpCallerRole::Owner && is_human_principal(self.principal.trim())
    }
}

fn validate_principal(raw: &str) -> Result<String, ImpToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw || trimmed.chars().any(char::is_control) {
        return Err(ImpToolError::new(
            ImpToolErrorCode::Forbidden,
            "caller principal must be non-empty, trimmed, and free of control characters",
        ));
    }
    Ok(trimmed.to_string())
}

fn strip_approval_fields(params: &Value) -> Value {
    match params {
        Value::Object(map) => {
            let mut stripped = map.clone();
            stripped.remove("approval_ref");
            stripped.remove("params_sha256");
            Value::Object(stripped)
        }
        other => other.clone(),
    }
}

/// Computes the canonical SHA-256 hex digest of a `one_way` tool's action parameters,
/// excluding the inline `approval_ref` and `params_sha256` envelope fields.
pub fn canonical_action_params_sha256(params: &Value) -> String {
    sha256_hex_json(&strip_approval_fields(params))
}

fn verify_inline_approval_field(
    params: &Value,
    key: &str,
    expected: &str,
) -> Result<(), ImpToolError> {
    let Some(obj) = params.as_object() else {
        return Ok(());
    };
    if let Some(val) = obj.get(key) {
        let Some(s) = val.as_str() else {
            return Err(ImpToolError::new(
                ImpToolErrorCode::ApprovalRequired,
                format!("inline '{key}' must be a string"),
            ));
        };
        if s != expected {
            return Err(ImpToolError::new(
                ImpToolErrorCode::ApprovalRequired,
                format!("inline '{key}' does not match verified host approval"),
            ));
        }
    }
    Ok(())
}

/// Fail-closed authorization check for a `packages/imp` tool invocation (`INV-UPD-01`, `INV-UPD-11`).
pub fn authorize_imp_tool(
    tool_name: &str,
    caller: &ImpToolCaller,
    params: &Value,
) -> Result<&'static ImpToolSpec, ImpToolError> {
    let principal = validate_principal(&caller.principal)?;
    let spec = lookup_imp_tool(tool_name).ok_or_else(|| {
        ImpToolError::new(
            ImpToolErrorCode::UnknownTool,
            format!("unknown packages/imp tool '{tool_name}'"),
        )
    })?;
    match spec.auth {
        ImpToolAuthTier::ReadOnly => Ok(spec),
        ImpToolAuthTier::IsolatedPreview => {
            if caller.role == ImpCallerRole::Guest {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::Forbidden,
                    format!("guest principal '{principal}' cannot invoke '{tool_name}'"),
                ));
            }
            Ok(spec)
        }
        ImpToolAuthTier::OwnerOrTrustedProtocol => {
            let trusted_agent =
                caller.trusted_local_protocol && caller.role == ImpCallerRole::Agent;
            if caller.is_verified_owner() || trusted_agent {
                Ok(spec)
            } else {
                Err(ImpToolError::new(
                    ImpToolErrorCode::Forbidden,
                    format!(
                        "'{tool_name}' requires a verified human Owner or trusted local protocol (rejected '{principal}')"
                    ),
                ))
            }
        }
        ImpToolAuthTier::OwnerOneWay => {
            if !caller.is_verified_owner() {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::ApprovalRequired,
                    format!(
                        "403: one_way tool '{tool_name}' strictly requires a verified human Owner principal (rejected '{principal}')"
                    ),
                ));
            }
            let approval = caller.approval.as_ref().ok_or_else(|| {
                ImpToolError::new(
                    ImpToolErrorCode::ApprovalRequired,
                    format!("403: one_way tool '{tool_name}' requires verified approval_ref"),
                )
            })?;
            let ref_id = approval.approval_ref.trim();
            if ref_id.is_empty()
                || ref_id != approval.approval_ref
                || ref_id.chars().any(char::is_control)
            {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::ApprovalRequired,
                    format!("403: one_way tool '{tool_name}' has invalid approval_ref"),
                ));
            }
            if approval.approved_by != principal || !is_human_principal(&approval.approved_by) {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::ApprovalRequired,
                    format!(
                        "403: one_way tool '{tool_name}' approved_by '{}' does not match Owner '{principal}'",
                        approval.approved_by
                    ),
                ));
            }
            let expected_hash = canonical_action_params_sha256(params);
            if !is_lower_sha256_hex(&approval.params_sha256)
                || approval.params_sha256 != expected_hash
            {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::ApprovalRequired,
                    format!(
                        "403: one_way tool '{tool_name}' params_sha256 does not match canonical action parameters"
                    ),
                ));
            }
            verify_inline_approval_field(params, "approval_ref", ref_id)?;
            verify_inline_approval_field(params, "params_sha256", &expected_hash)?;
            Ok(spec)
        }
    }
}

/// Returns the currently exposed `imp.*` [`ToolDecl`]s from an installed, enabled
/// `packages/imp` package under `paths` (`INV-UPD-11`).
///
/// Returns an empty list whenever `packages/imp` is omitted, uninstalled, disabled
/// (including `default_enabled = false` before opt-in), or has its `tool/*` slot disabled.
/// Fails closed on malformed lockfiles/configs/manifests or any door-class mismatch.
pub fn exposed_imp_package_tools(paths: &PkgPaths) -> Result<Vec<ToolDecl>, ImpToolError> {
    let lock = read_lockfile(&paths.lockfile_path)
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string()))?;
    if !lock.package.iter().any(|p| p.name == IMP_PACKAGE_NAME) {
        return Ok(Vec::new());
    }
    let pkg_dir = paths.package_dir(IMP_PACKAGE_NAME);
    let manifest_path = pkg_dir.join(PACKAGE_MANIFEST_FILE);
    match fs::symlink_metadata(&manifest_path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!(
                    "package manifest '{}' must be a regular non-symlink file",
                    manifest_path.display()
                ),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("failed inspecting '{}': {e}", manifest_path.display()),
            ));
        }
    }
    let raw_manifest = fs::read_to_string(&manifest_path).map_err(|e| {
        ImpToolError::new(
            ImpToolErrorCode::ExecutionFailed,
            format!("failed reading '{}': {e}", manifest_path.display()),
        )
    })?;
    let manifest = parse_package_manifest_str(&raw_manifest)
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string()))?;
    validate_package_manifest(&manifest, TrustRing::Ring1a, &[], false)
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string()))?;
    if manifest.name != IMP_PACKAGE_NAME {
        return Err(ImpToolError::new(
            ImpToolErrorCode::ExecutionFailed,
            format!(
                "expected package name '{IMP_PACKAGE_NAME}', found '{}'",
                manifest.name
            ),
        ));
    }
    let cfg = read_packages_config(&paths.config_path)
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string()))?;
    let pkg_cfg = cfg.packages.get(IMP_PACKAGE_NAME);
    let pkg_enabled = pkg_cfg
        .and_then(|c| c.enabled)
        .unwrap_or_else(|| manifest.default_enabled.unwrap_or(false));
    if !pkg_enabled {
        return Ok(Vec::new());
    }

    let mut seen = BTreeSet::new();
    let mut exposed = Vec::new();
    for slot in &manifest.slots.tool {
        let addr = format!("tool/{}", slot.id);
        let slot_enabled = pkg_cfg
            .and_then(|c| c.slots.get(&addr).copied())
            .unwrap_or(slot.default_enabled);
        if !slot_enabled {
            continue;
        }
        let sub_path = pkg_dir.join(&slot.manifest);
        let meta = fs::symlink_metadata(&sub_path).map_err(|e| {
            ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("failed inspecting '{}': {e}", sub_path.display()),
            )
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("slot manifest '{}' must be a regular non-symlink file", sub_path.display()),
            ));
        }
        let raw_sub = fs::read_to_string(&sub_path).map_err(|e| {
            ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("failed reading '{}': {e}", sub_path.display()),
            )
        })?;
        let sub = validate_slot_submanifest(
            &manifest,
            SlotKind::Tool,
            Some(&slot.id),
            None,
            TrustRing::Ring1a,
            &raw_sub,
        )
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string()))?;
        for tool in sub.tools {
            let spec = lookup_imp_tool(&tool.name).ok_or_else(|| {
                ImpToolError::new(
                    ImpToolErrorCode::ExecutionFailed,
                    format!("packages/imp declares unexpected tool '{}'", tool.name),
                )
            })?;
            if tool.door.as_deref() != Some(spec.door.as_str()) {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::ExecutionFailed,
                    format!(
                        "packages/imp tool '{}' door '{:?}' violates required '{}'",
                        tool.name,
                        tool.door,
                        spec.door.as_str()
                    ),
                ));
            }
            if !seen.insert(tool.name.clone()) {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::ExecutionFailed,
                    format!("packages/imp declares duplicate tool '{}'", tool.name),
                ));
            }
            exposed.push(tool);
        }
    }
    Ok(exposed)
}

/// Resolves `raw` to an absolute normalized path, resolving symlinks on every existing
/// prefix component and rejecting dangling symlinks and control characters fail-closed.
fn normalize_path_strict(raw: &Path) -> Result<PathBuf, ImpToolError> {
    if raw.as_os_str().is_empty() {
        return Err(ImpToolError::new(
            ImpToolErrorCode::InvalidBounds,
            "preview path must not be empty",
        ));
    }
    if raw.to_string_lossy().chars().any(char::is_control) {
        return Err(ImpToolError::new(
            ImpToolErrorCode::InvalidBounds,
            "preview path must not contain control characters",
        ));
    }
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| {
                ImpToolError::new(
                    ImpToolErrorCode::InvalidBounds,
                    format!("failed to resolve current directory for relative path: {e}"),
                )
            })?
            .join(raw)
    };

    let mut cur = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if cur.exists() {
                    cur = fs::canonicalize(&cur).map_err(|e| {
                        ImpToolError::new(
                            ImpToolErrorCode::PrimaryTargetRejected,
                            format!("failed to canonicalize '{}': {e}", cur.display()),
                        )
                    })?;
                }
                cur.pop();
            }
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        cur = fs::canonicalize(&cur).map_err(|e| {
                            ImpToolError::new(
                                ImpToolErrorCode::PrimaryTargetRejected,
                                format!(
                                    "refusing dangling or unresolvable symlink '{}': {e}",
                                    cur.display()
                                ),
                            )
                        })?;
                    }
                    Ok(_) => {}
                    Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    }
                    Err(e) => {
                        return Err(ImpToolError::new(
                            ImpToolErrorCode::InvalidBounds,
                            format!("failed inspecting path '{}': {e}", cur.display()),
                        ));
                    }
                }
            }
        }
    }
    Ok(cur)
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

fn parse_loopback_http_url(raw: &str) -> Result<(String, u16), ImpToolError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|e| {
        ImpToolError::new(ImpToolErrorCode::InvalidBounds, format!("invalid URL '{trimmed}': {e}"))
    })?;
    if parsed.scheme() != "http" {
        return Err(ImpToolError::new(
            ImpToolErrorCode::InvalidBounds,
            format!("preview URL must use http:// loopback scheme (got '{}')", parsed.scheme()),
        ));
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ImpToolError::new(
            ImpToolErrorCode::InvalidBounds,
            "preview URL must not contain userinfo, query, or fragment",
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        ImpToolError::new(ImpToolErrorCode::InvalidBounds, "preview URL is missing host")
    })?;
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if !is_loopback_host(bare_host) {
        return Err(ImpToolError::new(
            ImpToolErrorCode::InvalidBounds,
            format!("preview URL host '{host}' must be loopback"),
        ));
    }
    let port = parsed.port().filter(|&p| p != 0).ok_or_else(|| {
        ImpToolError::new(
            ImpToolErrorCode::InvalidBounds,
            "preview URL must specify an explicit non-zero port",
        )
    })?;
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return Err(ImpToolError::new(
            ImpToolErrorCode::InvalidBounds,
            format!("preview URL must not carry a path prefix (got '{}')", parsed.path()),
        ));
    }
    Ok((format!("http://{host}:{port}"), port))
}

/// Fail-closed isolation policy preventing `packages/imp` previews from ever binding
/// or touching primary triad paths or ports (`INV-UPD-11`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewBounds {
    primary_paths: Vec<PathBuf>,
    primary_ports: BTreeSet<u16>,
    sandbox_root: PathBuf,
    max_ttl: Duration,
    max_previews: usize,
}

impl PreviewBounds {
    pub fn from_layout(
        layout: &SuperviseLayout,
        sandbox_root: impl AsRef<Path>,
    ) -> Result<Self, ImpToolError> {
        let mut raw_paths: Vec<&Path> = vec![
            &layout.state_dir,
            &layout.config_dir,
            &layout.store_path,
            &layout.slots_dir,
            &layout.run_dir,
            &layout.backups_dir,
            &layout.logs_dir,
            &layout.supervise_sock,
        ];
        if let Some(parent) = layout.store_path.parent() {
            if !parent.as_os_str().is_empty() && parent != Path::new("/") {
                raw_paths.push(parent);
            }
        }
        if let Some(ref cfg) = layout.config_path {
            raw_paths.push(cfg);
        }

        let mut primary_set = BTreeSet::new();
        for p in raw_paths {
            primary_set.insert(normalize_path_strict(p)?);
        }
        let mut primary_ports = BTreeSet::new();
        primary_ports.insert(DEFAULT_UI_PORT);
        if layout.ui_port != 0 {
            primary_ports.insert(layout.ui_port);
        }

        let mut bounds = Self {
            primary_paths: primary_set.into_iter().collect(),
            primary_ports,
            sandbox_root: PathBuf::new(),
            max_ttl: MAX_PREVIEW_TTL,
            max_previews: DEFAULT_MAX_PREVIEWS,
        };
        bounds.sandbox_root = bounds.validate_isolated_path(sandbox_root.as_ref())?;
        Ok(bounds)
    }

    pub fn with_primary_port(mut self, port: u16) -> Self {
        self.record_primary_port(port);
        self
    }

    pub fn with_primary_url(mut self, url: &str) -> Result<Self, ImpToolError> {
        self.record_primary_url(url)?;
        Ok(self)
    }

    pub fn with_max_ttl(mut self, max_ttl: Duration) -> Result<Self, ImpToolError> {
        if max_ttl.is_zero() || max_ttl > MAX_PREVIEW_TTL {
            return Err(ImpToolError::new(
                ImpToolErrorCode::InvalidBounds,
                format!(
                    "max_ttl must be in (0, {}s] (got {:?})",
                    MAX_PREVIEW_TTL.as_secs(),
                    max_ttl
                ),
            ));
        }
        self.max_ttl = max_ttl;
        Ok(self)
    }

    pub fn with_max_previews(mut self, max_previews: usize) -> Result<Self, ImpToolError> {
        if max_previews == 0 {
            return Err(ImpToolError::new(
                ImpToolErrorCode::InvalidBounds,
                "max_previews must be at least 1",
            ));
        }
        self.max_previews = max_previews;
        Ok(self)
    }

    pub fn record_primary_port(&mut self, port: u16) {
        if port != 0 {
            self.primary_ports.insert(port);
        }
    }

    pub fn record_primary_url(&mut self, url: &str) -> Result<(), ImpToolError> {
        let parsed = Url::parse(url.trim()).map_err(|e| {
            ImpToolError::new(
                ImpToolErrorCode::InvalidBounds,
                format!("invalid primary triad URL '{url}': {e}"),
            )
        })?;
        if let Some(port) = parsed.port_or_known_default() {
            self.record_primary_port(port);
        }
        Ok(())
    }

    pub fn sandbox_root(&self) -> &Path {
        &self.sandbox_root
    }

    pub fn primary_ports(&self) -> &BTreeSet<u16> {
        &self.primary_ports
    }

    pub fn max_ttl(&self) -> Duration {
        self.max_ttl
    }

    pub fn max_previews(&self) -> usize {
        self.max_previews
    }

    /// Rejects any path equal to, inside, or an ancestor of a primary triad path
    /// (including through symlinks, relative paths, or `..` segments).
    pub fn validate_isolated_path(&self, raw: &Path) -> Result<PathBuf, ImpToolError> {
        let resolved = normalize_path_strict(raw)?;
        for primary in &self.primary_paths {
            if paths_overlap(&resolved, primary) {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::PrimaryTargetRejected,
                    format!(
                        "preview path '{}' overlaps protected primary triad path '{}'",
                        resolved.display(),
                        primary.display()
                    ),
                ));
            }
        }
        Ok(resolved)
    }

    /// Enforces strictly ephemeral port selection (`None` or `Some(0)`), rejecting
    /// primary triad ports with `E_PREVIEW_PRIMARY_REJECTED` and other fixed ports
    /// with `E_PREVIEW_INVALID_BOUNDS`.
    pub fn validate_ephemeral_port(&self, requested: Option<u16>) -> Result<u16, ImpToolError> {
        match requested {
            None | Some(0) => Ok(0),
            Some(port) if self.primary_ports.contains(&port) => Err(ImpToolError::new(
                ImpToolErrorCode::PrimaryTargetRejected,
                format!("preview port {port} targets a protected primary triad port"),
            )),
            Some(port) => Err(ImpToolError::new(
                ImpToolErrorCode::InvalidBounds,
                format!("preview processes must bind ephemeral port 0 (rejected fixed port {port})"),
            )),
        }
    }

    /// Validates that a preview `store_url` or bound listener URL is loopback HTTP
    /// and does not target any protected primary triad port.
    pub fn validate_preview_url(&self, raw: &str) -> Result<(String, u16), ImpToolError> {
        let (normalized, port) = parse_loopback_http_url(raw)?;
        if self.primary_ports.contains(&port) {
            return Err(ImpToolError::new(
                ImpToolErrorCode::PrimaryTargetRejected,
                format!("preview URL '{normalized}' targets protected primary triad port {port}"),
            ));
        }
        Ok((normalized, port))
    }

    pub fn validate_ttl(&self, requested: Option<Duration>) -> Result<Duration, ImpToolError> {
        match requested {
            None => Ok(DEFAULT_PREVIEW_TTL.min(self.max_ttl)),
            Some(ttl) if ttl.is_zero() || ttl > self.max_ttl => Err(ImpToolError::new(
                ImpToolErrorCode::InvalidBounds,
                format!(
                    "preview TTL must be in (0, {}s] (got {:?})",
                    self.max_ttl.as_secs(),
                    ttl
                ),
            )),
            Some(ttl) => Ok(ttl),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewKind {
    State,
    Ui,
    Agent,
}

impl PreviewKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Ui => "ui",
            Self::Agent => "agent",
        }
    }

    const fn stop_rank(self) -> u8 {
        match self {
            Self::Agent => 0,
            Self::Ui => 1,
            Self::State => 2,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PreviewStartRequest {
    pub owner_principal: String,
    pub caller_is_owner: bool,
    pub data_dir: Option<PathBuf>,
    pub store_path: Option<PathBuf>,
    pub store_url: Option<String>,
    pub port: Option<u16>,
    pub ttl: Option<Duration>,
}

/// Public, secret-free snapshot of a tracked isolated preview process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSnapshot {
    pub preview_id: String,
    pub kind: PreviewKind,
    pub owner_principal: String,
    pub data_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub running: bool,
    pub ready: bool,
    pub started_at_ms: u64,
    pub expires_at_ms: u64,
    pub ttl_ms: u64,
}

struct PreviewEntry {
    id: String,
    kind: PreviewKind,
    owner_principal: String,
    data_dir: PathBuf,
    store_path: Option<PathBuf>,
    url: Option<String>,
    port: Option<u16>,
    started_at_ms: u64,
    expires_at_ms: u64,
    ttl_ms: u64,
    deadline: Instant,
    agent_token: Option<Zeroizing<String>>,
    child: ManagedChild,
    // Declared after `child` so temporary directories are removed only after process exit.
    _owned_tempdir: Option<TempDir>,
}

impl PreviewEntry {
    fn snapshot(&mut self) -> PreviewSnapshot {
        let proc_snap = self.child.snapshot();
        PreviewSnapshot {
            preview_id: self.id.clone(),
            kind: self.kind,
            owner_principal: self.owner_principal.clone(),
            data_dir: self.data_dir.clone(),
            store_path: self.store_path.clone(),
            url: self.url.clone(),
            port: self.port,
            pid: proc_snap.pid,
            running: proc_snap.running,
            ready: proc_snap.ready,
            started_at_ms: self.started_at_ms,
            expires_at_ms: self.expires_at_ms,
            ttl_ms: self.ttl_ms,
        }
    }
}

fn stop_entries_reverse(mut entries: Vec<PreviewEntry>) -> Vec<String> {
    entries.sort_by_key(|e| e.kind.stop_rank());
    let mut ids = Vec::with_capacity(entries.len());
    for mut entry in entries {
        entry.child.stop_reverse_graceful();
        ids.push(entry.id.clone());
    }
    ids
}

struct PreviewState {
    bounds: PreviewBounds,
    entries: BTreeMap<String, PreviewEntry>,
    in_flight: usize,
    next_seq: u64,
}

struct SlotReservation {
    state: Arc<Mutex<PreviewState>>,
    preview_id: String,
    active: bool,
}

impl SlotReservation {
    fn commit(mut self, mut entry: PreviewEntry) -> PreviewSnapshot {
        let snap = entry.snapshot();
        let mut st = lock_or_recover(&self.state);
        st.in_flight = st.in_flight.saturating_sub(1);
        st.entries.insert(entry.id.clone(), entry);
        self.active = false;
        snap
    }
}

impl Drop for SlotReservation {
    fn drop(&mut self) {
        if self.active {
            let mut st = lock_or_recover(&self.state);
            st.in_flight = st.in_flight.saturating_sub(1);
        }
    }
}

struct PreparedPreviewDir {
    layout: SuperviseLayout,
    owned_tempdir: Option<TempDir>,
}

/// Manages isolated preview `state`, `ui`, and `agent` processes with ephemeral
/// loopback ports, `owner_principal` tracking, and bounded TTL reaping (`INV-UPD-11`).
pub struct PreviewManager {
    imp_bin: PathBuf,
    state: Arc<Mutex<PreviewState>>,
}

impl PreviewManager {
    pub fn new(imp_bin: impl Into<PathBuf>, bounds: PreviewBounds) -> Self {
        Self {
            imp_bin: imp_bin.into(),
            state: Arc::new(Mutex::new(PreviewState {
                bounds,
                entries: BTreeMap::new(),
                in_flight: 0,
                next_seq: 1,
            })),
        }
    }

    pub fn bounds(&self) -> PreviewBounds {
        lock_or_recover(&self.state).bounds.clone()
    }

    pub fn record_primary_port(&self, port: u16) {
        lock_or_recover(&self.state).bounds.record_primary_port(port);
    }

    pub fn record_primary_url(&self, url: &str) -> Result<(), ImpToolError> {
        lock_or_recover(&self.state).bounds.record_primary_url(url)
    }

    pub fn list(&self) -> Vec<PreviewSnapshot> {
        let mut st = lock_or_recover(&self.state);
        st.entries.values_mut().map(PreviewEntry::snapshot).collect()
    }

    fn take_expired(&self, now: Instant) -> Vec<PreviewEntry> {
        let mut st = lock_or_recover(&self.state);
        let expired_ids: Vec<String> = st
            .entries
            .iter()
            .filter(|(_, entry)| entry.deadline <= now)
            .map(|(id, _)| id.clone())
            .collect();
        expired_ids.into_iter().filter_map(|id| st.entries.remove(&id)).collect()
    }

    /// Stops and removes all preview processes whose monotonic TTL deadline has elapsed.
    pub fn reap_expired(&self) -> Vec<String> {
        self.reap_expired_at(Instant::now())
    }

    pub fn reap_expired_at(&self, now: Instant) -> Vec<String> {
        let expired = self.take_expired(now);
        if expired.is_empty() {
            return Vec::new();
        }
        stop_entries_reverse(expired)
    }

    pub async fn reap_expired_async(&self) -> Vec<String> {
        let expired = self.take_expired(Instant::now());
        if expired.is_empty() {
            return Vec::new();
        }
        tokio::task::spawn_blocking(move || stop_entries_reverse(expired))
            .await
            .unwrap_or_else(|_| Vec::new())
    }

    /// Spawns a background task that periodically reaps expired previews until `stop` fires.
    pub fn spawn_ttl_reaper(
        self: &Arc<Self>,
        interval: Duration,
        stop: CancellationToken,
    ) -> JoinHandle<()> {
        let mgr = Arc::clone(self);
        let period = interval.max(Duration::from_millis(25));
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => break,
                    _ = ticker.tick() => {
                        let _ = mgr.reap_expired_async().await;
                    }
                }
            }
        })
    }

    pub fn stop_all(&self) -> Vec<String> {
        let all: Vec<PreviewEntry> = {
            let mut st = lock_or_recover(&self.state);
            std::mem::take(&mut st.entries).into_values().collect()
        };
        if all.is_empty() {
            return Vec::new();
        }
        stop_entries_reverse(all)
    }

    fn take_for_stop(
        &self,
        preview_id: &str,
        caller: &ImpToolCaller,
    ) -> Result<PreviewEntry, ImpToolError> {
        let principal = validate_principal(&caller.principal)?;
        let id = preview_id.trim();
        if id.is_empty() {
            return Err(ImpToolError::new(
                ImpToolErrorCode::InvalidParams,
                "preview_id must not be empty",
            ));
        }
        let mut st = lock_or_recover(&self.state);
        let Some(existing) = st.entries.get(id) else {
            return Err(ImpToolError::new(
                ImpToolErrorCode::NotFound,
                format!("preview '{id}' is not active"),
            ));
        };
        if existing.owner_principal != principal && !caller.is_verified_owner() {
            return Err(ImpToolError::new(
                ImpToolErrorCode::Forbidden,
                format!(
                    "principal '{principal}' cannot stop preview '{id}' owned by '{}'",
                    existing.owner_principal
                ),
            ));
        }
        st.entries.remove(id).ok_or_else(|| {
            ImpToolError::new(ImpToolErrorCode::NotFound, format!("preview '{id}' is not active"))
        })
    }

    pub async fn stop(
        &self,
        preview_id: &str,
        caller: &ImpToolCaller,
    ) -> Result<PreviewSnapshot, ImpToolError> {
        let mut entry = self.take_for_stop(preview_id, caller)?;
        tokio::task::spawn_blocking(move || {
            entry.child.stop_reverse_graceful();
            let mut snap = entry.snapshot();
            snap.running = false;
            snap.ready = false;
            snap.pid = None;
            snap
        })
        .await
        .map_err(|e| {
            ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("failed waiting for preview stop: {e}"),
            )
        })
    }

    fn reserve_slot(&self, kind: PreviewKind) -> Result<(SlotReservation, PreviewBounds), ImpToolError> {
        let mut st = lock_or_recover(&self.state);
        if st.entries.len() + st.in_flight >= st.bounds.max_previews {
            return Err(ImpToolError::new(
                ImpToolErrorCode::CapacityExceeded,
                format!(
                    "isolated preview limit reached ({} active/starting)",
                    st.bounds.max_previews
                ),
            ));
        }
        let seq = st.next_seq;
        st.next_seq = st.next_seq.saturating_add(1);
        st.in_flight += 1;
        let bounds = st.bounds.clone();
        Ok((
            SlotReservation {
                state: Arc::clone(&self.state),
                preview_id: format!("preview-{}-{seq}", kind.as_str()),
                active: true,
            },
            bounds,
        ))
    }

    fn prepare_dir(
        bounds: &PreviewBounds,
        preview_id: &str,
        data_dir: Option<&Path>,
        store_path: Option<&Path>,
    ) -> Result<PreparedPreviewDir, ImpToolError> {
        // Validate caller-supplied paths BEFORE creating any directory on disk.
        let validated_store = store_path
            .map(|p| bounds.validate_isolated_path(p))
            .transpose()?;
        let (resolved_dir, owned_tempdir) = match data_dir {
            Some(dir) => (bounds.validate_isolated_path(dir)?, None),
            None => {
                ensure_private_dir_strict(bounds.sandbox_root())
                    .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
                let td = TempDirBuilder::new()
                    .prefix(&format!("{preview_id}-"))
                    .tempdir_in(bounds.sandbox_root())
                    .map_err(|e| {
                        ImpToolError::new(
                            ImpToolErrorCode::ExecutionFailed,
                            format!("failed creating isolated preview temp dir: {e}"),
                        )
                    })?;
                let path = bounds.validate_isolated_path(td.path())?;
                (path, Some(td))
            }
        };
        let final_store = validated_store.unwrap_or_else(|| resolved_dir.join("state/store.db"));
        if final_store == resolved_dir {
            return Err(ImpToolError::new(
                ImpToolErrorCode::InvalidBounds,
                "preview store_path must be a file path distinct from data_dir",
            ));
        }
        let layout = SuperviseLayout::from_dirs(
            resolved_dir.join("config"),
            None,
            resolved_dir,
            final_store,
            DEFAULT_UI_BIND.to_string(),
            0,
        );
        Ok(PreparedPreviewDir { layout, owned_tempdir })
    }

    async fn stop_child_blocking(mut child: ManagedChild) {
        let _ = tokio::task::spawn_blocking(move || child.stop_reverse_graceful()).await;
    }

    pub async fn start_state(
        &self,
        req: PreviewStartRequest,
    ) -> Result<PreviewSnapshot, ImpToolError> {
        let _ = self.reap_expired_async().await;
        let owner = validate_principal(&req.owner_principal)?;
        let (reservation, bounds) = self.reserve_slot(PreviewKind::State)?;
        let _ = bounds.validate_ephemeral_port(req.port)?;
        let ttl = bounds.validate_ttl(req.ttl)?;
        let prepared = Self::prepare_dir(
            &bounds,
            &reservation.preview_id,
            req.data_dir.as_deref(),
            req.store_path.as_deref(),
        )?;

        let boot = bootstrap_zero_config(&prepared.layout)
            .await
            .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
        let bin = self.imp_bin.clone();
        let layout_clone = prepared.layout.clone();
        let (mut child, raw_url) =
            tokio::task::spawn_blocking(move || spawn_state_process(&bin, &layout_clone, None, 0))
                .await
                .map_err(|e| {
                    ImpToolError::new(
                        ImpToolErrorCode::ExecutionFailed,
                        format!("preview state spawn task failed: {e}"),
                    )
                })?
                .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;

        let (url, port) = match self.bounds().validate_preview_url(&raw_url) {
            Ok(pair) => pair,
            Err(err) => {
                Self::stop_child_blocking(child).await;
                return Err(err);
            }
        };
        if let Err(e) =
            wait_for_readyz(&format!("{url}/readyz"), STATE_READYZ_TIMEOUT, None, None).await
        {
            Self::stop_child_blocking(child).await;
            return Err(ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("preview imp state failed /readyz: {e}"),
            ));
        }
        child.ready = true;
        let started_at_ms = now_epoch_ms();
        let ttl_ms = ttl.as_millis().min(u128::from(u64::MAX)) as u64;
        let entry = PreviewEntry {
            id: reservation.preview_id.clone(),
            kind: PreviewKind::State,
            owner_principal: owner,
            data_dir: prepared.layout.state_dir,
            store_path: Some(prepared.layout.store_path),
            url: Some(url),
            port: Some(port),
            started_at_ms,
            expires_at_ms: started_at_ms.saturating_add(ttl_ms),
            ttl_ms,
            deadline: Instant::now() + ttl,
            agent_token: Some(boot.agent_token),
            child,
            _owned_tempdir: prepared.owned_tempdir,
        };
        Ok(reservation.commit(entry))
    }

    pub async fn start_ui(&self, req: PreviewStartRequest) -> Result<PreviewSnapshot, ImpToolError> {
        let _ = self.reap_expired_async().await;
        let owner = validate_principal(&req.owner_principal)?;
        let (reservation, bounds) = self.reserve_slot(PreviewKind::Ui)?;
        let _ = bounds.validate_ephemeral_port(req.port)?;
        let ttl = bounds.validate_ttl(req.ttl)?;
        let raw_store_url = req.store_url.as_deref().ok_or_else(|| {
            ImpToolError::new(ImpToolErrorCode::InvalidParams, "imp.start_ui requires store_url")
        })?;
        let (store_url, _) = bounds.validate_preview_url(raw_store_url)?;
        let prepared = Self::prepare_dir(
            &bounds,
            &reservation.preview_id,
            req.data_dir.as_deref(),
            None,
        )?;
        ensure_private_dir_strict(&prepared.layout.logs_dir)
            .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;

        let bin = self.imp_bin.clone();
        let layout_clone = prepared.layout.clone();
        let (mut child, raw_url) = tokio::task::spawn_blocking(move || {
            spawn_ui_process(&bin, &layout_clone, &store_url, None, None, 0)
        })
        .await
        .map_err(|e| {
            ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("preview ui spawn task failed: {e}"),
            )
        })?
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;

        let (url, port) = match self.bounds().validate_preview_url(&raw_url) {
            Ok(pair) => pair,
            Err(err) => {
                Self::stop_child_blocking(child).await;
                return Err(err);
            }
        };
        if let Err(e) =
            wait_for_readyz(&format!("{url}/readyz"), UI_READYZ_TIMEOUT, None, None).await
        {
            Self::stop_child_blocking(child).await;
            return Err(ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("preview imp ui failed /readyz: {e}"),
            ));
        }
        child.ready = true;
        let started_at_ms = now_epoch_ms();
        let ttl_ms = ttl.as_millis().min(u128::from(u64::MAX)) as u64;
        let entry = PreviewEntry {
            id: reservation.preview_id.clone(),
            kind: PreviewKind::Ui,
            owner_principal: owner,
            data_dir: prepared.layout.state_dir,
            store_path: None,
            url: Some(url),
            port: Some(port),
            started_at_ms,
            expires_at_ms: started_at_ms.saturating_add(ttl_ms),
            ttl_ms,
            deadline: Instant::now() + ttl,
            agent_token: None,
            child,
            _owned_tempdir: prepared.owned_tempdir,
        };
        Ok(reservation.commit(entry))
    }

    fn lookup_preview_agent_token(
        &self,
        store_url: &str,
        caller_principal: &str,
        caller_is_owner: bool,
    ) -> Result<Option<Zeroizing<String>>, ImpToolError> {
        let st = lock_or_recover(&self.state);
        for entry in st.entries.values() {
            if entry.kind == PreviewKind::State && entry.url.as_deref() == Some(store_url) {
                if entry.owner_principal != caller_principal && !caller_is_owner {
                    return Err(ImpToolError::new(
                        ImpToolErrorCode::Forbidden,
                        format!(
                            "principal '{caller_principal}' cannot attach an agent to preview '{}' owned by '{}'",
                            entry.id, entry.owner_principal
                        ),
                    ));
                }
                return Ok(entry.agent_token.clone());
            }
        }
        Ok(None)
    }

    pub async fn start_agent(
        &self,
        req: PreviewStartRequest,
    ) -> Result<PreviewSnapshot, ImpToolError> {
        let _ = self.reap_expired_async().await;
        let owner = validate_principal(&req.owner_principal)?;
        let (reservation, bounds) = self.reserve_slot(PreviewKind::Agent)?;
        let ttl = bounds.validate_ttl(req.ttl)?;
        let raw_store_url = req.store_url.as_deref().ok_or_else(|| {
            ImpToolError::new(ImpToolErrorCode::InvalidParams, "imp.start_agent requires store_url")
        })?;
        let (store_url, _) = bounds.validate_preview_url(raw_store_url)?;
        let matched_token =
            self.lookup_preview_agent_token(&store_url, &owner, req.caller_is_owner)?;
        let prepared = Self::prepare_dir(
            &bounds,
            &reservation.preview_id,
            req.data_dir.as_deref(),
            None,
        )?;
        let local_boot = bootstrap_layout_dirs_and_secrets(&prepared.layout)
            .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
        let agent_token = matched_token.unwrap_or(local_boot.agent_token);

        let bin = self.imp_bin.clone();
        let layout_clone = prepared.layout.clone();
        let child = tokio::task::spawn_blocking(move || {
            spawn_agent_process(&bin, &layout_clone, &store_url, &agent_token, 0, None)
        })
        .await
        .map_err(|e| {
            ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                format!("preview agent spawn task failed: {e}"),
            )
        })?
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;

        let started_at_ms = now_epoch_ms();
        let ttl_ms = ttl.as_millis().min(u128::from(u64::MAX)) as u64;
        let entry = PreviewEntry {
            id: reservation.preview_id.clone(),
            kind: PreviewKind::Agent,
            owner_principal: owner,
            data_dir: prepared.layout.state_dir,
            store_path: None,
            url: None,
            port: None,
            started_at_ms,
            expires_at_ms: started_at_ms.saturating_add(ttl_ms),
            ttl_ms,
            deadline: Instant::now() + ttl,
            agent_token: None,
            child,
            _owned_tempdir: prepared.owned_tempdir,
        };
        Ok(reservation.commit(entry))
    }
}

impl Drop for PreviewManager {
    fn drop(&mut self) {
        let _ = self.stop_all();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartStateArgs {
    #[serde(default)]
    data_dir: Option<PathBuf>,
    #[serde(default)]
    store_path: Option<PathBuf>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartUiArgs {
    store_url: String,
    #[serde(default)]
    data_dir: Option<PathBuf>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartAgentArgs {
    store_url: String,
    #[serde(default)]
    data_dir: Option<PathBuf>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    preview_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateStageArgs {
    #[serde(default)]
    bin_path: Option<PathBuf>,
    #[serde(default)]
    ui_dir: Option<PathBuf>,
    #[serde(default)]
    repo_dir: Option<PathBuf>,
    #[serde(default)]
    slot_id: Option<String>,
    #[serde(default)]
    target_rev: Option<String>,
    #[serde(default)]
    expected_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartArgs {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateApplyArgs {
    #[serde(default)]
    slot_id: Option<String>,
    #[serde(default)]
    staging_dir: Option<PathBuf>,
    #[serde(default)]
    bin_path: Option<PathBuf>,
    #[serde(default)]
    ui_dir: Option<PathBuf>,
    #[serde(default)]
    repo_dir: Option<PathBuf>,
    #[serde(default)]
    target_rev: Option<String>,
    #[serde(default)]
    expected_version: Option<String>,
    #[serde(default)]
    soak_secs: Option<u64>,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PkgInstallArgs {
    source: String,
    #[serde(default)]
    sha256_pin: Option<String>,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    replace_builtin: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PkgUninstallArgs {
    name: String,
    #[serde(default)]
    if_present: bool,
}

fn parse_args<T: for<'de> Deserialize<'de>>(tool: &str, val: Value) -> Result<T, ImpToolError> {
    serde_json::from_value(val).map_err(|e| {
        ImpToolError::new(
            ImpToolErrorCode::InvalidParams,
            format!("invalid arguments for '{tool}': {e}"),
        )
    })
}

fn to_json_value<T: Serialize>(val: &T) -> Result<Value, ImpToolError> {
    serde_json::to_value(val)
        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string()))
}

/// Host-mediated dispatcher for the optional `packages/imp` package (`INV-UPD-11`).
///
/// Checks package/slot enablement on every call, enforces [`authorize_imp_tool`],
/// refreshes live primary triad ports from `supervise.sock` before spawning previews,
/// and delegates preview lifecycle to [`PreviewManager`].
pub struct ImpPackageToolHost {
    primary_layout: SuperviseLayout,
    pkg_paths: PkgPaths,
    previews: Arc<PreviewManager>,
}

impl ImpPackageToolHost {
    pub fn new(
        primary_layout: SuperviseLayout,
        pkg_paths: PkgPaths,
        previews: Arc<PreviewManager>,
    ) -> Self {
        Self { primary_layout, pkg_paths, previews }
    }

    pub fn previews(&self) -> &Arc<PreviewManager> {
        &self.previews
    }

    pub fn exposed_tools(&self) -> Result<Vec<ToolDecl>, ImpToolError> {
        exposed_imp_package_tools(&self.pkg_paths)
    }

    async fn query_live_status(&self) -> Option<SuperviseResponse> {
        if !self.primary_layout.supervise_sock.exists() {
            return None;
        }
        send_supervise_request(&self.primary_layout.supervise_sock, &SuperviseRequest::Status)
            .await
            .ok()
            .filter(|r| r.ok)
    }

    async fn refresh_live_primary_ports(&self) {
        if let Some(status) = self.query_live_status().await {
            if let Some(ref url) = status.store_url {
                let _ = self.previews.record_primary_url(url);
            }
            if let Some(ref url) = status.ui_url {
                let _ = self.previews.record_primary_url(url);
            }
        }
    }

    pub async fn dispatch(
        &self,
        caller: &ImpToolCaller,
        tool_name: &str,
        params: &Value,
    ) -> Result<Value, ImpToolError> {
        if lookup_imp_tool(tool_name).is_none() {
            return Err(ImpToolError::new(
                ImpToolErrorCode::UnknownTool,
                format!("unknown packages/imp tool '{tool_name}'"),
            ));
        }
        let exposed = self.exposed_tools()?;
        if !exposed.iter().any(|t| t.name == tool_name) {
            return Err(ImpToolError::new(
                ImpToolErrorCode::PackageDisabled,
                format!("packages/imp is disabled or uninstalled; tool '{tool_name}' is not exposed"),
            ));
        }
        authorize_imp_tool(tool_name, caller, params)?;

        match tool_name {
            "imp.status" => {
                let _: EmptyArgs = parse_args(tool_name, params.clone())?;
                let live = self.query_live_status().await;
                let store_url = live.as_ref().and_then(|r| r.store_url.as_deref());
                let upgrade = build_upgrade_status_snapshot(
                    &self.primary_layout,
                    store_url,
                    None,
                    live.is_some(),
                )
                .await
                .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
                Ok(json!({
                    "supervisor": live,
                    "upgrade": upgrade,
                    "previews": self.previews.list(),
                }))
            }
            "imp.ps" => {
                let _: EmptyArgs = parse_args(tool_name, params.clone())?;
                let primary = if self.primary_layout.supervise_sock.exists() {
                    send_supervise_request(
                        &self.primary_layout.supervise_sock,
                        &SuperviseRequest::Ps,
                    )
                    .await
                    .ok()
                    .filter(|r| r.ok)
                    .and_then(|r| r.processes)
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
                Ok(json!({
                    "primary": primary,
                    "previews": self.previews.list(),
                }))
            }
            "imp.update_check" => {
                let _: EmptyArgs = parse_args(tool_name, params.clone())?;
                let live = self.query_live_status().await;
                let store_url = live.as_ref().and_then(|r| r.store_url.as_deref());
                let catalog = if self.primary_layout.store_path.is_file() {
                    let store = open_sqlite_store_at(&self.primary_layout.store_path, true)
                        .await
                        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
                    tokio::task::spawn_blocking(move || read_update_catalog_from_store(&store))
                        .await
                        .map_err(|e| {
                            ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string())
                        })?
                        .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?
                } else {
                    None
                };
                let upgrade = build_upgrade_status_snapshot(
                    &self.primary_layout,
                    store_url,
                    None,
                    live.is_some(),
                )
                .await
                .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
                Ok(json!({ "catalog": catalog, "upgrade": upgrade }))
            }
            "imp.pkg_list" => {
                let _: EmptyArgs = parse_args(tool_name, params.clone())?;
                let report = list_packages(&self.pkg_paths).map_err(|e| {
                    ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string())
                })?;
                to_json_value(&report)
            }
            "imp.start_state" => {
                let args: StartStateArgs = parse_args(tool_name, params.clone())?;
                self.refresh_live_primary_ports().await;
                let snap = self
                    .previews
                    .start_state(PreviewStartRequest {
                        owner_principal: caller.principal.clone(),
                        caller_is_owner: caller.is_verified_owner(),
                        data_dir: args.data_dir,
                        store_path: args.store_path,
                        store_url: None,
                        port: args.port,
                        ttl: args.ttl_secs.map(Duration::from_secs),
                    })
                    .await?;
                to_json_value(&snap)
            }
            "imp.start_ui" => {
                let args: StartUiArgs = parse_args(tool_name, params.clone())?;
                self.refresh_live_primary_ports().await;
                let snap = self
                    .previews
                    .start_ui(PreviewStartRequest {
                        owner_principal: caller.principal.clone(),
                        caller_is_owner: caller.is_verified_owner(),
                        data_dir: args.data_dir,
                        store_path: None,
                        store_url: Some(args.store_url),
                        port: args.port,
                        ttl: args.ttl_secs.map(Duration::from_secs),
                    })
                    .await?;
                to_json_value(&snap)
            }
            "imp.start_agent" => {
                let args: StartAgentArgs = parse_args(tool_name, params.clone())?;
                self.refresh_live_primary_ports().await;
                let snap = self
                    .previews
                    .start_agent(PreviewStartRequest {
                        owner_principal: caller.principal.clone(),
                        caller_is_owner: caller.is_verified_owner(),
                        data_dir: args.data_dir,
                        store_path: None,
                        store_url: Some(args.store_url),
                        port: None,
                        ttl: args.ttl_secs.map(Duration::from_secs),
                    })
                    .await?;
                to_json_value(&snap)
            }
            "imp.stop" => {
                let args: StopArgs = parse_args(tool_name, params.clone())?;
                let snap = self.previews.stop(&args.preview_id, caller).await?;
                to_json_value(&snap)
            }
            "imp.update_stage" => self.dispatch_update_stage(params).await,
            "imp.restart" => {
                let args: RestartArgs = parse_args(tool_name, strip_approval_fields(params))?;
                let resp = send_supervise_request(
                    &self.primary_layout.supervise_sock,
                    &SuperviseRequest::Shutdown,
                )
                .await
                .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
                if !resp.ok {
                    return Err(ImpToolError::new(
                        ImpToolErrorCode::ExecutionFailed,
                        resp.error.unwrap_or_else(|| "supervisor rejected restart".into()),
                    ));
                }
                Ok(json!({
                    "requested": "restart",
                    "reason": args.reason.as_deref().map(scrub_update_log_line),
                    "supervisor": resp,
                }))
            }
            "imp.update_apply" => self.dispatch_update_apply(params).await,
            "imp.pkg_install" => {
                let args: PkgInstallArgs = parse_args(tool_name, strip_approval_fields(params))?;
                let opts = InstallOpts {
                    source: args.source,
                    yes: true,
                    local: args.local,
                    sha256_pin: args.sha256_pin,
                    replace_builtin: args.replace_builtin,
                    caller_is_owner: true,
                    ..Default::default()
                };
                let report = install_package(
                    &self.pkg_paths,
                    &opts,
                    Some(&ImpUiManifestValidator),
                    None,
                )
                .await
                .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string()))?;
                to_json_value(&report)
            }
            "imp.pkg_uninstall" => {
                let args: PkgUninstallArgs = parse_args(tool_name, strip_approval_fields(params))?;
                let opts = UninstallOpts {
                    name: args.name,
                    yes: true,
                    if_present: args.if_present,
                    caller_is_owner: true,
                    ..Default::default()
                };
                let report = uninstall_package(&self.pkg_paths, &opts, None).await.map_err(|e| {
                    ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e.to_string())
                })?;
                to_json_value(&report)
            }
            _ => Err(ImpToolError::new(
                ImpToolErrorCode::UnknownTool,
                format!("unknown packages/imp tool '{tool_name}'"),
            )),
        }
    }

    async fn dispatch_update_stage(&self, params: &Value) -> Result<Value, ImpToolError> {
        let args: UpdateStageArgs = parse_args("imp.update_stage", params.clone())?;
        let source = match (args.bin_path, args.repo_dir) {
            (Some(bin_path), None) => CandidateSource::StagedBinary {
                bin_path,
                ui_dir: args.ui_dir,
                target_rev: args.target_rev,
            },
            (None, Some(repo_dir)) => CandidateSource::SourceBuild {
                repo_dir,
                build_cmd: None,
                cargo_target_dir: None,
                skip_frontend: false,
                target_rev: args.target_rev,
            },
            _ => {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::InvalidParams,
                    "imp.update_stage requires exactly one of bin_path or repo_dir",
                ));
            }
        };
        let live = self.query_live_status().await;
        let mut opts = SelfUpdateOpts::new(source);
        opts.slot_id = args.slot_id;
        opts.expected_version = args.expected_version;
        opts.store_url = live.and_then(|r| r.store_url);
        opts.backup_always = false;
        let prepared = prepare_self_update(&self.primary_layout, &opts, None)
            .await
            .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
        let _ = prepared
            .lease_guard
            .release(&self.primary_layout, opts.store_url.as_deref(), None)
            .await;
        to_json_value(&prepared.staged)
    }

    async fn dispatch_update_apply(&self, params: &Value) -> Result<Value, ImpToolError> {
        let args: UpdateApplyArgs =
            parse_args("imp.update_apply", strip_approval_fields(params))?;
        let source_count = usize::from(args.staging_dir.is_some())
            + usize::from(args.bin_path.is_some())
            + usize::from(args.repo_dir.is_some());
        if source_count != 1 {
            return Err(ImpToolError::new(
                ImpToolErrorCode::InvalidParams,
                "imp.update_apply requires exactly one of staging_dir, bin_path, or repo_dir",
            ));
        }
        if let Some(soak) = args.soak_secs {
            if soak > MAX_APPLY_SOAK_SECS {
                return Err(ImpToolError::new(
                    ImpToolErrorCode::InvalidBounds,
                    format!("soak_secs must be <= {MAX_APPLY_SOAK_SECS} (got {soak})"),
                ));
            }
        }
        let req = SuperviseRequest::ApplyUpdate {
            slot_id: args.slot_id,
            staging_dir: args.staging_dir,
            bin_path: args.bin_path,
            ui_dir: args.ui_dir,
            repo_dir: args.repo_dir,
            target_rev: args.target_rev,
            expected_version: args.expected_version,
            soak_secs: args.soak_secs,
            force: args.force,
        };
        let resp = send_supervise_request(&self.primary_layout.supervise_sock, &req)
            .await
            .map_err(|e| ImpToolError::new(ImpToolErrorCode::ExecutionFailed, e))?;
        if !resp.ok {
            return Err(ImpToolError::new(
                ImpToolErrorCode::ExecutionFailed,
                resp.error.unwrap_or_else(|| "supervisor update failed".into()),
            ));
        }
        to_json_value(&resp)
    }
}

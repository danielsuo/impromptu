//! Per-Scope, fail-closed shell actuator policy ([`ShellScopePolicy`]) loaded from the
//! owner-protected Store node `policy:scope:<scope_id>:shell`.
//!
//! The Store treats `policy:scope:<scope_id>:shell` as opaque JSON and enforces owner-only writes,
//! read scoping, and monotonic per-Scope epoch revocation. This module owns the typed schema,
//! strict parse-time validation, and deny-wins intersection against the host shell policy ceiling:
//! a Scope policy can only tighten host restrictions and can never widen them.

use crate::backend::BashOperations;
use crate::contract::PLUGIN_NAME;
use crate::dry_run::{check_command_paths_in_roots, check_workspace_jail};
use crate::policy::{
    allow_prefix_matches, command_matches_deny, parse_command_segment, prefix_matches_deny,
    split_prefix_segments_and_substitutions, visit_command_segments, SafeShell, ShellSandbox,
};
use crate::sandbox::{cached_sandbox_capabilities, wrap_command_in_sandbox, SandboxConfig};
use crate::shell_output::MAX_TOOL_OUTPUT_BYTES;
use impromptu_core::state::{
    AttachedBackend, StoreBackend, StoreBackendExt, MAX_SCOPE_INHERITANCE_HOPS,
};
use impromptu_core::tool::ContextToolExt;
use impromptu_core::Context;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Default `scope_id` used when a Store handle is attached without an explicit active scope.
pub const DEFAULT_SCOPE_ID: &str = "default";
/// Node ID prefix for owner-protected per-Scope policy nodes (`policy:scope:<scope_id>:<pkg>`).
pub const SCOPE_POLICY_PREFIX: &str = "policy:scope:";
/// Package key suffix for `policy:scope:<scope_id>:shell`.
pub const SHELL_SCOPE_POLICY_KEY: &str = PLUGIN_NAME;
/// Trusted context key carrying an optional host-supplied active `scope_id`.
pub const TRUSTED_SCOPE_ID: &str = "scope_id";
/// Maximum byte length of a canonical `scope_id` (matching the Store's canonical scope ID limit).
const MAX_SCOPE_ID_LEN: usize = 112;

/// Structured, fail-closed error returned when loading, parsing, validating, or enforcing a
/// [`ShellScopePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellScopePolicyError {
    /// The active `scope_id` is not a valid canonical scope identifier.
    InvalidScopeId { scope_id: String, reason: String },
    /// An explicit `scope_id` was configured on [`ShellScopePolicyResolver`] or supplied via
    /// `ctx.trusted()["scope_id"]` with no Store attached.
    MissingStore { scope_id: String },
    /// Reading `policy:scope:<scope_id>:shell` failed (including expired or revoked scope tokens).
    StoreRead {
        scope_id: String,
        node_id: String,
        detail: String,
    },
    /// The policy node body was not a valid JSON object matching [`ShellScopePolicy`].
    MalformedPolicy {
        node_id: Option<String>,
        detail: String,
    },
    /// A parsed policy field violated semantic rule validation.
    InvalidRule {
        node_id: Option<String>,
        field: &'static str,
        detail: String,
    },
    /// Command execution was refused by the intersected host/scope policy.
    Denied { scope_id: String, reason: String },
}

impl ShellScopePolicyError {
    fn with_node_id(self, id: &str) -> Self {
        match self {
            Self::MalformedPolicy { detail, .. } => Self::MalformedPolicy {
                node_id: Some(id.to_string()),
                detail,
            },
            Self::InvalidRule { field, detail, .. } => Self::InvalidRule {
                node_id: Some(id.to_string()),
                field,
                detail,
            },
            other => other,
        }
    }
}

impl fmt::Display for ShellScopePolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScopeId { scope_id, reason } => write!(
                f,
                "[shell_scope_policy:invalid_scope_id] invalid scope_id '{scope_id}': {reason}"
            ),
            Self::MissingStore { scope_id } => write!(
                f,
                "[shell_scope_policy:missing_store] scope '{scope_id}' is configured without an attached StoreBackend; refusing fail-closed"
            ),
            Self::StoreRead {
                scope_id,
                node_id,
                detail,
            } => write!(
                f,
                "[shell_scope_policy:store_read_failed] failed to read '{node_id}' for scope '{scope_id}' ({detail}); refusing fail-closed"
            ),
            Self::MalformedPolicy { node_id, detail } => match node_id {
                Some(id) => write!(
                    f,
                    "[shell_scope_policy:malformed_policy] malformed policy node '{id}': {detail}; refusing fail-closed"
                ),
                None => write!(
                    f,
                    "[shell_scope_policy:malformed_policy] malformed shell scope policy: {detail}; refusing fail-closed"
                ),
            },
            Self::InvalidRule {
                node_id,
                field,
                detail,
            } => match node_id {
                Some(id) => write!(
                    f,
                    "[shell_scope_policy:invalid_rule] invalid '{field}' in '{id}': {detail}; refusing fail-closed"
                ),
                None => write!(
                    f,
                    "[shell_scope_policy:invalid_rule] invalid '{field}': {detail}; refusing fail-closed"
                ),
            },
            Self::Denied { scope_id, reason } => {
                write!(f, "[shell_scope_policy:denied] scope '{scope_id}': {reason}")
            }
        }
    }
}

impl std::error::Error for ShellScopePolicyError {}

impl From<ShellScopePolicyError> for String {
    fn from(err: ShellScopePolicyError) -> Self {
        err.to_string()
    }
}

/// Strict, tightening-only per-Scope overlay for [`SandboxConfig`].
///
/// Unlike [`SandboxConfig`], every field is optional (so omitting a field leaves the host value
/// untouched instead of applying `SandboxConfig::default()`), and unknown fields are rejected.
/// Boolean fields only tighten (`Some(true)` enables; `Some(false)` never relaxes a host `true`),
/// and numeric caps take `min(host, scope)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ScopeSandboxPolicy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid_namespace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_namespace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_network_namespace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_namespace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_open_files: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_processes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_cpu_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// Typed, tightening-only shell policy stored at `policy:scope:<scope_id>:shell`.
///
/// For `allowed_commands`, `allowed_prefixes`, and `allowed_roots`, `None` adds no restriction
/// on top of the host ceiling, whereas `Some(vec![])` denies all commands. All rules are matched
/// literally: glob wildcards (`*`, `?`, `[`, `]`), grouping/alternation (`(`, `)`, `{`, `}`, `|`),
/// and compound shell operators (`;`, `&`, `` ` ``) are rejected at validation time (prefix rules
/// keep `^` and `$` as literal characters for arguments such as `git show HEAD^` or `$VAR`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ShellScopePolicy {
    /// When `Some`, every command segment's executable must exactly match an entry (bare command
    /// name such as `"cargo"` or normalized absolute path such as `"/usr/bin/cargo"`).
    /// `Some([])` denies all commands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_commands: Option<Vec<String>>,
    /// Additional denied executables (deny-wins, matched against raw, wrapper-stripped, and
    /// privilege-wrapper-stripped segments; bare names also match path basenames).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_commands: Vec<String>,
    /// When `Some`, every command segment must match at least one literal prefix in addition to
    /// any host `allow_prefixes`. `Some([])` denies all commands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_prefixes: Option<Vec<String>>,
    /// Additional denied literal command prefixes (deny-wins, unioned with host `deny_prefixes`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_prefixes: Vec<String>,
    /// When `Some`, restricts the working directory and referenced command paths to the canonical
    /// intersection of these absolute directory roots and any host workspace jail root.
    /// `Some([])` denies all commands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_roots: Option<Vec<String>>,
    /// Upper bound on command timeout in seconds (`>= 1`), intersected via `min` with the host cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_timeout_secs: Option<u64>,
    /// Upper bound on returned shell tool output bytes (`>= 1`), intersected via `min` with
    /// [`MAX_TOOL_OUTPUT_BYTES`].
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_output_bytes: Option<usize>,
    /// When `Some(false)`, forces mandatory network isolation (`network_namespace = true` and
    /// `require_network_namespace = true`), blocking `net:<domain>` grants from lifting it.
    /// `Some(true)` and `None` never relax host network restrictions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_network: Option<bool>,
    /// Optional tightening of [`SandboxConfig`] namespaces, rlimits, and `strict` mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<ScopeSandboxPolicy>,
}

/// Validates a canonical `scope_id` and formats its policy node ID `policy:scope:<scope_id>:shell`.
pub fn shell_scope_policy_node_id(scope_id: &str) -> Result<String, ShellScopePolicyError> {
    let clean = validate_scope_id(scope_id)?;
    Ok(format!(
        "{SCOPE_POLICY_PREFIX}{clean}:{SHELL_SCOPE_POLICY_KEY}"
    ))
}

fn validate_scope_id(raw: &str) -> Result<&str, ShellScopePolicyError> {
    let bad = |reason: String| ShellScopePolicyError::InvalidScopeId {
        scope_id: raw.to_string(),
        reason,
    };
    if raw.is_empty() {
        return Err(bad("must not be empty".into()));
    }
    if raw.len() > MAX_SCOPE_ID_LEN {
        return Err(bad(format!("exceeds {MAX_SCOPE_ID_LEN} bytes")));
    }
    if raw != raw.trim() {
        return Err(bad("must not have leading or trailing whitespace".into()));
    }
    let mut count = 0usize;
    for seg in raw.split('/') {
        count += 1;
        if count > MAX_SCOPE_INHERITANCE_HOPS {
            return Err(bad(format!(
                "exceeds {MAX_SCOPE_INHERITANCE_HOPS} '/' segments"
            )));
        }
        if seg.is_empty() {
            return Err(bad("contains an empty '/' segment".into()));
        }
        if seg == "." || seg == ".." {
            return Err(bad(format!("relative segment '{seg}' is forbidden")));
        }
        if seg.starts_with('-') || seg.ends_with('-') {
            return Err(bad(format!(
                "segment '{seg}' must not start or end with '-'"
            )));
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(bad(format!(
                "segment '{seg}' must match [a-z0-9._-] (no ':' or uppercase)"
            )));
        }
    }
    Ok(raw)
}

fn invalid_rule(field: &'static str, detail: impl Into<String>) -> ShellScopePolicyError {
    ShellScopePolicyError::InvalidRule {
        node_id: None,
        field,
        detail: detail.into(),
    }
}

fn validate_command_rule(field: &'static str, raw: &str) -> Result<(), ShellScopePolicyError> {
    if raw.is_empty() || raw.trim().is_empty() {
        return Err(invalid_rule(field, "entry must not be empty"));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid_rule(
            field,
            format!(
                "entry {raw:?} must be a single command token without whitespace or control characters"
            ),
        ));
    }
    const FORBIDDEN: &[char] = &[
        ';', '|', '&', '<', '>', '(', ')', '{', '}', '`', '$', '\'', '"', '\\', '*', '?', '[', ']',
        '=', '!', '#', '~', '^',
    ];
    if raw.contains(FORBIDDEN) {
        return Err(invalid_rule(
            field,
            format!(
                "entry {raw:?} contains unsupported shell metacharacter, wildcard, or regex syntax"
            ),
        ));
    }
    if raw == ".." {
        return Err(invalid_rule(field, "entry '..' is not a valid command"));
    }
    if raw.contains('/') {
        let Some(rest) = raw.strip_prefix('/') else {
            return Err(invalid_rule(
                field,
                format!("path command {raw:?} must be absolute"),
            ));
        };
        if rest.is_empty()
            || rest
                .split('/')
                .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        {
            return Err(invalid_rule(
                field,
                format!("path command {raw:?} must be a normalized absolute executable path"),
            ));
        }
    }
    Ok(())
}

fn validate_prefix_rule(field: &'static str, raw: &str) -> Result<(), ShellScopePolicyError> {
    if raw.trim().is_empty() {
        return Err(invalid_rule(field, "entry must not be empty"));
    }
    if raw != raw.trim() {
        return Err(invalid_rule(
            field,
            format!("entry {raw:?} must not have leading or trailing whitespace"),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(invalid_rule(
            field,
            format!("entry {raw:?} must not contain control characters"),
        ));
    }
    if raw.chars().any(|c| c.is_whitespace() && c != ' ') || raw.contains("  ") {
        return Err(invalid_rule(
            field,
            format!("entry {raw:?} must separate tokens with single ASCII spaces"),
        ));
    }
    const FORBIDDEN: &[char] = &[';', '|', '&', '`', '(', ')', '{', '}', '*', '?', '[', ']'];
    if raw.contains(FORBIDDEN) {
        return Err(invalid_rule(
            field,
            format!(
                "entry {raw:?} contains unsupported shell operator, wildcard, or regex syntax"
            ),
        ));
    }
    let (segs, subs, unparsed) = split_prefix_segments_and_substitutions(raw);
    if let Some(reason) = unparsed {
        return Err(invalid_rule(
            field,
            format!("entry {raw:?} has invalid shell syntax ({reason})"),
        ));
    }
    if !subs.is_empty() || segs.len() != 1 {
        return Err(invalid_rule(
            field,
            format!("entry {raw:?} must be a single literal command prefix"),
        ));
    }
    Ok(())
}

fn validate_root_rule(raw: &str) -> Result<(), ShellScopePolicyError> {
    const FIELD: &str = "allowed_roots";
    if raw.trim().is_empty() {
        return Err(invalid_rule(FIELD, "entry must not be empty"));
    }
    if raw != raw.trim() {
        return Err(invalid_rule(
            FIELD,
            format!("entry {raw:?} must not have leading or trailing whitespace"),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(invalid_rule(
            FIELD,
            format!("entry {raw:?} must not contain control characters"),
        ));
    }
    if raw.contains(['*', '?', '[', ']']) {
        return Err(invalid_rule(
            FIELD,
            format!("entry {raw:?} must not contain wildcard characters"),
        ));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(invalid_rule(
            FIELD,
            format!("entry {raw:?} must be an absolute directory path"),
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || raw.split('/').any(|seg| seg == "." || seg == "..")
    {
        return Err(invalid_rule(
            FIELD,
            format!("entry {raw:?} must not contain '.' or '..' segments"),
        ));
    }
    Ok(())
}

impl ShellScopePolicy {
    /// Parses and validates a [`ShellScopePolicy`] from a Store node's JSON body.
    pub fn from_value(value: &Value) -> Result<Self, ShellScopePolicyError> {
        if !value.is_object() {
            return Err(ShellScopePolicyError::MalformedPolicy {
                node_id: None,
                detail: "expected a JSON object".into(),
            });
        }
        let policy: Self = serde_json::from_value(value.clone()).map_err(|e| {
            ShellScopePolicyError::MalformedPolicy {
                node_id: None,
                detail: e.to_string(),
            }
        })?;
        policy.validate()?;
        Ok(policy)
    }

    /// Parses and validates a [`ShellScopePolicy`] from a raw JSON string.
    pub fn from_json_str(raw: &str) -> Result<Self, ShellScopePolicyError> {
        let value: Value =
            serde_json::from_str(raw).map_err(|e| ShellScopePolicyError::MalformedPolicy {
                node_id: None,
                detail: e.to_string(),
            })?;
        Self::from_value(&value)
    }

    /// Validates all command, prefix, root, cap, and sandbox rules without touching the filesystem.
    pub fn validate(&self) -> Result<(), ShellScopePolicyError> {
        if let Some(cmds) = &self.allowed_commands {
            for cmd in cmds {
                validate_command_rule("allowed_commands", cmd)?;
            }
        }
        for cmd in &self.denied_commands {
            validate_command_rule("denied_commands", cmd)?;
        }
        if let Some(prefixes) = &self.allowed_prefixes {
            for prefix in prefixes {
                validate_prefix_rule("allowed_prefixes", prefix)?;
            }
        }
        for prefix in &self.denied_prefixes {
            validate_prefix_rule("denied_prefixes", prefix)?;
        }
        if let Some(roots) = &self.allowed_roots {
            for root in roots {
                validate_root_rule(root)?;
            }
        }
        if self.max_timeout_secs == Some(0) {
            return Err(invalid_rule("max_timeout_secs", "must be >= 1"));
        }
        if self.max_output_bytes == Some(0) {
            return Err(invalid_rule("max_output_bytes", "must be >= 1"));
        }
        if let Some(sb) = &self.sandbox {
            if sb.require_network_namespace == Some(true) && sb.network_namespace == Some(false) {
                return Err(invalid_rule(
                    "sandbox",
                    "require_network_namespace=true conflicts with network_namespace=false",
                ));
            }
            if self.allow_network == Some(false) && sb.network_namespace == Some(false) {
                return Err(invalid_rule(
                    "sandbox",
                    "allow_network=false conflicts with sandbox.network_namespace=false",
                ));
            }
            if sb.max_open_files == Some(0) {
                return Err(invalid_rule("sandbox.max_open_files", "must be >= 1"));
            }
            if sb.max_memory_bytes == Some(0) {
                return Err(invalid_rule("sandbox.max_memory_bytes", "must be >= 1"));
            }
            if sb.max_cpu_secs == Some(0) {
                return Err(invalid_rule("sandbox.max_cpu_secs", "must be >= 1"));
            }
        }
        Ok(())
    }

    /// Validates this policy and strictly intersects it with `host` (deny-wins, tightening only).
    pub fn intersect(
        &self,
        scope_id: &str,
        host: &ShellHostCeiling,
    ) -> Result<EffectiveShellPolicy, ShellScopePolicyError> {
        let clean_scope = validate_scope_id(scope_id)?;
        self.validate()?;
        let host_sandbox = match &host.safe_shell {
            Some(pol) => tighten_sandbox_configs(&host.sandbox, &pol.sandbox),
            None => host.sandbox.clone(),
        };
        let sandbox = tighten_sandbox(&host_sandbox, self.sandbox.as_ref(), self.allow_network);
        let host_timeout = host.max_timeout_secs.map(|c| c.max(1));
        let max_timeout_secs = min_opt(host_timeout, self.max_timeout_secs);
        let timeout_capped_by_scope = match (host_timeout, self.max_timeout_secs) {
            (None, Some(_)) => true,
            (Some(h), Some(s)) => s < h,
            _ => false,
        };
        let host_output_cap = host.max_output_bytes.min(MAX_TOOL_OUTPUT_BYTES);
        let max_output_bytes = self
            .max_output_bytes
            .map_or(host_output_cap, |s| host_output_cap.min(s));
        let host_workspace_jail =
            host.workspace_jail || host.safe_shell.as_ref().is_some_and(|p| p.workspace_jail);
        let host_jail_root = if host_workspace_jail {
            host.jail_root.clone().or_else(|| {
                host.safe_shell
                    .as_ref()
                    .and_then(SafeShell::check_root_cwd)
                    .map(Path::to_path_buf)
            })
        } else {
            None
        };
        let spill_dir = host
            .spill_dir
            .clone()
            .or_else(|| host.safe_shell.as_ref().and_then(|p| p.spill_dir.clone()));
        Ok(EffectiveShellPolicy {
            scope_id: clean_scope.to_string(),
            host_safe_shell: host.safe_shell.clone(),
            host_workspace_jail,
            host_jail_root,
            spill_dir,
            scope: self.clone(),
            sandbox,
            max_timeout_secs,
            timeout_capped_by_scope,
            max_output_bytes,
            has_scope_output_cap: self.max_output_bytes.is_some(),
        })
    }

    fn has_command_rules(&self) -> bool {
        self.allowed_commands.is_some()
            || !self.denied_commands.is_empty()
            || self.allowed_prefixes.is_some()
            || !self.denied_prefixes.is_empty()
    }
}

/// Host/global shell policy ceiling against which a [`ShellScopePolicy`] is strictly intersected.
#[derive(Debug, Clone)]
pub struct ShellHostCeiling {
    /// Active host [`SafeShell`] policy, when installed.
    pub safe_shell: Option<SafeShell>,
    /// Active host [`SandboxConfig`] (defaults to [`SandboxConfig::unconfined`]).
    pub sandbox: SandboxConfig,
    /// Whether the host restricts execution to `jail_root` (also implied by `safe_shell.workspace_jail`).
    pub workspace_jail: bool,
    /// Host workspace jail root directory when `workspace_jail` is `true`.
    pub jail_root: Option<PathBuf>,
    /// Trusted spillover directory exempted from path-containment checks.
    pub spill_dir: Option<PathBuf>,
    /// Optional host upper bound on command timeout in seconds.
    pub max_timeout_secs: Option<u64>,
    /// Host upper bound on returned output bytes (clamped to [`MAX_TOOL_OUTPUT_BYTES`]).
    pub max_output_bytes: usize,
}

impl Default for ShellHostCeiling {
    fn default() -> Self {
        Self {
            safe_shell: None,
            sandbox: SandboxConfig::unconfined(),
            workspace_jail: false,
            jail_root: None,
            spill_dir: None,
            max_timeout_secs: None,
            max_output_bytes: MAX_TOOL_OUTPUT_BYTES,
        }
    }
}

/// Result of strictly intersecting a validated [`ShellScopePolicy`] with a [`ShellHostCeiling`].
///
/// Host and scope allowlists are kept as separate conjuncts rather than merged into a single list
/// so disjoint allowlists deny every command instead of collapsing to an empty "allow all" vector.
#[derive(Debug, Clone)]
pub struct EffectiveShellPolicy {
    scope_id: String,
    host_safe_shell: Option<SafeShell>,
    host_workspace_jail: bool,
    host_jail_root: Option<PathBuf>,
    spill_dir: Option<PathBuf>,
    scope: ShellScopePolicy,
    /// Tightened sandbox configuration (monotonic `||` flags, `min` rlimits).
    pub sandbox: SandboxConfig,
    /// Tightened upper bound on command timeout in seconds.
    pub max_timeout_secs: Option<u64>,
    /// `true` when `max_timeout_secs` is strictly tighter than the host timeout cap.
    pub timeout_capped_by_scope: bool,
    /// Tightened upper bound on returned shell tool output bytes.
    pub max_output_bytes: usize,
    has_scope_output_cap: bool,
}

/// Verified execution parameters returned after an [`EffectiveShellPolicy`] check succeeds.
#[derive(Debug, Clone)]
pub(crate) struct ApprovedScopeExec {
    pub(crate) scope_id: String,
    pub(crate) sandbox: SandboxConfig,
    pub(crate) max_timeout_secs: Option<u64>,
    pub(crate) timeout_capped_by_scope: bool,
    pub(crate) max_output_bytes: Option<usize>,
    pub(crate) pinned_cwd: Option<PathBuf>,
}

impl EffectiveShellPolicy {
    pub fn scope_id(&self) -> &str {
        &self.scope_id
    }

    pub fn scope_policy(&self) -> &ShellScopePolicy {
        &self.scope
    }

    /// Computes the canonical directory roots permitted by intersecting `scope.allowed_roots` with
    /// the host workspace jail root. Returns `Ok(None)` when neither restricts roots.
    pub fn effective_roots(&self) -> Result<Option<Vec<PathBuf>>, ShellScopePolicyError> {
        let canon_host = if self.host_workspace_jail {
            let Some(hr) = self.host_jail_root.as_deref() else {
                return Err(
                    self.deny("workspace jail enabled but no workspace `root_dir` is configured")
                );
            };
            Some(canonical_dir(hr).map_err(|e| {
                self.deny(format!(
                    "host workspace root '{}' is not an accessible directory ({e})",
                    hr.display()
                ))
            })?)
        } else {
            None
        };
        let Some(scope_roots) = self.scope.allowed_roots.as_deref() else {
            return Ok(canon_host.map(|h| vec![h]));
        };
        if scope_roots.is_empty() {
            return Err(self.deny("allowed_roots is empty; all commands are denied"));
        }
        let mut out = Vec::new();
        for raw in scope_roots {
            let Ok(canon_scope) = canonical_dir(Path::new(raw)) else {
                continue;
            };
            let intersected = match &canon_host {
                Some(h) if canon_scope.starts_with(h) => Some(canon_scope),
                Some(h) if h.starts_with(&canon_scope) => Some(h.clone()),
                Some(_) => None,
                None => Some(canon_scope),
            };
            if let Some(root) = intersected {
                if !out.contains(&root) {
                    out.push(root);
                }
            }
        }
        if out.is_empty() {
            return Err(self.deny(match canon_host {
                Some(h) => format!(
                    "allowed_roots has no accessible directory intersecting host workspace root '{}'",
                    h.display()
                ),
                None => "allowed_roots contains no accessible directory".into(),
            }));
        }
        Ok(Some(out))
    }

    /// Checks `command` and optional `cwd` for local execution, returning the pinned canonical
    /// working directory when root containment is active.
    pub fn check_command(
        &self,
        command: &str,
        cwd: Option<&Path>,
    ) -> Result<Option<PathBuf>, ShellScopePolicyError> {
        self.check_execution(command, cwd, None, None)
    }

    /// Checks `command`, `cwd` (falling back to `fallback_root` or process cwd when root-confined),
    /// and sandbox readiness. `backend_applies_netns` is `None` for local execution and
    /// `Some(backend.applies_network_namespace(&self.sandbox))` for a custom [`BashOperations`].
    pub(crate) fn check_execution(
        &self,
        command: &str,
        cwd: Option<&Path>,
        fallback_root: Option<&Path>,
        backend_applies_netns: Option<bool>,
    ) -> Result<Option<PathBuf>, ShellScopePolicyError> {
        // 1. Host SafeShell ceiling always runs first and can never be relaxed by a scope policy.
        if let Some(ref host_pol) = self.host_safe_shell {
            host_pol.check_command(command).map_err(|e| self.deny(e))?;
        }

        // 2. Scope command & prefix rules (deny-wins, explicit empty allowlists deny all).
        self.check_scope_command_rules(command)?;

        // 3. Canonical root intersection, cwd containment, and referenced-path containment.
        let pinned_cwd = self.check_roots_and_cwd(command, cwd, fallback_root)?;

        // 4. Mandatory/strict sandbox readiness (fail closed if required isolation is unavailable).
        let requires_netns = self.sandbox.require_network_namespace
            || (self.sandbox.strict && self.sandbox.network_namespace);
        if requires_netns && backend_applies_netns == Some(false) {
            return Err(self.deny(
                "network isolation is required, but the configured shell backend does not enforce network_namespace",
            ));
        }
        let check_local_sandbox = !self.sandbox.is_empty()
            && (self.sandbox.strict
                || (self.sandbox.require_network_namespace && backend_applies_netns.is_none()));
        if check_local_sandbox {
            wrap_command_in_sandbox(
                "bash",
                &["-c", command],
                &self.sandbox,
                cached_sandbox_capabilities(),
            )
            .map_err(|e| self.deny(e))?;
        }

        Ok(pinned_cwd)
    }

    fn check_scope_command_rules(&self, command: &str) -> Result<(), ShellScopePolicyError> {
        if self
            .scope
            .allowed_commands
            .as_ref()
            .is_some_and(Vec::is_empty)
        {
            return Err(self.deny("allowed_commands is empty; all commands are denied"));
        }
        if self
            .scope
            .allowed_prefixes
            .as_ref()
            .is_some_and(Vec::is_empty)
        {
            return Err(self.deny("allowed_prefixes is empty; all commands are denied"));
        }
        if !self.scope.has_command_rules() {
            return Ok(());
        }
        let has_allowlist =
            self.scope.allowed_commands.is_some() || self.scope.allowed_prefixes.is_some();
        visit_command_segments(command, &mut |raw_trimmed| {
            let parsed = parse_command_segment(raw_trimmed, has_allowlist)?;
            for deny in &self.scope.denied_commands {
                if parsed
                    .deny_views
                    .iter()
                    .any(|view| command_matches_deny(view, deny))
                {
                    return Err(format!(
                        "command blocked by denied_commands entry '{deny}'"
                    ));
                }
            }
            for deny in &self.scope.denied_prefixes {
                if parsed
                    .deny_views
                    .iter()
                    .any(|view| prefix_matches_deny(view, deny))
                {
                    return Err(format!(
                        "command blocked by denied_prefixes entry '{deny}'"
                    ));
                }
            }
            // `allow_words` is `None` only when every token in the segment was a pure `NAME=VALUE`
            // assignment (no wrappers, no redirections, and no restricted env override).
            let Some(allow_words) = parsed.allow_words.as_deref() else {
                return Ok(());
            };
            if let Some(ref allows) = self.scope.allowed_commands {
                let first = allow_words[0];
                if !allows.iter().any(|allow| first == allow) {
                    return Err(format!(
                        "command '{first}' is not permitted by allowed_commands"
                    ));
                }
            }
            if let Some(ref allows) = self.scope.allowed_prefixes {
                let joined = allow_words.join(" ");
                if !allows
                    .iter()
                    .any(|allow| allow_prefix_matches(&joined, allow))
                {
                    return Err(format!(
                        "command '{joined}' does not match any allowed_prefixes entry"
                    ));
                }
            }
            Ok(())
        })
        .map_err(|e| self.deny(e))
    }

    fn check_roots_and_cwd(
        &self,
        command: &str,
        cwd: Option<&Path>,
        fallback_root: Option<&Path>,
    ) -> Result<Option<PathBuf>, ShellScopePolicyError> {
        let Some(roots) = self.effective_roots()? else {
            return Ok(None);
        };
        if self.scope.allowed_roots.is_none() {
            // Only the host workspace jail is active.
            let host_root = self
                .host_jail_root
                .as_deref()
                .expect("effective_roots verified host_jail_root is Some");
            let canon_host = &roots[0];
            let candidate = cwd.unwrap_or(host_root);
            let canon_cwd = canonical_dir(candidate).map_err(|e| {
                self.deny(format!(
                    "working directory '{}' is not an accessible directory ({e})",
                    candidate.display()
                ))
            })?;
            if !canon_cwd.starts_with(canon_host) {
                return Err(self.deny(format!(
                    "working directory '{}' escapes host workspace root '{}'",
                    candidate.display(),
                    canon_host.display()
                )));
            }
            if !self
                .host_safe_shell
                .as_ref()
                .is_some_and(|p| p.workspace_jail)
            {
                check_workspace_jail(command, host_root, self.spill_dir.as_deref())
                    .map_err(|e| self.deny(e))?;
            }
            return Ok(Some(canon_cwd));
        }

        let candidate = match cwd.or(self.host_jail_root.as_deref()).or(fallback_root) {
            Some(dir) => dir.to_path_buf(),
            None => std::env::current_dir().map_err(|e| {
                self.deny(format!("cannot determine current working directory ({e})"))
            })?,
        };
        let canon_cwd = canonical_dir(&candidate).map_err(|e| {
            self.deny(format!(
                "working directory '{}' is not an accessible directory ({e})",
                candidate.display()
            ))
        })?;
        if !roots.iter().any(|root| canon_cwd.starts_with(root)) {
            let roots_desc = roots
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(self.deny(format!(
                "working directory '{}' is outside allowed roots [{roots_desc}]",
                canon_cwd.display()
            )));
        }
        check_command_paths_in_roots(command, &canon_cwd, &roots, self.spill_dir.as_deref())
            .map_err(|e| self.deny(e))?;
        Ok(Some(canon_cwd))
    }

    fn deny(&self, reason: impl Into<String>) -> ShellScopePolicyError {
        ShellScopePolicyError::Denied {
            scope_id: self.scope_id.clone(),
            reason: reason.into(),
        }
    }
}

/// Reads and strictly validates `policy:scope:<scope_id>:shell` directly from `store`.
///
/// Returns `Ok(None)` when the node is absent or deleted. Fails closed on invalid `scope_id`, any
/// Store read error (including expired or epoch-revoked scope tokens), malformed JSON, unknown
/// fields, or invalid rules. Callers attaching a scope-bound Store handle must supply a `scope_id`
/// included in that handle's `read_scopes`, because scope-bound Stores hide unreadable nodes as
/// absent.
pub fn load_shell_scope_policy(
    store: &dyn StoreBackend,
    scope_id: &str,
) -> Result<Option<ShellScopePolicy>, ShellScopePolicyError> {
    let clean_scope = validate_scope_id(scope_id)?;
    let node_id = format!("{SCOPE_POLICY_PREFIX}{clean_scope}:{SHELL_SCOPE_POLICY_KEY}");
    let node = store
        .node_get(&node_id)
        .map_err(|detail| ShellScopePolicyError::StoreRead {
            scope_id: clean_scope.to_string(),
            node_id: node_id.clone(),
            detail,
        })?;
    let Some(node) = node.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    ShellScopePolicy::from_value(&node.body)
        .map(Some)
        .map_err(|e| e.with_node_id(&node_id))
}

/// Resolved `(store, scope_id)` pair for a single scope-policy lookup.
pub(crate) type ResolvedScopeTarget = (Arc<dyn StoreBackend>, String);

/// Optional Store handle and fallback active `scope_id` used to load [`ShellScopePolicy`] at the
/// shell execution boundary.
#[derive(Clone, Default)]
pub struct ShellScopePolicyResolver {
    store: Option<Arc<dyn StoreBackend>>,
    scope_id: Option<String>,
}

impl fmt::Debug for ShellScopePolicyResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellScopePolicyResolver")
            .field("has_store", &self.store.is_some())
            .field("scope_id", &self.scope_id)
            .finish()
    }
}

impl ShellScopePolicyResolver {
    /// Builds a resolver reading from `store` (defaulting `scope_id` to [`DEFAULT_SCOPE_ID`]).
    pub fn with_store(store: impl Into<Arc<dyn StoreBackend>>) -> Self {
        Self {
            store: Some(store.into()),
            scope_id: None,
        }
    }

    /// Sets or replaces the Store handle while preserving any configured `scope_id`.
    pub fn set_store(mut self, store: impl Into<Arc<dyn StoreBackend>>) -> Self {
        self.store = Some(store.into());
        self
    }

    /// Sets the fallback active `scope_id` used when `ctx.trusted()["scope_id"]` is absent.
    pub fn with_scope_id(mut self, scope_id: impl Into<String>) -> Self {
        self.scope_id = Some(scope_id.into());
        self
    }

    /// Returns the configured fallback `scope_id`, if any.
    pub fn scope_id(&self) -> Option<&str> {
        self.scope_id.as_deref()
    }

    /// Returns `true` when either a Store handle or an explicit `scope_id` is configured.
    pub fn is_configured(&self) -> bool {
        self.store.is_some() || self.scope_id.is_some()
    }

    /// Resolves `(store, scope_id)` from `ctx` extensions, this resolver, and trusted metadata.
    ///
    /// Returns `Ok(None)` when no Store is attached and no `scope_id` was configured on the
    /// resolver or supplied in trusted metadata.
    pub(crate) fn resolve_target(
        &self,
        ctx: Option<&Context>,
        trusted_override: Option<&BTreeMap<String, Value>>,
    ) -> Result<Option<ResolvedScopeTarget>, ShellScopePolicyError> {
        let ctx_resolver = ctx.and_then(|c| {
            c.extensions
                .get::<ShellScopePolicyResolver>()
                .map(|r| (*r).clone())
        });
        let store = ctx_resolver
            .as_ref()
            .and_then(|r| r.store.clone())
            .or_else(|| self.store.clone())
            .or_else(|| {
                ctx.and_then(|c| {
                    c.extensions
                        .get::<AttachedBackend>()
                        .map(|att| Arc::clone(&att.backend))
                })
            });
        let explicit_scope = ctx_resolver
            .as_ref()
            .and_then(|r| r.scope_id.as_deref())
            .or(self.scope_id.as_deref());
        let ctx_trusted = ctx.map(|c| c.trusted());
        let trusted_val = match trusted_override {
            Some(t) => t.get(TRUSTED_SCOPE_ID),
            None => ctx_trusted.as_ref().and_then(|t| t.get(TRUSTED_SCOPE_ID)),
        };
        let trusted_scope = match trusted_val {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(other) => {
                return Err(ShellScopePolicyError::InvalidScopeId {
                    scope_id: other.to_string(),
                    reason: "trusted scope_id must be a string".into(),
                });
            }
        };
        let requested_scope = trusted_scope.or(explicit_scope);
        if let Some(raw) = requested_scope {
            let clean = validate_scope_id(raw)?;
            let Some(store) = store else {
                return Err(ShellScopePolicyError::MissingStore {
                    scope_id: clean.to_string(),
                });
            };
            return Ok(Some((store, clean.to_string())));
        }
        Ok(store.map(|s| (s, DEFAULT_SCOPE_ID.to_string())))
    }
}

/// Inputs for a single synchronous load-and-enforce pass inside `run_shell_policy_check`.
pub(crate) struct ScopeEvalRequest {
    pub(crate) store: Arc<dyn StoreBackend>,
    pub(crate) scope_id: String,
    pub(crate) command: String,
    pub(crate) ceiling: ShellHostCeiling,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) fallback_root: Option<PathBuf>,
    pub(crate) backend: Option<Arc<dyn BashOperations>>,
}

/// Loads `policy:scope:<scope_id>:shell` and enforces it against `req.ceiling`.
///
/// Returns `Ok(None)` when the policy node is absent or deleted (after verifying the Store read
/// itself succeeded, so expired/revoked scope tokens still fail closed).
pub(crate) fn evaluate_scope_policy(
    req: &ScopeEvalRequest,
) -> Result<Option<ApprovedScopeExec>, ShellScopePolicyError> {
    let Some(policy) = load_shell_scope_policy(req.store.as_ref(), &req.scope_id)? else {
        return Ok(None);
    };
    let effective = policy.intersect(&req.scope_id, &req.ceiling)?;
    let backend_netns = req
        .backend
        .as_deref()
        .map(|b| b.applies_network_namespace(&effective.sandbox));
    let pinned_cwd = effective.check_execution(
        &req.command,
        req.cwd.as_deref(),
        req.fallback_root.as_deref(),
        backend_netns,
    )?;
    Ok(Some(ApprovedScopeExec {
        scope_id: effective.scope_id,
        sandbox: effective.sandbox,
        max_timeout_secs: effective.max_timeout_secs,
        timeout_capped_by_scope: effective.timeout_capped_by_scope,
        max_output_bytes: effective
            .has_scope_output_cap
            .then_some(effective.max_output_bytes),
        pinned_cwd,
    }))
}

/// Composes an opaque host [`ShellSandbox`] (whose `sandbox_config()` is `None`) inside a
/// scope-tightened [`SandboxConfig`] so neither the host hook nor the scope tightening is dropped.
struct LayeredSandbox {
    outer: SandboxConfig,
    inner: Arc<dyn ShellSandbox>,
}

impl ShellSandbox for LayeredSandbox {
    fn wrap(
        &self,
        program: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>, Vec<String>), String> {
        let (inner_prog, inner_args, mut diags) = self.inner.wrap(program, args)?;
        let arg_refs: Vec<&str> = inner_args.iter().map(String::as_str).collect();
        let (prog, argv, outer_diags) = wrap_command_in_sandbox(
            &inner_prog,
            &arg_refs,
            &self.outer,
            cached_sandbox_capabilities(),
        )?;
        diags.extend(outer_diags);
        Ok((prog, argv, diags))
    }

    fn network_namespace_active(&self) -> bool {
        crate::sandbox::network_namespace_active(&self.outer, cached_sandbox_capabilities())
            || self.inner.network_namespace_active()
    }
}

/// Applies `tightened` onto an existing optional [`ShellSandbox`] hook, returning the updated hook
/// and whether `net:<domain>` grants are structurally allowed to lift `network_namespace`.
pub(crate) fn apply_tightened_sandbox_hook(
    hook: Option<Arc<dyn ShellSandbox>>,
    hook_sandbox: Option<&SandboxConfig>,
    tightened: &SandboxConfig,
) -> (Option<Arc<dyn ShellSandbox>>, bool) {
    match (hook, hook_sandbox) {
        (None, _) => {
            let next =
                (!tightened.is_empty()).then(|| Arc::new(tightened.clone()) as Arc<dyn ShellSandbox>);
            (next, !tightened.require_network_namespace)
        }
        (Some(existing), Some(cfg)) => {
            if cfg == tightened {
                (Some(existing), !tightened.require_network_namespace)
            } else {
                let next = (!tightened.is_empty())
                    .then(|| Arc::new(tightened.clone()) as Arc<dyn ShellSandbox>);
                (next, !tightened.require_network_namespace)
            }
        }
        (Some(opaque), None) => {
            if tightened.is_empty() {
                (Some(opaque), false)
            } else {
                (
                    Some(Arc::new(LayeredSandbox {
                        outer: tightened.clone(),
                        inner: opaque,
                    }) as Arc<dyn ShellSandbox>),
                    false,
                )
            }
        }
    }
}

fn min_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

pub(crate) fn tighten_sandbox_configs(a: &SandboxConfig, b: &SandboxConfig) -> SandboxConfig {
    let require_net = a.require_network_namespace || b.require_network_namespace;
    SandboxConfig {
        pid_namespace: a.pid_namespace || b.pid_namespace,
        network_namespace: a.network_namespace || b.network_namespace || require_net,
        require_network_namespace: require_net,
        mount_namespace: a.mount_namespace || b.mount_namespace,
        max_open_files: min_opt(a.max_open_files, b.max_open_files),
        max_processes: min_opt(a.max_processes, b.max_processes),
        max_memory_bytes: min_opt(a.max_memory_bytes, b.max_memory_bytes),
        max_cpu_secs: min_opt(a.max_cpu_secs, b.max_cpu_secs),
        strict: a.strict || b.strict,
    }
}

fn tighten_sandbox(
    host: &SandboxConfig,
    scope: Option<&ScopeSandboxPolicy>,
    allow_network: Option<bool>,
) -> SandboxConfig {
    let deny_net = allow_network == Some(false);
    let overlay = SandboxConfig {
        pid_namespace: scope.is_some_and(|s| s.pid_namespace == Some(true)),
        network_namespace: scope.is_some_and(|s| s.network_namespace == Some(true)) || deny_net,
        require_network_namespace: scope.is_some_and(|s| s.require_network_namespace == Some(true))
            || deny_net,
        mount_namespace: scope.is_some_and(|s| s.mount_namespace == Some(true)),
        max_open_files: scope.and_then(|s| s.max_open_files),
        max_processes: scope.and_then(|s| s.max_processes),
        max_memory_bytes: scope.and_then(|s| s.max_memory_bytes),
        max_cpu_secs: scope.and_then(|s| s.max_cpu_secs),
        strict: scope.is_some_and(|s| s.strict == Some(true)),
    };
    tighten_sandbox_configs(host, &overlay)
}

fn canonical_dir(path: &Path) -> Result<PathBuf, String> {
    let canon = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    if !canon.is_dir() {
        return Err("not a directory".into());
    }
    Ok(canon)
}

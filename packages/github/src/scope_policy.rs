//! Per-Scope fail-closed GitHub actuator policy (`policy:scope:<scope_id>:github`).
//!
//! The Store owns only the opaque, owner-protected node at `policy:scope:<scope_id>:github` and
//! never parses GitHub policy fields. This module strictly parses and validates
//! [`GithubScopePolicy`], intersects it (deny-wins, tighten-only) with [`GithubHostCeiling`], and
//! evaluates every GitHub tool/RPC action before credentials, Store data, or the network are
//! touched.

use crate::config::RepoSlug;
use crate::PLUGIN_NAME;
use impromptu_core::redact::redact_secrets;
use impromptu_core::state::{
    redact_uri_passwords_in_text, AttachedBackend, StoreBackend, StoreBackendExt,
    E_APPROVAL_REQUIRED, MAX_SCOPE_INHERITANCE_HOPS, PERMISSION_DENIED_PREFIX,
};
use impromptu_core::tool::{ContextToolExt, DoorClass};
use impromptu_core::Context;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

/// Default Scope ID used when a Store is attached without an explicit `scope_id`.
pub const DEFAULT_SCOPE_ID: &str = "default";
/// Store node ID prefix for owner-protected per-Scope policy nodes.
pub const SCOPE_POLICY_PREFIX: &str = "policy:scope:";
/// Package key suffix in `policy:scope:<scope_id>:github`.
pub const GITHUB_SCOPE_POLICY_KEY: &str = PLUGIN_NAME;
/// Host-stamped `ctx.trusted()` key naming the active turn's `scope_id`.
pub const TRUSTED_SCOPE_ID: &str = "scope_id";
/// Host-stamped `ctx.trusted()` boolean key attesting human approval for the current GitHub write.
pub const TRUSTED_WRITE_APPROVED: &str = "github_write_approved";

/// Maximum byte length of a canonical `scope_id` (matches `impromptu_store` so
/// `policy:scope:<scope_id>:<pkg>` stays unambiguous within the 256-byte node ID limit).
const MAX_SCOPE_ID_LEN: usize = 112;

/// Canonical ASCII-lowercased `(owner, repo)` pair.
pub type RepoKey = (String, String);

/// Resolved `(store, scope_id)` pair for a single policy lookup.
pub type ResolvedScopeTarget = (Arc<dyn StoreBackend>, String);

fn default_true() -> bool {
    true
}

/// Structured fail-closed error returned when loading, validating, or enforcing a GitHub Scope
/// policy. Every formatted message starts with [`PERMISSION_DENIED_PREFIX`] so RPC boundaries map
/// denials to `Forbidden`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GithubScopePolicyError {
    /// `scope_id` failed canonical syntax validation.
    InvalidScopeId(String),
    /// An explicit `scope_id` (configured or host-trusted) was requested without an attached Store.
    MissingStore { scope_id: String },
    /// Reading `policy:scope:<scope_id>:github` failed (including revoked epoch, expired token, or
    /// timeout).
    StoreRead { node_id: String, detail: String },
    /// Policy JSON was not an object, had unknown/duplicate fields, or had wrong field types.
    MalformedPolicy(String),
    /// A policy or host-ceiling rule failed semantic validation (e.g. malformed `owner/repo`).
    InvalidRule(String),
    /// Host-trusted `github_write_approved` metadata was present with a non-boolean type.
    InvalidApproval(String),
    /// Target repository (or unbounded repository search/wildcard) was denied by policy.
    RepoDenied { scope_id: String, detail: String },
    /// Requested GitHub action was denied by `allowed_actions`, `read_only`, or an `allow_*` gate.
    ActionDenied {
        scope_id: String,
        action: GithubAction,
        detail: String,
    },
    /// Write action requires host-verified human approval (`E_APPROVAL_REQUIRED`).
    ApprovalRequired {
        scope_id: String,
        action: GithubAction,
        repo: Option<String>,
    },
}

impl fmt::Display for GithubScopePolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PERMISSION_DENIED_PREFIX}")?;
        match self {
            Self::InvalidScopeId(detail) => {
                write!(f, "invalid github scope_id: {detail}")
            }
            Self::MissingStore { scope_id } => {
                write!(
                    f,
                    "github scope '{scope_id}' requires an attached Store to read \
                     {SCOPE_POLICY_PREFIX}{scope_id}:{GITHUB_SCOPE_POLICY_KEY}"
                )
            }
            Self::StoreRead { node_id, detail } => {
                write!(
                    f,
                    "failed to read github scope policy '{node_id}': {detail}"
                )
            }
            Self::MalformedPolicy(detail) => {
                write!(f, "malformed github scope policy: {detail}")
            }
            Self::InvalidRule(detail) => {
                write!(f, "invalid github scope policy rule: {detail}")
            }
            Self::InvalidApproval(detail) => {
                write!(f, "invalid github write approval metadata: {detail}")
            }
            Self::RepoDenied { scope_id, detail } => {
                write!(
                    f,
                    "github policy for scope '{scope_id}' denied repo: {detail}"
                )
            }
            Self::ActionDenied {
                scope_id,
                action,
                detail,
            } => {
                write!(
                    f,
                    "github policy for scope '{scope_id}' denied action '{action}': {detail}"
                )
            }
            Self::ApprovalRequired {
                scope_id,
                action,
                repo,
            } => match repo {
                Some(r) => write!(
                    f,
                    "[{E_APPROVAL_REQUIRED}] github policy for scope '{scope_id}' requires \
                     approval for action '{action}' on '{r}'"
                ),
                None => write!(
                    f,
                    "[{E_APPROVAL_REQUIRED}] github policy for scope '{scope_id}' requires \
                     approval for action '{action}'"
                ),
            },
        }
    }
}

impl std::error::Error for GithubScopePolicyError {}

/// Typed GitHub action governed by [`GithubScopePolicy`] and [`GithubHostCeiling`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GithubAction {
    /// `github_issue_list` (REST API or synced Store read).
    IssueList,
    /// `github_issue_get` (REST API or synced Store read).
    IssueGet,
    /// `github_issue_create` (outbound one-way write).
    IssueCreate,
    /// `github_issue_comment` (outbound write).
    IssueComment,
    /// `github_issue_update` non-close edits (title, body, labels, reopen).
    IssueUpdate,
    /// Closing an issue via `github_issue_update` (`state = "closed"` or close `state_reason`).
    IssueClose,
    /// `github_commit_lookup` (REST API read).
    CommitLookup,
    /// `github_repo_preview` (REST API read or repository search).
    RepoPreview,
    /// `github/sync` (inbound read-only GitHub REST polling persisted into the local Store;
    /// local Store writes remain enforced by the Store's `write_scopes`, and `allowed_actions`
    /// can disable `sync` directly).
    Sync,
    /// Pull-request creation (no actuator tool currently ships in `packages/github`; blocked by
    /// default in [`GithubHostCeiling`]).
    CreatePr,
    /// Pull-request merge (no actuator tool currently ships in `packages/github`; blocked by
    /// default in [`GithubHostCeiling`]).
    Merge,
}

impl GithubAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IssueList => "issue_list",
            Self::IssueGet => "issue_get",
            Self::IssueCreate => "issue_create",
            Self::IssueComment => "issue_comment",
            Self::IssueUpdate => "issue_update",
            Self::IssueClose => "issue_close",
            Self::CommitLookup => "commit_lookup",
            Self::RepoPreview => "repo_preview",
            Self::Sync => "sync",
            Self::CreatePr => "create_pr",
            Self::Merge => "merge",
        }
    }

    /// Returns `true` for outbound GitHub mutation actions.
    pub const fn is_write(self) -> bool {
        matches!(
            self,
            Self::IssueCreate
                | Self::IssueComment
                | Self::IssueUpdate
                | Self::IssueClose
                | Self::CreatePr
                | Self::Merge
        )
    }

    /// Base [`DoorClass`] matching `packages/github`'s tool declarations.
    pub const fn door_class(self) -> DoorClass {
        match self {
            Self::IssueList
            | Self::IssueGet
            | Self::CommitLookup
            | Self::RepoPreview
            | Self::Sync => DoorClass::Read,
            Self::IssueComment | Self::IssueUpdate | Self::IssueClose => DoorClass::TwoWay,
            Self::IssueCreate | Self::CreatePr | Self::Merge => DoorClass::OneWay,
        }
    }
}

impl fmt::Display for GithubAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validates a canonical `scope_id` matching the Store's `policy:scope:<scope_id>:<pkg>` grammar:
/// `1..=112` bytes of `/`-delimited lowercase ASCII `[a-z0-9._-]` segments (at most
/// [`MAX_SCOPE_INHERITANCE_HOPS`] segments), no empty, `.`, or `..` segments, no leading/trailing
/// `-`, no whitespace, and no `:`.
pub fn validate_scope_id(raw: &str) -> Result<&str, GithubScopePolicyError> {
    if raw.is_empty() {
        return Err(GithubScopePolicyError::InvalidScopeId(
            "must not be empty".into(),
        ));
    }
    if raw.len() > MAX_SCOPE_ID_LEN {
        return Err(GithubScopePolicyError::InvalidScopeId(format!(
            "exceeds {MAX_SCOPE_ID_LEN} bytes"
        )));
    }
    if raw != raw.trim() {
        return Err(GithubScopePolicyError::InvalidScopeId(
            "must not have leading or trailing whitespace".into(),
        ));
    }
    let mut count = 0usize;
    for seg in raw.split('/') {
        count += 1;
        if count > MAX_SCOPE_INHERITANCE_HOPS {
            return Err(GithubScopePolicyError::InvalidScopeId(format!(
                "exceeds {MAX_SCOPE_INHERITANCE_HOPS} '/' segments"
            )));
        }
        if seg.is_empty() {
            return Err(GithubScopePolicyError::InvalidScopeId(format!(
                "empty '/' segment in '{raw}'"
            )));
        }
        if seg == "." || seg == ".." {
            return Err(GithubScopePolicyError::InvalidScopeId(format!(
                "relative segment '{seg}' is forbidden in '{raw}'"
            )));
        }
        if seg.starts_with('-') || seg.ends_with('-') {
            return Err(GithubScopePolicyError::InvalidScopeId(format!(
                "segment '{seg}' in '{raw}' must not start or end with '-'"
            )));
        }
        if !seg.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        }) {
            return Err(GithubScopePolicyError::InvalidScopeId(format!(
                "segment '{seg}' in '{raw}' must match [a-z0-9._-] (no ':' or uppercase)"
            )));
        }
    }
    Ok(raw)
}

/// Formats the deterministic owner-protected node ID `policy:scope:<scope_id>:github`.
pub fn github_scope_policy_node_id(scope_id: &str) -> Result<String, GithubScopePolicyError> {
    let clean = validate_scope_id(scope_id)?;
    Ok(format!(
        "{SCOPE_POLICY_PREFIX}{clean}:{GITHUB_SCOPE_POLICY_KEY}"
    ))
}

fn parse_policy_repo_key(field: &str, raw: &str) -> Result<RepoKey, GithubScopePolicyError> {
    if raw.is_empty() {
        return Err(GithubScopePolicyError::InvalidRule(format!(
            "{field} entry must not be empty"
        )));
    }
    if raw.chars().any(char::is_whitespace) {
        return Err(GithubScopePolicyError::InvalidRule(format!(
            "{field} entry '{raw}' must not contain whitespace"
        )));
    }
    let slug = RepoSlug::parse(raw)
        .map_err(|e| GithubScopePolicyError::InvalidRule(format!("{field}: {e}")))?;
    Ok(slug.normalized_key())
}

fn parse_repo_set(
    field: &str,
    entries: &[String],
) -> Result<BTreeSet<RepoKey>, GithubScopePolicyError> {
    let mut out = BTreeSet::new();
    for raw in entries {
        out.insert(parse_policy_repo_key(field, raw)?);
    }
    Ok(out)
}

fn format_repo_key((owner, repo): &RepoKey) -> String {
    format!("{owner}/{repo}")
}

fn intersect_opt_sets<T: Ord + Clone>(
    lhs: Option<BTreeSet<T>>,
    rhs: Option<BTreeSet<T>>,
) -> Option<BTreeSet<T>> {
    match (lhs, rhs) {
        (None, None) => None,
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (Some(a), Some(b)) => Some(a.intersection(&b).cloned().collect()),
    }
}

fn subtract_denied(
    allowed: Option<BTreeSet<RepoKey>>,
    denied: &BTreeSet<RepoKey>,
) -> Option<BTreeSet<RepoKey>> {
    allowed.map(|set| set.into_iter().filter(|k| !denied.contains(k)).collect())
}

/// Tighten-only per-Scope GitHub policy stored as opaque JSON at
/// `policy:scope:<scope_id>:github`.
///
/// All rules compose deny-wins against [`GithubHostCeiling`] and against each other (for example,
/// `read_only: true` still denies comments even when `allow_comment: Some(true)`, and
/// `denied_repos` always overrides `allowed_repos`). `Option<Vec<_>>` distinguishes unset (`None`,
/// no extra restriction) from explicit deny-all (`Some([])`). Repository matching is ASCII
/// case-insensitive via [`RepoSlug::normalized_key`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubScopePolicy {
    /// Optional `owner/repo` allowlist (`None` adds no restriction; `Some([])` denies all repos).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_repos: Option<Vec<String>>,
    /// `owner/repo` denylist (always wins over `allowed_repos`, case-insensitive).
    pub denied_repos: Vec<String>,
    /// Optional action allowlist (`None` adds no restriction; `Some([])` denies all actions).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_actions: Option<Vec<GithubAction>>,
    /// When `true`, denies every outbound GitHub write action (`Sync` remains gated by
    /// `allowed_actions`, repo rules, and the Store's `write_scopes`).
    pub read_only: bool,
    /// Tighten-only gate for `github_issue_create` (`Some(true)` never widens a host denial).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_create_issue: Option<bool>,
    /// Tighten-only gate for `github_issue_comment`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_comment: Option<bool>,
    /// Tighten-only gate for `github_issue_update` (also gates closing via `github_issue_update`
    /// so `allow_update_issue: false` cannot be bypassed by closing an issue).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_update_issue: Option<bool>,
    /// Tighten-only gate for closing issues (`state = "closed"` or close `state_reason`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_close: Option<bool>,
    /// Tighten-only gate for creating pull requests (default host ceiling is `false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_create_pr: Option<bool>,
    /// Tighten-only gate for merging pull requests (default host ceiling is `false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_merge: Option<bool>,
    /// When `true`, requires host-verified approval ([`TRUSTED_WRITE_APPROVED`]) for all outbound
    /// GitHub writes and escalates `TwoWay` writes' effective door to [`DoorClass::OneWay`].
    /// `false` never relaxes a host approval gate or a tool's base [`DoorClass::OneWay`].
    pub require_approval_for_writes: bool,
}

impl GithubScopePolicy {
    /// Strictly parses and validates a [`GithubScopePolicy`] from a JSON [`Value`].
    pub fn from_value(value: &Value) -> Result<Self, GithubScopePolicyError> {
        if !value.is_object() {
            return Err(GithubScopePolicyError::MalformedPolicy(
                "expected a JSON object".into(),
            ));
        }
        let policy: Self = serde_json::from_value(value.clone())
            .map_err(|e| GithubScopePolicyError::MalformedPolicy(e.to_string()))?;
        policy.validate()?;
        Ok(policy)
    }

    /// Strictly parses and validates a [`GithubScopePolicy`] from raw JSON text (rejecting
    /// non-objects, unknown fields, duplicate keys, wrong types, and invalid rules).
    pub fn from_json_str(raw: &str) -> Result<Self, GithubScopePolicyError> {
        // Guard against serde's derived `visit_seq` accepting JSON arrays (such as `[]`) for a
        // `#[serde(default)]` struct, while still deserializing directly from `raw` so duplicate
        // object keys fail closed.
        if !raw
            .trim_start_matches([' ', '\t', '\r', '\n'])
            .starts_with('{')
        {
            return Err(GithubScopePolicyError::MalformedPolicy(
                "expected a JSON object".into(),
            ));
        }
        let policy: Self = serde_json::from_str(raw)
            .map_err(|e| GithubScopePolicyError::MalformedPolicy(e.to_string()))?;
        policy.validate()?;
        Ok(policy)
    }

    /// Validates all repository rules in this policy.
    pub fn validate(&self) -> Result<(), GithubScopePolicyError> {
        if let Some(ref allowed) = self.allowed_repos {
            let _ = parse_repo_set("allowed_repos", allowed)?;
        }
        let _ = parse_repo_set("denied_repos", &self.denied_repos)?;
        Ok(())
    }

    /// Strictly intersects this Scope policy with `host` (deny-wins, never widening past `host`).
    pub fn intersect(
        &self,
        scope_id: &str,
        host: &GithubHostCeiling,
    ) -> Result<EffectiveGithubPolicy, GithubScopePolicyError> {
        let clean_scope = validate_scope_id(scope_id)?;
        let host_allowed = host
            .allowed_repos
            .as_deref()
            .map(|v| parse_repo_set("host.allowed_repos", v))
            .transpose()?;
        let mut denied_repos = parse_repo_set("host.denied_repos", &host.denied_repos)?;
        let scope_allowed = self
            .allowed_repos
            .as_deref()
            .map(|v| parse_repo_set("allowed_repos", v))
            .transpose()?;
        denied_repos.extend(parse_repo_set("denied_repos", &self.denied_repos)?);
        let allowed_repos = subtract_denied(
            intersect_opt_sets(host_allowed, scope_allowed),
            &denied_repos,
        );

        let host_actions = host
            .allowed_actions
            .as_ref()
            .map(|v| v.iter().copied().collect::<BTreeSet<_>>());
        let scope_actions = self
            .allowed_actions
            .as_ref()
            .map(|v| v.iter().copied().collect::<BTreeSet<_>>());
        let allowed_actions = intersect_opt_sets(host_actions, scope_actions);

        let require_approval_for_writes =
            host.require_approval_for_writes || self.require_approval_for_writes;
        let require_approval_for_one_way =
            host.require_approval_for_one_way || require_approval_for_writes;

        Ok(EffectiveGithubPolicy {
            scope_id: clean_scope.to_string(),
            allowed_repos,
            denied_repos,
            allowed_actions,
            read_only: host.read_only || self.read_only,
            allow_create_issue: host.allow_create_issue && self.allow_create_issue.unwrap_or(true),
            allow_comment: host.allow_comment && self.allow_comment.unwrap_or(true),
            allow_update_issue: host.allow_update_issue && self.allow_update_issue.unwrap_or(true),
            allow_close: host.allow_close && self.allow_close.unwrap_or(true),
            allow_create_pr: host.allow_create_pr && self.allow_create_pr.unwrap_or(true),
            allow_merge: host.allow_merge && self.allow_merge.unwrap_or(true),
            require_approval_for_writes,
            require_approval_for_one_way,
        })
    }
}

/// Host/global GitHub policy ceiling against which a [`GithubScopePolicy`] is strictly
/// intersected.
///
/// Defaults preserve existing behavior for `packages/github`'s seven shipped tools and
/// `github/sync`, while setting `allow_create_pr` and `allow_merge` to `false` because no
/// PR-create or PR-merge tool exists in this package. Existing host config guards (`public_safe`,
/// `allowed_issue_labels`, `allow_unauthenticated_read`, and tool [`DoorClass`] declarations) are
/// always enforced independently and cannot be relaxed by a Scope policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubHostCeiling {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_repos: Option<Vec<String>>,
    pub denied_repos: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_actions: Option<Vec<GithubAction>>,
    pub read_only: bool,
    #[serde(default = "default_true")]
    pub allow_create_issue: bool,
    #[serde(default = "default_true")]
    pub allow_comment: bool,
    #[serde(default = "default_true")]
    pub allow_update_issue: bool,
    #[serde(default = "default_true")]
    pub allow_close: bool,
    pub allow_create_pr: bool,
    pub allow_merge: bool,
    pub require_approval_for_writes: bool,
    pub require_approval_for_one_way: bool,
}

impl Default for GithubHostCeiling {
    fn default() -> Self {
        Self {
            allowed_repos: None,
            denied_repos: Vec::new(),
            allowed_actions: None,
            read_only: false,
            allow_create_issue: true,
            allow_comment: true,
            allow_update_issue: true,
            allow_close: true,
            allow_create_pr: false,
            allow_merge: false,
            require_approval_for_writes: false,
            require_approval_for_one_way: false,
        }
    }
}

impl GithubHostCeiling {
    /// Validates all repository rules in this host ceiling.
    pub fn validate(&self) -> Result<(), GithubScopePolicyError> {
        if let Some(ref allowed) = self.allowed_repos {
            let _ = parse_repo_set("host.allowed_repos", allowed)?;
        }
        let _ = parse_repo_set("host.denied_repos", &self.denied_repos)?;
        Ok(())
    }

    /// Strictly intersects two host ceilings (deny-wins), normalizing repository slugs.
    pub fn intersect(&self, other: &Self) -> Result<Self, GithubScopePolicyError> {
        let lhs_allowed = self
            .allowed_repos
            .as_deref()
            .map(|v| parse_repo_set("host.allowed_repos", v))
            .transpose()?;
        let rhs_allowed = other
            .allowed_repos
            .as_deref()
            .map(|v| parse_repo_set("host.allowed_repos", v))
            .transpose()?;
        let mut denied = parse_repo_set("host.denied_repos", &self.denied_repos)?;
        denied.extend(parse_repo_set("host.denied_repos", &other.denied_repos)?);
        let allowed = subtract_denied(intersect_opt_sets(lhs_allowed, rhs_allowed), &denied);

        let lhs_actions = self
            .allowed_actions
            .as_ref()
            .map(|v| v.iter().copied().collect::<BTreeSet<_>>());
        let rhs_actions = other
            .allowed_actions
            .as_ref()
            .map(|v| v.iter().copied().collect::<BTreeSet<_>>());
        let allowed_actions =
            intersect_opt_sets(lhs_actions, rhs_actions).map(|s| s.into_iter().collect());

        let require_approval_for_writes =
            self.require_approval_for_writes || other.require_approval_for_writes;
        Ok(Self {
            allowed_repos: allowed.map(|s| s.iter().map(format_repo_key).collect()),
            denied_repos: denied.iter().map(format_repo_key).collect(),
            allowed_actions,
            read_only: self.read_only || other.read_only,
            allow_create_issue: self.allow_create_issue && other.allow_create_issue,
            allow_comment: self.allow_comment && other.allow_comment,
            allow_update_issue: self.allow_update_issue && other.allow_update_issue,
            allow_close: self.allow_close && other.allow_close,
            allow_create_pr: self.allow_create_pr && other.allow_create_pr,
            allow_merge: self.allow_merge && other.allow_merge,
            require_approval_for_writes,
            require_approval_for_one_way: self.require_approval_for_one_way
                || other.require_approval_for_one_way
                || require_approval_for_writes,
        })
    }
}

/// Validated, canonicalized result of intersecting a [`GithubScopePolicy`] with a
/// [`GithubHostCeiling`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveGithubPolicy {
    scope_id: String,
    allowed_repos: Option<BTreeSet<RepoKey>>,
    denied_repos: BTreeSet<RepoKey>,
    allowed_actions: Option<BTreeSet<GithubAction>>,
    pub read_only: bool,
    pub allow_create_issue: bool,
    pub allow_comment: bool,
    pub allow_update_issue: bool,
    pub allow_close: bool,
    pub allow_create_pr: bool,
    pub allow_merge: bool,
    pub require_approval_for_writes: bool,
    pub require_approval_for_one_way: bool,
}

impl EffectiveGithubPolicy {
    /// Builds an effective policy from `host` alone (used when no Scope policy node exists).
    pub fn from_host(
        scope_id: &str,
        host: &GithubHostCeiling,
    ) -> Result<Self, GithubScopePolicyError> {
        GithubScopePolicy::default().intersect(scope_id, host)
    }

    pub fn scope_id(&self) -> &str {
        &self.scope_id
    }

    /// Canonical lowercase allowlist with `denied_repos` already subtracted (`Some(empty)` denies
    /// every repository).
    pub fn allowed_repos(&self) -> Option<&BTreeSet<RepoKey>> {
        self.allowed_repos.as_ref()
    }

    /// Canonical lowercase denylist.
    pub fn denied_repos(&self) -> &BTreeSet<RepoKey> {
        &self.denied_repos
    }

    /// Effective action allowlist (`Some(empty)` denies every action).
    pub fn allowed_actions(&self) -> Option<&BTreeSet<GithubAction>> {
        self.allowed_actions.as_ref()
    }

    pub fn has_repo_restrictions(&self) -> bool {
        self.allowed_repos.is_some() || !self.denied_repos.is_empty()
    }

    pub fn has_denied_repos(&self) -> bool {
        !self.denied_repos.is_empty()
    }

    /// Returns `true` when `slug` satisfies both `denied_repos` and `allowed_repos`
    /// (case-insensitively).
    pub fn allows_repo(&self, slug: &RepoSlug) -> bool {
        let key = slug.normalized_key();
        if self.denied_repos.contains(&key) {
            return false;
        }
        self.allowed_repos
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&key))
    }

    /// Returns `(any_repo_tags, exclude_repo_tags)` for Store query pushdown on wildcard
    /// `github_issue_list(from_store = true)`.
    pub(crate) fn store_repo_tag_filters(&self) -> (Vec<String>, Vec<String>) {
        let any_tags = match &self.allowed_repos {
            Some(set) => set.iter().map(|(o, r)| format!("repo:{o}/{r}")).collect(),
            None => Vec::new(),
        };
        let exclude_tags = self
            .denied_repos
            .iter()
            .map(|(o, r)| format!("repo:{o}/{r}"))
            .collect();
        (any_tags, exclude_tags)
    }

    /// Effective [`DoorClass`] for `action`; escalates `TwoWay` writes to `OneWay` when
    /// `require_approval_for_writes` is `true`, and never lowers a base `OneWay` door.
    pub const fn effective_door(&self, action: GithubAction) -> DoorClass {
        match action.door_class() {
            DoorClass::OneWay => DoorClass::OneWay,
            DoorClass::TwoWay if self.require_approval_for_writes => DoorClass::OneWay,
            other => other,
        }
    }

    /// Returns `true` when the actuator boundary requires host-verified approval for `action`.
    pub const fn requires_approval(&self, action: GithubAction) -> bool {
        (action.is_write() && self.require_approval_for_writes)
            || (matches!(action.door_class(), DoorClass::OneWay)
                && self.require_approval_for_one_way)
    }

    /// Checks whether `action` is permitted on `repo` (`None` checks repo-less/wildcard actions,
    /// still failing closed when `allowed_repos` is `Some(empty)`). Approval is checked last and
    /// never overrides repository, `allowed_actions`, `read_only`, or `allow_*` denials.
    pub fn check_action(
        &self,
        action: GithubAction,
        repo: Option<&RepoSlug>,
        write_approved: bool,
    ) -> Result<(), GithubScopePolicyError> {
        match repo {
            Some(slug) => {
                let key = slug.normalized_key();
                let canonical = format_repo_key(&key);
                if self.denied_repos.contains(&key) {
                    return Err(GithubScopePolicyError::RepoDenied {
                        scope_id: self.scope_id.clone(),
                        detail: format!("'{canonical}' is in denied_repos"),
                    });
                }
                if let Some(ref allowed) = self.allowed_repos {
                    if !allowed.contains(&key) {
                        return Err(GithubScopePolicyError::RepoDenied {
                            scope_id: self.scope_id.clone(),
                            detail: format!("'{canonical}' is not in allowed_repos"),
                        });
                    }
                }
            }
            None => {
                if self.allowed_repos.as_ref().is_some_and(BTreeSet::is_empty) {
                    return Err(GithubScopePolicyError::RepoDenied {
                        scope_id: self.scope_id.clone(),
                        detail: "allowed_repos is empty (all repositories denied)".into(),
                    });
                }
            }
        }

        if let Some(ref allowed) = self.allowed_actions {
            if !allowed.contains(&action) {
                return Err(GithubScopePolicyError::ActionDenied {
                    scope_id: self.scope_id.clone(),
                    action,
                    detail: "not in allowed_actions".into(),
                });
            }
        }

        if self.read_only && action.is_write() {
            return Err(GithubScopePolicyError::ActionDenied {
                scope_id: self.scope_id.clone(),
                action,
                detail: "policy is read_only".into(),
            });
        }

        let denied_flag = match action {
            GithubAction::IssueCreate if !self.allow_create_issue => Some("allow_create_issue"),
            GithubAction::IssueComment if !self.allow_comment => Some("allow_comment"),
            GithubAction::IssueUpdate if !self.allow_update_issue => Some("allow_update_issue"),
            GithubAction::IssueClose if !self.allow_close => Some("allow_close"),
            GithubAction::IssueClose if !self.allow_update_issue => Some("allow_update_issue"),
            GithubAction::CreatePr if !self.allow_create_pr => Some("allow_create_pr"),
            GithubAction::Merge if !self.allow_merge => Some("allow_merge"),
            _ => None,
        };
        if let Some(flag) = denied_flag {
            return Err(GithubScopePolicyError::ActionDenied {
                scope_id: self.scope_id.clone(),
                action,
                detail: format!("{flag} is false"),
            });
        }

        if self.requires_approval(action) && !write_approved {
            return Err(GithubScopePolicyError::ApprovalRequired {
                scope_id: self.scope_id.clone(),
                action,
                repo: repo.map(|s| format_repo_key(&s.normalized_key())),
            });
        }

        Ok(())
    }

    /// Checks whether unbounded `github_repo_preview(search_query = ...)` may run. Denied whenever
    /// `allowed_repos` is set so global search cannot bypass a repository allowlist; callers must
    /// still filter returned repositories when `denied_repos` is non-empty.
    pub fn check_repo_search(&self) -> Result<(), GithubScopePolicyError> {
        self.check_action(GithubAction::RepoPreview, None, false)?;
        if self.allowed_repos.is_some() {
            return Err(GithubScopePolicyError::RepoDenied {
                scope_id: self.scope_id.clone(),
                detail: "repository search is denied when allowed_repos is set; specify an \
                         explicit allowed repo"
                    .into(),
            });
        }
        Ok(())
    }
}

/// Computes the required [`GithubAction`]s for a `github_issue_update` request given already
/// lowercased `state` and `state_reason` values.
pub(crate) fn issue_update_actions(
    state: Option<&str>,
    state_reason: Option<&str>,
    has_content_edit: bool,
) -> Vec<GithubAction> {
    let is_close =
        state == Some("closed") || matches!(state_reason, Some("completed" | "not_planned"));
    let has_other_update =
        state == Some("open") || state_reason == Some("reopened") || has_content_edit;
    match (is_close, has_other_update) {
        (true, true) => vec![GithubAction::IssueUpdate, GithubAction::IssueClose],
        (true, false) => vec![GithubAction::IssueClose],
        (false, _) => vec![GithubAction::IssueUpdate],
    }
}

/// Extracts and validates `trusted["scope_id"]` fail-closed (`None` and `null` mean unset).
pub fn extract_trusted_scope_id(
    trusted: &BTreeMap<String, Value>,
) -> Result<Option<String>, GithubScopePolicyError> {
    match trusted.get(TRUSTED_SCOPE_ID) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => validate_scope_id(raw).map(|s| Some(s.to_string())),
        Some(_) => Err(GithubScopePolicyError::InvalidScopeId(format!(
            "trusted '{TRUSTED_SCOPE_ID}' must be a string"
        ))),
    }
}

/// Extracts `trusted["github_write_approved"]` fail-closed (`None` and `null` mean `false`;
/// non-boolean values such as `"true"` or `1` are rejected).
pub fn extract_trusted_write_approved(
    trusted: &BTreeMap<String, Value>,
) -> Result<bool, GithubScopePolicyError> {
    match trusted.get(TRUSTED_WRITE_APPROVED) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(GithubScopePolicyError::InvalidApproval(format!(
            "trusted '{TRUSTED_WRITE_APPROVED}' must be a boolean"
        ))),
    }
}

/// Reads and strictly parses `policy:scope:<scope_id>:github` directly from `store`.
///
/// Returns `Ok(None)` when the node is absent or soft-deleted, and fails closed on invalid
/// `scope_id`, Store read errors (including revoked `epoch` or expired `ScopeToken`), non-object
/// or unknown-field JSON, and invalid repository/action rules.
///
/// Callers attaching a scope-bound Store must ensure `scope_id` is in the token's `read_scopes`,
/// because the Store masks out-of-scope nodes as `Ok(None)` (while expired or revoked-epoch tokens
/// always return `Err`).
pub fn load_github_scope_policy(
    store: &dyn StoreBackend,
    scope_id: &str,
) -> Result<Option<GithubScopePolicy>, GithubScopePolicyError> {
    let node_id = github_scope_policy_node_id(scope_id)?;
    let node = store
        .node_get(&node_id)
        .map_err(|err| GithubScopePolicyError::StoreRead {
            node_id: node_id.clone(),
            detail: redact_secrets(&redact_uri_passwords_in_text(&err)),
        })?;
    match node {
        None => Ok(None),
        Some(n) if n.deleted => Ok(None),
        Some(n) => GithubScopePolicy::from_value(&n.body).map(Some),
    }
}

/// Resolves the `(StoreBackend, scope_id)` target used to load `policy:scope:<scope_id>:github`.
///
/// Validates both host-trusted `ctx.trusted()["scope_id"]` and any configured `scope_id` before
/// checking Store availability so an explicit Scope without an attached Store always fails closed
/// with [`GithubScopePolicyError::MissingStore`].
#[derive(Clone, Default)]
pub struct GithubScopePolicyResolver {
    store: Option<Arc<dyn StoreBackend>>,
    scope_id: Option<String>,
}

impl fmt::Debug for GithubScopePolicyResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GithubScopePolicyResolver")
            .field("has_store", &self.store.is_some())
            .field("scope_id", &self.scope_id)
            .finish()
    }
}

impl GithubScopePolicyResolver {
    pub fn with_store(store: impl Into<Arc<dyn StoreBackend>>) -> Self {
        Self {
            store: Some(store.into()),
            scope_id: None,
        }
    }

    pub fn set_store(mut self, store: impl Into<Arc<dyn StoreBackend>>) -> Self {
        self.store = Some(store.into());
        self
    }

    pub fn with_scope_id(mut self, scope_id: impl Into<String>) -> Self {
        self.scope_id = Some(scope_id.into());
        self
    }

    pub fn scope_id(&self) -> Option<&str> {
        self.scope_id.as_deref()
    }

    pub fn store(&self) -> Option<&Arc<dyn StoreBackend>> {
        self.store.as_ref()
    }

    pub fn is_configured(&self) -> bool {
        self.store.is_some() || self.scope_id.is_some()
    }

    /// Resolves the policy read target, preferring `self.store`, then `fallback_store`, then an
    /// in-process [`AttachedBackend`] on `ctx`. When a Store is present with no explicit Scope,
    /// defaults to [`DEFAULT_SCOPE_ID`].
    pub fn resolve_target(
        &self,
        fallback_store: Option<&Arc<dyn StoreBackend>>,
        ctx: Option<&Context>,
    ) -> Result<Option<ResolvedScopeTarget>, GithubScopePolicyError> {
        let trusted_scope = match ctx {
            Some(c) => extract_trusted_scope_id(&c.trusted())?,
            None => None,
        };
        let configured_scope = self
            .scope_id
            .as_deref()
            .map(validate_scope_id)
            .transpose()?
            .map(str::to_string);
        let explicit_scope = trusted_scope.or(configured_scope);

        let store = self
            .store
            .clone()
            .or_else(|| fallback_store.cloned())
            .or_else(|| {
                ctx.and_then(|c| c.extensions.get::<AttachedBackend>())
                    .map(|att| Arc::clone(&att.backend))
            });

        match (store, explicit_scope) {
            (Some(st), Some(sid)) => Ok(Some((st, sid))),
            (Some(st), None) => Ok(Some((st, DEFAULT_SCOPE_ID.to_string()))),
            (None, Some(scope_id)) => Err(GithubScopePolicyError::MissingStore { scope_id }),
            (None, None) => Ok(None),
        }
    }
}

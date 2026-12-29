//! Standalone OSS GitHub Issues plugin (`impromptu_github`, in-proc `Plugin` +
//! `impromptu-github` OOP binary) providing incremental Store-backed issue/comment sync,
//! idempotent progress/result commenting, label/state updates, commit landing checks,
//! author trust provenance, and fail-closed `public_safe` outbound leak guards.

pub mod client;
pub mod config;
pub mod guard;
pub mod scope_policy;
pub mod store_sync;

pub use client::{
    GithubApiError, GithubClient, GithubComment, GithubCommitDetail, GithubCompareResp,
    GithubIssue, GithubLabel, GithubLicenseRaw, GithubPullRef, GithubPullRequest, GithubReleaseRaw,
    GithubRepoDetail, GithubRepoMeta, GithubSearchReposResp, GithubUser, ListCommentsParams,
    ListIssuesParams, MAX_PREVIEW_TEXT_BYTES, PollListOutcome, PreviewFetchOutcome, now_epoch_ms,
    parse_git_trailers, parse_next_link, parse_rate_limit, truncate_utf8_bytes,
};
pub use config::{
    DEFAULT_API_BASE, DEFAULT_MAX_PAGES_PER_POLL, DEFAULT_POLL_INTERVAL_SECS, DEFAULT_TOKEN_ENV,
    EffectiveRepoConfig, GithubPluginConfig, GithubRepoConfig, GithubTopConfig, IssueStateFilter,
    RepoSlug, SecretToken, validate_api_base,
};
pub use guard::{
    IMPROMPTU_HTML_MARKER_PREFIX, IMPROMPTU_KEY_MARKER_PREFIX, LeakViolation, TrustProvenance,
    attach_idempotency_marker, check_public_safe, evaluate_author_trust, format_idempotency_marker,
    sanitize_inline_title,
};
pub use scope_policy::{
    DEFAULT_SCOPE_ID, EffectiveGithubPolicy, GITHUB_SCOPE_POLICY_KEY, GithubAction,
    GithubHostCeiling, GithubScopePolicy, GithubScopePolicyError, GithubScopePolicyResolver,
    RepoKey, ResolvedScopeTarget, SCOPE_POLICY_PREFIX, TRUSTED_SCOPE_ID, TRUSTED_WRITE_APPROVED,
    extract_trusted_scope_id, extract_trusted_write_approved, github_scope_policy_node_id,
    load_github_scope_policy, validate_scope_id,
};
pub use store_sync::{
    register_github_graph_schemas, CommentCursor, EDGE_REPLIES_TO, IdempotencyRecord,
    IssueIdempotencyRecord, KIND_GITHUB_COMMENT,
    KIND_GITHUB_COMMENT_IDEM, KIND_GITHUB_ISSUE, KIND_GITHUB_ISSUE_IDEM, KIND_GITHUB_SYNC_STATE,
    RepoSyncState, SyncRepoReport, TAG_GITHUB, TAG_SELF, TAG_UNTRUSTED, comment_node_id,
    cursor_node_id, idem_node_id, issue_idem_node_id, issue_node_id, load_idem_record,
    load_issue_idem_record, load_repo_sync_state, query_store_issue_comments, query_store_issues,
    save_idem_record, save_issue_idem_record, save_repo_sync_state, sha256_hex,
    sync_repo_into_store, upsert_comment_in_store, upsert_issue_in_store,
};

use crate::scope_policy::issue_update_actions;
use crate::store_sync::{query_store_issues_filtered, run_store_blocking};
use impromptu_core::plugin::{
    CORE_PLUGIN_RPC_VERSION, Capability, ConfigReloadParams, ConfigReloadResult, HelloParams,
    METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST, PluginBuilder, PluginPeerSlot, ToolCallEnvelope, ToolCallResult,
    core_contract_methods,
};
use impromptu_core::rpc::{
    MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD, RpcError, RpcErrorCode,
    find_contract_method,
};
use impromptu_core::state::{
    AttachedBackend, BridgeStoreBackend, Caller, PERMISSION_DENIED_PREFIX, PluginStoreHost,
    STORE_SOCKET_ENV, StoreBackend, StoreBackendExt, StoreTarget, is_noop_target,
    redact_uri_passwords_in_text,
};
use impromptu_core::tool::{
    ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt, tool_decl_from_func,
};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn, lock_or_recover};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

pub const PLUGIN_NAME: &str = "github";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const GITHUB_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const GITHUB_BIN_NAME: &str = "impromptu-github";

const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.github";
const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);

pub const EVENT_GITHUB_ISSUE_SYNCED: &str = "github.issue.synced";
pub const EVENT_GITHUB_COMMENT_SYNCED: &str = "github.comment.synced";
pub const EVENT_GITHUB_RATE_LIMITED: &str = "github.rate_limited";

pub const TOOL_GITHUB_ISSUE_LIST: &str = "github_issue_list";
pub const TOOL_GITHUB_ISSUE_GET: &str = "github_issue_get";
pub const TOOL_GITHUB_ISSUE_CREATE: &str = "github_issue_create";
pub const TOOL_GITHUB_ISSUE_COMMENT: &str = "github_issue_comment";
pub const TOOL_GITHUB_ISSUE_UPDATE: &str = "github_issue_update";
pub const TOOL_GITHUB_COMMIT_LOOKUP: &str = "github_commit_lookup";
pub const TOOL_GITHUB_REPO_PREVIEW: &str = "github_repo_preview";

pub const METHOD_GITHUB_ISSUE_LIST: &str = "github/issue_list";
pub const METHOD_GITHUB_ISSUE_GET: &str = "github/issue_get";
pub const METHOD_GITHUB_ISSUE_CREATE: &str = "github/issue_create";
pub const METHOD_GITHUB_ISSUE_COMMENT: &str = "github/issue_comment";
pub const METHOD_GITHUB_ISSUE_UPDATE: &str = "github/issue_update";
pub const METHOD_GITHUB_COMMIT_LOOKUP: &str = "github/commit_lookup";
pub const METHOD_GITHUB_REPO_PREVIEW: &str = "github/repo_preview";
pub const METHOD_GITHUB_SYNC: &str = "github/sync";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubIssueListReq {
    pub repo: Option<String>,
    pub state: Option<String>,
    pub labels: Vec<String>,
    pub since: Option<String>,
    pub limit: Option<usize>,
    pub from_store: bool,
    pub include_pull_requests: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssueView {
    pub repo: String,
    pub issue_number: u64,
    pub state: String,
    pub state_reason: Option<String>,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub author: String,
    pub author_association: String,
    pub trusted: bool,
    pub is_self: bool,
    pub html_url: String,
    pub created_at: String,
    pub updated_at: String,
    pub comments_count: u64,
    #[serde(default)]
    pub is_pull_request: bool,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub head_ref: Option<String>,
    #[serde(default)]
    pub base_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubCommentView {
    pub repo: String,
    pub issue_number: u64,
    pub comment_id: u64,
    pub body: String,
    pub author: String,
    pub author_association: String,
    pub trusted: bool,
    pub is_self: bool,
    pub html_url: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssueListResp {
    pub repo: String,
    pub source: String,
    pub issues: Vec<GithubIssueView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubIssueGetReq {
    #[serde(default)]
    pub repo: Option<String>,
    pub issue_number: u64,
    #[serde(default = "default_true")]
    pub include_comments: bool,
    #[serde(default)]
    pub from_store: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssueGetResp {
    pub issue: GithubIssueView,
    pub comments: Vec<GithubCommentView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubIssueCreateReq {
    #[serde(default)]
    pub repo: Option<String>,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssueCreateResp {
    pub issue: GithubIssueView,
    pub created: bool,
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubIssueCommentReq {
    #[serde(default)]
    pub repo: Option<String>,
    pub issue_number: u64,
    pub body: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssueCommentResp {
    pub repo: String,
    pub issue_number: u64,
    pub comment_id: u64,
    pub html_url: String,
    pub updated_existing: bool,
    pub idempotency_key: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubIssueUpdateReq {
    #[serde(default)]
    pub repo: Option<String>,
    pub issue_number: u64,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub add_labels: Vec<String>,
    #[serde(default)]
    pub remove_labels: Vec<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssueUpdateResp {
    pub issue: GithubIssueView,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubCommitLookupReq {
    #[serde(default)]
    pub repo: Option<String>,
    pub sha: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default = "default_true")]
    pub check_landed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubCommitLookupResp {
    pub repo: String,
    pub sha: String,
    pub html_url: String,
    pub message: String,
    pub author_login: Option<String>,
    pub author_name: Option<String>,
    pub committed_at: Option<String>,
    pub branch: Option<String>,
    pub landed: Option<bool>,
    pub compare_status: Option<String>,
    pub trailers: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubRepoPreviewReq {
    pub repo: Option<String>,
    pub search_query: Option<String>,
    pub include_releases: bool,
    pub include_prereleases: bool,
    pub etag: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubRepoSummary {
    pub repo: String,
    pub html_url: String,
    pub description: Option<String>,
    pub topics: Vec<String>,
    pub license_spdx: Option<String>,
    pub stars: u64,
    pub default_branch: String,
    pub created_at: String,
    pub pushed_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme_md: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubReleaseView {
    pub tag_name: String,
    pub name: Option<String>,
    pub body: Option<String>,
    pub html_url: String,
    pub prerelease: bool,
    pub published_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubRepoPreviewResp {
    pub not_modified: bool,
    pub etag: Option<String>,
    pub repos: Vec<GithubRepoSummary>,
    pub releases: Vec<GithubReleaseView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubSyncReq {
    pub repo: Option<String>,
    pub force: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubSyncResp {
    pub reports: Vec<SyncRepoReport>,
}

fn issue_view_from_api(cfg: &EffectiveRepoConfig, issue: &GithubIssue) -> GithubIssueView {
    let body_text = issue.body.as_deref().unwrap_or("");
    let prov = evaluate_author_trust(&issue.user.login, &issue.author_association, body_text, cfg);
    GithubIssueView {
        repo: cfg.slug.full_name(),
        issue_number: issue.number,
        state: issue.state.clone(),
        state_reason: issue.state_reason.clone(),
        title: sanitize_inline_title(&issue.title),
        body: body_text.to_string(),
        labels: issue.labels.iter().map(|l| l.name.clone()).collect(),
        author: issue.user.login.clone(),
        author_association: issue.author_association.clone(),
        trusted: prov.trusted,
        is_self: prov.is_self,
        html_url: issue.html_url.clone(),
        created_at: issue.created_at.clone(),
        updated_at: issue.updated_at.clone(),
        comments_count: issue.comments,
        is_pull_request: issue.is_pull_request(),
        head_sha: issue.head_sha.clone(),
        head_ref: issue.head_ref.clone(),
        base_ref: issue.base_ref.clone(),
    }
}

fn comment_view_from_api(
    cfg: &EffectiveRepoConfig,
    issue_number: u64,
    comment: &GithubComment,
) -> GithubCommentView {
    let body_text = comment.body.as_deref().unwrap_or("");
    let prov = evaluate_author_trust(
        &comment.user.login,
        &comment.author_association,
        body_text,
        cfg,
    );
    GithubCommentView {
        repo: cfg.slug.full_name(),
        issue_number,
        comment_id: comment.id,
        body: body_text.to_string(),
        author: comment.user.login.clone(),
        author_association: comment.author_association.clone(),
        trusted: prov.trusted,
        is_self: prov.is_self,
        html_url: comment.html_url.clone(),
        created_at: comment.created_at.clone(),
        updated_at: comment.updated_at.clone(),
    }
}

fn issue_view_from_store_val(v: &Value) -> Result<GithubIssueView, String> {
    Ok(GithubIssueView {
        repo: v
            .get("full_repo")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        issue_number: v
            .get("issue_number")
            .and_then(Value::as_u64)
            .ok_or_else(|| "stored github_issue missing issue_number".to_string())?,
        state: v
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("open")
            .to_string(),
        state_reason: v
            .get("state_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        title: v
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        body: v
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        labels: v
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        author: v
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        author_association: v
            .get("author_association")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        trusted: v.get("trusted").and_then(Value::as_bool).unwrap_or(false),
        is_self: v.get("is_self").and_then(Value::as_bool).unwrap_or(false),
        html_url: v
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        created_at: v
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        updated_at: v
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        comments_count: v.get("comments_count").and_then(Value::as_u64).unwrap_or(0),
        is_pull_request: v
            .get("is_pull_request")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        head_sha: v
            .get("head_sha")
            .and_then(Value::as_str)
            .map(str::to_string),
        head_ref: v
            .get("head_ref")
            .and_then(Value::as_str)
            .map(str::to_string),
        base_ref: v
            .get("base_ref")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn comment_view_from_store_val(v: &Value) -> Result<GithubCommentView, String> {
    Ok(GithubCommentView {
        repo: v
            .get("full_repo")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        issue_number: v
            .get("issue_number")
            .and_then(Value::as_u64)
            .ok_or_else(|| "stored github_comment missing issue_number".to_string())?,
        comment_id: v
            .get("comment_id")
            .and_then(Value::as_u64)
            .ok_or_else(|| "stored github_comment missing comment_id".to_string())?,
        body: v
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        author: v
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        author_association: v
            .get("author_association")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        trusted: v.get("trusted").and_then(Value::as_bool).unwrap_or(false),
        is_self: v.get("is_self").and_then(Value::as_bool).unwrap_or(false),
        html_url: v
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        created_at: v
            .get("created_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        updated_at: v
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

/// Core GitHub operations backed by [`GithubClient`] and optional [`StoreBackend`].
#[derive(Clone)]
pub struct GithubEngine {
    pub client: GithubClient,
    pub store: Option<Arc<dyn StoreBackend>>,
    pub caller: Caller,
    pub config: GithubPluginConfig,
    pub env: BTreeMap<String, String>,
    scope_resolver: GithubScopePolicyResolver,
    host_ceiling: Option<GithubHostCeiling>,
    write_approved: bool,
    resolved_bot_logins: Arc<Mutex<BTreeMap<String, String>>>,
    last_poll_by_repo: Arc<Mutex<BTreeMap<(String, String), u64>>>,
}

impl GithubEngine {
    pub fn new(
        config: GithubPluginConfig,
        store: Option<Arc<dyn StoreBackend>>,
        caller: Caller,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            client: GithubClient::new(),
            store,
            caller,
            config,
            env,
            scope_resolver: GithubScopePolicyResolver::default(),
            host_ceiling: None,
            write_approved: false,
            resolved_bot_logins: Arc::new(Mutex::new(BTreeMap::new())),
            last_poll_by_repo: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Sets the active `scope_id` used to load `policy:scope:<scope_id>:github`.
    /// When set without an attached Store, execution fails closed with
    /// [`GithubScopePolicyError::MissingStore`].
    pub fn with_scope_id(mut self, scope_id: impl Into<String>) -> Self {
        self.scope_resolver = self.scope_resolver.with_scope_id(scope_id);
        self
    }

    /// Sets a programmatic host policy ceiling. Strictly intersected (deny-wins) with
    /// `config.policy` and the active Scope policy, so `config/reload` can never widen past it.
    pub fn with_host_ceiling(mut self, ceiling: GithubHostCeiling) -> Self {
        self.host_ceiling = Some(ceiling);
        self
    }

    /// Sets a custom [`GithubScopePolicyResolver`] (for example, a dedicated policy-read Store).
    pub fn with_scope_policy_resolver(mut self, resolver: GithubScopePolicyResolver) -> Self {
        self.scope_resolver = resolver;
        self
    }

    /// Marks this single-call engine clone as carrying host-verified human write approval.
    /// Never persisted into [`Github`] plugin/RPC slot state, and never overrides repository,
    /// `allowed_actions`, `read_only`, or `allow_*` denials.
    pub fn with_write_approved(mut self, approved: bool) -> Self {
        self.write_approved = approved;
        self
    }

    /// Returns the explicitly configured `scope_id`, if any.
    pub fn scope_id(&self) -> Option<&str> {
        self.scope_resolver.scope_id()
    }

    fn effective_host_ceiling(&self) -> Result<GithubHostCeiling, GithubScopePolicyError> {
        match (&self.host_ceiling, &self.config.policy) {
            (None, None) => Ok(GithubHostCeiling::default()),
            (Some(h), None) => Ok(h.clone()),
            (None, Some(c)) => Ok(c.clone()),
            (Some(h), Some(c)) => h.intersect(c),
        }
    }

    /// Reads `policy:scope:<scope_id>:github` directly (when a Store or explicit `scope_id` is
    /// configured, defaulting `scope_id` to [`DEFAULT_SCOPE_ID`]) and strictly intersects it with
    /// the host policy ceiling. Fails closed on invalid `scope_id`, missing Store for an explicit
    /// `scope_id`, Store/epoch/timeout errors, malformed JSON, or invalid rules.
    pub async fn resolve_effective_policy(
        &self,
    ) -> Result<EffectiveGithubPolicy, GithubScopePolicyError> {
        let host = self.effective_host_ceiling()?;
        let Some((store, scope_id)) = self
            .scope_resolver
            .resolve_target(self.store.as_ref(), None)?
        else {
            return EffectiveGithubPolicy::from_host(DEFAULT_SCOPE_ID, &host);
        };
        let node_id = github_scope_policy_node_id(&scope_id)?;
        let scope_c = scope_id.clone();
        let loaded = tokio::time::timeout(
            STORE_BRIDGE_TIMEOUT,
            tokio::task::spawn_blocking(move || load_github_scope_policy(store.as_ref(), &scope_c)),
        )
        .await
        .map_err(|_| GithubScopePolicyError::StoreRead {
            node_id: node_id.clone(),
            detail: format!("timed out after {}s", STORE_BRIDGE_TIMEOUT.as_secs()),
        })?
        .map_err(|e| GithubScopePolicyError::StoreRead {
            node_id,
            detail: format!("github store task failed: {e}"),
        })??;
        match loaded {
            Some(policy) => policy.intersect(&scope_id, &host),
            None => EffectiveGithubPolicy::from_host(&scope_id, &host),
        }
    }

    async fn resolve_bot_login(
        &self,
        repo_cfg: &EffectiveRepoConfig,
        token: &SecretToken,
    ) -> Option<String> {
        if let Some(ref b) = repo_cfg.bot_login {
            return Some(b.clone());
        }
        let fp = sha256_hex(token.expose().as_bytes());
        let cache_key = format!("{}:{}", repo_cfg.api_base, &fp[..16]);
        if let Some(cached) = lock_or_recover(&self.resolved_bot_logins)
            .get(&cache_key)
            .cloned()
        {
            return Some(cached);
        }
        match self
            .client
            .get_authenticated_user(&repo_cfg.api_base, token)
            .await
        {
            Ok(user) if !user.login.trim().is_empty() => {
                let login = user.login.trim().to_string();
                lock_or_recover(&self.resolved_bot_logins).insert(cache_key, login.clone());
                Some(login)
            }
            _ => None,
        }
    }

    fn require_store(&self) -> Result<&Arc<dyn StoreBackend>, String> {
        self.store
            .as_ref()
            .ok_or_else(|| "github plugin has no Store configured".to_string())
    }

    pub async fn issue_list(&self, req: GithubIssueListReq) -> Result<GithubIssueListResp, String> {
        let limit = req.limit.unwrap_or(100).clamp(1, 500);
        let effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;
        if req.from_store {
            let store = self.require_store()?;
            let slug = req.repo.as_deref().map(RepoSlug::parse).transpose()?;
            effective
                .check_action(GithubAction::IssueList, slug.as_ref(), false)
                .map_err(|e| e.to_string())?;
            let state = match req.state.as_deref() {
                Some(raw) => Some(IssueStateFilter::parse(raw)?.as_str()),
                None => None,
            };
            let slug_c = slug.clone();
            let labels_c = req.labels.clone();
            let (any_tags, exclude_tags) = if slug.is_none() && effective.has_repo_restrictions() {
                effective.store_repo_tag_filters()
            } else {
                (Vec::new(), Vec::new())
            };
            let raw_items = run_store_blocking(store, move |st| {
                query_store_issues_filtered(
                    st,
                    slug_c.as_ref(),
                    state,
                    &labels_c,
                    limit,
                    any_tags,
                    exclude_tags,
                )
            })
            .await?;
            let restrict_repos = effective.has_repo_restrictions();
            let mut issues = Vec::with_capacity(raw_items.len());
            for item in &raw_items {
                let view = issue_view_from_store_val(item)?;
                if restrict_repos {
                    let Ok(view_slug) = RepoSlug::parse(&view.repo) else {
                        continue;
                    };
                    if !effective.allows_repo(&view_slug) {
                        continue;
                    }
                }
                if let Some(ref since) = req.since {
                    if view.updated_at.as_str() < since.as_str() {
                        continue;
                    }
                }
                issues.push(view);
            }
            return Ok(GithubIssueListResp {
                repo: slug
                    .map(|s| s.full_name())
                    .unwrap_or_else(|| "*".to_string()),
                source: "store".to_string(),
                issues,
            });
        }

        let repo_cfg = self.config.resolve_repo(req.repo.as_deref())?;
        effective
            .check_action(GithubAction::IssueList, Some(&repo_cfg.slug), false)
            .map_err(|e| e.to_string())?;
        let token = repo_cfg.resolve_token(&self.env)?;
        if token.is_none() && !repo_cfg.allow_unauthenticated_read {
            return Err(format!(
                "missing GitHub token for {} (set {} or token_file, or allow_unauthenticated_read = true)",
                repo_cfg.slug, repo_cfg.token_env
            ));
        }
        let state = match req.state.as_deref() {
            Some(raw) => IssueStateFilter::parse(raw)?,
            None => repo_cfg.state,
        };
        let labels = if req.labels.is_empty() {
            repo_cfg.labels.clone()
        } else {
            req.labels
        };
        let include_prs = req
            .include_pull_requests
            .unwrap_or(repo_cfg.include_pull_requests);

        let outcome = self
            .client
            .list_issues(
                &repo_cfg.api_base,
                &repo_cfg.slug,
                token.as_ref(),
                ListIssuesParams {
                    state,
                    labels: &labels,
                    since: req.since.as_deref(),
                    etag: None,
                    page_url: None,
                    include_pull_requests: include_prs,
                    max_pages: repo_cfg.max_pages_per_poll,
                },
            )
            .await
            .map_err(|e| e.to_string())?;

        let items = match outcome {
            PollListOutcome::NotModified => Vec::new(),
            PollListOutcome::Items { items, .. } => items,
        };
        let issues = items
            .into_iter()
            .take(limit)
            .map(|it| issue_view_from_api(&repo_cfg, &it))
            .collect();
        Ok(GithubIssueListResp {
            repo: repo_cfg.slug.full_name(),
            source: "github".to_string(),
            issues,
        })
    }

    pub async fn issue_get(&self, req: GithubIssueGetReq) -> Result<GithubIssueGetResp, String> {
        if req.issue_number == 0 {
            return Err("issue_number must be >= 1".to_string());
        }
        let effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;
        let repo_cfg = self.config.resolve_repo(req.repo.as_deref())?;
        effective
            .check_action(GithubAction::IssueGet, Some(&repo_cfg.slug), false)
            .map_err(|e| e.to_string())?;
        if req.from_store {
            let store = self.require_store()?;
            let id = issue_node_id(&repo_cfg.slug, req.issue_number);
            let slug_c = repo_cfg.slug.clone();
            let issue_number = req.issue_number;
            let include_comments = req.include_comments;
            let (node, raw_comments) = run_store_blocking(store, move |st| {
                let node = st.node_get(&id)?.ok_or_else(|| {
                    format!("GitHub issue {slug_c}#{issue_number} not found in Store")
                })?;
                let comments = if include_comments {
                    query_store_issue_comments(st, &slug_c, issue_number)?
                } else {
                    Vec::new()
                };
                Ok((node, comments))
            })
            .await?;
            let issue = issue_view_from_store_val(&node.body)?;
            let comments = raw_comments
                .iter()
                .map(comment_view_from_store_val)
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(GithubIssueGetResp { issue, comments });
        }

        let token = repo_cfg.resolve_token(&self.env)?;
        if token.is_none() && !repo_cfg.allow_unauthenticated_read {
            return Err(format!(
                "missing GitHub token for {} (set {} or token_file, or allow_unauthenticated_read = true)",
                repo_cfg.slug, repo_cfg.token_env
            ));
        }

        let raw_issue = self
            .client
            .get_issue(
                &repo_cfg.api_base,
                &repo_cfg.slug,
                token.as_ref(),
                req.issue_number,
            )
            .await
            .map_err(|e| e.to_string())?;
        let issue = issue_view_from_api(&repo_cfg, &raw_issue);

        let comments = if req.include_comments {
            match self
                .client
                .list_issue_comments(
                    &repo_cfg.api_base,
                    &repo_cfg.slug,
                    token.as_ref(),
                    ListCommentsParams {
                        issue_number: req.issue_number,
                        since: None,
                        etag: None,
                        page_url: None,
                        max_pages: repo_cfg.max_pages_per_poll,
                    },
                )
                .await
                .map_err(|e| e.to_string())?
            {
                PollListOutcome::NotModified => Vec::new(),
                PollListOutcome::Items { items, .. } => items
                    .into_iter()
                    .map(|c| comment_view_from_api(&repo_cfg, req.issue_number, &c))
                    .collect(),
            }
        } else {
            Vec::new()
        };

        Ok(GithubIssueGetResp { issue, comments })
    }

    pub async fn issue_create(
        &self,
        req: GithubIssueCreateReq,
    ) -> Result<GithubIssueCreateResp, String> {
        let clean_title = sanitize_inline_title(&req.title);
        if clean_title.is_empty() {
            return Err("title must not be empty".to_string());
        }
        let effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;
        let repo_cfg = self.config.resolve_repo(req.repo.as_deref())?;
        effective
            .check_action(
                GithubAction::IssueCreate,
                Some(&repo_cfg.slug),
                self.write_approved,
            )
            .map_err(|e| e.to_string())?;

        let mut clean_labels = Vec::with_capacity(req.labels.len());
        for raw_label in &req.labels {
            let trimmed = raw_label.trim();
            if trimmed.is_empty() {
                return Err("labels entries must not be empty".to_string());
            }
            if let Err(v) = check_public_safe(trimmed, &repo_cfg) {
                return Err(format!(
                    "public_safe blocked github_issue_create label: {v}"
                ));
            }
            if !repo_cfg.allowed_issue_labels.is_empty()
                && !repo_cfg
                    .allowed_issue_labels
                    .iter()
                    .any(|allowed| allowed == trimmed)
            {
                return Err(format!(
                    "label '{trimmed}' is not in allowed_issue_labels for {}",
                    repo_cfg.slug
                ));
            }
            clean_labels.push(trimmed.to_string());
        }

        let idem_key = req
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let final_body = match idem_key.as_deref() {
            Some(key) => attach_idempotency_marker(&req.body, key)?,
            None => req.body.clone(),
        };

        // Fail closed on public_safe leaks BEFORE resolving credentials or touching network.
        if let Err(v) = check_public_safe(&clean_title, &repo_cfg) {
            return Err(format!(
                "public_safe blocked github_issue_create title: {v}"
            ));
        }
        if let Err(v) = check_public_safe(&final_body, &repo_cfg) {
            return Err(format!("public_safe blocked github_issue_create body: {v}"));
        }

        let token = repo_cfg.resolve_token(&self.env)?.ok_or_else(|| {
            format!(
                "missing GitHub token for outbound issue create on {} (set {} or token_file)",
                repo_cfg.slug, repo_cfg.token_env
            )
        })?;

        if let Some(ref key) = idem_key {
            if let Some(ref store) = self.store {
                let slug_c = repo_cfg.slug.clone();
                let key_c = key.clone();
                let cached = run_store_blocking(store, move |st| {
                    let Some(rec) = load_issue_idem_record(st, &slug_c, &key_c)? else {
                        return Ok(None);
                    };
                    let node_id = issue_node_id(&slug_c, rec.issue_number);
                    let node = st.node_get(&node_id)?;
                    Ok(Some((rec, node)))
                })
                .await?;
                if let Some((rec, cached_node)) = cached {
                    let view = match cached_node {
                        Some(node) => issue_view_from_store_val(&node.body)?,
                        None => {
                            let fetched = self
                                .client
                                .get_issue(
                                    &repo_cfg.api_base,
                                    &repo_cfg.slug,
                                    Some(&token),
                                    rec.issue_number,
                                )
                                .await
                                .map_err(|e| e.to_string())?;
                            let caller_c = self.caller.clone();
                            let cfg_c = repo_cfg.clone();
                            let fetched_c = fetched.clone();
                            run_store_blocking(store, move |st| {
                                let _ = upsert_issue_in_store(st, &caller_c, &cfg_c, &fetched_c)?;
                                Ok(())
                            })
                            .await?;
                            issue_view_from_api(&repo_cfg, &fetched)
                        }
                    };
                    return Ok(GithubIssueCreateResp {
                        issue: view,
                        created: false,
                        idempotency_key: idem_key,
                    });
                }
            }

            // Cold Store / crash recovery: scan recent issues for trusted marker match.
            let marker = format_idempotency_marker(key)?;
            let self_login = self.resolve_bot_login(&repo_cfg, &token).await;
            let recent = self
                .client
                .list_recent_issues_for_idem(
                    &repo_cfg.api_base,
                    &repo_cfg.slug,
                    &token,
                    repo_cfg.max_pages_per_poll,
                )
                .await
                .map_err(|e| e.to_string())?;
            if let Some(existing) = recent.into_iter().find(|it| {
                let has_marker = it.body.as_deref().unwrap_or("").contains(&marker);
                if !has_marker {
                    return false;
                }
                match self_login {
                    Some(ref bot) => it.user.login.eq_ignore_ascii_case(bot),
                    None => {
                        evaluate_author_trust(&it.user.login, &it.author_association, "", &repo_cfg)
                            .trusted
                    }
                }
            }) {
                if let Some(ref store) = self.store {
                    let body_text = existing.body.as_deref().unwrap_or("");
                    let rec = IssueIdempotencyRecord {
                        owner: repo_cfg.slug.owner.clone(),
                        repo: repo_cfg.slug.repo.clone(),
                        idempotency_key: key.clone(),
                        issue_number: existing.number,
                        html_url: existing.html_url.clone(),
                        title_sha256: sha256_hex(existing.title.as_bytes()),
                        body_sha256: sha256_hex(body_text.as_bytes()),
                        created_at: existing.created_at.clone(),
                    };
                    let caller_c = self.caller.clone();
                    let cfg_c = repo_cfg.clone();
                    let existing_c = existing.clone();
                    run_store_blocking(store, move |st| {
                        let _ = upsert_issue_in_store(st, &caller_c, &cfg_c, &existing_c)?;
                        save_issue_idem_record(st, &caller_c, &cfg_c.slug, &rec)
                    })
                    .await?;
                }
                return Ok(GithubIssueCreateResp {
                    issue: issue_view_from_api(&repo_cfg, &existing),
                    created: false,
                    idempotency_key: idem_key,
                });
            }
        }

        let created_issue = self
            .client
            .create_issue(
                &repo_cfg.api_base,
                &repo_cfg.slug,
                &token,
                &clean_title,
                &final_body,
                &clean_labels,
            )
            .await
            .map_err(|e| e.to_string())?;

        if let Some(ref store) = self.store {
            let rec = idem_key.as_ref().map(|key| IssueIdempotencyRecord {
                owner: repo_cfg.slug.owner.clone(),
                repo: repo_cfg.slug.repo.clone(),
                idempotency_key: key.clone(),
                issue_number: created_issue.number,
                html_url: created_issue.html_url.clone(),
                title_sha256: sha256_hex(clean_title.as_bytes()),
                body_sha256: sha256_hex(final_body.as_bytes()),
                created_at: created_issue.created_at.clone(),
            });
            let caller_c = self.caller.clone();
            let cfg_c = repo_cfg.clone();
            let created_c = created_issue.clone();
            run_store_blocking(store, move |st| {
                let _ = upsert_issue_in_store(st, &caller_c, &cfg_c, &created_c)?;
                if let Some(ref rec) = rec {
                    save_issue_idem_record(st, &caller_c, &cfg_c.slug, rec)?;
                }
                Ok(())
            })
            .await?;
        }

        Ok(GithubIssueCreateResp {
            issue: issue_view_from_api(&repo_cfg, &created_issue),
            created: true,
            idempotency_key: idem_key,
        })
    }

    pub async fn issue_comment(
        &self,
        req: GithubIssueCommentReq,
    ) -> Result<GithubIssueCommentResp, String> {
        if req.issue_number == 0 {
            return Err("issue_number must be >= 1".to_string());
        }
        if req.body.trim().is_empty() {
            return Err("comment body must not be empty".to_string());
        }
        let effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;
        let repo_cfg = self.config.resolve_repo(req.repo.as_deref())?;
        effective
            .check_action(
                GithubAction::IssueComment,
                Some(&repo_cfg.slug),
                self.write_approved,
            )
            .map_err(|e| e.to_string())?;
        let idem_key = req
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let final_body = match idem_key.as_deref() {
            Some(key) => attach_idempotency_marker(&req.body, key)?,
            None => req.body.clone(),
        };

        // Fail closed on public_safe leaks BEFORE resolving credentials or touching network.
        if let Err(v) = check_public_safe(&final_body, &repo_cfg) {
            return Err(format!("public_safe blocked github_issue_comment: {v}"));
        }

        let token = repo_cfg.resolve_token(&self.env)?.ok_or_else(|| {
            format!(
                "missing GitHub token for outbound comment on {} (set {} or token_file)",
                repo_cfg.slug, repo_cfg.token_env
            )
        })?;

        let mut updated_existing = false;
        let comment = if let Some(ref key) = idem_key {
            let mut cached_id = if let Some(ref store) = self.store {
                let slug_c = repo_cfg.slug.clone();
                let issue_number = req.issue_number;
                let key_c = key.clone();
                run_store_blocking(store, move |st| {
                    Ok(load_idem_record(st, &slug_c, issue_number, &key_c)?.map(|r| r.comment_id))
                })
                .await?
            } else {
                None
            };

            if cached_id.is_none() {
                let marker = format_idempotency_marker(key)?;
                let self_login = self.resolve_bot_login(&repo_cfg, &token).await;
                if let PollListOutcome::Items { items, .. } = self
                    .client
                    .list_issue_comments(
                        &repo_cfg.api_base,
                        &repo_cfg.slug,
                        Some(&token),
                        ListCommentsParams {
                            issue_number: req.issue_number,
                            since: None,
                            etag: None,
                            page_url: None,
                            max_pages: repo_cfg.max_pages_per_poll,
                        },
                    )
                    .await
                    .map_err(|e| e.to_string())?
                {
                    cached_id = items
                        .into_iter()
                        .find(|c| {
                            let has_marker = c.body.as_deref().unwrap_or("").contains(&marker);
                            if !has_marker {
                                return false;
                            }
                            match self_login {
                                Some(ref bot) => c.user.login.eq_ignore_ascii_case(bot),
                                None => {
                                    evaluate_author_trust(
                                        &c.user.login,
                                        &c.author_association,
                                        "",
                                        &repo_cfg,
                                    )
                                    .trusted
                                }
                            }
                        })
                        .map(|c| c.id);
                }
            }

            if let Some(cid) = cached_id {
                match self
                    .client
                    .update_issue_comment(
                        &repo_cfg.api_base,
                        &repo_cfg.slug,
                        &token,
                        cid,
                        &final_body,
                    )
                    .await
                {
                    Ok(c) => {
                        updated_existing = true;
                        c
                    }
                    Err(GithubApiError::Http {
                        status: 403 | 404, ..
                    }) => self
                        .client
                        .create_issue_comment(
                            &repo_cfg.api_base,
                            &repo_cfg.slug,
                            &token,
                            req.issue_number,
                            &final_body,
                        )
                        .await
                        .map_err(|e| e.to_string())?,
                    Err(e) => return Err(e.to_string()),
                }
            } else {
                self.client
                    .create_issue_comment(
                        &repo_cfg.api_base,
                        &repo_cfg.slug,
                        &token,
                        req.issue_number,
                        &final_body,
                    )
                    .await
                    .map_err(|e| e.to_string())?
            }
        } else {
            self.client
                .create_issue_comment(
                    &repo_cfg.api_base,
                    &repo_cfg.slug,
                    &token,
                    req.issue_number,
                    &final_body,
                )
                .await
                .map_err(|e| e.to_string())?
        };

        if let Some(ref store) = self.store {
            let rec = idem_key.as_ref().map(|key| IdempotencyRecord {
                owner: repo_cfg.slug.owner.clone(),
                repo: repo_cfg.slug.repo.clone(),
                issue_number: req.issue_number,
                idempotency_key: key.clone(),
                comment_id: comment.id,
                html_url: comment.html_url.clone(),
                body_sha256: sha256_hex(final_body.as_bytes()),
                updated_at: comment.updated_at.clone(),
            });
            let caller_c = self.caller.clone();
            let cfg_c = repo_cfg.clone();
            let issue_number = req.issue_number;
            let comment_c = comment.clone();
            let idem_key_c = idem_key.clone();
            run_store_blocking(store, move |st| {
                let _ = upsert_comment_in_store(
                    st,
                    &caller_c,
                    &cfg_c,
                    issue_number,
                    &comment_c,
                    idem_key_c.as_deref(),
                )?;
                if let Some(ref rec) = rec {
                    save_idem_record(st, &caller_c, &cfg_c.slug, rec)?;
                }
                Ok(())
            })
            .await?;
        }

        Ok(GithubIssueCommentResp {
            repo: repo_cfg.slug.full_name(),
            issue_number: req.issue_number,
            comment_id: comment.id,
            html_url: comment.html_url,
            updated_existing,
            idempotency_key: idem_key,
            updated_at: comment.updated_at,
        })
    }

    pub async fn issue_update(
        &self,
        req: GithubIssueUpdateReq,
    ) -> Result<GithubIssueUpdateResp, String> {
        if req.issue_number == 0 {
            return Err("issue_number must be >= 1".to_string());
        }
        let effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;
        let repo_cfg = self.config.resolve_repo(req.repo.as_deref())?;

        let mut patch = Map::new();
        let mut norm_state = None;
        if let Some(ref st) = req.state {
            let norm = st.trim().to_ascii_lowercase();
            if !matches!(norm.as_str(), "open" | "closed") {
                return Err(format!("invalid issue state '{st}': expected open|closed"));
            }
            patch.insert("state".into(), json!(norm));
            norm_state = Some(norm);
        }
        let mut norm_reason = None;
        if let Some(ref reason) = req.state_reason {
            let norm = reason.trim().to_ascii_lowercase();
            if !matches!(norm.as_str(), "completed" | "not_planned" | "reopened") {
                return Err(format!(
                    "invalid state_reason '{reason}': expected completed|not_planned|reopened"
                ));
            }
            patch.insert("state_reason".into(), json!(norm));
            norm_reason = Some(norm);
        }
        let has_content_edit = req.title.is_some()
            || req.body.is_some()
            || req.labels.is_some()
            || !req.add_labels.is_empty()
            || !req.remove_labels.is_empty();
        let required_actions = issue_update_actions(
            norm_state.as_deref(),
            norm_reason.as_deref(),
            has_content_edit,
        );
        // Evaluate hard repo/action denials across all sub-actions before surfacing
        // `ApprovalRequired` so a forbidden combined update+close never asks for approval.
        for &action in &required_actions {
            effective
                .check_action(action, Some(&repo_cfg.slug), true)
                .map_err(|e| e.to_string())?;
        }
        if !self.write_approved {
            for &action in &required_actions {
                effective
                    .check_action(action, Some(&repo_cfg.slug), false)
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(ref title) = req.title {
            if title.trim().is_empty() {
                return Err("title must not be empty".to_string());
            }
            if let Err(v) = check_public_safe(title, &repo_cfg) {
                return Err(format!(
                    "public_safe blocked github_issue_update title: {v}"
                ));
            }
            patch.insert("title".into(), json!(title));
        }
        if let Some(ref body) = req.body {
            if let Err(v) = check_public_safe(body, &repo_cfg) {
                return Err(format!("public_safe blocked github_issue_update body: {v}"));
            }
            patch.insert("body".into(), json!(body));
        }
        if let Some(ref labels) = req.labels {
            for label in labels {
                if let Err(v) = check_public_safe(label, &repo_cfg) {
                    return Err(format!(
                        "public_safe blocked github_issue_update label: {v}"
                    ));
                }
            }
            patch.insert("labels".into(), json!(labels));
        }
        for label in &req.add_labels {
            if label.trim().is_empty() {
                return Err("add_labels entries must not be empty".to_string());
            }
            if let Err(v) = check_public_safe(label, &repo_cfg) {
                return Err(format!(
                    "public_safe blocked github_issue_update add_labels: {v}"
                ));
            }
        }
        for label in &req.remove_labels {
            if label.trim().is_empty() {
                return Err("remove_labels entries must not be empty".to_string());
            }
        }

        if patch.is_empty() && req.add_labels.is_empty() && req.remove_labels.is_empty() {
            return Err(
                "github_issue_update requires at least one field (state, state_reason, labels, add_labels, remove_labels, title, or body)".to_string(),
            );
        }

        let token = repo_cfg.resolve_token(&self.env)?.ok_or_else(|| {
            format!(
                "missing GitHub token for outbound update on {} (set {} or token_file)",
                repo_cfg.slug, repo_cfg.token_env
            )
        })?;

        let mut latest = if !patch.is_empty() {
            Some(
                self.client
                    .patch_issue(
                        &repo_cfg.api_base,
                        &repo_cfg.slug,
                        &token,
                        req.issue_number,
                        Value::Object(patch),
                    )
                    .await
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };

        if !req.add_labels.is_empty() {
            self.client
                .add_labels(
                    &repo_cfg.api_base,
                    &repo_cfg.slug,
                    &token,
                    req.issue_number,
                    &req.add_labels,
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        for label in &req.remove_labels {
            self.client
                .remove_label(
                    &repo_cfg.api_base,
                    &repo_cfg.slug,
                    &token,
                    req.issue_number,
                    label,
                )
                .await
                .map_err(|e| e.to_string())?;
        }

        let final_issue =
            if !req.add_labels.is_empty() || !req.remove_labels.is_empty() || latest.is_none() {
                self.client
                    .get_issue(
                        &repo_cfg.api_base,
                        &repo_cfg.slug,
                        Some(&token),
                        req.issue_number,
                    )
                    .await
                    .map_err(|e| e.to_string())?
            } else {
                latest.take().expect("checked non-empty")
            };

        if let Some(ref store) = self.store {
            let caller_c = self.caller.clone();
            let cfg_c = repo_cfg.clone();
            let issue_c = final_issue.clone();
            run_store_blocking(store, move |st| {
                let _ = upsert_issue_in_store(st, &caller_c, &cfg_c, &issue_c)?;
                Ok(())
            })
            .await?;
        }

        Ok(GithubIssueUpdateResp {
            issue: issue_view_from_api(&repo_cfg, &final_issue),
        })
    }

    pub async fn commit_lookup(
        &self,
        req: GithubCommitLookupReq,
    ) -> Result<GithubCommitLookupResp, String> {
        let sha_ref = req.sha.trim();
        if sha_ref.is_empty() {
            return Err("sha must not be empty".to_string());
        }
        let effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;
        let repo_cfg = self.config.resolve_repo(req.repo.as_deref())?;
        effective
            .check_action(GithubAction::CommitLookup, Some(&repo_cfg.slug), false)
            .map_err(|e| e.to_string())?;
        let token = repo_cfg.resolve_token(&self.env)?;
        if token.is_none() && !repo_cfg.allow_unauthenticated_read {
            return Err(format!(
                "missing GitHub token for {} (set {} or token_file, or allow_unauthenticated_read = true)",
                repo_cfg.slug, repo_cfg.token_env
            ));
        }

        let detail = self
            .client
            .get_commit(&repo_cfg.api_base, &repo_cfg.slug, token.as_ref(), sha_ref)
            .await
            .map_err(|e| e.to_string())?;

        let (branch, landed, compare_status) = if req.check_landed {
            let target_branch = match req
                .branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(b) => b.to_string(),
                None => {
                    self.client
                        .get_repo(&repo_cfg.api_base, &repo_cfg.slug, token.as_ref())
                        .await
                        .map_err(|e| e.to_string())?
                        .default_branch
                }
            };
            let cmp = self
                .client
                .compare_commits(
                    &repo_cfg.api_base,
                    &repo_cfg.slug,
                    token.as_ref(),
                    &target_branch,
                    &detail.sha,
                )
                .await
                .map_err(|e| e.to_string())?;
            let is_landed = matches!(cmp.status.as_str(), "identical" | "behind");
            (Some(target_branch), Some(is_landed), Some(cmp.status))
        } else {
            (None, None, None)
        };

        Ok(GithubCommitLookupResp {
            repo: repo_cfg.slug.full_name(),
            sha: detail.sha,
            html_url: detail.html_url,
            message: detail.message,
            author_login: detail.author_login,
            author_name: detail.author_name,
            committed_at: detail.committed_at,
            branch,
            landed,
            compare_status,
            trailers: detail.trailers,
        })
    }

    pub async fn repo_preview(
        &self,
        req: GithubRepoPreviewReq,
    ) -> Result<GithubRepoPreviewResp, String> {
        let repo_arg = req.repo.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let query_arg = req
            .search_query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        match (repo_arg, query_arg) {
            (Some(_), Some(_)) => {
                return Err("repo and search_query are mutually exclusive".to_string());
            }
            (None, None) => {
                return Err("github_repo_preview requires either repo or search_query".to_string());
            }
            _ => {}
        }

        let limit = req.limit.unwrap_or(10).clamp(1, 25);
        let effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;

        if let Some(raw_repo) = repo_arg {
            let repo_cfg = self.config.resolve_repo(Some(raw_repo))?;
            effective
                .check_action(GithubAction::RepoPreview, Some(&repo_cfg.slug), false)
                .map_err(|e| e.to_string())?;
            let token = repo_cfg.resolve_token(&self.env)?;
            if token.is_none() && !repo_cfg.allow_unauthenticated_read {
                return Err(format!(
                    "missing GitHub token for {} (set {} or token_file, or allow_unauthenticated_read = true)",
                    repo_cfg.slug, repo_cfg.token_env
                ));
            }

            let (detail, resp_etag, releases) = if req.include_releases {
                let rel_outcome = self
                    .client
                    .list_repo_releases(
                        &repo_cfg.api_base,
                        &repo_cfg.slug,
                        token.as_ref(),
                        req.etag.as_deref(),
                        limit,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let (raw_releases, rel_etag) = match rel_outcome {
                    PreviewFetchOutcome::NotModified => {
                        return Ok(GithubRepoPreviewResp {
                            not_modified: true,
                            etag: req.etag,
                            repos: Vec::new(),
                            releases: Vec::new(),
                        });
                    }
                    PreviewFetchOutcome::Ok { data, etag } => (data, etag),
                };
                let detail = match self
                    .client
                    .get_repo_detail(&repo_cfg.api_base, &repo_cfg.slug, token.as_ref(), None)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    PreviewFetchOutcome::Ok { data, .. } => data,
                    PreviewFetchOutcome::NotModified => unreachable!("no etag passed"),
                };
                let releases = raw_releases
                    .into_iter()
                    .filter(|r| !r.draft && (req.include_prereleases || !r.prerelease))
                    .map(|r| GithubReleaseView {
                        tag_name: r.tag_name,
                        name: r.name,
                        body: r
                            .body
                            .map(|b| truncate_utf8_bytes(&b, MAX_PREVIEW_TEXT_BYTES)),
                        html_url: r.html_url,
                        prerelease: r.prerelease,
                        published_at: r.published_at,
                    })
                    .collect();
                (detail, rel_etag, releases)
            } else {
                let detail_outcome = self
                    .client
                    .get_repo_detail(
                        &repo_cfg.api_base,
                        &repo_cfg.slug,
                        token.as_ref(),
                        req.etag.as_deref(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                match detail_outcome {
                    PreviewFetchOutcome::NotModified => {
                        return Ok(GithubRepoPreviewResp {
                            not_modified: true,
                            etag: req.etag,
                            repos: Vec::new(),
                            releases: Vec::new(),
                        });
                    }
                    PreviewFetchOutcome::Ok { data, etag } => (data, etag, Vec::new()),
                }
            };

            let readme_md = self
                .client
                .get_repo_readme_raw(&repo_cfg.api_base, &repo_cfg.slug, token.as_ref())
                .await
                .map_err(|e| e.to_string())?;

            return Ok(GithubRepoPreviewResp {
                not_modified: false,
                etag: resp_etag,
                repos: vec![repo_summary_from_detail(
                    &repo_cfg.slug.full_name(),
                    detail,
                    readme_md,
                )],
                releases,
            });
        }

        let query = query_arg.expect("checked Some above");
        effective.check_repo_search().map_err(|e| e.to_string())?;
        let filter_denied = effective.has_denied_repos();
        let base_cfg = self
            .config
            .effective_repo(&GithubRepoConfig::new("search/repositories"))?;
        let token = base_cfg.resolve_token(&self.env)?;
        if token.is_none() && !base_cfg.allow_unauthenticated_read {
            return Err(format!(
                "missing GitHub token for repository search (set {} or token_file, or allow_unauthenticated_read = true)",
                base_cfg.token_env
            ));
        }

        // Suppress conditional ETags when filtering denied repos so 304/200 and raw ETags cannot
        // act as an existence or change oracle for denied repositories.
        let search_etag = if filter_denied {
            None
        } else {
            req.etag.as_deref()
        };
        match self
            .client
            .search_repositories(&base_cfg.api_base, token.as_ref(), query, search_etag, limit)
            .await
            .map_err(|e| e.to_string())?
        {
            PreviewFetchOutcome::NotModified => Ok(GithubRepoPreviewResp {
                not_modified: true,
                etag: req.etag,
                repos: Vec::new(),
                releases: Vec::new(),
            }),
            PreviewFetchOutcome::Ok { data, etag } => {
                let repos = data
                    .into_iter()
                    .filter(|d| {
                        !filter_denied
                            || RepoSlug::parse(&d.full_name)
                                .is_ok_and(|slug| effective.allows_repo(&slug))
                    })
                    .map(|d| {
                        let slug = d.full_name.clone();
                        repo_summary_from_detail(&slug, d, None)
                    })
                    .collect();
                Ok(GithubRepoPreviewResp {
                    not_modified: false,
                    etag: if filter_denied { None } else { etag },
                    repos,
                    releases: Vec::new(),
                })
            }
        }
    }

    pub async fn sync_repos(&self, req: GithubSyncReq) -> Result<GithubSyncResp, String> {
        let mut effective = self
            .resolve_effective_policy()
            .await
            .map_err(|e| e.to_string())?;
        let store = self.require_store()?;
        effective
            .check_action(GithubAction::Sync, None, false)
            .map_err(|e| e.to_string())?;
        let explicit_repo = req.repo.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let targets = match explicit_repo {
            Some(_) => vec![self.config.resolve_repo(req.repo.as_deref())?],
            None => self.config.effective_repos()?,
        };
        let mut reports = Vec::with_capacity(targets.len());
        for (idx, repo_cfg) in targets.into_iter().enumerate() {
            if idx > 0 {
                effective = self
                    .resolve_effective_policy()
                    .await
                    .map_err(|e| e.to_string())?;
                effective
                    .check_action(GithubAction::Sync, None, false)
                    .map_err(|e| e.to_string())?;
            }
            match effective.check_action(GithubAction::Sync, Some(&repo_cfg.slug), false) {
                Ok(()) => {}
                Err(err @ GithubScopePolicyError::RepoDenied { .. }) if explicit_repo.is_none() => {
                    reports.push(SyncRepoReport {
                        repo: repo_cfg.slug.full_name(),
                        error: Some(err.to_string()),
                        ..Default::default()
                    });
                    continue;
                }
                Err(err) => return Err(err.to_string()),
            }
            let repo_key = repo_cfg.slug.normalized_key();
            if explicit_repo.is_none() && !req.force {
                let slug_c = repo_cfg.slug.clone();
                let state =
                    run_store_blocking(store, move |st| load_repo_sync_state(st, &slug_c)).await?;
                let now_ms = now_epoch_ms();
                if let Some(until) = state.backoff_until_ms {
                    if now_ms < until {
                        reports.push(SyncRepoReport {
                            repo: repo_cfg.slug.full_name(),
                            skipped_backoff: true,
                            backoff_until_ms: Some(until),
                            ..Default::default()
                        });
                        continue;
                    }
                }
                if state.issues_next_url.is_none() {
                    let cached_last = lock_or_recover(&self.last_poll_by_repo)
                        .get(&repo_key)
                        .copied()
                        .or(state.last_poll_ms);
                    let interval_ms = repo_cfg.poll_interval_secs.saturating_mul(1_000);
                    if let Some(last) = cached_last {
                        if now_ms.saturating_sub(last) < interval_ms {
                            reports.push(SyncRepoReport {
                                repo: repo_cfg.slug.full_name(),
                                skipped_interval: true,
                                ..Default::default()
                            });
                            continue;
                        }
                    }
                }
            }

            let token = match repo_cfg.resolve_token(&self.env) {
                Ok(t) => t,
                Err(e) if explicit_repo.is_none() => {
                    reports.push(SyncRepoReport {
                        repo: repo_cfg.slug.full_name(),
                        error: Some(e),
                        ..Default::default()
                    });
                    continue;
                }
                Err(e) => return Err(e),
            };
            let res = sync_repo_into_store(
                &self.client,
                store,
                &self.caller,
                &repo_cfg,
                token.as_ref(),
                req.force,
            )
            .await;
            match res {
                Ok(rep) => {
                    lock_or_recover(&self.last_poll_by_repo).insert(repo_key, now_epoch_ms());
                    reports.push(rep);
                }
                Err(e) if explicit_repo.is_none() => {
                    lock_or_recover(&self.last_poll_by_repo).insert(repo_key, now_epoch_ms());
                    reports.push(SyncRepoReport {
                        repo: repo_cfg.slug.full_name(),
                        error: Some(e),
                        ..Default::default()
                    });
                }
                Err(e) => return Err(e),
            }
        }
        Ok(GithubSyncResp { reports })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoreNeed {
    OptionalRead,
    RequiredRead,
    OptionalWrite,
    RequiredWrite,
}

impl StoreNeed {
    const fn for_read(from_store: bool) -> Self {
        if from_store {
            Self::RequiredRead
        } else {
            Self::OptionalRead
        }
    }
}

fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method: &str, params: Value| {
            let slot = slot.clone();
            let method = method.to_string();
            let cancel = slot.stop.clone();
            handle.block_on(async move {
                let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                    .await
                    .map_err(|_| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "timed out waiting for Store bridge peer",
                        )
                    })?
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "Store bridge peer unavailable",
                        )
                    })?
                    .clone();
                peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel))
                    .await
            })
        },
    )))
}

fn github_rpc_err(err: String) -> RpcError {
    let code = if err.starts_with(PERMISSION_DENIED_PREFIX) {
        RpcErrorCode::Forbidden
    } else {
        RpcErrorCode::InvalidParams
    };
    RpcError::new(code, err)
}

#[derive(Clone, Default)]
struct PendingSlotSpec {
    preconfigured: bool,
    target: Option<StoreTarget>,
    target_is_noop: bool,
    cfg_path: Option<PathBuf>,
    config: GithubPluginConfig,
    caller: Caller,
    env: BTreeMap<String, String>,
    scope_resolver: GithubScopePolicyResolver,
    host_ceiling: Option<GithubHostCeiling>,
    bridge_can_read: bool,
    bridge_can_write: bool,
}

impl PendingSlotSpec {
    fn same_store_key(&self, other: &Self) -> bool {
        self.target == other.target
            && self.target_is_noop == other.target_is_noop
            && self.cfg_path == other.cfg_path
    }
}

type GithubSlotState = (Option<Arc<dyn StoreBackend>>, PendingSlotSpec);

#[derive(Clone, Default)]
struct GithubSlot {
    inner: Arc<Mutex<GithubSlotState>>,
    client: GithubClient,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    store_socket: Option<PathBuf>,
    peer_slot: Option<PluginPeerSlot>,
    resolved_bot_logins: Arc<Mutex<BTreeMap<String, String>>>,
    last_poll_by_repo: Arc<Mutex<BTreeMap<(String, String), u64>>>,
}

impl GithubSlot {
    fn with_engine(engine: GithubEngine) -> Self {
        Self {
            inner: Arc::new(Mutex::new((
                engine.store,
                PendingSlotSpec {
                    preconfigured: true,
                    config: engine.config,
                    caller: engine.caller,
                    env: engine.env,
                    scope_resolver: engine.scope_resolver,
                    host_ceiling: engine.host_ceiling,
                    ..Default::default()
                },
            ))),
            client: engine.client,
            store_host: None,
            store_socket: None,
            peer_slot: None,
            resolved_bot_logins: engine.resolved_bot_logins,
            last_poll_by_repo: engine.last_poll_by_repo,
        }
    }

    fn with_env(env: &BTreeMap<String, String>) -> Self {
        let store_socket = env
            .get(STORE_SOCKET_ENV)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let spec = PendingSlotSpec {
            env: env.clone(),
            ..Default::default()
        };
        Self {
            inner: Arc::new(Mutex::new((None, spec))),
            client: GithubClient::new(),
            store_host: None,
            store_socket,
            peer_slot: None,
            resolved_bot_logins: Arc::new(Mutex::new(BTreeMap::new())),
            last_poll_by_repo: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    fn env_var(&self, key: &str) -> Option<String> {
        let g = lock_or_recover(&self.inner);
        g.1.env
            .get(key)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| std::env::var(key).ok().filter(|s| !s.trim().is_empty()))
    }

    fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    fn configure_from_hello(&self, params: &HelloParams) -> Result<(), String> {
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let raw_cfg = params
            .group_configs
            .get(PLUGIN_NAME)
            .map(|g| &g.config)
            .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
            .unwrap_or(&params.config);
        let cfg = GithubPluginConfig::load_merged(cfg_path.as_deref(), Some(raw_cfg))?;

        let principal_raw = params
            .host
            .principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("store"))
            .map(str::to_string)
            .or_else(|| {
                self.env_var("IMP_PRINCIPAL")
                    .filter(|s| !s.eq_ignore_ascii_case("store"))
            })
            .or_else(|| {
                let id = params.agent_id.trim();
                (!id.is_empty() && !id.eq_ignore_ascii_case("store")).then(|| id.to_string())
            });
        let caller = match principal_raw.as_deref() {
            Some(raw) => Caller::from_external(raw)?,
            None => Caller::agent(PLUGIN_NAME)?,
        };

        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_STORE_TARGET"))
            .or_else(|| self.env_var("IMP_STORE_PATH"));
        let target_is_noop = raw_target.as_deref().is_some_and(is_noop_target);
        let target = raw_target.as_deref().map(StoreTarget::parse).transpose()?;
        let bridge_can_read = params
            .granted
            .iter()
            .any(|c| c == Capability::GraphRead.as_str());
        let bridge_can_write = params
            .granted
            .iter()
            .any(|c| c == Capability::GraphWrite.as_str());

        let mut g = lock_or_recover(&self.inner);
        if g.1.target != target || g.1.target_is_noop != target_is_noop || g.1.cfg_path != cfg_path
        {
            g.0 = None;
        }
        g.1.target = target;
        g.1.target_is_noop = target_is_noop;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
        g.1.bridge_can_read = bridge_can_read;
        g.1.bridge_can_write = bridge_can_write;
        Ok(())
    }

    fn reload_config(
        &self,
        config: &Value,
        group_cfg: Option<&Value>,
    ) -> Result<GithubPluginConfig, String> {
        let raw = group_cfg
            .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
            .unwrap_or(config);
        let cfg_path = lock_or_recover(&self.inner).1.cfg_path.clone();
        let next_cfg = GithubPluginConfig::load_merged(cfg_path.as_deref(), Some(raw))?;
        let mut g = lock_or_recover(&self.inner);
        g.1.config = next_cfg.clone();
        Ok(next_cfg)
    }

    async fn try_open_store(
        &self,
        need: StoreNeed,
        require_policy_read: bool,
    ) -> Result<(Option<Arc<dyn StoreBackend>>, bool), String> {
        let (cached, spec) = {
            let g = lock_or_recover(&self.inner);
            (g.0.clone(), g.1.clone())
        };
        if spec.preconfigured {
            return Ok((cached, false));
        }
        let Some(ref target) = spec.target else {
            return Ok((None, false));
        };
        if let Some(ref host) = self.store_host {
            if let Some(st) = cached {
                return Ok((Some(st), false));
            }
            let host = Arc::clone(host);
            let target_c = target.clone();
            let cfg_path_c = spec.cfg_path.clone();
            let socket_c = self.store_socket.clone();
            let store = tokio::task::spawn_blocking(move || {
                host.open_from_config_with_socket(
                    &target_c,
                    cfg_path_c.as_deref(),
                    socket_c.as_deref(),
                )
            })
            .await
            .map_err(|e| format!("github store open task failed: {e}"))?
            .map_err(|e| format!("github store open: {}", redact_uri_passwords_in_text(&e)))?;
            let mut g = lock_or_recover(&self.inner);
            if g.1.same_store_key(&spec) {
                if let Some(ref existing) = g.0 {
                    return Ok((Some(Arc::clone(existing)), false));
                }
                g.0 = Some(Arc::clone(&store));
            }
            return Ok((Some(store), false));
        }

        if spec.target_is_noop {
            return Ok((None, false));
        }
        if !spec.bridge_can_read {
            // Preserve unscoped REST-only OOP callers granted only `tools` (no `graph.read`),
            // while failing closed whenever an explicit Scope requires reading its policy node.
            if need == StoreNeed::OptionalRead && !require_policy_read {
                return Ok((None, false));
            }
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}github Store bridge requires capability '{}'",
                Capability::GraphRead.as_str()
            ));
        }
        if matches!(need, StoreNeed::OptionalWrite | StoreNeed::RequiredWrite)
            && !spec.bridge_can_write
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}github Store bridge requires capability '{}'",
                Capability::GraphWrite.as_str()
            ));
        }
        if let Some(st) = cached {
            return Ok((Some(st), true));
        }
        let peer_slot = self
            .peer_slot
            .clone()
            .ok_or_else(|| "github Store bridge peer unavailable".to_string())?;
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| format!("github Store bridge runtime unavailable: {e}"))?;
        let store = build_bridge_store_backend(peer_slot, handle);
        let mut g = lock_or_recover(&self.inner);
        if g.1.same_store_key(&spec) {
            if let Some(ref existing) = g.0 {
                return Ok((Some(Arc::clone(existing)), true));
            }
            g.0 = Some(Arc::clone(&store));
        }
        Ok((Some(store), true))
    }

    async fn build_engine(&self, need: StoreNeed) -> Result<GithubEngine, String> {
        self.build_engine_for_input(need, None).await
    }

    async fn build_engine_for_input(
        &self,
        need: StoreNeed,
        inp: Option<&Input>,
    ) -> Result<GithubEngine, String> {
        let ctx = inp.and_then(Input::ctx);
        let (trusted_scope, write_approved) = match ctx {
            Some(c) => {
                let trusted = c.trusted();
                let sid = extract_trusted_scope_id(&trusted).map_err(|e| e.to_string())?;
                let approved =
                    extract_trusted_write_approved(&trusted).map_err(|e| e.to_string())?;
                (sid, approved)
            }
            None => (None, false),
        };
        let attached_backend = ctx
            .and_then(|c| c.extensions.get::<AttachedBackend>())
            .map(|att| Arc::clone(&att.backend));
        let (explicit_scope, has_external_policy_store) = {
            let g = lock_or_recover(&self.inner);
            let configured = g
                .1
                .scope_resolver
                .scope_id()
                .map(|sid| validate_scope_id(sid).map(str::to_string))
                .transpose()
                .map_err(|e| e.to_string())?;
            (
                trusted_scope.clone().or(configured),
                g.1.scope_resolver.store().is_some() || attached_backend.is_some(),
            )
        };
        let (store, bridged) = self
            .try_open_store(need, explicit_scope.is_some() && !has_external_policy_store)
            .await?;
        if store.is_none() && !has_external_policy_store {
            if let Some(scope_id) = explicit_scope {
                return Err(GithubScopePolicyError::MissingStore { scope_id }.to_string());
            }
        }
        if matches!(need, StoreNeed::RequiredRead | StoreNeed::RequiredWrite) && store.is_none() {
            return Err("github store not configured (missing store_target)".to_string());
        }
        let g = lock_or_recover(&self.inner);
        let caller = if bridged {
            Caller::raw(BRIDGE_CALLER_PRINCIPAL)
        } else {
            g.1.caller.clone()
        };
        let mut scope_resolver = g.1.scope_resolver.clone();
        if let Some(sid) = trusted_scope {
            scope_resolver = scope_resolver.with_scope_id(sid);
        }
        if scope_resolver.store().is_none() && store.is_none() {
            if let Some(att) = attached_backend {
                scope_resolver = scope_resolver.set_store(att);
            }
        }
        Ok(GithubEngine {
            client: self.client.clone(),
            store,
            caller,
            config: g.1.config.clone(),
            env: g.1.env.clone(),
            scope_resolver,
            host_ceiling: g.1.host_ceiling.clone(),
            write_approved,
            resolved_bot_logins: Arc::clone(&self.resolved_bot_logins),
            last_poll_by_repo: Arc::clone(&self.last_poll_by_repo),
        })
    }

    fn has_enabled_repos(&self) -> bool {
        lock_or_recover(&self.inner)
            .1
            .config
            .repos
            .iter()
            .any(|r| r.enabled)
    }

    fn min_poll_interval_secs(&self) -> u64 {
        let g = lock_or_recover(&self.inner);
        g.1.config
            .repos
            .iter()
            .filter(|r| r.enabled)
            .map(|r| {
                r.poll_interval_secs
                    .unwrap_or(g.1.config.poll_interval_secs)
            })
            .min()
            .unwrap_or(g.1.config.poll_interval_secs)
            .max(1)
    }
}

fn repo_summary_from_detail(
    fallback_slug: &str,
    detail: GithubRepoDetail,
    readme_md: Option<String>,
) -> GithubRepoSummary {
    let repo = if detail.full_name.trim().is_empty() {
        fallback_slug.to_string()
    } else {
        detail.full_name
    };
    let html_url = if detail.html_url.trim().is_empty() {
        format!("https://github.com/{repo}")
    } else {
        detail.html_url
    };
    let license_spdx = detail
        .license
        .and_then(|l| l.spdx_id)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    GithubRepoSummary {
        repo,
        html_url,
        description: detail.description,
        topics: detail.topics,
        license_spdx,
        stars: detail.stargazers_count,
        default_branch: detail.default_branch,
        created_at: detail.created_at,
        pushed_at: detail.pushed_at,
        readme_md,
    }
}

fn emit_issue_synced(peer_slot: Option<&PluginPeerSlot>, repo: &str, issue_number: u64) {
    let Some(ps) = peer_slot else {
        return;
    };
    if !ps.stop.is_cancelled() {
        let ev = impromptu_core::Event::new(
            EVENT_GITHUB_ISSUE_SYNCED,
            json!({
                "repo": repo,
                "issues": [issue_number],
            }),
        );
        ps.try_emit(ev.into());
    }
}

/// In-process `core::Plugin` (`"github"`) registering all seven GitHub issue/commit/preview tools.
#[derive(Clone)]
pub struct Github {
    engine: GithubEngine,
}

impl Github {
    pub fn new(
        config: GithubPluginConfig,
        store: Option<Arc<dyn StoreBackend>>,
        caller: Caller,
        env: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            engine: GithubEngine::new(config, store, caller, env),
        })
    }

    pub fn with_scope_id(mut self, scope_id: impl Into<String>) -> Self {
        self.engine = self.engine.with_scope_id(scope_id);
        self
    }

    pub fn with_host_ceiling(mut self, ceiling: GithubHostCeiling) -> Self {
        self.engine = self.engine.with_host_ceiling(ceiling);
        self
    }

    pub fn with_scope_policy_resolver(mut self, resolver: GithubScopePolicyResolver) -> Self {
        self.engine = self.engine.with_scope_policy_resolver(resolver);
        self
    }

    pub fn engine(&self) -> &GithubEngine {
        &self.engine
    }

    pub fn plugin_builder(&self) -> PluginBuilder {
        build_plugin_from_slot(GithubSlot::with_engine(self.engine.clone()))
    }
}

impl Plugin for Github {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.engine.config.validate()?;
        if let Some(ref ceiling) = self.engine.host_ceiling {
            ceiling.validate().map_err(|e| e.to_string())?;
        }
        let slot = GithubSlot::with_engine(self.engine.clone());
        for tool in build_github_tools(&slot) {
            ctx.tool(tool);
        }
        Ok(())
    }
}

fn build_github_tools(slot: &GithubSlot) -> [Func; 7] {
    let slot_list = slot.clone();
    let t_list = Func::tool_typed_with_door(
        TOOL_GITHUB_ISSUE_LIST,
        "List GitHub issues from the GitHub REST API or synced Store nodes with state/label/trust metadata.",
        DoorClass::Read,
        move |req: GithubIssueListReq, inp: Input| {
            let slot = slot_list.clone();
            async move {
                let eng = slot
                    .build_engine_for_input(StoreNeed::for_read(req.from_store), Some(&inp))
                    .await?;
                let resp = eng.issue_list(req).await?;
                Ok(Output {
                    value: serde_json::to_value(&resp)
                        .map_err(|e| format!("encode github_issue_list: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let slot_get = slot.clone();
    let t_get = Func::tool_typed_with_door(
        TOOL_GITHUB_ISSUE_GET,
        "Fetch a single GitHub issue and its comments with author trust and self-comment provenance.",
        DoorClass::Read,
        move |req: GithubIssueGetReq, inp: Input| {
            let slot = slot_get.clone();
            async move {
                let eng = slot
                    .build_engine_for_input(StoreNeed::for_read(req.from_store), Some(&inp))
                    .await?;
                let resp = eng.issue_get(req).await?;
                Ok(Output {
                    value: serde_json::to_value(&resp)
                        .map_err(|e| format!("encode github_issue_get: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let slot_create = slot.clone();
    let t_create = Func::tool_typed_with_door(
        TOOL_GITHUB_ISSUE_CREATE,
        "Create a new GitHub issue idempotently (create-once via idempotency_key) guarded by public_safe.",
        DoorClass::OneWay,
        move |req: GithubIssueCreateReq, inp: Input| {
            let slot = slot_create.clone();
            async move {
                let eng = slot
                    .build_engine_for_input(StoreNeed::OptionalWrite, Some(&inp))
                    .await?;
                let resp = eng.issue_create(req).await?;
                if resp.created {
                    emit_issue_synced(
                        slot.peer_slot.as_ref(),
                        &resp.issue.repo,
                        resp.issue.issue_number,
                    );
                }
                Ok(Output {
                    value: serde_json::to_value(&resp)
                        .map_err(|e| format!("encode github_issue_create: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let slot_comment = slot.clone();
    let t_comment = Func::tool_typed_with_door(
        TOOL_GITHUB_ISSUE_COMMENT,
        "Post a new GitHub issue comment or idempotently update an existing comment keyed by idempotency_key (guarded by public_safe).",
        DoorClass::TwoWay,
        move |req: GithubIssueCommentReq, inp: Input| {
            let slot = slot_comment.clone();
            async move {
                let eng = slot
                    .build_engine_for_input(StoreNeed::OptionalWrite, Some(&inp))
                    .await?;
                let resp = eng.issue_comment(req).await?;
                Ok(Output {
                    value: serde_json::to_value(&resp)
                        .map_err(|e| format!("encode github_issue_comment: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let slot_update = slot.clone();
    let t_update = Func::tool_typed_with_door(
        TOOL_GITHUB_ISSUE_UPDATE,
        "Update a GitHub issue (close/reopen with state_reason, add/remove/replace labels, title, or body) guarded by public_safe.",
        DoorClass::TwoWay,
        move |req: GithubIssueUpdateReq, inp: Input| {
            let slot = slot_update.clone();
            async move {
                let eng = slot
                    .build_engine_for_input(StoreNeed::OptionalWrite, Some(&inp))
                    .await?;
                let resp = eng.issue_update(req).await?;
                Ok(Output {
                    value: serde_json::to_value(&resp)
                        .map_err(|e| format!("encode github_issue_update: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let slot_commit = slot.clone();
    let t_commit = Func::tool_typed_with_door(
        TOOL_GITHUB_COMMIT_LOOKUP,
        "Lookup a commit by SHA or ref, parse git trailers, and check whether it has landed on the default or target branch.",
        DoorClass::Read,
        move |req: GithubCommitLookupReq, inp: Input| {
            let slot = slot_commit.clone();
            async move {
                let eng = slot
                    .build_engine_for_input(StoreNeed::OptionalRead, Some(&inp))
                    .await?;
                let resp = eng.commit_lookup(req).await?;
                Ok(Output {
                    value: serde_json::to_value(&resp)
                        .map_err(|e| format!("encode github_commit_lookup: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    let slot_preview = slot.clone();
    let t_preview = Func::tool_typed_with_door(
        TOOL_GITHUB_REPO_PREVIEW,
        "Fetch read-only repository metadata, bounded README.md, releases, or search repositories without exposing tokens outside impromptu-github.",
        DoorClass::Read,
        move |req: GithubRepoPreviewReq, inp: Input| {
            let slot = slot_preview.clone();
            async move {
                let eng = slot
                    .build_engine_for_input(StoreNeed::OptionalRead, Some(&inp))
                    .await?;
                let resp = eng.repo_preview(req).await?;
                Ok(Output {
                    value: serde_json::to_value(&resp)
                        .map_err(|e| format!("encode github_repo_preview: {e}"))?,
                    ..Output::default()
                })
            }
        },
    );

    [
        t_list, t_get, t_create, t_comment, t_update, t_commit, t_preview,
    ]
}

async fn invoke_github_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    slot: PluginPeerSlot,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<ToolCallResult, RpcError> {
    let Some(func) = func else {
        return Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("{PLUGIN_NAME}: unknown tool '{}'", env.name),
        ));
    };
    let mut inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn);
    if !env.trusted.is_empty() {
        let mut ctx = Context::default();
        ctx.cancel = cancel;
        ctx.set_trusted_map(Arc::new(env.trusted));
        inp = inp.with_ctx(Arc::new(ctx));
    }
    let state_fn: StateFn = Arc::new(move |key: String| {
        let slot = slot.clone();
        Box::pin(async move { slot.state_get(key).await.map_err(|e| e.message) })
    });
    let out = func.invoke(inp, Some(state_fn)).await.map_err(|e| {
        let code = if e.starts_with(PERMISSION_DENIED_PREFIX) {
            RpcErrorCode::Forbidden
        } else {
            RpcErrorCode::InternalError
        };
        RpcError::new(code, e)
    })?;
    let parts = out.parts();
    let text = match &out.value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    };
    Ok(ToolCallResult {
        text,
        parts,
        state_patch: out.state_patch,
    })
}

fn build_plugin_from_slot(mut slot: GithubSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::new();
    slot.peer_slot = Some(peer_slot.clone());
    let slot_hello = slot.clone();
    let slot_reload = slot.clone();
    let slot_rpc_list = slot.clone();
    let slot_rpc_get = slot.clone();
    let slot_rpc_create = slot.clone();
    let peer_rpc_create = peer_slot.clone();
    let slot_rpc_comment = slot.clone();
    let slot_rpc_update = slot.clone();
    let slot_rpc_commit = slot.clone();
    let slot_rpc_preview = slot.clone();
    let slot_rpc_sync = slot.clone();
    let slot_src = slot.clone();

    let tool_funcs = build_github_tools(&slot);
    let reload_tools: Vec<_> = tool_funcs
        .iter()
        .map(|f| tool_decl_from_func(f, None))
        .collect();
    let tool_map: Arc<BTreeMap<String, Func>> = Arc::new(
        tool_funcs
            .into_iter()
            .map(|f| (f.name.clone(), f))
            .collect(),
    );
    let peer_tool = peer_slot.clone();
    let initial_bg = slot.has_enabled_repos();

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot)
        .config::<GithubPluginConfig>()
        .has_background_source(initial_bg)
        .tool_decls_extend(reload_tools.clone())
        .on_tool_call(move |env, cancel| {
            let func = tool_map.get(&env.name).cloned();
            let slot = peer_tool.clone();
            async move { invoke_github_tool(func, env, slot, cancel).await }
        })
        .on_hello(move |params, reply, _| {
            if !slot_hello.is_preconfigured() {
                slot_hello
                    .configure_from_hello(&params)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            }
            reply.has_background_source = slot_hello.has_enabled_repos();
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let slot_reload = slot_reload.clone();
            let reload_tools = reload_tools.clone();
            async move {
                let group_cfg = params.group_configs.get(PLUGIN_NAME).map(|g| &g.config);
                let _ = slot_reload
                    .reload_config(&params.config, group_cfg)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups: vec![PLUGIN_NAME.to_string()],
                    tools: reload_tools,
                    events: Vec::new(),
                })
            }
        })
        .rpc_method(METHOD_GITHUB_ISSUE_LIST, move |req: GithubIssueListReq| {
            let slot = slot_rpc_list.clone();
            async move {
                let eng = slot
                    .build_engine(StoreNeed::for_read(req.from_store))
                    .await
                    .map_err(github_rpc_err)?;
                eng.issue_list(req).await.map_err(github_rpc_err)
            }
        })
        .rpc_method(METHOD_GITHUB_ISSUE_GET, move |req: GithubIssueGetReq| {
            let slot = slot_rpc_get.clone();
            async move {
                let eng = slot
                    .build_engine(StoreNeed::for_read(req.from_store))
                    .await
                    .map_err(github_rpc_err)?;
                eng.issue_get(req).await.map_err(github_rpc_err)
            }
        })
        .rpc_method(
            METHOD_GITHUB_ISSUE_CREATE,
            move |req: GithubIssueCreateReq| {
                let slot = slot_rpc_create.clone();
                let peer = peer_rpc_create.clone();
                async move {
                    let eng = slot
                        .build_engine(StoreNeed::OptionalWrite)
                        .await
                        .map_err(github_rpc_err)?;
                    let resp = eng.issue_create(req).await.map_err(github_rpc_err)?;
                    if resp.created {
                        emit_issue_synced(Some(&peer), &resp.issue.repo, resp.issue.issue_number);
                    }
                    Ok(resp)
                }
            },
        )
        .rpc_method(
            METHOD_GITHUB_ISSUE_COMMENT,
            move |req: GithubIssueCommentReq| {
                let slot = slot_rpc_comment.clone();
                async move {
                    let eng = slot
                        .build_engine(StoreNeed::OptionalWrite)
                        .await
                        .map_err(github_rpc_err)?;
                    eng.issue_comment(req).await.map_err(github_rpc_err)
                }
            },
        )
        .rpc_method(
            METHOD_GITHUB_ISSUE_UPDATE,
            move |req: GithubIssueUpdateReq| {
                let slot = slot_rpc_update.clone();
                async move {
                    let eng = slot
                        .build_engine(StoreNeed::OptionalWrite)
                        .await
                        .map_err(github_rpc_err)?;
                    eng.issue_update(req).await.map_err(github_rpc_err)
                }
            },
        )
        .rpc_method(
            METHOD_GITHUB_COMMIT_LOOKUP,
            move |req: GithubCommitLookupReq| {
                let slot = slot_rpc_commit.clone();
                async move {
                    let eng = slot
                        .build_engine(StoreNeed::OptionalRead)
                        .await
                        .map_err(github_rpc_err)?;
                    eng.commit_lookup(req).await.map_err(github_rpc_err)
                }
            },
        )
        .rpc_method(
            METHOD_GITHUB_REPO_PREVIEW,
            move |req: GithubRepoPreviewReq| {
                let slot = slot_rpc_preview.clone();
                async move {
                    let eng = slot
                        .build_engine(StoreNeed::OptionalRead)
                        .await
                        .map_err(github_rpc_err)?;
                    eng.repo_preview(req).await.map_err(github_rpc_err)
                }
            },
        )
        .rpc_method(METHOD_GITHUB_SYNC, move |req: GithubSyncReq| {
            let slot = slot_rpc_sync.clone();
            async move {
                let eng = slot
                    .build_engine(StoreNeed::RequiredWrite)
                    .await
                    .map_err(github_rpc_err)?;
                eng.sync_repos(req).await.map_err(github_rpc_err)
            }
        })
        .source(move |_host, emitter, stop| {
            let slot = slot_src.clone();
            async move {
                loop {
                    if stop.is_cancelled() {
                        break;
                    }
                    if slot.has_enabled_repos() {
                        if let Ok(eng) = slot.build_engine(StoreNeed::RequiredWrite).await {
                            if let Ok(resp) = eng.sync_repos(GithubSyncReq::default()).await {
                                for rep in resp.reports {
                                    if rep.rate_limited {
                                        let _ = emitter
                                            .emit_event(
                                                EVENT_GITHUB_RATE_LIMITED,
                                                json!({
                                                    "repo": rep.repo,
                                                    "backoff_until_ms": rep.backoff_until_ms,
                                                    "error": rep.error,
                                                }),
                                            )
                                            .await;
                                    }
                                    if !rep.synced_issue_numbers.is_empty() {
                                        let _ = emitter
                                            .emit_event(
                                                EVENT_GITHUB_ISSUE_SYNCED,
                                                json!({
                                                    "repo": rep.repo,
                                                    "issues": rep.synced_issue_numbers,
                                                }),
                                            )
                                            .await;
                                    }
                                    if !rep.synced_comment_ids.is_empty() {
                                        let _ = emitter
                                            .emit_event(
                                                EVENT_GITHUB_COMMENT_SYNCED,
                                                json!({
                                                    "repo": rep.repo,
                                                    "comments": rep.synced_comment_ids,
                                                }),
                                            )
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                    let wait = Duration::from_secs(slot.min_poll_interval_secs());
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        })
}

pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(GithubSlot::default())
}

pub fn github_plugin_methods() -> Vec<MethodSpec> {
    let contracts = core_contract_methods();
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| {
        find_contract_method(&contracts, m)
            .cloned()
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<GithubIssueListReq, GithubIssueListResp>(METHOD_GITHUB_ISSUE_LIST),
        MethodSpec::rpc::<GithubIssueGetReq, GithubIssueGetResp>(METHOD_GITHUB_ISSUE_GET),
        MethodSpec::rpc::<GithubIssueCreateReq, GithubIssueCreateResp>(METHOD_GITHUB_ISSUE_CREATE),
        MethodSpec::rpc::<GithubIssueCommentReq, GithubIssueCommentResp>(
            METHOD_GITHUB_ISSUE_COMMENT,
        ),
        MethodSpec::rpc::<GithubIssueUpdateReq, GithubIssueUpdateResp>(METHOD_GITHUB_ISSUE_UPDATE),
        MethodSpec::rpc::<GithubCommitLookupReq, GithubCommitLookupResp>(
            METHOD_GITHUB_COMMIT_LOOKUP,
        ),
        MethodSpec::rpc::<GithubRepoPreviewReq, GithubRepoPreviewResp>(METHOD_GITHUB_REPO_PREVIEW),
        MethodSpec::rpc::<GithubSyncReq, GithubSyncResp>(METHOD_GITHUB_SYNC),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn github_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

pub fn methods() -> Vec<MethodSpec> {
    github_plugin_methods()
}

fn absolutize_bin_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir().map(|d| d.join(&path)).unwrap_or(path)
    }
}

fn check_bin_in_dir(dir: &Path, bin_name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    if Path::new(bin_name).extension().is_none() {
        let exe = dir.join(format!("{bin_name}.exe"));
        if exe.is_file() {
            return Some(absolutize_bin_path(exe));
        }
    }
    let cand = dir.join(bin_name);
    cand.is_file().then(|| absolutize_bin_path(cand))
}

pub fn find_github_bin() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("IMP_GITHUB_BIN") {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_bin_path(p));
        }
    }
    if let Some(p) = std::env::var_os("CARGO_BIN_EXE_impromptu-github").map(PathBuf::from) {
        if p.is_file() {
            return Some(absolutize_bin_path(p));
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_bin_in_dir(dir, GITHUB_BIN_NAME) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_bin_in_dir(&Path::new(&tdir).join(profile), GITHUB_BIN_NAME) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut anc = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = anc.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_bin_in_dir(&dir.join(profile), GITHUB_BIN_NAME) {
                        return Some(p);
                    }
                }
                anc = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = cur.into_iter().collect::<Vec<_>>();
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                if let Some(p) =
                    check_bin_in_dir(&anc.join("packages").join(PLUGIN_NAME), GITHUB_BIN_NAME)
                {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let slot = GithubSlot::with_env(env);
    build_plugin_from_slot(slot).serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env_and_host<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut slot = GithubSlot::with_env(env);
    slot.store_host = Some(host);
    build_plugin_from_slot(slot).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    run_plugin_io_with_env(tokio::io::stdin(), tokio::io::stdout(), &env).await
}

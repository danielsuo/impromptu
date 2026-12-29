//! Store persistence for synced GitHub issues, comments, cursors, and comment
//! idempotency mappings (`github_issue`, `github_comment`, `github_sync_state`,
//! `github_comment_idem`).

use crate::client::{
    GithubApiError, GithubClient, GithubComment, GithubIssue, ListCommentsParams, ListIssuesParams,
    PollListOutcome, now_epoch_ms,
};
use crate::config::{EffectiveRepoConfig, RepoSlug, SecretToken};
use crate::guard::{evaluate_author_trust, sanitize_inline_title};
use impromptu_core::state::{
    Caller, GraphSchemaRegistry, Handle, Node, NodeKind, NodePutReq, NodeQuery, NodeSchema,
    StoreBackend, StoreBackendExt, normalize_tags, validate_id,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const KIND_GITHUB_ISSUE: &str = "github_issue";
pub const KIND_GITHUB_COMMENT: &str = "github_comment";
pub const KIND_GITHUB_SYNC_STATE: &str = "github_sync_state";
pub const KIND_GITHUB_COMMENT_IDEM: &str = "github_comment_idem";
pub const KIND_GITHUB_ISSUE_IDEM: &str = "github_issue_idem";

pub const TAG_GITHUB: &str = "github";
pub const TAG_UNTRUSTED: &str = "untrusted";
pub const TAG_SELF: &str = "self:true";
pub const EDGE_REPLIES_TO: &str = "replies_to";

/// Idempotently registers `packages/github` sync node schemas onto `reg`.
pub fn register_github_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    for kind in [
        KIND_GITHUB_ISSUE,
        KIND_GITHUB_COMMENT,
        KIND_GITHUB_SYNC_STATE,
        KIND_GITHUB_COMMENT_IDEM,
        KIND_GITHUB_ISSUE_IDEM,
    ] {
        let schema = NodeSchema::new(NodeKind::new(kind)?);
        if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments_count: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSyncState {
    pub owner: String,
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues_next_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues_pending_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_poll_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub issue_comment_cursors: BTreeMap<u64, CommentCursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    pub owner: String,
    pub repo: String,
    pub issue_number: u64,
    pub idempotency_key: String,
    pub comment_id: u64,
    pub html_url: String,
    pub body_sha256: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueIdempotencyRecord {
    pub owner: String,
    pub repo: String,
    pub idempotency_key: String,
    pub issue_number: u64,
    pub html_url: String,
    pub title_sha256: String,
    pub body_sha256: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SyncRepoReport {
    pub repo: String,
    pub not_modified: bool,
    pub skipped_backoff: bool,
    #[serde(default)]
    pub skipped_interval: bool,
    pub rate_limited: bool,
    pub backoff_until_ms: Option<u64>,
    pub issues_fetched: usize,
    pub issues_upserted: usize,
    pub comments_fetched: usize,
    pub comments_upserted: usize,
    pub store_writes: usize,
    pub synced_issue_numbers: Vec<u64>,
    pub synced_comment_ids: Vec<u64>,
    pub error: Option<String>,
}

pub fn issue_node_id(slug: &RepoSlug, issue_number: u64) -> String {
    format!(
        "gh:issue:{}:{}:{}",
        slug.owner.to_ascii_lowercase(),
        slug.repo.to_ascii_lowercase(),
        issue_number
    )
}

pub fn comment_node_id(slug: &RepoSlug, comment_id: u64) -> String {
    format!(
        "gh:comment:{}:{}:{}",
        slug.owner.to_ascii_lowercase(),
        slug.repo.to_ascii_lowercase(),
        comment_id
    )
}

pub fn cursor_node_id(slug: &RepoSlug) -> String {
    format!(
        "gh:cursor:{}:{}",
        slug.owner.to_ascii_lowercase(),
        slug.repo.to_ascii_lowercase()
    )
}

pub fn idem_node_id(slug: &RepoSlug, issue_number: u64, idempotency_key: &str) -> String {
    let hex = sha256_hex(idempotency_key.as_bytes());
    format!(
        "gh:idem:{}:{}:{}:{}",
        slug.owner.to_ascii_lowercase(),
        slug.repo.to_ascii_lowercase(),
        issue_number,
        &hex[..16]
    )
}

pub fn issue_idem_node_id(slug: &RepoSlug, idempotency_key: &str) -> String {
    let hex = sha256_hex(idempotency_key.as_bytes());
    format!(
        "gh:issue_idem:{}:{}:{}",
        slug.owner.to_ascii_lowercase(),
        slug.repo.to_ascii_lowercase(),
        &hex[..16]
    )
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sanitize_tag_value(prefix: &str, raw: &str) -> Option<String> {
    let max_val_len = 128usize.saturating_sub(prefix.len());
    if max_val_len == 0 {
        return None;
    }
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let lc = ch.to_ascii_lowercase();
        let mapped = if lc.is_ascii_alphanumeric() || matches!(lc, '.' | '_' | '/' | '-') {
            last_dash = lc == '-';
            lc
        } else if !out.is_empty() && !last_dash {
            last_dash = true;
            '-'
        } else {
            continue;
        };
        if out.len() + mapped.len_utf8() > max_val_len {
            break;
        }
        out.push(mapped);
    }
    let trimmed = out.trim_matches('-').trim_matches(':');
    if trimmed.is_empty() {
        None
    } else {
        Some(format!("{prefix}{trimmed}"))
    }
}

pub fn issue_node_spec(
    cfg: &EffectiveRepoConfig,
    issue: &GithubIssue,
) -> Result<(String, Vec<String>, Value), String> {
    let id = issue_node_id(&cfg.slug, issue.number);
    validate_id("github issue node id", &id)?;

    let body_text = issue.body.as_deref().unwrap_or("");
    let prov = evaluate_author_trust(&issue.user.login, &issue.author_association, body_text, cfg);
    let label_names: Vec<String> = issue.labels.iter().map(|l| l.name.clone()).collect();
    let is_pr = issue.is_pull_request();

    let mut raw_tags = vec![
        KIND_GITHUB_ISSUE.to_string(),
        TAG_GITHUB.to_string(),
        if is_pr { "kind:pr" } else { "kind:issue" }.to_string(),
        format!(
            "repo:{}/{}",
            cfg.slug.owner.to_ascii_lowercase(),
            cfg.slug.repo.to_ascii_lowercase()
        ),
        format!("state:{}", issue.state.to_ascii_lowercase()),
        format!("trusted:{}", prov.trusted),
    ];
    if !prov.trusted {
        raw_tags.push(TAG_UNTRUSTED.to_string());
    }
    if prov.is_self {
        raw_tags.push(TAG_SELF.to_string());
    }
    if let Some(t) = sanitize_tag_value("author:", &issue.user.login) {
        raw_tags.push(t);
    }
    if let Some(t) = sanitize_tag_value("assoc:", &issue.author_association) {
        raw_tags.push(t);
    }
    for label in &label_names {
        if let Some(t) = sanitize_tag_value("label:", label) {
            raw_tags.push(t);
        }
    }
    let tags = normalize_tags(raw_tags)?;

    let body = json!({
        "owner": cfg.slug.owner,
        "repo": cfg.slug.repo,
        "full_repo": cfg.slug.full_name(),
        "issue_number": issue.number,
        "github_id": issue.id,
        "is_pull_request": is_pr,
        "head_sha": issue.head_sha,
        "head_ref": issue.head_ref,
        "base_ref": issue.base_ref,
        "state": issue.state,
        "state_reason": issue.state_reason,
        "title": sanitize_inline_title(&issue.title),
        "body": body_text,
        "labels": label_names,
        "author": issue.user.login,
        "author_association": issue.author_association,
        "trusted": prov.trusted,
        "is_self": prov.is_self,
        "html_url": issue.html_url,
        "created_at": issue.created_at,
        "updated_at": issue.updated_at,
        "comments_count": issue.comments,
    });
    Ok((id, tags, body))
}

pub fn comment_node_spec(
    cfg: &EffectiveRepoConfig,
    issue_number: u64,
    comment: &GithubComment,
    idempotency_key: Option<&str>,
) -> Result<(String, Vec<String>, Value), String> {
    let id = comment_node_id(&cfg.slug, comment.id);
    validate_id("github comment node id", &id)?;

    let body_text = comment.body.as_deref().unwrap_or("");
    let prov = evaluate_author_trust(
        &comment.user.login,
        &comment.author_association,
        body_text,
        cfg,
    );

    let mut raw_tags = vec![
        KIND_GITHUB_COMMENT.to_string(),
        TAG_GITHUB.to_string(),
        format!(
            "repo:{}/{}",
            cfg.slug.owner.to_ascii_lowercase(),
            cfg.slug.repo.to_ascii_lowercase()
        ),
        format!("issue:{issue_number}"),
        format!("trusted:{}", prov.trusted),
    ];
    if !prov.trusted {
        raw_tags.push(TAG_UNTRUSTED.to_string());
    }
    if prov.is_self {
        raw_tags.push(TAG_SELF.to_string());
    }
    if let Some(t) = sanitize_tag_value("author:", &comment.user.login) {
        raw_tags.push(t);
    }
    if let Some(t) = sanitize_tag_value("assoc:", &comment.author_association) {
        raw_tags.push(t);
    }
    let tags = normalize_tags(raw_tags)?;

    let body = json!({
        "owner": cfg.slug.owner,
        "repo": cfg.slug.repo,
        "full_repo": cfg.slug.full_name(),
        "issue_number": issue_number,
        "comment_id": comment.id,
        "body": body_text,
        "author": comment.user.login,
        "author_association": comment.author_association,
        "trusted": prov.trusted,
        "is_self": prov.is_self,
        "html_url": comment.html_url,
        "created_at": comment.created_at,
        "updated_at": comment.updated_at,
        "idempotency_key": idempotency_key,
    });
    Ok((id, tags, body))
}

fn node_unchanged(existing: Option<&Node>, tags: &[String], body: &Value) -> bool {
    existing.is_some_and(|n| n.tags == tags && &n.body == body)
}

pub fn load_repo_sync_state(store: &dyn StoreBackend, slug: &RepoSlug) -> Result<RepoSyncState, String> {
    let id = cursor_node_id(slug);
    match store.node_get(&id)? {
        Some(node) => serde_json::from_value::<RepoSyncState>(node.body)
            .map_err(|e| format!("invalid github sync state '{id}': {e}")),
        None => Ok(RepoSyncState {
            owner: slug.owner.clone(),
            repo: slug.repo.clone(),
            ..Default::default()
        }),
    }
}

pub fn save_repo_sync_state(
    store: &dyn StoreBackend,
    caller: &Caller,
    slug: &RepoSlug,
    state: &RepoSyncState,
) -> Result<bool, String> {
    let id = cursor_node_id(slug);
    let tags = normalize_tags([
        KIND_GITHUB_SYNC_STATE.to_string(),
        TAG_GITHUB.to_string(),
        format!(
            "repo:{}/{}",
            slug.owner.to_ascii_lowercase(),
            slug.repo.to_ascii_lowercase()
        ),
    ])?;
    let body =
        serde_json::to_value(state).map_err(|e| format!("serialize github sync state: {e}"))?;
    let existing = store.node_get(&id)?;
    if node_unchanged(existing.as_ref(), &tags, &body) {
        return Ok(false);
    }
    let expected_version = existing.as_ref().map(|n| n.version);
    store.node_put(
        caller,
        NodePutReq {
            id: Some(id),
            tags,
            body,
            expected_version,
        },
    )?;
    Ok(true)
}

pub fn upsert_issue_in_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &EffectiveRepoConfig,
    issue: &GithubIssue,
) -> Result<bool, String> {
    let (id, tags, body) = issue_node_spec(cfg, issue)?;
    let existing = store.node_get(&id)?;
    if node_unchanged(existing.as_ref(), &tags, &body) {
        return Ok(false);
    }
    let expected_version = existing.as_ref().map(|n| n.version);
    store.node_put(
        caller,
        NodePutReq {
            id: Some(id),
            tags,
            body,
            expected_version,
        },
    )?;
    Ok(true)
}

pub fn upsert_comment_in_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &EffectiveRepoConfig,
    issue_number: u64,
    comment: &GithubComment,
    idempotency_key: Option<&str>,
) -> Result<bool, String> {
    let (id, tags, body) = comment_node_spec(cfg, issue_number, comment, idempotency_key)?;
    let issue_id = issue_node_id(&cfg.slug, issue_number);
    let existing = store.node_get(&id)?;
    let mut wrote = false;
    if !node_unchanged(existing.as_ref(), &tags, &body) {
        let expected_version = existing.as_ref().map(|n| n.version);
        store.node_put(
            caller,
            NodePutReq {
                id: Some(id.clone()),
                tags,
                body,
                expected_version,
            },
        )?;
        wrote = true;
    }
    if existing.is_none() && store.node_get(&issue_id)?.is_some() {
        store.edge_put_kind(caller, &id, &Handle::Node(issue_id), EDGE_REPLIES_TO)?;
        wrote = true;
    }
    Ok(wrote)
}

pub fn load_idem_record(
    store: &dyn StoreBackend,
    slug: &RepoSlug,
    issue_number: u64,
    idempotency_key: &str,
) -> Result<Option<IdempotencyRecord>, String> {
    let id = idem_node_id(slug, issue_number, idempotency_key);
    match store.node_get(&id)? {
        Some(node) => serde_json::from_value::<IdempotencyRecord>(node.body)
            .map(Some)
            .map_err(|e| format!("invalid github idempotency record '{id}': {e}")),
        None => Ok(None),
    }
}

pub fn save_idem_record(
    store: &dyn StoreBackend,
    caller: &Caller,
    slug: &RepoSlug,
    record: &IdempotencyRecord,
) -> Result<(), String> {
    let id = idem_node_id(slug, record.issue_number, &record.idempotency_key);
    validate_id("github idempotency node id", &id)?;
    let tags = normalize_tags([
        KIND_GITHUB_COMMENT_IDEM.to_string(),
        TAG_GITHUB.to_string(),
        format!(
            "repo:{}/{}",
            slug.owner.to_ascii_lowercase(),
            slug.repo.to_ascii_lowercase()
        ),
        format!("issue:{}", record.issue_number),
    ])?;
    let body = serde_json::to_value(record)
        .map_err(|e| format!("serialize github idempotency record: {e}"))?;
    let expected_version = store.node_get(&id)?.map(|n| n.version);
    store.node_put(
        caller,
        NodePutReq {
            id: Some(id),
            tags,
            body,
            expected_version,
        },
    )?;
    Ok(())
}

pub fn load_issue_idem_record(
    store: &dyn StoreBackend,
    slug: &RepoSlug,
    idempotency_key: &str,
) -> Result<Option<IssueIdempotencyRecord>, String> {
    let id = issue_idem_node_id(slug, idempotency_key);
    match store.node_get(&id)? {
        Some(node) => serde_json::from_value::<IssueIdempotencyRecord>(node.body)
            .map(Some)
            .map_err(|e| format!("invalid github issue idempotency record '{id}': {e}")),
        None => Ok(None),
    }
}

pub fn save_issue_idem_record(
    store: &dyn StoreBackend,
    caller: &Caller,
    slug: &RepoSlug,
    record: &IssueIdempotencyRecord,
) -> Result<(), String> {
    let id = issue_idem_node_id(slug, &record.idempotency_key);
    validate_id("github issue idempotency node id", &id)?;
    let tags = normalize_tags([
        KIND_GITHUB_ISSUE_IDEM.to_string(),
        TAG_GITHUB.to_string(),
        format!(
            "repo:{}/{}",
            slug.owner.to_ascii_lowercase(),
            slug.repo.to_ascii_lowercase()
        ),
        format!("issue:{}", record.issue_number),
    ])?;
    let body = serde_json::to_value(record)
        .map_err(|e| format!("serialize github issue idempotency record: {e}"))?;
    let expected_version = store.node_get(&id)?.map(|n| n.version);
    store.node_put(
        caller,
        NodePutReq {
            id: Some(id),
            tags,
            body,
            expected_version,
        },
    )?;
    Ok(())
}

pub fn query_store_issues(
    store: &dyn StoreBackend,
    slug: Option<&RepoSlug>,
    state: Option<&str>,
    labels: &[String],
    limit: usize,
) -> Result<Vec<Value>, String> {
    query_store_issues_filtered(store, slug, state, labels, limit, Vec::new(), Vec::new())
}

pub(crate) fn query_store_issues_filtered(
    store: &dyn StoreBackend,
    slug: Option<&RepoSlug>,
    state: Option<&str>,
    labels: &[String],
    limit: usize,
    any_repo_tags: Vec<String>,
    exclude_repo_tags: Vec<String>,
) -> Result<Vec<Value>, String> {
    let mut filter_tags = vec![KIND_GITHUB_ISSUE.to_string()];
    if let Some(s) = slug {
        filter_tags.push(format!(
            "repo:{}/{}",
            s.owner.to_ascii_lowercase(),
            s.repo.to_ascii_lowercase()
        ));
    }
    if let Some(st) = state.filter(|st| *st != "all") {
        filter_tags.push(format!("state:{}", st.to_ascii_lowercase()));
    }
    for l in labels {
        if let Some(tag) = sanitize_tag_value("label:", l) {
            filter_tags.push(tag);
        }
    }
    // Tag pushdown is a best-effort limit-preservation hint; callers still enforce exact
    // canonical `RepoSlug` post-filtering on every returned issue body.
    let any_tags = normalize_tags(any_repo_tags).unwrap_or_default();
    let exclude_tags = exclude_repo_tags
        .into_iter()
        .filter(|tag| {
            normalize_tags(vec![tag.clone()])
                .ok()
                .is_some_and(|norm| norm.len() == 1 && norm[0] == *tag)
        })
        .collect();
    let nodes = store.node_query(NodeQuery {
        owner: None,
        tags: filter_tags,
        any_tags,
        exclude_tags,
        limit: Some(limit.clamp(1, 500)),
    })?;
    Ok(nodes.into_iter().map(|n| n.body).collect())
}

pub fn query_store_issue_comments(
    store: &dyn StoreBackend,
    slug: &RepoSlug,
    issue_number: u64,
) -> Result<Vec<Value>, String> {
    let nodes = store.node_query(NodeQuery {
        owner: None,
        tags: vec![
            KIND_GITHUB_COMMENT.to_string(),
            format!(
                "repo:{}/{}",
                slug.owner.to_ascii_lowercase(),
                slug.repo.to_ascii_lowercase()
            ),
            format!("issue:{issue_number}"),
        ],
        any_tags: Vec::new(),
        exclude_tags: Vec::new(),
        limit: Some(500),
    })?;
    let mut out: Vec<Value> = nodes.into_iter().map(|n| n.body).collect();
    out.sort_by_key(|v| v.get("comment_id").and_then(Value::as_u64).unwrap_or(0));
    Ok(out)
}

fn max_iso_timestamp(current: Option<&str>, candidate: &str) -> String {
    match current {
        Some(prev) if prev >= candidate => prev.to_string(),
        _ => candidate.to_string(),
    }
}

fn compute_filter_fingerprint(cfg: &EffectiveRepoConfig) -> String {
    let mut labels = cfg.labels.clone();
    labels.sort();
    labels.dedup();
    let payload = json!({
        "state": cfg.state.as_str(),
        "labels": labels,
        "include_pull_requests": cfg.include_pull_requests,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    sha256_hex(&bytes)[..16].to_string()
}

/// Runs a synchronous [`StoreBackend`] operation on Tokio's blocking pool so reverse-RPC
/// `BridgeStoreBackend` calls never invoke `Handle::block_on` on a runtime worker thread.
pub(crate) async fn run_store_blocking<T, F>(
    store: &Arc<dyn StoreBackend>,
    f: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&dyn StoreBackend) -> Result<T, String> + Send + 'static,
{
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || f(store.as_ref()))
        .await
        .map_err(|e| format!("github store task failed: {e}"))?
}

async fn save_repo_sync_state_blocking(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    slug: &RepoSlug,
    state: &RepoSyncState,
) -> Result<bool, String> {
    let caller = caller.clone();
    let slug = slug.clone();
    let state = state.clone();
    run_store_blocking(store, move |st| {
        save_repo_sync_state(st, &caller, &slug, &state)
    })
    .await
}

/// Incrementally syncs a configured repository's issues and comments into `store`.
pub async fn sync_repo_into_store(
    client: &GithubClient,
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    cfg: &EffectiveRepoConfig,
    token: Option<&SecretToken>,
    force: bool,
) -> Result<SyncRepoReport, String> {
    let now_ms = now_epoch_ms();
    let slug_c = cfg.slug.clone();
    let mut state = run_store_blocking(store, move |st| load_repo_sync_state(st, &slug_c)).await?;
    let mut report = SyncRepoReport {
        repo: cfg.slug.full_name(),
        ..Default::default()
    };

    if !force {
        if let Some(until) = state.backoff_until_ms {
            if now_ms < until {
                report.skipped_backoff = true;
                report.backoff_until_ms = Some(until);
                return Ok(report);
            }
        }
    }

    if token.is_none() && !cfg.allow_unauthenticated_read {
        let msg = format!(
            "missing GitHub token for {} (set {} or token_file, or set allow_unauthenticated_read = true)",
            cfg.slug, cfg.token_env
        );
        report.error = Some(msg.clone());
        return Err(msg);
    }

    let filter_fp = compute_filter_fingerprint(cfg);
    if state.filter_fingerprint.as_deref() != Some(filter_fp.as_str()) {
        state.issues_etag = None;
        state.issues_since = None;
        state.issues_next_url = None;
        state.issues_pending_since = None;
        state.filter_fingerprint = Some(filter_fp);
    }

    let prev_since = state.issues_since.clone();
    let prev_next_url = if force {
        None
    } else {
        state.issues_next_url.clone()
    };
    let prev_etag = if force || prev_next_url.is_some() {
        None
    } else {
        state.issues_etag.clone()
    };

    let poll_res = client
        .list_issues(
            &cfg.api_base,
            &cfg.slug,
            token,
            ListIssuesParams {
                state: cfg.state,
                labels: &cfg.labels,
                since: prev_since.as_deref(),
                etag: prev_etag.as_deref(),
                page_url: prev_next_url.as_deref(),
                include_pull_requests: cfg.include_pull_requests,
                max_pages: cfg.max_pages_per_poll,
            },
        )
        .await;

    let (issues, new_etag, truncated, next_issues_url) = match poll_res {
        Ok(PollListOutcome::NotModified) => {
            report.not_modified = true;
            if state.backoff_until_ms.is_some() || state.last_error.is_some() {
                state.last_poll_ms = Some(now_ms);
                state.backoff_until_ms = None;
                state.last_error = None;
                if save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await? {
                    report.store_writes += 1;
                }
            }
            return Ok(report);
        }
        Ok(PollListOutcome::Items {
            items,
            etag,
            truncated,
            next_url,
        }) => (items, etag, truncated, next_url),
        Err(GithubApiError::RateLimited {
            retry_after_secs,
            message,
            ..
        }) => {
            let until = now_ms.saturating_add(retry_after_secs.saturating_mul(1_000));
            state.backoff_until_ms = Some(until);
            state.last_poll_ms = Some(now_ms);
            state.last_error = Some(message.clone());
            if save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await? {
                report.store_writes += 1;
            }
            report.rate_limited = true;
            report.backoff_until_ms = Some(until);
            report.error = Some(message);
            return Ok(report);
        }
        Err(err) => {
            let msg = err.to_string();
            state.last_poll_ms = Some(now_ms);
            state.last_error = Some(msg.clone());
            let _ = save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await;
            return Err(msg);
        }
    };

    report.issues_fetched = issues.len();
    let mut max_issue_updated = if prev_next_url.is_some() {
        state
            .issues_pending_since
            .clone()
            .or_else(|| state.issues_since.clone())
    } else {
        state.issues_since.clone()
    };
    let mut comment_candidates = Vec::new();
    let mut seen_issue_nums = BTreeSet::new();

    for issue in &issues {
        if !seen_issue_nums.insert(issue.number) {
            continue;
        }
        let mut enriched = issue.clone();
        if enriched.is_pull_request() && enriched.head_sha.is_none() {
            match client
                .get_pull_request(&cfg.api_base, &cfg.slug, token, enriched.number)
                .await
            {
                Ok(pr) => {
                    if !pr.head.sha.trim().is_empty() {
                        enriched.head_sha = Some(pr.head.sha);
                    }
                    if !pr.head.ref_name.trim().is_empty() {
                        enriched.head_ref = Some(pr.head.ref_name);
                    }
                    if !pr.base.ref_name.trim().is_empty() {
                        enriched.base_ref = Some(pr.base.ref_name);
                    }
                }
                Err(GithubApiError::Http { status: 404, .. }) => {}
                Err(GithubApiError::RateLimited {
                    retry_after_secs,
                    message,
                    ..
                }) => {
                    let until = now_ms.saturating_add(retry_after_secs.saturating_mul(1_000));
                    state.backoff_until_ms = Some(until);
                    state.last_poll_ms = Some(now_ms);
                    state.last_error = Some(message.clone());
                    if save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await? {
                        report.store_writes += 1;
                    }
                    report.rate_limited = true;
                    report.backoff_until_ms = Some(until);
                    report.error = Some(message);
                    return Ok(report);
                }
                Err(err) => {
                    let msg = err.to_string();
                    state.last_poll_ms = Some(now_ms);
                    state.last_error = Some(msg.clone());
                    let _ = save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await;
                    return Err(msg);
                }
            }
        }
        max_issue_updated = Some(max_iso_timestamp(
            max_issue_updated.as_deref(),
            &enriched.updated_at,
        ));
        let caller_c = caller.clone();
        let cfg_c = cfg.clone();
        let issue_c = enriched.clone();
        if run_store_blocking(store, move |st| {
            upsert_issue_in_store(st, &caller_c, &cfg_c, &issue_c)
        })
        .await?
        {
            report.issues_upserted += 1;
            report.store_writes += 1;
            report.synced_issue_numbers.push(enriched.number);
        }
        let cursor = state.issue_comment_cursors.get(&enriched.number);
        let needs_comment_poll = enriched.comments > 0
            && (force
                || cursor.is_some_and(|c| c.next_url.is_some())
                || cursor
                    .and_then(|c| c.issue_updated_at.as_deref())
                    .is_none_or(|prev_u| prev_u < enriched.updated_at.as_str())
                || cursor
                    .and_then(|c| c.comments_count)
                    .is_none_or(|prev_cnt| prev_cnt != enriched.comments));
        if needs_comment_poll {
            comment_candidates.push((
                enriched.number,
                enriched.updated_at.clone(),
                enriched.comments,
            ));
        }
    }

    for (issue_number, issue_updated_at, issue_comments_count) in comment_candidates {
        let cur = state
            .issue_comment_cursors
            .get(&issue_number)
            .cloned()
            .unwrap_or_default();
        let c_next_url = if force { None } else { cur.next_url.as_deref() };
        let c_etag = if force || c_next_url.is_some() {
            None
        } else {
            cur.etag.as_deref()
        };
        match client
            .list_issue_comments(
                &cfg.api_base,
                &cfg.slug,
                token,
                ListCommentsParams {
                    issue_number,
                    since: cur.since.as_deref(),
                    etag: c_etag,
                    page_url: c_next_url,
                    max_pages: cfg.max_pages_per_poll,
                },
            )
            .await
        {
            Ok(PollListOutcome::NotModified) => {
                let entry = state.issue_comment_cursors.entry(issue_number).or_default();
                entry.issue_updated_at = Some(issue_updated_at);
                entry.comments_count = Some(issue_comments_count);
            }
            Ok(PollListOutcome::Items {
                items,
                etag,
                truncated: c_truncated,
                next_url: c_next_next_url,
            }) => {
                report.comments_fetched += items.len();
                let mut max_c_updated = if c_next_url.is_some() {
                    cur.pending_since.clone().or_else(|| cur.since.clone())
                } else {
                    cur.since.clone()
                };
                for c in &items {
                    max_c_updated =
                        Some(max_iso_timestamp(max_c_updated.as_deref(), &c.updated_at));
                }
                if !items.is_empty() {
                    let caller_c = caller.clone();
                    let cfg_c = cfg.clone();
                    let synced_ids = run_store_blocking(store, move |st| {
                        let mut ids = Vec::new();
                        for c in &items {
                            if upsert_comment_in_store(st, &caller_c, &cfg_c, issue_number, c, None)?
                            {
                                ids.push(c.id);
                            }
                        }
                        Ok(ids)
                    })
                    .await?;
                    report.comments_upserted += synced_ids.len();
                    report.store_writes += synced_ids.len();
                    report.synced_comment_ids.extend(synced_ids);
                }
                let entry = state.issue_comment_cursors.entry(issue_number).or_default();
                if c_truncated {
                    entry.next_url = c_next_next_url;
                    entry.pending_since = max_c_updated;
                    entry.etag = None;
                } else {
                    let prev_c_since = cur.since.clone();
                    entry.next_url = None;
                    entry.pending_since = None;
                    entry.since = max_c_updated;
                    entry.etag = if entry.since == prev_c_since && c_next_url.is_none() {
                        etag
                    } else {
                        None
                    };
                    entry.issue_updated_at = Some(issue_updated_at);
                    entry.comments_count = Some(issue_comments_count);
                }
            }
            Err(GithubApiError::RateLimited {
                retry_after_secs,
                message,
                ..
            }) => {
                let until = now_ms.saturating_add(retry_after_secs.saturating_mul(1_000));
                state.backoff_until_ms = Some(until);
                state.last_poll_ms = Some(now_ms);
                state.last_error = Some(message.clone());
                if save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await? {
                    report.store_writes += 1;
                }
                report.rate_limited = true;
                report.backoff_until_ms = Some(until);
                report.error = Some(message);
                return Ok(report);
            }
            Err(err) => {
                let msg = err.to_string();
                state.last_poll_ms = Some(now_ms);
                state.last_error = Some(msg.clone());
                let _ = save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await;
                return Err(msg);
            }
        }
    }

    // Persist continuation `next_url` + in-progress `pending_since` on truncated multi-page
    // polls, and commit `issues_since` once the final page completes. Only keep `issues_etag`
    // when the request parameters (`since` + page 1) remain unchanged for the next poll.
    if truncated {
        state.issues_next_url = next_issues_url;
        state.issues_pending_since = max_issue_updated;
        state.issues_etag = None;
    } else {
        state.issues_next_url = None;
        state.issues_pending_since = None;
        state.issues_since = max_issue_updated;
        state.issues_etag = if state.issues_since == prev_since && prev_next_url.is_none() {
            new_etag
        } else {
            None
        };
    }
    state.backoff_until_ms = None;
    state.last_poll_ms = Some(now_ms);
    state.last_error = None;
    if save_repo_sync_state_blocking(store, caller, &cfg.slug, &state).await? {
        report.store_writes += 1;
    }

    Ok(report)
}

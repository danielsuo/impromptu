//! Self-contained GitHub REST + Store `github_issue` helpers for `GithubSource` (L2 DAG-pure:
//! keeps `impromptu_flywheel` decoupled from sibling L2 crate `impromptu_github`).

use crate::config::FlywheelSourceConfig;
use impromptu_core::redact::redact_secrets;
use impromptu_store::backend::{normalize_tags, validate_id};
use impromptu_store::{Caller, NodePutReq, NodeQuery, Store, epoch_now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

const KIND_GITHUB_ISSUE: &str = "github_issue";
const KIND_GITHUB_SYNC_STATE: &str = "github_sync_state";
const KIND_GITHUB_COMMENT_IDEM: &str = "github_comment_idem";
const KEY_MARKER_PREFIX: &str = "<!-- impromptu:key=";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepoSlug {
    pub owner: String,
    pub repo: String,
}

impl RepoSlug {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let (owner, repo) = trimmed
            .split_once('/')
            .ok_or_else(|| format!("invalid GitHub repo '{trimmed}': expected 'owner/repo'"))?;
        let valid_seg = |s: &str| {
            !s.is_empty()
                && !s.contains("..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        if !valid_seg(owner) || !valid_seg(repo) {
            return Err(format!("invalid GitHub repo '{trimmed}': expected 'owner/repo'"));
        }
        Ok(Self { owner: owner.to_string(), repo: repo.to_string() })
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    pub fn owner_lc(&self) -> String {
        self.owner.to_ascii_lowercase()
    }

    pub fn repo_lc(&self) -> String {
        self.repo.to_ascii_lowercase()
    }
}

pub(crate) fn sanitize_inline_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn is_ref_boundary_before(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let b = bytes[idx - 1];
    !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

fn is_internal_tracker_prefix(bytes: &[u8], pos: usize) -> Option<&'static str> {
    let rest = &bytes[pos..];
    for (url_pfx, label) in [
        (&b"http://cl/"[..], "internal change URL"),
        (&b"https://cl/"[..], "internal change URL"),
        (&b"http://b/"[..], "internal issue URL"),
        (&b"https://b/"[..], "internal issue URL"),
    ] {
        if rest.starts_with(url_pfx)
            && is_ref_boundary_before(bytes, pos)
            && rest.get(url_pfx.len()).is_some_and(u8::is_ascii_digit)
        {
            return Some(label);
        }
    }
    for (go_pfx, label) in [
        (&b"http://go/"[..], "internal shortlink"),
        (&b"https://go/"[..], "internal shortlink"),
    ] {
        if rest.starts_with(go_pfx)
            && is_ref_boundary_before(bytes, pos)
            && rest
                .get(go_pfx.len())
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        {
            return Some(label);
        }
    }
    for (short_pfx, label) in [
        (&b"cl/"[..], "internal change ref"),
        (&b"b/"[..], "internal issue ref"),
    ] {
        if rest.starts_with(short_pfx) && is_ref_boundary_before(bytes, pos) {
            let after = &rest[short_pfx.len()..];
            let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits >= 1
                && after
                    .get(digits)
                    .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
            {
                return Some(label);
            }
        }
    }
    None
}

fn find_private_ipv4(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let before_ok = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'.');
        let mut j = i;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
            j += 1;
        }
        let after_ok = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
        if before_ok && after_ok {
            let cand = &text[i..j];
            if let Ok(v4) = cand.parse::<Ipv4Addr>() {
                let [a, b, _, _] = v4.octets();
                if a == 10
                    || a == 127
                    || (a == 169 && b == 254)
                    || (a == 172 && (16..=31).contains(&b))
                    || (a == 192 && b == 168)
                    || (a == 100 && (64..=127).contains(&b))
                {
                    return Some(cand.to_string());
                }
            }
        }
        i = j + 1;
    }
    None
}

fn find_private_ipv6(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        if !(ch.is_ascii_hexdigit() || ch == b':') {
            i += 1;
            continue;
        }
        let before_ok = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b':');
        let mut j = i;
        while j < bytes.len() && (bytes[j].is_ascii_hexdigit() || bytes[j] == b':' || bytes[j] == b'.') {
            j += 1;
        }
        let after_ok = j == bytes.len() || (!bytes[j].is_ascii_alphanumeric() && bytes[j] != b':');
        let cand = text[i..j].trim_end_matches('.');
        if before_ok && after_ok && cand.contains(':') {
            if let Ok(v6) = cand.parse::<Ipv6Addr>() {
                let seg0 = v6.segments()[0];
                if v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80 {
                    return Some(cand.to_string());
                }
            }
        }
        i = j + 1;
    }
    None
}

pub(crate) fn check_public_safe(text: &str, cfg: &FlywheelSourceConfig) -> Result<(), String> {
    if !cfg.public_safe || text.is_empty() {
        return Ok(());
    }
    if redact_secrets(text) != text {
        return Err("[E_PUBLIC_SAFE_SECRET] outbound payload contains credential/token".into());
    }
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for idx in 0..bytes.len() {
        if let Some(label) = is_internal_tracker_prefix(bytes, idx) {
            return Err(format!("[E_PUBLIC_SAFE_INTERNAL_REF] outbound payload contains {label}"));
        }
    }
    let host_suffixes = [
        ".corp.example.com".to_string(),
        ".corp".to_string(),
        ".internal".to_string(),
        ".local".to_string(),
    ];
    for suffix in host_suffixes
        .iter()
        .map(String::as_str)
        .chain(cfg.blocked_hosts.iter().map(String::as_str))
    {
        let sfx_lc = suffix.to_ascii_lowercase();
        if sfx_lc.is_empty() {
            continue;
        }
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(&sfx_lc) {
            let start = search_from + rel;
            let end = start + sfx_lc.len();
            let before_ok = sfx_lc.starts_with('.')
                || match start.checked_sub(1).and_then(|k| bytes.get(k)) {
                    None => true,
                    Some(b) => *b == b'.' || (!b.is_ascii_alphanumeric() && *b != b'-' && *b != b'_'),
                };
            let after_ok = match bytes.get(end) {
                None => true,
                Some(b) => !b.is_ascii_alphanumeric() && *b != b'-' && *b != b'_',
            };
            if before_ok && after_ok {
                return Err(format!(
                    "[E_PUBLIC_SAFE_INTERNAL_HOST] outbound payload references '{sfx_lc}'"
                ));
            }
            search_from = end;
        }
    }
    let path_markers = [
        "/src/cloud/".to_string(),
        "/src/files/".to_string(),
        "/src/head/".to_string(),
        "/depot/".to_string(),
        ["//", "depot/"].concat(),
        ["//", "experimental/"].concat(),
        ["//", "third_party/"].concat(),
        ["//", "prototypes/"].concat(),
        "/usr/local/corp/".to_string(),
    ];
    for marker in path_markers
        .iter()
        .map(String::as_str)
        .chain(cfg.blocked_patterns.iter().map(String::as_str))
    {
        let m_lc = marker.to_ascii_lowercase();
        if !m_lc.is_empty() && lower.contains(&m_lc) {
            return Err(format!(
                "[E_PUBLIC_SAFE_INTERNAL_PATH] outbound payload contains restricted marker '{m_lc}'"
            ));
        }
    }
    if let Some(ip) = find_private_ipv4(text) {
        return Err(format!("[E_PUBLIC_SAFE_PRIVATE_IP] outbound payload contains IPv4 '{ip}'"));
    }
    if let Some(ip) = find_private_ipv6(text) {
        return Err(format!("[E_PUBLIC_SAFE_PRIVATE_IP] outbound payload contains IPv6 '{ip}'"));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn sanitize_tag_value(prefix: &str, raw: &str) -> Option<String> {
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
        if out.len() + mapped.len_utf8() > 64 {
            break;
        }
        out.push(mapped);
    }
    let trimmed = out.trim_matches('-').trim_matches(':');
    (!trimmed.is_empty()).then(|| format!("{prefix}{trimmed}"))
}

pub(crate) fn query_store_issues(
    store: &Store,
    slug: &RepoSlug,
    state: Option<&str>,
    labels: &[String],
    limit: usize,
) -> Result<Vec<Value>, String> {
    let mut filter_tags = vec![
        KIND_GITHUB_ISSUE.to_string(),
        format!("repo:{}/{}", slug.owner_lc(), slug.repo_lc()),
    ];
    if let Some(st) = state.filter(|st| !st.eq_ignore_ascii_case("all")) {
        filter_tags.push(format!("state:{}", st.to_ascii_lowercase()));
    }
    for l in labels {
        if let Some(tag) = sanitize_tag_value("label:", l) {
            filter_tags.push(tag);
        }
    }
    let nodes = store.node_query(NodeQuery {
        owner: None,
        tags: filter_tags,
        any_tags: Vec::new(),
        exclude_tags: Vec::new(),
        limit: Some(limit.clamp(1, 500)),
    })?;
    Ok(nodes.into_iter().map(|n| n.body).collect())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SyncCursorState {
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    last_poll_ms: Option<i64>,
    #[serde(default)]
    backoff_until_ms: Option<i64>,
}

fn upsert_node(
    store: &Store,
    caller: &Caller,
    id: String,
    tags: Vec<String>,
    body: Value,
) -> Result<(), String> {
    let existing = store.node_get(&id)?;
    let expected_version = existing.as_ref().map(|n| n.version);
    store.node_put(caller, NodePutReq { id: Some(id), tags, body, expected_version })?;
    Ok(())
}

fn cursor_node_id(slug: &RepoSlug, is_prs: bool) -> String {
    let kind = if is_prs { "prs" } else { "issues" };
    format!("gh:cursor:{}:{}:{kind}", slug.owner_lc(), slug.repo_lc())
}

fn issue_node_id(slug: &RepoSlug, issue_number: u64) -> String {
    format!("gh:issue:{}:{}:{}", slug.owner_lc(), slug.repo_lc(), issue_number)
}

fn idem_node_id(slug: &RepoSlug, issue_number: u64, key: &str) -> String {
    let hex = sha256_hex(key.as_bytes());
    format!(
        "gh:idem:{}:{}:{}:{}",
        slug.owner_lc(),
        slug.repo_lc(),
        issue_number,
        &hex[..16]
    )
}

fn resolve_token(cfg: &FlywheelSourceConfig) -> Result<Option<String>, String> {
    if let Some(path) = cfg.github_token_file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("read github_token_file '{path}': {e}"))?;
        let tok = raw.trim().to_string();
        if !tok.is_empty() {
            return Ok(Some(tok));
        }
    }
    let env_name = cfg.github_token_env.as_deref().unwrap_or("GITHUB_TOKEN").trim();
    if !env_name.is_empty() {
        if let Ok(val) = std::env::var(env_name) {
            let tok = val.trim().to_string();
            if !tok.is_empty() {
                return Ok(Some(tok));
            }
        }
    }
    Ok(None)
}

fn api_base(cfg: &FlywheelSourceConfig) -> String {
    cfg.github_api_base
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.github.com")
        .trim_end_matches('/')
        .to_string()
}

fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("impromptu-flywheel/1.0")
        .build()
        .map_err(|e| format!("build github http client: {e}"))
}

fn apply_headers(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    let req = req
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    match token {
        Some(t) => req.bearer_auth(t),
        None => req,
    }
}

#[derive(Deserialize)]
struct ApiUser {
    login: String,
}

#[derive(Deserialize)]
struct ApiLabel {
    name: String,
}

#[derive(Deserialize)]
struct ApiIssue {
    id: u64,
    number: u64,
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    state_reason: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    comments: u64,
    #[serde(default)]
    author_association: String,
    user: ApiUser,
    #[serde(default)]
    labels: Vec<ApiLabel>,
    #[serde(default)]
    pull_request: Option<Value>,
}

#[derive(Deserialize)]
struct ApiPullHead {
    sha: String,
    #[serde(rename = "ref")]
    git_ref: String,
}

#[derive(Deserialize)]
struct ApiPullBase {
    #[serde(rename = "ref")]
    git_ref: String,
}

#[derive(Deserialize)]
struct ApiPullDetail {
    head: ApiPullHead,
    base: ApiPullBase,
}

#[derive(Deserialize)]
struct ApiComment {
    id: u64,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    updated_at: String,
}

fn upsert_issue_node(
    store: &Store,
    caller: &Caller,
    slug: &RepoSlug,
    issue: &ApiIssue,
    pr_detail: Option<&ApiPullDetail>,
) -> Result<(), String> {
    let id = issue_node_id(slug, issue.number);
    validate_id("github issue node id", &id)?;
    let is_pr = issue.pull_request.is_some();
    let label_names: Vec<String> = issue.labels.iter().map(|l| l.name.clone()).collect();
    let mut raw_tags = vec![
        KIND_GITHUB_ISSUE.to_string(),
        "github".to_string(),
        if is_pr { "kind:pr" } else { "kind:issue" }.to_string(),
        format!("repo:{}/{}", slug.owner_lc(), slug.repo_lc()),
        format!("state:{}", issue.state.to_ascii_lowercase()),
    ];
    if let Some(t) = sanitize_tag_value("author:", &issue.user.login) {
        raw_tags.push(t);
    }
    for l in &label_names {
        if let Some(t) = sanitize_tag_value("label:", l) {
            raw_tags.push(t);
        }
    }
    let tags = normalize_tags(raw_tags)?;
    let body = json!({
        "owner": slug.owner,
        "repo": slug.repo,
        "full_repo": slug.full_name(),
        "issue_number": issue.number,
        "github_id": issue.id,
        "is_pull_request": is_pr,
        "head_sha": pr_detail.map(|p| p.head.sha.clone()),
        "head_ref": pr_detail.map(|p| p.head.git_ref.clone()),
        "base_ref": pr_detail.map(|p| p.base.git_ref.clone()),
        "state": issue.state,
        "state_reason": issue.state_reason,
        "title": sanitize_inline_title(&issue.title),
        "body": issue.body.as_deref().unwrap_or(""),
        "labels": label_names,
        "author": issue.user.login,
        "author_association": issue.author_association,
        "html_url": issue.html_url,
        "created_at": issue.created_at,
        "updated_at": issue.updated_at,
        "comments_count": issue.comments,
    });
    upsert_node(store, caller, id, tags, body)?;
    Ok(())
}

pub(crate) async fn sync_issues_to_store(
    store: &Store,
    caller: &Caller,
    cfg: &FlywheelSourceConfig,
    slug: &RepoSlug,
    is_prs: bool,
) -> Result<(), String> {
    let cursor_id = cursor_node_id(slug, is_prs);
    let mut cursor: SyncCursorState = store
        .node_get(&cursor_id)?
        .filter(|n| !n.deleted)
        .and_then(|n| serde_json::from_value(n.body).ok())
        .unwrap_or_default();
    let now_ms = epoch_now_ms();
    if cursor.backoff_until_ms.is_some_and(|u| now_ms < u) {
        return Ok(());
    }

    let token = resolve_token(cfg)?;
    if token.is_none() && cfg.allow_unauthenticated_read != Some(true) {
        return Err(format!(
            "missing GitHub token for {} (set token_env/token_file or allow_unauthenticated_read = true)",
            slug.full_name()
        ));
    }
    let client = build_client()?;
    let base = api_base(cfg);
    let state = cfg.state.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("open");
    let mut url = format!(
        "{base}/repos/{}/{}/issues?state={state}&per_page=100",
        slug.owner, slug.repo
    );
    if !cfg.labels.is_empty() {
        url.push_str(&format!("&labels={}", cfg.labels.join(",")));
    }
    let mut req = apply_headers(client.get(&url), token.as_deref());
    if let Some(ref etag) = cursor.etag {
        req = req.header("If-None-Match", etag);
    }
    let resp = req.send().await.map_err(|e| format!("github issues poll failed: {e}"))?;
    if resp.status().as_u16() == 304 {
        cursor.last_poll_ms = Some(epoch_now_ms());
        save_cursor(store, caller, &cursor_id, &cursor)?;
        return Ok(());
    }
    if resp.status().as_u16() == 403 || resp.status().as_u16() == 429 {
        cursor.backoff_until_ms = Some(epoch_now_ms().saturating_add(60_000));
        save_cursor(store, caller, &cursor_id, &cursor)?;
        return Err(format!("github poll rate-limited ({})", resp.status()));
    }
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("github poll HTTP {status}: {text}"));
    }
    let new_etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let items: Vec<ApiIssue> = resp.json().await.map_err(|e| format!("decode issues JSON: {e}"))?;
    for issue in &items {
        let item_is_pr = issue.pull_request.is_some();
        if item_is_pr != is_prs {
            continue;
        }
        let pr_detail = if item_is_pr {
            let pr_url = format!("{base}/repos/{}/{}/pulls/{}", slug.owner, slug.repo, issue.number);
            let pr_resp = apply_headers(client.get(&pr_url), token.as_deref())
                .send()
                .await
                .map_err(|e| format!("github PR detail fetch failed: {e}"))?;
            if pr_resp.status().is_success() {
                Some(pr_resp.json::<ApiPullDetail>().await.map_err(|e| format!("decode PR JSON: {e}"))?)
            } else {
                None
            }
        } else {
            None
        };
        upsert_issue_node(store, caller, slug, issue, pr_detail.as_ref())?;
    }
    cursor.etag = new_etag.or(cursor.etag);
    cursor.last_poll_ms = Some(epoch_now_ms());
    cursor.backoff_until_ms = None;
    save_cursor(store, caller, &cursor_id, &cursor)?;
    Ok(())
}

fn save_cursor(
    store: &Store,
    caller: &Caller,
    id: &str,
    cursor: &SyncCursorState,
) -> Result<(), String> {
    let val = serde_json::to_value(cursor).map_err(|e| e.to_string())?;
    upsert_node(
        store,
        caller,
        id.to_string(),
        vec![KIND_GITHUB_SYNC_STATE.to_string(), "github".to_string()],
        val,
    )?;
    Ok(())
}

pub(crate) async fn upsert_issue_comment(
    store: &Store,
    caller: &Caller,
    cfg: &FlywheelSourceConfig,
    slug: &RepoSlug,
    issue_number: u64,
    body: &str,
    idempotency_key: &str,
) -> Result<(), String> {
    let trimmed_key = idempotency_key.trim();
    if trimmed_key.is_empty()
        || trimmed_key.contains("-->")
        || trimmed_key.contains("<!--")
        || trimmed_key.chars().any(char::is_control)
    {
        return Err("invalid idempotency_key for GitHub comment".into());
    }
    let marker = format!("{KEY_MARKER_PREFIX}{trimmed_key} -->");
    let final_body = if body.contains(&marker) {
        body.to_string()
    } else {
        format!("{}\n\n{}", body.trim_end(), marker)
    };
    check_public_safe(&final_body, cfg)
        .map_err(|v| format!("public_safe blocked outbound comment: {v}"))?;

    let token = resolve_token(cfg)?.ok_or_else(|| {
        format!("missing GitHub token for outbound comment on {}", slug.full_name())
    })?;
    let client = build_client()?;
    let base = api_base(cfg);
    let idem_id = idem_node_id(slug, issue_number, trimmed_key);
    let mut cached_cid: Option<u64> = store
        .node_get(&idem_id)?
        .filter(|n| !n.deleted)
        .and_then(|n| n.body.get("comment_id").and_then(Value::as_u64));

    if cached_cid.is_none() {
        let list_url = format!(
            "{base}/repos/{}/{}/issues/{issue_number}/comments?per_page=100",
            slug.owner, slug.repo
        );
        let resp = apply_headers(client.get(&list_url), Some(&token))
            .send()
            .await
            .map_err(|e| format!("list GitHub comments failed: {e}"))?;
        if resp.status().is_success() {
            if let Ok(comments) = resp.json::<Vec<ApiComment>>().await {
                cached_cid = comments
                    .into_iter()
                    .find(|c| c.body.as_deref().unwrap_or("").contains(&marker))
                    .map(|c| c.id);
            }
        }
    }

    let comment: ApiComment = if let Some(cid) = cached_cid {
        let patch_url = format!("{base}/repos/{}/{}/issues/comments/{cid}", slug.owner, slug.repo);
        let resp = apply_headers(client.patch(&patch_url), Some(&token))
            .json(&json!({ "body": final_body }))
            .send()
            .await
            .map_err(|e| format!("patch GitHub comment failed: {e}"))?;
        if resp.status().as_u16() == 404 || resp.status().as_u16() == 403 {
            post_comment(&client, &base, slug, &token, issue_number, &final_body).await?
        } else if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("patch GitHub comment HTTP {st}: {txt}"));
        } else {
            resp.json().await.map_err(|e| format!("decode comment JSON: {e}"))?
        }
    } else {
        post_comment(&client, &base, slug, &token, issue_number, &final_body).await?
    };

    upsert_node(
        store,
        caller,
        idem_id,
        vec![KIND_GITHUB_COMMENT_IDEM.to_string(), "github".to_string()],
        json!({
            "owner": slug.owner,
            "repo": slug.repo,
            "issue_number": issue_number,
            "idempotency_key": trimmed_key,
            "comment_id": comment.id,
            "html_url": comment.html_url,
            "updated_at": comment.updated_at,
        }),
    )?;
    Ok(())
}

async fn post_comment(
    client: &reqwest::Client,
    base: &str,
    slug: &RepoSlug,
    token: &str,
    issue_number: u64,
    body: &str,
) -> Result<ApiComment, String> {
    let url = format!("{base}/repos/{}/{}/issues/{issue_number}/comments", slug.owner, slug.repo);
    let resp = apply_headers(client.post(&url), Some(token))
        .json(&json!({ "body": body }))
        .send()
        .await
        .map_err(|e| format!("post GitHub comment failed: {e}"))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("post GitHub comment HTTP {st}: {txt}"));
    }
    resp.json().await.map_err(|e| format!("decode posted comment JSON: {e}"))
}

pub(crate) async fn close_issue(
    store: &Store,
    caller: &Caller,
    cfg: &FlywheelSourceConfig,
    slug: &RepoSlug,
    issue_number: u64,
) -> Result<(), String> {
    let token = resolve_token(cfg)?.ok_or_else(|| {
        format!("missing GitHub token for issue close on {}", slug.full_name())
    })?;
    let client = build_client()?;
    let base = api_base(cfg);
    let url = format!("{base}/repos/{}/{}/issues/{issue_number}", slug.owner, slug.repo);
    let resp = apply_headers(client.patch(&url), Some(&token))
        .json(&json!({ "state": "closed", "state_reason": "completed" }))
        .send()
        .await
        .map_err(|e| format!("close GitHub issue failed: {e}"))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("close GitHub issue HTTP {st}: {txt}"));
    }
    if let Ok(issue) = resp.json::<ApiIssue>().await {
        let _ = upsert_issue_node(store, caller, slug, &issue, None);
    }
    Ok(())
}

#[derive(Deserialize)]
struct ApiCommitResp {
    sha: String,
    html_url: String,
}

#[derive(Deserialize)]
struct ApiRepoResp {
    default_branch: String,
}

#[derive(Deserialize)]
struct ApiCompareResp {
    status: String,
}

pub(crate) struct LandedCommitInfo {
    pub sha: String,
    pub html_url: String,
}

pub(crate) async fn check_commit_landed(
    cfg: &FlywheelSourceConfig,
    slug: &RepoSlug,
    sha: &str,
) -> Result<Option<LandedCommitInfo>, String> {
    let token = resolve_token(cfg)?;
    if token.is_none() && cfg.allow_unauthenticated_read != Some(true) {
        return Err(format!(
            "missing GitHub token for {} (set token_env/token_file or allow_unauthenticated_read = true)",
            slug.full_name()
        ));
    }
    let client = build_client()?;
    let base = api_base(cfg);
    let commit_url = format!("{base}/repos/{}/{}/commits/{sha}", slug.owner, slug.repo);
    let c_resp = apply_headers(client.get(&commit_url), token.as_deref())
        .send()
        .await
        .map_err(|e| format!("github commit lookup failed: {e}"))?;
    if !c_resp.status().is_success() {
        return Ok(None);
    }
    let commit: ApiCommitResp = c_resp.json().await.map_err(|e| format!("decode commit JSON: {e}"))?;

    let repo_url = format!("{base}/repos/{}/{}", slug.owner, slug.repo);
    let r_resp = apply_headers(client.get(&repo_url), token.as_deref())
        .send()
        .await
        .map_err(|e| format!("github repo lookup failed: {e}"))?;
    if !r_resp.status().is_success() {
        return Ok(None);
    }
    let repo_info: ApiRepoResp = r_resp.json().await.map_err(|e| format!("decode repo JSON: {e}"))?;

    let cmp_url = format!(
        "{base}/repos/{}/{}/compare/{}...{}",
        slug.owner, slug.repo, repo_info.default_branch, commit.sha
    );
    let cmp_resp = apply_headers(client.get(&cmp_url), token.as_deref())
        .send()
        .await
        .map_err(|e| format!("github compare lookup failed: {e}"))?;
    if !cmp_resp.status().is_success() {
        return Ok(None);
    }
    let cmp: ApiCompareResp = cmp_resp.json().await.map_err(|e| format!("decode compare JSON: {e}"))?;
    if matches!(cmp.status.as_str(), "identical" | "behind") {
        Ok(Some(LandedCommitInfo { sha: commit.sha, html_url: commit.html_url }))
    } else {
        Ok(None)
    }
}

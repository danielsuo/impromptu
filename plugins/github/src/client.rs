//! Typed GitHub REST API v3 client over `reqwest` with ETag caching, `Link`
//! pagination, rate-limit header parsing, and git trailer extraction.

use crate::config::{IssueStateFilter, RepoSlug, SecretToken};
use impromptu_core::redact::redact_secrets;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, ETAG, HeaderMap, HeaderValue, IF_NONE_MATCH, LINK, RETRY_AFTER,
    USER_AGENT,
};
use reqwest::{Client, Method, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API_VERSION_HEADER: &str = "X-GitHub-Api-Version";
const API_VERSION_VALUE: &str = "2022-11-28";
const USER_AGENT_VALUE: &str = "impromptu-github/0.1.0";
const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 30;
const DEFAULT_RATE_LIMIT_FALLBACK_SECS: u64 = 60;
const MAX_RATE_LIMIT_BACKOFF_SECS: u64 = 3_600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubUser {
    pub login: String,
    #[serde(default)]
    pub html_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubLabel {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubPullRef {
    #[serde(default)]
    pub sha: String,
    #[serde(default, rename = "ref")]
    pub ref_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubPullRequest {
    pub number: u64,
    pub state: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    pub user: GithubUser,
    #[serde(default)]
    pub author_association: String,
    #[serde(default)]
    pub labels: Vec<GithubLabel>,
    #[serde(default)]
    pub comments: u64,
    pub html_url: String,
    pub created_at: String,
    pub updated_at: String,
    pub head: GithubPullRef,
    pub base: GithubPullRef,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub merged_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubIssue {
    #[serde(default)]
    pub id: u64,
    pub number: u64,
    pub state: String,
    #[serde(default)]
    pub state_reason: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    pub user: GithubUser,
    #[serde(default)]
    pub author_association: String,
    #[serde(default)]
    pub labels: Vec<GithubLabel>,
    #[serde(default)]
    pub comments: u64,
    pub html_url: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub pull_request: Option<Value>,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub head_ref: Option<String>,
    #[serde(default)]
    pub base_ref: Option<String>,
}

impl GithubIssue {
    pub fn is_pull_request(&self) -> bool {
        self.pull_request.is_some() || self.head_sha.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubComment {
    pub id: u64,
    #[serde(default)]
    pub body: Option<String>,
    pub user: GithubUser,
    #[serde(default)]
    pub author_association: String,
    pub html_url: String,
    pub created_at: String,
    pub updated_at: String,
}

pub const MAX_PREVIEW_TEXT_BYTES: usize = 65_536;

pub fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_string()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubRepoMeta {
    #[serde(default)]
    pub full_name: String,
    pub default_branch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubLicenseRaw {
    #[serde(default)]
    pub spdx_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubRepoDetail {
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub license: Option<GithubLicenseRaw>,
    #[serde(default)]
    pub stargazers_count: u64,
    #[serde(default)]
    pub default_branch: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub pushed_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubReleaseRaw {
    #[serde(default)]
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubSearchReposResp {
    #[serde(default)]
    pub items: Vec<GithubRepoDetail>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewFetchOutcome<T> {
    NotModified,
    Ok { data: T, etag: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCommitDetail {
    pub sha: String,
    pub html_url: String,
    pub message: String,
    pub author_login: Option<String>,
    pub author_name: Option<String>,
    pub committed_at: Option<String>,
    pub trailers: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCompareResp {
    pub status: String,
    #[serde(default)]
    pub ahead_by: u64,
    #[serde(default)]
    pub behind_by: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PollListOutcome<T> {
    NotModified,
    Items {
        items: Vec<T>,
        etag: Option<String>,
        truncated: bool,
        next_url: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GithubApiError {
    RateLimited {
        status: u16,
        retry_after_secs: u64,
        reset_epoch_ms: Option<u64>,
        message: String,
    },
    Http {
        status: u16,
        message: String,
    },
    Transport(String),
    Decode(String),
}

impl std::fmt::Display for GithubApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RateLimited {
                status,
                retry_after_secs,
                message,
                ..
            } => write!(
                f,
                "GitHub API rate limited (HTTP {status}, retry in {retry_after_secs}s): {message}"
            ),
            Self::Http { status, message } => {
                write!(f, "GitHub API error (HTTP {status}): {message}")
            }
            Self::Transport(msg) => write!(f, "GitHub API transport error: {msg}"),
            Self::Decode(msg) => write!(f, "GitHub API decode error: {msg}"),
        }
    }
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct GithubClient {
    http: Client,
}

impl Default for GithubClient {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ListIssuesParams<'a> {
    pub state: IssueStateFilter,
    pub labels: &'a [String],
    pub since: Option<&'a str>,
    pub etag: Option<&'a str>,
    pub page_url: Option<&'a str>,
    pub include_pull_requests: bool,
    pub max_pages: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct ListCommentsParams<'a> {
    pub issue_number: u64,
    pub since: Option<&'a str>,
    pub etag: Option<&'a str>,
    pub page_url: Option<&'a str>,
    pub max_pages: usize,
}

impl GithubClient {
    pub fn new() -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { http }
    }

    fn build_headers(
        &self,
        token: Option<&SecretToken>,
        etag: Option<&str>,
    ) -> Result<HeaderMap, GithubApiError> {
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            API_VERSION_HEADER,
            HeaderValue::from_static(API_VERSION_VALUE),
        );
        if let Some(tok) = token {
            let val = HeaderValue::from_str(&format!("Bearer {}", tok.expose())).map_err(|_| {
                GithubApiError::Transport("invalid characters in GitHub token".to_string())
            })?;
            headers.insert(AUTHORIZATION, val);
        }
        if let Some(tag) = etag.map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(val) = HeaderValue::from_str(tag) {
                headers.insert(IF_NONE_MATCH, val);
            }
        }
        Ok(headers)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        token: Option<&SecretToken>,
        etag: Option<&str>,
        body: Option<Value>,
    ) -> Result<Response, GithubApiError> {
        let headers = self.build_headers(token, etag)?;
        let mut req = self.http.request(method, url).headers(headers);
        if let Some(json_body) = body {
            req = req.json(&json_body);
        }
        req.send()
            .await
            .map_err(|e| GithubApiError::Transport(redact_secrets(&e.to_string())))
    }

    async fn check_error(resp: Response) -> Result<Response, GithubApiError> {
        let status = resp.status();
        if status.is_success() || status == StatusCode::NOT_MODIFIED {
            return Ok(resp);
        }
        let headers = resp.headers().clone();
        let raw_text = resp.text().await.unwrap_or_default();
        let msg = extract_api_error_message(&raw_text);
        if let Some(rl) = parse_rate_limit(status, &headers, &msg, now_epoch_ms()) {
            return Err(rl);
        }
        Err(GithubApiError::Http {
            status: status.as_u16(),
            message: msg,
        })
    }

    fn base_url_with_segments(api_base: &str, segments: &[&str]) -> Result<Url, GithubApiError> {
        let mut url = Url::parse(api_base)
            .map_err(|e| GithubApiError::Transport(format!("invalid api_base: {e}")))?;
        {
            let mut segs = url.path_segments_mut().map_err(|_| {
                GithubApiError::Transport("api_base cannot be a base URL".to_string())
            })?;
            segs.pop_if_empty();
            for seg in segments {
                segs.push(seg);
            }
        }
        Ok(url)
    }

    fn validate_continuation_url(raw: &str, origin: &Url) -> Result<Url, GithubApiError> {
        let u = Url::parse(raw.trim())
            .map_err(|e| GithubApiError::Transport(format!("invalid continuation URL: {e}")))?;
        let same_origin = u.scheme() == origin.scheme()
            && u.host_str() == origin.host_str()
            && u.port_or_known_default() == origin.port_or_known_default();
        if !same_origin {
            return Err(GithubApiError::Transport(
                "continuation URL origin mismatch".to_string(),
            ));
        }
        Ok(u)
    }

    pub async fn get_authenticated_user(
        &self,
        api_base: &str,
        token: &SecretToken,
    ) -> Result<GithubUser, GithubApiError> {
        let url = Self::base_url_with_segments(api_base, &["user"])?;
        let resp =
            Self::check_error(self.send(Method::GET, url, Some(token), None, None).await?).await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode authenticated user: {e}")))
    }

    pub async fn list_issues(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        params: ListIssuesParams<'_>,
    ) -> Result<PollListOutcome<GithubIssue>, GithubApiError> {
        let origin = Url::parse(api_base)
            .map_err(|e| GithubApiError::Transport(format!("invalid api_base: {e}")))?;
        let resumed = params.page_url.map(str::trim).filter(|s| !s.is_empty());
        let initial_url = match resumed {
            Some(raw) => Self::validate_continuation_url(raw, &origin)?,
            None => {
                let mut url = Self::base_url_with_segments(
                    api_base,
                    &["repos", &slug.owner, &slug.repo, "issues"],
                )?;
                {
                    let mut qp = url.query_pairs_mut();
                    qp.append_pair("state", params.state.as_str());
                    qp.append_pair("sort", "updated");
                    qp.append_pair("direction", "asc");
                    qp.append_pair("per_page", "100");
                    if !params.labels.is_empty() {
                        qp.append_pair("labels", &params.labels.join(","));
                    }
                    if let Some(s) = params.since.map(str::trim).filter(|s| !s.is_empty()) {
                        qp.append_pair("since", s);
                    }
                }
                url
            }
        };

        let mut current_url = Some(initial_url);
        let mut page_idx = 0usize;
        let mut captured_etag = None;
        let mut out = Vec::new();
        let mut truncated = false;
        let mut pending_next_url = None;

        while let Some(next_url) = current_url.take() {
            if page_idx >= params.max_pages.max(1) {
                truncated = true;
                pending_next_url = Some(next_url.to_string());
                break;
            }
            let req_etag = if page_idx == 0 && resumed.is_none() {
                params.etag
            } else {
                None
            };
            let resp = Self::check_error(
                self.send(Method::GET, next_url, token, req_etag, None)
                    .await?,
            )
            .await?;

            if resp.status() == StatusCode::NOT_MODIFIED && page_idx == 0 && resumed.is_none() {
                return Ok(PollListOutcome::NotModified);
            }

            if page_idx == 0 && resumed.is_none() {
                captured_etag = resp
                    .headers()
                    .get(ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
            }
            let next_link = resp
                .headers()
                .get(LINK)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| parse_next_link(raw, &origin));

            let page_items: Vec<GithubIssue> = resp
                .json()
                .await
                .map_err(|e| GithubApiError::Decode(format!("decode issues list: {e}")))?;
            for item in page_items {
                if !params.include_pull_requests && item.pull_request.is_some() {
                    continue;
                }
                out.push(item);
            }
            page_idx += 1;
            current_url = next_link;
        }

        Ok(PollListOutcome::Items {
            items: out,
            etag: captured_etag,
            truncated,
            next_url: pending_next_url,
        })
    }

    pub async fn get_issue(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        issue_number: u64,
    ) -> Result<GithubIssue, GithubApiError> {
        let num = issue_number.to_string();
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "issues", &num],
        )?;
        let resp = Self::check_error(self.send(Method::GET, url, token, None, None).await?).await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode issue #{issue_number}: {e}")))
    }

    pub async fn get_pull_request(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        pr_number: u64,
    ) -> Result<GithubPullRequest, GithubApiError> {
        let num = pr_number.to_string();
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "pulls", &num],
        )?;
        let resp = Self::check_error(self.send(Method::GET, url, token, None, None).await?).await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode pull request #{pr_number}: {e}")))
    }

    pub async fn list_issue_comments(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        params: ListCommentsParams<'_>,
    ) -> Result<PollListOutcome<GithubComment>, GithubApiError> {
        let origin = Url::parse(api_base)
            .map_err(|e| GithubApiError::Transport(format!("invalid api_base: {e}")))?;
        let resumed = params.page_url.map(str::trim).filter(|s| !s.is_empty());
        let initial_url = match resumed {
            Some(raw) => Self::validate_continuation_url(raw, &origin)?,
            None => {
                let num = params.issue_number.to_string();
                let mut url = Self::base_url_with_segments(
                    api_base,
                    &["repos", &slug.owner, &slug.repo, "issues", &num, "comments"],
                )?;
                {
                    let mut qp = url.query_pairs_mut();
                    qp.append_pair("per_page", "100");
                    if let Some(s) = params.since.map(str::trim).filter(|s| !s.is_empty()) {
                        qp.append_pair("since", s);
                    }
                }
                url
            }
        };

        let mut current_url = Some(initial_url);
        let mut page_idx = 0usize;
        let mut captured_etag = None;
        let mut out = Vec::new();
        let mut truncated = false;
        let mut pending_next_url = None;

        while let Some(next_url) = current_url.take() {
            if page_idx >= params.max_pages.max(1) {
                truncated = true;
                pending_next_url = Some(next_url.to_string());
                break;
            }
            let req_etag = if page_idx == 0 && resumed.is_none() {
                params.etag
            } else {
                None
            };
            let resp = Self::check_error(
                self.send(Method::GET, next_url, token, req_etag, None)
                    .await?,
            )
            .await?;

            if resp.status() == StatusCode::NOT_MODIFIED && page_idx == 0 && resumed.is_none() {
                return Ok(PollListOutcome::NotModified);
            }
            if page_idx == 0 && resumed.is_none() {
                captured_etag = resp
                    .headers()
                    .get(ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
            }
            let next_link = resp
                .headers()
                .get(LINK)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| parse_next_link(raw, &origin));

            let page_items: Vec<GithubComment> = resp
                .json()
                .await
                .map_err(|e| GithubApiError::Decode(format!("decode comments list: {e}")))?;
            out.extend(page_items);
            page_idx += 1;
            current_url = next_link;
        }

        Ok(PollListOutcome::Items {
            items: out,
            etag: captured_etag,
            truncated,
            next_url: pending_next_url,
        })
    }

    pub async fn create_issue_comment(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: &SecretToken,
        issue_number: u64,
        body: &str,
    ) -> Result<GithubComment, GithubApiError> {
        let num = issue_number.to_string();
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "issues", &num, "comments"],
        )?;
        let resp = Self::check_error(
            self.send(
                Method::POST,
                url,
                Some(token),
                None,
                Some(json!({ "body": body })),
            )
            .await?,
        )
        .await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode created comment: {e}")))
    }

    pub async fn update_issue_comment(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: &SecretToken,
        comment_id: u64,
        body: &str,
    ) -> Result<GithubComment, GithubApiError> {
        let cid = comment_id.to_string();
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "issues", "comments", &cid],
        )?;
        let resp = Self::check_error(
            self.send(
                Method::PATCH,
                url,
                Some(token),
                None,
                Some(json!({ "body": body })),
            )
            .await?,
        )
        .await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode updated comment: {e}")))
    }

    pub async fn patch_issue(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: &SecretToken,
        issue_number: u64,
        patch_body: Value,
    ) -> Result<GithubIssue, GithubApiError> {
        let num = issue_number.to_string();
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "issues", &num],
        )?;
        let resp = Self::check_error(
            self.send(Method::PATCH, url, Some(token), None, Some(patch_body))
                .await?,
        )
        .await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode patched issue: {e}")))
    }

    pub async fn add_labels(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: &SecretToken,
        issue_number: u64,
        labels: &[String],
    ) -> Result<(), GithubApiError> {
        if labels.is_empty() {
            return Ok(());
        }
        let num = issue_number.to_string();
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "issues", &num, "labels"],
        )?;
        let _ = Self::check_error(
            self.send(
                Method::POST,
                url,
                Some(token),
                None,
                Some(json!({ "labels": labels })),
            )
            .await?,
        )
        .await?;
        Ok(())
    }

    pub async fn remove_label(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: &SecretToken,
        issue_number: u64,
        label: &str,
    ) -> Result<(), GithubApiError> {
        let num = issue_number.to_string();
        let url = Self::base_url_with_segments(
            api_base,
            &[
                "repos",
                &slug.owner,
                &slug.repo,
                "issues",
                &num,
                "labels",
                label,
            ],
        )?;
        match Self::check_error(
            self.send(Method::DELETE, url, Some(token), None, None)
                .await?,
        )
        .await
        {
            Ok(_) => Ok(()),
            // Deleting an absent label is idempotent.
            Err(GithubApiError::Http { status: 404, .. }) => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub async fn create_issue(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: &SecretToken,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<GithubIssue, GithubApiError> {
        let url =
            Self::base_url_with_segments(api_base, &["repos", &slug.owner, &slug.repo, "issues"])?;
        let mut payload = json!({
            "title": title,
            "body": body,
        });
        if !labels.is_empty() {
            payload["labels"] = json!(labels);
        }
        let resp = Self::check_error(
            self.send(Method::POST, url, Some(token), None, Some(payload))
                .await?,
        )
        .await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode created issue: {e}")))
    }

    pub async fn list_recent_issues_for_idem(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: &SecretToken,
        max_pages: usize,
    ) -> Result<Vec<GithubIssue>, GithubApiError> {
        let origin = Url::parse(api_base)
            .map_err(|e| GithubApiError::Transport(format!("invalid api_base: {e}")))?;
        let mut url =
            Self::base_url_with_segments(api_base, &["repos", &slug.owner, &slug.repo, "issues"])?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("state", "all");
            qp.append_pair("sort", "created");
            qp.append_pair("direction", "desc");
            qp.append_pair("per_page", "100");
        }
        let mut current_url = Some(url);
        let mut page_idx = 0usize;
        let mut out = Vec::new();
        while let Some(next_url) = current_url.take() {
            if page_idx >= max_pages.max(1) {
                break;
            }
            let resp = Self::check_error(
                self.send(Method::GET, next_url, Some(token), None, None)
                    .await?,
            )
            .await?;
            let next_link = resp
                .headers()
                .get(LINK)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| parse_next_link(raw, &origin));
            let page_items: Vec<GithubIssue> = resp
                .json()
                .await
                .map_err(|e| GithubApiError::Decode(format!("decode recent issues: {e}")))?;
            for item in page_items {
                if item.pull_request.is_some() {
                    continue;
                }
                out.push(item);
            }
            page_idx += 1;
            current_url = next_link;
        }
        Ok(out)
    }

    pub async fn get_repo(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
    ) -> Result<GithubRepoMeta, GithubApiError> {
        let url = Self::base_url_with_segments(api_base, &["repos", &slug.owner, &slug.repo])?;
        let resp = Self::check_error(self.send(Method::GET, url, token, None, None).await?).await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode repo metadata: {e}")))
    }

    pub async fn get_repo_detail(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        etag: Option<&str>,
    ) -> Result<PreviewFetchOutcome<GithubRepoDetail>, GithubApiError> {
        let url = Self::base_url_with_segments(api_base, &["repos", &slug.owner, &slug.repo])?;
        let resp = Self::check_error(self.send(Method::GET, url, token, etag, None).await?).await?;
        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(PreviewFetchOutcome::NotModified);
        }
        let resp_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let data: GithubRepoDetail = resp
            .json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode repo detail: {e}")))?;
        Ok(PreviewFetchOutcome::Ok {
            data,
            etag: resp_etag,
        })
    }

    pub async fn get_repo_readme_raw(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
    ) -> Result<Option<String>, GithubApiError> {
        let url =
            Self::base_url_with_segments(api_base, &["repos", &slug.owner, &slug.repo, "readme"])?;
        let mut headers = self.build_headers(token, None)?;
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github.raw+json"),
        );
        let resp = self
            .http
            .request(Method::GET, url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| GithubApiError::Transport(redact_secrets(&e.to_string())))?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let mut resp = Self::check_error(resp).await?;
        let mut buf = Vec::with_capacity(MAX_PREVIEW_TEXT_BYTES.min(8_192));
        let mut hit_limit = false;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| GithubApiError::Decode(format!("read repo readme: {e}")))?
        {
            if chunk.is_empty() {
                continue;
            }
            let remaining = MAX_PREVIEW_TEXT_BYTES.saturating_sub(buf.len());
            if remaining == 0 {
                hit_limit = true;
                break;
            }
            if chunk.len() > remaining {
                buf.extend_from_slice(&chunk[..remaining]);
                hit_limit = true;
                break;
            }
            buf.extend_from_slice(&chunk);
            if buf.len() == MAX_PREVIEW_TEXT_BYTES {
                // Stop reading without pulling the rest of a giant body into memory.
                hit_limit = true;
                break;
            }
        }
        drop(resp);

        let valid_len = match std::str::from_utf8(&buf) {
            Ok(_) => buf.len(),
            Err(e) if hit_limit && e.error_len().is_none() => e.valid_up_to(),
            Err(e) => {
                return Err(GithubApiError::Decode(format!("decode repo readme: {e}")));
            }
        };
        buf.truncate(valid_len);
        let text = String::from_utf8(buf)
            .map_err(|e| GithubApiError::Decode(format!("decode repo readme: {e}")))?;
        Ok(Some(text))
    }

    pub async fn list_repo_releases(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        etag: Option<&str>,
        limit: usize,
    ) -> Result<PreviewFetchOutcome<Vec<GithubReleaseRaw>>, GithubApiError> {
        let mut url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "releases"],
        )?;
        let per_page = limit.clamp(1, 25).to_string();
        url.query_pairs_mut().append_pair("per_page", &per_page);
        let resp = Self::check_error(self.send(Method::GET, url, token, etag, None).await?).await?;
        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(PreviewFetchOutcome::NotModified);
        }
        let resp_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let data: Vec<GithubReleaseRaw> = resp
            .json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode repo releases: {e}")))?;
        Ok(PreviewFetchOutcome::Ok {
            data,
            etag: resp_etag,
        })
    }

    pub async fn search_repositories(
        &self,
        api_base: &str,
        token: Option<&SecretToken>,
        query: &str,
        etag: Option<&str>,
        limit: usize,
    ) -> Result<PreviewFetchOutcome<Vec<GithubRepoDetail>>, GithubApiError> {
        let mut url = Self::base_url_with_segments(api_base, &["search", "repositories"])?;
        let per_page = limit.clamp(1, 25).to_string();
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("q", query);
            qp.append_pair("sort", "stars");
            qp.append_pair("order", "desc");
            qp.append_pair("per_page", &per_page);
        }
        let resp = Self::check_error(self.send(Method::GET, url, token, etag, None).await?).await?;
        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(PreviewFetchOutcome::NotModified);
        }
        let resp_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let parsed: GithubSearchReposResp = resp
            .json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode repository search: {e}")))?;
        Ok(PreviewFetchOutcome::Ok {
            data: parsed.items,
            etag: resp_etag,
        })
    }

    pub async fn get_commit(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        sha_or_ref: &str,
    ) -> Result<GithubCommitDetail, GithubApiError> {
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "commits", sha_or_ref],
        )?;
        let resp = Self::check_error(self.send(Method::GET, url, token, None, None).await?).await?;
        let raw: Value = resp
            .json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode commit: {e}")))?;
        let sha = raw
            .get("sha")
            .and_then(Value::as_str)
            .ok_or_else(|| GithubApiError::Decode("commit missing sha".to_string()))?
            .to_string();
        let html_url = raw
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let message = raw
            .pointer("/commit/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let author_login = raw
            .pointer("/author/login")
            .and_then(Value::as_str)
            .map(str::to_string);
        let author_name = raw
            .pointer("/commit/author/name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let committed_at = raw
            .pointer("/commit/author/date")
            .or_else(|| raw.pointer("/commit/committer/date"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let trailers = parse_git_trailers(&message);
        Ok(GithubCommitDetail {
            sha,
            html_url,
            message,
            author_login,
            author_name,
            committed_at,
            trailers,
        })
    }

    pub async fn compare_commits(
        &self,
        api_base: &str,
        slug: &RepoSlug,
        token: Option<&SecretToken>,
        base: &str,
        head: &str,
    ) -> Result<GithubCompareResp, GithubApiError> {
        let range = format!("{base}...{head}");
        let url = Self::base_url_with_segments(
            api_base,
            &["repos", &slug.owner, &slug.repo, "compare", &range],
        )?;
        let resp = Self::check_error(self.send(Method::GET, url, token, None, None).await?).await?;
        resp.json()
            .await
            .map_err(|e| GithubApiError::Decode(format!("decode compare: {e}")))
    }
}

fn extract_api_error_message(raw_body: &str) -> String {
    let msg = serde_json::from_str::<Value>(raw_body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .or_else(|| v.pointer("/error/message"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| raw_body.trim().to_string());
    let redacted = redact_secrets(&msg);
    if redacted.len() > 512 {
        let mut end = 512;
        while end > 0 && !redacted.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &redacted[..end])
    } else if redacted.is_empty() {
        "empty error body".to_string()
    } else {
        redacted
    }
}

/// Parses HTTP 403/429 rate-limit headers (`Retry-After`, `x-ratelimit-remaining`,
/// `x-ratelimit-reset`) into a bounded backoff duration.
pub fn parse_rate_limit(
    status: StatusCode,
    headers: &HeaderMap,
    msg: &str,
    now_ms: u64,
) -> Option<GithubApiError> {
    let code = status.as_u16();
    let remaining_zero = headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.trim() == "0");
    let retry_after = headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let reset_epoch_secs = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());

    let is_rate_limit = status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (remaining_zero
                || retry_after.is_some()
                || msg.to_ascii_lowercase().contains("rate limit")));
    if !is_rate_limit {
        return None;
    }

    let now_secs = now_ms / 1_000;
    let wait_secs = if let Some(ra) = retry_after {
        ra.max(1)
    } else if let Some(reset_s) = reset_epoch_secs {
        reset_s.saturating_sub(now_secs).max(1)
    } else {
        DEFAULT_RATE_LIMIT_FALLBACK_SECS
    }
    .min(MAX_RATE_LIMIT_BACKOFF_SECS);

    let reset_epoch_ms = Some(now_ms.saturating_add(wait_secs.saturating_mul(1_000)));

    Some(GithubApiError::RateLimited {
        status: code,
        retry_after_secs: wait_secs,
        reset_epoch_ms,
        message: msg.to_string(),
    })
}

/// Parses RFC 8288 `Link` header for `rel="next"`, validating same-origin against `origin`.
pub fn parse_next_link(header_val: &str, origin: &Url) -> Option<Url> {
    for part in header_val.split(',') {
        let mut segments = part.split(';').map(str::trim);
        let Some(url_part) = segments.next() else {
            continue;
        };
        let is_next = segments.any(|param| {
            let Some((k, v)) = param.split_once('=') else {
                return false;
            };
            if !k.trim().eq_ignore_ascii_case("rel") {
                return false;
            }
            let unquoted = v.trim().trim_matches('"');
            unquoted
                .split_whitespace()
                .any(|tok| tok.eq_ignore_ascii_case("next"))
        });
        if !is_next {
            continue;
        }
        let raw_url = url_part
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim();
        let Ok(parsed) = Url::parse(raw_url) else {
            continue;
        };
        if parsed.scheme() == origin.scheme()
            && parsed.host_str() == origin.host_str()
            && parsed.port_or_known_default() == origin.port_or_known_default()
        {
            return Some(parsed);
        }
    }
    None
}

/// Extracts git trailers (`Key: value`) from the trailing paragraph of a commit message.
pub fn parse_git_trailers(message: &str) -> BTreeMap<String, Vec<String>> {
    let mut trailers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return trailers;
    }
    let last_para = trimmed.rsplit("\n\n").next().unwrap_or(trimmed);
    let lines: Vec<&str> = last_para
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return trailers;
    }
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            return BTreeMap::new();
        };
        let key = k.trim();
        let val = v.trim();
        if key.is_empty()
            || val.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return BTreeMap::new();
        }
        trailers
            .entry(key.to_string())
            .or_default()
            .push(val.to_string());
    }
    trailers
}

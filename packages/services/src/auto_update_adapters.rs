use super::catalog::git_delta_log_args;
use super::{
    acquire_head_sync_lock_async, atomic_swap_binaries, build_pending_change_delta, build_version,
    ensure_executable_file, insert_pending_delta_metadata,
    is_valid_executable_header, normalize_pending_delta_fields, parse_canonical_semver,
    parse_git_change_log, probe_busy_live_agents, read_binary_stamp, resolve_auth_token,
    run_command_streaming, sanitize_version_text, validate_release_url, validate_version_token,
    wait_for_readyz, Autoreloader, PendingChangeAreaCount, PendingChangeDelta,
    PendingUpdateChange, UpdateCandidate, UpdateCatalogSnapshot, UpdateDetector, UpdateFuture,
    UpdateOutcome, Updater, DEFAULT_SYNC_LOCK_TIMEOUT_SECS, MAX_VERSION_RELEASE_URL_LEN,
    MAX_VERSION_SUMMARY_CHARS,
};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::lock_or_recover;
use impromptu_core::redact::redact_secrets;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ETAG, IF_NONE_MATCH, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Built-in OSS UpdateDetector implementations
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CheckCmdPayload {
    available: bool,
    #[serde(default)]
    current: Option<String>,
    #[serde(default)]
    latest: Option<String>,
    #[serde(default)]
    current_rev: Option<String>,
    #[serde(default)]
    available_rev: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    pending_changes: Vec<PendingUpdateChange>,
    #[serde(default)]
    total_pending_count: Option<u32>,
    #[serde(default)]
    area_counts: Vec<PendingChangeAreaCount>,
}

pub struct CommandDetector {
    pub argv: Vec<String>,
}

impl UpdateDetector for CommandDetector {
    fn kind(&self) -> &'static str {
        "command"
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let (code, stdout) =
                run_command_streaming(&self.argv, None, Duration::from_secs(15), None).await?;
            if code != 0 {
                return Err(format!("check_cmd exited with status {code}"));
            }
            let mut parsed: CheckCmdPayload = serde_json::from_str(stdout.trim())
                .map_err(|e| format!("invalid check_cmd JSON: {e}"))?;
            if !parsed.available {
                return Ok(None);
            }
            let target_rev = parsed
                .latest
                .clone()
                .ok_or_else(|| "check_cmd reported available=true without latest".to_string())?;
            normalize_pending_delta_fields(
                &mut parsed.pending_changes,
                &mut parsed.total_pending_count,
                &mut parsed.area_counts,
            );
            let mut meta_map = serde_json::Map::new();
            if let Some(cur_rev) = parsed
                .current_rev
                .as_deref()
                .and_then(|v| validate_version_token(v).ok())
            {
                meta_map.insert("current_rev".into(), Value::String(cur_rev));
            }
            if let Some(avail_rev) = parsed
                .available_rev
                .as_deref()
                .and_then(|v| validate_version_token(v).ok())
            {
                meta_map.insert("available_rev".into(), Value::String(avail_rev));
            }
            let mut metadata = if meta_map.is_empty() {
                Value::Null
            } else {
                Value::Object(meta_map)
            };
            insert_pending_delta_metadata(
                &mut metadata,
                &PendingChangeDelta {
                    pending_changes: parsed.pending_changes,
                    total_pending_count: parsed.total_pending_count,
                    area_counts: parsed.area_counts,
                },
            );
            Ok(Some(UpdateCandidate {
                source: parsed.channel.unwrap_or_else(|| "command".into()),
                current_rev: parsed.current,
                target_rev,
                summary: parsed.summary,
                metadata,
            }))
        })
    }
}

/// Detects updates for a managed source checkout (`head` channel): either new upstream commits, or
/// a checkout that already advanced past the running build without being rebuilt.
pub struct GitRepoDetector {
    pub repo: PathBuf,
    pub remote: String,
    pub branch: Option<String>,
    /// Version of the running binary (see [`build_version`]).
    pub running_version: String,
    /// Commit the running binary was built from, when stamped (see [`build_commit`]).
    pub running_commit: Option<String>,
}

fn semver_key(raw: &str) -> Option<(u32, u32, u32)> {
    let mut parts = parse_canonical_semver(raw)?.split('.').map(str::parse::<u32>);
    Some((parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?))
}

impl GitRepoDetector {
    async fn git(&self, args: &[&str]) -> Result<String, String> {
        let mut argv = vec!["git".to_string(), "-C".to_string(), self.repo.display().to_string()];
        argv.extend(args.iter().map(|s| (*s).to_string()));
        let (code, out) = run_command_streaming(&argv, None, Duration::from_secs(30), None).await?;
        if code != 0 {
            return Err(format!("git {} failed (exit {code}): {}", args.join(" "), out.trim()));
        }
        Ok(out.trim().to_string())
    }

    /// Returns the committed workspace version at `rev` when it is newer than the running build.
    ///
    /// Reads the commit rather than the working tree so uncommitted edits never affect the result,
    /// and returns `None` when the version is missing or unparseable.
    async fn unbuilt_version(&self, rev: &str) -> Option<String> {
        let manifest = self.git(&["show", &format!("{rev}:Cargo.toml")]).await.ok()?;
        let parsed: toml::Value = toml::from_str(&manifest).ok()?;
        let version = parsed.get("workspace")?.get("package")?.get("version")?.as_str()?;
        (semver_key(version)? > semver_key(&self.running_version)?)
            .then(|| version.trim().to_string())
    }

    /// Returns whether the running build's commit is a strict ancestor of `rev`.
    ///
    /// Unstamped builds, and builds from a commit this history does not contain (a local branch or
    /// another checkout), return `false` rather than offering an update that may be a downgrade.
    async fn built_before(&self, rev: &str) -> bool {
        let Some(running) = self.running_commit.as_deref() else {
            return false;
        };
        !rev.starts_with(running)
            && self.git(&["merge-base", "--is-ancestor", running, rev]).await.is_ok()
    }
}

impl UpdateDetector for GitRepoDetector {
    fn kind(&self) -> &'static str {
        "git"
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let remote = self.remote.trim();
            if remote.is_empty() {
                return Err("git remote must not be empty".into());
            }
            super::catalog::validate_source_checkout_config(Some(remote), self.branch.as_deref())?;
            let local_sha = self.git(&["rev-parse", "HEAD"]).await?;
            let remote_ref = match self.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(b) => format!("refs/heads/{b}"),
                None => {
                    let cur_branch = self.git(&["rev-parse", "--abbrev-ref", "HEAD"]).await?;
                    if cur_branch == "HEAD" {
                        "HEAD".to_string()
                    } else {
                        super::catalog::validate_source_checkout_config(None, Some(&cur_branch))?;
                        format!("refs/heads/{cur_branch}")
                    }
                }
            };
            let ls = self.git(&["ls-remote", "--", remote, &remote_ref]).await?;
            let Some(remote_sha) = ls.lines().next().and_then(|l| l.split_whitespace().next()) else {
                return Ok(None);
            };
            if remote_sha == local_sha {
                // The checkout matches upstream, but the running binary may predate it.
                let version = self.unbuilt_version(&local_sha).await;
                if version.is_none() && !self.built_before(&local_sha).await {
                    return Ok(None);
                }
                let summary = self.git(&["log", "-1", "--oneline", &local_sha]).await.ok();
                return Ok(Some(UpdateCandidate {
                    source: "git".into(),
                    current_rev: self.running_commit.clone(),
                    target_rev: local_sha,
                    summary,
                    metadata: json!({
                        "repo": self.repo,
                        "remote": self.remote,
                        "ref": remote_ref,
                        "current_version": self.running_version,
                        "available_version": version,
                    }),
                }));
            }
            let _ = self.git(&["fetch", "--quiet", "--", remote, &remote_ref]).await;
            let summary = self
                .git(&["log", "-1", "--oneline", remote_sha])
                .await
                .ok();
            let mut metadata = json!({ "repo": self.repo, "remote": self.remote, "ref": remote_ref });
            if !local_sha.is_empty()
                && local_sha.bytes().all(|b| b.is_ascii_hexdigit())
                && remote_sha.bytes().all(|b| b.is_ascii_hexdigit())
            {
                let range = format!("{local_sha}..{remote_sha}");
                let total = self
                    .git(&["rev-list", "--count", &range])
                    .await
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                let log_args = git_delta_log_args(&range);
                let log_refs: Vec<&str> = log_args.iter().map(String::as_str).collect();
                let changes = match self.git(&log_refs).await {
                    Ok(raw) => parse_git_change_log(&raw),
                    Err(_) => Vec::new(),
                };
                let delta = build_pending_change_delta(changes, total);
                insert_pending_delta_metadata(&mut metadata, &delta);
            }
            Ok(Some(UpdateCandidate {
                source: "git".into(),
                current_rev: Some(local_sha),
                target_rev: remote_sha.to_string(),
                summary,
                metadata,
            }))
        })
    }
}

pub struct DirWatchDetector {
    pub path: PathBuf,
    pub target_bin: Option<PathBuf>,
    pub poll_iv: Duration,
    last_stamp: std::sync::Mutex<Option<String>>,
}

impl DirWatchDetector {
    pub fn new(path: PathBuf, target_bin: Option<PathBuf>, poll_iv: Duration) -> Self {
        let initial = Self::snapshot(&path, target_bin.as_deref()).ok().flatten();
        Self {
            path,
            target_bin,
            poll_iv: poll_iv.max(Duration::from_millis(25)),
            last_stamp: std::sync::Mutex::new(initial),
        }
    }

    fn snapshot(path: &Path, target_bin: Option<&Path>) -> Result<Option<String>, String> {
        if let Some(bin) = target_bin.or_else(|| path.is_file().then_some(path)) {
            if let Some((dev, ino, len, ns)) = read_binary_stamp(bin) {
                if is_valid_executable_header(bin) {
                    return Ok(Some(format!("{dev}:{ino}:{len}:{ns}")));
                }
            }
            return Ok(None);
        }
        if !path.is_dir() {
            return Ok(None);
        }
        let mut entries = Vec::new();
        let rd = fs::read_dir(path)
            .map_err(|e| format!("failed reading watch dir {}: {e}", path.display()))?;
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Ok(m) = entry.metadata() {
                    let ns = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos());
                    entries.push(format!("{}:{}:{ns}", entry.file_name().to_string_lossy(), m.len()));
                }
            }
        }
        entries.sort();
        Ok((!entries.is_empty()).then(|| entries.join("|")))
    }

    fn check_changed(&self) -> Result<Option<UpdateCandidate>, String> {
        let cur = Self::snapshot(&self.path, self.target_bin.as_deref())?;
        let mut guard = self
            .last_stamp
            .lock()
            .map_err(|_| "dir watch state poisoned".to_string())?;
        if cur.is_some() && cur != *guard {
            let prev = guard.clone();
            *guard = cur.clone();
            let rev = cur.unwrap_or_default();
            return Ok(Some(UpdateCandidate {
                source: "dir_watch".into(),
                current_rev: prev,
                target_rev: rev,
                summary: Some(format!("Detected updated artifacts in {}", self.path.display())),
                metadata: json!({
                    "path": self.path,
                    "target_bin": self.target_bin,
                }),
            }));
        }
        Ok(None)
    }
}

impl UpdateDetector for DirWatchDetector {
    fn kind(&self) -> &'static str {
        "dir_watch"
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move { self.check_changed() })
    }

    fn detect(&self, stop: CancellationToken) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            if let Some(c) = self.check_changed()? {
                return Ok(Some(c));
            }
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<()>();
            let watch_root = if self.path.exists() {
                self.path.clone()
            } else {
                self.path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf()
            };
            let _watcher = RecommendedWatcher::new(
                move |res: notify::Result<Event>| {
                    if let Ok(ev) = res {
                        if !matches!(ev.kind, EventKind::Access(_)) {
                            let _ = ev_tx.send(());
                        }
                    }
                },
                notify::Config::default(),
            )
            .ok()
            .and_then(|mut w| {
                w.watch(&watch_root, RecursiveMode::NonRecursive).ok().map(|_| w)
            });

            loop {
                tokio::select! {
                    _ = stop.cancelled() => return Ok(None),
                    _ = ev_rx.recv() => {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        if let Some(c) = self.check_changed()? {
                            return Ok(Some(c));
                        }
                    }
                    _ = tokio::time::sleep(self.poll_iv) => {
                        if let Some(c) = self.check_changed()? {
                            return Ok(Some(c));
                        }
                    }
                }
            }
        })
    }
}

pub const DEFAULT_GITHUB_RELEASE_REPO: &str = "danielsuo/impromptu";
pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
const GITHUB_RELEASE_CHANNEL: &str = "github";
const GITHUB_RELEASE_API_VERSION: &str = "2022-11-28";
const GITHUB_RELEASE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const GITHUB_RELEASE_DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_GITHUB_RELEASE_BODY_BYTES: usize = 256 * 1024;
const MAX_GITHUB_ETAG_BYTES: usize = 256;
const MAX_GITHUB_REPO_SEGMENT_BYTES: usize = 100;

#[derive(Debug, Clone)]
struct ValidatedGitHubEndpoint {
    repo: String,
    url: Url,
    is_loopback_http: bool,
}

#[derive(Debug, Clone)]
struct ParsedGitHubRelease {
    version: String,
    tuple: (u32, u32, u32),
    tag_name: String,
    summary: Option<String>,
    release_url: Option<String>,
}

#[derive(Debug, Clone)]
struct GitHubReleaseCache {
    etag: Option<HeaderValue>,
    release: Option<ParsedGitHubRelease>,
}

#[derive(Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: Option<String>,
}

fn parse_semver_tuple(raw: &str) -> Option<(&str, (u32, u32, u32))> {
    let canonical = parse_canonical_semver(raw)?;
    let mut parts = canonical.split('.');
    let maj = parts.next()?.parse::<u32>().ok()?;
    let min = parts.next()?.parse::<u32>().ok()?;
    let pat = parts.next()?.parse::<u32>().ok()?;
    Some((canonical, (maj, min, pat)))
}

fn is_valid_github_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= MAX_GITHUB_REPO_SEGMENT_BYTES
        && !seg.contains("..")
        && seg.as_bytes()[0].is_ascii_alphanumeric()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_github_repo(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some((owner, name)) = trimmed.split_once('/') else {
        return Err("github_release repo must be formatted as owner/name".into());
    };
    if !is_valid_github_repo_segment(owner) || !is_valid_github_repo_segment(name) {
        return Err("github_release repo contains invalid owner or repository name".into());
    }
    Ok(format!("{owner}/{name}"))
}

fn validate_github_api_base(raw: &str) -> Result<(Url, bool), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VERSION_RELEASE_URL_LEN || trimmed.contains('\\') {
        return Err(format!(
            "github_release api_base must be 1..={MAX_VERSION_RELEASE_URL_LEN} bytes without backslashes"
        ));
    }
    if redact_secrets(trimmed) != trimmed {
        return Err("github_release api_base must not contain secret material".into());
    }
    let url = Url::parse(trimmed).map_err(|_| "github_release api_base is malformed".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("github_release api_base must not contain embedded credentials".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("github_release api_base must not contain a query or fragment".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "github_release api_base is missing a host".to_string())?;
    if url.port_or_known_default().is_none_or(|p| p == 0) {
        return Err("github_release api_base port must be non-zero".into());
    }
    match url.scheme() {
        "https" => {
            if crate::plugin_setup::is_blocked_probe_host(host) {
                return Err(
                    "github_release api_base host must not be loopback, private, or internal"
                        .into(),
                );
            }
            Ok((url, false))
        }
        "http" if is_loopback_host(host) => Ok((url, true)),
        _ => Err(
            "github_release api_base must use https:// (plain http:// is allowed only for loopback hosts)"
                .into(),
        ),
    }
}

fn build_github_endpoint(repo: &str, api_base: &str) -> Result<ValidatedGitHubEndpoint, String> {
    let repo = validate_github_repo(repo)?;
    let (mut url, is_loopback_http) = validate_github_api_base(api_base)?;
    let prefix = url.path().trim_end_matches('/').to_string();
    url.set_path(&format!("{prefix}/repos/{repo}/releases/latest"));
    Ok(ValidatedGitHubEndpoint {
        repo,
        url,
        is_loopback_http,
    })
}

pub(super) fn validate_github_release_endpoint(repo: &str, api_base: &str) -> Result<(), String> {
    build_github_endpoint(repo, api_base).map(|_| ())
}

fn extract_valid_etag(headers: &HeaderMap) -> Option<HeaderValue> {
    let val = headers.get(ETAG)?;
    if val.is_empty() || val.len() > MAX_GITHUB_ETAG_BYTES {
        return None;
    }
    let text = val.to_str().ok()?.trim();
    if text.is_empty() {
        return None;
    }
    HeaderValue::from_str(text).ok()
}

fn parse_github_release_payload(body: &[u8]) -> Result<Option<ParsedGitHubRelease>, String> {
    let payload: GitHubReleasePayload =
        serde_json::from_slice(body).map_err(|e| format!("invalid GitHub release JSON: {e}"))?;
    if payload.draft || payload.prerelease {
        return Ok(None);
    }
    let tag_name = payload.tag_name.trim();
    let Some(raw_ver) = tag_name.strip_prefix('v') else {
        return Ok(None);
    };
    let Some((version, tuple)) = parse_semver_tuple(raw_ver) else {
        return Ok(None);
    };
    if version != raw_ver {
        return Ok(None);
    }
    let summary = payload
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty() && *n != tag_name && *n != version)
        .and_then(|n| sanitize_version_text(n, MAX_VERSION_SUMMARY_CHARS));
    let release_url = payload
        .html_url
        .as_deref()
        .and_then(|u| validate_release_url(u).ok());
    Ok(Some(ParsedGitHubRelease {
        version: version.to_string(),
        tuple,
        tag_name: tag_name.to_string(),
        summary,
        release_url,
    }))
}

fn release_to_candidate(
    release: Option<&ParsedGitHubRelease>,
    repo: &str,
    current_version: &str,
) -> Result<Option<UpdateCandidate>, String> {
    let Some((cur_str, cur_tuple)) = parse_semver_tuple(current_version) else {
        return Err(format!(
            "current build version is not canonical semver: {current_version}"
        ));
    };
    let Some(rel) = release else {
        return Ok(None);
    };
    if rel.tuple <= cur_tuple {
        return Ok(None);
    }
    Ok(Some(UpdateCandidate {
        source: GITHUB_RELEASE_CHANNEL.into(),
        current_rev: Some(cur_str.to_string()),
        target_rev: rel.version.clone(),
        summary: rel.summary.clone(),
        metadata: json!({
            "repo": repo,
            "tag_name": rel.tag_name,
            "release_url": rel.release_url,
        }),
    }))
}

async fn read_bounded_body(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    if resp.content_length().is_some_and(|len| len > max_bytes as u64) {
        return Err(format!(
            "GitHub release response exceeds {max_bytes} byte limit"
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading GitHub release response: {e}"))?
    {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "GitHub release response exceeds {max_bytes} byte limit"
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Polls GitHub's `GET /repos/{owner}/{repo}/releases/latest` endpoint using
/// conditional `ETag` / `If-None-Match` requests and numeric `vX.Y.Z` semver
/// comparison. Drafts, prereleases, and non-`vX.Y.Z` tags (such as
/// `mobile-v*`) are ignored.
pub struct GitHubReleaseDetector {
    endpoint: Result<ValidatedGitHubEndpoint, String>,
    current_version: Option<String>,
    timeout: Duration,
    client: OnceLock<reqwest::Client>,
    cache: Mutex<Option<GitHubReleaseCache>>,
}

impl GitHubReleaseDetector {
    pub fn new(repo: &str) -> Result<Self, String> {
        Self::with_api_base(repo, DEFAULT_GITHUB_API_BASE)
    }

    pub fn with_api_base(repo: &str, api_base: &str) -> Result<Self, String> {
        let endpoint = build_github_endpoint(repo, api_base)?;
        Ok(Self {
            endpoint: Ok(endpoint),
            current_version: None,
            timeout: GITHUB_RELEASE_DEFAULT_TIMEOUT,
            client: OnceLock::new(),
            cache: Mutex::new(None),
        })
    }

    pub(super) fn from_config(repo: &str, api_base: &str) -> Self {
        Self {
            endpoint: build_github_endpoint(repo, api_base),
            current_version: None,
            timeout: GITHUB_RELEASE_DEFAULT_TIMEOUT,
            client: OnceLock::new(),
            cache: Mutex::new(None),
        }
    }

    pub fn with_current_version(mut self, version: impl Into<String>) -> Self {
        self.current_version = Some(version.into());
        self
    }

    pub fn endpoint_url(&self) -> Option<&str> {
        self.endpoint.as_ref().ok().map(|e| e.url.as_str())
    }

    /// Parses and compares a raw GitHub `/releases/latest` JSON payload against
    /// `current_version` without performing network I/O.
    pub fn evaluate_release_json(
        body: &[u8],
        repo: &str,
        current_version: &str,
    ) -> Result<Option<UpdateCandidate>, String> {
        let parsed = parse_github_release_payload(body)?;
        release_to_candidate(parsed.as_ref(), repo, current_version)
    }

    fn effective_current_version(&self) -> &str {
        self.current_version.as_deref().unwrap_or_else(|| build_version())
    }

    fn http_client(&self, is_loopback_http: bool) -> Result<&reqwest::Client, String> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let mut builder = reqwest::Client::builder()
            .connect_timeout(self.timeout.min(GITHUB_RELEASE_CONNECT_TIMEOUT))
            .timeout(self.timeout)
            .redirect(Policy::none());
        builder = if is_loopback_http {
            builder.no_proxy()
        } else {
            builder.https_only(true)
        };
        let built = builder
            .build()
            .map_err(|e| format!("failed building GitHub release HTTP client: {e}"))?;
        Ok(self.client.get_or_init(|| built))
    }
}

impl UpdateDetector for GitHubReleaseDetector {
    fn kind(&self) -> &'static str {
        "github_release"
    }

    fn channel(&self) -> &'static str {
        GITHUB_RELEASE_CHANNEL
    }

    fn current_version(&self) -> Option<&str> {
        Some(self.effective_current_version())
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let endpoint = self.endpoint.as_ref().map_err(Clone::clone)?;
            let current = self.effective_current_version();
            let (cur_str, _) = parse_semver_tuple(current).ok_or_else(|| {
                format!("current build version is not canonical semver: {current}")
            })?;
            let client = self.http_client(endpoint.is_loopback_http)?;
            let prior_etag = lock_or_recover(&self.cache)
                .as_ref()
                .and_then(|c| c.etag.clone());

            let mut req = client
                .get(endpoint.url.clone())
                .header(ACCEPT, "application/vnd.github+json")
                .header("X-GitHub-Api-Version", GITHUB_RELEASE_API_VERSION)
                .header(USER_AGENT, format!("impromptu/{cur_str}"));
            if let Some(etag) = prior_etag.as_ref() {
                req = req.header(IF_NONE_MATCH, etag);
            }

            let resp = req
                .send()
                .await
                .map_err(|e| format!("GitHub release check failed: {e}"))?;
            match resp.status() {
                StatusCode::NOT_MODIFIED => {
                    if prior_etag.is_none() {
                        return Err(
                            "GitHub releases API returned HTTP 304 without a sent If-None-Match ETag"
                                .into(),
                        );
                    }
                    let next_etag = extract_valid_etag(resp.headers());
                    let cached = {
                        let mut guard = lock_or_recover(&self.cache);
                        let Some(entry) = guard.as_mut() else {
                            return Err(
                                "GitHub releases API returned HTTP 304 without a cached release"
                                    .into(),
                            );
                        };
                        if let Some(etag) = next_etag.filter(|_| entry.etag == prior_etag) {
                            entry.etag = Some(etag);
                        }
                        entry.release.clone()
                    };
                    release_to_candidate(cached.as_ref(), &endpoint.repo, cur_str)
                }
                StatusCode::OK => {
                    let etag = extract_valid_etag(resp.headers());
                    let body = read_bounded_body(resp, MAX_GITHUB_RELEASE_BODY_BYTES).await?;
                    let parsed = parse_github_release_payload(&body)?;
                    *lock_or_recover(&self.cache) = Some(GitHubReleaseCache {
                        etag,
                        release: parsed.clone(),
                    });
                    release_to_candidate(parsed.as_ref(), &endpoint.repo, cur_str)
                }
                status => Err(format!(
                    "GitHub releases API returned HTTP {}",
                    status.as_u16()
                )),
            }
        })
    }
}

pub struct IntervalDetector {
    pub poll_every: Duration,
    pub inner: Box<dyn UpdateDetector>,
    probed_once: AtomicBool,
}

impl IntervalDetector {
    pub fn new(poll_every: Duration, inner: Box<dyn UpdateDetector>) -> Self {
        Self {
            poll_every,
            inner,
            probed_once: AtomicBool::new(false),
        }
    }
}

impl UpdateDetector for IntervalDetector {
    fn kind(&self) -> &'static str {
        "timer"
    }

    fn channel(&self) -> &'static str {
        self.inner.channel()
    }

    fn current_version(&self) -> Option<&str> {
        self.inner.current_version()
    }

    fn probe(&self) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        self.inner.probe()
    }

    fn probe_catalog(
        &self,
        checked_at_ms: i64,
    ) -> UpdateFuture<'_, Result<Option<UpdateCatalogSnapshot>, String>> {
        self.inner.probe_catalog(checked_at_ms)
    }

    fn detect(&self, stop: CancellationToken) -> UpdateFuture<'_, Result<Option<UpdateCandidate>, String>> {
        Box::pin(async move {
            let step = self.poll_every.max(Duration::from_secs(1));
            let first = !self.probed_once.swap(true, Ordering::SeqCst);
            let start = if first {
                tokio::time::Instant::now()
            } else {
                tokio::time::Instant::now() + step
            };
            let mut iv = tokio::time::interval_at(start, step);
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return Ok(None),
                    _ = iv.tick() => {
                        if let Some(cand) = self.inner.probe().await? {
                            return Ok(Some(cand));
                        }
                    }
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Built-in OSS Updater implementations
// ---------------------------------------------------------------------------

pub struct SourceBuildUpdater {
    pub argv: Vec<String>,
    pub workdir: Option<PathBuf>,
    pub lock_file: Option<PathBuf>,
    pub stamp_file: Option<PathBuf>,
    pub reload_target: Option<PathBuf>,
    pub timeout: Duration,
}

impl Updater for SourceBuildUpdater {
    fn kind(&self) -> &'static str {
        "source_build"
    }

    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        Box::pin(async move {
            let _lock = match self.lock_file.as_deref() {
                Some(p) => Some(
                    acquire_head_sync_lock_async(
                        p,
                        "impromptu-source-build",
                        Duration::from_secs(DEFAULT_SYNC_LOCK_TIMEOUT_SECS),
                    )
                    .await?,
                ),
                None => None,
            };
            let (code, _) =
                run_command_streaming(&self.argv, self.workdir.as_deref(), self.timeout, Some(&log_tx))
                    .await?;
            if code != 0 {
                return Err(format!("source build exited with status {code}"));
            }
            if let Some(stamp) = self.stamp_file.clone() {
                let rev = candidate.target_rev.clone();
                tokio::task::spawn_blocking(move || write_rev_stamp(&stamp, &rev))
                    .await
                    .map_err(|e| format!("stamp task failed: {e}"))??;
            }
            Ok(UpdateOutcome::Applied {
                new_rev: candidate.target_rev.clone(),
                reload_target: self.reload_target.clone(),
                restart_needed: true,
            })
        })
    }
}

pub struct PrecompiledBinaryUpdater {
    pub source_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub binaries: Vec<String>,
    pub lock_file: Option<PathBuf>,
    pub stamp_file: Option<PathBuf>,
    pub reload_target: Option<PathBuf>,
}

impl Updater for PrecompiledBinaryUpdater {
    fn kind(&self) -> &'static str {
        "precompiled_binary"
    }

    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        Box::pin(async move {
            let _lock = match self.lock_file.as_deref() {
                Some(p) => Some(
                    acquire_head_sync_lock_async(
                        p,
                        "impromptu-precompiled-swap",
                        Duration::from_secs(DEFAULT_SYNC_LOCK_TIMEOUT_SECS),
                    )
                    .await?,
                ),
                None => None,
            };
            let src_dir = self.source_dir.clone();
            let bin_dir = self.bin_dir.clone();
            let configured_bins = self.binaries.clone();
            let stamp_file = self.stamp_file.clone();
            let target_rev = candidate.target_rev.clone();
            let swapped = tokio::task::spawn_blocking(move || -> Result<Vec<super::SwappedBinary>, String> {
                let names = if configured_bins.is_empty() {
                    discover_executables_in(&src_dir)?
                } else {
                    configured_bins
                };
                if names.is_empty() {
                    return Err(format!("no executables found in {}", src_dir.display()));
                }
                let swapped = atomic_swap_binaries(&src_dir, &bin_dir, &names, false)?;
                if let Some(stamp) = stamp_file.as_deref() {
                    write_rev_stamp(stamp, &target_rev)?;
                }
                Ok(swapped)
            })
            .await
            .map_err(|e| format!("precompiled binary swap task failed: {e}"))??;
            let _ = log_tx.send(format!(
                "atomically swapped {} binary(ies) into {}",
                swapped.len(),
                self.bin_dir.display()
            ));
            let reload_target = self
                .reload_target
                .clone()
                .or_else(|| swapped.first().map(|s| s.dst.clone()));
            Ok(UpdateOutcome::Applied {
                new_rev: candidate.target_rev.clone(),
                reload_target,
                restart_needed: true,
            })
        })
    }
}

pub struct NoopUpdater;

impl Updater for NoopUpdater {
    fn kind(&self) -> &'static str {
        "noop"
    }

    fn apply<'a>(
        &'a self,
        candidate: &'a UpdateCandidate,
        _log_tx: mpsc::UnboundedSender<String>,
    ) -> UpdateFuture<'a, Result<UpdateOutcome, String>> {
        Box::pin(async move {
            let reload_target = candidate
                .metadata
                .get("target_bin")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            Ok(UpdateOutcome::Applied {
                new_rev: candidate.target_rev.clone(),
                reload_target,
                restart_needed: true,
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Built-in OSS Autoreloader implementations
// ---------------------------------------------------------------------------

pub struct ExecAutoreloader {
    pub target: Option<PathBuf>,
    pub args: Vec<String>,
    pub state_url: Option<String>,
    pub auth_token_file: Option<PathBuf>,
}

impl Autoreloader for ExecAutoreloader {
    fn kind(&self) -> &'static str {
        "exec"
    }

    fn is_busy(&self) -> UpdateFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            match self.state_url.as_deref() {
                Some(u) => probe_busy_live_agents(u, self.auth_token_file.as_deref()).await,
                None => Ok(Vec::new()),
            }
        })
    }

    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let UpdateOutcome::Applied {
                reload_target,
                restart_needed: true,
                ..
            } = outcome
            else {
                return Ok(());
            };
            let exe = self
                .target
                .clone()
                .or_else(|| reload_target.clone())
                .or_else(|| std::env::current_exe().ok())
                .ok_or_else(|| "cannot resolve executable for exec reload".to_string())?;
            ensure_executable_file(&exe)?;
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                let mut cmd = std::process::Command::new(&exe);
                if self.args.is_empty() {
                    cmd.args(std::env::args_os().skip(1));
                } else {
                    cmd.args(&self.args);
                }
                let err = cmd.exec();
                Err(format!("failed to exec {}: {err}", exe.display()))
            }
            #[cfg(not(unix))]
            {
                Err("exec reload is only supported on Unix".into())
            }
        })
    }
}

pub struct SystemdAutoreloader {
    pub unit: String,
    pub readyz_url: Option<String>,
    pub state_url: Option<String>,
    pub auth_token_file: Option<PathBuf>,
    pub timeout: Duration,
}

impl Autoreloader for SystemdAutoreloader {
    fn kind(&self) -> &'static str {
        "systemd"
    }

    fn is_busy(&self) -> UpdateFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            match self.state_url.as_deref() {
                Some(u) => probe_busy_live_agents(u, self.auth_token_file.as_deref()).await,
                None => Ok(Vec::new()),
            }
        })
    }

    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if !matches!(outcome, UpdateOutcome::Applied { restart_needed: true, .. }) {
                return Ok(());
            }
            let tok = resolve_auth_token(self.auth_token_file.as_deref())?;
            let prev_boot = match self.readyz_url.as_deref() {
                Some(u) => wait_for_readyz(u, Duration::from_secs(2), None, tok.as_deref())
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };
            let argv = vec![
                "systemctl".into(),
                "--user".into(),
                "restart".into(),
                self.unit.clone(),
            ];
            let (code, out) = run_command_streaming(&argv, None, self.timeout, None).await?;
            if code != 0 {
                return Err(format!("systemctl --user restart {} failed ({code}): {}", self.unit, out.trim()));
            }
            if let Some(u) = self.readyz_url.as_deref() {
                let _ = wait_for_readyz(u, self.timeout, prev_boot.as_deref(), tok.as_deref()).await?;
            }
            Ok(())
        })
    }
}

pub struct CommandAutoreloader {
    pub argv: Vec<String>,
    pub timeout: Duration,
}

impl Autoreloader for CommandAutoreloader {
    fn kind(&self) -> &'static str {
        "command"
    }

    fn reload<'a>(&'a self, outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if !matches!(outcome, UpdateOutcome::Applied { restart_needed: true, .. }) {
                return Ok(());
            }
            let (code, out) = run_command_streaming(&self.argv, None, self.timeout, None).await?;
            if code != 0 {
                return Err(format!("autoreload command exited {code}: {}", out.trim()));
            }
            Ok(())
        })
    }
}

pub struct NoopAutoreloader;

impl Autoreloader for NoopAutoreloader {
    fn kind(&self) -> &'static str {
        "noop"
    }

    fn reload<'a>(&'a self, _outcome: &'a UpdateOutcome) -> UpdateFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}


fn write_rev_stamp(stamp_file: &Path, rev: &str) -> Result<(), String> {
    if let Some(parent) = stamp_file.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating stamp dir {}: {e}", parent.display()))?;
    }
    let tmp = stamp_file.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, format!("{rev}\n"))
        .map_err(|e| format!("failed writing {}: {e}", tmp.display()))?;
    fs::rename(&tmp, stamp_file)
        .map_err(|e| format!("failed updating {}: {e}", stamp_file.display()))
}

fn discover_executables_in(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = BTreeSet::new();
    let rd = fs::read_dir(dir)
        .map_err(|e| format!("failed reading {}: {e}", dir.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() && ensure_executable_file(&p).is_ok() {
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                names.insert(name.to_string());
            }
        }
    }
    Ok(names.into_iter().collect())
}

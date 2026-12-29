//! Strict typed configuration and credential resolution for `packages/github`.

use crate::scope_policy::GithubHostCeiling;
use impromptu_core::err_if;
use impromptu_core::pkg::runtime::{ConfigFormat, lookup_config_value, parse_config_str};
use impromptu_core::plugin::PLUGIN_POLICY_KEYS;
use reqwest::Url;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;

fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

pub const DEFAULT_API_BASE: &str = "https://api.github.com";
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 60;
pub const MAX_POLL_INTERVAL_SECS: u64 = 86_400;
pub const DEFAULT_TOKEN_ENV: &str = "GITHUB_TOKEN";
pub const DEFAULT_MAX_PAGES_PER_POLL: usize = 5;
pub const MAX_PAGES_PER_POLL_CAP: usize = 50;

fn default_true() -> bool {
    true
}
fn default_api_base() -> String {
    DEFAULT_API_BASE.to_string()
}
fn default_poll_interval_secs() -> u64 {
    DEFAULT_POLL_INTERVAL_SECS
}
fn default_token_env() -> String {
    DEFAULT_TOKEN_ENV.to_string()
}
fn default_max_pages_per_poll() -> usize {
    DEFAULT_MAX_PAGES_PER_POLL
}

/// Validated `<owner>/<repo>` GitHub repository slug.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
pub struct RepoSlug {
    pub owner: String,
    pub repo: String,
}

impl RepoSlug {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let (owner, repo) = trimmed
            .split_once('/')
            .ok_or_else(|| format!("invalid GitHub repo '{trimmed}': expected <owner>/<repo>"))?;
        err_if(
            owner.is_empty() || repo.is_empty() || repo.contains('/'),
            format!("invalid GitHub repo '{trimmed}': expected <owner>/<repo>"),
        )?;
        for (label, seg) in [("owner", owner), ("repo", repo)] {
            err_if(
                seg == "." || seg == ".." || seg.starts_with('.') && seg.len() == 1,
                format!("invalid GitHub {label} segment '{seg}'"),
            )?;
            err_if(
                !seg.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
                format!("invalid character in GitHub {label} '{seg}'"),
            )?;
        }
        Ok(Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
        })
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    pub fn normalized_key(&self) -> (String, String) {
        (
            self.owner.to_ascii_lowercase(),
            self.repo.to_ascii_lowercase(),
        )
    }
}

impl TryFrom<String> for RepoSlug {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RepoSlug> for String {
    fn from(value: RepoSlug) -> Self {
        value.full_name()
    }
}

impl fmt::Display for RepoSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.repo)
    }
}

/// Issue state query filter (`open`, `closed`, `all`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum IssueStateFilter {
    #[default]
    Open,
    Closed,
    All,
}

impl IssueStateFilter {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "closed" => Ok(Self::Closed),
            "all" => Ok(Self::All),
            other => Err(format!(
                "invalid GitHub state filter '{other}': expected open|closed|all"
            )),
        }
    }
}

/// Wrapper preventing accidental secret formatting in `Debug` or logs.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(raw: impl Into<String>) -> Result<Self, String> {
        let s = raw.into();
        let trimmed = s.trim();
        err_if(trimmed.is_empty(), "GitHub token must not be empty")?;
        err_if(
            trimmed.chars().any(char::is_control),
            "GitHub token must not contain control characters",
        )?;
        Ok(Self(trimmed.to_string()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

/// Per-repository configuration (`[[github.repos]]` or `[plugins.github].repos`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubRepoConfig {
    pub repo: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_unauthenticated_read: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_safe: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_authors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_collaborators: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_issue_labels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<IssueStateFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_pull_requests: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_pages_per_poll: Option<usize>,
}

impl Default for GithubRepoConfig {
    fn default() -> Self {
        Self::new("")
    }
}

impl GithubRepoConfig {
    pub fn new(repo: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            enabled: true,
            api_base: None,
            poll_interval_secs: None,
            token_env: None,
            token_file: None,
            allow_unauthenticated_read: None,
            public_safe: None,
            trusted_authors: None,
            trust_collaborators: None,
            labels: None,
            allowed_issue_labels: None,
            state: None,
            include_pull_requests: None,
            bot_login: None,
            max_pages_per_poll: None,
        }
    }
}

/// Top-level `[github]` configuration block (`[[github.repos]]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubTopConfig {
    pub repos: Vec<GithubRepoConfig>,
}

/// `[plugins.github]` configuration section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubPluginConfig {
    pub enabled: bool,
    #[serde(default = "default_api_base")]
    pub api_base: String,
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_token_env")]
    pub token_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    pub allow_unauthenticated_read: bool,
    #[serde(default = "default_true")]
    pub public_safe: bool,
    pub trusted_authors: Vec<String>,
    pub trust_collaborators: bool,
    pub labels: Vec<String>,
    pub allowed_issue_labels: Vec<String>,
    pub state: IssueStateFilter,
    pub include_pull_requests: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_login: Option<String>,
    #[serde(default = "default_max_pages_per_poll")]
    pub max_pages_per_poll: usize,
    pub blocked_hosts: Vec<String>,
    pub blocked_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<GithubHostCeiling>,
    pub repos: Vec<GithubRepoConfig>,
}

impl Default for GithubPluginConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            api_base: default_api_base(),
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            token_env: default_token_env(),
            token_file: None,
            allow_unauthenticated_read: false,
            public_safe: true,
            trusted_authors: Vec::new(),
            trust_collaborators: false,
            labels: Vec::new(),
            allowed_issue_labels: Vec::new(),
            state: IssueStateFilter::Open,
            include_pull_requests: false,
            bot_login: None,
            max_pages_per_poll: DEFAULT_MAX_PAGES_PER_POLL,
            blocked_hosts: Vec::new(),
            blocked_patterns: Vec::new(),
            policy: None,
            repos: Vec::new(),
        }
    }
}

/// Resolved per-repo effective settings ready for API calls and sync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveRepoConfig {
    pub slug: RepoSlug,
    pub enabled: bool,
    pub api_base: String,
    pub poll_interval_secs: u64,
    pub token_env: String,
    pub token_file: Option<String>,
    pub allow_unauthenticated_read: bool,
    pub public_safe: bool,
    pub trusted_authors: Vec<String>,
    pub trust_collaborators: bool,
    pub labels: Vec<String>,
    pub allowed_issue_labels: Vec<String>,
    pub state: IssueStateFilter,
    pub include_pull_requests: bool,
    pub bot_login: Option<String>,
    pub max_pages_per_poll: usize,
    pub blocked_hosts: Vec<String>,
    pub blocked_patterns: Vec<String>,
}

pub fn validate_api_base(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    err_if(trimmed.is_empty(), "api_base must not be empty")?;
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid api_base '{trimmed}': {e}"))?;
    err_if(
        !matches!(parsed.scheme(), "http" | "https"),
        format!("api_base '{trimmed}' must use http:// or https://"),
    )?;
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("api_base '{trimmed}' must include a host"))?;
    err_if(
        !parsed.username().is_empty() || parsed.password().is_some(),
        "api_base must not embed credentials in the URL",
    )?;
    if parsed.scheme() == "http" {
        let is_loopback = matches!(host, "127.0.0.1" | "::1" | "[::1]" | "localhost");
        err_if(
            !is_loopback,
            format!("api_base '{trimmed}' must use https:// for non-loopback hosts"),
        )?;
    }
    Ok(trimmed.to_string())
}

fn validate_non_empty_list(label: &str, items: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let t = item.trim();
        err_if(t.is_empty(), format!("{label} entries must not be empty"))?;
        out.push(t.to_string());
    }
    Ok(out)
}

fn validate_token_env(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    err_if(t.is_empty(), "token_env must not be empty")?;
    for pat_prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"] {
        err_if(
            t.starts_with(pat_prefix),
            "token_env must be an environment variable name, not a plaintext token literal",
        )?;
    }
    err_if(
        !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid token_env: expected [A-Za-z0-9_]+".to_string(),
    )?;
    Ok(t.to_string())
}

impl GithubPluginConfig {
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let cfg: Self = if v.is_null() {
            Self::default()
        } else {
            if let Some(policy) = v.get("policy") {
                err_if(
                    !policy.is_null() && !policy.is_object(),
                    "invalid [plugins.github] config: policy must be a JSON object or null",
                )?;
            }
            serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid [plugins.github] config: {e}"))?
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load_merged(cfg_path: Option<&Path>, hello_cfg: Option<&Value>) -> Result<Self, String> {
        let mut base = match cfg_path {
            Some(p) if p.exists() => {
                let mut raw = try_load_config_section::<Value>(p, "plugins.github")?;
                if let Some(obj) = raw.as_object_mut() {
                    for k in PLUGIN_POLICY_KEYS {
                        obj.remove(*k);
                    }
                }
                Self::from_value(&raw)?
            }
            _ => Self::default(),
        };
        if let Some(val) = hello_cfg {
            if !val.is_null() && !val.as_object().is_some_and(|m| m.is_empty()) {
                base = Self::from_value(val)?;
            }
        }
        if let Some(p) = cfg_path {
            if p.exists() {
                let top: GithubTopConfig = try_load_config_section(p, "github")?;
                base.merge_top_repos(top.repos)?;
            }
        }
        base.validate()?;
        Ok(base)
    }

    pub fn merge_top_repos(&mut self, top_repos: Vec<GithubRepoConfig>) -> Result<(), String> {
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        for existing in &self.repos {
            let slug = RepoSlug::parse(&existing.repo)?;
            seen.insert(slug.normalized_key());
        }
        for repo in top_repos {
            let slug = RepoSlug::parse(&repo.repo)?;
            if seen.insert(slug.normalized_key()) {
                self.repos.push(repo);
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        let _ = validate_api_base(&self.api_base)?;
        err_if(
            self.poll_interval_secs == 0 || self.poll_interval_secs > MAX_POLL_INTERVAL_SECS,
            format!("poll_interval_secs must be in 1..={MAX_POLL_INTERVAL_SECS}"),
        )?;
        let _ = validate_token_env(&self.token_env)?;
        if let Some(ref tf) = self.token_file {
            err_if(tf.trim().is_empty(), "token_file must not be empty")?;
        }
        if let Some(ref bl) = self.bot_login {
            err_if(bl.trim().is_empty(), "bot_login must not be empty")?;
        }
        err_if(
            self.max_pages_per_poll == 0 || self.max_pages_per_poll > MAX_PAGES_PER_POLL_CAP,
            format!("max_pages_per_poll must be in 1..={MAX_PAGES_PER_POLL_CAP}"),
        )?;
        let _ = validate_non_empty_list("trusted_authors", &self.trusted_authors)?;
        let _ = validate_non_empty_list("labels", &self.labels)?;
        let _ = validate_non_empty_list("allowed_issue_labels", &self.allowed_issue_labels)?;
        let _ = validate_non_empty_list("blocked_hosts", &self.blocked_hosts)?;
        let _ = validate_non_empty_list("blocked_patterns", &self.blocked_patterns)?;
        if let Some(ref policy) = self.policy {
            policy.validate().map_err(|e| e.to_string())?;
        }
        let mut seen = BTreeSet::new();
        for entry in &self.repos {
            let slug = RepoSlug::parse(&entry.repo)?;
            err_if(
                !seen.insert(slug.normalized_key()),
                format!("duplicate GitHub repo configuration '{}'", slug.full_name()),
            )?;
            let _ = self.effective_repo(entry)?;
        }
        Ok(())
    }

    pub fn effective_repo(&self, entry: &GithubRepoConfig) -> Result<EffectiveRepoConfig, String> {
        let slug = RepoSlug::parse(&entry.repo)?;
        let api_base = match entry.api_base.as_deref() {
            Some(raw) => validate_api_base(raw)?,
            None => validate_api_base(&self.api_base)?,
        };
        let poll_interval_secs = entry.poll_interval_secs.unwrap_or(self.poll_interval_secs);
        err_if(
            poll_interval_secs == 0 || poll_interval_secs > MAX_POLL_INTERVAL_SECS,
            format!("poll_interval_secs for {slug} must be in 1..={MAX_POLL_INTERVAL_SECS}"),
        )?;
        let token_env = match entry.token_env.as_deref() {
            Some(raw) => validate_token_env(raw)?,
            None => validate_token_env(&self.token_env)?,
        };
        let token_file = entry.token_file.clone().or_else(|| self.token_file.clone());
        if let Some(ref tf) = token_file {
            err_if(
                tf.trim().is_empty(),
                format!("token_file for {slug} must not be empty"),
            )?;
        }
        let max_pages_per_poll = entry.max_pages_per_poll.unwrap_or(self.max_pages_per_poll);
        err_if(
            max_pages_per_poll == 0 || max_pages_per_poll > MAX_PAGES_PER_POLL_CAP,
            format!("max_pages_per_poll for {slug} must be in 1..={MAX_PAGES_PER_POLL_CAP}"),
        )?;
        let bot_login = entry
            .bot_login
            .as_deref()
            .or(self.bot_login.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(EffectiveRepoConfig {
            slug,
            enabled: entry.enabled,
            api_base,
            poll_interval_secs,
            token_env,
            token_file,
            allow_unauthenticated_read: entry
                .allow_unauthenticated_read
                .unwrap_or(self.allow_unauthenticated_read),
            public_safe: entry.public_safe.unwrap_or(self.public_safe),
            trusted_authors: validate_non_empty_list(
                "trusted_authors",
                entry
                    .trusted_authors
                    .as_deref()
                    .unwrap_or(&self.trusted_authors),
            )?,
            trust_collaborators: entry
                .trust_collaborators
                .unwrap_or(self.trust_collaborators),
            labels: validate_non_empty_list(
                "labels",
                entry.labels.as_deref().unwrap_or(&self.labels),
            )?,
            allowed_issue_labels: validate_non_empty_list(
                "allowed_issue_labels",
                entry
                    .allowed_issue_labels
                    .as_deref()
                    .unwrap_or(&self.allowed_issue_labels),
            )?,
            state: entry.state.unwrap_or(self.state),
            include_pull_requests: entry
                .include_pull_requests
                .unwrap_or(self.include_pull_requests),
            bot_login,
            max_pages_per_poll,
            blocked_hosts: validate_non_empty_list("blocked_hosts", &self.blocked_hosts)?,
            blocked_patterns: validate_non_empty_list("blocked_patterns", &self.blocked_patterns)?,
        })
    }

    pub fn effective_repos(&self) -> Result<Vec<EffectiveRepoConfig>, String> {
        self.repos
            .iter()
            .filter(|r| r.enabled)
            .map(|r| self.effective_repo(r))
            .collect()
    }

    pub fn resolve_repo(&self, explicit: Option<&str>) -> Result<EffectiveRepoConfig, String> {
        let trimmed = explicit.map(str::trim).filter(|s| !s.is_empty());
        match trimmed {
            Some(raw) => {
                let slug = RepoSlug::parse(raw)?;
                let key = slug.normalized_key();
                if let Some(entry) = self.repos.iter().find(|r| {
                    RepoSlug::parse(&r.repo)
                        .map(|s| s.normalized_key() == key)
                        .unwrap_or(false)
                }) {
                    return self.effective_repo(entry);
                }
                self.effective_repo(&GithubRepoConfig::new(slug.full_name()))
            }
            None => {
                let enabled: Vec<_> = self.repos.iter().filter(|r| r.enabled).collect();
                match enabled.len() {
                    1 => self.effective_repo(enabled[0]),
                    0 => Err(
                        "no GitHub repository specified and no enabled [[github.repos]] configured"
                            .to_string(),
                    ),
                    n => Err(format!(
                        "multiple ({n}) GitHub repos configured; specify `repo` explicitly"
                    )),
                }
            }
        }
    }
}

impl EffectiveRepoConfig {
    /// Resolves the GitHub credential from `token_file` (requiring strict `0600`/`0400` mode on
    /// Unix) or `token_env`. Never reads plaintext tokens from config or `argv`.
    pub fn resolve_token(
        &self,
        env_overrides: &BTreeMap<String, String>,
    ) -> Result<Option<SecretToken>, String> {
        if let Some(ref raw_path) = self.token_file {
            use std::io::Read as _;
            let p = Path::new(raw_path.trim());
            let mut file = fs::File::open(p)
                .map_err(|e| format!("failed to open GitHub token_file '{}': {e}", p.display()))?;
            let meta = file
                .metadata()
                .map_err(|e| format!("failed to stat GitHub token_file '{}': {e}", p.display()))?;
            err_if(
                !meta.is_file(),
                format!("GitHub token_file '{}' is not a regular file", p.display()),
            )?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                err_if(
                    (mode & 0o077) != 0,
                    format!(
                        "GitHub token_file '{}' has unsafe permissions {mode:04o}; expected 0600 or 0400",
                        p.display()
                    ),
                )?;
            }
            let mut content = String::new();
            file.read_to_string(&mut content)
                .map_err(|e| format!("failed to read GitHub token_file '{}': {e}", p.display()))?;
            return SecretToken::new(content).map(Some);
        }

        let env_val = env_overrides
            .get(&self.token_env)
            .cloned()
            .or_else(|| std::env::var(&self.token_env).ok());
        match env_val {
            Some(v) if !v.trim().is_empty() => SecretToken::new(v).map(Some),
            _ => Ok(None),
        }
    }
}

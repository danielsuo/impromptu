//! Build-time commit metadata, repository URL normalization, `imp status` commit
//! formatting, and the `imp version` subcommand (`EngineCommand::Version`).

use super::{style, OutputFormat};
use clap::Args;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::OnceLock;

/// Default upstream GitHub repository URL used when constructing `/commit/<sha>` links.
pub const DEFAULT_REPO_URL: &str = "https://github.com/danielsuo/impromptu";
/// Environment variable overriding the upstream repository URL for commit links.
pub const ENV_IMP_REPO_URL: &str = "IMP_REPO_URL";

const MIN_COMMIT_SHA_LEN: usize = 7;
const MAX_COMMIT_SHA_LEN: usize = 40;
const MAX_REPO_URL_LEN: usize = 512;

static BIN_BUILD_COMMIT: OnceLock<(Option<&'static str>, Option<&'static str>)> = OnceLock::new();

/// CLI arguments for `imp version` (`EngineCommand::Version`).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionArgs {
    /// Print a single concise line: `<version>` or `<version> (<short-sha>)`.
    #[arg(long, conflicts_with_all = ["commit", "commit_url"])]
    pub short: bool,
    /// Print only the build commit SHA (exits non-zero in text mode if unavailable).
    #[arg(long, conflicts_with_all = ["short", "commit_url"])]
    pub commit: bool,
    /// Print only the commit URL (exits non-zero in text mode if unavailable).
    #[arg(long = "commit-url", conflicts_with_all = ["short", "commit"])]
    pub commit_url: bool,
}

/// Validated build commit identity and optional upstream commit link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// Clean 7–40 lowercase-hex commit SHA (never includes `-dirty`).
    pub sha: String,
    /// Compact prefix (up to 12 chars, via [`style::short_sha`]).
    pub short: String,
    /// Whether the build came from a dirty worktree.
    pub dirty: bool,
    /// Full `<repo_url>/commit/<sha>` URL (with `-dirty` stripped), if a valid repo URL resolved.
    pub url: Option<String>,
}

impl CommitInfo {
    /// Builds a [`CommitInfo`] from a raw commit spec (optionally ending in `-dirty`),
    /// an optional explicit dirty flag, and a normalized repository base URL.
    pub fn from_raw(raw: Option<&str>, dirty_flag: bool, repo_url: Option<&str>) -> Option<Self> {
        let (sha, suffix_dirty) = parse_commit_spec(raw?)?;
        let short = style::short_sha(sha).to_string();
        let url = repo_url.map(|base| format!("{base}/commit/{sha}"));
        Some(Self { sha: sha.to_string(), short, dirty: suffix_dirty || dirty_flag, url })
    }

    /// Returns `<short>` or `<short>-dirty` for human/plain display.
    pub fn display_short(&self) -> String {
        if self.dirty {
            format!("{}-dirty", self.short)
        } else {
            self.short.clone()
        }
    }

    /// Returns `<sha>` or `<sha>-dirty` for supervisor IPC stamping.
    pub fn stamp(&self) -> String {
        if self.dirty {
            format!("{}-dirty", self.sha)
        } else {
            self.sha.clone()
        }
    }

    /// Returns `true` when both commits share the same dirty flag and match
    /// (allowing a validated `>= 7`-char prefix match against a fuller SHA).
    pub fn matches(&self, other: &Self) -> bool {
        if self.dirty != other.dirty {
            return false;
        }
        let min_len = self.sha.len().min(other.sha.len());
        min_len >= MIN_COMMIT_SHA_LEN && self.sha[..min_len] == other.sha[..min_len]
    }
}

/// Combined CLI and active-triad commit view for `imp status`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusCommitSummary {
    pub effective: Option<CommitInfo>,
    pub cli: Option<CommitInfo>,
    pub running: Option<CommitInfo>,
    pub diverged: bool,
}

impl StatusCommitSummary {
    /// Resolves the effective commit shown by `imp status`, preferring the
    /// active running triad's commit when available and flagging CLI/triad drift.
    pub fn resolve(cli: Option<CommitInfo>, running: Option<CommitInfo>) -> Self {
        match (&cli, &running) {
            (Some(c), Some(r)) if c.matches(r) => {
                let effective = if r.sha.len() >= c.sha.len() { r.clone() } else { c.clone() };
                Self { effective: Some(effective), cli, running, diverged: false }
            }
            (Some(_), Some(r)) => {
                Self { effective: Some(r.clone()), cli, running, diverged: true }
            }
            (None, Some(r)) => Self { effective: Some(r.clone()), cli, running, diverged: false },
            (Some(c), None) => Self { effective: Some(c.clone()), cli, running, diverged: false },
            (None, None) => Self::default(),
        }
    }

    /// Inserts additive backwards-compatible commit fields into the top-level `imp status` JSON.
    pub fn insert_into_status_json(&self, obj: &mut Map<String, Value>) {
        obj.insert("commit".into(), json!(self.effective.as_ref().map(|c| c.sha.as_str())));
        obj.insert("commit_short".into(), json!(self.effective.as_ref().map(|c| c.short.as_str())));
        obj.insert(
            "commit_url".into(),
            json!(self.effective.as_ref().and_then(|c| c.url.as_deref())),
        );
        obj.insert("commit_dirty".into(), json!(self.effective.as_ref().is_some_and(|c| c.dirty)));
        obj.insert("cli_commit".into(), json!(self.cli.as_ref().map(|c| c.sha.as_str())));
    }

    /// Formats the compact `Commit` row inside the `imp status` human card.
    pub fn format_card_row(&self, t: style::Theme) -> String {
        let g = t.glyphs();
        if self.diverged {
            if let (Some(ref srv), Some(ref cli)) = (&self.running, &self.cli) {
                return format!(
                    "{} {} {} {} {}",
                    format_styled_short(srv, t),
                    t.dim("(running)"),
                    t.dim(g.dot),
                    t.warn("cli"),
                    format_styled_short(cli, t),
                );
            }
        }
        let Some(ref eff) = self.effective else {
            return format!("{} {}", t.dim(g.dot), t.dim("unknown"));
        };
        if self.running.is_some() && self.cli.is_none() {
            format!("{} {}", format_styled_short(eff, t), t.dim("(running)"))
        } else {
            format_styled_short(eff, t)
        }
    }

    /// Formats untruncated commit URL line(s) printed directly below the `imp status`
    /// card so 86-char GitHub URLs are never clipped by `Theme::card`'s width cap.
    pub fn format_human_link_lines(&self, t: style::Theme) -> Vec<String> {
        let g = t.glyphs();
        let mut lines = Vec::new();
        if self.diverged {
            if let Some(url) = self.running.as_ref().and_then(|c| c.url.as_deref()) {
                lines.push(format!(
                    "  {} {} {}",
                    t.dim(g.dot),
                    t.dim("Running commit:"),
                    t.link(&t.accent(url), url),
                ));
            }
            if let Some(url) = self.cli.as_ref().and_then(|c| c.url.as_deref()) {
                lines.push(format!(
                    "  {} {} {}",
                    t.dim(g.dot),
                    t.dim("CLI commit:    "),
                    t.link(&t.accent(url), url),
                ));
            }
            return lines;
        }
        if let Some(url) = self.effective.as_ref().and_then(|c| c.url.as_deref()) {
            lines.push(format!(
                "  {} {} {}",
                t.dim(g.dot),
                t.dim("Commit:"),
                t.link(&t.accent(url), url),
            ));
        }
        lines
    }

    /// Formats plain-text (ANSI/OSC-free) `Commit:` line(s) for `imp status`.
    pub fn format_plain_lines(&self) -> Vec<String> {
        if self.diverged {
            if let (Some(ref srv), Some(ref cli)) = (&self.running, &self.cli) {
                return vec![
                    format!("Commit:    {} (running)", format_plain_commit(srv)),
                    format!("  cli commit: {}", format_plain_commit(cli)),
                ];
            }
        }
        let Some(ref eff) = self.effective else {
            return vec!["Commit:    unknown".to_string()];
        };
        if self.running.is_some() && self.cli.is_none() {
            vec![format!("Commit:    {} (running)", format_plain_commit(eff))]
        } else {
            vec![format!("Commit:    {}", format_plain_commit(eff))]
        }
    }
}

/// Structured output emitted by `imp version [--json|--agent]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VersionReport {
    pub package: String,
    pub version: String,
    pub commit: Option<String>,
    pub commit_short: Option<String>,
    pub commit_url: Option<String>,
    pub dirty: bool,
    pub build_time: Option<String>,
    pub profile: String,
    pub target: Option<String>,
    pub os: String,
    pub arch: String,
    pub rustc: Option<String>,
    pub exe_path: Option<String>,
    pub features: Vec<String>,
    pub builtin_packages: Vec<String>,
}

/// Records compile-time commit stamps captured by the leaf `imp` binary (for
/// build systems that attach `rustc_env_files` only to the binary target).
pub fn set_build_commit(commit: Option<&'static str>, dirty: Option<&'static str>) {
    let commit = commit.and_then(non_empty);
    let dirty = dirty.and_then(non_empty);
    if commit.is_some() || dirty.is_some() {
        let _ = BIN_BUILD_COMMIT.set((commit, dirty));
    }
    #[cfg(feature = "pkg-services")]
    impromptu_services::auto_update::set_build_commit(commit);
}

fn non_empty(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn first_non_empty<'a>(candidates: &[Option<&'a str>]) -> Option<&'a str> {
    candidates.iter().copied().flatten().find_map(non_empty)
}

fn sanitize_single_line(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.and_then(non_empty)?;
    (!trimmed.chars().any(char::is_control)).then(|| trimmed.to_string())
}

fn parse_truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Returns `true` when `raw` is 7–40 lowercase ASCII hexadecimal characters.
pub fn is_valid_commit_sha(raw: &str) -> bool {
    (MIN_COMMIT_SHA_LEN..=MAX_COMMIT_SHA_LEN).contains(&raw.len())
        && raw.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parses a validated 7–40 lowercase-hex commit SHA with an optional `-dirty` suffix.
pub fn parse_commit_spec(raw: &str) -> Option<(&str, bool)> {
    let trimmed = raw.trim();
    let (sha, dirty) = match trimmed.strip_suffix("-dirty") {
        Some(base) => (base, true),
        None => (trimmed, false),
    };
    is_valid_commit_sha(sha).then_some((sha, dirty))
}

fn is_dot_segment(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "." | ".." | "%2e" | "%2e%2e" | ".%2e" | "%2e."
    )
}

/// Normalizes an upstream repository URL into a canonical `https://<host>[:port]/<path>`
/// base suitable for appending `/commit/<sha>`.
///
/// Strips trailing `/` and a trailing `.git` suffix. Rejects non-`https://` schemes,
/// embedded credentials, queries, fragments, whitespace, control characters,
/// backslashes, port `0`, literal or percent-encoded dot-segments (including
/// any exposed by stripping `.git`), and empty repository paths.
pub fn normalize_repo_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_REPO_URL_LEN
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let after_scheme = trimmed
        .get(..8)
        .filter(|p| p.eq_ignore_ascii_case("https://"))
        .and_then(|_| trimmed.get(8..))?;
    if let Some((_, raw_path)) = after_scheme.split_once('/') {
        if raw_path.split('/').any(is_dot_segment) {
            return None;
        }
    }
    let mut url = reqwest::Url::parse(trimmed).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
        || url.port_or_known_default().unwrap_or(443) == 0
    {
        return None;
    }
    let stripped_slashes = url.path().trim_end_matches('/');
    let stripped_git = stripped_slashes.strip_suffix(".git").unwrap_or(stripped_slashes);
    let last_seg = stripped_git.rsplit('/').next().unwrap_or("");
    if stripped_git.is_empty() || last_seg.is_empty() {
        return None;
    }
    if stripped_git
        .strip_prefix('/')
        .is_none_or(|p| p.split('/').any(|seg| seg.is_empty() || is_dot_segment(seg)))
    {
        return None;
    }
    let clean_path = stripped_git.to_string();
    url.set_path(&clean_path);
    if url.path().ends_with('/') {
        return None;
    }
    Some(url.to_string())
}

/// Resolves the normalized upstream repository URL from explicit precedence:
/// runtime `IMP_REPO_URL` -> configured `install.toml` -> compile-time `IMP_REPO_URL`
/// -> [`DEFAULT_REPO_URL`].
///
/// An explicit non-empty but invalid value fails closed to `None` rather than
/// linking a private fork or local `file://` checkout to the default repository.
pub fn resolve_repo_url_from(
    env_repo_url: Option<&str>,
    configured_repo_url: Option<&str>,
    compile_repo_url: Option<&str>,
) -> Option<String> {
    if let Some(raw) = first_non_empty(&[env_repo_url, configured_repo_url, compile_repo_url]) {
        return normalize_repo_url(raw);
    }
    Some(DEFAULT_REPO_URL.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConfiguredRepoUrl {
    Absent,
    #[cfg(feature = "pkg-services")]
    Url(String),
    #[cfg(feature = "pkg-services")]
    Invalid,
}

fn resolve_repo_url_with_config(
    env_repo_url: Option<&str>,
    configured: ConfiguredRepoUrl,
    compile_repo_url: Option<&str>,
) -> Option<String> {
    if let Some(raw) = env_repo_url.and_then(non_empty) {
        return normalize_repo_url(raw);
    }
    match configured {
        #[cfg(feature = "pkg-services")]
        ConfiguredRepoUrl::Invalid => None,
        #[cfg(feature = "pkg-services")]
        ConfiguredRepoUrl::Url(url) => normalize_repo_url(&url),
        ConfiguredRepoUrl::Absent => resolve_repo_url_from(None, None, compile_repo_url),
    }
}

/// Resolves the upstream repository URL for the current process and optional `config.toml`.
pub fn resolve_repo_url(config_path: Option<&Path>) -> Option<String> {
    let env_url = std::env::var(ENV_IMP_REPO_URL).ok();
    let configured = configured_repo_url_from_install_meta(config_path);
    resolve_repo_url_with_config(env_url.as_deref(), configured, option_env!("IMP_REPO_URL"))
}

#[cfg(feature = "pkg-services")]
fn configured_repo_url_from_install_meta(config_path: Option<&Path>) -> ConfiguredRepoUrl {
    use impromptu_services::auto_update::{
        load_install_metadata, DEFAULT_GITHUB_RELEASE_REPO, INSTALL_METADATA_FILENAME,
    };
    let Some(cfg) = config_path.filter(|p| p.file_name().is_some()) else {
        return ConfiguredRepoUrl::Absent;
    };
    let meta_path = cfg.with_file_name(INSTALL_METADATA_FILENAME);
    let meta = match load_install_metadata(&meta_path) {
        Ok(Some(meta)) => meta,
        Ok(None) => return ConfiguredRepoUrl::Absent,
        // Fail closed on invalid/unreadable install.toml instead of silently
        // linking commits to DEFAULT_REPO_URL (without failing status/version).
        Err(_) => return ConfiguredRepoUrl::Invalid,
    };
    if let Some(git_url) = meta.git_url.as_deref().and_then(non_empty) {
        return ConfiguredRepoUrl::Url(git_url.to_string());
    }
    let Some(repo) = non_empty(&meta.repo).map(|r| r.trim_matches('/')) else {
        return ConfiguredRepoUrl::Absent;
    };
    // Avoid letting the serde-default `repo` shadow a compile-time IMP_REPO_URL.
    if repo == DEFAULT_GITHUB_RELEASE_REPO {
        return ConfiguredRepoUrl::Absent;
    }
    ConfiguredRepoUrl::Url(format!("https://github.com/{repo}"))
}

#[cfg(not(feature = "pkg-services"))]
fn configured_repo_url_from_install_meta(_config_path: Option<&Path>) -> ConfiguredRepoUrl {
    ConfiguredRepoUrl::Absent
}

#[cfg(feature = "pkg-services")]
fn services_build_git_sha() -> Option<String> {
    impromptu_services::auto_update::BuildInfo::default().git_sha
}

#[cfg(not(feature = "pkg-services"))]
fn services_build_git_sha() -> Option<String> {
    None
}

fn raw_build_commit_and_dirty() -> (Option<String>, bool) {
    let bin = BIN_BUILD_COMMIT.get().copied().unwrap_or((None, None));
    // Reuse `impromptu_services::auto_update::BuildInfo` for `IMP_GIT_SHA` (single
    // cross-crate owner) while `imp/build.rs` folds `IMP_GIT_SHA`, `IMP_BUILD_COMMIT`,
    // `IMP_BUILD_SHA`, and `git rev-parse HEAD` into `IMP_BUILD_COMMIT`.
    let services_sha = services_build_git_sha();
    let commit = first_non_empty(&[
        services_sha.as_deref(),
        bin.0,
        option_env!("IMP_BUILD_COMMIT"),
    ])
    .map(str::to_string);
    let dirty_raw = first_non_empty(&[bin.1, option_env!("IMP_BUILD_DIRTY")]);
    (commit, parse_truthy(dirty_raw))
}

/// Returns this binary's validated compile-time [`CommitInfo`], or `None` when unstamped.
pub fn build_commit_info(repo_url: Option<&str>) -> Option<CommitInfo> {
    let (raw, dirty) = raw_build_commit_and_dirty();
    CommitInfo::from_raw(raw.as_deref(), dirty, repo_url)
}

/// Returns this binary's validated `<sha>` or `<sha>-dirty` stamp for supervisor IPC.
pub fn build_commit_stamp() -> Option<String> {
    build_commit_info(None).map(|c| c.stamp())
}

/// Returns the sorted list of compiled-in Cargo features (`ui` also honors a
/// leaf-binary-attached [`crate::UiBackend`] for headless-library builds).
pub fn compiled_features(has_ui_backend: bool) -> Vec<String> {
    let mut features = vec![
        #[cfg(feature = "pkg-acp")]
        "pkg-acp",
        #[cfg(feature = "pkg-agents")]
        "pkg-agents",
        #[cfg(feature = "pkg-automations")]
        "pkg-automations",
        #[cfg(feature = "pkg-claude")]
        "pkg-claude",
        #[cfg(feature = "pkg-codemode")]
        "pkg-codemode",
        #[cfg(feature = "pkg-codex")]
        "pkg-codex",
        #[cfg(feature = "pkg-compaction")]
        "pkg-compaction",
        #[cfg(feature = "pkg-computer")]
        "pkg-computer",
        #[cfg(feature = "pkg-cos")]
        "pkg-cos",
        #[cfg(feature = "pkg-diff")]
        "pkg-diff",
        #[cfg(feature = "pkg-feedback")]
        "pkg-feedback",
        #[cfg(feature = "pkg-flywheel")]
        "pkg-flywheel",
        #[cfg(feature = "pkg-fs")]
        "pkg-fs",
        #[cfg(feature = "pkg-gemini")]
        "pkg-gemini",
        #[cfg(feature = "pkg-github")]
        "pkg-github",
        #[cfg(feature = "pkg-grok")]
        "pkg-grok",
        #[cfg(feature = "pkg-insights")]
        "pkg-insights",
        #[cfg(feature = "pkg-knowledge")]
        "pkg-knowledge",
        #[cfg(feature = "pkg-mcp")]
        "pkg-mcp",
        #[cfg(feature = "pkg-models")]
        "pkg-models",
        #[cfg(feature = "pkg-net")]
        "pkg-net",
        #[cfg(feature = "pkg-permissions")]
        "pkg-permissions",
        #[cfg(feature = "pkg-postgres-store")]
        "pkg-postgres-store",
        #[cfg(feature = "pkg-services")]
        "pkg-services",
        #[cfg(feature = "pkg-shell")]
        "pkg-shell",
        #[cfg(feature = "pkg-skills")]
        "pkg-skills",
        #[cfg(feature = "pkg-slack")]
        "pkg-slack",
        #[cfg(feature = "pkg-speech2text")]
        "pkg-speech2text",
        #[cfg(feature = "pkg-store")]
        "pkg-store",
        #[cfg(feature = "pkg-store-http")]
        "pkg-store-http",
        #[cfg(feature = "pkg-swarm")]
        "pkg-swarm",
        #[cfg(feature = "pkg-tape")]
        "pkg-tape",
        #[cfg(feature = "pkg-tasks")]
        "pkg-tasks",
        #[cfg(feature = "pkg-telemetry")]
        "pkg-telemetry",
        #[cfg(feature = "pkg-turn")]
        "pkg-turn",
        #[cfg(feature = "pkg-workbench")]
        "pkg-workbench",
        #[cfg(feature = "pkg-workspace")]
        "pkg-workspace",
    ];
    if cfg!(feature = "ui") || has_ui_backend {
        features.push("ui");
    }
    features.sort_unstable();
    features.into_iter().map(str::to_string).collect()
}

/// Collects the current process's [`VersionReport`].
pub fn collect_version_report(cfg: Option<&Path>, has_ui_backend: bool) -> VersionReport {
    let config_path = crate::pkg::PkgPaths::resolve(cfg).config_path;
    let repo_url = resolve_repo_url(Some(&config_path));
    let commit = build_commit_info(repo_url.as_deref());
    let default_profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let profile = sanitize_single_line(option_env!("IMP_BUILD_PROFILE"))
        .unwrap_or_else(|| default_profile.to_string());
    VersionReport {
        package: env!("CARGO_PKG_NAME").to_string(),
        version: crate::build_version().to_string(),
        commit: commit.as_ref().map(|c| c.sha.clone()),
        commit_short: commit.as_ref().map(|c| c.short.clone()),
        commit_url: commit.as_ref().and_then(|c| c.url.clone()),
        dirty: commit.as_ref().is_some_and(|c| c.dirty),
        build_time: sanitize_single_line(option_env!("IMP_BUILD_TIMESTAMP")),
        profile,
        target: sanitize_single_line(option_env!("IMP_BUILD_TARGET")),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        rustc: sanitize_single_line(option_env!("IMP_BUILD_RUSTC")),
        exe_path: std::env::current_exe().ok().map(|p| p.display().to_string()),
        features: compiled_features(has_ui_backend),
        builtin_packages: crate::builtins::OSS_BUILTIN_PLUGIN_NAMES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    }
}

fn format_styled_short(info: &CommitInfo, t: style::Theme) -> String {
    let sha_styled = t.code(&info.short);
    let linked = match info.url.as_deref() {
        Some(url) => t.link(&sha_styled, url),
        None => sha_styled,
    };
    if info.dirty {
        format!("{linked}{}", t.warn("-dirty"))
    } else {
        linked
    }
}

fn format_plain_commit(info: &CommitInfo) -> String {
    match info.url.as_deref() {
        Some(url) => format!("{} {url}", info.display_short()),
        None => info.display_short(),
    }
}

fn format_json_for_output<T: Serialize>(value: &T, fmt: OutputFormat) -> Result<String, String> {
    if fmt == OutputFormat::Jsonl {
        serde_json::to_string(value).map_err(|e| e.to_string())
    } else {
        style::format_json(value)
    }
}

/// Renders `imp version` output for `args`, `fmt`, and `theme` without a trailing newline.
pub fn render_version_output(
    report: &VersionReport,
    args: &VersionArgs,
    fmt: OutputFormat,
    theme: style::Theme,
) -> Result<String, String> {
    let as_json = matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl);
    if args.short {
        if as_json {
            return format_json_for_output(
                &json!({
                    "version": report.version,
                    "commit_short": report.commit_short,
                    "dirty": report.dirty,
                }),
                fmt,
            );
        }
        return Ok(match report.commit_short.as_deref() {
            Some(short) if report.dirty => format!("{} ({short}-dirty)", report.version),
            Some(short) => format!("{} ({short})", report.version),
            None => report.version.clone(),
        });
    }
    if args.commit {
        if as_json {
            return format_json_for_output(
                &json!({ "commit": report.commit, "dirty": report.dirty }),
                fmt,
            );
        }
        return report
            .commit
            .clone()
            .ok_or_else(|| "build commit SHA is unavailable".to_string());
    }
    if args.commit_url {
        if as_json {
            return format_json_for_output(&json!({ "commit_url": report.commit_url }), fmt);
        }
        return report
            .commit_url
            .clone()
            .ok_or_else(|| "build commit URL is unavailable".to_string());
    }
    if as_json {
        return format_json_for_output(report, fmt);
    }
    if theme.is_human() {
        Ok(render_version_human(report, theme))
    } else {
        Ok(render_version_plain(report))
    }
}

fn render_version_human(report: &VersionReport, t: style::Theme) -> String {
    let g = t.glyphs();
    let path_max = t.columns.saturating_sub(20).max(20);
    let commit_row = match (report.commit.as_deref(), report.commit_short.as_deref()) {
        (Some(full), Some(short)) => {
            let info = CommitInfo {
                sha: full.to_string(),
                short: short.to_string(),
                dirty: report.dirty,
                url: report.commit_url.clone(),
            };
            let head = format_styled_short(&info, t);
            if full.len() > short.len() {
                format!("{head} {}", t.dim(&format!("({full})")))
            } else {
                head
            }
        }
        _ => format!("{} {}", t.dim(g.dot), t.dim("unknown")),
    };
    let dirty_row = if report.commit.is_none() {
        t.dim("unknown")
    } else if report.dirty {
        t.warn("yes")
    } else {
        t.ok("no")
    };
    let built_row = report
        .build_time
        .as_deref()
        .map_or_else(|| t.dim("unknown"), |v| t.dim(v));
    let target_row = match report.target.as_deref() {
        Some(triple) => format!("{} {}", t.code(triple), t.dim(&format!("({}/{})", report.os, report.arch))),
        None => t.code(&format!("{}/{}", report.os, report.arch)),
    };
    let rustc_row = report.rustc.as_deref().map_or_else(|| t.dim("unknown"), |v| t.dim(v));
    let has_ui = report.features.iter().any(|f| f == "ui");
    let pkg_feat_count = report.features.iter().filter(|f| f.starts_with("pkg-")).count();
    let feat_summary = if report.features.is_empty() {
        t.dim("none")
    } else if has_ui {
        t.dim(&format!(
            "ui, {pkg_feat_count} pkg features ({} builtin packages)",
            report.builtin_packages.len()
        ))
    } else {
        t.dim(&format!(
            "{} enabled ({} builtin packages)",
            report.features.len(),
            report.builtin_packages.len()
        ))
    };
    let binary_row = report
        .exe_path
        .as_deref()
        .map_or_else(|| t.dim("unknown"), |p| t.accent(&t.fit_path(p, path_max)));
    let badge = t.dim(&format!("v{}", report.version));
    let rows = [
        ("Version", t.bold(&report.version)),
        ("Commit", commit_row),
        ("Dirty", dirty_row),
        ("Built", built_row),
        ("Profile", t.code(&report.profile)),
        ("Target", target_row),
        ("Rustc", rustc_row),
        ("Features", feat_summary),
        ("Binary", binary_row),
    ];
    let mut lines = vec![t.card("imp version", Some(&badge), &rows)];
    if let Some(url) = report.commit_url.as_deref() {
        lines.push(format!(
            "  {} {} {}",
            t.dim(g.dot),
            t.dim("Commit:"),
            t.link(&t.accent(url), url),
        ));
    }
    if !report.features.is_empty() {
        lines.push(format!(
            "  {} {} {}",
            t.dim(g.dot),
            t.dim("Features:"),
            t.dim(&report.features.join(", ")),
        ));
    }
    lines.join("\n")
}

fn render_version_plain(report: &VersionReport) -> String {
    let commit_line = match report.commit.as_deref() {
        Some(full) if report.dirty => format!("{full}-dirty"),
        Some(full) => full.to_string(),
        None => "unknown".to_string(),
    };
    let dirty_line = if report.commit.is_none() {
        "unknown"
    } else if report.dirty {
        "true"
    } else {
        "false"
    };
    let target_line = match report.target.as_deref() {
        Some(triple) => format!("{triple} ({}/{})", report.os, report.arch),
        None => format!("{}/{}", report.os, report.arch),
    };
    let features_line = if report.features.is_empty() {
        "none".to_string()
    } else {
        report.features.join(", ")
    };
    let packages_line = if report.builtin_packages.is_empty() {
        "none".to_string()
    } else {
        report.builtin_packages.join(", ")
    };
    let mut lines = vec![
        format!("Version:    {}", report.version),
        format!("Commit:     {commit_line}"),
    ];
    if let Some(url) = report.commit_url.as_deref() {
        lines.push(format!("Commit URL: {url}"));
    }
    lines.extend([
        format!("Dirty:      {dirty_line}"),
        format!("Built:      {}", report.build_time.as_deref().unwrap_or("unknown")),
        format!("Profile:    {}", report.profile),
        format!("Target:     {target_line}"),
        format!("Rustc:      {}", report.rustc.as_deref().unwrap_or("unknown")),
        format!("Binary:     {}", report.exe_path.as_deref().unwrap_or("unknown")),
        format!("Features:   {features_line}"),
        format!("Packages:   {packages_line}"),
    ]);
    lines.join("\n")
}

/// Executes `imp version [--short|--commit|--commit-url] [--json|--agent]`.
pub fn run_version_command(
    args: &VersionArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
    has_ui_backend: bool,
) -> Result<(), String> {
    let report = collect_version_report(cfg, has_ui_backend);
    let rendered = render_version_output(&report, args, fmt, style::Theme::stdout())?;
    println!("{rendered}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::style::{strip_ansi, truncate_visible, visible_width, OutputMode, Theme};

    const FULL_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER_SHA: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn sample_report(commit: Option<CommitInfo>) -> VersionReport {
        VersionReport {
            package: "impromptu".into(),
            version: "0.0.2610".into(),
            commit: commit.as_ref().map(|c| c.sha.clone()),
            commit_short: commit.as_ref().map(|c| c.short.clone()),
            commit_url: commit.as_ref().and_then(|c| c.url.clone()),
            dirty: commit.as_ref().is_some_and(|c| c.dirty),
            build_time: Some("2026-12-30T19:23:34Z".into()),
            profile: "release-fast".into(),
            target: Some("aarch64-apple-darwin".into()),
            os: "macos".into(),
            arch: "aarch64".into(),
            rustc: Some("rustc 1.101.0 (abc123456 2026-12-01)".into()),
            exe_path: Some("/usr/local/bin/imp".into()),
            features: vec!["pkg-store".into(), "ui".into()],
            builtin_packages: vec!["store".into()],
        }
    }

    #[test]
    fn commit_info_validates_full_short_dirty_and_rejects_invalid() {
        let full = CommitInfo::from_raw(Some(FULL_SHA), false, Some(DEFAULT_REPO_URL)).unwrap();
        assert_eq!(full.sha, FULL_SHA);
        assert_eq!(full.short, "0123456789ab");
        assert!(!full.dirty);
        assert_eq!(full.display_short(), "0123456789ab");
        assert_eq!(full.stamp(), FULL_SHA);
        assert_eq!(
            full.url.as_deref(),
            Some("https://github.com/danielsuo/impromptu/commit/0123456789abcdef0123456789abcdef01234567")
        );

        let short = CommitInfo::from_raw(Some("  abc1234  "), false, Some(DEFAULT_REPO_URL)).unwrap();
        assert_eq!(short.sha, "abc1234");
        assert_eq!(short.short, "abc1234");
        assert_eq!(
            short.url.as_deref(),
            Some("https://github.com/danielsuo/impromptu/commit/abc1234")
        );

        let dirty = CommitInfo::from_raw(
            Some(&format!("{FULL_SHA}-dirty")),
            false,
            Some(DEFAULT_REPO_URL),
        )
        .unwrap();
        assert_eq!(dirty.sha, FULL_SHA);
        assert_eq!(dirty.short, "0123456789ab");
        assert!(dirty.dirty);
        assert_eq!(dirty.display_short(), "0123456789ab-dirty");
        assert_eq!(dirty.stamp(), format!("{FULL_SHA}-dirty"));
        assert_eq!(dirty.url, full.url, "dirty suffix must be stripped from commit URL");

        let dirty_env = CommitInfo::from_raw(Some(FULL_SHA), true, Some(DEFAULT_REPO_URL)).unwrap();
        assert_eq!(dirty_env, dirty);

        assert!(CommitInfo::from_raw(None, false, Some(DEFAULT_REPO_URL)).is_none());
        for bad in [
            "",
            "   ",
            "abc123",
            "0123456789abcdef0123456789abcdef012345678",
            "0123456789ABCDEF",
            "unknown",
            "v0.4.3",
            "../etc/passwd",
            "abc1234-dirty-dirty",
            "abc1234-extra",
            "-dirty",
            "abc123g",
        ] {
            assert!(
                CommitInfo::from_raw(Some(bad), false, Some(DEFAULT_REPO_URL)).is_none(),
                "expected None for {bad:?}"
            );
        }
    }

    #[test]
    fn repo_url_normalization_and_fail_closed_precedence() {
        assert_eq!(
            normalize_repo_url("  https://github.com/danielsuo/impromptu.git/  ").as_deref(),
            Some(DEFAULT_REPO_URL)
        );
        assert_eq!(
            normalize_repo_url("https://github.com/acme/fork///").as_deref(),
            Some("https://github.com/acme/fork")
        );
        assert_eq!(
            normalize_repo_url("https://ghe.example.com:8443/org/sub/repo.git").as_deref(),
            Some("https://ghe.example.com:8443/org/sub/repo")
        );
        for bad in [
            "",
            "   ",
            "http://github.com/acme/fork",
            "file:///tmp/repo",
            "javascript:alert(1)",
            "git@github.com:acme/fork.git",
            "https://user:pass@github.com/acme/fork",
            "https://token@github.com/acme/fork",
            "https://github.com/acme/fork?token=1",
            "https://github.com/acme/fork#frag",
            "https://github.com/acme/fork\x07",
            "https://github.com/acme/fork with space",
            "https://github.com\\acme\\fork",
            "https://github.com:0/acme/fork",
            "https://github.com/",
            "https://github.com/.git",
            "https://github.com/acme/.git",
            "https://github.com/acme//fork",
            "https://github.com//acme/fork",
            "https://github.com/acme/../fork",
            "https://github.com/acme/...git",
            "https://github.com/acme/..git",
            "https://github.com/acme/%2e%2e/fork",
            "https://github.com/acme/%2E/fork",
            "https://github.com/acme/.%2e/fork",
            "https://github.com/acme/%2e./fork",
            "https://github.com/acme/%2e%2e.git",
        ] {
            assert_eq!(normalize_repo_url(bad), None, "expected None for {bad:?}");
        }

        assert_eq!(resolve_repo_url_from(None, None, None).as_deref(), Some(DEFAULT_REPO_URL));
        assert_eq!(
            resolve_repo_url_from(
                Some("https://github.com/env/repo.git"),
                Some("https://github.com/cfg/repo"),
                Some("https://github.com/build/repo"),
            )
            .as_deref(),
            Some("https://github.com/env/repo")
        );
        assert_eq!(
            resolve_repo_url_from(Some("  "), Some("https://github.com/cfg/repo/"), None).as_deref(),
            Some("https://github.com/cfg/repo")
        );
        // Explicit invalid or local file:// URL fails closed instead of falling back to default.
        assert_eq!(
            resolve_repo_url_from(Some("file:///tmp/local"), Some("https://github.com/cfg/repo"), None),
            None
        );
        assert_eq!(resolve_repo_url_from(None, Some("file:///tmp/local"), None), None);
    }

    #[test]
    fn status_commit_summary_handles_match_mismatch_missing_and_osc8() {
        let full = CommitInfo::from_raw(Some(FULL_SHA), false, Some(DEFAULT_REPO_URL)).unwrap();
        let prefix =
            CommitInfo::from_raw(Some(&FULL_SHA[..10]), false, Some(DEFAULT_REPO_URL)).unwrap();
        let other = CommitInfo::from_raw(Some(OTHER_SHA), false, Some(DEFAULT_REPO_URL)).unwrap();
        let dirty = CommitInfo::from_raw(Some(FULL_SHA), true, Some(DEFAULT_REPO_URL)).unwrap();
        let full_url = full.url.as_deref().unwrap();

        // Prefix match with same dirty flag collapses to the fuller SHA.
        let matched = StatusCommitSummary::resolve(Some(full.clone()), Some(prefix));
        assert!(!matched.diverged);
        assert_eq!(matched.effective.as_ref().unwrap().sha, FULL_SHA);
        assert_eq!(
            matched.format_plain_lines(),
            vec![format!("Commit:    0123456789ab {full_url}")]
        );

        // TTY Human mode uses OSC 8 links while keeping card borders aligned <= 80 cols
        // and printing the full 86-char URL untruncated below the card.
        let tty = Theme::new(OutputMode::Human, false, 80, true);
        let card = tty.card("imp status", Some("v0.0.2610"), &[("Commit", matched.format_card_row(tty))]);
        assert!(card.contains("\x1b]8;;") && card.contains("\x1b]8;;\x1b\\"), "card={card:?}");
        let card_widths: Vec<usize> = card.lines().map(visible_width).collect();
        assert!(card_widths[0] <= 80 && card_widths.iter().all(|&w| w == card_widths[0]));
        let link_lines = matched.format_human_link_lines(tty);
        assert_eq!(link_lines.len(), 1);
        assert!(strip_ansi(&link_lines[0]).contains(full_url));

        // Truncating inside an OSC 8 link closes it cleanly.
        let linked = tty.link("0123456789ab", full_url);
        let cut = truncate_visible(&linked, 6);
        assert_eq!(strip_ansi(&cut), "012...");
        assert!(cut.ends_with("\x1b]8;;\x1b\\"), "unclosed OSC 8: {cut:?}");

        // Non-TTY forced-color emits zero OSC 8; Plain emits zero ANSI and zero OSC 8.
        let piped_color = Theme::new(OutputMode::Human, true, 80, false);
        assert!(!matched.format_card_row(piped_color).contains("\x1b]8;"));
        assert!(!matched.format_human_link_lines(piped_color)[0].contains("\x1b]8;"));
        let plain = Theme::new(OutputMode::Plain, true, 80, false);
        assert!(!matched.format_card_row(plain).contains('\x1b'));
        assert!(!matched.format_plain_lines()[0].contains('\x1b'));

        // Same SHA with different dirty flag counts as diverged.
        let dirty_drift = StatusCommitSummary::resolve(Some(dirty), Some(full.clone()));
        assert!(dirty_drift.diverged);

        // Differing running vs CLI commits shows both clearly and puts running in top-level JSON.
        let diff = StatusCommitSummary::resolve(Some(other.clone()), Some(full.clone()));
        assert!(diff.diverged);
        let diff_plain = diff.format_plain_lines();
        assert_eq!(diff_plain.len(), 2);
        assert!(diff_plain[0].contains("0123456789ab") && diff_plain[0].contains("(running)"));
        assert!(diff_plain[1].contains("fedcba987654") && diff_plain[1].contains(other.url.as_deref().unwrap()));
        assert_eq!(diff.format_human_link_lines(piped_color).len(), 2);
        let mut obj = Map::new();
        obj.insert("cli_version".into(), json!("0.0.2610"));
        diff.insert_into_status_json(&mut obj);
        assert_eq!(obj["cli_version"], "0.0.2610");
        assert_eq!(obj["commit"], FULL_SHA);
        assert_eq!(obj["commit_short"], "0123456789ab");
        assert_eq!(obj["commit_url"], full_url);
        assert_eq!(obj["commit_dirty"], false);
        assert_eq!(obj["cli_commit"], OTHER_SHA);

        // Missing commit emits null JSON fields and zero `/commit/` URLs.
        let missing = StatusCommitSummary::resolve(None, None);
        assert_eq!(missing.format_plain_lines(), vec!["Commit:    unknown"]);
        assert!(missing.format_human_link_lines(tty).is_empty());
        let mut mobj = Map::new();
        missing.insert_into_status_json(&mut mobj);
        assert!(mobj["commit"].is_null());
        assert!(mobj["commit_short"].is_null());
        assert!(mobj["commit_url"].is_null());
        assert_eq!(mobj["commit_dirty"], false);
        assert!(mobj["cli_commit"].is_null());
    }

    #[test]
    fn version_rendering_covers_human_plain_json_and_field_flags() {
        let dirty = CommitInfo::from_raw(Some(FULL_SHA), true, Some(DEFAULT_REPO_URL)).unwrap();
        let full_url = dirty.url.clone().unwrap();
        let rep = sample_report(Some(dirty));
        let plain = Theme::new(OutputMode::Plain, true, 80, false);
        let human_ascii = Theme::new(OutputMode::Human, false, 80, false);

        let p = render_version_output(&rep, &VersionArgs::default(), OutputFormat::Text, plain).unwrap();
        assert!(!p.contains('\x1b'));
        assert!(p.contains(&format!("Commit:     {FULL_SHA}-dirty")));
        assert!(p.contains(&format!("Commit URL: {full_url}")));
        assert!(p.contains("Dirty:      true"));
        assert!(p.contains("Profile:    release-fast"));
        assert!(p.contains("Features:   pkg-store, ui"));
        assert!(p.contains("Packages:   store"));

        let h = render_version_output(&rep, &VersionArgs::default(), OutputFormat::Text, human_ascii).unwrap();
        let h_plain = strip_ansi(&h);
        assert!(h_plain.is_ascii(), "expected ASCII:\n{h_plain}");
        assert!(h_plain.contains(&full_url), "expected untruncated URL:\n{h_plain}");
        let card_lines: Vec<&str> =
            h_plain.lines().filter(|l| l.starts_with('+') || l.starts_with('|')).collect();
        let w0 = card_lines[0].len();
        assert!(w0 <= 80 && card_lines.iter().all(|l| l.len() == w0), "jagged:\n{h_plain}");

        assert_eq!(
            render_version_output(
                &rep,
                &VersionArgs { short: true, ..Default::default() },
                OutputFormat::Text,
                plain,
            )
            .unwrap(),
            "0.0.2610 (0123456789ab-dirty)"
        );
        assert_eq!(
            render_version_output(
                &rep,
                &VersionArgs { commit: true, ..Default::default() },
                OutputFormat::Text,
                plain,
            )
            .unwrap(),
            FULL_SHA
        );
        assert_eq!(
            render_version_output(
                &rep,
                &VersionArgs { commit_url: true, ..Default::default() },
                OutputFormat::Text,
                plain,
            )
            .unwrap(),
            full_url
        );

        let j: Value = serde_json::from_str(
            &render_version_output(&rep, &VersionArgs::default(), OutputFormat::Jsonl, plain).unwrap(),
        )
        .unwrap();
        assert_eq!(j["version"], "0.0.2610");
        assert_eq!(j["commit"], FULL_SHA);
        assert_eq!(j["commit_short"], "0123456789ab");
        assert_eq!(j["commit_url"], full_url);
        assert_eq!(j["dirty"], true);
        assert_eq!(j["profile"], "release-fast");
        assert_eq!(j["features"], json!(["pkg-store", "ui"]));

        // Unstamped report: zero broken links; --commit/--commit-url fail in text, return null in JSON.
        let unstamped = sample_report(None);
        let up = render_version_output(&unstamped, &VersionArgs::default(), OutputFormat::Text, plain).unwrap();
        assert!(!up.contains("/commit/") && !up.contains("Commit URL:"));
        assert_eq!(
            render_version_output(
                &unstamped,
                &VersionArgs { short: true, ..Default::default() },
                OutputFormat::Text,
                plain,
            )
            .unwrap(),
            "0.0.2610"
        );
        assert!(render_version_output(
            &unstamped,
            &VersionArgs { commit: true, ..Default::default() },
            OutputFormat::Text,
            plain,
        )
        .is_err());
        assert!(render_version_output(
            &unstamped,
            &VersionArgs { commit_url: true, ..Default::default() },
            OutputFormat::Text,
            plain,
        )
        .is_err());
        let cj: Value = serde_json::from_str(
            &render_version_output(
                &unstamped,
                &VersionArgs { commit: true, ..Default::default() },
                OutputFormat::Json,
                plain,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(cj, json!({ "commit": null, "dirty": false }));
        let uj: Value = serde_json::from_str(
            &render_version_output(
                &unstamped,
                &VersionArgs { commit_url: true, ..Default::default() },
                OutputFormat::Json,
                plain,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(uj, json!({ "commit_url": null }));
    }

    #[test]
    fn compiled_features_is_sorted_and_honors_ui_backend() {
        let with_ui = compiled_features(true);
        assert!(with_ui.iter().any(|f| f == "ui"));
        let mut sorted = with_ui.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(with_ui, sorted);
    }

    #[cfg(feature = "pkg-services")]
    #[test]
    fn install_metadata_supplies_configured_repo_url_and_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        let meta_path = tmp.path().join("install.toml");

        std::fs::write(
            &meta_path,
            "channel = \"head\"\nrepo = \"acme/impromptu\"\ngit_url = \"https://github.com/acme/impromptu.git\"\n",
        )
        .unwrap();
        let configured = configured_repo_url_from_install_meta(Some(&cfg));
        assert_eq!(
            resolve_repo_url_with_config(None, configured, None).as_deref(),
            Some("https://github.com/acme/impromptu")
        );

        // Omitted `repo` (serde default) does not shadow compile-time IMP_REPO_URL.
        std::fs::write(&meta_path, "channel = \"release\"\n").unwrap();
        let defaulted = configured_repo_url_from_install_meta(Some(&cfg));
        assert_eq!(
            resolve_repo_url_with_config(
                None,
                defaulted.clone(),
                Some("https://github.com/fork/impromptu"),
            )
            .as_deref(),
            Some("https://github.com/fork/impromptu")
        );
        assert_eq!(
            resolve_repo_url_with_config(None, defaulted, None).as_deref(),
            Some(DEFAULT_REPO_URL)
        );

        // Invalid install.toml fails closed to None unless runtime IMP_REPO_URL overrides it.
        std::fs::write(&meta_path, "channel = \"head\"\ngit_url = \"http://insecure.example/r\"\n")
            .unwrap();
        let invalid = configured_repo_url_from_install_meta(Some(&cfg));
        assert_eq!(invalid, ConfiguredRepoUrl::Invalid);
        assert_eq!(resolve_repo_url_with_config(None, invalid.clone(), None), None);
        assert_eq!(
            resolve_repo_url_with_config(
                Some("https://github.com/override/repo"),
                invalid,
                None,
            )
            .as_deref(),
            Some("https://github.com/override/repo")
        );
    }

    #[cfg(all(
        unix,
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    #[tokio::test]
    async fn active_triad_commit_tracks_changed_binary_manifest_and_ipc() {
        use crate::supervise::{
            binary_identity, bind_supervise_socket, resolve_active_commit_stamp,
            send_supervise_request, serve_supervise_socket, write_slot_manifest, SlotManifest,
            SuperviseRequest, SupervisorStatusState,
        };
        use std::collections::BTreeMap;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, Mutex};

        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        std::fs::create_dir_all(&slots_dir).unwrap();

        let write_script = |name: &str, body: &str| {
            let p = tmp.path().join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let write_manifest = |slot_id: &str, git_sha: Option<&str>| {
            let dir = slots_dir.join(slot_id);
            std::fs::create_dir_all(&dir).unwrap();
            let sha = "a".repeat(64);
            write_slot_manifest(
                &dir,
                &SlotManifest {
                    schema_version: 1,
                    slot_id: slot_id.to_string(),
                    version: Some("0.0.2611".to_string()),
                    git_sha: git_sha.map(str::to_string),
                    bin_sha256: sha.clone(),
                    created_at_ms: 1,
                    files: BTreeMap::from([("bin/imp".to_string(), sha)]),
                },
            )
            .unwrap();
        };

        // 1. Matching startup (dev, ino) reuses self_commit without spawning (non-executable file).
        let startup_bin = tmp.path().join("startup-imp");
        std::fs::write(&startup_bin, "not executable").unwrap();
        let startup_id = binary_identity(&startup_bin);
        assert!(startup_id.is_some());
        assert_eq!(
            resolve_active_commit_stamp(&startup_bin, None, &slots_dir, startup_id, Some(FULL_SHA))
                .await
                .as_deref(),
            Some(FULL_SHA)
        );

        // 2. Changed imp_bin returning clean and dirty commits beats stale supervisor FULL_SHA.
        let clean_bin = write_script(
            "imp-clean",
            &format!(
                "#!/bin/sh\n[ \"$*\" = \"version --commit --json\" ] || exit 9\nprintf '{{\"commit\":\"{OTHER_SHA}\",\"dirty\":false}}\\n'\n"
            ),
        );
        assert_eq!(
            resolve_active_commit_stamp(&clean_bin, None, &slots_dir, startup_id, Some(FULL_SHA))
                .await
                .as_deref(),
            Some(OTHER_SHA)
        );

        let dirty_bin = write_script(
            "imp-dirty",
            &format!("#!/bin/sh\nprintf '{{\"commit\":\"{OTHER_SHA}\",\"dirty\":true}}\\n'\n"),
        );
        let expected_dirty = format!("{OTHER_SHA}-dirty");
        assert_eq!(
            resolve_active_commit_stamp(&dirty_bin, None, &slots_dir, startup_id, Some(FULL_SHA))
                .await
                .as_deref(),
            Some(expected_dirty.as_str())
        );

        // 3. Older/failing or unstamped binary falls back to valid hex SlotManifest.git_sha.
        let manifest_sha = "111122223333444455556666777788889999aaaa";
        write_manifest("slot-hex", Some(manifest_sha));
        let legacy_bin = write_script("imp-legacy", "#!/bin/sh\nexit 2\n");
        let null_bin = write_script(
            "imp-null",
            "#!/bin/sh\nprintf '{\"commit\":null,\"dirty\":false}\\n'\n",
        );
        for bin in [&legacy_bin, &null_bin] {
            assert_eq!(
                resolve_active_commit_stamp(
                    bin,
                    Some("slot-hex"),
                    &slots_dir,
                    startup_id,
                    Some(FULL_SHA),
                )
                .await
                .as_deref(),
                Some(manifest_sha)
            );
        }

        // 4. Non-hex tag, missing manifest, or invalid slot ID yields None (never stale FULL_SHA).
        write_manifest("slot-tag", Some("v0.4.3"));
        for slot in [Some("slot-tag"), Some("slot-missing"), Some("../escape"), None] {
            assert_eq!(
                resolve_active_commit_stamp(&legacy_bin, slot, &slots_dir, startup_id, Some(FULL_SHA))
                    .await,
                None,
                "slot={slot:?} must not leak stale supervisor commit"
            );
        }

        // 5. SuperviseRequest::Status returns SupervisorStatusState.active_commit (not build_commit_stamp).
        let sock_tmp = if tmp.path().join("supervise.sock").as_os_str().len() < 88 {
            tempfile::Builder::new().prefix("sv").tempdir_in(tmp.path()).unwrap()
        } else {
            tempfile::Builder::new().prefix("imp-sv-").tempdir_in("/tmp").unwrap()
        };
        let sock = sock_tmp.path().join("supervise.sock");
        let (listener, uid) = bind_supervise_socket(&sock).await.unwrap();
        let mut init = SupervisorStatusState::new(Some("slot-b".into()));
        init.active_commit = Some(expected_dirty.clone());
        let state = Arc::new(Mutex::new(init));
        let stop = tokio_util::sync::CancellationToken::new();
        let task = tokio::spawn(serve_supervise_socket(
            listener,
            uid,
            Arc::clone(&state),
            Arc::new(tokio::sync::Notify::new()),
            stop.clone(),
        ));
        let resp = send_supervise_request(&sock, &SuperviseRequest::Status).await.unwrap();
        assert_eq!(resp.commit.as_deref(), Some(expected_dirty.as_str()));
        stop.cancel();
        let _ = task.await;
    }
}

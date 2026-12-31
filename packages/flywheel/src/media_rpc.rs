//! Thin `core::rpc` delegation bridge + `[flywheel.media]` configuration DTOs forwarding legacy
//! `flywheel_media_*` tools, `flywheel/media_*` RPCs, and background polling to standalone
//! `packages/media` (`impromptu-media`) with zero `impromptu_media` or `impromptu_turn` dependency.

use crate::child::{connect_sibling_plugin_rpc_with_registry, shutdown_sibling_plugin_rpc};
use crate::config::sanitize_slug;
use crate::leak_guard::parse_repo_slug;
use impromptu_core::agent::{
    ModelCompleteParams, ModelCompleteResult, METHOD_MODEL_COMPLETE,
};
use impromptu_core::plugin::{
    PluginPeerSlot, ToolCallParams, ToolCallResult, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
    METHOD_TOOLS_CALL,
};
use impromptu_core::rpc::{RpcChunkSink, RpcError, RpcErrorCode, RpcRegistry};
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const MEDIA_PLUGIN_NAME: &str = "media";
pub const MEDIA_BIN_NAME: &str = "impromptu-media";
pub const MEDIA_GROUP_NAME: &str = "media";

pub const KIND_MEDIA_CURSOR: &str = "media_cursor";
pub const KIND_MEDIA_ITEM: &str = "media_item";
pub const KIND_MEDIA_CLUSTER: &str = "media_cluster";
pub const KIND_MEDIA_PROPOSAL: &str = "media_proposal";
pub const KIND_MEDIA_BUDGET: &str = "media_budget";
pub const KIND_MEDIA_CALIBRATION: &str = "media_calibration";
pub const EDGE_MEMBER_OF: &str = "member_of";

pub const TOOL_FLYWHEEL_MEDIA_POLL: &str = "flywheel_media_poll";
pub const TOOL_FLYWHEEL_MEDIA_INGEST: &str = "flywheel_media_ingest";
pub const TOOL_FLYWHEEL_MEDIA_STATUS: &str = "flywheel_media_status";
pub const TOOL_FLYWHEEL_MEDIA_FEEDBACK: &str = "flywheel_media_feedback";

pub const METHOD_FLYWHEEL_MEDIA_POLL: &str = "flywheel/media_poll";
pub const METHOD_FLYWHEEL_MEDIA_INGEST: &str = "flywheel/media_ingest";
pub const METHOD_FLYWHEEL_MEDIA_STATUS: &str = "flywheel/media_status";
pub const METHOD_FLYWHEEL_MEDIA_FEEDBACK: &str = "flywheel/media_feedback";
pub const METHOD_FLYWHEEL_MEDIA_PROMOTE: &str = "flywheel/media_promote";

pub(crate) const METHOD_MEDIA_POLL: &str = "media/poll";
pub(crate) const METHOD_MEDIA_INGEST: &str = "media/ingest";
pub(crate) const METHOD_MEDIA_STATUS: &str = "media/status";
pub(crate) const METHOD_MEDIA_FEEDBACK: &str = "media/feedback";
pub(crate) const METHOD_MEDIA_PROMOTE: &str = "media/promote";

const MEDIA_HELLO_TIMEOUT: Duration = Duration::from_secs(15);
const MEDIA_CALL_TIMEOUT: Duration = Duration::from_secs(180);
const MEDIA_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

const DEFAULT_MEDIA_LABEL: &str = "source:media";
const DEFAULT_MIN_RUBRIC_SUM: u8 = 16;
const DEFAULT_MAX_PROPOSALS_PER_CLUSTER: usize = 2;
const DEFAULT_CLUSTER_WINDOW_HOURS: u32 = 72;
const DEFAULT_MAX_AGE_DAYS: u32 = 14;
const DEFAULT_PREFILTER_MIN_SCORE: u8 = 35;
const DEFAULT_MAX_BRIEF_TOKENS: u32 = 12_000;
const DEFAULT_MAX_EXCERPT_TOKENS: u32 = 4_000;
const DEFAULT_MAX_EPISODE_MINUTES: u32 = 180;
const DEFAULT_MAX_ENCLOSURE_BYTES: u64 = 157_286_400;
const DEFAULT_MAX_ISSUES_PER_DAY: u32 = 3;
const DEFAULT_MAX_OPEN_UNACCEPTED_ISSUES: u32 = 10;
const DEFAULT_MAX_DISTILL_CALLS_PER_DAY: u32 = 25;
const DEFAULT_MANUAL_RESERVE_CALLS_PER_DAY: u32 = 5;
const DEFAULT_MAX_TOTAL_INPUT_TOKENS_PER_DAY: u64 = 1_000_000;
const DEFAULT_MAX_UNCACHED_INPUT_TOKENS_PER_DAY: u64 = 400_000;
const DEFAULT_MAX_OUTPUT_TOKENS_PER_DAY: u64 = 100_000;
const DEFAULT_MAX_INPUT_TOKENS_PER_CALL: u32 = 64_000;
const DEFAULT_MAX_COST_CENTS_PER_DAY: u32 = 200;
const DEFAULT_MAX_AUDIO_MINUTES_PER_DAY: u32 = 60;
const DEFAULT_MAX_HTTP_REQUESTS_PER_POLL: u32 = 60;
const DEFAULT_MIN_QUOTA_REMAINING_PCT: u8 = 15;

fn default_true() -> bool {
    true
}
fn default_distill_model() -> String {
    "default".to_string()
}
fn default_labels() -> Vec<String> {
    vec![DEFAULT_MEDIA_LABEL.to_string()]
}
fn default_min_rubric_sum() -> u8 {
    DEFAULT_MIN_RUBRIC_SUM
}
fn default_max_proposals_per_cluster() -> usize {
    DEFAULT_MAX_PROPOSALS_PER_CLUSTER
}
fn default_cluster_window_hours() -> u32 {
    DEFAULT_CLUSTER_WINDOW_HOURS
}
fn default_max_age_days() -> u32 {
    DEFAULT_MAX_AGE_DAYS
}
fn default_prefilter_min_score() -> u8 {
    DEFAULT_PREFILTER_MIN_SCORE
}
fn default_repo_root() -> String {
    ".".to_string()
}
fn default_allow_globs() -> Vec<String> {
    vec![
        "ARCHITECTURE.md".to_string(),
        "README.md".to_string(),
        "specs/**/*.md".to_string(),
        "state/README.md".to_string(),
        "state/*/plugin.toml".to_string(),
        "state/*/README.md".to_string(),
        "agent/README.md".to_string(),
        "agent/plugin.toml".to_string(),
        "packages/README.md".to_string(),
        "packages/*/plugin.toml".to_string(),
        "packages/*/README.md".to_string(),
    ]
}
fn default_deny_globs() -> Vec<String> {
    vec![
        ".*".to_string(),
        "**/*.secret*".to_string(),
        "**/target/**".to_string(),
        "**/node_modules/**".to_string(),
    ]
}
fn default_max_brief_tokens() -> u32 {
    DEFAULT_MAX_BRIEF_TOKENS
}
fn default_max_excerpt_tokens() -> u32 {
    DEFAULT_MAX_EXCERPT_TOKENS
}
fn default_languages() -> Vec<String> {
    vec!["en".to_string()]
}
fn default_max_episode_minutes() -> u32 {
    DEFAULT_MAX_EPISODE_MINUTES
}
fn default_max_enclosure_bytes() -> u64 {
    DEFAULT_MAX_ENCLOSURE_BYTES
}
fn default_max_issues_per_day() -> u32 {
    DEFAULT_MAX_ISSUES_PER_DAY
}
fn default_max_open_unaccepted_issues() -> u32 {
    DEFAULT_MAX_OPEN_UNACCEPTED_ISSUES
}
fn default_max_distill_calls_per_day() -> u32 {
    DEFAULT_MAX_DISTILL_CALLS_PER_DAY
}
fn default_manual_reserve_calls_per_day() -> u32 {
    DEFAULT_MANUAL_RESERVE_CALLS_PER_DAY
}
fn default_max_total_input_tokens_per_day() -> u64 {
    DEFAULT_MAX_TOTAL_INPUT_TOKENS_PER_DAY
}
fn default_max_uncached_input_tokens_per_day() -> u64 {
    DEFAULT_MAX_UNCACHED_INPUT_TOKENS_PER_DAY
}
fn default_max_output_tokens_per_day() -> u64 {
    DEFAULT_MAX_OUTPUT_TOKENS_PER_DAY
}
fn default_max_input_tokens_per_call() -> u32 {
    DEFAULT_MAX_INPUT_TOKENS_PER_CALL
}
fn default_max_cost_cents_per_day() -> u32 {
    DEFAULT_MAX_COST_CENTS_PER_DAY
}
fn default_max_audio_minutes_per_day() -> u32 {
    DEFAULT_MAX_AUDIO_MINUTES_PER_DAY
}
fn default_max_http_requests_per_poll() -> u32 {
    DEFAULT_MAX_HTTP_REQUESTS_PER_POLL
}
fn default_min_quota_remaining_pct() -> u8 {
    DEFAULT_MIN_QUOTA_REMAINING_PCT
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaSourceKind {
    RssAtom,
    Podcast,
    Youtube,
    #[serde(alias = "twitter")]
    X,
    GithubReleases,
    GithubRepos,
    Hn,
    Lobsters,
    Arxiv,
    ManualDrop,
}

impl MediaSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RssAtom => "rss_atom",
            Self::Podcast => "podcast",
            Self::Youtube => "youtube",
            Self::X => "x",
            Self::GithubReleases => "github_releases",
            Self::GithubRepos => "github_repos",
            Self::Hn => "hn",
            Self::Lobsters => "lobsters",
            Self::Arxiv => "arxiv",
            Self::ManualDrop => "manual_drop",
        }
    }

    pub const fn default_poll_interval_secs(self) -> u64 {
        match self {
            Self::RssAtom | Self::GithubReleases | Self::Hn | Self::Lobsters | Self::X => 3_600,
            Self::Podcast | Self::Youtube => 7_200,
            Self::GithubRepos => 21_600,
            Self::Arxiv => 43_200,
            Self::ManualDrop => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaSinkMode {
    #[default]
    GithubIssues,
    StoreDraft,
    DryRun,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueGranularity {
    #[default]
    PerProposal,
    PerCluster,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioPolicy {
    #[default]
    TranscriptOnly,
    TranscribeShortlisted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioProvider {
    #[default]
    OpenaiCompatible,
    Gemini,
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReason {
    AlreadyDone,
    OffTopic,
    TooSpeculative,
    OverComplex,
    LowSignalSource,
    Duplicate,
    ClosedNotPlanned,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaBriefConfig {
    #[serde(default = "default_repo_root")]
    pub repo_root: String,
    #[serde(default = "default_allow_globs")]
    pub allow_globs: Vec<String>,
    #[serde(default = "default_deny_globs")]
    pub deny_globs: Vec<String>,
    #[serde(default = "default_max_brief_tokens")]
    pub max_brief_tokens: u32,
    #[serde(default = "default_max_excerpt_tokens")]
    pub max_excerpt_tokens: u32,
}

impl Default for MediaBriefConfig {
    fn default() -> Self {
        Self {
            repo_root: default_repo_root(),
            allow_globs: default_allow_globs(),
            deny_globs: default_deny_globs(),
            max_brief_tokens: DEFAULT_MAX_BRIEF_TOKENS,
            max_excerpt_tokens: DEFAULT_MAX_EXCERPT_TOKENS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaAudioConfig {
    pub policy: AudioPolicy,
    pub provider: AudioProvider,
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default = "default_languages")]
    pub languages: Vec<String>,
    #[serde(default = "default_max_episode_minutes")]
    pub max_episode_minutes: u32,
    #[serde(default = "default_max_enclosure_bytes")]
    pub max_enclosure_bytes: u64,
}

impl Default for MediaAudioConfig {
    fn default() -> Self {
        Self {
            policy: AudioPolicy::TranscriptOnly,
            provider: AudioProvider::OpenaiCompatible,
            endpoint: None,
            model: None,
            api_key_env: None,
            command: Vec::new(),
            languages: default_languages(),
            max_episode_minutes: DEFAULT_MAX_EPISODE_MINUTES,
            max_enclosure_bytes: DEFAULT_MAX_ENCLOSURE_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaBudgetConfig {
    #[serde(default = "default_max_issues_per_day")]
    pub max_issues_per_day: u32,
    #[serde(default = "default_max_open_unaccepted_issues")]
    pub max_open_unaccepted_issues: u32,
    #[serde(default = "default_max_distill_calls_per_day")]
    pub max_distill_calls_per_day: u32,
    #[serde(default = "default_manual_reserve_calls_per_day")]
    pub manual_reserve_calls_per_day: u32,
    #[serde(default = "default_max_total_input_tokens_per_day")]
    pub max_total_input_tokens_per_day: u64,
    #[serde(default = "default_max_uncached_input_tokens_per_day")]
    pub max_uncached_input_tokens_per_day: u64,
    #[serde(default = "default_max_output_tokens_per_day")]
    pub max_output_tokens_per_day: u64,
    #[serde(default = "default_max_input_tokens_per_call")]
    pub max_input_tokens_per_call: u32,
    #[serde(default = "default_max_cost_cents_per_day")]
    pub max_cost_cents_per_day: u32,
    #[serde(default = "default_max_audio_minutes_per_day")]
    pub max_audio_minutes_per_day: u32,
    #[serde(default = "default_max_http_requests_per_poll")]
    pub max_http_requests_per_poll: u32,
    #[serde(default = "default_min_quota_remaining_pct")]
    pub min_quota_remaining_pct: u8,
}

impl Default for MediaBudgetConfig {
    fn default() -> Self {
        Self {
            max_issues_per_day: DEFAULT_MAX_ISSUES_PER_DAY,
            max_open_unaccepted_issues: DEFAULT_MAX_OPEN_UNACCEPTED_ISSUES,
            max_distill_calls_per_day: DEFAULT_MAX_DISTILL_CALLS_PER_DAY,
            manual_reserve_calls_per_day: DEFAULT_MANUAL_RESERVE_CALLS_PER_DAY,
            max_total_input_tokens_per_day: DEFAULT_MAX_TOTAL_INPUT_TOKENS_PER_DAY,
            max_uncached_input_tokens_per_day: DEFAULT_MAX_UNCACHED_INPUT_TOKENS_PER_DAY,
            max_output_tokens_per_day: DEFAULT_MAX_OUTPUT_TOKENS_PER_DAY,
            max_input_tokens_per_call: DEFAULT_MAX_INPUT_TOKENS_PER_CALL,
            max_cost_cents_per_day: DEFAULT_MAX_COST_CENTS_PER_DAY,
            max_audio_minutes_per_day: DEFAULT_MAX_AUDIO_MINUTES_PER_DAY,
            max_http_requests_per_poll: DEFAULT_MAX_HTTP_REQUESTS_PER_POLL,
            min_quota_remaining_pct: DEFAULT_MIN_QUOTA_REMAINING_PCT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaFeedConfig {
    pub id: String,
    pub kind: MediaSourceKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub poll_interval_secs: Option<u64>,
    #[serde(default)]
    pub trust_weight_pct: Option<u16>,
    #[serde(default)]
    pub fetch_article: Option<bool>,
    #[serde(default)]
    pub transcript_hosts: Vec<String>,
    #[serde(default)]
    pub include_prereleases: bool,
    #[serde(default)]
    pub min_stars: Option<u32>,
    #[serde(default)]
    pub created_within_days: Option<u32>,
    #[serde(default)]
    pub min_points: Option<u32>,
    #[serde(default)]
    pub max_discussion_comments: Option<usize>,
}

impl MediaFeedConfig {
    pub fn effective_poll_interval_secs(&self) -> u64 {
        self.poll_interval_secs
            .unwrap_or_else(|| self.kind.default_poll_interval_secs())
            .max(300)
    }

    pub fn validate(&self) -> Result<(), String> {
        let slug = sanitize_slug("flywheel.media.feeds.id", &self.id)?;
        if slug.len() > 64 {
            return Err(format!(
                "invalid flywheel.media.feeds.id '{}': max length is 64",
                self.id
            ));
        }
        if matches!(self.kind, MediaSourceKind::ManualDrop) {
            return Err(format!(
                "invalid flywheel.media.feeds '{}': manual_drop cannot be configured as a static feed",
                self.id
            ));
        }
        if let Some(secs) = self.poll_interval_secs {
            if !(300..=604_800).contains(&secs) {
                return Err(format!(
                    "invalid flywheel.media.feeds.{}.poll_interval_secs ({secs}): must be in 300..=604800",
                    self.id
                ));
            }
        }
        if let Some(w) = self.trust_weight_pct {
            if !(10..=200).contains(&w) {
                return Err(format!(
                    "invalid flywheel.media.feeds.{}.trust_weight_pct ({w}): must be in 10..=200",
                    self.id
                ));
            }
        }
        if let Some(n) = self.max_discussion_comments {
            if n > 20 {
                return Err(format!(
                    "invalid flywheel.media.feeds.{}.max_discussion_comments ({n}): must be <= 20",
                    self.id
                ));
            }
        }
        if let Some(days) = self.created_within_days {
            if !(1..=365).contains(&days) {
                return Err(format!(
                    "invalid flywheel.media.feeds.{}.created_within_days ({days}): must be in 1..=365",
                    self.id
                ));
            }
        }
        for host in &self.transcript_hosts {
            if host.trim().is_empty()
                || host.contains('\0')
                || host.chars().any(char::is_whitespace)
            {
                return Err(format!(
                    "invalid flywheel.media.feeds.{}.transcript_hosts entry '{host}'",
                    self.id
                ));
            }
        }
        match self.kind {
            MediaSourceKind::RssAtom
            | MediaSourceKind::Podcast
            | MediaSourceKind::Youtube
            | MediaSourceKind::Lobsters
            | MediaSourceKind::Arxiv => {
                let raw = self
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "flywheel.media.feeds.{} (kind={}) requires `url`",
                            self.id,
                            self.kind.as_str()
                        )
                    })?;
                validate_feed_url(&format!("flywheel.media.feeds.{}.url", self.id), raw)?;
            }
            MediaSourceKind::X => {
                let has_url = self.url.as_deref().is_some_and(|s| !s.trim().is_empty());
                let has_query = self.query.as_deref().is_some_and(|s| !s.trim().is_empty());
                if !has_url && !has_query {
                    return Err(format!(
                        "flywheel.media.feeds.{} (kind=x) requires `url` (public oEmbed/feed URL) or `query`",
                        self.id
                    ));
                }
                if let Some(raw) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    validate_feed_url(&format!("flywheel.media.feeds.{}.url", self.id), raw)?;
                }
            }
            MediaSourceKind::GithubReleases => {
                let raw = self
                    .repo
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "flywheel.media.feeds.{} (kind=github_releases) requires `repo` (<owner>/<repo>)",
                            self.id
                        )
                    })?;
                parse_repo_slug(raw)
                    .map_err(|e| format!("invalid flywheel.media.feeds.{}.repo: {e}", self.id))?;
            }
            MediaSourceKind::GithubRepos => {
                let q = self
                    .query
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "flywheel.media.feeds.{} (kind=github_repos) requires `query`",
                            self.id
                        )
                    })?;
                if q.contains('\0') {
                    return Err(format!(
                        "invalid flywheel.media.feeds.{}.query: NUL byte not allowed",
                        self.id
                    ));
                }
            }
            MediaSourceKind::Hn => {
                if let Some(raw) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    validate_feed_url(&format!("flywheel.media.feeds.{}.url", self.id), raw)?;
                }
            }
            MediaSourceKind::ManualDrop => {}
        }
        Ok(())
    }
}

/// `[flywheel.media]` configuration schema forwarded over `core::rpc` to `packages/media`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaConfig {
    pub enabled: bool,
    pub sink: MediaSinkMode,
    pub target_repo: Option<String>,
    #[serde(default)]
    pub self_hosts: Vec<String>,
    pub issue_granularity: IssueGranularity,
    #[serde(default = "default_labels")]
    pub labels: Vec<String>,
    #[serde(default)]
    pub allowed_area_labels: Vec<String>,
    #[serde(default = "default_true")]
    pub sync_reject_closes_issue: bool,
    #[serde(default = "default_distill_model")]
    pub distill_model: String,
    pub extract_model: Option<String>,
    #[serde(default = "default_min_rubric_sum")]
    pub min_rubric_sum: u8,
    #[serde(default = "default_max_proposals_per_cluster")]
    pub max_proposals_per_cluster: usize,
    #[serde(default = "default_cluster_window_hours")]
    pub cluster_window_hours: u32,
    #[serde(default = "default_max_age_days")]
    pub max_age_days: u32,
    #[serde(default = "default_prefilter_min_score")]
    pub prefilter_min_score: u8,
    #[serde(default)]
    pub include_topics: Vec<String>,
    #[serde(default)]
    pub exclude_keywords: Vec<String>,
    pub caption_cmd: Option<Vec<String>>,
    pub auto_pause_noisy_sources: bool,
    pub brief: MediaBriefConfig,
    pub audio: MediaAudioConfig,
    pub budget: MediaBudgetConfig,
    #[serde(default, alias = "sources")]
    pub feeds: Vec<MediaFeedConfig>,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            sink: MediaSinkMode::GithubIssues,
            target_repo: None,
            self_hosts: Vec::new(),
            issue_granularity: IssueGranularity::PerProposal,
            labels: default_labels(),
            allowed_area_labels: Vec::new(),
            sync_reject_closes_issue: true,
            distill_model: default_distill_model(),
            extract_model: None,
            min_rubric_sum: DEFAULT_MIN_RUBRIC_SUM,
            max_proposals_per_cluster: DEFAULT_MAX_PROPOSALS_PER_CLUSTER,
            cluster_window_hours: DEFAULT_CLUSTER_WINDOW_HOURS,
            max_age_days: DEFAULT_MAX_AGE_DAYS,
            prefilter_min_score: DEFAULT_PREFILTER_MIN_SCORE,
            include_topics: Vec::new(),
            exclude_keywords: Vec::new(),
            caption_cmd: None,
            auto_pause_noisy_sources: false,
            brief: MediaBriefConfig::default(),
            audio: MediaAudioConfig::default(),
            budget: MediaBudgetConfig::default(),
            feeds: Vec::new(),
        }
    }
}

impl MediaConfig {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(ref repo) = self.target_repo {
            parse_repo_slug(repo)
                .map_err(|e| format!("invalid flywheel.media.target_repo: {e}"))?;
        }
        if self.enabled && self.sink == MediaSinkMode::GithubIssues && self.target_repo.is_none() {
            return Err(
                "flywheel.media.target_repo is required when media.enabled = true and sink = \"github_issues\""
                    .to_string(),
            );
        }
        if !(1..=20).contains(&self.min_rubric_sum) {
            return Err("invalid flywheel.media.min_rubric_sum: must be in 1..=20".to_string());
        }
        if !(1..=3).contains(&self.max_proposals_per_cluster) {
            return Err(
                "invalid flywheel.media.max_proposals_per_cluster: must be in 1..=3".to_string(),
            );
        }
        if self.cluster_window_hours == 0 || self.cluster_window_hours > 720 {
            return Err(
                "invalid flywheel.media.cluster_window_hours: must be in 1..=720".to_string(),
            );
        }
        if self.max_age_days == 0 || self.max_age_days > 365 {
            return Err("invalid flywheel.media.max_age_days: must be in 1..=365".to_string());
        }
        if self.prefilter_min_score > 100 {
            return Err(
                "invalid flywheel.media.prefilter_min_score: must be in 0..=100".to_string(),
            );
        }
        if self.distill_model.trim().is_empty() || self.distill_model.contains('\0') {
            return Err("invalid flywheel.media.distill_model: must not be empty".to_string());
        }
        if let Some(ref m) = self.extract_model {
            if m.trim().is_empty() || m.contains('\0') {
                return Err("invalid flywheel.media.extract_model: must not be empty".to_string());
            }
        }
        for h in &self.self_hosts {
            if h.trim().is_empty() || h.contains('\0') || h.chars().any(char::is_whitespace) {
                return Err(format!("invalid flywheel.media.self_hosts entry '{h}'"));
            }
        }
        for label in &self.labels {
            if label.trim().is_empty() || label.contains('\0') {
                return Err(format!("invalid flywheel.media.labels entry '{label}'"));
            }
        }
        for label in &self.allowed_area_labels {
            if label.trim().is_empty() || label.contains('\0') {
                return Err(format!(
                    "invalid flywheel.media.allowed_area_labels entry '{label}'"
                ));
            }
        }
        if let Some(ref cmd) = self.caption_cmd {
            if cmd.is_empty() || cmd[0].trim().is_empty() || cmd.iter().any(|a| a.contains('\0')) {
                return Err(
                    "invalid flywheel.media.caption_cmd: must be non-empty argv without NUL bytes"
                        .to_string(),
                );
            }
        }
        if self.brief.repo_root.trim().is_empty() || self.brief.repo_root.contains('\0') {
            return Err("invalid flywheel.media.brief.repo_root: must not be empty".to_string());
        }
        if self.brief.max_brief_tokens == 0 || self.brief.max_excerpt_tokens == 0 {
            return Err("invalid flywheel.media.brief token caps: must be >= 1".to_string());
        }
        if let Some(ref ep) = self.audio.endpoint {
            validate_audio_endpoint(ep)?;
        }
        if self
            .audio
            .command
            .iter()
            .any(|a| a.trim().is_empty() || a.contains('\0'))
        {
            return Err(
                "invalid flywheel.media.audio.command: entries must be non-empty".to_string(),
            );
        }
        if self.budget.min_quota_remaining_pct > 100 {
            return Err(
                "invalid flywheel.media.budget.min_quota_remaining_pct: must be in 0..=100"
                    .to_string(),
            );
        }
        if self.budget.max_input_tokens_per_call == 0 {
            return Err(
                "invalid flywheel.media.budget.max_input_tokens_per_call: must be >= 1".to_string(),
            );
        }
        let mut seen_ids = BTreeSet::new();
        for feed in &self.feeds {
            feed.validate()?;
            let key = feed.id.trim().to_ascii_lowercase();
            if !seen_ids.insert(key) {
                return Err(format!("duplicate flywheel.media.feeds.id '{}'", feed.id));
            }
        }
        Ok(())
    }
}

fn validate_feed_url(field: &str, raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.contains('\0') || trimmed.chars().any(char::is_whitespace) {
        return Err(format!(
            "invalid {field} '{raw}': must not contain whitespace or NUL"
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid {field} '{raw}': {e}"))?;
    let is_http = parsed.scheme() == "http";
    let is_https = parsed.scheme() == "https";
    let is_loopback_http = is_http
        && matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
        );
    if !is_https && !is_loopback_http {
        return Err(format!(
            "invalid {field} '{raw}': feed URLs must use https:// (loopback http:// allowed in tests only)"
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(format!("invalid {field} '{raw}': missing host"));
    }
    Ok(())
}

fn validate_audio_endpoint(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.contains('\0') || trimmed.chars().any(char::is_whitespace) {
        return Err(format!("invalid flywheel.media.audio.endpoint '{raw}'"));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| format!("invalid flywheel.media.audio.endpoint '{raw}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return Err(format!(
            "invalid flywheel.media.audio.endpoint '{raw}': expected http:// or https:// URL"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaPollReq {
    pub feed_id: Option<String>,
    pub dry_run: Option<bool>,
    pub force: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaIngestReq {
    pub url: String,
    #[serde(default)]
    pub focus_note: Option<String>,
    #[serde(default)]
    pub sink_override: Option<MediaSinkMode>,
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaFeedbackReq {
    pub proposal_id: String,
    pub outcome: String,
    #[serde(default)]
    pub reason: Option<RejectionReason>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaPromoteReq {
    pub proposal_id: String,
}

/// Host/Store context forwarded to `impromptu-media` over `plugin/hello` during RPC delegation.
#[derive(Clone, Debug)]
pub(crate) struct MediaRpcTarget {
    pub media: MediaConfig,
    pub repo_root: Option<PathBuf>,
    pub instance_owner_principal: Option<String>,
    pub store_target: Option<String>,
    pub config_path: Option<PathBuf>,
    pub principal: String,
    pub extra_env: Vec<(String, String)>,
}

const ALLOWED_MEDIA_FORWARDED_TOOLS: &[&str] = &[
    "github_issue_create",
    "github_issue_update",
    "github_repo_preview",
];

fn build_host_bridge_registry(parent_peer: PluginPeerSlot) -> Result<RpcRegistry, String> {
    let mut reg = RpcRegistry::new();
    let tools_peer = parent_peer.clone();
    reg.register_rpc(METHOD_TOOLS_CALL, move |params: ToolCallParams| {
        let peer = tools_peer.clone();
        async move {
            if !ALLOWED_MEDIA_FORWARDED_TOOLS.contains(&params.name.as_str()) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!(
                        "media bridge denied unexpected tools/call target '{}'",
                        params.name
                    ),
                ));
            }
            let Some(rpc) = peer.wait().await else {
                return Err(RpcError::new(
                    RpcErrorCode::InternalError,
                    "host peer unavailable for tools/call forwarding",
                ));
            };
            rpc.call_typed::<ToolCallParams, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &params,
                Some(Duration::from_secs(60)),
                Some(peer.stop.clone()),
            )
            .await
        }
    })?;
    let model_peer = parent_peer;
    reg.register_stream(
        METHOD_MODEL_COMPLETE,
        move |params: ModelCompleteParams,
              sink: RpcChunkSink<Value>,
              cancel: CancellationToken| {
            let peer = model_peer.clone();
            async move {
                let Some(rpc) = peer.wait().await else {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "host peer unavailable for model/complete forwarding",
                    ));
                };
                let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
                let forwarder = tokio::spawn(async move {
                    while let Some(chunk) = chunk_rx.recv().await {
                        sink.send(chunk).await?;
                    }
                    Ok::<(), RpcError>(())
                });
                let res = rpc
                    .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
                        METHOD_MODEL_COMPLETE,
                        &params,
                        Some(Duration::from_secs(120)),
                        Some(cancel),
                        |chunk| {
                            let _ = chunk_tx.send(chunk);
                            Ok(())
                        },
                    )
                    .await;
                drop(chunk_tx);
                let fwd_res = forwarder.await.map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        format!("model/complete chunk forwarder failed: {e}"),
                    )
                })?;
                let out = res?;
                fwd_res?;
                Ok(out)
            }
        },
    )?;
    Ok(reg)
}

/// Invokes a `media/*` JSON-RPC method on `packages/media` (`impromptu-media`) over a one-shot
/// `core::rpc` session, bridging child `tools/call` and `model/complete` callbacks back through
/// `parent_peer`.
pub(crate) async fn call_media_plugin_rpc(
    target: &MediaRpcTarget,
    parent_peer: PluginPeerSlot,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let cancel = parent_peer.stop.clone();
    call_media_plugin_rpc_cancellable(target, parent_peer, method, params, cancel).await
}

async fn call_media_plugin_rpc_cancellable(
    target: &MediaRpcTarget,
    parent_peer: PluginPeerSlot,
    method: &str,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, String> {
    let registry = build_host_bridge_registry(parent_peer)?;
    let (peer, guard) = connect_sibling_plugin_rpc_with_registry(
        MEDIA_PLUGIN_NAME,
        MEDIA_BIN_NAME,
        "flywheel-media",
        &target.extra_env,
        registry,
    )
    .await?;

    let mut host = serde_json::Map::new();
    host.insert("principal".to_string(), Value::String(target.principal.clone()));
    if let Some(ref st) = target.store_target {
        host.insert("store_target".to_string(), Value::String(st.clone()));
    }
    if let Some(ref cp) = target.config_path {
        host.insert(
            "config_path".to_string(),
            Value::String(cp.to_string_lossy().into_owned()),
        );
    }

    let media_val = serde_json::to_value(&target.media)
        .map_err(|e| format!("encode media config for {method}: {e}"))?;
    let mut cfg_obj = serde_json::Map::new();
    cfg_obj.insert("media".to_string(), media_val);
    cfg_obj.insert("pure_store".to_string(), Value::Bool(true));
    if let Some(ref rr) = target.repo_root {
        cfg_obj.insert(
            "repo_root".to_string(),
            Value::String(rr.to_string_lossy().into_owned()),
        );
    }
    if let Some(ref owner) = target.instance_owner_principal {
        cfg_obj.insert(
            "instance_owner_principal".to_string(),
            Value::String(owner.clone()),
        );
    }

    let outcome = async {
        peer.call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": CORE_PLUGIN_RPC_VERSION,
                "agent_id": "flywheel-media",
                "host": Value::Object(host),
                "config": Value::Object(cfg_obj),
                "group_configs": {},
            }),
            Some(MEDIA_HELLO_TIMEOUT),
            Some(cancel.clone()),
        )
        .await
        .map_err(|e| format!("media plugin hello failed: {e}"))?;
        peer.call(method, params, Some(MEDIA_CALL_TIMEOUT), Some(cancel))
            .await
            .map_err(|e| format!("{method} failed: {e}"))
    }
    .await;

    shutdown_sibling_plugin_rpc(peer, guard, MEDIA_SHUTDOWN_TIMEOUT).await;
    outcome
}

/// Spawns the periodic background media poller loop over `core::rpc` (`media/poll`) on an isolated
/// runtime thread so the host Store daemon's Tokio workers are never blocked.
pub(crate) fn spawn_media_poller_rpc_loop(
    target: MediaRpcTarget,
    parent_peer: PluginPeerSlot,
    stop: CancellationToken,
) {
    let interval_secs = target
        .media
        .feeds
        .iter()
        .filter(|f| f.enabled)
        .map(|f| f.effective_poll_interval_secs())
        .min()
        .unwrap_or(3_600)
        .max(60);
    let done = crate::run_on_isolated_runtime("imp-fw-media", async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tokio::select! {
            biased;
            () = stop.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                _ = ticker.tick() => {
                    let call_cancel = CancellationToken::new();
                    let stop_link = stop.clone();
                    let peer_stop = parent_peer.stop.clone();
                    let trigger = call_cancel.clone();
                    let cancel_watch = tokio::spawn(async move {
                        tokio::select! {
                            biased;
                            () = stop_link.cancelled() => trigger.cancel(),
                            () = peer_stop.cancelled() => trigger.cancel(),
                        }
                    });
                    let _ = call_media_plugin_rpc_cancellable(
                        &target,
                        parent_peer.clone(),
                        METHOD_MEDIA_POLL,
                        json!({}),
                        call_cancel,
                    )
                    .await;
                    cancel_watch.abort();
                }
            }
        }
    });
    tokio::spawn(done);
}

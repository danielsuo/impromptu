//! Store-backed media dedup, URL canonicalization, 72h clustering, CAS budgets, and calibration.

use crate::config::{
    ClusterStatus, ContentCompleteness, MediaBudgetConfig, MediaConfig, MediaFeedConfig,
    MediaItem, MediaSourceKind, RejectionReason, SegmentRole, DEFAULT_MEDIA_LABEL,
};
use impromptu_store::{
    normalize_tags, Caller, CommitError, CommitOp, Handle, Node, NodePutReq, NodeQuery,
    Precondition, Store, OMITTED_ACTOR,
};
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub const KIND_GITHUB_ISSUE: &str = "github_issue";
pub const TAG_SELF: &str = "self:true";
pub const KIND_MEDIA_CURSOR: &str = "media_cursor";
pub const KIND_MEDIA_ITEM: &str = "media_item";
pub const KIND_MEDIA_CLUSTER: &str = "media_cluster";
pub const KIND_MEDIA_PROPOSAL: &str = "media_proposal";
pub const KIND_MEDIA_BUDGET: &str = "media_budget";
pub const KIND_MEDIA_CALIBRATION: &str = "media_calibration";
pub const TAG_FLYWHEEL_MEDIA: &str = "flywheel_media";
pub const TAG_UNTRUSTED: &str = "untrusted";
const TAG_QUOTA_STATE: &str = "quota_state";

pub const EDGE_MEMBER_OF: &str = "member_of";
pub const EDGE_DERIVED_FROM: &str = "derived_from";

pub const EVENT_TRACE_MEDIA_QUARANTINED: &str = "trace.flywheel_media_quarantined";
pub const EVENT_TRACE_MEDIA_BUDGET: &str = "trace.flywheel_media_budget";

pub const DEDUP_WINDOW_DAYS: i64 = 30;
pub const MAX_SIMHASH_HAMMING_DUP: u32 = 3;
pub const MAX_REDISTILLS_PER_CLUSTER: u32 = 1;
pub const MAX_SEEN_GUIDS: usize = 500;
pub const CLUSTER_SETTLE_MINS: i64 = 20;
pub const QUEUED_PROPOSAL_TTL_DAYS: i64 = 7;
pub const BUDGET_RETENTION_DAYS: i64 = 90;

const TRACKING_QUERY_PARAMS: &[&str] = &[
    "ref",
    "ref_src",
    "fbclid",
    "gclid",
    "mkt_tok",
    "si",
    "pp",
    "feature",
];

const CORE_DOMAIN_VOCAB: &[&str] = &[
    "agent",
    "harness",
    "tool",
    "policy",
    "sandbox",
    "prompt",
    "cache",
    "kv",
    "compaction",
    "sqlite",
    "local-first",
    "mcp",
    "plugin",
    "eval",
    "benchmark",
    "rust",
    "typescript",
    "web",
    "json-rpc",
    "worktree",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalUrlInfo {
    pub canonical_url: String,
    pub subject_keys: Vec<String>,
    pub entry_offset_secs: Option<u32>,
    pub version: Option<u32>,
}

pub type RecentTriageContext = (Vec<String>, Vec<(String, String, String)>);

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn sha256_16(text: &str) -> String {
    sha256_hex(text.as_bytes())[..16].to_string()
}

pub fn utc_day_string(now_ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms)
        .unwrap_or_else(chrono::Utc::now)
        .format("%Y-%m-%d")
        .to_string()
}

pub fn now_epoch_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn is_valid_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn parse_youtube_t_param(raw: &str) -> Option<u32> {
    let trimmed = raw.trim().trim_end_matches('s');
    trimmed.parse::<u32>().ok()
}

/// Canonicalizes an external URL, stripping tracking query params and collapsing YouTube, arXiv,
/// GitHub, and X/Twitter aliases into stable deduplicated identities.
pub fn canonicalize_url(raw: &str) -> Result<CanonicalUrlInfo, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("empty URL".to_string());
    }
    let mut parsed = Url::parse(trimmed).map_err(|e| format!("invalid URL '{trimmed}': {e}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(format!("unsupported URL scheme '{scheme}'"));
    }
    let host = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| format!("hostless URL '{trimmed}'"))?;

    parsed.set_fragment(None);
    if (scheme == "https" && parsed.port() == Some(443))
        || (scheme == "http" && parsed.port() == Some(80))
    {
        let _ = parsed.set_port(None);
    }

    let mut subject_keys = Vec::new();
    let mut entry_offset_secs = None;
    let version;

    // 1. YouTube aliases -> https://www.youtube.com/watch?v=<id>
    if matches!(
        host.as_str(),
        "youtu.be" | "youtube.com" | "www.youtube.com" | "m.youtube.com"
    ) {
        let mut vid: Option<String> = None;
        for (k, v) in parsed.query_pairs() {
            if k == "v" && is_valid_youtube_id(v.trim()) {
                vid = Some(v.trim().to_string());
            } else if k == "t" {
                entry_offset_secs = parse_youtube_t_param(&v);
            }
        }
        if vid.is_none() {
            let segs: Vec<&str> = parsed
                .path_segments()
                .map(|s| s.filter(|p| !p.is_empty()).collect())
                .unwrap_or_default();
            if host == "youtu.be" && !segs.is_empty() && is_valid_youtube_id(segs[0]) {
                vid = Some(segs[0].to_string());
            } else if segs.len() >= 2
                && matches!(segs[0], "shorts" | "live" | "embed")
                && is_valid_youtube_id(segs[1])
            {
                vid = Some(segs[1].to_string());
            }
        }
        if let Some(id) = vid {
            subject_keys.push(format!("yt:{id}"));
            return Ok(CanonicalUrlInfo {
                canonical_url: format!("https://www.youtube.com/watch?v={id}"),
                subject_keys,
                entry_offset_secs,
                version: None,
            });
        }
    }

    // 2. arXiv aliases -> https://arxiv.org/abs/<id>
    if matches!(host.as_str(), "arxiv.org" | "www.arxiv.org") {
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        if segs.len() >= 2 && matches!(segs[0], "abs" | "pdf" | "html") {
            let raw_id = segs[1].strip_suffix(".pdf").unwrap_or(segs[1]);
            let (base_id, ver) = split_arxiv_version(raw_id);
            if !base_id.is_empty() {
                version = ver;
                subject_keys.push(format!("arxiv:{base_id}"));
                return Ok(CanonicalUrlInfo {
                    canonical_url: format!("https://arxiv.org/abs/{base_id}"),
                    subject_keys,
                    entry_offset_secs: None,
                    version,
                });
            }
        }
    }

    // 3. GitHub repo & release normalization
    if matches!(host.as_str(), "github.com" | "www.github.com") {
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        if segs.len() >= 2 {
            let owner = segs[0].to_ascii_lowercase();
            let repo = segs[1]
                .strip_suffix(".git")
                .unwrap_or(segs[1])
                .to_ascii_lowercase();
            if is_valid_github_seg(&owner) && is_valid_github_seg(&repo) {
                if segs.len() >= 5 && segs[2] == "releases" && segs[3] == "tag" {
                    let tag = segs[4];
                    subject_keys.push(format!("repo:{owner}/{repo}@{tag}"));
                    return Ok(CanonicalUrlInfo {
                        canonical_url: format!("https://github.com/{owner}/{repo}/releases/tag/{tag}"),
                        subject_keys,
                        entry_offset_secs: None,
                        version: None,
                    });
                }
                let is_repo_alias = segs.len() == 2
                    || (segs.len() >= 3 && matches!(segs[2], "tree" | "blob"));
                if is_repo_alias {
                    subject_keys.push(format!("repo:{owner}/{repo}"));
                    return Ok(CanonicalUrlInfo {
                        canonical_url: format!("https://github.com/{owner}/{repo}"),
                        subject_keys,
                        entry_offset_secs: None,
                        version: None,
                    });
                }
            }
        }
    }

    // 4. X / Twitter status alias -> https://x.com/<user>/status/<id>
    if matches!(
        host.as_str(),
        "twitter.com" | "www.twitter.com" | "mobile.twitter.com" | "x.com" | "www.x.com"
    ) {
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        if segs.len() >= 3 && segs[1] == "status" && segs[2].bytes().all(|b| b.is_ascii_digit()) {
            let user = segs[0].to_ascii_lowercase();
            let status_id = segs[2];
            subject_keys.push(format!("x:{status_id}"));
            return Ok(CanonicalUrlInfo {
                canonical_url: format!("https://x.com/{user}/status/{status_id}"),
                subject_keys,
                entry_offset_secs: None,
                version: None,
            });
        }
    }

    // 5. Generic URL normalization: strip tracking params + sort query pairs + trim trailing slash
    let mut kept_pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            let kl = k.to_ascii_lowercase();
            !kl.starts_with("utm_")
                && !kl.starts_with("mc_")
                && !TRACKING_QUERY_PARAMS.contains(&kl.as_str())
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    kept_pairs.sort();
    parsed
        .set_host(Some(&host))
        .map_err(|e| format!("normalize host: {e}"))?;
    let path = parsed.path().to_string();
    if path.len() > 1 && path.ends_with('/') {
        parsed.set_path(path.trim_end_matches('/'));
    }
    if kept_pairs.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(kept_pairs);
    }

    Ok(CanonicalUrlInfo {
        canonical_url: parsed.to_string(),
        subject_keys,
        entry_offset_secs,
        version: None,
    })
}

fn split_arxiv_version(raw: &str) -> (&str, Option<u32>) {
    if let Some(idx) = raw.rfind('v') {
        let ver_str = &raw[idx + 1..];
        if !ver_str.is_empty() && ver_str.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(v) = ver_str.parse::<u32>() {
                return (&raw[..idx], Some(v));
            }
        }
    }
    (raw, None)
}

fn is_valid_github_seg(s: &str) -> bool {
    !s.is_empty()
        && !matches!(
            s,
            "settings" | "marketplace" | "explore" | "topics" | "orgs" | "users" | "search"
        )
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Hard anti-self-loop check rejecting the configured `target_repo`, `self_hosts`, and embedded
/// Impromptu HTML idempotency markers (`<!-- impromptu:...`).
pub fn is_self_loop_url(raw: &str, target_repo: Option<&str>, self_hosts: &[String]) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("<!-- impromptu:media") || lower.contains("<!-- impromptu:key=") {
        return true;
    }
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
    else {
        return false;
    };
    for self_host in self_hosts {
        let sh = self_host.trim().trim_end_matches('.').to_ascii_lowercase();
        if !sh.is_empty() && (host == sh || host.ends_with(&format!(".{sh}"))) {
            return true;
        }
    }
    if let Some(target) = target_repo.map(str::trim).filter(|s| !s.is_empty()) {
        if matches!(host.as_str(), "github.com" | "www.github.com") {
            let segs: Vec<&str> = parsed
                .path_segments()
                .map(|s| s.filter(|p| !p.is_empty()).collect())
                .unwrap_or_default();
            if segs.len() >= 2 {
                let repo = segs[1].strip_suffix(".git").unwrap_or(segs[1]);
                let slug = format!("{}/{repo}", segs[0]).to_ascii_lowercase();
                if slug == target.to_ascii_lowercase() {
                    return true;
                }
            }
        }
    }
    false
}

/// Extracts unique `owner/repo` slugs referenced inside fetched article/show-notes text.
pub fn extract_github_repo_links(text: &str, target_repo: Option<&str>) -> Vec<String> {
    let mut out = BTreeSet::new();
    let target_lc = target_repo.map(|s| s.trim().to_ascii_lowercase());
    let mut search = text;
    while let Some(idx) = search.find("github.com/") {
        let rest = &search[idx + "github.com/".len()..];
        let token_end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\'' | ',' | ';')
            })
            .unwrap_or(rest.len());
        let candidate = &rest[..token_end];
        let parts: Vec<&str> = candidate.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 {
            let owner = parts[0];
            let repo = parts[1].trim_end_matches(".git").trim_end_matches('.');
            if is_valid_github_seg(&owner.to_ascii_lowercase())
                && is_valid_github_seg(&repo.to_ascii_lowercase())
            {
                let slug = format!("{owner}/{repo}");
                if target_lc.as_deref() != Some(slug.to_ascii_lowercase().as_str()) {
                    out.insert(slug);
                }
            }
        }
        search = &rest[token_end..];
    }
    out.into_iter().take(3).collect()
}

pub fn tokenize_normalized(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

/// 64-bit word-3-gram SimHash over normalized alphanumeric tokens.
pub fn compute_simhash64(text: &str) -> u64 {
    let tokens = tokenize_normalized(text);
    if tokens.is_empty() {
        return 0;
    }
    let mut weights = [0i64; 64];
    let mut add_hash = |h: u64| {
        for (bit, w) in weights.iter_mut().enumerate() {
            if (h >> bit) & 1 == 1 {
                *w += 1;
            } else {
                *w -= 1;
            }
        }
    };
    if tokens.len() < 3 {
        for t in &tokens {
            add_hash(fnv1a64(t.as_bytes()));
        }
    } else {
        for win in tokens.windows(3) {
            let joined = format!("{} {} {}", win[0], win[1], win[2]);
            add_hash(fnv1a64(joined.as_bytes()));
        }
    }
    let mut out = 0u64;
    for (bit, &w) in weights.iter().enumerate() {
        if w > 0 {
            out |= 1u64 << bit;
        }
    }
    out
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn hamming_distance_u64(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

pub fn bigram_jaccard(a: &str, b: &str) -> f64 {
    let ta = tokenize_normalized(a);
    let tb = tokenize_normalized(b);
    if ta.len() < 2 || tb.len() < 2 {
        return token_jaccard(a, b);
    }
    let sa: BTreeSet<(String, String)> =
        ta.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect();
    let sb: BTreeSet<(String, String)> =
        tb.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect();
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

pub fn token_jaccard(a: &str, b: &str) -> f64 {
    let sa: BTreeSet<String> = tokenize_normalized(a).into_iter().collect();
    let sb: BTreeSet<String> = tokenize_normalized(b).into_iter().collect();
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct MediaCursor {
    pub feed_id: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub high_water_ms: Option<i64>,
    pub seen_guids: Vec<String>,
    pub backoff_until_ms: Option<i64>,
    pub consecutive_errors: u32,
    pub last_poll_ms: Option<i64>,
    pub last_error: Option<String>,
}

impl MediaCursor {
    pub fn record_guid(&mut self, guid: &str) {
        let g = guid.trim();
        if g.is_empty() || self.seen_guids.iter().any(|x| x == g) {
            return;
        }
        self.seen_guids.push(g.to_string());
        if self.seen_guids.len() > MAX_SEEN_GUIDS {
            let overflow = self.seen_guids.len() - MAX_SEEN_GUIDS;
            self.seen_guids.drain(0..overflow);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaCluster {
    pub cluster_id: String,
    pub primary_item_id: String,
    pub primary_feed_id: String,
    pub primary_title: String,
    pub member_item_ids: Vec<String>,
    pub member_urls: Vec<String>,
    pub member_feeds: Vec<String>,
    pub subject_keys: Vec<String>,
    pub completeness: ContentCompleteness,
    pub prefilter_score: u8,
    pub status: ClusterStatus,
    pub redistill_count: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub repo_head_sha: Option<String>,
    pub source_summary: Option<String>,
    pub topic_tags: Vec<String>,
    pub filed_issue_refs: Vec<String>,
    pub manual_drop: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaProposalRecord {
    pub proposal_id: String,
    pub cluster_id: String,
    pub index: usize,
    pub status: String, // "queued" | "draft" | "filed" | "quarantined" | "superseded" | "dry_run"
    pub area: String,
    pub title: String,
    pub markdown: String,
    pub idempotency_key: String,
    pub labels: Vec<String>,
    pub primary_feed_id: String,
    pub member_feeds: Vec<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_issue_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leak_violation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_reason: Option<RejectionReason>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct MediaBudgetRecord {
    pub day: String,
    pub distill_calls: u32,
    pub manual_calls: u32,
    pub input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd_micros: u64,
    pub audio_secs: u64,
    pub issues_filed: u32,
    pub exhausted_axis: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct MediaCalibrationRecord {
    pub feed_id: String,
    pub fetched: u64,
    pub clustered: u64,
    pub shortlisted: u64,
    pub distilled: u64,
    pub silent: u64,
    pub filed: u64,
    pub accepted: u64,
    pub landed: u64,
    pub rejected_by_reason: BTreeMap<String, u64>,
    pub deferred: u64,
    pub total_tokens: u64,
    pub total_cost_usd_micros: u64,
    pub smoothed_precision: f64,
    pub recommendation: Option<String>,
}

impl MediaCalibrationRecord {
    pub fn recompute_precision(&mut self) {
        let rejected: u64 = self.rejected_by_reason.values().sum();
        let num = 2.0 + self.accepted as f64;
        let den = 4.0 + self.accepted as f64 + rejected as f64;
        self.smoothed_precision = num / den;
        if self.accepted + rejected >= 6 && self.smoothed_precision < 0.25 {
            self.recommendation = Some(format!(
                "precision {:.2} < 0.25 over {} triaged items; consider pausing or tightening filter",
                self.smoothed_precision,
                self.accepted + rejected
            ));
        } else {
            self.recommendation = None;
        }
    }

    pub fn calibration_multiplier(&self) -> f64 {
        let p_hat = if self.smoothed_precision > 0.0 {
            self.smoothed_precision
        } else {
            0.5
        };
        (0.75 + 0.5 * p_hat).clamp(0.75, 1.25)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngestClusterOutcome {
    SkippedSelfLoop,
    SkippedDuplicate { item_id: String },
    AttachedNearDuplicate { item_id: String, cluster_id: String },
    SkippedArchiveTooOld { item_id: String },
    FilteredOut { item_id: String, cluster_id: String, score: u8 },
    AlreadyDistilledSkipped { item_id: String, cluster_id: String },
    QueuedForDistill { item_id: String, cluster_id: String, score: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetCheckResult {
    Allowed,
    Exhausted { axis: String, detail: String },
}

pub fn cursor_node_id(feed_id: &str) -> String {
    format!("media:cursor:{feed_id}")
}

pub fn item_node_id(canonical_url: &str) -> String {
    format!("media:item:{}", sha256_16(canonical_url))
}

pub fn cluster_node_id(seed: &str) -> String {
    format!("media:cluster:{}", sha256_16(seed))
}

pub fn proposal_node_id(cluster_id: &str, index: usize) -> String {
    let sha = cluster_id.strip_prefix("media:cluster:").unwrap_or(cluster_id);
    format!("media:prop:{sha}:{index}")
}

pub fn budget_node_id(day: &str) -> String {
    format!("media:budget:{day}")
}

pub fn calibration_node_id(feed_id: &str) -> String {
    format!("media:cal:{feed_id}")
}

pub fn full_item_text(item: &MediaItem) -> String {
    let mut out = String::new();
    if !item.title.is_empty() {
        out.push_str(&item.title);
        out.push('\n');
    }
    for seg in &item.segments {
        if !seg.text.trim().is_empty() {
            if let Some(ref loc) = seg.locator {
                out.push('[');
                out.push_str(loc);
                out.push_str("] ");
            }
            out.push_str(seg.text.trim());
            out.push('\n');
        }
    }
    out
}

pub fn compute_prefilter_score(
    item: &MediaItem,
    feed: Option<&MediaFeedConfig>,
    cfg: &MediaConfig,
    member_source_count: usize,
    cal_multiplier: f64,
) -> Option<u8> {
    let combined = full_item_text(item);
    let lower = combined.to_ascii_lowercase();

    for kw in &cfg.exclude_keywords {
        let k = kw.trim().to_ascii_lowercase();
        if !k.is_empty() && lower.contains(&k) {
            return None;
        }
    }

    if matches!(item.kind, MediaSourceKind::GithubReleases) {
        let total_notes_len: usize = item
            .segments
            .iter()
            .filter(|s| matches!(s.role, SegmentRole::ReleaseNotes | SegmentRole::Primary))
            .map(|s| s.text.trim().len())
            .sum();
        if looks_like_patch_release_title(&item.title) && total_notes_len < 200 {
            return None;
        }
    }

    let trust_pct = feed
        .map(MediaFeedConfig::effective_trust_weight_pct)
        .unwrap_or(100) as f64;
    let base_weight = (25.0 * (trust_pct / 100.0)).clamp(5.0, 50.0);

    let mut topic_hits = 0usize;
    for topic in &cfg.include_topics {
        let tl = topic.trim().to_ascii_lowercase();
        if !tl.is_empty() && lower.contains(&tl) {
            topic_hits += 1;
        }
    }
    let mut vocab_hits = 0usize;
    for term in CORE_DOMAIN_VOCAB {
        if lower.contains(term) {
            vocab_hits += 1;
        }
    }
    let topic_points = (topic_hits.min(4) * 10 + vocab_hits.min(6) * 4) as f64;

    let extra_sources = member_source_count.saturating_sub(1);
    let corroboration_bonus = (extra_sources * 15).min(30) as f64;

    let completeness_bonus = match item.completeness {
        ContentCompleteness::FullTranscript
        | ContentCompleteness::FullArticle
        | ContentCompleteness::ReleaseNotes => 15.0,
        ContentCompleteness::AutoCaptions
        | ContentCompleteness::AudioTranscribed
        | ContentCompleteness::RepoReadme => 10.0,
        _ => 4.0,
    };

    let raw = (base_weight + topic_points + corroboration_bonus + completeness_bonus) * cal_multiplier;
    Some(raw.round().clamp(0.0, 100.0) as u8)
}

fn looks_like_patch_release_title(title: &str) -> bool {
    for tok in title.split_whitespace() {
        let clean = tok.trim_start_matches('v');
        let parts: Vec<&str> = clean.split('.').collect();
        if parts.len() == 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            if let Ok(patch) = parts[2].parse::<u32>() {
                if patch > 0 {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Clone)]
pub struct MediaStore {
    store: Store,
    caller: Caller,
}

impl MediaStore {
    pub fn new(store: Store, caller: Caller) -> Self {
        Self { store, caller }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    pub fn load_cursor(&self, feed_id: &str) -> Result<MediaCursor, String> {
        let id = cursor_node_id(feed_id);
        match self.store.node_get(&id)? {
            Some(node) if !node.deleted => {
                let mut cur: MediaCursor = serde_json::from_value(node.body)
                    .map_err(|e| format!("decode media_cursor '{id}': {e}"))?;
                if cur.feed_id.is_empty() {
                    cur.feed_id = feed_id.to_string();
                }
                Ok(cur)
            }
            _ => Ok(MediaCursor {
                feed_id: feed_id.to_string(),
                ..MediaCursor::default()
            }),
        }
    }

    pub fn save_cursor(&self, cursor: &MediaCursor) -> Result<(), String> {
        let id = cursor_node_id(&cursor.feed_id);
        let tags = normalize_tags(&[
            KIND_MEDIA_CURSOR.to_string(),
            TAG_FLYWHEEL_MEDIA.to_string(),
            format!("feed:{}", cursor.feed_id),
        ])?;
        let body = serde_json::to_value(cursor).map_err(|e| format!("encode media_cursor: {e}"))?;
        self.store.node_put(
            &self.caller,
            NodePutReq {
                id: Some(id),
                tags,
                body,
                expected_version: None,
            },
        )?;
        Ok(())
    }

    pub fn load_calibration(&self, feed_id: &str) -> Result<MediaCalibrationRecord, String> {
        let id = calibration_node_id(feed_id);
        match self.store.node_get(&id)? {
            Some(node) if !node.deleted => {
                let mut cal: MediaCalibrationRecord = serde_json::from_value(node.body)
                    .map_err(|e| format!("decode media_calibration '{id}': {e}"))?;
                if cal.feed_id.is_empty() {
                    cal.feed_id = feed_id.to_string();
                }
                Ok(cal)
            }
            _ => Ok(MediaCalibrationRecord {
                feed_id: feed_id.to_string(),
                smoothed_precision: 0.5,
                ..MediaCalibrationRecord::default()
            }),
        }
    }

    pub fn save_calibration(&self, cal: &MediaCalibrationRecord) -> Result<(), String> {
        let id = calibration_node_id(&cal.feed_id);
        let tags = normalize_tags(&[
            KIND_MEDIA_CALIBRATION.to_string(),
            TAG_FLYWHEEL_MEDIA.to_string(),
            format!("feed:{}", cal.feed_id),
        ])?;
        let body = serde_json::to_value(cal).map_err(|e| format!("encode media_calibration: {e}"))?;
        self.store.node_put(
            &self.caller,
            NodePutReq {
                id: Some(id),
                tags,
                body,
                expected_version: None,
            },
        )?;
        Ok(())
    }

    pub fn list_items(&self, limit: usize) -> Result<Vec<MediaItem>, String> {
        let nodes = self.store.node_query(NodeQuery {
            tags: vec![KIND_MEDIA_ITEM.to_string()],
            limit: Some(limit.clamp(1, 500)),
            ..NodeQuery::default()
        })?;
        let mut out = Vec::new();
        for node in nodes {
            if node.deleted {
                continue;
            }
            if let Ok(item) = serde_json::from_value::<MediaItem>(node.body) {
                out.push(item);
            }
        }
        Ok(out)
    }

    pub fn list_clusters(&self, limit: usize) -> Result<Vec<MediaCluster>, String> {
        let nodes = self.store.node_query(NodeQuery {
            tags: vec![KIND_MEDIA_CLUSTER.to_string()],
            limit: Some(limit.clamp(1, 500)),
            ..NodeQuery::default()
        })?;
        let mut out = Vec::new();
        for node in nodes {
            if node.deleted {
                continue;
            }
            if let Ok(cl) = serde_json::from_value::<MediaCluster>(node.body) {
                out.push(cl);
            }
        }
        Ok(out)
    }

    pub fn list_proposals(&self, limit: usize) -> Result<Vec<MediaProposalRecord>, String> {
        let nodes = self.store.node_query(NodeQuery {
            tags: vec![KIND_MEDIA_PROPOSAL.to_string()],
            limit: Some(limit.clamp(1, 500)),
            ..NodeQuery::default()
        })?;
        let mut out = Vec::new();
        for node in nodes {
            if node.deleted {
                continue;
            }
            if let Ok(p) = serde_json::from_value::<MediaProposalRecord>(node.body) {
                out.push(p);
            }
        }
        Ok(out)
    }

    pub fn get_proposal(&self, proposal_id: &str) -> Result<Option<MediaProposalRecord>, String> {
        match self.store.node_get(proposal_id)? {
            Some(node) if !node.deleted => serde_json::from_value(node.body)
                .map(Some)
                .map_err(|e| format!("decode media_proposal '{proposal_id}': {e}")),
            _ => Ok(None),
        }
    }

    pub fn save_proposal(&self, rec: &MediaProposalRecord) -> Result<(), String> {
        let safe_area = rec.area.replace('/', "_");
        let tags = normalize_tags(&[
            KIND_MEDIA_PROPOSAL.to_string(),
            TAG_FLYWHEEL_MEDIA.to_string(),
            format!("status:{}", rec.status),
            format!("area:{safe_area}"),
            format!("feed:{}", rec.primary_feed_id),
        ])?;
        let body = serde_json::to_value(rec).map_err(|e| format!("encode media_proposal: {e}"))?;
        let mut ops = vec![CommitOp::PutNode {
            id: Some(rec.proposal_id.clone()),
            tags,
            owner: OMITTED_ACTOR.to_string(),
            body,
        }];
        ops.push(CommitOp::PutEdge {
            actor: self.caller.principal.clone(),
            src: rec.proposal_id.clone(),
            dst: Handle::Node(rec.cluster_id.clone()),
            kind: Some(EDGE_DERIVED_FROM.to_string()),
        });
        if let Some(ref gh_id) = rec.github_issue_node_id {
            if self.store.node_get(gh_id)?.is_some() {
                ops.push(CommitOp::PutEdge {
                    actor: self.caller.principal.clone(),
                    src: gh_id.clone(),
                    dst: Handle::Node(rec.proposal_id.clone()),
                    kind: Some(EDGE_DERIVED_FROM.to_string()),
                });
            }
        }
        self.store
            .commit_as(&self.caller, &[], &ops)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn save_cluster(&self, cluster: &MediaCluster) -> Result<(), String> {
        let mut tag_list = vec![
            KIND_MEDIA_CLUSTER.to_string(),
            TAG_FLYWHEEL_MEDIA.to_string(),
            format!("status:{}", cluster.status.as_str()),
        ];
        for t in &cluster.topic_tags {
            let clean = t.trim().to_ascii_lowercase().replace(' ', "-");
            if !clean.is_empty() {
                tag_list.push(format!("topic:{clean}"));
            }
        }
        let tags = normalize_tags(&tag_list)?;
        let body = serde_json::to_value(cluster).map_err(|e| format!("encode media_cluster: {e}"))?;
        self.store.node_put(
            &self.caller,
            NodePutReq {
                id: Some(cluster.cluster_id.clone()),
                tags,
                body,
                expected_version: None,
            },
        )?;
        Ok(())
    }

    /// Persists an item (bounded segments for Store compactness), deduplicates by URL + SHA-256 and
    /// 30-day SimHash, clusters across 72h stories, and runs Stage-1 prefiltering.
    pub fn ingest_item(
        &self,
        item: &MediaItem,
        feed: Option<&MediaFeedConfig>,
        cfg: &MediaConfig,
        bypass_prefilter: bool,
        now_ms: i64,
    ) -> Result<IngestClusterOutcome, String> {
        if is_self_loop_url(&item.canonical_url, cfg.target_repo.as_deref(), &cfg.self_hosts)
            || item.primary_url.as_deref().is_some_and(|u| {
                is_self_loop_url(u, cfg.target_repo.as_deref(), &cfg.self_hosts)
            })
        {
            return Ok(IngestClusterOutcome::SkippedSelfLoop);
        }

        if let Some(existing) = self.store.node_get(&item.item_id)? {
            if !existing.deleted {
                if let Ok(prev) = serde_json::from_value::<MediaItem>(existing.body) {
                    if prev.content_sha256 == item.content_sha256 && !bypass_prefilter {
                        return Ok(IngestClusterOutcome::SkippedDuplicate {
                            item_id: item.item_id.clone(),
                        });
                    }
                }
            }
        }

        if !bypass_prefilter {
            if let Some(pub_ms) = item.published_at_ms {
                let max_age_ms = i64::from(cfg.max_age_days) * 86_400_000;
                if now_ms.saturating_sub(pub_ms) > max_age_ms {
                    return Ok(IngestClusterOutcome::SkippedArchiveTooOld {
                        item_id: item.item_id.clone(),
                    });
                }
            }
        }

        let recent_items = self.list_items(250)?;
        let dedup_cutoff = now_ms - DEDUP_WINDOW_DAYS * 86_400_000;

        if !bypass_prefilter && item.content_simhash != 0 {
            for prev in &recent_items {
                if prev.item_id == item.item_id || prev.fetched_at_ms < dedup_cutoff {
                    continue;
                }
                if prev.content_simhash != 0
                    && hamming_distance_u64(prev.content_simhash, item.content_simhash)
                        <= MAX_SIMHASH_HAMMING_DUP
                {
                    if let Some(cluster_id) = self.find_cluster_for_item(&prev.item_id)? {
                        self.persist_bounded_item(item)?;
                        self.attach_item_to_cluster(&cluster_id, item, now_ms)?;
                        return Ok(IngestClusterOutcome::AttachedNearDuplicate {
                            item_id: item.item_id.clone(),
                            cluster_id,
                        });
                    }
                }
            }
        }

        self.persist_bounded_item(item)?;

        let cluster_window_ms = i64::from(cfg.cluster_window_hours) * 3_600_000;
        let clusters = self.list_clusters(250)?;
        let matched = clusters.into_iter().find(|cl| {
            now_ms.saturating_sub(cl.updated_at_ms) <= cluster_window_ms
                && cluster_matches_item(cl, item)
        });

        let cal = self.load_calibration(&item.feed_id)?;
        let cal_mult = cal.calibration_multiplier();

        if let Some(mut cl) = matched {
            let was_proposed = cl.status == ClusterStatus::Proposed;
            let prev_completeness = cl.completeness;
            if !cl.member_item_ids.contains(&item.item_id) {
                cl.member_item_ids.push(item.item_id.clone());
            }
            if !cl.member_urls.contains(&item.canonical_url) {
                cl.member_urls.push(item.canonical_url.clone());
            }
            if let Some(ref p) = item.primary_url {
                if !cl.member_urls.contains(p) {
                    cl.member_urls.push(p.clone());
                }
            }
            if !cl.member_feeds.contains(&item.feed_id) {
                cl.member_feeds.push(item.feed_id.clone());
            }
            for sk in &item.subject_keys {
                if !cl.subject_keys.contains(sk) {
                    cl.subject_keys.push(sk.clone());
                }
            }
            if item.completeness > cl.completeness {
                cl.completeness = item.completeness;
                cl.primary_item_id = item.item_id.clone();
                cl.primary_feed_id = item.feed_id.clone();
                cl.primary_title = item.title.clone();
            }
            cl.updated_at_ms = now_ms;
            if bypass_prefilter {
                cl.manual_drop = true;
            }

            let score = compute_prefilter_score(item, feed, cfg, cl.member_feeds.len(), cal_mult)
                .unwrap_or(0);
            cl.prefilter_score = cl.prefilter_score.max(score);

            if was_proposed {
                self.save_cluster(&cl)?;
                self.put_member_edge(&item.item_id, &cl.cluster_id)?;
                return Ok(IngestClusterOutcome::AlreadyDistilledSkipped {
                    item_id: item.item_id.clone(),
                    cluster_id: cl.cluster_id,
                });
            }

            let can_redistill = matches!(
                cl.status,
                ClusterStatus::Silent | ClusterStatus::SkippedNoTranscript
            ) && item.completeness > prev_completeness
                && cl.redistill_count < MAX_REDISTILLS_PER_CLUSTER;

            if matches!(cl.status, ClusterStatus::Queued | ClusterStatus::Settling)
                || can_redistill
                || bypass_prefilter
            {
                if can_redistill {
                    cl.redistill_count += 1;
                }
                cl.status = ClusterStatus::Queued;
                self.save_cluster(&cl)?;
                self.put_member_edge(&item.item_id, &cl.cluster_id)?;
                return Ok(IngestClusterOutcome::QueuedForDistill {
                    item_id: item.item_id.clone(),
                    cluster_id: cl.cluster_id,
                    score: cl.prefilter_score,
                });
            }

            self.save_cluster(&cl)?;
            self.put_member_edge(&item.item_id, &cl.cluster_id)?;
            return Ok(IngestClusterOutcome::AlreadyDistilledSkipped {
                item_id: item.item_id.clone(),
                cluster_id: cl.cluster_id,
            });
        }

        let score_opt = compute_prefilter_score(item, feed, cfg, 1, cal_mult);
        let score = score_opt.unwrap_or(0);
        let passed = bypass_prefilter || (score_opt.is_some() && score >= cfg.prefilter_min_score);
        let status = if passed {
            ClusterStatus::Queued
        } else {
            ClusterStatus::FilteredOut
        };
        let seed = item
            .primary_url
            .as_deref()
            .unwrap_or(item.canonical_url.as_str());
        let cluster_id = cluster_node_id(seed);
        let mut member_urls = vec![item.canonical_url.clone()];
        if let Some(ref p) = item.primary_url {
            if !member_urls.contains(p) {
                member_urls.push(p.clone());
            }
        }
        let cluster = MediaCluster {
            cluster_id: cluster_id.clone(),
            primary_item_id: item.item_id.clone(),
            primary_feed_id: item.feed_id.clone(),
            primary_title: item.title.clone(),
            member_item_ids: vec![item.item_id.clone()],
            member_urls,
            member_feeds: vec![item.feed_id.clone()],
            subject_keys: item.subject_keys.clone(),
            completeness: item.completeness,
            prefilter_score: score,
            status,
            redistill_count: 0,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            repo_head_sha: None,
            source_summary: None,
            topic_tags: Vec::new(),
            filed_issue_refs: Vec::new(),
            manual_drop: bypass_prefilter,
        };
        self.save_cluster(&cluster)?;
        self.put_member_edge(&item.item_id, &cluster.cluster_id)?;

        if passed {
            Ok(IngestClusterOutcome::QueuedForDistill {
                item_id: item.item_id.clone(),
                cluster_id,
                score,
            })
        } else {
            Ok(IngestClusterOutcome::FilteredOut {
                item_id: item.item_id.clone(),
                cluster_id,
                score,
            })
        }
    }

    fn persist_bounded_item(&self, item: &MediaItem) -> Result<(), String> {
        let mut bounded = item.clone();
        let mut remaining = 48 * 1024usize;
        for seg in &mut bounded.segments {
            if seg.text.len() > remaining {
                let mut cut = remaining;
                while cut > 0 && !seg.text.is_char_boundary(cut) {
                    cut -= 1;
                }
                seg.text.truncate(cut);
            }
            remaining = remaining.saturating_sub(seg.text.len());
        }
        let tags = normalize_tags(&[
            KIND_MEDIA_ITEM.to_string(),
            TAG_FLYWHEEL_MEDIA.to_string(),
            format!("feed:{}", bounded.feed_id),
            format!("kind:{}", bounded.kind.as_str()),
            TAG_UNTRUSTED.to_string(),
        ])?;
        let body = serde_json::to_value(&bounded).map_err(|e| format!("encode media_item: {e}"))?;
        self.store.node_put(
            &self.caller,
            NodePutReq {
                id: Some(bounded.item_id.clone()),
                tags,
                body,
                expected_version: None,
            },
        )?;
        Ok(())
    }

    fn put_member_edge(&self, item_id: &str, cluster_id: &str) -> Result<(), String> {
        self.store.edge_put_kind(
            &self.caller,
            item_id,
            &Handle::Node(cluster_id.to_string()),
            EDGE_MEMBER_OF,
        )?;
        Ok(())
    }

    fn find_cluster_for_item(&self, item_id: &str) -> Result<Option<String>, String> {
        let edges = self
            .store
            .edge_list_kind(Some(item_id), None, Some(EDGE_MEMBER_OF))?;
        Ok(edges
            .into_iter()
            .next()
            .map(|e| e.dst.strip_prefix("node:").unwrap_or(&e.dst).to_string()))
    }

    fn attach_item_to_cluster(
        &self,
        cluster_id: &str,
        item: &MediaItem,
        now_ms: i64,
    ) -> Result<(), String> {
        let Some(node) = self.store.node_get(cluster_id)? else {
            return Ok(());
        };
        let mut cl: MediaCluster = serde_json::from_value(node.body)
            .map_err(|e| format!("decode media_cluster '{cluster_id}': {e}"))?;
        if !cl.member_item_ids.contains(&item.item_id) {
            cl.member_item_ids.push(item.item_id.clone());
        }
        if !cl.member_urls.contains(&item.canonical_url) {
            cl.member_urls.push(item.canonical_url.clone());
        }
        if !cl.member_feeds.contains(&item.feed_id) {
            cl.member_feeds.push(item.feed_id.clone());
        }
        cl.updated_at_ms = now_ms;
        self.save_cluster(&cl)?;
        self.put_member_edge(&item.item_id, &cl.cluster_id)?;
        Ok(())
    }

    pub fn load_budget(&self, day: &str) -> Result<MediaBudgetRecord, String> {
        let id = budget_node_id(day);
        match self.store.node_get(&id)? {
            Some(node) if !node.deleted => {
                let mut b: MediaBudgetRecord = serde_json::from_value(node.body)
                    .map_err(|e| format!("decode media_budget '{id}': {e}"))?;
                if b.day.is_empty() {
                    b.day = day.to_string();
                }
                Ok(b)
            }
            _ => Ok(MediaBudgetRecord {
                day: day.to_string(),
                ..MediaBudgetRecord::default()
            }),
        }
    }

    /// Atomically reserves one Stage-2 distillation call slot in `media:budget:<day>` via Store CAS.
    pub fn try_reserve_distill_call(
        &self,
        day: &str,
        cfg: &MediaBudgetConfig,
        is_manual: bool,
    ) -> Result<BudgetCheckResult, String> {
        let id = budget_node_id(day);
        let tags = normalize_tags(&[KIND_MEDIA_BUDGET.to_string(), TAG_FLYWHEEL_MEDIA.to_string()])?;

        for _attempt in 0..8 {
            let existing = self.store.node_get(&id)?;
            let (pre, mut rec) = match existing {
                Some(ref node) if !node.deleted => (
                    Precondition::NodeVersion {
                        id: id.clone(),
                        expected: node.version,
                    },
                    serde_json::from_value::<MediaBudgetRecord>(node.body.clone())
                        .map_err(|e| format!("decode media_budget '{id}': {e}"))?,
                ),
                _ => (
                    Precondition::NodeVersion {
                        id: id.clone(),
                        expected: 0,
                    },
                    MediaBudgetRecord {
                        day: day.to_string(),
                        ..MediaBudgetRecord::default()
                    },
                ),
            };
            if rec.day.is_empty() {
                rec.day = day.to_string();
            }

            let bg_limit = cfg
                .max_distill_calls_per_day
                .saturating_sub(cfg.manual_reserve_calls_per_day);
            let call_cap = if is_manual {
                cfg.max_distill_calls_per_day
            } else {
                bg_limit
            };
            if rec.distill_calls >= call_cap {
                return Ok(BudgetCheckResult::Exhausted {
                    axis: "distill_calls".to_string(),
                    detail: format!(
                        "distill_calls {} reached cap {} (is_manual={is_manual})",
                        rec.distill_calls, call_cap
                    ),
                });
            }
            if rec.input_tokens >= cfg.max_total_input_tokens_per_day {
                return Ok(BudgetCheckResult::Exhausted {
                    axis: "total_input_tokens".to_string(),
                    detail: format!(
                        "input_tokens {} reached {}",
                        rec.input_tokens, cfg.max_total_input_tokens_per_day
                    ),
                });
            }
            if rec.uncached_input_tokens >= cfg.max_uncached_input_tokens_per_day {
                return Ok(BudgetCheckResult::Exhausted {
                    axis: "uncached_input_tokens".to_string(),
                    detail: format!(
                        "uncached_input_tokens {} reached {}",
                        rec.uncached_input_tokens, cfg.max_uncached_input_tokens_per_day
                    ),
                });
            }
            if rec.output_tokens >= cfg.max_output_tokens_per_day {
                return Ok(BudgetCheckResult::Exhausted {
                    axis: "output_tokens".to_string(),
                    detail: format!(
                        "output_tokens {} reached {}",
                        rec.output_tokens, cfg.max_output_tokens_per_day
                    ),
                });
            }
            let cost_cap_micros = u64::from(cfg.max_cost_cents_per_day) * 10_000;
            if rec.cost_usd_micros >= cost_cap_micros {
                return Ok(BudgetCheckResult::Exhausted {
                    axis: "cost_usd_micros".to_string(),
                    detail: format!(
                        "cost_usd_micros {} reached {}",
                        rec.cost_usd_micros, cost_cap_micros
                    ),
                });
            }

            rec.distill_calls += 1;
            if is_manual {
                rec.manual_calls += 1;
            }
            let body = serde_json::to_value(&rec).map_err(|e| format!("encode media_budget: {e}"))?;
            match self.store.commit_as(
                &self.caller,
                &[pre],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: tags.clone(),
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                }],
            ) {
                Ok(_) => return Ok(BudgetCheckResult::Allowed),
                Err(CommitError::PreconditionFailed { .. }) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("media_budget CAS contention exceeded retries".to_string())
    }

    /// Atomically reserves an issue filing slot (`issues_filed < max_issues_per_day`).
    pub fn try_reserve_issue_slot(
        &self,
        day: &str,
        cfg: &MediaBudgetConfig,
    ) -> Result<BudgetCheckResult, String> {
        let id = budget_node_id(day);
        let tags = normalize_tags(&[KIND_MEDIA_BUDGET.to_string(), TAG_FLYWHEEL_MEDIA.to_string()])?;

        for _attempt in 0..8 {
            let existing = self.store.node_get(&id)?;
            let (pre, mut rec) = match existing {
                Some(ref node) if !node.deleted => (
                    Precondition::NodeVersion {
                        id: id.clone(),
                        expected: node.version,
                    },
                    serde_json::from_value::<MediaBudgetRecord>(node.body.clone())
                        .map_err(|e| format!("decode media_budget '{id}': {e}"))?,
                ),
                _ => (
                    Precondition::NodeVersion {
                        id: id.clone(),
                        expected: 0,
                    },
                    MediaBudgetRecord {
                        day: day.to_string(),
                        ..MediaBudgetRecord::default()
                    },
                ),
            };
            if rec.issues_filed >= cfg.max_issues_per_day {
                return Ok(BudgetCheckResult::Exhausted {
                    axis: "issues_filed".to_string(),
                    detail: format!(
                        "issues_filed {} reached daily cap {}",
                        rec.issues_filed, cfg.max_issues_per_day
                    ),
                });
            }
            rec.issues_filed += 1;
            let body = serde_json::to_value(&rec).map_err(|e| format!("encode media_budget: {e}"))?;
            match self.store.commit_as(
                &self.caller,
                &[pre],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: tags.clone(),
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                }],
            ) {
                Ok(_) => return Ok(BudgetCheckResult::Allowed),
                Err(CommitError::PreconditionFailed { .. }) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("media_budget issue CAS contention exceeded retries".to_string())
    }

    /// Releases a previously reserved daily issue slot when filing fails or replays an existing issue.
    pub fn release_issue_slot(&self, day: &str) -> Result<(), String> {
        let id = budget_node_id(day);
        let tags = normalize_tags(&[KIND_MEDIA_BUDGET.to_string(), TAG_FLYWHEEL_MEDIA.to_string()])?;

        for _attempt in 0..8 {
            let Some(node) = self.store.node_get(&id)? else {
                return Ok(());
            };
            if node.deleted {
                return Ok(());
            }
            let pre = Precondition::NodeVersion {
                id: id.clone(),
                expected: node.version,
            };
            let mut rec = serde_json::from_value::<MediaBudgetRecord>(node.body)
                .map_err(|e| format!("decode media_budget '{id}': {e}"))?;
            if rec.issues_filed == 0 {
                return Ok(());
            }
            rec.issues_filed -= 1;
            let body = serde_json::to_value(&rec).map_err(|e| format!("encode media_budget: {e}"))?;
            match self.store.commit_as(
                &self.caller,
                &[pre],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: tags.clone(),
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                }],
            ) {
                Ok(_) => return Ok(()),
                Err(CommitError::PreconditionFailed { .. }) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("media_budget issue release CAS contention exceeded retries".to_string())
    }

    pub fn record_token_usage(
        &self,
        day: &str,
        input_tokens: u64,
        uncached_input_tokens: u64,
        output_tokens: u64,
        cost_usd_micros: u64,
    ) -> Result<(), String> {
        let id = budget_node_id(day);
        let tags = normalize_tags(&[KIND_MEDIA_BUDGET.to_string(), TAG_FLYWHEEL_MEDIA.to_string()])?;
        for _attempt in 0..8 {
            let existing = self.store.node_get(&id)?;
            let (pre, mut rec) = match existing {
                Some(ref node) if !node.deleted => (
                    Precondition::NodeVersion {
                        id: id.clone(),
                        expected: node.version,
                    },
                    serde_json::from_value::<MediaBudgetRecord>(node.body.clone())
                        .map_err(|e| format!("decode media_budget '{id}': {e}"))?,
                ),
                _ => (
                    Precondition::NodeVersion {
                        id: id.clone(),
                        expected: 0,
                    },
                    MediaBudgetRecord {
                        day: day.to_string(),
                        ..MediaBudgetRecord::default()
                    },
                ),
            };
            rec.input_tokens = rec.input_tokens.saturating_add(input_tokens);
            rec.uncached_input_tokens = rec
                .uncached_input_tokens
                .saturating_add(uncached_input_tokens);
            rec.output_tokens = rec.output_tokens.saturating_add(output_tokens);
            rec.cost_usd_micros = rec.cost_usd_micros.saturating_add(cost_usd_micros);
            let body = serde_json::to_value(&rec).map_err(|e| format!("encode media_budget: {e}"))?;
            match self.store.commit_as(
                &self.caller,
                &[pre],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: tags.clone(),
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                }],
            ) {
                Ok(_) => return Ok(()),
                Err(CommitError::PreconditionFailed { .. }) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("media_budget token usage CAS contention exceeded retries".to_string())
    }

    pub fn count_open_unaccepted_media_issues(&self) -> Result<u32, String> {
        let issues = self.store.node_query(NodeQuery {
            tags: vec![
                KIND_GITHUB_ISSUE.to_string(),
                "state:open".to_string(),
                media_label_tag(),
            ],
            limit: Some(500),
            ..NodeQuery::default()
        })?;

        let mut settled_numbers = HashSet::new();
        let mut settled_node_ids = HashSet::new();
        if let Ok(props) = self.list_proposals(500) {
            for p in props {
                if matches!(p.status.as_str(), "accepted" | "rejected" | "landed") {
                    if let Some(nid) = p.github_issue_node_id {
                        settled_node_ids.insert(nid);
                    } else if let Some(num) = p.github_issue_number {
                        settled_numbers.insert(num);
                    }
                }
            }
        }

        let mut count = 0u32;
        for node in issues {
            if node.deleted {
                continue;
            }
            if !node_has_media_label(&node) {
                continue;
            }
            if node.tags.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "triage:accepted" | "triage:rejected" | "triage:landed"
                )
            }) {
                continue;
            }
            let num = node.body.get("issue_number").and_then(Value::as_u64);
            if settled_node_ids.contains(&node.id)
                || num.is_some_and(|n| settled_numbers.contains(&n))
            {
                continue;
            }
            count = count.saturating_add(1);
        }
        Ok(count)
    }

    pub fn list_queued_proposals(&self, now_ms: i64, limit: usize) -> Result<Vec<MediaProposalRecord>, String> {
        let ttl_ms = QUEUED_PROPOSAL_TTL_DAYS * 86_400_000;
        let props = self.list_proposals(500)?;
        let mut queued: Vec<MediaProposalRecord> = props
            .into_iter()
            .filter(|p| {
                p.status == "queued"
                    && p.leak_violation.is_none()
                    && p.github_issue_number.is_none()
                    && now_ms.saturating_sub(p.created_at_ms) <= ttl_ms
            })
            .collect();
        queued.sort_by_key(|p| p.created_at_ms);
        queued.truncate(limit);
        Ok(queued)
    }

    pub fn check_quota_headroom_with_profiles(
        &self,
        min_quota_remaining_pct: u8,
        quota_profiles: Option<&[Value]>,
        now_ms: i64,
    ) -> Result<Option<String>, String> {
        if min_quota_remaining_pct == 0 {
            return Ok(None);
        }
        let min_frac = f64::from(min_quota_remaining_pct) / 100.0;
        if let Some(profiles) = quota_profiles {
            for p in profiles {
                let key = p.get("bucket_key").and_then(Value::as_str).unwrap_or("unknown");
                if p.get("circuit_open_until_ms")
                    .and_then(Value::as_i64)
                    .is_some_and(|until| until > now_ms)
                {
                    return Ok(Some(format!(
                        "quota profile '{key}' remaining 0.0% < {min_quota_remaining_pct}%"
                    )));
                }
                let constraints: Vec<Value> = match p.get("constraints") {
                    Some(Value::Array(arr)) => arr.clone(),
                    Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_default(),
                    _ => Vec::new(),
                };
                if !constraints.is_empty()
                    && constraints
                        .iter()
                        .all(|c| c.get("kind").and_then(Value::as_str) == Some("unmetered"))
                {
                    continue;
                }
                for c in &constraints {
                    let rem_opt = match c.get("kind").and_then(Value::as_str) {
                        Some("rolling_budget") => {
                            if c.get("reset_at_ms")
                                .and_then(Value::as_i64)
                                .is_some_and(|rt| rt > 0 && rt <= now_ms)
                            {
                                None
                            } else {
                                c.get("remaining_fraction").and_then(Value::as_f64).or_else(|| {
                                    let r = c.get("remaining_units").and_then(Value::as_f64)?;
                                    let l = c.get("limit_units").and_then(Value::as_f64)?;
                                    (l > 0.0).then(|| (r / l).clamp(0.0, 1.0))
                                })
                            }
                        }
                        Some("credit_balance") => {
                            let r = c.get("remaining").and_then(Value::as_f64);
                            let l = c.get("limit").and_then(Value::as_f64);
                            match (r, l) {
                                (Some(rem), _) if rem <= 0.0 => Some(0.0),
                                (Some(rem), Some(lim)) if lim > 0.0 => {
                                    Some((rem / lim).clamp(0.0, 1.0))
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some(rem) = rem_opt.filter(|f| f.is_finite() && *f < min_frac) {
                        return Ok(Some(format!(
                            "quota profile '{key}' remaining {:.1}% < {min_quota_remaining_pct}%",
                            rem * 100.0
                        )));
                    }
                }
            }
        }
        let now_u = u64::try_from(now_ms.max(0)).unwrap_or(0);
        let state_nodes = self.store.node_query(NodeQuery {
            tags: vec![TAG_QUOTA_STATE.to_string()],
            limit: Some(256),
            ..NodeQuery::default()
        })?;
        for node in state_nodes {
            if node.deleted {
                continue;
            }
            if node.id.contains(":quota.mark.") {
                let until = node.body.get("until_ms").and_then(Value::as_u64).unwrap_or(0);
                if until > now_u {
                    return Ok(Some(format!(
                        "active quota 429 cooldown '{}' until {until}",
                        node.id
                    )));
                }
            }
        }
        Ok(None)
    }

    pub fn check_quota_headroom(
        &self,
        min_quota_remaining_pct: u8,
        now_ms: i64,
    ) -> Result<Option<String>, String> {
        self.check_quota_headroom_with_profiles(min_quota_remaining_pct, None, now_ms)
    }

    pub fn recent_triage_context(&self) -> Result<RecentTriageContext, String> {
        let issues = self.store.node_query(NodeQuery {
            tags: vec![KIND_GITHUB_ISSUE.to_string(), "state:open".to_string()],
            limit: Some(50),
            ..NodeQuery::default()
        })?;
        let mut open_titles = Vec::new();
        for n in issues {
            if n.deleted {
                continue;
            }
            let title = n.body.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if !title.is_empty() {
                open_titles.push(title.to_string());
            }
        }

        let props = self.list_proposals(100)?;
        let mut rejected = Vec::new();
        for p in props {
            if p.leak_violation.is_some() || p.status == "quarantined" {
                continue;
            }
            if let Some(reason) = p.rejection_reason {
                rejected.push((p.title, p.area, reason.as_str().to_string()));
                if rejected.len() >= 15 {
                    break;
                }
            }
        }
        Ok((open_titles, rejected))
    }

    pub fn open_self_media_issues(&self) -> Result<Vec<Node>, String> {
        let nodes = self.store.node_query(NodeQuery {
            tags: vec![
                KIND_GITHUB_ISSUE.to_string(),
                TAG_SELF.to_string(),
                media_label_tag(),
            ],
            limit: Some(200),
            ..NodeQuery::default()
        })?;
        Ok(nodes
            .into_iter()
            .filter(|n| !n.deleted && node_has_media_label(n))
            .collect())
    }
}

fn media_label_tag() -> String {
    // Matches `impromptu_github::store_sync::sanitize_tag_value("label:", DEFAULT_MEDIA_LABEL)`
    // where `:` maps to `-` (`"label:source-media"`).
    format!("label:{}", DEFAULT_MEDIA_LABEL.replace(':', "-").to_ascii_lowercase())
}

fn node_has_media_label(node: &Node) -> bool {
    if let Some(labels) = node.body.get("labels").and_then(Value::as_array) {
        return labels
            .iter()
            .filter_map(Value::as_str)
            .any(|l| l.eq_ignore_ascii_case(DEFAULT_MEDIA_LABEL));
    }
    false
}

fn cluster_matches_item(cl: &MediaCluster, item: &MediaItem) -> bool {
    if cl.member_urls.iter().any(|u| u == &item.canonical_url) {
        return true;
    }
    if let Some(ref p) = item.primary_url {
        if cl.member_urls.iter().any(|u| u == p) {
            return true;
        }
    }
    for sk in &item.subject_keys {
        if cl.subject_keys.contains(sk) {
            return true;
        }
    }
    bigram_jaccard(&cl.primary_title, &item.title) >= 0.55
}


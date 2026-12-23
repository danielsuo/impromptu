//! Public-only media fetchers (RSS/Atom, Podcasts, YouTube, X/Twitter, HN, Lobsters, arXiv, GitHub, manual URL).

use crate::media::config::{
    ContentCompleteness, ContentSegment, MediaConfig, MediaFeedConfig, MediaItem, MediaSourceKind,
    SegmentRole,
};
use crate::media::http::{
    HttpRequestBudget, MediaFetchOpts, MediaHttpResponse, SafeMediaHttp,
    DEFAULT_MAX_ARTICLE_BYTES, DEFAULT_MAX_FEED_BYTES, DEFAULT_MAX_TRANSCRIPT_BYTES,
};
use crate::media::store::{
    canonicalize_url, compute_simhash64, full_item_text, is_self_loop_url, item_node_id,
    sha256_hex, MediaCursor,
};
use async_trait::async_trait;
use impromptu_core::plugin::PluginPeerSlot;
use impromptu_turn::plugin::{ToolCallParams, ToolCallResult, METHOD_TOOLS_CALL};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

const TOOL_GITHUB_REPO_PREVIEW: &str = "github_repo_preview";

#[derive(Clone, Debug, Default, Serialize)]
struct GithubRepoPreviewReq {
    repo: Option<String>,
    search_query: Option<String>,
    include_releases: bool,
    include_prereleases: bool,
    etag: Option<String>,
    limit: Option<usize>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct GithubRepoPreviewResp {
    repos: Vec<GithubRepoSummary>,
    releases: Vec<GithubReleaseView>,
    etag: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct GithubRepoSummary {
    repo: String,
    html_url: String,
    description: Option<String>,
    license_spdx: Option<String>,
    stars: u64,
    readme_md: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct GithubReleaseView {
    tag_name: String,
    name: Option<String>,
    prerelease: bool,
    html_url: String,
    published_at: Option<String>,
    body: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct FetchedBatch {
    pub items: Vec<MediaItem>,
    pub cursor: MediaCursor,
    pub errors: Vec<String>,
}

#[async_trait]
pub trait MediaFetcher: Send + Sync {
    async fn fetch_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
    ) -> Result<FetchedBatch, String>;

    async fn fetch_manual_url(
        &self,
        raw_url: &str,
        cfg: &MediaConfig,
        now_ms: i64,
    ) -> Result<MediaItem, String>;

    fn with_poll_budget(&self, _budget: HttpRequestBudget) -> Option<Arc<dyn MediaFetcher>> {
        None
    }
}

#[derive(Clone)]
pub struct HttpMediaFetcher {
    http: SafeMediaHttp,
    peer: Option<PluginPeerSlot>,
}

impl HttpMediaFetcher {
    pub fn new(http: SafeMediaHttp) -> Self {
        Self { http, peer: None }
    }

    pub fn with_peer(http: SafeMediaHttp, peer: PluginPeerSlot) -> Self {
        Self {
            http,
            peer: Some(peer),
        }
    }

    pub fn from_config(_cfg: &MediaConfig) -> Result<Self, String> {
        Ok(Self::new(SafeMediaHttp::with_default_policy()))
    }

    pub fn from_config_with_peer(_cfg: &MediaConfig, peer: PluginPeerSlot) -> Result<Self, String> {
        Ok(Self::with_peer(SafeMediaHttp::with_default_policy(), peer))
    }

    async fn get_text_opts(
        &self,
        url: &str,
        max_bytes: usize,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<Option<(String, MediaHttpResponse)>, String> {
        let opts = MediaFetchOpts {
            max_bytes,
            timeout: self.http.config().text_timeout,
            etag: etag.map(str::to_string),
            last_modified: last_modified.map(str::to_string),
        };
        self.http.get_text(url, &opts).await.map_err(|e| e.message)
    }

    async fn call_github_repo_preview(
        &self,
        req: &GithubRepoPreviewReq,
    ) -> Result<Option<GithubRepoPreviewResp>, String> {
        let Some(ref peer) = self.peer else {
            return Ok(None);
        };
        let Some(rpc) = peer.wait().await else {
            return Ok(None);
        };
        let params = ToolCallParams {
            name: TOOL_GITHUB_REPO_PREVIEW.to_string(),
            args: serde_json::to_value(req).map_err(|e| format!("encode repo_preview: {e}"))?,
            turn: 0,
        };
        match rpc
            .call_typed::<ToolCallParams, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &params,
                Some(Duration::from_secs(30)),
                Some(peer.stop.clone()),
            )
            .await
        {
            Ok(res) => {
                let text = res.text.unwrap_or_default();
                let parsed: GithubRepoPreviewResp = serde_json::from_str(&text)
                    .map_err(|e| format!("decode github_repo_preview output: {e}"))?;
                Ok(Some(parsed))
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("unavailable") || msg.contains("MethodNotFound") || msg.contains("-32601") {
                    Ok(None)
                } else {
                    Err(format!("github_repo_preview failed: {msg}"))
                }
            }
        }
    }
}

#[async_trait]
impl MediaFetcher for HttpMediaFetcher {
    async fn fetch_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
    ) -> Result<FetchedBatch, String> {
        let mut next_cursor = cursor.clone();
        next_cursor.last_poll_ms = Some(now_ms);
        let max_items = (cfg.budget.max_http_requests_per_poll as usize).clamp(1, 20);

        let res = match feed.kind {
            MediaSourceKind::Youtube => {
                self.fetch_youtube_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::RssAtom | MediaSourceKind::Podcast => {
                self.fetch_rss_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::X => {
                self.fetch_x_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::Hn => {
                self.fetch_hn_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::Lobsters => {
                self.fetch_lobsters_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::Arxiv => {
                self.fetch_arxiv_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::GithubReleases => {
                self.fetch_github_releases_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::GithubRepos => {
                self.fetch_github_repos_feed(feed, &mut next_cursor, cfg, now_ms, max_items)
                    .await
            }
            MediaSourceKind::ManualDrop => Ok(Vec::new()),
        };

        match res {
            Ok(items) => {
                next_cursor.consecutive_errors = 0;
                next_cursor.backoff_until_ms = None;
                next_cursor.last_error = None;
                Ok(FetchedBatch {
                    items,
                    cursor: next_cursor,
                    errors: Vec::new(),
                })
            }
            Err(err) => {
                next_cursor.consecutive_errors = next_cursor.consecutive_errors.saturating_add(1);
                let shift = (next_cursor.consecutive_errors.saturating_sub(1)).min(6);
                let backoff_mins = 15i64.saturating_mul(1i64 << shift).min(24 * 60);
                next_cursor.backoff_until_ms = Some(now_ms + backoff_mins * 60_000);
                next_cursor.last_error = Some(err.clone());
                Ok(FetchedBatch {
                    items: Vec::new(),
                    cursor: next_cursor,
                    errors: vec![err],
                })
            }
        }
    }

    async fn fetch_manual_url(
        &self,
        raw_url: &str,
        cfg: &MediaConfig,
        now_ms: i64,
    ) -> Result<MediaItem, String> {
        if is_self_loop_url(raw_url, cfg.target_repo.as_deref(), &cfg.self_hosts) {
            return Err(format!("refusing self-loop URL '{raw_url}'"));
        }
        let info = canonicalize_url(raw_url)?;
        if is_self_loop_url(&info.canonical_url, cfg.target_repo.as_deref(), &cfg.self_hosts) {
            return Err(format!(
                "refusing canonicalized self-loop URL '{}'",
                info.canonical_url
            ));
        }

        if let Some(yt_key) = info.subject_keys.iter().find(|k| k.starts_with("yt:")) {
            let vid = yt_key.trim_start_matches("yt:");
            return self
                .fetch_youtube_video_item("manual", vid, None, None, None, now_ms)
                .await;
        }

        if let Some(arxiv_key) = info.subject_keys.iter().find(|k| k.starts_with("arxiv:")) {
            let aid = arxiv_key.trim_start_matches("arxiv:");
            let query_url = format!("https://export.arxiv.org/api/query?id_list={aid}");
            if let Some((text, _)) = self
                .get_text_opts(&query_url, DEFAULT_MAX_FEED_BYTES, None, None)
                .await?
            {
                let entries = parse_rss_or_atom_feed(&text)?;
                if let Some(e) = entries.into_iter().next() {
                    return build_item_from_entry(
                        "manual",
                        MediaSourceKind::Arxiv,
                        &e,
                        ContentCompleteness::AbstractOnly,
                        now_ms,
                    );
                }
            }
        }

        if let Some(repo_key) = info.subject_keys.iter().find(|k| k.starts_with("repo:")) {
            let slug = repo_key.trim_start_matches("repo:").split('@').next().unwrap_or("");
            if !slug.is_empty() {
                if let Some(preview) = self
                    .call_github_repo_preview(&GithubRepoPreviewReq {
                        repo: Some(slug.to_string()),
                        include_releases: true,
                        include_prereleases: false,
                        limit: Some(5),
                        ..GithubRepoPreviewReq::default()
                    })
                    .await?
                {
                    if let Some(summary) = preview.repos.into_iter().next() {
                        let mut segs = Vec::new();
                        if let Some(ref readme) = summary.readme_md {
                            if !readme.trim().is_empty() {
                                segs.push(ContentSegment {
                                    role: SegmentRole::Readme,
                                    locator: Some("README.md".to_string()),
                                    text: readme.clone(),
                                });
                            }
                        }
                        if let Some(rel) = preview.releases.into_iter().next() {
                            if let Some(body) = rel.body.as_deref() {
                                if !body.trim().is_empty() {
                                    segs.push(ContentSegment {
                                        role: SegmentRole::ReleaseNotes,
                                        locator: Some(rel.tag_name),
                                        text: body.to_string(),
                                    });
                                }
                            }
                        }
                        if segs.is_empty() {
                            segs.push(ContentSegment {
                                role: SegmentRole::Primary,
                                locator: None,
                                text: summary
                                    .description
                                    .clone()
                                    .unwrap_or_else(|| summary.repo.clone()),
                            });
                        }
                        let title = summary
                            .description
                            .map(|d| format!("{}: {d}", summary.repo))
                            .unwrap_or_else(|| summary.repo.clone());
                        let mut item = MediaItem {
                            item_id: item_node_id(&info.canonical_url),
                            feed_id: "manual".to_string(),
                            kind: MediaSourceKind::GithubRepos,
                            canonical_url: info.canonical_url,
                            primary_url: Some(summary.html_url),
                            discussion_url: None,
                            subject_keys: info.subject_keys,
                            title,
                            author: None,
                            published_at_ms: Some(now_ms),
                            fetched_at_ms: now_ms,
                            duration_secs: None,
                            license_spdx: summary.license_spdx,
                            completeness: ContentCompleteness::RepoReadme,
                            content_sha256: String::new(),
                            content_simhash: 0,
                            segments: segs,
                        };
                        finalize_item_hashes(&mut item);
                        return Ok(item);
                    }
                }
            }
        }

        if info.subject_keys.iter().any(|k| k.starts_with("x:")) {
            return self
                .fetch_x_post_item("manual", &info.canonical_url, now_ms)
                .await;
        }

        let Some((text, resp)) = self
            .get_text_opts(&info.canonical_url, DEFAULT_MAX_ARTICLE_BYTES, None, None)
            .await?
        else {
            return Err("unexpected 304 on manual URL".to_string());
        };
        let final_url = match resp {
            MediaHttpResponse::Ok { final_url, .. } => final_url,
            MediaHttpResponse::NotModified => info.canonical_url.clone(),
        };
        let title = extract_html_title(&text).unwrap_or_else(|| info.canonical_url.clone());
        let plain = strip_html_to_text(&text);
        let kind = if info.canonical_url.starts_with("https://github.com/") {
            MediaSourceKind::GithubReleases
        } else {
            MediaSourceKind::ManualDrop
        };
        let completeness = if plain.len() >= 200 {
            ContentCompleteness::FullArticle
        } else {
            ContentCompleteness::MetadataOnly
        };
        let entry = ParsedFeedEntry {
            guid: final_url.clone(),
            title,
            link: final_url,
            primary_link: None,
            discussion_link: None,
            published_ms: Some(now_ms),
            author: None,
            content: plain,
            enclosure_audio_url: None,
        };
        build_item_from_entry("manual", kind, &entry, completeness, now_ms)
    }

    fn with_poll_budget(&self, budget: HttpRequestBudget) -> Option<Arc<dyn MediaFetcher>> {
        Some(Arc::new(Self {
            http: self.http.clone().with_request_budget(budget),
            peer: self.peer.clone(),
        }))
    }
}

impl HttpMediaFetcher {
    async fn fetch_youtube_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        _cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let raw_url = feed
            .url
            .as_deref()
            .ok_or_else(|| format!("YouTube feed '{}' missing `url`", feed.id))?;
        let feed_url = resolve_youtube_feed_url(raw_url)?;
        let Some((text, resp)) = self
            .get_text_opts(
                &feed_url,
                DEFAULT_MAX_FEED_BYTES,
                cursor.etag.as_deref(),
                cursor.last_modified.as_deref(),
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        update_cursor_headers(cursor, &resp);

        let entries = parse_rss_or_atom_feed(&text)?;
        let mut items = Vec::new();
        for entry in entries.into_iter().take(max_items) {
            if !entry.guid.is_empty() && cursor.seen_guids.iter().any(|g| g == &entry.guid) {
                continue;
            }
            if let (Some(hw), Some(pub_ms)) = (cursor.high_water_ms, entry.published_ms) {
                if pub_ms <= hw {
                    continue;
                }
            }
            let info = canonicalize_url(&entry.link)?;
            let Some(vid) = info
                .subject_keys
                .iter()
                .find_map(|k| k.strip_prefix("yt:").map(str::to_string))
            else {
                continue;
            };
            let item = self
                .fetch_youtube_video_item(
                    &feed.id,
                    &vid,
                    Some(&entry.title),
                    Some(&entry.content),
                    entry.published_ms,
                    now_ms,
                )
                .await?;
            cursor.record_guid(&entry.guid);
            if let Some(pub_ms) = entry.published_ms {
                cursor.high_water_ms = Some(cursor.high_water_ms.map_or(pub_ms, |h| h.max(pub_ms)));
            }
            items.push(item);
        }
        Ok(items)
    }

    async fn fetch_youtube_video_item(
        &self,
        feed_id: &str,
        video_id: &str,
        fallback_title: Option<&str>,
        fallback_desc: Option<&str>,
        published_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<MediaItem, String> {
        let watch_url = format!("https://www.youtube.com/watch?v={video_id}");
        let Some((watch_html, _)) = self
            .get_text_opts(&watch_url, DEFAULT_MAX_ARTICLE_BYTES, None, None)
            .await?
        else {
            return Err(format!("unexpected 304 fetching YouTube watch '{watch_url}'"));
        };

        let title = fallback_title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| extract_html_title(&watch_html))
            .unwrap_or_else(|| format!("YouTube {video_id}"));

        let tracks = extract_yt_caption_tracks(&watch_html);
        let mut segments = Vec::new();
        let mut completeness = ContentCompleteness::DescriptionOnly;

        if let Some((track_url, is_asr)) = select_best_caption_track(&tracks) {
            if is_trusted_youtube_caption_url(&track_url, self.http.config().allow_http_loopback) {
                if let Ok(Some((xml, _))) = self
                    .get_text_opts(&track_url, DEFAULT_MAX_TRANSCRIPT_BYTES, None, None)
                    .await
                {
                    let parsed_segs = parse_timedtext_xml(&xml);
                    if !parsed_segs.is_empty() {
                        segments.extend(parsed_segs);
                        completeness = if is_asr {
                            ContentCompleteness::AutoCaptions
                        } else {
                            ContentCompleteness::FullTranscript
                        };
                    }
                }
            }
        }

        let desc = fallback_desc.unwrap_or("").trim();
        if !desc.is_empty() {
            segments.push(ContentSegment {
                role: SegmentRole::Primary,
                locator: Some("description".to_string()),
                text: desc.to_string(),
            });
        }
        if segments.is_empty() {
            segments.push(ContentSegment {
                role: SegmentRole::Primary,
                locator: None,
                text: title.clone(),
            });
            completeness = ContentCompleteness::MetadataOnly;
        }

        let info = canonicalize_url(&watch_url)?;
        let mut item = MediaItem {
            item_id: item_node_id(&info.canonical_url),
            feed_id: feed_id.to_string(),
            kind: MediaSourceKind::Youtube,
            canonical_url: info.canonical_url,
            primary_url: None,
            discussion_url: None,
            subject_keys: info.subject_keys,
            title,
            author: None,
            published_at_ms,
            fetched_at_ms: now_ms,
            duration_secs: None,
            license_spdx: None,
            completeness,
            content_sha256: String::new(),
            content_simhash: 0,
            segments,
        };
        finalize_item_hashes(&mut item);
        Ok(item)
    }

    async fn fetch_rss_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let feed_url = feed
            .url
            .as_deref()
            .ok_or_else(|| format!("RSS/Podcast feed '{}' missing `url`", feed.id))?;
        let Some((text, resp)) = self
            .get_text_opts(
                feed_url,
                DEFAULT_MAX_FEED_BYTES,
                cursor.etag.as_deref(),
                cursor.last_modified.as_deref(),
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        update_cursor_headers(cursor, &resp);

        let entries = parse_rss_or_atom_feed(&text)?;
        let fetch_article = feed.fetch_article.unwrap_or(true);
        let mut items = Vec::new();
        for mut entry in entries.into_iter().take(max_items) {
            if !entry.guid.is_empty() && cursor.seen_guids.iter().any(|g| g == &entry.guid) {
                continue;
            }
            if let (Some(hw), Some(pub_ms)) = (cursor.high_water_ms, entry.published_ms) {
                if pub_ms <= hw {
                    continue;
                }
            }
            if is_self_loop_url(&entry.link, cfg.target_repo.as_deref(), &cfg.self_hosts) {
                continue;
            }
            let mut completeness = if matches!(feed.kind, MediaSourceKind::Podcast) {
                if entry.content.len() >= 1500 {
                    ContentCompleteness::FullTranscript
                } else {
                    ContentCompleteness::ShowNotesOnly
                }
            } else if entry.content.len() >= 1200 {
                ContentCompleteness::FullArticle
            } else {
                ContentCompleteness::DescriptionOnly
            };

            if matches!(feed.kind, MediaSourceKind::RssAtom)
                && fetch_article
                && matches!(completeness, ContentCompleteness::DescriptionOnly)
                && !entry.link.is_empty()
            {
                if let Ok(Some((page_html, _))) = self
                    .get_text_opts(&entry.link, DEFAULT_MAX_ARTICLE_BYTES, None, None)
                    .await
                {
                    let full = strip_html_to_text(&page_html);
                    if full.len() > entry.content.len() {
                        entry.content = full;
                        completeness = ContentCompleteness::FullArticle;
                    }
                }
            }

            let item = build_item_from_entry(&feed.id, feed.kind, &entry, completeness, now_ms)?;
            cursor.record_guid(&entry.guid);
            if let Some(pub_ms) = entry.published_ms {
                cursor.high_water_ms = Some(cursor.high_water_ms.map_or(pub_ms, |h| h.max(pub_ms)));
            }
            items.push(item);
        }
        Ok(items)
    }

    async fn fetch_x_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let Some(raw_url) = feed.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!(
                "X feed '{}' requires a public feed/oEmbed URL in `url`",
                feed.id
            ));
        };
        let Some((text, resp)) = self
            .get_text_opts(
                raw_url,
                DEFAULT_MAX_FEED_BYTES,
                cursor.etag.as_deref(),
                cursor.last_modified.as_deref(),
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        update_cursor_headers(cursor, &resp);

        let trimmed = text.trim();
        if trimmed.starts_with('{') {
            let item = parse_x_oembed_json(&feed.id, raw_url, trimmed, now_ms)?;
            if is_self_loop_url(&item.canonical_url, cfg.target_repo.as_deref(), &cfg.self_hosts) {
                return Ok(Vec::new());
            }
            cursor.record_guid(&item.canonical_url);
            return Ok(vec![item]);
        }

        if trimmed.starts_with('<') && (trimmed.contains("<rss") || trimmed.contains("<feed")) {
            let entries = parse_rss_or_atom_feed(trimmed)?;
            let mut items = Vec::new();
            for entry in entries.into_iter().take(max_items) {
                if !entry.guid.is_empty() && cursor.seen_guids.iter().any(|g| g == &entry.guid) {
                    continue;
                }
                if is_self_loop_url(&entry.link, cfg.target_repo.as_deref(), &cfg.self_hosts) {
                    continue;
                }
                let item = build_item_from_entry(
                    &feed.id,
                    MediaSourceKind::X,
                    &entry,
                    ContentCompleteness::DescriptionOnly,
                    now_ms,
                )?;
                cursor.record_guid(&entry.guid);
                items.push(item);
            }
            return Ok(items);
        }

        let item = self.fetch_x_post_item(&feed.id, raw_url, now_ms).await?;
        cursor.record_guid(&item.canonical_url);
        Ok(vec![item])
    }

    async fn fetch_x_post_item(
        &self,
        feed_id: &str,
        post_url: &str,
        now_ms: i64,
    ) -> Result<MediaItem, String> {
        let info = canonicalize_url(post_url)?;
        let oembed_url = Url::parse_with_params(
            "https://publish.twitter.com/oembed",
            &[("url", info.canonical_url.as_str())],
        )
        .map(|u| u.to_string())
        .map_err(|e| format!("build X oEmbed URL: {e}"))?;
        if let Ok(Some((json_text, _))) = self
            .get_text_opts(&oembed_url, DEFAULT_MAX_FEED_BYTES, None, None)
            .await
        {
            if let Ok(item) = parse_x_oembed_json(feed_id, &info.canonical_url, &json_text, now_ms) {
                return Ok(item);
            }
        }
        let Some((html, _)) = self
            .get_text_opts(&info.canonical_url, DEFAULT_MAX_ARTICLE_BYTES, None, None)
            .await?
        else {
            return Err(format!("unexpected 304 fetching X post '{}'", info.canonical_url));
        };
        let title = extract_html_title(&html).unwrap_or_else(|| info.canonical_url.clone());
        let plain = strip_html_to_text(&html);
        let entry = ParsedFeedEntry {
            guid: info.canonical_url.clone(),
            title,
            link: info.canonical_url,
            primary_link: None,
            discussion_link: None,
            published_ms: Some(now_ms),
            author: None,
            content: plain,
            enclosure_audio_url: None,
        };
        build_item_from_entry(
            feed_id,
            MediaSourceKind::X,
            &entry,
            ContentCompleteness::DescriptionOnly,
            now_ms,
        )
    }

    async fn fetch_hn_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let min_pts = feed.min_points.unwrap_or(120).max(1);
        let url = if let Some(custom_url) = feed.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            custom_url.to_string()
        } else {
            let q = feed.query.as_deref().map(str::trim).unwrap_or("");
            if q.is_empty() || matches!(q, "front_page" | "top" | "best" | "story") {
                format!(
                    "https://hn.algolia.com/api/v1/search_by_date?tags=story&numericFilters=points>={min_pts}&hitsPerPage={max_items}"
                )
            } else {
                let numeric_filter = format!("points>={min_pts}");
                let hits_s = max_items.to_string();
                Url::parse_with_params(
                    "https://hn.algolia.com/api/v1/search_by_date",
                    &[
                        ("tags", "story"),
                        ("query", q),
                        ("numericFilters", numeric_filter.as_str()),
                        ("hitsPerPage", hits_s.as_str()),
                    ],
                )
                .map(|u| u.to_string())
                .map_err(|e| format!("build HN URL: {e}"))?
            }
        };
        let Some((text, _)) = self
            .get_text_opts(&url, DEFAULT_MAX_FEED_BYTES, None, None)
            .await?
        else {
            return Ok(Vec::new());
        };
        let parsed: Value =
            serde_json::from_str(&text).map_err(|e| format!("parse HN Algolia JSON: {e}"))?;
        let hits = parsed
            .get("hits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut items = Vec::new();
        for hit in hits.into_iter().take(max_items) {
            let oid = hit.get("objectID").and_then(Value::as_str).unwrap_or("").trim();
            if oid.is_empty() || cursor.seen_guids.iter().any(|g| g == oid) {
                continue;
            }
            let title = hit.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if title.is_empty() {
                continue;
            }
            let ext_url = hit
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let hn_link = format!("https://news.ycombinator.com/item?id={oid}");
            let link = ext_url.unwrap_or(hn_link.as_str());
            if is_self_loop_url(link, cfg.target_repo.as_deref(), &cfg.self_hosts) {
                continue;
            }
            let pub_ms = hit
                .get("created_at_i")
                .and_then(Value::as_i64)
                .map(|s| s * 1000);
            let mut segments = Vec::new();
            let mut completeness = ContentCompleteness::MetadataOnly;

            if let Some(story_text) = hit
                .get("story_text")
                .and_then(Value::as_str)
                .map(strip_html_to_text)
                .filter(|s| !s.is_empty())
            {
                segments.push(ContentSegment {
                    role: SegmentRole::Primary,
                    locator: None,
                    text: story_text,
                });
                completeness = ContentCompleteness::FullArticle;
            } else if let Some(u) = ext_url {
                if let Ok(Some((page_html, _))) = self
                    .get_text_opts(u, DEFAULT_MAX_ARTICLE_BYTES, None, None)
                    .await
                {
                    let plain = strip_html_to_text(&page_html);
                    if !plain.is_empty() {
                        segments.push(ContentSegment {
                            role: SegmentRole::Primary,
                            locator: None,
                            text: plain,
                        });
                        completeness = ContentCompleteness::FullArticle;
                    }
                }
            }
            if segments.is_empty() {
                segments.push(ContentSegment {
                    role: SegmentRole::Primary,
                    locator: None,
                    text: title.to_string(),
                });
            }

            let info = canonicalize_url(link)?;
            let mut item = MediaItem {
                item_id: item_node_id(&info.canonical_url),
                feed_id: feed.id.clone(),
                kind: MediaSourceKind::Hn,
                canonical_url: info.canonical_url,
                primary_url: ext_url.map(|_| hn_link.clone()),
                discussion_url: Some(hn_link),
                subject_keys: info.subject_keys,
                title: title.to_string(),
                author: hit.get("author").and_then(Value::as_str).map(str::to_string),
                published_at_ms: pub_ms,
                fetched_at_ms: now_ms,
                duration_secs: None,
                license_spdx: None,
                completeness,
                content_sha256: String::new(),
                content_simhash: 0,
                segments,
            };
            finalize_item_hashes(&mut item);
            cursor.record_guid(oid);
            if let Some(ms) = pub_ms {
                cursor.high_water_ms = Some(cursor.high_water_ms.map_or(ms, |h| h.max(ms)));
            }
            items.push(item);
        }
        Ok(items)
    }

    async fn fetch_lobsters_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let feed_url = feed
            .url
            .as_deref()
            .ok_or_else(|| format!("Lobsters feed '{}' missing `url`", feed.id))?;
        let Some((text, resp)) = self
            .get_text_opts(
                feed_url,
                DEFAULT_MAX_FEED_BYTES,
                cursor.etag.as_deref(),
                cursor.last_modified.as_deref(),
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        update_cursor_headers(cursor, &resp);

        let trimmed = text.trim();
        if trimmed.starts_with('<') {
            return self.fetch_rss_feed(feed, cursor, cfg, now_ms, max_items).await;
        }
        let stories: Vec<Value> = serde_json::from_str(trimmed)
            .map_err(|e| format!("parse Lobsters JSON: {e}"))?;
        let min_pts = feed.min_points.unwrap_or(0);
        let mut items = Vec::new();
        for st in stories.into_iter().take(max_items) {
            let sid = st.get("short_id").and_then(Value::as_str).unwrap_or("").trim();
            if sid.is_empty() || cursor.seen_guids.iter().any(|g| g == sid) {
                continue;
            }
            let score = st.get("score").and_then(Value::as_u64).unwrap_or(0) as u32;
            if score < min_pts {
                continue;
            }
            let title = st.get("title").and_then(Value::as_str).unwrap_or("").trim();
            let link = st
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| st.get("comments_url").and_then(Value::as_str).map(str::trim))
                .unwrap_or("");
            if title.is_empty() || link.is_empty() {
                continue;
            }
            if is_self_loop_url(link, cfg.target_repo.as_deref(), &cfg.self_hosts) {
                continue;
            }
            let disc = st.get("comments_url").and_then(Value::as_str).map(str::to_string);
            let pub_ms = st
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(parse_rfc2822_or_iso8601_ms);
            let mut body_text = st
                .get("description_plain")
                .or_else(|| st.get("description"))
                .and_then(Value::as_str)
                .map(strip_html_to_text)
                .unwrap_or_default();
            let mut completeness = if body_text.len() >= 1200 {
                ContentCompleteness::FullArticle
            } else {
                ContentCompleteness::DescriptionOnly
            };
            if body_text.len() < 1200 && feed.fetch_article.unwrap_or(true) {
                if let Ok(Some((html, _))) = self
                    .get_text_opts(link, DEFAULT_MAX_ARTICLE_BYTES, None, None)
                    .await
                {
                    let plain = strip_html_to_text(&html);
                    if plain.len() > body_text.len() {
                        body_text = plain;
                        completeness = ContentCompleteness::FullArticle;
                    }
                }
            }
            let entry = ParsedFeedEntry {
                guid: sid.to_string(),
                title: title.to_string(),
                link: link.to_string(),
                primary_link: None,
                discussion_link: disc,
                published_ms: pub_ms,
                author: st
                    .get("submitter_user")
                    .and_then(|u| u.get("username"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                content: body_text,
                enclosure_audio_url: None,
            };
            let item = build_item_from_entry(
                &feed.id,
                MediaSourceKind::Lobsters,
                &entry,
                completeness,
                now_ms,
            )?;
            cursor.record_guid(sid);
            if let Some(ms) = pub_ms {
                cursor.high_water_ms = Some(cursor.high_water_ms.map_or(ms, |h| h.max(ms)));
            }
            items.push(item);
        }
        Ok(items)
    }

    async fn fetch_arxiv_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        _cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let q = feed
            .url
            .as_deref()
            .or(feed.query.as_deref())
            .ok_or_else(|| format!("arXiv feed '{}' missing `url`", feed.id))?
            .trim();
        let url = if q.starts_with("http://") || q.starts_with("https://") {
            q.to_string()
        } else {
            let max_s = max_items.to_string();
            Url::parse_with_params(
                "https://export.arxiv.org/api/query",
                &[
                    ("search_query", q),
                    ("sortBy", "submittedDate"),
                    ("sortOrder", "descending"),
                    ("max_results", max_s.as_str()),
                ],
            )
            .map(|u| u.to_string())
            .map_err(|e| format!("build arXiv URL: {e}"))?
        };
        let Some((text, resp)) = self
            .get_text_opts(
                &url,
                DEFAULT_MAX_FEED_BYTES,
                cursor.etag.as_deref(),
                cursor.last_modified.as_deref(),
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        update_cursor_headers(cursor, &resp);

        let entries = parse_rss_or_atom_feed(&text)?;
        let mut items = Vec::new();
        for entry in entries.into_iter().take(max_items) {
            if !entry.guid.is_empty() && cursor.seen_guids.iter().any(|g| g == &entry.guid) {
                continue;
            }
            let item = build_item_from_entry(
                &feed.id,
                MediaSourceKind::Arxiv,
                &entry,
                ContentCompleteness::AbstractOnly,
                now_ms,
            )?;
            cursor.record_guid(&entry.guid);
            if let Some(ms) = entry.published_ms {
                cursor.high_water_ms = Some(cursor.high_water_ms.map_or(ms, |h| h.max(ms)));
            }
            items.push(item);
        }
        Ok(items)
    }

    async fn fetch_github_releases_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let raw = feed
            .repo
            .as_deref()
            .or(feed.url.as_deref())
            .ok_or_else(|| format!("GitHub releases feed '{}' missing `repo`", feed.id))?;
        let slug = raw
            .trim()
            .trim_start_matches("https://github.com/")
            .trim_end_matches("/releases.atom")
            .trim_end_matches('/');
        if is_self_loop_url(
            &format!("https://github.com/{slug}"),
            cfg.target_repo.as_deref(),
            &cfg.self_hosts,
        ) {
            return Err(format!("refusing self-loop GitHub releases feed '{slug}'"));
        }

        if let Some(preview) = self
            .call_github_repo_preview(&GithubRepoPreviewReq {
                repo: Some(slug.to_string()),
                include_releases: true,
                include_prereleases: feed.include_prereleases,
                etag: cursor.etag.clone(),
                limit: Some(max_items.min(25)),
                ..GithubRepoPreviewReq::default()
            })
            .await?
        {
            if let Some(e) = preview.etag {
                cursor.etag = Some(e);
            }
            let mut items = Vec::new();
            let repo_license = preview.repos.first().and_then(|r| r.license_spdx.clone());
            for rel in preview.releases.into_iter().take(max_items) {
                if !feed.include_prereleases && rel.prerelease {
                    continue;
                }
                if cursor.seen_guids.iter().any(|g| g == &rel.tag_name) {
                    continue;
                }
                let rel_name = rel.name.as_deref().unwrap_or("").trim();
                let entry = ParsedFeedEntry {
                    guid: rel.tag_name.clone(),
                    title: if rel_name.is_empty() {
                        format!("{slug} {}", rel.tag_name)
                    } else {
                        format!("{slug} {rel_name}")
                    },
                    link: rel.html_url,
                    primary_link: Some(format!("https://github.com/{slug}")),
                    discussion_link: None,
                    published_ms: rel
                        .published_at
                        .as_deref()
                        .and_then(parse_rfc2822_or_iso8601_ms),
                    author: None,
                    content: rel.body.unwrap_or_default(),
                    enclosure_audio_url: None,
                };
                let mut item = build_item_from_entry(
                    &feed.id,
                    MediaSourceKind::GithubReleases,
                    &entry,
                    ContentCompleteness::ReleaseNotes,
                    now_ms,
                )?;
                item.license_spdx = repo_license.clone();
                cursor.record_guid(&rel.tag_name);
                if let Some(ms) = item.published_at_ms {
                    cursor.high_water_ms = Some(cursor.high_water_ms.map_or(ms, |h| h.max(ms)));
                }
                items.push(item);
            }
            return Ok(items);
        }

        let atom_url = format!("https://github.com/{slug}/releases.atom");
        let Some((text, resp)) = self
            .get_text_opts(
                &atom_url,
                DEFAULT_MAX_FEED_BYTES,
                cursor.etag.as_deref(),
                cursor.last_modified.as_deref(),
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        update_cursor_headers(cursor, &resp);

        let entries = parse_rss_or_atom_feed(&text)?;
        let mut items = Vec::new();
        for entry in entries.into_iter().take(max_items) {
            if !entry.guid.is_empty() && cursor.seen_guids.iter().any(|g| g == &entry.guid) {
                continue;
            }
            let item = build_item_from_entry(
                &feed.id,
                MediaSourceKind::GithubReleases,
                &entry,
                ContentCompleteness::ReleaseNotes,
                now_ms,
            )?;
            cursor.record_guid(&entry.guid);
            if let Some(ms) = entry.published_ms {
                cursor.high_water_ms = Some(cursor.high_water_ms.map_or(ms, |h| h.max(ms)));
            }
            items.push(item);
        }
        Ok(items)
    }

    async fn fetch_github_repos_feed(
        &self,
        feed: &MediaFeedConfig,
        cursor: &mut MediaCursor,
        cfg: &MediaConfig,
        now_ms: i64,
        max_items: usize,
    ) -> Result<Vec<MediaItem>, String> {
        let raw_query = feed
            .query
            .as_deref()
            .ok_or_else(|| format!("GitHub repos feed '{}' missing `query`", feed.id))?
            .trim();
        let min_stars = feed.min_stars.unwrap_or(75);
        let full_query = if raw_query.contains("stars:") {
            raw_query.to_string()
        } else {
            format!("{raw_query} stars:>={min_stars}")
        };
        let Some(preview) = self
            .call_github_repo_preview(&GithubRepoPreviewReq {
                search_query: Some(full_query),
                limit: Some(max_items.min(25)),
                ..GithubRepoPreviewReq::default()
            })
            .await?
        else {
            return Err(format!(
                "github_repo_preview unavailable for github_repos feed '{}'",
                feed.id
            ));
        };

        let mut items = Vec::new();
        for repo in preview.repos.into_iter().take(max_items) {
            if cursor.seen_guids.iter().any(|g| g == &repo.repo) {
                continue;
            }
            if is_self_loop_url(&repo.html_url, cfg.target_repo.as_deref(), &cfg.self_hosts) {
                continue;
            }
            if repo.stars < u64::from(min_stars) {
                continue;
            }
            let info = canonicalize_url(&repo.html_url)?;
            let mut segs = Vec::new();
            if let Some(ref desc) = repo.description {
                if !desc.trim().is_empty() {
                    segs.push(ContentSegment {
                        role: SegmentRole::Primary,
                        locator: None,
                        text: desc.trim().to_string(),
                    });
                }
            }
            if let Some(ref readme) = repo.readme_md {
                if !readme.trim().is_empty() {
                    segs.push(ContentSegment {
                        role: SegmentRole::Readme,
                        locator: Some("README.md".to_string()),
                        text: readme.clone(),
                    });
                }
            }
            let completeness = if repo.readme_md.as_deref().is_some_and(|s| !s.is_empty()) {
                ContentCompleteness::RepoReadme
            } else {
                ContentCompleteness::MetadataOnly
            };
            let title = repo
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|d| format!("{}: {d}", repo.repo))
                .unwrap_or_else(|| repo.repo.clone());
            let mut item = MediaItem {
                item_id: item_node_id(&info.canonical_url),
                feed_id: feed.id.clone(),
                kind: MediaSourceKind::GithubRepos,
                canonical_url: info.canonical_url,
                primary_url: None,
                discussion_url: None,
                subject_keys: info.subject_keys,
                title,
                author: None,
                published_at_ms: Some(now_ms),
                fetched_at_ms: now_ms,
                duration_secs: None,
                license_spdx: repo.license_spdx,
                completeness,
                content_sha256: String::new(),
                content_simhash: 0,
                segments: segs,
            };
            finalize_item_hashes(&mut item);
            cursor.record_guid(&repo.repo);
            items.push(item);
        }
        Ok(items)
    }
}

fn update_cursor_headers(cursor: &mut MediaCursor, resp: &MediaHttpResponse) {
    if let MediaHttpResponse::Ok {
        etag,
        last_modified,
        ..
    } = resp
    {
        if let Some(e) = etag {
            cursor.etag = Some(e.clone());
        }
        if let Some(lm) = last_modified {
            cursor.last_modified = Some(lm.clone());
        }
    }
}

fn parse_x_oembed_json(
    feed_id: &str,
    fallback_url: &str,
    raw_json: &str,
    now_ms: i64,
) -> Result<MediaItem, String> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| format!("parse X oEmbed JSON: {e}"))?;
    let post_url = val
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_url);
    let author = val
        .get("author_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let html = val.get("html").and_then(Value::as_str).unwrap_or("");
    let text = strip_html_to_text(html);
    if text.is_empty() {
        return Err("X oEmbed payload contained empty post text".to_string());
    }
    let title = match author.as_deref() {
        Some(a) => format!("Post by {a}"),
        None => post_url.to_string(),
    };
    let entry = ParsedFeedEntry {
        guid: post_url.to_string(),
        title,
        link: post_url.to_string(),
        primary_link: None,
        discussion_link: None,
        published_ms: Some(now_ms),
        author,
        content: text,
        enclosure_audio_url: None,
    };
    build_item_from_entry(
        feed_id,
        MediaSourceKind::X,
        &entry,
        ContentCompleteness::DescriptionOnly,
        now_ms,
    )
}

pub fn resolve_youtube_feed_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if let Ok(parsed) = Url::parse(trimmed) {
        if let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) {
            if host == "youtube.com" || host == "www.youtube.com" {
                if let Some(rest) = parsed.path().strip_prefix("/channel/") {
                    let cid = rest.split('/').next().unwrap_or("").trim();
                    if cid.starts_with("UC") && cid.len() >= 16 {
                        return Ok(format!(
                            "https://www.youtube.com/feeds/videos.xml?channel_id={cid}"
                        ));
                    }
                }
            }
        }
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with("UC") && trimmed.len() >= 16 {
        return Ok(format!(
            "https://www.youtube.com/feeds/videos.xml?channel_id={trimmed}"
        ));
    }
    Err(format!(
        "YouTube feed requires a UC... channel_id or feeds/videos.xml URL (got '{trimmed}')"
    ))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedFeedEntry {
    pub guid: String,
    pub title: String,
    pub link: String,
    pub primary_link: Option<String>,
    pub discussion_link: Option<String>,
    pub published_ms: Option<i64>,
    pub author: Option<String>,
    pub content: String,
    pub enclosure_audio_url: Option<String>,
}

pub fn build_item_from_entry(
    feed_id: &str,
    kind: MediaSourceKind,
    entry: &ParsedFeedEntry,
    completeness: ContentCompleteness,
    now_ms: i64,
) -> Result<MediaItem, String> {
    let info = canonicalize_url(&entry.link)?;
    let role = match kind {
        MediaSourceKind::GithubReleases => SegmentRole::ReleaseNotes,
        MediaSourceKind::GithubRepos => SegmentRole::Readme,
        _ => SegmentRole::Primary,
    };
    let text = if entry.content.trim().is_empty() {
        entry.title.clone()
    } else {
        entry.content.trim().to_string()
    };
    let mut item = MediaItem {
        item_id: item_node_id(&info.canonical_url),
        feed_id: feed_id.to_string(),
        kind,
        canonical_url: info.canonical_url,
        primary_url: entry
            .primary_link
            .as_deref()
            .and_then(|u| canonicalize_url(u).ok())
            .map(|c| c.canonical_url),
        discussion_url: entry
            .discussion_link
            .as_deref()
            .and_then(|u| canonicalize_url(u).ok())
            .map(|c| c.canonical_url),
        subject_keys: info.subject_keys,
        title: entry.title.trim().to_string(),
        author: entry.author.clone(),
        published_at_ms: entry.published_ms,
        fetched_at_ms: now_ms,
        duration_secs: None,
        license_spdx: None,
        completeness,
        content_sha256: String::new(),
        content_simhash: 0,
        segments: vec![ContentSegment {
            role,
            locator: None,
            text,
        }],
    };
    finalize_item_hashes(&mut item);
    Ok(item)
}

pub fn finalize_item_hashes(item: &mut MediaItem) {
    let text = full_item_text(item);
    item.content_sha256 = sha256_hex(text.as_bytes());
    item.content_simhash = compute_simhash64(&text);
}

enum XmlToken {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        empty: bool,
    },
    End {
        name: String,
    },
    Text(String),
}

fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn parse_xml_attrs(raw: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let k_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let key = local_tag_name(&raw[k_start..i]);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        let val = if quote == b'"' || quote == b'\'' {
            i += 1;
            let v_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let v = &raw[v_start..i];
            if i < bytes.len() {
                i += 1;
            }
            unescape_xml_entities(v)
        } else {
            let v_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            unescape_xml_entities(&raw[v_start..i])
        };
        if !key.is_empty() {
            attrs.push((key, val));
        }
    }
    attrs
}

fn find_tag_close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
    }
    None
}

fn scan_xml_tokens(xml: &str) -> Result<Vec<XmlToken>, String> {
    let mut tokens = Vec::new();
    let mut rest = xml;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            tokens.push(XmlToken::Text(unescape_xml_entities(rest)));
            break;
        };
        if lt > 0 {
            tokens.push(XmlToken::Text(unescape_xml_entities(&rest[..lt])));
        }
        let after_lt = &rest[lt + 1..];
        if let Some(after_cdata) = after_lt.strip_prefix("![CDATA[") {
            let end = after_cdata
                .find("]]>")
                .ok_or_else(|| "XML feed parse error: unterminated CDATA".to_string())?;
            tokens.push(XmlToken::Text(after_cdata[..end].to_string()));
            rest = &after_cdata[end + 3..];
            continue;
        }
        if let Some(after_comment) = after_lt.strip_prefix("!--") {
            let end = after_comment
                .find("-->")
                .ok_or_else(|| "XML feed parse error: unterminated comment".to_string())?;
            rest = &after_comment[end + 3..];
            continue;
        }
        let Some(gt) = find_tag_close(after_lt) else {
            return Err("XML feed parse error: unterminated tag".to_string());
        };
        let inside = after_lt[..gt].trim();
        rest = &after_lt[gt + 1..];
        if inside.is_empty() || inside.starts_with('?') || inside.starts_with('!') {
            continue;
        }
        if let Some(end_raw) = inside.strip_prefix('/') {
            let name = local_tag_name(end_raw.trim());
            if !name.is_empty() {
                tokens.push(XmlToken::End { name });
            }
            continue;
        }
        let (body, empty) = if let Some(stripped) = inside.strip_suffix('/') {
            (stripped.trim_end(), true)
        } else {
            (inside, false)
        };
        let split_at = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let name = local_tag_name(&body[..split_at]);
        let attrs = parse_xml_attrs(&body[split_at..]);
        if !name.is_empty() {
            tokens.push(XmlToken::Start { name, attrs, empty });
        }
    }
    Ok(tokens)
}

/// Parses RSS 2.0 (`<item>`) or Atom (`<entry>`, including YouTube, arXiv, and GitHub Releases).
pub fn parse_rss_or_atom_feed(xml: &str) -> Result<Vec<ParsedFeedEntry>, String> {
    let tokens = scan_xml_tokens(xml)?;
    let mut entries = Vec::new();
    let mut cur: Option<ParsedFeedEntry> = None;
    let mut tag_stack: Vec<String> = Vec::new();
    let mut text_buf = String::new();

    for tok in tokens {
        match tok {
            XmlToken::Start { name, attrs, empty } => {
                if cur.is_none() && (name == "item" || name == "entry") {
                    if !empty {
                        cur = Some(ParsedFeedEntry::default());
                    }
                } else if let Some(ref mut entry) = cur {
                    if name == "link" {
                        let href = attrs.iter().find(|(k, _)| k == "href").map(|(_, v)| v.clone());
                        let rel = attrs.iter().find(|(k, _)| k == "rel").map(|(_, v)| v.as_str());
                        if let Some(h) = href {
                            let is_alt = rel.is_none_or(|r| r == "alternate");
                            if is_alt && entry.link.is_empty() {
                                entry.link = h;
                            }
                        }
                    } else if name == "enclosure" {
                        let url = attrs.iter().find(|(k, _)| k == "url").map(|(_, v)| v.clone());
                        let mime = attrs.iter().find(|(k, _)| k == "type").map(|(_, v)| v.as_str());
                        if let Some(u) = url {
                            if mime.is_none_or(|m| m.starts_with("audio/") || m.contains("mp3")) {
                                entry.enclosure_audio_url = Some(u);
                            }
                        }
                    }
                }
                if !empty {
                    tag_stack.push(name);
                    text_buf.clear();
                }
            }
            XmlToken::Text(t) => {
                if cur.is_some() {
                    text_buf.push_str(&t);
                }
            }
            XmlToken::End { name } => {
                tag_stack.pop();
                if let Some(mut entry) = cur.take() {
                    if name == "item" || name == "entry" {
                        if entry.guid.is_empty() {
                            entry.guid = entry.link.clone();
                        }
                        if !entry.title.is_empty() && !entry.link.is_empty() {
                            entries.push(entry);
                        }
                    } else {
                        let val = text_buf.trim().to_string();
                        let parent = tag_stack.last().map(String::as_str).unwrap_or("");
                        match name.as_str() {
                            "title" if entry.title.is_empty() => entry.title = strip_html_to_text(&val),
                            "link" if entry.link.is_empty() && !val.is_empty() => entry.link = val,
                            "guid" | "id" | "videoId" if entry.guid.is_empty() && !val.is_empty() => {
                                entry.guid = val;
                            }
                            "pubDate" | "published" | "updated"
                                if entry.published_ms.is_none() && !val.is_empty() =>
                            {
                                entry.published_ms = parse_rfc2822_or_iso8601_ms(&val);
                            }
                            "name" if parent == "author" && entry.author.is_none() && !val.is_empty() => {
                                entry.author = Some(val);
                            }
                            "encoded" | "content" | "description" | "summary" => {
                                let clean = strip_html_to_text(&val);
                                if clean.len() > entry.content.len() {
                                    entry.content = clean;
                                }
                            }
                            _ => {}
                        }
                        cur = Some(entry);
                    }
                }
                text_buf.clear();
            }
        }
    }

    Ok(entries)
}

/// Extracts YouTube caption track `(baseUrl, is_asr)` tuples from `ytInitialPlayerResponse`.
pub fn extract_yt_caption_tracks(watch_html: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let Some(idx) = watch_html.find("\"captionTracks\"") else {
        return out;
    };
    let slice = &watch_html[idx..];
    let Some(arr_start) = slice.find('[') else {
        return out;
    };
    let arr_slice = &slice[arr_start..];
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    let mut end_idx = None;
    for (i, ch) in arr_slice.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    end_idx = Some(i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end_idx else {
        return out;
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&arr_slice[..end]) else {
        return out;
    };
    for track in arr {
        let Some(base_url) = track.get("baseUrl").and_then(Value::as_str) else {
            continue;
        };
        let lang = track
            .get("languageCode")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !lang.is_empty() && !lang.starts_with("en") {
            continue;
        }
        let is_asr = track.get("kind").and_then(Value::as_str) == Some("asr");
        out.push((base_url.to_string(), is_asr));
    }
    out
}

pub fn select_best_caption_track(tracks: &[(String, bool)]) -> Option<(String, bool)> {
    tracks
        .iter()
        .find(|(_, is_asr)| !*is_asr)
        .cloned()
        .or_else(|| tracks.first().cloned())
}

/// Parses YouTube timedtext XML (`<text start="12.34" ...>...</text>`) into timestamped segments.
pub fn parse_timedtext_xml(xml: &str) -> Vec<ContentSegment> {
    let Ok(tokens) = scan_xml_tokens(xml) else {
        return Vec::new();
    };
    let mut segs = Vec::new();
    let mut cur_start: Option<String> = None;
    let mut buf = String::new();

    for tok in tokens {
        match tok {
            XmlToken::Start { name, attrs, empty } if name == "text" && !empty => {
                cur_start = attrs
                    .iter()
                    .find(|(k, _)| k == "start")
                    .and_then(|(_, v)| v.parse::<f64>().ok())
                    .map(|secs| format_timestamp_secs(secs.max(0.0) as u32));
                buf.clear();
            }
            XmlToken::Text(t) if cur_start.is_some() => {
                buf.push_str(&t);
            }
            XmlToken::End { name } if name == "text" => {
                if let Some(locator) = cur_start.take() {
                    let clean = collapse_ws(&buf);
                    if !clean.is_empty() {
                        segs.push(ContentSegment {
                            role: SegmentRole::Transcript,
                            locator: Some(locator),
                            text: clean,
                        });
                    }
                }
                buf.clear();
            }
            _ => {}
        }
    }
    segs
}

pub fn format_timestamp_secs(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after_open = html[start..].find('>')? + start + 1;
    let end = lower[after_open..].find("</title>")? + after_open;
    let clean = collapse_ws(&unescape_xml_entities(&html[after_open..end]));
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Strips `<script>`, `<style>`, `<nav>`, `<header>`, `<footer>`, and remaining HTML tags cleanly.
pub fn strip_html_to_text(input: &str) -> String {
    if !input.contains('<') && !input.contains('&') {
        return collapse_ws(input);
    }
    let mut cleaned = input.to_string();
    for tag in ["script", "style", "noscript", "svg"] {
        cleaned = strip_tag_block(&cleaned, tag);
    }

    let mut out = String::with_capacity(cleaned.len());
    let mut in_tag = false;
    for ch in cleaned.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_ws(&unescape_xml_entities(&out))
}

pub fn is_trusted_youtube_caption_url(raw: &str, allow_http_loopback: bool) -> bool {
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
    else {
        return false;
    };
    if parsed.scheme() == "https" {
        return host == "youtube.com" || host.ends_with(".youtube.com");
    }
    allow_http_loopback
        && parsed.scheme() == "http"
        && matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn strip_tag_block(input: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let lower = input.to_ascii_lowercase();
    let mut result = String::with_capacity(input.len());
    let mut pos = 0usize;
    while pos < input.len() {
        let Some(rel_start) = lower[pos..].find(&open) else {
            result.push_str(&input[pos..]);
            break;
        };
        let start = pos + rel_start;
        result.push_str(&input[pos..start]);
        if let Some(rel_end) = lower[start..].find(&close) {
            pos = start + rel_end + close.len();
        } else {
            break;
        }
    }
    result
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}

fn local_tag_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_string()
}

pub fn parse_rfc2822_or_iso8601_ms(raw: &str) -> Option<i64> {
    let t = raw.trim();
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(t) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(t) {
        return Some(dt.timestamp_millis());
    }
    None
}

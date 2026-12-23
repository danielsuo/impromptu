//! End-to-end 3-stage media flywheel pipeline: Poll/Ingest -> Distill -> File & Calibrate.

use crate::media::config::{
    parse_repo_slug, ClusterStatus, MediaConfig, MediaItem, MediaSinkMode, RejectionReason,
};
use crate::media::distill::{
    build_repo_brief, scan_for_leaks, validate_and_finalize_proposals, DistillRequest,
    MediaDistiller, ValidatedProposalKind,
};
use crate::media::fetcher::MediaFetcher;
use crate::media::http::HttpRequestBudget;
use crate::media::store::{
    proposal_node_id, utc_day_string, BudgetCheckResult, IngestClusterOutcome, MediaBudgetRecord,
    MediaCalibrationRecord, MediaCluster, MediaCursor, MediaProposalRecord, MediaStore,
    EVENT_TRACE_MEDIA_BUDGET, EVENT_TRACE_MEDIA_QUARANTINED,
};
use async_trait::async_trait;
use impromptu_core::plugin::PluginPeerSlot;
use impromptu_turn::plugin::{ToolCallParams, ToolCallResult, METHOD_TOOLS_CALL};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const TOOL_GITHUB_ISSUE_CREATE: &str = "github_issue_create";
const TOOL_GITHUB_ISSUE_UPDATE: &str = "github_issue_update";

#[derive(Deserialize)]
struct GithubIssueCreateResp {
    issue: GithubIssueView,
    #[serde(default)]
    created: bool,
}

#[derive(Deserialize)]
struct GithubIssueView {
    #[serde(default)]
    repo: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    issue_number: u64,
}

fn format_github_issue_node_id(owner: &str, repo: &str, issue_number: u64) -> String {
    format!(
        "gh:issue:{}:{}:{issue_number}",
        owner.to_ascii_lowercase(),
        repo.to_ascii_lowercase()
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateMediaIssueReq {
    pub repo: Option<String>,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateMediaIssueRes {
    pub node_id: String,
    pub html_url: String,
    pub number: u64,
    pub created: bool,
}

#[async_trait]
pub trait MediaIssueFiler: Send + Sync {
    async fn create_issue(&self, req: &CreateMediaIssueReq) -> Result<CreateMediaIssueRes, String>;

    async fn close_rejected_issue(&self, _repo: Option<&str>, _issue_number: u64) -> Result<(), String> {
        Ok(())
    }
}

/// Calls `github_issue_create` / `github_issue_update` via host `tools/call` reverse-RPC on `PluginPeerSlot`.
#[derive(Clone)]
pub struct PeerToolIssueFiler {
    peer: PluginPeerSlot,
}

impl PeerToolIssueFiler {
    pub fn new(peer: PluginPeerSlot) -> Self {
        Self { peer }
    }
}

#[async_trait]
impl MediaIssueFiler for PeerToolIssueFiler {
    async fn create_issue(&self, req: &CreateMediaIssueReq) -> Result<CreateMediaIssueRes, String> {
        let Some(rpc) = self.peer.wait().await else {
            return Err("plugin peer unavailable for github_issue_create".to_string());
        };
        let params = ToolCallParams {
            name: TOOL_GITHUB_ISSUE_CREATE.to_string(),
            args: json!({
                "repo": req.repo,
                "title": req.title,
                "body": req.body,
                "labels": req.labels,
                "idempotency_key": req.idempotency_key,
            }),
            turn: 0,
        };
        let res: ToolCallResult = rpc
            .call_typed(
                METHOD_TOOLS_CALL,
                &params,
                Some(Duration::from_secs(30)),
                Some(self.peer.stop.clone()),
            )
            .await
            .map_err(|e| format!("tools/call github_issue_create failed: {e}"))?;

        let text = res.text.unwrap_or_default();
        let resp: GithubIssueCreateResp = serde_json::from_str(&text)
            .map_err(|e| format!("decode github_issue_create output JSON: {e}"))?;
        let number = resp.issue.issue_number;
        let node_id = match parse_repo_slug(&resp.issue.repo) {
            Ok((owner, repo)) => format_github_issue_node_id(&owner, &repo, number),
            Err(_) => req
                .repo
                .as_deref()
                .and_then(|r| parse_repo_slug(r).ok())
                .map(|(owner, repo)| format_github_issue_node_id(&owner, &repo, number))
                .unwrap_or_else(|| format!("gh:issue:unknown:{number}")),
        };
        Ok(CreateMediaIssueRes {
            node_id,
            html_url: resp.issue.html_url,
            number,
            created: resp.created,
        })
    }

    async fn close_rejected_issue(&self, repo: Option<&str>, issue_number: u64) -> Result<(), String> {
        if issue_number == 0 {
            return Ok(());
        }
        let Some(rpc) = self.peer.wait().await else {
            return Ok(());
        };
        let params = ToolCallParams {
            name: TOOL_GITHUB_ISSUE_UPDATE.to_string(),
            args: json!({
                "repo": repo,
                "issue_number": issue_number,
                "state": "closed",
                "state_reason": "not_planned",
            }),
            turn: 0,
        };
        let _ = rpc
            .call_typed::<ToolCallParams, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &params,
                Some(Duration::from_secs(30)),
                Some(self.peer.stop.clone()),
            )
            .await;
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct MediaPollReq {
    pub feed_id: Option<String>,
    pub dry_run: Option<bool>,
    pub force: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct MediaPollReport {
    pub feeds_polled: usize,
    pub items_fetched: usize,
    pub items_queued: usize,
    pub items_filtered: usize,
    pub items_deduped: usize,
    pub distill_ran: usize,
    pub proposals_filed: usize,
    pub proposals_drafted: usize,
    pub proposals_queued: usize,
    pub proposals_quarantined: usize,
    pub skipped_reason: Option<String>,
    pub feed_errors: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaIngestReq {
    pub url: String,
    #[serde(default)]
    pub focus_note: Option<String>,
    #[serde(default)]
    pub sink_override: Option<MediaSinkMode>,
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct MediaIngestReport {
    pub item_id: String,
    pub cluster_id: String,
    pub canonical_url: String,
    pub proposals_filed: usize,
    pub proposals_drafted: usize,
    pub proposals_queued: usize,
    pub proposals_quarantined: usize,
    pub proposals_dropped: usize,
    pub proposal_titles: Vec<String>,
    pub issue_urls: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaFeedbackReq {
    pub proposal_id: String,
    pub outcome: String, // "accepted" | "landed" | "rejected" | "deferred"
    #[serde(default)]
    pub reason: Option<RejectionReason>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaPromoteReq {
    pub proposal_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MediaPromoteReport {
    pub proposal_id: String,
    pub issue_url: String,
    pub issue_node_id: String,
    pub issue_number: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MediaStatusReport {
    pub enabled: bool,
    pub sink: MediaSinkMode,
    pub target_repo: Option<String>,
    pub budget: MediaBudgetRecord,
    pub open_unaccepted_issues: u32,
    pub cursors: Vec<MediaCursor>,
    pub calibrations: Vec<MediaCalibrationRecord>,
    pub clusters_queued: usize,
    pub clusters_proposed: usize,
    pub proposals_recent: Vec<MediaProposalRecord>,
    pub quarantined_count: usize,
}

pub struct MediaPipeline {
    pub store: MediaStore,
    pub cfg: MediaConfig,
    pub repo_root: Option<PathBuf>,
    pub fetcher: Arc<dyn MediaFetcher>,
    pub distiller: Arc<dyn MediaDistiller>,
    pub filer: Arc<dyn MediaIssueFiler>,
    pub peer: Option<PluginPeerSlot>,
}

impl MediaPipeline {
    pub fn new(
        store: MediaStore,
        cfg: MediaConfig,
        repo_root: Option<PathBuf>,
        fetcher: Arc<dyn MediaFetcher>,
        distiller: Arc<dyn MediaDistiller>,
        filer: Arc<dyn MediaIssueFiler>,
    ) -> Self {
        Self {
            store,
            cfg,
            repo_root,
            fetcher,
            distiller,
            filer,
            peer: None,
        }
    }

    pub fn with_peer(mut self, peer: PluginPeerSlot) -> Self {
        self.peer = Some(peer);
        self
    }

    pub async fn poll_once(
        &self,
        req: &MediaPollReq,
        now_ms: i64,
    ) -> Result<MediaPollReport, String> {
        let mut report = MediaPollReport::default();
        let privileged = self.store.caller().is_human() || self.store.caller().is_store();
        if !self.cfg.enabled {
            if req.force && !privileged {
                return Err(format!(
                    "flywheel/media_poll force=true requires a human or store principal when disabled (got '{}')",
                    self.store.caller().principal
                ));
            }
            if !req.force {
                report.skipped_reason = Some("flywheel.media.enabled is false".to_string());
                return Ok(report);
            }
        }

        let quota_profiles: Option<Vec<Value>> = if let Some(ref peer) = self.peer {
            peer.state_get("table:quota_profiles?file=telemetry.db")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_array().cloned())
        } else {
            None
        };
        if let Some(reason) = self.store.check_quota_headroom_with_profiles(
            self.cfg.budget.min_quota_remaining_pct,
            quota_profiles.as_deref(),
            now_ms,
        )? {
            report.skipped_reason = Some(reason);
            return Ok(report);
        }

        let scoped_fetcher = self
            .fetcher
            .with_poll_budget(HttpRequestBudget::new(
                self.cfg.budget.max_http_requests_per_poll as usize,
            ))
            .unwrap_or_else(|| self.fetcher.clone());

        let mut in_mem_items: BTreeMap<String, MediaItem> = BTreeMap::new();
        for feed in &self.cfg.feeds {
            if !feed.enabled {
                continue;
            }
            if let Some(ref only_id) = req.feed_id {
                if feed.id != *only_id {
                    continue;
                }
            }
            let cursor = self.store.load_cursor(&feed.id)?;
            if !req.force {
                if let Some(until) = cursor.backoff_until_ms {
                    if until > now_ms {
                        continue;
                    }
                }
                if let Some(last_poll) = cursor.last_poll_ms {
                    let min_interval_ms = (feed.effective_poll_interval_secs() as i64) * 1_000;
                    if now_ms.saturating_sub(last_poll) < min_interval_ms {
                        continue;
                    }
                }
            }

            report.feeds_polled += 1;
            let batch = scoped_fetcher
                .fetch_feed(feed, &cursor, &self.cfg, now_ms)
                .await?;
            self.store.save_cursor(&batch.cursor)?;
            for err in batch.errors {
                report.feed_errors.push(format!("{}: {err}", feed.id));
            }

            let mut cal = self.store.load_calibration(&feed.id)?;
            for item in batch.items {
                report.items_fetched += 1;
                cal.fetched += 1;
                in_mem_items.insert(item.item_id.clone(), item.clone());
                match self
                    .store
                    .ingest_item(&item, Some(feed), &self.cfg, false, now_ms)?
                {
                    IngestClusterOutcome::QueuedForDistill { .. } => {
                        report.items_queued += 1;
                        cal.clustered += 1;
                        cal.shortlisted += 1;
                    }
                    IngestClusterOutcome::FilteredOut { .. } => {
                        report.items_filtered += 1;
                        cal.clustered += 1;
                    }
                    IngestClusterOutcome::SkippedDuplicate { .. }
                    | IngestClusterOutcome::AttachedNearDuplicate { .. }
                    | IngestClusterOutcome::AlreadyDistilledSkipped { .. }
                    | IngestClusterOutcome::SkippedSelfLoop
                    | IngestClusterOutcome::SkippedArchiveTooOld { .. } => {
                        report.items_deduped += 1;
                    }
                }
            }
            self.store.save_calibration(&cal)?;
        }

        let effective_sink = match req.dry_run {
            Some(true) => MediaSinkMode::DryRun,
            _ => self.cfg.sink,
        };

        if effective_sink == MediaSinkMode::GithubIssues {
            let open_unaccepted = self.store.count_open_unaccepted_media_issues()?;
            if open_unaccepted >= self.cfg.budget.max_open_unaccepted_issues {
                report.skipped_reason = Some(format!(
                    "open unaccepted source:media backlog {} >= cap {}",
                    open_unaccepted, self.cfg.budget.max_open_unaccepted_issues
                ));
                return Ok(report);
            }
            if let Some(reason) = self.drain_queued_proposals(now_ms, &mut report).await? {
                report.skipped_reason = Some(reason);
                return Ok(report);
            }
        }

        let clusters = self.store.list_clusters(200)?;
        for cl in clusters {
            if cl.status != ClusterStatus::Queued {
                continue;
            }
            if effective_sink == MediaSinkMode::GithubIssues {
                let open_unaccepted = self.store.count_open_unaccepted_media_issues()?;
                if open_unaccepted >= self.cfg.budget.max_open_unaccepted_issues {
                    report.skipped_reason = Some(format!(
                        "open unaccepted source:media backlog {} >= cap {}",
                        open_unaccepted, self.cfg.budget.max_open_unaccepted_issues
                    ));
                    break;
                }
            }
            let summary = self
                .distill_cluster_inner(&cl, &in_mem_items, effective_sink, None, false, now_ms)
                .await?;
            report.distill_ran += summary.distill_ran;
            report.proposals_filed += summary.filed;
            report.proposals_drafted += summary.drafted;
            report.proposals_queued += summary.queued;
            report.proposals_quarantined += summary.quarantined;
            if summary.budget_exhausted.is_some() {
                report.skipped_reason = summary.budget_exhausted;
                break;
            }
        }

        Ok(report)
    }

    async fn drain_queued_proposals(
        &self,
        now_ms: i64,
        report: &mut MediaPollReport,
    ) -> Result<Option<String>, String> {
        let queued = self.store.list_queued_proposals(now_ms, 50)?;
        if queued.is_empty() {
            return Ok(None);
        }
        let day = utc_day_string(now_ms);
        for mut prop in queued {
            let open_unaccepted = self.store.count_open_unaccepted_media_issues()?;
            if open_unaccepted >= self.cfg.budget.max_open_unaccepted_issues {
                return Ok(Some(format!(
                    "open unaccepted source:media backlog {} >= cap {}",
                    open_unaccepted, self.cfg.budget.max_open_unaccepted_issues
                )));
            }
            if let Some(violation) = scan_for_leaks(&prop.title, &self.cfg.self_hosts)
                .or_else(|| scan_for_leaks(&prop.markdown, &self.cfg.self_hosts))
            {
                prop.status = "quarantined".to_string();
                prop.leak_violation = Some(violation.clone());
                self.store.save_proposal(&prop)?;
                report.proposals_quarantined += 1;
                self.emit_trace(
                    EVENT_TRACE_MEDIA_QUARANTINED,
                    json!({
                        "cluster_id": prop.cluster_id,
                        "proposal_id": prop.proposal_id,
                        "violation": violation,
                    }),
                );
                continue;
            }
            if let BudgetCheckResult::Exhausted { axis, detail } =
                self.store.try_reserve_issue_slot(&day, &self.cfg.budget)?
            {
                self.emit_trace(
                    EVENT_TRACE_MEDIA_BUDGET,
                    json!({ "day": day, "axis": axis, "detail": detail }),
                );
                return Ok(Some(format!("{axis}: {detail}")));
            }
            match self
                .filer
                .create_issue(&CreateMediaIssueReq {
                    repo: self.cfg.target_repo.clone(),
                    title: prop.title.clone(),
                    body: prop.markdown.clone(),
                    labels: prop.labels.clone(),
                    idempotency_key: prop.idempotency_key.clone(),
                })
                .await
            {
                Ok(created) => {
                    if !created.created {
                        let _ = self.store.release_issue_slot(&day);
                    }
                    prop.status = "filed".to_string();
                    prop.github_issue_node_id = Some(created.node_id);
                    prop.github_issue_number = Some(created.number);
                    prop.github_issue_url = Some(created.html_url);
                    self.store.save_proposal(&prop)?;
                    let mut cal = self.store.load_calibration(&prop.primary_feed_id)?;
                    cal.filed += 1;
                    cal.recompute_precision();
                    self.store.save_calibration(&cal)?;
                    report.proposals_filed += 1;
                }
                Err(err)
                    if err.contains("no active tool session")
                        || err.contains("unavailable")
                        || err.contains("MethodNotFound")
                        || err.contains("-32601") =>
                {
                    let _ = self.store.release_issue_slot(&day);
                    return Ok(Some(err));
                }
                Err(err) => {
                    let _ = self.store.release_issue_slot(&day);
                    return Err(err);
                }
            }
        }
        Ok(None)
    }

    pub async fn ingest_manual(
        &self,
        req: &MediaIngestReq,
        now_ms: i64,
    ) -> Result<MediaIngestReport, String> {
        let privileged = self.store.caller().is_human() || self.store.caller().is_store();
        if !privileged {
            if let Some(ov) = req.sink_override {
                if ov == MediaSinkMode::GithubIssues && self.cfg.sink != MediaSinkMode::GithubIssues
                {
                    return Err(format!(
                        "non-privileged caller '{}' cannot escalate sink_override to github_issues",
                        self.store.caller().principal
                    ));
                }
            }
            if req.dry_run == Some(false) && self.cfg.sink == MediaSinkMode::DryRun {
                return Err(format!(
                    "non-privileged caller '{}' cannot override dry_run=false when sink=dry_run",
                    self.store.caller().principal
                ));
            }
        }
        let item = self
            .fetcher
            .fetch_manual_url(&req.url, &self.cfg, now_ms)
            .await?;
        let mut in_mem = BTreeMap::new();
        in_mem.insert(item.item_id.clone(), item.clone());

        let outcome = self
            .store
            .ingest_item(&item, None, &self.cfg, true, now_ms)?;
        let cluster_id = match outcome {
            IngestClusterOutcome::QueuedForDistill { cluster_id, .. }
            | IngestClusterOutcome::FilteredOut { cluster_id, .. }
            | IngestClusterOutcome::AttachedNearDuplicate { cluster_id, .. }
            | IngestClusterOutcome::AlreadyDistilledSkipped { cluster_id, .. } => cluster_id,
            IngestClusterOutcome::SkippedSelfLoop => {
                return Err(format!("refusing self-loop URL '{}'", item.canonical_url));
            }
            IngestClusterOutcome::SkippedDuplicate { .. }
            | IngestClusterOutcome::SkippedArchiveTooOld { .. } => {
                return Err(format!("URL '{}' skipped during ingest", item.canonical_url));
            }
        };

        let cl_node = self
            .store
            .store()
            .node_get(&cluster_id)?
            .ok_or_else(|| format!("missing cluster '{cluster_id}'"))?;
        let cl: MediaCluster = serde_json::from_value(cl_node.body)
            .map_err(|e| format!("decode cluster '{cluster_id}': {e}"))?;

        let effective_sink = if req.dry_run == Some(true) {
            MediaSinkMode::DryRun
        } else {
            req.sink_override.unwrap_or(self.cfg.sink)
        };
        let focus_note = if self.store.caller().principal.starts_with("human:") {
            req.focus_note.clone()
        } else {
            None
        };

        let summary = self
            .distill_cluster_inner(&cl, &in_mem, effective_sink, focus_note, true, now_ms)
            .await?;

        Ok(MediaIngestReport {
            item_id: item.item_id,
            cluster_id,
            canonical_url: item.canonical_url,
            proposals_filed: summary.filed,
            proposals_drafted: summary.drafted,
            proposals_queued: summary.queued,
            proposals_quarantined: summary.quarantined,
            proposals_dropped: summary.dropped,
            proposal_titles: summary.titles,
            issue_urls: summary.issue_urls,
        })
    }

    async fn distill_cluster_inner(
        &self,
        cluster: &MediaCluster,
        in_mem_items: &BTreeMap<String, MediaItem>,
        sink_mode: MediaSinkMode,
        focus_note: Option<String>,
        is_manual: bool,
        now_ms: i64,
    ) -> Result<ClusterDistillSummary, String> {
        let day = utc_day_string(now_ms);
        if let BudgetCheckResult::Exhausted { axis, detail } =
            self.store
                .try_reserve_distill_call(&day, &self.cfg.budget, is_manual)?
        {
            self.emit_trace(
                EVENT_TRACE_MEDIA_BUDGET,
                json!({ "day": day, "axis": axis, "detail": detail }),
            );
            return Ok(ClusterDistillSummary {
                budget_exhausted: Some(format!("{axis}: {detail}")),
                ..ClusterDistillSummary::default()
            });
        }

        let mut items = Vec::new();
        for item_id in &cluster.member_item_ids {
            if let Some(it) = in_mem_items.get(item_id) {
                items.push(it.clone());
            } else if let Some(node) = self.store.store().node_get(item_id)? {
                if !node.deleted {
                    if let Ok(it) = serde_json::from_value::<MediaItem>(node.body) {
                        items.push(it);
                    }
                }
            }
        }
        if items.is_empty() {
            return Ok(ClusterDistillSummary::default());
        }

        let (open_titles, recent_rejections) = self.store.recent_triage_context()?;
        let repo_brief = build_repo_brief(
            self.repo_root.as_deref(),
            open_titles,
            recent_rejections,
            &self.cfg.self_hosts,
            &self.cfg.brief,
        )?;

        let distill_res = match self
            .distiller
            .distill(&DistillRequest {
                model: self.cfg.distill_model.clone(),
                cluster: cluster.clone(),
                items: items.clone(),
                repo_brief: repo_brief.clone(),
                focus_note,
                max_input_tokens_per_call: self.cfg.budget.max_input_tokens_per_call,
            })
            .await
        {
            Ok(r) => r,
            Err(err) => {
                if err.contains("unavailable") || err.contains("MethodNotFound") || err.contains("-32601") {
                    return Ok(ClusterDistillSummary {
                        queued: 1,
                        ..ClusterDistillSummary::default()
                    });
                }
                return Err(err);
            }
        };

        self.store.record_token_usage(
            &day,
            distill_res.input_tokens,
            distill_res.uncached_input_tokens,
            distill_res.output_tokens,
            distill_res.cost_usd_micros,
        )?;

        let mut cal = self.store.load_calibration(&cluster.primary_feed_id)?;
        cal.distilled += 1;
        cal.total_tokens = cal
            .total_tokens
            .saturating_add(distill_res.input_tokens + distill_res.output_tokens);
        cal.total_cost_usd_micros = cal
            .total_cost_usd_micros
            .saturating_add(distill_res.cost_usd_micros);

        let validated = validate_and_finalize_proposals(
            cluster,
            &items,
            &distill_res.output,
            &repo_brief,
            &self.cfg,
            self.repo_root.as_deref(),
        );

        let mut next_cluster = cluster.clone();
        next_cluster.source_summary = (!distill_res.output.source_summary.trim().is_empty())
            .then(|| distill_res.output.source_summary.clone());
        next_cluster.topic_tags = distill_res
            .output
            .proposals
            .iter()
            .flat_map(|p| p.topic_tags.iter().cloned())
            .collect();
        next_cluster.updated_at_ms = now_ms;

        let mut out = ClusterDistillSummary {
            distill_ran: 1,
            ..ClusterDistillSummary::default()
        };

        for (idx, item_res) in validated.into_iter().enumerate() {
            match item_res {
                ValidatedProposalKind::Dropped { .. } => {
                    out.dropped += 1;
                }
                ValidatedProposalKind::Quarantined {
                    title,
                    area,
                    markdown,
                    idempotency_key,
                    labels,
                    violation,
                } => {
                    let pid = proposal_node_id(&cluster.cluster_id, idx);
                    let rec = MediaProposalRecord {
                        proposal_id: pid.clone(),
                        cluster_id: cluster.cluster_id.clone(),
                        index: idx,
                        status: "quarantined".to_string(),
                        area,
                        title: title.clone(),
                        markdown,
                        idempotency_key,
                        labels,
                        primary_feed_id: cluster.primary_feed_id.clone(),
                        member_feeds: cluster.member_feeds.clone(),
                        created_at_ms: now_ms,
                        github_issue_node_id: None,
                        github_issue_number: None,
                        github_issue_url: None,
                        leak_violation: Some(violation.clone()),
                        rejection_reason: None,
                    };
                    self.store.save_proposal(&rec)?;
                    self.emit_trace(
                        EVENT_TRACE_MEDIA_QUARANTINED,
                        json!({
                            "proposal_id": pid,
                            "cluster_id": cluster.cluster_id,
                            "title": title,
                            "violation": violation,
                        }),
                    );
                    out.quarantined += 1;
                }
                ValidatedProposalKind::Accepted(prop) => {
                    let pid = proposal_node_id(&cluster.cluster_id, idx);
                    out.titles.push(prop.title.clone());
                    match sink_mode {
                        MediaSinkMode::DryRun | MediaSinkMode::StoreDraft => {
                            let status = if sink_mode == MediaSinkMode::DryRun {
                                "dry_run"
                            } else {
                                "draft"
                            };
                            let rec = MediaProposalRecord {
                                proposal_id: pid,
                                cluster_id: cluster.cluster_id.clone(),
                                index: idx,
                                status: status.to_string(),
                                area: prop.area,
                                title: prop.title,
                                markdown: prop.markdown,
                                idempotency_key: prop.idempotency_key,
                                labels: prop.labels,
                                primary_feed_id: cluster.primary_feed_id.clone(),
                                member_feeds: cluster.member_feeds.clone(),
                                created_at_ms: now_ms,
                                github_issue_node_id: None,
                                github_issue_number: None,
                                github_issue_url: None,
                                leak_violation: None,
                                rejection_reason: None,
                            };
                            self.store.save_proposal(&rec)?;
                            out.drafted += 1;
                        }
                        MediaSinkMode::GithubIssues => {
                            let backlog_hit = if !is_manual {
                                let open_cnt = self.store.count_open_unaccepted_media_issues()?;
                                if open_cnt >= self.cfg.budget.max_open_unaccepted_issues {
                                    Some(format!(
                                        "open unaccepted source:media backlog {open_cnt} >= cap {}",
                                        self.cfg.budget.max_open_unaccepted_issues
                                    ))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(detail) = backlog_hit {
                                let rec = MediaProposalRecord {
                                    proposal_id: pid,
                                    cluster_id: cluster.cluster_id.clone(),
                                    index: idx,
                                    status: "queued".to_string(),
                                    area: prop.area,
                                    title: prop.title,
                                    markdown: prop.markdown,
                                    idempotency_key: prop.idempotency_key,
                                    labels: prop.labels,
                                    primary_feed_id: cluster.primary_feed_id.clone(),
                                    member_feeds: cluster.member_feeds.clone(),
                                    created_at_ms: now_ms,
                                    github_issue_node_id: None,
                                    github_issue_number: None,
                                    github_issue_url: None,
                                    leak_violation: None,
                                    rejection_reason: None,
                                };
                                self.store.save_proposal(&rec)?;
                                self.emit_trace(
                                    EVENT_TRACE_MEDIA_BUDGET,
                                    json!({ "day": day, "axis": "open_backlog", "detail": detail }),
                                );
                                out.queued += 1;
                                out.budget_exhausted = Some(detail);
                                continue;
                            }
                            match self.store.try_reserve_issue_slot(&day, &self.cfg.budget)? {
                                BudgetCheckResult::Exhausted { axis, detail } => {
                                    let rec = MediaProposalRecord {
                                        proposal_id: pid,
                                        cluster_id: cluster.cluster_id.clone(),
                                        index: idx,
                                        status: "queued".to_string(),
                                        area: prop.area,
                                        title: prop.title,
                                        markdown: prop.markdown,
                                        idempotency_key: prop.idempotency_key,
                                        labels: prop.labels,
                                        primary_feed_id: cluster.primary_feed_id.clone(),
                                        member_feeds: cluster.member_feeds.clone(),
                                        created_at_ms: now_ms,
                                        github_issue_node_id: None,
                                        github_issue_number: None,
                                        github_issue_url: None,
                                        leak_violation: None,
                                        rejection_reason: None,
                                    };
                                    self.store.save_proposal(&rec)?;
                                    self.emit_trace(
                                        EVENT_TRACE_MEDIA_BUDGET,
                                        json!({ "day": day, "axis": axis, "detail": detail }),
                                    );
                                    out.queued += 1;
                                    out.budget_exhausted = Some(format!("{axis}: {detail}"));
                                }
                                BudgetCheckResult::Allowed => {
                                    match self
                                        .filer
                                        .create_issue(&CreateMediaIssueReq {
                                            repo: self.cfg.target_repo.clone(),
                                            title: prop.title.clone(),
                                            body: prop.markdown.clone(),
                                            labels: prop.labels.clone(),
                                            idempotency_key: prop.idempotency_key.clone(),
                                        })
                                        .await
                                    {
                                        Ok(created) => {
                                            if !created.created {
                                                let _ = self.store.release_issue_slot(&day);
                                            }
                                            let rec = MediaProposalRecord {
                                                proposal_id: pid,
                                                cluster_id: cluster.cluster_id.clone(),
                                                index: idx,
                                                status: "filed".to_string(),
                                                area: prop.area,
                                                title: prop.title,
                                                markdown: prop.markdown,
                                                idempotency_key: prop.idempotency_key,
                                                labels: prop.labels,
                                                primary_feed_id: cluster.primary_feed_id.clone(),
                                                member_feeds: cluster.member_feeds.clone(),
                                                created_at_ms: now_ms,
                                                github_issue_node_id: Some(created.node_id.clone()),
                                                github_issue_number: Some(created.number),
                                                github_issue_url: Some(created.html_url.clone()),
                                                leak_violation: None,
                                                rejection_reason: None,
                                            };
                                            self.store.save_proposal(&rec)?;
                                            next_cluster.filed_issue_refs.push(created.node_id);
                                            out.issue_urls.push(created.html_url);
                                            out.filed += 1;
                                            cal.filed += 1;
                                        }
                                        Err(err)
                                            if err.contains("no active tool session")
                                                || err.contains("unavailable")
                                                || err.contains("MethodNotFound")
                                                || err.contains("-32601") =>
                                        {
                                            let _ = self.store.release_issue_slot(&day);
                                            let rec = MediaProposalRecord {
                                                proposal_id: pid,
                                                cluster_id: cluster.cluster_id.clone(),
                                                index: idx,
                                                status: "queued".to_string(),
                                                area: prop.area,
                                                title: prop.title,
                                                markdown: prop.markdown,
                                                idempotency_key: prop.idempotency_key,
                                                labels: prop.labels,
                                                primary_feed_id: cluster.primary_feed_id.clone(),
                                                member_feeds: cluster.member_feeds.clone(),
                                                created_at_ms: now_ms,
                                                github_issue_node_id: None,
                                                github_issue_number: None,
                                                github_issue_url: None,
                                                leak_violation: None,
                                                rejection_reason: None,
                                            };
                                            self.store.save_proposal(&rec)?;
                                            out.queued += 1;
                                        }
                                        Err(err) => {
                                            let _ = self.store.release_issue_slot(&day);
                                            return Err(err);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if out.filed + out.drafted + out.queued > 0 {
            next_cluster.status = ClusterStatus::Proposed;
        } else if out.quarantined > 0 {
            next_cluster.status = ClusterStatus::Quarantined;
        } else {
            next_cluster.status = ClusterStatus::Silent;
            cal.silent += 1;
        }
        self.store.save_cluster(&next_cluster)?;
        cal.recompute_precision();
        self.store.save_calibration(&cal)?;

        Ok(out)
    }

    pub async fn record_feedback(
        &self,
        req: &MediaFeedbackReq,
    ) -> Result<MediaCalibrationRecord, String> {
        if !self.store.caller().is_human() && !self.store.caller().is_store() {
            return Err(format!(
                "flywheel/media_feedback requires a human or store principal (got '{}')",
                self.store.caller().principal
            ));
        }
        let mut prop = self
            .store
            .get_proposal(&req.proposal_id)?
            .ok_or_else(|| format!("unknown media_proposal '{}'", req.proposal_id))?;

        let outcome = req.outcome.trim().to_ascii_lowercase();
        let mut cal = self.store.load_calibration(&prop.primary_feed_id)?;
        if prop.status == outcome {
            return Ok(cal);
        }
        let prev_status = prop.status.clone();
        let mut close_issue_num: Option<u64> = None;
        match outcome.as_str() {
            "accepted" => {
                if prev_status == "landed" {
                    return Ok(cal);
                }
                prop.status = "accepted".to_string();
                cal.accepted += 1;
            }
            "landed" => {
                prop.status = "landed".to_string();
                if prev_status != "accepted" {
                    cal.accepted += 1;
                }
                cal.landed += 1;
            }
            "rejected" => {
                let reason = req.reason.unwrap_or(RejectionReason::LowSignalSource);
                prop.status = "rejected".to_string();
                prop.rejection_reason = Some(reason);
                *cal.rejected_by_reason
                    .entry(reason.as_str().to_string())
                    .or_insert(0) += 1;
                if self.cfg.sync_reject_closes_issue {
                    close_issue_num = prop.github_issue_number.or_else(|| {
                        prop.github_issue_url.as_deref().and_then(|url| {
                            url.rsplit('/').next().and_then(|seg| seg.parse::<u64>().ok())
                        })
                    });
                }
            }
            "deferred" => {
                prop.status = "deferred".to_string();
                cal.deferred += 1;
            }
            other => {
                return Err(format!(
                    "unsupported feedback outcome '{other}' (expected accepted|landed|rejected|deferred)"
                ));
            }
        }
        self.store.save_proposal(&prop)?;
        cal.recompute_precision();
        self.store.save_calibration(&cal)?;
        if let Some(issue_num) = close_issue_num {
            let _ = self
                .filer
                .close_rejected_issue(self.cfg.target_repo.as_deref(), issue_num)
                .await;
        }
        Ok(cal)
    }

    pub async fn promote_proposal(
        &self,
        req: &MediaPromoteReq,
        now_ms: i64,
    ) -> Result<MediaPromoteReport, String> {
        if !self.store.caller().is_human() {
            return Err(format!(
                "flywheel/media_promote requires a human principal (got '{}')",
                self.store.caller().principal
            ));
        }
        let mut prop = self
            .store
            .get_proposal(&req.proposal_id)?
            .ok_or_else(|| format!("unknown media_proposal '{}'", req.proposal_id))?;
        if prop.status == "rejected" {
            return Err(format!(
                "proposal '{}' was rejected and cannot be promoted",
                prop.proposal_id
            ));
        }
        if prop.status == "filed" || prop.status == "accepted" || prop.status == "landed" {
            if let (Some(url), Some(nid)) = (&prop.github_issue_url, &prop.github_issue_node_id) {
                return Ok(MediaPromoteReport {
                    proposal_id: prop.proposal_id,
                    issue_url: url.clone(),
                    issue_node_id: nid.clone(),
                    issue_number: prop.github_issue_number.unwrap_or_else(|| {
                        url.rsplit('/')
                            .next()
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0)
                    }),
                });
            }
        }
        if let Some(violation) = scan_for_leaks(&prop.title, &self.cfg.self_hosts)
            .or_else(|| scan_for_leaks(&prop.markdown, &self.cfg.self_hosts))
        {
            prop.status = "quarantined".to_string();
            prop.leak_violation = Some(violation.clone());
            self.store.save_proposal(&prop)?;
            return Err(format!(
                "proposal '{}' blocked by leak firewall: {violation}",
                prop.proposal_id
            ));
        }
        let day = utc_day_string(now_ms);
        if let BudgetCheckResult::Exhausted { axis, detail } =
            self.store.try_reserve_issue_slot(&day, &self.cfg.budget)?
        {
            return Err(format!("daily issue cap exhausted ({axis}): {detail}"));
        }
        let created = match self
            .filer
            .create_issue(&CreateMediaIssueReq {
                repo: self.cfg.target_repo.clone(),
                title: prop.title.clone(),
                body: prop.markdown.clone(),
                labels: prop.labels.clone(),
                idempotency_key: prop.idempotency_key.clone(),
            })
            .await
        {
            Ok(res) => res,
            Err(err) => {
                let _ = self.store.release_issue_slot(&day);
                return Err(err);
            }
        };
        if !created.created {
            let _ = self.store.release_issue_slot(&day);
        }
        prop.status = "filed".to_string();
        prop.leak_violation = None;
        prop.github_issue_node_id = Some(created.node_id.clone());
        prop.github_issue_number = Some(created.number);
        prop.github_issue_url = Some(created.html_url.clone());
        self.store.save_proposal(&prop)?;
        Ok(MediaPromoteReport {
            proposal_id: prop.proposal_id,
            issue_url: created.html_url,
            issue_node_id: created.node_id,
            issue_number: created.number,
        })
    }

    pub fn status_report(&self, now_ms: i64) -> Result<MediaStatusReport, String> {
        let day = utc_day_string(now_ms);
        let budget = self.store.load_budget(&day)?;
        let open_unaccepted_issues = self.store.count_open_unaccepted_media_issues()?;
        let mut cursors = Vec::new();
        let mut calibrations = Vec::new();
        for f in &self.cfg.feeds {
            cursors.push(self.store.load_cursor(&f.id)?);
            calibrations.push(self.store.load_calibration(&f.id)?);
        }
        let clusters = self.store.list_clusters(250)?;
        let clusters_queued = clusters
            .iter()
            .filter(|c| c.status == ClusterStatus::Queued)
            .count();
        let clusters_proposed = clusters
            .iter()
            .filter(|c| c.status == ClusterStatus::Proposed)
            .count();
        let proposals_recent = self.store.list_proposals(50)?;
        let quarantined_count = proposals_recent
            .iter()
            .filter(|p| p.status == "quarantined")
            .count();
        Ok(MediaStatusReport {
            enabled: self.cfg.enabled,
            sink: self.cfg.sink,
            target_repo: self.cfg.target_repo.clone(),
            budget,
            open_unaccepted_issues,
            cursors,
            calibrations,
            clusters_queued,
            clusters_proposed,
            proposals_recent,
            quarantined_count,
        })
    }

    fn emit_trace(&self, kind: &str, payload: Value) {
        let _ = self
            .store
            .store()
            .emit_event(self.store.caller(), kind, "flywheel", Some(payload));
    }
}

#[derive(Default)]
struct ClusterDistillSummary {
    distill_ran: usize,
    filed: usize,
    drafted: usize,
    queued: usize,
    quarantined: usize,
    dropped: usize,
    titles: Vec<String>,
    issue_urls: Vec<String>,
    budget_exhausted: Option<String>,
}


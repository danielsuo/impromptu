//! `impromptu_media` (`packages/media`): standalone public-only external media acquisition,
//! Store-backed URL canonicalization & clustering, two-stage distillation with untrusted-input
//! delimiter isolation + evidence-quote verification + outbound leak firewall, and idempotent
//! proposal filing (`specs/packages.md` §7.3 `W4.3`).
//!
//! Zero `impromptu_turn`, zero `impromptu_flywheel`, zero sibling plugin dependencies, and zero
//! `unsafe` code.

#![forbid(unsafe_code)]

pub mod config;
pub mod distill;
pub mod fetcher;
pub mod http;
pub mod pipeline;
pub mod plugin_rpc;
pub mod store;

pub use config::{
    parse_repo_slug, sanitize_slug, AudioPolicy, AudioProvider, ClusterStatus, ContentCompleteness,
    ContentSegment, DistillVerdict, DistilledProposal, DistillationOutput, EvidenceQuote,
    IssueGranularity, MediaAudioConfig, MediaBriefConfig, MediaBudgetConfig, MediaConfig,
    MediaFeedConfig, MediaItem, MediaSinkMode, MediaSourceKind, NonAdopt, ProposalKind,
    RejectionReason, RubricScores, SegmentRole, DEFAULT_MEDIA_LABEL,
};
pub use distill::{
    build_distill_prompt, build_repo_brief, generate_nonce_hex_16, parse_distillation_json,
    render_proposal_markdown, sanitize_inline_title, sanitize_untrusted_markdown, scan_for_leaks,
    validate_and_finalize_proposals, verify_evidence_quote, DistillRequest, DistillResponse,
    MediaDistiller, PeerModelDistiller, RepoBrief, ValidatedProposal, ValidatedProposalKind,
};
pub use fetcher::{
    build_item_from_entry, extract_html_title, extract_yt_caption_tracks, format_timestamp_secs,
    is_trusted_youtube_caption_url, parse_rfc2822_or_iso8601_ms, parse_rss_or_atom_feed,
    parse_timedtext_xml, resolve_youtube_feed_url, select_best_caption_track, strip_html_to_text,
    FetchedBatch, HttpMediaFetcher, MediaFetcher, ParsedFeedEntry,
};
pub use http::{
    decode_bounded_encoding, parse_retry_after_secs, DnsLookupFn, MediaFetchOpts, MediaHttpError,
    MediaHttpResponse, SafeMediaHttp, SafeMediaHttpConfig, DEFAULT_MAX_ARTICLE_BYTES,
    DEFAULT_MAX_FEED_BYTES, DEFAULT_MAX_TRANSCRIPT_BYTES,
};
pub use pipeline::{
    CreateMediaIssueReq, CreateMediaIssueRes, MediaFeedbackReq, MediaIngestReport, MediaIngestReq,
    MediaIssueFiler, MediaPipeline, MediaPollReport, MediaPollReq, MediaPromoteReport,
    MediaPromoteReq, MediaStatusReport, PeerToolIssueFiler,
};
pub use plugin_rpc::{
    build_media_plugin, build_media_plugin_with_env, build_media_plugin_with_store,
    media_contract_methods, media_plugin_methods, run_plugin_io, run_plugin_io_with_env,
    run_stdio_plugin, sync_media_poller_lifecycle, MediaRuntimeConfig, MediaStoreSlot,
    MEDIA_PACKAGE_TOML, MEDIA_PLUGIN_TOML, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION,
};
pub use store::{
    budget_node_id, calibration_node_id, canonicalize_url, cluster_node_id,
    compute_prefilter_score, compute_simhash64, cursor_node_id, extract_github_repo_links,
    full_item_text, hamming_distance_u64, is_self_loop_url, item_node_id, now_epoch_ms,
    proposal_node_id, sha256_16, sha256_hex, utc_day_string, BudgetCheckResult, CanonicalUrlInfo,
    IngestClusterOutcome, MediaBudgetRecord, MediaCalibrationRecord, MediaCluster, MediaCursor,
    MediaProposalRecord, MediaStore, BUDGET_RETENTION_DAYS, CLUSTER_SETTLE_MINS, DEDUP_WINDOW_DAYS,
    EDGE_DERIVED_FROM, EDGE_MEMBER_OF, EVENT_TRACE_MEDIA_BUDGET, EVENT_TRACE_MEDIA_QUARANTINED,
    KIND_GITHUB_ISSUE, KIND_MEDIA_BUDGET, KIND_MEDIA_CALIBRATION, KIND_MEDIA_CLUSTER,
    KIND_MEDIA_CURSOR, KIND_MEDIA_ITEM, KIND_MEDIA_PROPOSAL, MAX_REDISTILLS_PER_CLUSTER,
    MAX_SEEN_GUIDS, MAX_SIMHASH_HAMMING_DUP, QUEUED_PROPOSAL_TTL_DAYS, TAG_FLYWHEEL_MEDIA,
    TAG_UNTRUSTED,
};

pub const MEDIA_GROUP_NAME: &str = "media";

pub const TOOL_MEDIA_POLL: &str = "media_poll";
pub const TOOL_MEDIA_INGEST: &str = "media_ingest";
pub const TOOL_MEDIA_STATUS: &str = "media_status";
pub const TOOL_MEDIA_FEEDBACK: &str = "media_feedback";

pub const METHOD_MEDIA_POLL: &str = "media/poll";
pub const METHOD_MEDIA_INGEST: &str = "media/ingest";
pub const METHOD_MEDIA_STATUS: &str = "media/status";
pub const METHOD_MEDIA_FEEDBACK: &str = "media/feedback";
pub const METHOD_MEDIA_PROMOTE: &str = "media/promote";

pub const TOOL_FLYWHEEL_MEDIA_POLL: &str = "flywheel_media_poll";
pub const TOOL_FLYWHEEL_MEDIA_INGEST: &str = "flywheel_media_ingest";
pub const TOOL_FLYWHEEL_MEDIA_STATUS: &str = "flywheel_media_status";
pub const TOOL_FLYWHEEL_MEDIA_FEEDBACK: &str = "flywheel_media_feedback";

pub const METHOD_FLYWHEEL_MEDIA_POLL: &str = "flywheel/media_poll";
pub const METHOD_FLYWHEEL_MEDIA_INGEST: &str = "flywheel/media_ingest";
pub const METHOD_FLYWHEEL_MEDIA_STATUS: &str = "flywheel/media_status";
pub const METHOD_FLYWHEEL_MEDIA_FEEDBACK: &str = "flywheel/media_feedback";
pub const METHOD_FLYWHEEL_MEDIA_PROMOTE: &str = "flywheel/media_promote";

use impromptu_core::plugin::PluginPeerSlot;
use impromptu_store::{Caller, Store};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Returns the pure `impromptu_core::state` graph node and edge schemas owned by `packages/media`
/// (`media_cursor`, `media_item`, `media_cluster`, `media_proposal`, `media_budget`,
/// `media_calibration`, and `member_of: media_item -> media_cluster`).
pub fn media_graph_schemas() -> Result<
    (
        Vec<impromptu_core::state::NodeSchema>,
        Vec<impromptu_core::state::EdgeSchema>,
    ),
    String,
> {
    use impromptu_core::state::{EdgeKind, EdgeSchema, NodeKind, NodeSchema};
    let mut nodes = Vec::with_capacity(6);
    for kind in [
        KIND_MEDIA_CURSOR,
        KIND_MEDIA_ITEM,
        KIND_MEDIA_CLUSTER,
        KIND_MEDIA_PROPOSAL,
        KIND_MEDIA_BUDGET,
        KIND_MEDIA_CALIBRATION,
    ] {
        nodes.push(NodeSchema::new(NodeKind::new(kind)?));
    }
    let edges = vec![EdgeSchema::new(
        EdgeKind::new(EDGE_MEMBER_OF)?,
        [NodeKind::new(KIND_MEDIA_ITEM)?],
        [NodeKind::new(KIND_MEDIA_CLUSTER)?],
    )];
    Ok((nodes, edges))
}

/// Idempotently registers the `packages/media` graph node/edge schemas onto `reg`.
pub fn register_media_graph_schemas(
    reg: &mut impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    let (nodes, edges) = media_graph_schemas()?;
    for schema in nodes {
        if reg
            .node_schema(schema.kind.as_str())
            .is_none_or(|cur| cur != &schema)
        {
            reg.register_node(schema)?;
        }
    }
    for schema in edges {
        if reg
            .edge_schema(schema.kind.as_str())
            .is_none_or(|cur| cur != &schema)
        {
            reg.register_edge(schema)?;
        }
    }
    Ok(())
}

/// Registers `packages/media` graph schemas onto `store` when `ProtectedWrites` is active.
pub fn register_media_schemas_on_store(store: &Store) -> Result<(), String> {
    if store.hooks().is_none() {
        return Ok(());
    }
    store.register_graph_schemas(register_media_graph_schemas)
}

/// Builds a live [`MediaPipeline`] backed by HTTP fetchers, [`PeerModelDistiller`], and
/// [`PeerToolIssueFiler`].
pub fn build_live_pipeline(
    store: Store,
    caller: Caller,
    cfg: MediaConfig,
    repo_root: Option<PathBuf>,
    peer: PluginPeerSlot,
) -> Result<MediaPipeline, String> {
    let media_store = MediaStore::new(store, caller);
    let fetcher = Arc::new(HttpMediaFetcher::from_config_with_peer(&cfg, peer.clone())?);
    let distiller = Arc::new(PeerModelDistiller::new(peer.clone()));
    let filer = Arc::new(PeerToolIssueFiler::new(peer.clone()));
    Ok(
        MediaPipeline::new(media_store, cfg, repo_root, fetcher, distiller, filer)
            .with_peer(peer),
    )
}

/// Spawns the background media poll timer loop on an isolated Tokio runtime thread so synchronous
/// `Store` RPCs never block the host Store daemon's Tokio workers.
pub fn spawn_media_poller_loop(
    store: Store,
    caller: Caller,
    cfg: MediaConfig,
    repo_root: Option<PathBuf>,
    peer: PluginPeerSlot,
    stop: CancellationToken,
) {
    let interval_secs = cfg
        .feeds
        .iter()
        .filter(|f| f.enabled)
        .map(|f| f.effective_poll_interval_secs())
        .min()
        .unwrap_or(3_600)
        .max(60);
    let done = run_on_isolated_runtime("imp-media", async move {
        let Ok(pipeline) = build_live_pipeline(store, caller, cfg, repo_root, peer) else {
            return;
        };
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Let the first tick run after a brief startup settle, honoring early cancellation.
        tokio::select! {
            biased;
            () = stop.cancelled() => return,
            () = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
        }
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                _ = ticker.tick() => {
                    let _ = pipeline.poll_once(&MediaPollReq::default(), now_epoch_ms()).await;
                }
            }
        }
    });
    tokio::spawn(done);
}

pub(crate) fn run_on_isolated_runtime<F>(
    name: &'static str,
    fut: F,
) -> impl Future<Output = ()> + Send + 'static
where
    F: Future<Output = ()> + Send + 'static,
{
    let abort = CancellationToken::new();
    let abort_guard = abort.clone().drop_guard();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("[media] {name} runtime init failed: {err}");
                    return;
                }
            };
            rt.block_on(async move {
                tokio::select! {
                    biased;
                    () = abort.cancelled() => {}
                    () = fut => {}
                }
            });
            rt.shutdown_timeout(std::time::Duration::from_secs(1));
            let _ = done_tx.send(());
        });
    if let Err(err) = spawned {
        eprintln!("[media] failed to spawn {name} thread: {err}");
    }
    async move {
        let _abort_guard = abort_guard;
        let _ = done_rx.await;
    }
}


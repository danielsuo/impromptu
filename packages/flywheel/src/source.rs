//! Flywheel source adapters (`FlywheelSource` trait + Store channel, GitHub issues/PRs, command).

use crate::channel::{FLYWHEEL_CHANNEL, TAG_FLYWHEEL_TASK_ROOT, query_all_nodes_by_tag};
use crate::config::{FlywheelSourceConfig, TriageMode};
use crate::landing_gate::has_tag;
use crate::leak_guard::{
    parse_repo_slug, sanitize_inline_title, scan_for_leaks, EDGE_DERIVED_FROM, KIND_GITHUB_ISSUE,
};
use crate::scrub_flywheel_child_env;
use crate::triage::{
    author_matches_trusted, binding_node_id, is_human_principal, issue_revision_fingerprint,
    load_binding_node, normalize_author, pr_revision_fingerprint, ExecutionPhase, FlywheelBinding,
    LandedArtifact, ScopedFut, SourceItem, SourceItemKind, TriageState, FLYWHEEL_BINDING_PREFIX,
    FLYWHEEL_BINDING_TAG,
};
use crate::child::{
    connect_sibling_plugin_rpc, connect_sibling_plugin_rpc_with_registry, run_command_pgid,
    shutdown_sibling_plugin_rpc, CommandRunOutcome,
};
use impromptu_core::plugin::{
    Capability, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL, PluginPeerSlot,
    ToolCallParams, ToolCallResult,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::state::{
    canonical_caller_principal, commit_error_to_rpc, epoch_now_ms,
    inspect_sovereign_roster, normalize_tag, normalize_tags,
    parse_and_validate_bridge_request, redact_uri_passwords_in_text, validate_id,
    BridgeCommitParams, BridgeReadParams, BridgeStoreRequest, Caller, CommitError, CommitOp,
    CommitResult, Edge, Handle, Node, NodeQuery, Precondition, StoreBackend, StoreBackendExt,
    StoreRead, StoreReadResult, StoreSnapshot, BRIDGE_METHOD_STORE_COMMIT,
    BRIDGE_METHOD_STORE_READ, DEFAULT_HUMAN_PRINCIPAL, MAX_SCOPE_INHERITANCE_HOPS,
    MAX_SNAPSHOT_READS, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

const GITHUB_PLUGIN_NAME: &str = "github";
const GITHUB_BIN_NAME: &str = "impromptu-github";
const DEFAULT_GITHUB_TOKEN_ENV: &str = "GITHUB_TOKEN";
const TOOL_GITHUB_ISSUE_LIST: &str = "github_issue_list";
const TOOL_GITHUB_ISSUE_COMMENT: &str = "github_issue_comment";
const TOOL_GITHUB_ISSUE_UPDATE: &str = "github_issue_update";
const TOOL_GITHUB_COMMIT_LOOKUP: &str = "github_commit_lookup";
const METHOD_GITHUB_ISSUE_LIST: &str = "github/issue_list";
const METHOD_GITHUB_ISSUE_COMMENT: &str = "github/issue_comment";
const METHOD_GITHUB_ISSUE_UPDATE: &str = "github/issue_update";
const METHOD_GITHUB_COMMIT_LOOKUP: &str = "github/commit_lookup";
const METHOD_GITHUB_SYNC: &str = "github/sync";
const GITHUB_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const GITHUB_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const PEER_SLOT_READY_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub(crate) enum SourceRpcPeer {
    Slot(PluginPeerSlot),
    Direct(RpcPeer),
}

impl SourceRpcPeer {
    async fn call_tool(&self, name: &str, args: Value) -> Result<ToolCallResult, RpcError> {
        let params = ToolCallParams {
            name: name.to_string(),
            args,
            turn: 0,
        };
        match self {
            Self::Slot(slot) => {
                let Some(rpc) = tokio::time::timeout(PEER_SLOT_READY_TIMEOUT, slot.wait())
                    .await
                    .ok()
                    .flatten()
                else {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "tools/call bridge unavailable",
                    ));
                };
                rpc.call_typed(
                    METHOD_TOOLS_CALL,
                    &params,
                    Some(GITHUB_RPC_TIMEOUT),
                    Some(slot.stop.clone()),
                )
                .await
            }
            Self::Direct(rpc) => {
                rpc.call_typed(METHOD_TOOLS_CALL, &params, Some(GITHUB_RPC_TIMEOUT), None)
                    .await
            }
        }
    }
}

pub const TAG_FLYWHEEL_SOURCE_REPLY: &str = "flywheel_source_reply";
const SOURCE_CMD_TIMEOUT_SECS: u64 = 30;
const STORE_QUERY_PAGE_LIMIT: usize = 500;
const TAG_FEEDBACK: &str = "feedback";
const TAG_STATUS_OPEN: &str = "status:open";
const TAG_TASK: &str = "task";
const TAG_GOAL: &str = "goal";
const EDGE_ADDRESSES: &str = "addresses";
const MAX_CONTEXT_VIEW_BYTES: usize = 32;
const MAX_CONTEXT_URL_BYTES: usize = 512;

/// Tags that disqualify a Store node from being treated as a feedback submission even when it
/// carries a `feedback` topic tag (note: channel-posted UI feedback intentionally carries
/// `message` alongside `feedback` + `status:open`, so `message` is not listed here).
const NON_FEEDBACK_NODE_TAGS: &[&str] = &[
    TAG_TASK,
    TAG_GOAL,
    "actor",
    "agent",
    "human",
    FLYWHEEL_BINDING_TAG,
    "review",
    "state",
    "lock",
    "channel",
    "auto_audit",
    TAG_FLYWHEEL_TASK_ROOT,
    TAG_FLYWHEEL_SOURCE_REPLY,
];

const NON_FEEDBACK_ID_PREFIXES: &[&str] = &[
    "agent:",
    "human:",
    FLYWHEEL_BINDING_PREFIX,
    "channel:",
    "state:",
];

/// Abstraction over any work-intake source monitored by the flywheel pipeline.
pub trait FlywheelSource: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> &str;
    fn triage_mode(&self) -> TriageMode;
    fn default_executor(&self) -> Option<&str>;
    fn await_oss_commit(&self) -> bool;

    fn poll<'a>(&'a self, store: &'a dyn StoreBackend) -> ScopedFut<'a, Result<Vec<SourceItem>, String>>;

    /// Idempotently removes malformed or stale `flywheel_binding` nodes belonging to this source.
    fn prune_stale_bindings<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
    ) -> ScopedFut<'a, Result<usize, String>> {
        Box::pin(async { Ok(0) })
    }

    fn report_progress<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
        phase: ExecutionPhase,
        detail: Option<&'a str>,
    ) -> ScopedFut<'a, Result<bool, String>>;

    fn report_landed<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
        artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<bool, String>>;

    fn check_oss_commit<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _binding: &'a FlywheelBinding,
        _artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<Option<LandedArtifact>, String>> {
        Box::pin(async { Ok(None) })
    }
}

/// Builds a [`FlywheelSource`] adapter from a validated [`FlywheelSourceConfig`].
pub fn build_source(cfg: &FlywheelSourceConfig) -> Result<Option<Arc<dyn FlywheelSource>>, String> {
    build_source_with_owner(cfg, None)
}

/// Builds a [`FlywheelSource`] adapter with an optional local `instance_owner` principal for
/// owner-scoped `store_channel` feedback triage.
pub fn build_source_with_owner(
    cfg: &FlywheelSourceConfig,
    instance_owner: Option<&str>,
) -> Result<Option<Arc<dyn FlywheelSource>>, String> {
    build_source_with_context(cfg, instance_owner, None)
}

pub(crate) fn build_source_with_context(
    cfg: &FlywheelSourceConfig,
    instance_owner: Option<&str>,
    peer: Option<SourceRpcPeer>,
) -> Result<Option<Arc<dyn FlywheelSource>>, String> {
    if !cfg.enabled {
        return Ok(None);
    }
    let kind = cfg.effective_kind().to_ascii_lowercase();
    match kind.as_str() {
        "store_channel" => Ok(Some(Arc::new(StoreChannelSource::with_instance_owner(
            cfg.clone(),
            instance_owner,
        )))),
        "github_issues" => Ok(Some(Arc::new(GithubSource::with_source_peer(
            cfg.clone(),
            false,
            peer,
        )?))),
        "github_prs" => Ok(Some(Arc::new(GithubSource::with_source_peer(
            cfg.clone(),
            true,
            peer,
        )?))),
        "feature_map" => Ok(Some(Arc::new(crate::feature_map::FeatureMapSource::new(
            cfg.clone(),
        )?))),
        "command" => Ok(Some(Arc::new(CommandSource::new(cfg.clone())?))),
        "self" | "external" => Ok(None),
        other => Err(format!(
            "unsupported flywheel source kind '{other}' for '{}'",
            cfg.id
        )),
    }
}

// ── StoreChannelSource ────────────────────────────────────────────────────────────────────────

/// Polls genuine open Store `feedback` submissions on a configured channel (`store_channel`).
pub struct StoreChannelSource {
    cfg: FlywheelSourceConfig,
    channel: String,
    instance_owner: Option<String>,
    trusted_authors: Vec<String>,
}

impl StoreChannelSource {
    pub fn new(cfg: FlywheelSourceConfig) -> Self {
        Self::with_instance_owner(cfg, None)
    }

    pub fn with_instance_owner(cfg: FlywheelSourceConfig, instance_owner: Option<&str>) -> Self {
        let channel = cfg
            .channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(FLYWHEEL_CHANNEL)
            .to_string();
        let trusted_authors = cfg.effective_trusted_authors(instance_owner);
        Self {
            cfg,
            channel,
            instance_owner: instance_owner.map(str::to_string),
            trusted_authors,
        }
    }

    fn trusted_authors_for_mode(&self, strict: bool) -> Vec<String> {
        if strict {
            self.cfg
                .effective_trusted_authors_with_mode(self.instance_owner.as_deref(), true)
        } else {
            self.trusted_authors.clone()
        }
    }
}

impl FlywheelSource for StoreChannelSource {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn kind(&self) -> &str {
        "store_channel"
    }

    fn triage_mode(&self) -> TriageMode {
        match self.cfg.triage {
            crate::config::TriageModeKind::Manual => TriageMode::Manual,
            crate::config::TriageModeKind::TrustedOwners => TriageMode::TrustedOwners {
                trusted_authors: self.trusted_authors.clone(),
            },
            crate::config::TriageModeKind::Auto => TriageMode::Auto,
        }
    }

    fn default_executor(&self) -> Option<&str> {
        self.cfg.executor.as_deref()
    }

    fn await_oss_commit(&self) -> bool {
        false
    }

    fn poll<'a>(&'a self, store: &'a dyn StoreBackend) -> ScopedFut<'a, Result<Vec<SourceItem>, String>> {
        Box::pin(async move {
            // Poll strictly genuine open `feedback` submissions (`feedback` + `status:open`,
            // including channel-posted UI feedback that also carries `message` + `channel:<ch>`).
            // Ordinary channel/thread/audit messages and nodes carrying `feedback` only as a
            // topic tag (actors, tasks, goals, reviews, bindings) are excluded.
            let mut fb_nodes = store.node_query(NodeQuery {
                owner: None,
                tags: vec![TAG_FEEDBACK.to_string(), TAG_STATUS_OPEN.to_string()],
                exclude_tags: NON_FEEDBACK_NODE_TAGS
                    .iter()
                    .map(|t| (*t).to_string())
                    .collect(),
                limit: Some(STORE_QUERY_PAGE_LIMIT),
                ..Default::default()
            })?;
            if fb_nodes.len() >= STORE_QUERY_PAGE_LIMIT {
                fb_nodes = query_all_nodes_by_tag(store, TAG_FEEDBACK)?;
            }

            let candidates: Vec<Node> = fb_nodes
                .into_iter()
                .filter(|node| {
                    is_open_feedback_node(node) && feedback_matches_channel(node, &self.channel)
                })
                .collect();
            if candidates.is_empty() {
                return Ok(Vec::new());
            }

            let roster = inspect_sovereign_roster(store)?;
            let strict = roster.sole_active_owner() != Some(DEFAULT_HUMAN_PRINCIPAL);
            let effective_trusted = self.trusted_authors_for_mode(strict);
            let links = collect_task_feedback_links(store)?;
            let mut items = Vec::new();
            let mut seen_ids = HashSet::new();
            for node in candidates {
                let mut existing_binding: Option<FlywheelBinding> = None;
                if links.has_external_task(&node, None) {
                    // Allow an already-bound feedback item to keep receiving revision updates only
                    // when every linked live task belongs to its own existing binding.
                    let b_id = binding_node_id(&self.cfg.id, &node.id);
                    let existing = load_binding_node(store, &b_id).ok().flatten();
                    let still_external = match existing.as_ref() {
                        Some((_, b)) => links.has_external_task(
                            &node,
                            Some((b.binding_id.as_str(), b.execution_id.as_deref())),
                        ),
                        None => true,
                    };
                    if still_external {
                        continue;
                    }
                    existing_binding = existing.map(|(_, b)| b);
                }
                if let Some(mut item) = node_to_store_source_item(
                    &self.cfg.id,
                    &self.channel,
                    &node,
                    strict,
                    |a| author_matches_trusted(a, &effective_trusted),
                ) {
                    if !seen_ids.insert(item.source_item_id.clone()) {
                        continue;
                    }
                    if !item.body.is_empty() && legacy_feedback_body(&node.body).is_empty() {
                        let existing = match existing_binding {
                            Some(b) => Some(b),
                            None => {
                                let b_id = binding_node_id(&self.cfg.id, &node.id);
                                load_binding_node(store, &b_id)?.map(|(_, b)| b)
                            }
                        };
                        if let Some(ref b) = existing {
                            let legacy_rev = issue_revision_fingerprint(&item.title, "");
                            if should_preserve_legacy_empty_body_rev(b, &item, &legacy_rev) {
                                item.revision_fingerprint = legacy_rev;
                            }
                        }
                    }
                    items.push(item);
                }
            }

            items.sort_by_key(|a| a.created_at_ms);
            Ok(items)
        })
    }

    fn prune_stale_bindings<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
    ) -> ScopedFut<'a, Result<usize, String>> {
        Box::pin(async move {
            prune_stale_store_channel_bindings(store, caller, &self.cfg.id, &self.channel)
        })
    }

    fn report_progress<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
        phase: ExecutionPhase,
        detail: Option<&'a str>,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async move {
            let reply_id =
                store_reply_node_id("progress", &binding.source_name, &binding.source_item_id);
            let text = match detail.map(str::trim).filter(|s| !s.is_empty()) {
                Some(d) => format!("[flywheel] {} — {}: {d}", binding.title, phase.as_str()),
                None => format!("[flywheel] {} — {}", binding.title, phase.as_str()),
            };
            upsert_store_source_reply(store, caller, &self.channel, &reply_id, binding, &text)?;
            Ok(true)
        })
    }

    fn report_landed<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
        artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async move {
            let reply_id =
                store_reply_node_id("landed", &binding.source_name, &binding.source_item_id);
            let text = match artifact
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => format!(
                    "[flywheel] {} — landed ({}): {s}",
                    binding.title, artifact.change_ref
                ),
                None => format!(
                    "[flywheel] {} — landed ({})",
                    binding.title, artifact.change_ref
                ),
            };
            upsert_store_source_reply(store, caller, &self.channel, &reply_id, binding, &text)?;
            Ok(true)
        })
    }
}

fn feedback_matches_channel(node: &Node, channel: &str) -> bool {
    let explicit = node
        .tags
        .iter()
        .find_map(|t| t.strip_prefix("channel:"))
        .or_else(|| node.body.get("channel").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match explicit {
        Some(ch) => ch.eq_ignore_ascii_case(channel),
        None => channel.eq_ignore_ascii_case(FLYWHEEL_CHANNEL),
    }
}

fn is_genuine_feedback_node(node: &Node) -> bool {
    if node.deleted || !has_tag(&node.tags, TAG_FEEDBACK) {
        return false;
    }
    if NON_FEEDBACK_NODE_TAGS
        .iter()
        .any(|tag| has_tag(&node.tags, tag))
    {
        return false;
    }
    let id_lc = node.id.trim().to_ascii_lowercase();
    !NON_FEEDBACK_ID_PREFIXES
        .iter()
        .any(|prefix| id_lc.starts_with(prefix))
}

fn is_open_feedback_node(node: &Node) -> bool {
    if !is_genuine_feedback_node(node) || !has_tag(&node.tags, TAG_STATUS_OPEN) {
        return false;
    }
    for tag in &node.tags {
        if let Some(rest) = tag.trim().to_ascii_lowercase().strip_prefix("status:") {
            let st = rest.trim();
            if !st.is_empty() && st != "open" {
                return false;
            }
        }
    }
    if let Some(raw) = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !raw.eq_ignore_ascii_case("open") {
            return false;
        }
    }
    true
}

#[derive(Default)]
struct TaskFeedbackLinks {
    live_tasks: HashSet<String>,
    task_binding_ids: HashMap<String, String>,
    by_feedback: HashMap<String, HashSet<String>>,
}

impl TaskFeedbackLinks {
    fn link(&mut self, feedback_id: &str, task_id: &str) {
        let fid = feedback_id.trim();
        let tid = task_id.trim();
        if !fid.is_empty() && !tid.is_empty() {
            self.by_feedback
                .entry(fid.to_string())
                .or_default()
                .insert(tid.to_string());
        }
    }

    fn is_owned_by(&self, task_id: &str, own_binding: Option<(&str, Option<&str>)>) -> bool {
        let Some((binding_id, exec_id)) = own_binding else {
            return false;
        };
        exec_id.is_some_and(|eid| eid.trim() == task_id)
            || self
                .task_binding_ids
                .get(task_id)
                .is_some_and(|bid| bid == binding_id)
    }

    fn has_external_task(
        &self,
        fb_node: &Node,
        own_binding: Option<(&str, Option<&str>)>,
    ) -> bool {
        if let Some(tids) = self.by_feedback.get(&fb_node.id) {
            if tids.iter().any(|tid| !self.is_owned_by(tid, own_binding)) {
                return true;
            }
        }
        for key in ["promoted_task_id", "resolved_by_task"] {
            if let Some(tid) = fb_node
                .body
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if self.live_tasks.contains(tid) && !self.is_owned_by(tid, own_binding) {
                    return true;
                }
            }
        }
        false
    }
}

fn collect_task_feedback_links(store: &dyn StoreBackend) -> Result<TaskFeedbackLinks, String> {
    let mut links = TaskFeedbackLinks::default();
    for task in query_all_nodes_by_tag(store, TAG_TASK)? {
        if task.deleted {
            continue;
        }
        links.live_tasks.insert(task.id.clone());
        if let Some(bid) = task
            .body
            .get("binding_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            links
                .task_binding_ids
                .insert(task.id.clone(), bid.to_string());
        }
        for key in [
            "origin_message_id",
            "origin_thread_id",
            "feedback_id",
            "source_feedback_id",
            "source_item_id",
        ] {
            if let Some(fid) = task.body.get(key).and_then(Value::as_str) {
                links.link(fid, &task.id);
            }
        }
        if let Some(arr) = task.body.get("feedback_ids").and_then(Value::as_array) {
            for fid in arr.iter().filter_map(Value::as_str) {
                links.link(fid, &task.id);
            }
        }
    }
    if links.live_tasks.is_empty() {
        return Ok(links);
    }
    let live_task_ids: Vec<String> = links.live_tasks.iter().cloned().collect();
    for task_id in &live_task_ids {
        for kind in [EDGE_DERIVED_FROM, EDGE_ADDRESSES] {
            for edge in store.edge_list_kind(Some(task_id), None, Some(kind))? {
                if let Ok(Handle::Node(fid)) = Handle::parse(&edge.dst) {
                    links.link(&fid, task_id);
                }
            }
        }
    }
    Ok(links)
}

fn lookup_live_source_node(store: &dyn StoreBackend, raw_id: &str) -> Result<Option<Node>, String> {
    let Ok(id) = validate_id("source_item_id", raw_id) else {
        return Ok(None);
    };
    Ok(store.node_get(id)?.filter(|n| !n.deleted))
}

/// Idempotently deletes malformed or stale `flywheel_binding` nodes owned by a `store_channel`
/// source (e.g. `source:feedback`) via CAS `DeleteNode`.
///
/// Removes undispatched, non-terminal bindings whose `source_item_id` is missing/deleted, is not
/// a genuine `feedback` node (e.g. `actor`/`agent`, `task`, `goal`, `review`, or ordinary channel
/// `message`), is no longer open, targets a different channel, or is already linked to another
/// live task. Preserves bindings with a recorded `execution_id`, terminal execution phases, and
/// explicitly rejected genuine-feedback bindings.
pub fn prune_stale_store_channel_bindings(
    store: &dyn StoreBackend,
    caller: &Caller,
    source_name: &str,
    channel: &str,
) -> Result<usize, String> {
    let src_name = source_name.trim();
    if src_name.is_empty() {
        return Ok(0);
    }
    let ch = match channel.trim() {
        "" => FLYWHEEL_CHANNEL,
        other => other,
    };
    let source_tag = format!("source:{}", src_name.to_ascii_lowercase());
    let binding_nodes = query_all_nodes_by_tag(store, FLYWHEEL_BINDING_TAG)?;
    let mut links: Option<TaskFeedbackLinks> = None;
    let mut pruned = 0usize;

    for bnode in binding_nodes {
        if bnode.deleted {
            continue;
        }
        let parsed = serde_json::from_value::<FlywheelBinding>(bnode.body.clone()).ok();
        let body_source = parsed
            .as_ref()
            .map(|b| b.source_name.as_str())
            .or_else(|| bnode.body.get("source_name").and_then(Value::as_str));
        let matches_source = has_tag(&bnode.tags, &source_tag)
            || body_source.is_some_and(|s| s.trim().eq_ignore_ascii_case(src_name));
        if !matches_source {
            continue;
        }

        let should_prune = match parsed.as_ref() {
            Some(binding) => {
                if binding
                    .execution_id
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                    || binding.execution_phase.is_terminal()
                {
                    false
                } else {
                    match lookup_live_source_node(store, &binding.source_item_id)? {
                        None => true,
                        Some(ref src_node) if !is_genuine_feedback_node(src_node) => true,
                        Some(_) if matches!(binding.triage_state, TriageState::Rejected { .. }) => {
                            false
                        }
                        Some(ref src_node)
                            if !is_open_feedback_node(src_node)
                                || !feedback_matches_channel(src_node, ch) =>
                        {
                            true
                        }
                        Some(ref src_node) => {
                            let idx = match links.as_ref() {
                                Some(idx) => idx,
                                None => links.insert(collect_task_feedback_links(store)?),
                            };
                            idx.has_external_task(
                                src_node,
                                Some((
                                    binding.binding_id.as_str(),
                                    binding.execution_id.as_deref(),
                                )),
                            )
                        }
                    }
                }
            }
            None => {
                let has_exec = bnode
                    .body
                    .get("execution_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if has_exec {
                    false
                } else {
                    let raw_id = bnode
                        .body
                        .get("source_item_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    match lookup_live_source_node(store, raw_id)? {
                        Some(ref src_node) => {
                            !is_open_feedback_node(src_node)
                                || !feedback_matches_channel(src_node, ch)
                        }
                        None => true,
                    }
                }
            }
        };

        if !should_prune {
            continue;
        }
        let pre = [Precondition::NodeVersion {
            id: bnode.id.clone(),
            expected: bnode.version,
        }];
        let ops = [CommitOp::DeleteNode {
            id: bnode.id.clone(),
            actor: caller.principal.clone(),
        }];
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => pruned += 1,
            Err(CommitError::PreconditionFailed(_)) => {}
            Err(e) => return Err(format!("prune stale binding '{}': {e}", bnode.id)),
        }
    }

    Ok(pruned)
}

fn external_author_matches_trusted(author: &str, trusted_authors: &[String]) -> bool {
    let author_norm = normalize_author(author);
    !author_norm.is_empty()
        && !author.contains(':')
        && trusted_authors.iter().any(|t| {
            let trimmed = t.trim();
            !trimmed.to_ascii_lowercase().starts_with("human:")
                && normalize_author(trimmed) == author_norm
        })
}

fn is_single_user_ui_principal(principal: &str) -> bool {
    let p = principal.trim();
    p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) || p.eq_ignore_ascii_case("human:local")
}

fn is_human_principal_ci(principal: &str) -> bool {
    is_human_principal(&principal.trim().to_ascii_lowercase())
}

fn is_display_human_author(raw: &str) -> bool {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.contains(':') {
        is_human_principal(&lowered)
    } else {
        !lowered.is_empty() && lowered != STORE_PRINCIPAL && validate_id("author", &lowered).is_ok()
    }
}

fn first_non_empty_str<'a>(body: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        body.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}

/// Reproduces the prior body lookup that stopped on the first present key (even `""`), so
/// existing bindings hashed against an empty body can be recognized during upgrade.
fn legacy_feedback_body(body: &Value) -> &str {
    body.get("body")
        .or_else(|| body.get("text"))
        .or_else(|| body.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
}

/// Keeps the prior empty-body `revision_fingerprint` for pre-change committed feedback bindings
/// (dispatched, terminal, rejected, or deferred) so surfacing masked `text`/`description` does
/// not cancel active tasks, re-open triage decisions, or drift `accepted_revision` on landed
/// bindings. Once migrated (`origin_thread_id` stamped and `body` populated), the fingerprint
/// stays pinned while `body` is unchanged (including across defer expiry or manual re-accept).
/// Unmigrated undispatched `Pending`/`Accepted` bindings, post-change empty bindings, and any
/// subsequent `title`/`body` or non-empty `text` edits still take the new fingerprint.
fn should_preserve_legacy_empty_body_rev(
    binding: &FlywheelBinding,
    item: &SourceItem,
    legacy_rev: &str,
) -> bool {
    if binding.revision_fingerprint != legacy_rev || item.body.is_empty() {
        return false;
    }
    let has_origin_thread = binding.metadata.get("origin_thread_id").is_some();
    let already_migrated = has_origin_thread && binding.body == item.body;
    let is_first_migration = !has_origin_thread && binding.body.is_empty();
    let is_committed = binding.execution_id.is_some()
        || binding.execution_phase.is_terminal()
        || matches!(
            binding.triage_state,
            TriageState::Rejected { .. } | TriageState::Deferred { .. }
        );
    already_migrated || (is_first_migration && is_committed)
}

/// Validates a UI view slug (`[a-z0-9][a-z0-9_-]{0,31}`).
pub(crate) fn validate_context_view(raw: &str) -> Option<&str> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_CONTEXT_VIEW_BYTES {
        return None;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return None;
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    Some(raw)
}

/// Validates an in-app relative URL (single leading `/`, not `//` or `/\`, no whitespace/control
/// chars, `<= 512` bytes).
pub(crate) fn validate_context_url(raw: &str) -> Option<&str> {
    if raw.is_empty()
        || raw.len() > MAX_CONTEXT_URL_BYTES
        || !raw.starts_with('/')
        || raw.starts_with("//")
        || raw.starts_with("/\\")
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(raw)
}

fn node_to_store_source_item(
    source_name: &str,
    channel: &str,
    node: &Node,
    strict: bool,
    is_trusted: impl Fn(&str) -> bool,
) -> Option<SourceItem> {
    let body = first_non_empty_str(&node.body, &["body", "text", "description"])
        .unwrap_or("")
        .to_string();
    let title = first_non_empty_str(&node.body, &["title"])
        .map(str::to_string)
        .unwrap_or_else(|| {
            let txt = first_non_empty_str(&node.body, &["text", "body"]).unwrap_or(body.as_str());
            let first_line = txt.lines().next().unwrap_or("").trim();
            first_line.chars().take(100).collect()
        });
    if title.is_empty() && body.is_empty() {
        return None;
    }
    let body_author = node
        .body
        .get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Derive trust strictly from the Store-authenticated `node.owner` principal so an
    // `agent:*` or distinct unprivileged human caller cannot forge `body.author` to bypass
    // `TrustedOwners`. Single-user local UI sessions (`human:owner` / `human:local`) may carry a
    // UI-resolved human `body.author` (`human:<viewer>`); non-owner or non-human `body.author`
    // values remain fail-closed even when `human:owner` is trusted.
    let (author, trusted_author) = if !strict && is_single_user_ui_principal(&node.owner) {
        match body_author {
            Some(candidate) if is_display_human_author(candidate) => {
                (candidate.to_string(), is_trusted(candidate))
            }
            Some(other) => (other.to_string(), false),
            None => (node.owner.clone(), is_trusted(&node.owner)),
        }
    } else if is_human_principal_ci(&node.owner)
        && (!strict || !is_single_user_ui_principal(&node.owner))
    {
        (node.owner.clone(), is_trusted(&node.owner))
    } else {
        // Never ingest or auto-accept agent-authored, `store`-authored, or non-human nodes
        // (nor `human:owner`/`human:local` on `MultiUser` Stores) as trusted feedback.
        (node.owner.clone(), false)
    };
    let file_scopes = node
        .body
        .get("file_scopes")
        .or_else(|| node.body.get("scopes"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let rev = issue_revision_fingerprint(&title, &body);
    let priority = node
        .body
        .get("priority")
        .and_then(Value::as_i64)
        .unwrap_or(if trusted_author { 1 } else { 2 });
    let origin_thread_id = first_non_empty_str(&node.body, &["thread_id"])
        .and_then(|s| validate_id("origin_thread_id", s).ok())
        .unwrap_or(node.id.as_str());
    let ctx_obj = node.body.get("context").and_then(Value::as_object);
    let context_view = ctx_obj
        .and_then(|ctx| ctx.get("view"))
        .and_then(Value::as_str)
        .and_then(validate_context_view);
    let context_url = ctx_obj
        .and_then(|ctx| ctx.get("url"))
        .and_then(Value::as_str)
        .and_then(validate_context_url);
    let mut metadata = serde_json::Map::new();
    metadata.insert("origin_message_id".to_string(), Value::String(node.id.clone()));
    metadata.insert(
        "origin_thread_id".to_string(),
        Value::String(origin_thread_id.to_string()),
    );
    metadata.insert("channel".to_string(), Value::String(channel.to_string()));
    if let Some(view) = context_view {
        metadata.insert("context_view".to_string(), Value::String(view.to_string()));
    }
    if let Some(url) = context_url {
        metadata.insert("context_url".to_string(), Value::String(url.to_string()));
    }
    Some(SourceItem {
        source_name: source_name.to_string(),
        source_item_id: node.id.clone(),
        dedup_key: format!("store:{channel}:{}", node.id),
        item_kind: SourceItemKind::Feedback,
        author,
        trusted_author,
        title,
        body,
        url: node
            .body
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_string),
        labels: node
            .tags
            .iter()
            .filter(|t| !t.starts_with("channel:"))
            .cloned()
            .collect(),
        file_scopes,
        revision_fingerprint: rev,
        head_sha: None,
        snapshot_id: None,
        priority,
        created_at_ms: node
            .body
            .get("created_ms")
            .and_then(Value::as_i64)
            .unwrap_or(node.updated_at),
        updated_at_ms: node.updated_at,
        metadata: Value::Object(metadata),
    })
}

fn store_reply_node_id(kind: &str, source_name: &str, source_item_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update(b"\n");
    hasher.update(source_name.as_bytes());
    hasher.update(b"\n");
    hasher.update(source_item_id.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("fw-src-{kind}-{}", &hex[..16])
}

fn upsert_store_source_reply(
    store: &dyn StoreBackend,
    caller: &Caller,
    channel: &str,
    reply_id: &str,
    binding: &FlywheelBinding,
    text: &str,
) -> Result<(), String> {
    let now_ms = epoch_now_ms();
    let origin_id = binding
        .metadata
        .get("origin_message_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let mut ops = vec![CommitOp::PutNode {
        id: Some(reply_id.to_string()),
        tags: vec![
            "message".to_string(),
            format!("channel:{channel}"),
            TAG_FLYWHEEL_SOURCE_REPLY.to_string(),
        ],
        owner: caller.principal.clone(),
        body: json!({
            "channel": channel,
            "text": text,
            "author": "agent:flywheel",
            "binding_id": binding.binding_id,
            "source_name": binding.source_name,
            "source_item_id": binding.source_item_id,
            "created_ms": now_ms,
        }),
    }];
    if let Some(origin) = origin_id {
        if store.node_get(origin)?.is_some() {
            ops.push(CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: reply_id.to_string(),
                dst: Handle::Node(origin.to_string()),
                kind: Some("replies_to".to_string()),
            });
        }
    }
    store
        .commit_as(caller, &[], &ops)
        .map_err(|e| e.to_string())?;
    Ok(())
}

// ── GithubSource ──────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct GithubIssueListWireResp {
    #[serde(default)]
    issues: Vec<Value>,
}

#[derive(Deserialize)]
struct GithubCommitLookupWireResp {
    sha: String,
    html_url: String,
    #[serde(default)]
    landed: Option<bool>,
}

fn parse_github_repo(raw: &str) -> Result<(String, String), String> {
    let (owner, repo) = parse_repo_slug(raw)?;
    if owner.contains("..") || repo.contains("..") {
        return Err(format!("invalid GitHub repo '{}': expected <owner>/<repo>", raw.trim()));
    }
    Ok((owner, repo))
}

fn sanitize_github_tag_value(prefix: &str, raw: &str) -> Option<String> {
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

fn query_store_github_issues(
    store: &dyn StoreBackend,
    owner_lc: &str,
    repo_lc: &str,
    state: Option<&str>,
    labels: &[String],
    limit: usize,
) -> Result<Vec<Value>, String> {
    let mut filter_tags = vec![
        KIND_GITHUB_ISSUE.to_string(),
        format!("repo:{owner_lc}/{repo_lc}"),
    ];
    if let Some(st) = state.filter(|st| !st.eq_ignore_ascii_case("all")) {
        filter_tags.push(format!("state:{}", st.to_ascii_lowercase()));
    }
    for label in labels {
        if let Some(tag) = sanitize_github_tag_value("label:", label) {
            filter_tags.push(tag);
        }
    }
    let nodes = store.node_query(NodeQuery {
        tags: filter_tags,
        limit: Some(limit.clamp(1, STORE_QUERY_PAGE_LIMIT)),
        ..Default::default()
    })?;
    Ok(nodes.into_iter().map(|n| n.body).collect())
}

fn check_source_public_safe(text: &str, cfg: &FlywheelSourceConfig) -> Result<(), String> {
    if !cfg.public_safe || text.is_empty() {
        return Ok(());
    }
    if let Some(reason) = scan_for_leaks(text, &cfg.blocked_hosts) {
        return Err(reason);
    }
    let lower = text.to_ascii_lowercase();
    for pat in &cfg.blocked_patterns {
        let pat_lc = pat.trim().to_ascii_lowercase();
        if !pat_lc.is_empty() && lower.contains(&pat_lc) {
            return Err(format!("outbound payload contains restricted marker '{pat_lc}'"));
        }
    }
    Ok(())
}

fn is_tool_bridge_unavailable(err: &RpcError) -> bool {
    matches!(err.error_code(), Some(RpcErrorCode::MethodNotFound))
        || err.message.contains("tools/call bridge unavailable")
        || err.message.contains("no active tool session")
        || err.message.contains("unknown tool")
}

enum GithubDirectRpcError {
    PluginUnavailable(String),
    CallFailed(String),
}

impl GithubDirectRpcError {
    fn into_message(self) -> String {
        match self {
            Self::PluginUnavailable(m) | Self::CallFailed(m) => m,
        }
    }
}

fn pr_rows_all_have_head_sha(rows: &[Value]) -> bool {
    rows.iter().all(|row| {
        !row.get("is_pull_request")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || row
                .get("head_sha")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
    })
}

/// Polls GitHub issues or pull requests via the `github` plugin's `core::rpc` contract (host
/// `tools/call` bridge, direct in-process/OOP `impromptu-github` `github/*` session, or synced
/// Store `github_issue` nodes), posting strictly `public_safe`-verified single-comment progress
/// and landed updates (zero direct GitHub REST HTTP in `flywheel`).
pub struct GithubSource {
    cfg: FlywheelSourceConfig,
    is_prs: bool,
    repo: String,
    owner_lc: String,
    repo_lc: String,
    oss_repo: String,
    peer: Option<SourceRpcPeer>,
}

impl GithubSource {
    pub fn new(cfg: FlywheelSourceConfig, is_prs: bool) -> Result<Self, String> {
        Self::with_source_peer(cfg, is_prs, None)
    }

    pub(crate) fn with_source_peer(
        cfg: FlywheelSourceConfig,
        is_prs: bool,
        peer: Option<SourceRpcPeer>,
    ) -> Result<Self, String> {
        let repo_raw = cfg
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("github source '{}' missing repo", cfg.id))?;
        let (owner, repo_name) = parse_github_repo(repo_raw)?;
        let repo = format!("{owner}/{repo_name}");
        let oss_raw = cfg
            .oss_repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&repo);
        let (oss_owner, oss_name) = parse_github_repo(oss_raw)?;
        let oss_repo = format!("{oss_owner}/{oss_name}");
        if let Some(st) = cfg.state.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !matches!(st.to_ascii_lowercase().as_str(), "open" | "closed" | "all") {
                return Err(format!("invalid GitHub issue state filter '{st}'"));
            }
        }
        Ok(Self {
            cfg,
            is_prs,
            repo,
            owner_lc: owner.to_ascii_lowercase(),
            repo_lc: repo_name.to_ascii_lowercase(),
            oss_repo,
            peer,
        })
    }

    fn effective_token_env(&self) -> &str {
        self.cfg
            .github_token_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_GITHUB_TOKEN_ENV)
    }

    fn has_token_file(&self) -> bool {
        self.cfg
            .github_token_file
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }

    /// Returns `true` when this source has credentials or `allow_unauthenticated_read` to query
    /// `impromptu-github` live (as opposed to a Store-only `github_issues`/`github_prs` consumer).
    fn has_live_github_auth(&self) -> bool {
        self.has_token_file()
            || self.cfg.allow_unauthenticated_read == Some(true)
            || std::env::var(self.effective_token_env())
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
    }

    fn github_plugin_extra_env(&self) -> Vec<(String, String)> {
        if self.has_token_file() {
            return Vec::new();
        }
        let key = self.effective_token_env();
        match std::env::var(key).ok().filter(|v| !v.trim().is_empty()) {
            Some(val) => vec![(key.to_string(), val)],
            None => Vec::new(),
        }
    }

    fn github_plugin_hello_config(&self, state_override: Option<&str>) -> Value {
        let build_repo = |slug: &str, include_filters: bool| -> Value {
            let mut m = serde_json::Map::new();
            m.insert("repo".to_string(), Value::String(slug.to_string()));
            m.insert("enabled".to_string(), Value::Bool(true));
            m.insert("public_safe".to_string(), Value::Bool(self.cfg.public_safe));
            m.insert("include_pull_requests".to_string(), Value::Bool(self.is_prs));
            if let Some(base) = self
                .cfg
                .github_api_base
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                m.insert("api_base".to_string(), Value::String(base.to_string()));
            }
            if let Some(env_key) = self
                .cfg
                .github_token_env
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                m.insert("token_env".to_string(), Value::String(env_key.to_string()));
            }
            if let Some(tok_file) = self
                .cfg
                .github_token_file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                m.insert("token_file".to_string(), Value::String(tok_file.to_string()));
            }
            if let Some(allow) = self.cfg.allow_unauthenticated_read {
                m.insert("allow_unauthenticated_read".to_string(), Value::Bool(allow));
            }
            if include_filters {
                if !self.cfg.labels.is_empty() {
                    m.insert("labels".to_string(), json!(self.cfg.labels));
                }
                if let Some(st) = state_override
                    .or(self.cfg.state.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    m.insert(
                        "state".to_string(),
                        Value::String(st.to_ascii_lowercase()),
                    );
                }
            }
            Value::Object(m)
        };

        let mut repos = vec![build_repo(&self.repo, true)];
        if !self.oss_repo.eq_ignore_ascii_case(&self.repo) {
            repos.push(build_repo(&self.oss_repo, false));
        }
        json!({
            "enabled": true,
            "public_safe": self.cfg.public_safe,
            "trust_collaborators": true,
            "include_pull_requests": self.is_prs,
            "blocked_hosts": self.cfg.blocked_hosts,
            "blocked_patterns": self.cfg.blocked_patterns,
            "repos": repos,
        })
    }

    async fn call_github_plugin_rpc(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, GithubDirectRpcError> {
        let extra_env = self.github_plugin_extra_env();
        let (peer, guard) = connect_sibling_plugin_rpc(
            GITHUB_PLUGIN_NAME,
            GITHUB_BIN_NAME,
            "flywheel-github",
            &extra_env,
        )
        .await
        .map_err(GithubDirectRpcError::PluginUnavailable)?;

        let hello_cfg = self.github_plugin_hello_config(None);
        let outcome = async {
            peer.call(
                METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": CORE_PLUGIN_RPC_VERSION,
                    "agent_id": "flywheel-github",
                    "config": hello_cfg,
                    "group_configs": {},
                }),
                Some(GITHUB_RPC_TIMEOUT),
                None,
            )
            .await
            .map_err(|e| format!("github plugin hello failed: {e}"))?;
            peer.call(method, params, Some(GITHUB_RPC_TIMEOUT), None)
                .await
                .map_err(|e| format!("{method} failed: {e}"))
        }
        .await
        .map_err(GithubDirectRpcError::CallFailed);

        shutdown_sibling_plugin_rpc(peer, guard, GITHUB_SHUTDOWN_TIMEOUT).await;
        outcome
    }

    /// Runs `github/sync` + `github/issue_list(from_store: true)` against a scoped scratch Store
    /// on a one-shot `impromptu-github` `core::rpc` session so pull requests carry fresh
    /// `head_sha`/`head_ref`/`base_ref` (which GitHub's `/issues` listing omits) without mutating
    /// or requiring credentials for the primary Store.
    ///
    /// Pre-reads the authoritative `policy:scope:default:github` node from `store` (the only scope
    /// policy consulted by a one-shot `impromptu-github` RPC session without an explicit
    /// `scope_id`) into a separate read-only map on the scratch bridge, failing closed on read
    /// errors.
    async fn sync_and_list_prs_via_github_rpc(
        &self,
        store: &dyn StoreBackend,
        wanted_state: &str,
    ) -> Result<Vec<Value>, GithubDirectRpcError> {
        let scope_policies = snapshot_github_scope_policies(store, &[GITHUB_DEFAULT_SCOPE_ID])
            .map_err(GithubDirectRpcError::CallFailed)?;
        let scratch = tempfile::tempdir().map_err(|e| {
            GithubDirectRpcError::CallFailed(format!("create github PR sync scratch dir: {e}"))
        })?;
        let scratch_store = scratch.path().join("gh_pr_sync.db");
        let extra_env = self.github_plugin_extra_env();
        let registry = build_github_scratch_bridge_registry(scope_policies)
            .map_err(GithubDirectRpcError::CallFailed)?;
        let (peer, guard) = connect_sibling_plugin_rpc_with_registry(
            GITHUB_PLUGIN_NAME,
            GITHUB_BIN_NAME,
            "flywheel-github",
            &extra_env,
            registry,
        )
        .await
        .map_err(GithubDirectRpcError::PluginUnavailable)?;

        let hello_cfg = self.github_plugin_hello_config(Some(wanted_state));
        let outcome = async {
            peer.call(
                METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": CORE_PLUGIN_RPC_VERSION,
                    "agent_id": "flywheel-github",
                    "granted": [
                        Capability::Tools.as_str(),
                        Capability::EventsEmit.as_str(),
                        Capability::GraphRead.as_str(),
                        Capability::GraphWrite.as_str(),
                    ],
                    "host": {
                        "principal": "agent:github",
                        "store_target": scratch_store.to_string_lossy(),
                    },
                    "config": hello_cfg,
                    "group_configs": {},
                }),
                Some(GITHUB_RPC_TIMEOUT),
                None,
            )
            .await
            .map_err(|e| format!("github plugin hello failed: {e}"))?;
            let sync_raw = peer
                .call(
                    METHOD_GITHUB_SYNC,
                    json!({ "repo": self.repo, "force": true }),
                    Some(GITHUB_RPC_TIMEOUT),
                    None,
                )
                .await
                .map_err(|e| format!("{METHOD_GITHUB_SYNC} failed: {e}"))?;
            if let Some(err) = sync_raw
                .pointer("/reports/0/error")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                return Err(format!("{METHOD_GITHUB_SYNC} failed: {err}"));
            }
            let list_raw = peer
                .call(
                    METHOD_GITHUB_ISSUE_LIST,
                    json!({
                        "repo": self.repo,
                        "state": wanted_state.to_ascii_lowercase(),
                        "labels": self.cfg.labels,
                        "limit": 200,
                        "from_store": true,
                        "include_pull_requests": true,
                    }),
                    Some(GITHUB_RPC_TIMEOUT),
                    None,
                )
                .await
                .map_err(|e| format!("{METHOD_GITHUB_ISSUE_LIST} failed: {e}"))?;
            let decoded: GithubIssueListWireResp = serde_json::from_value(list_raw)
                .map_err(|e| format!("decode {METHOD_GITHUB_ISSUE_LIST}: {e}"))?;
            Ok(decoded.issues)
        }
        .await
        .map_err(GithubDirectRpcError::CallFailed);

        shutdown_sibling_plugin_rpc(peer, guard, GITHUB_SHUTDOWN_TIMEOUT).await;
        drop(scratch);
        outcome
    }

    /// Invokes a `github` operation through the host `tools/call` bridge when active, falling back
    /// to a direct in-process/OOP `impromptu-github` `github/*` `core::rpc` session on hosts that
    /// do not expose a background `tools/call` session (Store host, UI `PluginHost`, `ExecPlugins`).
    async fn call_github_action(
        &self,
        tool: &str,
        rpc_method: &str,
        args: Value,
    ) -> Result<Option<String>, String> {
        if let Some(ref peer) = self.peer {
            match peer.call_tool(tool, args.clone()).await {
                Ok(res) => return Ok(res.text),
                Err(e) if is_tool_bridge_unavailable(&e) => {}
                Err(e) => return Err(format!("tools/call {tool} failed: {e}")),
            }
        }
        let raw = self
            .call_github_plugin_rpc(rpc_method, args)
            .await
            .map_err(GithubDirectRpcError::into_message)?;
        Ok(Some(raw.to_string()))
    }

    async fn poll_rows(&self, store: &dyn StoreBackend, wanted_state: &str) -> Result<Vec<Value>, String> {
        let state_filter = (!wanted_state.eq_ignore_ascii_case("all")).then_some(wanted_state);
        let list_args = json!({
            "repo": self.repo,
            "state": wanted_state.to_ascii_lowercase(),
            "labels": self.cfg.labels,
            "limit": 200,
            "from_store": false,
            "include_pull_requests": self.is_prs,
        });
        if let Some(ref peer) = self.peer {
            match peer.call_tool(TOOL_GITHUB_ISSUE_LIST, list_args.clone()).await {
                Ok(res) => {
                    let text = res.text.unwrap_or_default();
                    let decoded: GithubIssueListWireResp = serde_json::from_str(&text)
                        .map_err(|e| format!("decode {TOOL_GITHUB_ISSUE_LIST} output JSON: {e}"))?;
                    // `github_issue_list(from_store: false)` omits PR `head_sha` (GitHub `/issues`
                    // contract); only use the unenriched rows directly when all PRs already carry
                    // `head_sha`, otherwise fall through to `github/sync` (or Store-synced PRs) so
                    // PR force-pushes always bump `revision_fingerprint`.
                    if !self.is_prs || pr_rows_all_have_head_sha(&decoded.issues) {
                        return Ok(decoded.issues);
                    }
                }
                Err(e) if is_tool_bridge_unavailable(&e) => {}
                Err(e) => {
                    return Err(format!("tools/call {TOOL_GITHUB_ISSUE_LIST} failed: {e}"));
                }
            }
        }
        if self.has_live_github_auth() {
            let direct = if self.is_prs {
                self.sync_and_list_prs_via_github_rpc(store, wanted_state)
                    .await
            } else {
                self.call_github_plugin_rpc(METHOD_GITHUB_ISSUE_LIST, list_args)
                    .await
                    .and_then(|raw| {
                        serde_json::from_value::<GithubIssueListWireResp>(raw)
                            .map(|d| d.issues)
                            .map_err(|e| {
                                GithubDirectRpcError::CallFailed(format!(
                                    "decode {METHOD_GITHUB_ISSUE_LIST}: {e}"
                                ))
                            })
                    })
            };
            match direct {
                Ok(rows) => return Ok(rows),
                Err(GithubDirectRpcError::PluginUnavailable(_)) => {}
                Err(GithubDirectRpcError::CallFailed(e)) => return Err(e),
            }
        }
        query_store_github_issues(
            store,
            &self.owner_lc,
            &self.repo_lc,
            state_filter,
            &self.cfg.labels,
            200,
        )
    }

    fn issue_number_from_binding(binding: &FlywheelBinding) -> Result<u64, String> {
        if let Some(num) = binding
            .metadata
            .get("issue_number")
            .or_else(|| binding.metadata.get("number"))
            .and_then(Value::as_u64)
        {
            return Ok(num);
        }
        binding
            .source_item_id
            .rsplit(':')
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| {
                format!(
                    "cannot extract GitHub issue/PR number from source_item_id '{}'",
                    binding.source_item_id
                )
            })
    }
}

impl FlywheelSource for GithubSource {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn kind(&self) -> &str {
        if self.is_prs {
            "github_prs"
        } else {
            "github_issues"
        }
    }

    fn triage_mode(&self) -> TriageMode {
        self.cfg.triage_mode()
    }

    fn default_executor(&self) -> Option<&str> {
        self.cfg.executor.as_deref()
    }

    fn await_oss_commit(&self) -> bool {
        self.cfg.await_oss_commit
    }

    fn poll<'a>(&'a self, store: &'a dyn StoreBackend) -> ScopedFut<'a, Result<Vec<SourceItem>, String>> {
        Box::pin(async move {
            let wanted_state = self
                .cfg
                .state
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("open");

            let rows = self.poll_rows(store, wanted_state).await?;
            let mut items = Vec::new();
            for row in rows {
                let row_is_pr = row
                    .get("is_pull_request")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if row_is_pr != self.is_prs {
                    continue;
                }
                let labels: Vec<String> = row
                    .get("labels")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let number = row
                    .get("issue_number")
                    .or_else(|| row.get("number"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if number == 0 {
                    continue;
                }
                let title = row
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let body = row
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let author = row
                    .get("author")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let head_sha = row
                    .get("head_sha")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let kind_seg = if self.is_prs { "pr" } else { "issue" };
                let source_item_id = format!("{}#{kind_seg}:{number}", self.repo);
                let dedup_key = format!("github:{source_item_id}");
                let rev = if self.is_prs {
                    pr_revision_fingerprint(head_sha.as_deref(), &title, &body)
                } else {
                    issue_revision_fingerprint(&title, &body)
                };
                let trusted_author =
                    external_author_matches_trusted(&author, &self.cfg.trusted_authors);
                let now_ms = epoch_now_ms();
                items.push(SourceItem {
                    source_name: self.cfg.id.clone(),
                    source_item_id,
                    dedup_key,
                    item_kind: if self.is_prs {
                        SourceItemKind::PullRequest
                    } else {
                        SourceItemKind::Issue
                    },
                    author,
                    trusted_author,
                    title,
                    body,
                    url: row
                        .get("html_url")
                        .or_else(|| row.get("url"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    labels,
                    file_scopes: Vec::new(),
                    revision_fingerprint: rev,
                    head_sha,
                    snapshot_id: None,
                    priority: 2,
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                    metadata: json!({
                        "repo": self.repo,
                        "issue_number": number,
                        "is_pull_request": self.is_prs,
                    }),
                });
            }
            Ok(items)
        })
    }

    fn report_progress<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        binding: &'a FlywheelBinding,
        phase: ExecutionPhase,
        detail: Option<&'a str>,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async move {
            let issue_number = Self::issue_number_from_binding(binding)?;
            let phase_label = match phase {
                ExecutionPhase::Queued => "Queued for execution",
                ExecutionPhase::InProgress => "In progress",
                ExecutionPhase::InReview => "In review",
                ExecutionPhase::Approved => "Approved",
                ExecutionPhase::Blocked => "Blocked",
                ExecutionPhase::Landed => "Landed",
                ExecutionPhase::Cancelled => "Cancelled",
                ExecutionPhase::AwaitingTriage => return Ok(false),
            };
            let title_safe = sanitize_inline_title(&binding.title);
            let mut body = format!("**Status:** {phase_label}\n**Item:** {title_safe}");
            if let Some(d) = detail.map(str::trim).filter(|s| !s.is_empty()) {
                body.push_str(&format!("\n**Update:** {d}"));
            }
            // Fail closed BEFORE dispatching `tools/call` if any internal ref/path/host/secret appears.
            check_source_public_safe(&body, &self.cfg)
                .map_err(|v| format!("public_safe blocked outbound progress comment: {v}"))?;

            self.call_github_action(
                TOOL_GITHUB_ISSUE_COMMENT,
                METHOD_GITHUB_ISSUE_COMMENT,
                json!({
                    "repo": self.repo,
                    "issue_number": issue_number,
                    "body": body,
                    "idempotency_key": binding.progress_comment_key,
                }),
            )
            .await?;
            Ok(true)
        })
    }

    fn report_landed<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        binding: &'a FlywheelBinding,
        artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async move {
            let issue_number = Self::issue_number_from_binding(binding)?;
            let mut lines = vec!["**Status:** Landed".to_string()];
            if let Some(ref url) = artifact.oss_commit_url {
                lines.push(format!("**Commit:** {url}"));
            } else if let Some(ref sha) = artifact.oss_commit_sha {
                lines.push(format!("**Commit:** `{sha}`"));
            }
            if let Some(ref sum) = artifact
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                lines.push(format!("**Summary:** {sum}"));
            }
            let body = lines.join("\n");
            // Fail closed BEFORE dispatching RPC on any internal ref, host, path, or secret.
            check_source_public_safe(&body, &self.cfg)
                .map_err(|v| format!("public_safe blocked outbound landed comment: {v}"))?;

            let landed_key =
                format!("fw-landed:{}:{}", binding.source_name, binding.source_item_id);
            self.call_github_action(
                TOOL_GITHUB_ISSUE_COMMENT,
                METHOD_GITHUB_ISSUE_COMMENT,
                json!({
                    "repo": self.repo,
                    "issue_number": issue_number,
                    "body": body,
                    "idempotency_key": landed_key,
                }),
            )
            .await?;

            if self.cfg.close_on_land && !self.is_prs {
                self.call_github_action(
                    TOOL_GITHUB_ISSUE_UPDATE,
                    METHOD_GITHUB_ISSUE_UPDATE,
                    json!({
                        "repo": self.repo,
                        "issue_number": issue_number,
                        "state": "closed",
                        "state_reason": "completed",
                    }),
                )
                .await?;
            }
            Ok(true)
        })
    }

    fn check_oss_commit<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _binding: &'a FlywheelBinding,
        artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<Option<LandedArtifact>, String>> {
        Box::pin(async move {
            let candidate = artifact
                .oss_commit_sha
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| artifact.change_ref.trim());
            // Fail closed BEFORE dispatching RPC: never leak internal change refs, bare decimal
            // change IDs, or task IDs into `github_commit_lookup` / `github/commit_lookup`.
            if !is_valid_git_sha(candidate) {
                return Ok(None);
            }
            let Ok(text_opt) = self
                .call_github_action(
                    TOOL_GITHUB_COMMIT_LOOKUP,
                    METHOD_GITHUB_COMMIT_LOOKUP,
                    json!({
                        "repo": self.oss_repo,
                        "sha": candidate,
                        "check_landed": true,
                    }),
                )
                .await
            else {
                return Ok(None);
            };
            let text = text_opt.unwrap_or_default();
            let Ok(info) = serde_json::from_str::<GithubCommitLookupWireResp>(&text) else {
                return Ok(None);
            };
            if info.landed == Some(true) {
                Ok(Some(LandedArtifact {
                    change_ref: artifact.change_ref.clone(),
                    oss_commit_sha: Some(info.sha),
                    oss_commit_url: Some(info.html_url),
                    oss_commit_verified: true,
                    summary: artifact.summary.clone(),
                    landed_at_ms: artifact.landed_at_ms,
                }))
            } else {
                Ok(None)
            }
        })
    }
}

fn is_valid_git_sha(raw: &str) -> bool {
    raw.len() == 40 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

// ── CommandSource ─────────────────────────────────────────────────────────────────────────────

/// Generic JSON-over-stdio external [`FlywheelSource`] adapter (`kind = "command"`).
pub struct CommandSource {
    cfg: FlywheelSourceConfig,
    argv: Vec<String>,
}

impl CommandSource {
    pub fn new(cfg: FlywheelSourceConfig) -> Result<Self, String> {
        let argv = cfg
            .command
            .clone()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("command source '{}' missing argv", cfg.id))?;
        Ok(Self { cfg, argv })
    }

    async fn run_json_op(&self, input: &Value) -> Result<Value, String> {
        let mut cmd = Command::new(&self.argv[0]);
        cmd.args(&self.argv[1..]);
        scrub_flywheel_child_env(&mut cmd);
        let stdin_bytes = serde_json::to_vec(input)
            .map_err(|e| format!("serialize command source input: {e}"))?;
        let out = run_command_pgid(
            cmd,
            Some(&stdin_bytes),
            std::time::Duration::from_secs(SOURCE_CMD_TIMEOUT_SECS),
            None,
        )
        .await
        .map_err(|e| format!("spawn command source '{}': {e}", self.cfg.id))?;
        match out {
            CommandRunOutcome::Exited {
                code: 0, stdout, ..
            } => {
                let text = String::from_utf8_lossy(&stdout);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    Ok(json!({}))
                } else {
                    serde_json::from_str::<Value>(trimmed).map_err(|e| {
                        format!(
                            "command source '{}' returned invalid JSON: {e}",
                            self.cfg.id
                        )
                    })
                }
            }
            CommandRunOutcome::Exited { code, stderr, .. } => Err(format!(
                "command source '{}' exited {}: {}",
                self.cfg.id,
                code,
                String::from_utf8_lossy(&stderr).trim()
            )),
            CommandRunOutcome::TimedOut | CommandRunOutcome::Cancelled => Err(format!(
                "command source '{}' timed out after {SOURCE_CMD_TIMEOUT_SECS}s",
                self.cfg.id
            )),
        }
    }
}

#[derive(Deserialize)]
struct CommandPollResp {
    #[serde(default)]
    items: Vec<CommandPollItem>,
}

#[derive(Deserialize, Serialize)]
struct CommandPollItem {
    source_item_id: String,
    #[serde(default)]
    dedup_key: Option<String>,
    #[serde(default)]
    item_kind: Option<SourceItemKind>,
    #[serde(default)]
    author: Option<String>,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    file_scopes: Vec<String>,
    #[serde(default)]
    revision_fingerprint: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    snapshot_id: Option<String>,
    #[serde(default)]
    priority: Option<i64>,
    #[serde(default)]
    metadata: Value,
}

impl FlywheelSource for CommandSource {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn kind(&self) -> &str {
        "command"
    }

    fn triage_mode(&self) -> TriageMode {
        self.cfg.triage_mode()
    }

    fn default_executor(&self) -> Option<&str> {
        self.cfg.executor.as_deref()
    }

    fn await_oss_commit(&self) -> bool {
        self.cfg.await_oss_commit
    }

    fn poll<'a>(&'a self, _store: &'a dyn StoreBackend) -> ScopedFut<'a, Result<Vec<SourceItem>, String>> {
        Box::pin(async move {
            let val = self
                .run_json_op(&json!({
                    "op": "poll",
                    "source_name": self.cfg.id,
                }))
                .await?;
            let parsed: CommandPollResp = serde_json::from_value(val)
                .map_err(|e| format!("decode command source poll output: {e}"))?;
            let now_ms = epoch_now_ms();
            Ok(parsed
                .items
                .into_iter()
                .map(|raw| {
                    let rev = raw
                        .revision_fingerprint
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| issue_revision_fingerprint(&raw.title, &raw.body));
                    let author = raw.author.unwrap_or_else(|| "external".to_string());
                    let trusted_author =
                        external_author_matches_trusted(&author, &self.cfg.trusted_authors);
                    SourceItem {
                        source_name: self.cfg.id.clone(),
                        dedup_key: raw
                            .dedup_key
                            .unwrap_or_else(|| format!("{}:{}", self.cfg.id, raw.source_item_id)),
                        source_item_id: raw.source_item_id,
                        item_kind: raw
                            .item_kind
                            .unwrap_or(SourceItemKind::Custom("command".into())),
                        author,
                        trusted_author,
                        title: raw.title,
                        body: raw.body,
                        url: raw.url,
                        labels: raw.labels,
                        file_scopes: raw.file_scopes,
                        revision_fingerprint: rev,
                        head_sha: raw.head_sha,
                        snapshot_id: raw.snapshot_id,
                        priority: raw.priority.unwrap_or(2),
                        created_at_ms: now_ms,
                        updated_at_ms: now_ms,
                        metadata: raw.metadata,
                    }
                })
                .collect())
        })
    }

    fn report_progress<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        binding: &'a FlywheelBinding,
        phase: ExecutionPhase,
        detail: Option<&'a str>,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async move {
            let _ = self
                .run_json_op(&json!({
                    "op": "report_progress",
                    "source_name": self.cfg.id,
                    "source_item_id": binding.source_item_id,
                    "phase": phase.as_str(),
                    "detail": detail,
                }))
                .await?;
            Ok(true)
        })
    }

    fn report_landed<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        binding: &'a FlywheelBinding,
        artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async move {
            let _ = self
                .run_json_op(&json!({
                    "op": "report_landed",
                    "source_name": self.cfg.id,
                    "source_item_id": binding.source_item_id,
                    "artifact": artifact,
                }))
                .await?;
            Ok(true)
        })
    }
}

const GITHUB_SCRATCH_ID_PREFIX: &str = "gh:";
const GITHUB_SCRATCH_EDGE_REPLIES_TO: &str = "replies_to";
const GITHUB_DEFAULT_SCOPE_ID: &str = "default";
const GITHUB_SCOPE_POLICY_PREFIX: &str = "policy:scope:";
const GITHUB_SCOPE_POLICY_SUFFIX: &str = ":github";
// Matches the Store and github plugin canonical scope_id byte limit inside 256-byte node IDs.
const MAX_GITHUB_SCOPE_ID_LEN: usize = 112;

fn scratch_forbid(msg: impl std::fmt::Display) -> RpcError {
    RpcError::new(
        RpcErrorCode::Forbidden,
        format!("plugin '{GITHUB_PLUGIN_NAME}': scratch Store bridge denies {msg}"),
    )
}

/// Validates a canonical `scope_id` matching the Store's `policy:scope:<scope_id>:github` grammar
/// without taking a crate dependency on `impromptu_github` or `impromptu_store`.
fn is_valid_github_scope_id(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_GITHUB_SCOPE_ID_LEN || raw != raw.trim() {
        return false;
    }
    let mut count = 0usize;
    for seg in raw.split('/') {
        count += 1;
        if count > MAX_SCOPE_INHERITANCE_HOPS
            || seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('-')
            || seg.ends_with('-')
            || !seg.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
        {
            return false;
        }
    }
    true
}

fn is_github_scope_policy_node_id(id: &str) -> bool {
    id.strip_prefix(GITHUB_SCOPE_POLICY_PREFIX)
        .and_then(|rest| rest.strip_suffix(GITHUB_SCOPE_POLICY_SUFFIX))
        .is_some_and(is_valid_github_scope_id)
}

fn snapshot_github_scope_policies(
    store: &dyn StoreBackend,
    scope_ids: &[&str],
) -> Result<BTreeMap<String, Option<Node>>, String> {
    let mut out = BTreeMap::new();
    for &scope_id in scope_ids {
        if !is_valid_github_scope_id(scope_id) {
            return Err(format!("invalid github scope_id '{scope_id}'"));
        }
        let node_id =
            format!("{GITHUB_SCOPE_POLICY_PREFIX}{scope_id}{GITHUB_SCOPE_POLICY_SUFFIX}");
        let node = store
            .node_get(&node_id)
            .map_err(|err| {
                let detail = redact_secrets(&redact_uri_passwords_in_text(&err));
                format!("failed to read github scope policy '{node_id}': {detail}")
            })?
            .filter(|n| !n.deleted);
        out.insert(node_id, node);
    }
    Ok(out)
}

fn require_github_scratch_node_id(raw: &str) -> Result<&str, RpcError> {
    let clean = validate_id("node id", raw)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    if !clean.starts_with(GITHUB_SCRATCH_ID_PREFIX) {
        return Err(scratch_forbid(format!("non-gh:* node id '{clean}'")));
    }
    Ok(clean)
}

fn require_github_scratch_readable_node_id(raw: &str) -> Result<&str, RpcError> {
    let clean = validate_id("node id", raw)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    if clean.starts_with(GITHUB_SCRATCH_ID_PREFIX) || is_github_scope_policy_node_id(clean) {
        return Ok(clean);
    }
    Err(scratch_forbid(format!("non-gh:* node id '{clean}'")))
}

fn resolve_github_scratch_caller(raw: Option<&str>) -> Result<String, RpcError> {
    let default_caller = format!("agent:plugin.{GITHUB_PLUGIN_NAME}");
    let direct_caller = format!("agent:{GITHUB_PLUGIN_NAME}");
    let picked = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&default_caller);
    let canon = canonical_caller_principal(picked).map_err(scratch_forbid)?;
    if canon != default_caller && canon != direct_caller {
        return Err(scratch_forbid(format!("caller '{canon}'")));
    }
    Ok(canon)
}

/// Parses and validates a reverse-RPC request from a one-shot OOP `impromptu-github` PR sync
/// session against its ephemeral `gh:*` graph-only scratch Store (zero tables, sibling files,
/// store aliases, `EmitEvent` mutations, or non-`gh:*` node/edge targets, except read-only
/// `StoreRead::Node` lookups for canonical `policy:scope:<scope_id>:github` IDs).
fn parse_github_scratch_bridge_request(
    method: &str,
    params: Value,
) -> Result<BridgeStoreRequest, RpcError> {
    let parsed = parse_and_validate_bridge_request(
        GITHUB_PLUGIN_NAME,
        method,
        params,
        |table, _, _| {
            Err(format!(
                "plugin '{GITHUB_PLUGIN_NAME}': scratch Store bridge denies table '{table}'"
            ))
        },
    )?;
    fn validate_read_req(req: &StoreRead, depth: usize) -> Result<(), RpcError> {
        match req {
            StoreRead::Node { id } => {
                require_github_scratch_readable_node_id(id)?;
                Ok(())
            }
            StoreRead::Nodes { .. } | StoreRead::HeadSeq => Ok(()),
            StoreRead::Edges { src, dst, kind } => {
                if let Some(s) = src.as_deref() {
                    require_github_scratch_node_id(s)?;
                }
                if let Some(d) = dst.as_deref() {
                    let bare = d.strip_prefix("node:").unwrap_or(d);
                    require_github_scratch_node_id(bare)?;
                }
                if let Some(k) = kind.as_deref() {
                    if k != GITHUB_SCRATCH_EDGE_REPLIES_TO {
                        return Err(scratch_forbid(format!("edge kind '{k}'")));
                    }
                }
                Ok(())
            }
            StoreRead::Snapshot { reads } if depth == 0 && reads.len() <= MAX_SNAPSHOT_READS => {
                for sub in reads {
                    validate_read_req(sub, depth + 1)?;
                }
                Ok(())
            }
            _ => Err(scratch_forbid("non-graph StoreRead variant")),
        }
    }
    match &parsed {
        BridgeStoreRequest::Read(p) => {
            if p.store.is_some() {
                return Err(scratch_forbid("store alias"));
            }
            if p.file.is_some() {
                return Err(scratch_forbid("sibling file"));
            }
            validate_read_req(&p.req, 0)?;
            Ok(parsed)
        }
        BridgeStoreRequest::Commit(p) => {
            if p.store.is_some() {
                return Err(scratch_forbid("store alias"));
            }
            if p.file.is_some() {
                return Err(scratch_forbid("sibling file"));
            }
            let caller = resolve_github_scratch_caller(p.caller.as_deref())?;
            for pre in &p.preconditions {
                match pre {
                    Precondition::TableVersion { .. } => {
                        return Err(scratch_forbid("table preconditions"));
                    }
                    Precondition::NodeVersion { id, .. } => {
                        require_github_scratch_node_id(id)?;
                    }
                    Precondition::EdgeExists { .. } => {
                        return Err(scratch_forbid("EdgeExists preconditions"));
                    }
                }
            }
            for op in &p.ops {
                match op {
                    CommitOp::TablePut { .. }
                    | CommitOp::TablePatch { .. }
                    | CommitOp::TableDelete { .. } => {
                        return Err(scratch_forbid("table mutations"));
                    }
                    CommitOp::EmitEvent { .. } => return Err(scratch_forbid("EmitEvent")),
                    CommitOp::PutNode { id, owner, .. } => {
                        let Some(raw_id) = id.as_deref() else {
                            return Err(scratch_forbid("anonymous PutNode without gh:* id"));
                        };
                        require_github_scratch_node_id(raw_id)?;
                        if !owner.is_empty() && owner != OMITTED_ACTOR && owner != &caller {
                            return Err(scratch_forbid(format!(
                                "forged PutNode owner '{owner}' for caller '{caller}'"
                            )));
                        }
                    }
                    CommitOp::AddTags { id, actor, .. }
                    | CommitOp::RemoveTags { id, actor, .. } => {
                        require_github_scratch_node_id(id)?;
                        if !actor.is_empty() && actor != OMITTED_ACTOR && actor != &caller {
                            return Err(scratch_forbid(format!(
                                "forged tag actor '{actor}' for caller '{caller}'"
                            )));
                        }
                    }
                    CommitOp::PutEdge { src, dst, kind, actor } => {
                        require_github_scratch_node_id(src)?;
                        match dst {
                            Handle::Node(d) => {
                                require_github_scratch_node_id(d)?;
                            }
                            _ => return Err(scratch_forbid("non-node PutEdge target")),
                        }
                        let k = kind.as_deref().unwrap_or("");
                        if k != GITHUB_SCRATCH_EDGE_REPLIES_TO {
                            return Err(scratch_forbid(format!("PutEdge kind '{k}'")));
                        }
                        if !actor.is_empty() && actor != OMITTED_ACTOR && actor != &caller {
                            return Err(scratch_forbid(format!(
                                "forged PutEdge actor '{actor}' for caller '{caller}'"
                            )));
                        }
                    }
                    CommitOp::PatchNode { .. }
                    | CommitOp::DeleteNode { .. }
                    | CommitOp::DeleteEdge { .. } => {
                        return Err(scratch_forbid("unsupported scratch graph mutation"));
                    }
                }
            }
            Ok(parsed)
        }
        _ => Err(scratch_forbid("non-graph Store bridge method")),
    }
}

#[cfg(test)]
fn validate_github_scratch_bridge_request(method: &str, params: Value) -> Result<(), RpcError> {
    parse_github_scratch_bridge_request(method, params).map(|_| ())
}

#[derive(Default)]
struct GithubScratchGraph {
    seq: u64,
    nodes: BTreeMap<String, Node>,
    edges: BTreeMap<(String, String, String), Edge>,
    /// Pre-loaded read-only `policy:scope:<scope_id>:github` snapshots from the primary Store,
    /// kept separate from `nodes` so `StoreRead::Nodes` and mutations never touch them.
    scope_policies: BTreeMap<String, Option<Node>>,
}

impl GithubScratchGraph {
    fn with_scope_policies(scope_policies: BTreeMap<String, Option<Node>>) -> Self {
        Self {
            scope_policies,
            ..Self::default()
        }
    }

    fn exec_read(&self, req: &StoreRead) -> Result<StoreReadResult, RpcError> {
        match req {
            StoreRead::HeadSeq => Ok(StoreReadResult::HeadSeq(self.seq)),
            StoreRead::Node { id } => {
                let clean = require_github_scratch_readable_node_id(id)?;
                if clean.starts_with(GITHUB_SCRATCH_ID_PREFIX) {
                    return Ok(StoreReadResult::Node(
                        self.nodes.get(clean).filter(|n| !n.deleted).cloned(),
                    ));
                }
                match self.scope_policies.get(clean) {
                    Some(node) => Ok(StoreReadResult::Node(
                        node.as_ref().filter(|n| !n.deleted).cloned(),
                    )),
                    None => Err(scratch_forbid(format!(
                        "unloaded scope policy node id '{clean}'"
                    ))),
                }
            }
            StoreRead::Nodes {
                owner,
                tags,
                any_tags,
                exclude_tags,
                limit,
                ..
            } => {
                let req_tags = normalize_tags(tags)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let any_norm = normalize_tags(any_tags)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let excl_norm = normalize_tags(exclude_tags)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let want_owner = owner.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let mut out: Vec<Node> = self
                    .nodes
                    .values()
                    .filter(|n| !n.deleted)
                    .filter(|n| want_owner.is_none_or(|o| n.owner == o))
                    .filter(|n| req_tags.iter().all(|t| n.tags.iter().any(|nt| nt == t)))
                    .filter(|n| {
                        any_norm.is_empty()
                            || any_norm.iter().any(|t| n.tags.iter().any(|nt| nt == t))
                    })
                    .filter(|n| !excl_norm.iter().any(|t| n.tags.iter().any(|nt| nt == t)))
                    .cloned()
                    .collect();
                // Match Store `node_query` newest-updated-first tie-broken by id ascending.
                out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
                if let Some(lim) = *limit {
                    out.truncate(lim);
                }
                Ok(StoreReadResult::Nodes(out))
            }
            StoreRead::Edges { src, dst, kind } => {
                let want_src = src.as_deref().map(str::trim);
                let want_dst = dst.as_deref().map(|d| {
                    let t = d.trim();
                    if t.contains(':') { t.to_string() } else { format!("node:{t}") }
                });
                let want_kind = kind.as_deref();
                let out: Vec<Edge> = self
                    .edges
                    .values()
                    .filter(|e| want_src.is_none_or(|s| e.src == s))
                    .filter(|e| {
                        want_dst.as_deref().is_none_or(|d| {
                            e.dst == d || d.strip_prefix("node:").is_some_and(|b| e.dst == b)
                        })
                    })
                    .filter(|e| want_kind.is_none_or(|k| e.kind == k))
                    .cloned()
                    .collect();
                Ok(StoreReadResult::Edges(out))
            }
            StoreRead::Snapshot { reads } => {
                let mut results = Vec::with_capacity(reads.len());
                for sub in reads {
                    results.push(self.exec_read(sub)?);
                }
                Ok(StoreReadResult::Snapshot(StoreSnapshot {
                    store_uid: "github-scratch".to_string(),
                    schema_version: 1,
                    seq: self.seq,
                    events_floor_seq: 0,
                    results,
                }))
            }
            _ => Err(scratch_forbid("non-graph StoreRead variant")),
        }
    }

    fn exec_commit(&mut self, p: BridgeCommitParams) -> Result<CommitResult, RpcError> {
        let caller = resolve_github_scratch_caller(p.caller.as_deref())?;
        for pre in &p.preconditions {
            if let Precondition::NodeVersion { id, expected } = pre {
                let clean = require_github_scratch_node_id(id)?;
                let actual = self.nodes.get(clean).filter(|n| !n.deleted).map_or(0, |n| n.version);
                if actual != *expected {
                    return Err(commit_error_to_rpc(CommitError::PreconditionFailed(format!(
                        "node '{clean}' version mismatch: expected {expected}, actual {actual}"
                    ))));
                }
            }
        }
        let now_ms = epoch_now_ms();
        let mut staged_nodes = self.nodes.clone();
        let mut staged_edges = self.edges.clone();
        let mut out_nodes = Vec::new();
        let mut out_edges = Vec::new();
        for op in p.ops {
            match op {
                CommitOp::PutNode { id: Some(raw_id), tags, owner, body } => {
                    let id = require_github_scratch_node_id(&raw_id)?.to_string();
                    let norm_tags = normalize_tags(&tags)
                        .map_err(|e| commit_error_to_rpc(CommitError::Validation(e)))?;
                    let node = match staged_nodes.get(&id) {
                        Some(prev) => {
                            let eff_owner = if !prev.deleted {
                                prev.owner.clone()
                            } else if owner.is_empty() || owner == OMITTED_ACTOR {
                                caller.clone()
                            } else {
                                owner
                            };
                            Node {
                                id: id.clone(),
                                version: prev.version.saturating_add(1),
                                tags: norm_tags,
                                owner: eff_owner,
                                body,
                                updated_at: now_ms,
                                deleted: false,
                            }
                        }
                        None => {
                            let eff_owner = if owner.is_empty() || owner == OMITTED_ACTOR {
                                caller.clone()
                            } else {
                                owner
                            };
                            Node {
                                id: id.clone(),
                                version: 1,
                                tags: norm_tags,
                                owner: eff_owner,
                                body,
                                updated_at: now_ms,
                                deleted: false,
                            }
                        }
                    };
                    staged_nodes.insert(id, node.clone());
                    out_nodes.push(node);
                }
                CommitOp::AddTags { id: raw_id, tags, .. } => {
                    let id = require_github_scratch_node_id(&raw_id)?;
                    let cur = staged_nodes.get_mut(id).filter(|n| !n.deleted).ok_or_else(|| {
                        commit_error_to_rpc(CommitError::Validation(format!(
                            "node '{id}' not found"
                        )))
                    })?;
                    for t in tags {
                        let nt = normalize_tag(&t)
                            .map_err(|e| commit_error_to_rpc(CommitError::Validation(e)))?;
                        if !cur.tags.contains(&nt) {
                            cur.tags.push(nt);
                        }
                    }
                    cur.version = cur.version.saturating_add(1);
                    cur.updated_at = now_ms;
                    out_nodes.push(cur.clone());
                }
                CommitOp::RemoveTags { id: raw_id, tags, .. } => {
                    let id = require_github_scratch_node_id(&raw_id)?;
                    let cur = staged_nodes.get_mut(id).filter(|n| !n.deleted).ok_or_else(|| {
                        commit_error_to_rpc(CommitError::Validation(format!(
                            "node '{id}' not found"
                        )))
                    })?;
                    let drop_tags = normalize_tags(&tags)
                        .map_err(|e| commit_error_to_rpc(CommitError::Validation(e)))?;
                    cur.tags.retain(|t| !drop_tags.contains(t));
                    cur.version = cur.version.saturating_add(1);
                    cur.updated_at = now_ms;
                    out_nodes.push(cur.clone());
                }
                CommitOp::PutEdge { src: raw_src, dst, kind, .. } => {
                    let src = require_github_scratch_node_id(&raw_src)?.to_string();
                    let dst_str = dst.as_str();
                    let kind_str = kind.unwrap_or_default();
                    let key = (src.clone(), dst_str.clone(), kind_str.clone());
                    let edge = Edge { src, dst: dst_str, kind: kind_str, created_at: now_ms };
                    staged_edges.entry(key).or_insert_with(|| edge.clone());
                    out_edges.push(edge);
                }
                _ => return Err(scratch_forbid("unsupported scratch graph mutation")),
            }
        }
        self.seq = self.seq.saturating_add(1);
        self.nodes = staged_nodes;
        self.edges = staged_edges;
        Ok(CommitResult {
            nodes: out_nodes,
            edges: out_edges,
            table_rows: Vec::new(),
            deleted_rows: Vec::new(),
            events: Vec::new(),
            head_seq: self.seq,
            client_op_id: p.client_op_id,
            deduped: false,
            outcome_truncated: false,
        })
    }

    fn dispatch(&mut self, req: BridgeStoreRequest) -> Result<Value, RpcError> {
        let to_val = |r: Result<Value, serde_json::Error>| {
            r.map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
        };
        match req {
            BridgeStoreRequest::Read(BridgeReadParams { req, .. }) => {
                to_val(serde_json::to_value(self.exec_read(&req)?))
            }
            BridgeStoreRequest::Commit(p) => to_val(serde_json::to_value(self.exec_commit(p)?)),
            _ => Err(scratch_forbid("non-graph Store bridge method")),
        }
    }
}

fn build_github_scratch_bridge_registry(
    scope_policies: BTreeMap<String, Option<Node>>,
) -> Result<RpcRegistry, String> {
    let scratch = Arc::new(std::sync::Mutex::new(
        GithubScratchGraph::with_scope_policies(scope_policies),
    ));
    let mut reg = RpcRegistry::new();
    for method in [BRIDGE_METHOD_STORE_READ, BRIDGE_METHOD_STORE_COMMIT] {
        let scratch = Arc::clone(&scratch);
        reg.register_rpc(method, move |params: Value| {
            let scratch = Arc::clone(&scratch);
            async move {
                let parsed = parse_github_scratch_bridge_request(method, params)?;
                let mut g = scratch.lock().unwrap_or_else(|e| e.into_inner());
                g.dispatch(parsed)
            }
        })?;
    }
    Ok(reg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::state::{
        BridgeCommitParams, BridgeReadParams, SqlVal, StoreRead, TableQuery,
        BRIDGE_METHOD_STORE_ENSURE_TABLE, OMITTED_ACTOR,
    };

    #[test]
    fn github_scratch_bridge_enforces_graph_only_scope() {
        let ok_read = serde_json::to_value(BridgeReadParams {
            store: None,
            file: None,
            req: StoreRead::Node {
                id: "gh:issue:org:repo:1".into(),
            },
        })
        .unwrap();
        assert!(
            validate_github_scratch_bridge_request(BRIDGE_METHOD_STORE_READ, ok_read).is_ok()
        );

        let ok_commit = serde_json::to_value(BridgeCommitParams {
            store: None,
            file: None,
            caller: Some("agent:plugin.github".into()),
            preconditions: vec![Precondition::NodeVersion {
                id: "gh:issue:org:repo:1".into(),
                expected: 0,
            }],
            ops: vec![CommitOp::PutNode {
                id: Some("gh:issue:org:repo:1".into()),
                tags: vec!["github_issue".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
            client_op_id: None,
        })
        .unwrap();
        assert!(
            validate_github_scratch_bridge_request(BRIDGE_METHOD_STORE_COMMIT, ok_commit).is_ok()
        );

        let denied_reads = [
            BridgeReadParams {
                store: Some("other".into()),
                file: None,
                req: StoreRead::Node {
                    id: "gh:issue:org:repo:1".into(),
                },
            },
            BridgeReadParams {
                store: None,
                file: Some("extra.db".into()),
                req: StoreRead::Node {
                    id: "gh:issue:org:repo:1".into(),
                },
            },
            BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::TableGet {
                    table: "custom_tbl".into(),
                    pk: SqlVal::Text("k".into()),
                },
            },
            BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::Snapshot {
                    reads: vec![StoreRead::TableQuery {
                        table: "custom_tbl".into(),
                        query: TableQuery::default(),
                    }],
                },
            },
        ];
        for r in denied_reads {
            let err = validate_github_scratch_bridge_request(
                BRIDGE_METHOD_STORE_READ,
                serde_json::to_value(r).unwrap(),
            )
            .expect_err("read must be denied");
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
        }

        let denied_commits = [
            BridgeCommitParams {
                store: Some("other".into()),
                file: None,
                caller: None,
                preconditions: vec![],
                ops: vec![],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: Some("extra.db".into()),
                caller: None,
                preconditions: vec![],
                ops: vec![],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: None,
                preconditions: vec![Precondition::TableVersion {
                    table: "custom_tbl".into(),
                    pk: SqlVal::Text("k".into()),
                    expected: 0,
                }],
                ops: vec![],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: None,
                preconditions: vec![],
                ops: vec![CommitOp::TableDelete {
                    table: "custom_tbl".into(),
                    pk: SqlVal::Text("k".into()),
                    actor: "agent:plugin.github".into(),
                    silent: false,
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: None,
                preconditions: vec![],
                ops: vec![CommitOp::EmitEvent {
                    kind: "github.issue.synced".into(),
                    actor: "agent:plugin.github".into(),
                    target: "gh:issue:org:repo:1".into(),
                    payload: json!({}),
                }],
                client_op_id: None,
            },
        ];
        for c in denied_commits {
            let err = validate_github_scratch_bridge_request(
                BRIDGE_METHOD_STORE_COMMIT,
                serde_json::to_value(c).unwrap(),
            )
            .expect_err("commit must be denied");
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
        }

        assert!(
            validate_github_scratch_bridge_request(BRIDGE_METHOD_STORE_ENSURE_TABLE, json!({}))
                .is_err()
        );
    }

    #[test]
    fn github_scratch_bridge_scope_policy_is_read_only_preloaded_and_isolated() {
        use impromptu_core::state::{StoreSubscription, TableSchema};

        struct StubPolicyBackend {
            inner: impromptu_store::MemoryBackend,
            reply: Result<StoreReadResult, String>,
        }

        impl StoreBackend for StubPolicyBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }

            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }

            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                if matches!(&req, StoreRead::Node { id } if id == "policy:scope:default:github") {
                    return self.reply.clone();
                }
                self.inner.read(req)
            }

            fn subscribe(&self, targets: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(targets)
            }

            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        let policy_id = "policy:scope:default:github";
        let policy_node = Node {
            id: policy_id.to_string(),
            version: 3,
            tags: vec![
                "policy".into(),
                "scope_id:default".into(),
                "github_issue".into(),
            ],
            owner: "human:alice".to_string(),
            body: json!({ "denied_repos": ["org/repo"] }),
            updated_at: 42,
            deleted: false,
        };

        // Snapshot: live node, absent node, deleted tombstone, read error, unexpected variant,
        // and invalid scope_id.
        let live_map = snapshot_github_scope_policies(
            &StubPolicyBackend {
                inner: impromptu_store::MemoryBackend::new(),
                reply: Ok(StoreReadResult::Node(Some(policy_node.clone()))),
            },
            &["default", "team/sub_1.0"],
        )
        .unwrap();
        assert_eq!(
            live_map.get(policy_id).unwrap().as_ref().map(|n| n.version),
            Some(3)
        );
        assert!(live_map
            .get("policy:scope:team/sub_1.0:github")
            .unwrap()
            .is_none());

        let mut deleted_node = policy_node.clone();
        deleted_node.deleted = true;
        let deleted_map = snapshot_github_scope_policies(
            &StubPolicyBackend {
                inner: impromptu_store::MemoryBackend::new(),
                reply: Ok(StoreReadResult::Node(Some(deleted_node.clone()))),
            },
            &["default"],
        )
        .unwrap();
        assert!(deleted_map.get(policy_id).unwrap().is_none());

        let read_err = snapshot_github_scope_policies(
            &StubPolicyBackend {
                inner: impromptu_store::MemoryBackend::new(),
                reply: Err("boom postgres://user:pw123@host/db".into()),
            },
            &["default"],
        )
        .expect_err("read error must fail closed");
        assert!(read_err.contains(policy_id), "{read_err}");
        assert!(read_err.contains("boom"), "{read_err}");
        assert!(!read_err.contains("pw123"), "{read_err}");

        let variant_err = snapshot_github_scope_policies(
            &StubPolicyBackend {
                inner: impromptu_store::MemoryBackend::new(),
                reply: Ok(StoreReadResult::HeadSeq(7)),
            },
            &["default"],
        )
        .expect_err("unexpected StoreReadResult must fail closed");
        assert!(variant_err.contains(policy_id), "{variant_err}");

        assert!(snapshot_github_scope_policies(
            &impromptu_store::MemoryBackend::new(),
            &["../default"],
        )
        .is_err());

        // Seeded `GithubScratchGraph` returns live policy (including inside top-level Snapshot),
        // filters deleted entries even if constructed directly, omits policy from `StoreRead::Nodes`,
        // and forbids un-seeded scopes (never synthesizing `Node(None)`).
        let mut seeded = live_map;
        seeded.insert(
            "policy:scope:deleted:github".to_string(),
            Some(deleted_node),
        );
        let mut graph = GithubScratchGraph::with_scope_policies(seeded);
        let snap_req = parse_github_scratch_bridge_request(
            BRIDGE_METHOD_STORE_READ,
            serde_json::to_value(BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::Snapshot {
                    reads: vec![
                        StoreRead::Node {
                            id: policy_id.into(),
                        },
                        StoreRead::Node {
                            id: "policy:scope:team/sub_1.0:github".into(),
                        },
                        StoreRead::Node {
                            id: "policy:scope:deleted:github".into(),
                        },
                        StoreRead::Nodes {
                            owner: None,
                            tags: vec![],
                            any_tags: vec![],
                            exclude_tags: vec![],
                            order_by: None,
                            limit: None,
                        },
                    ],
                },
            })
            .unwrap(),
        )
        .expect("top-level snapshot with canonical github scope policy reads must parse");
        let snap_val = graph.dispatch(snap_req).unwrap();
        let StoreReadResult::Snapshot(snap) = serde_json::from_value(snap_val).unwrap() else {
            panic!("expected Snapshot result");
        };
        assert_eq!(snap.results.len(), 4);
        assert!(matches!(
            &snap.results[0],
            StoreReadResult::Node(Some(n)) if n.id == policy_id && n.body == policy_node.body
        ));
        assert!(matches!(&snap.results[1], StoreReadResult::Node(None)));
        assert!(matches!(&snap.results[2], StoreReadResult::Node(None)));
        assert!(matches!(&snap.results[3], StoreReadResult::Nodes(ns) if ns.is_empty()));

        // Un-seeded valid scope fails closed with Forbidden (both direct and in Snapshot).
        for req in [
            StoreRead::Node {
                id: "policy:scope:other:github".into(),
            },
            StoreRead::Snapshot {
                reads: vec![StoreRead::Node {
                    id: "policy:scope:other:github".into(),
                }],
            },
        ] {
            let parsed = parse_github_scratch_bridge_request(
                BRIDGE_METHOD_STORE_READ,
                serde_json::to_value(BridgeReadParams {
                    store: None,
                    file: None,
                    req,
                })
                .unwrap(),
            )
            .unwrap();
            let err = graph.dispatch(parsed).expect_err("un-seeded scope must fail closed");
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
        }

        // Exact-boundary canonical scope IDs (112 bytes and MAX_SCOPE_INHERITANCE_HOPS segments).
        let max_len_id = format!("policy:scope:{}:github", "a".repeat(MAX_GITHUB_SCOPE_ID_LEN));
        let max_hops_id = format!(
            "policy:scope:{}:github",
            ["a"; MAX_SCOPE_INHERITANCE_HOPS].join("/")
        );
        for id in [max_len_id, max_hops_id] {
            assert!(is_github_scope_policy_node_id(&id), "{id}");
        }

        // Sibling policy IDs and malformed scope_ids are Forbidden (direct and via Snapshot).
        let too_long_id = format!(
            "policy:scope:{}:github",
            "a".repeat(MAX_GITHUB_SCOPE_ID_LEN + 1)
        );
        let too_many_hops_id = format!(
            "policy:scope:{}:github",
            ["a"; MAX_SCOPE_INHERITANCE_HOPS + 1].join("/")
        );
        let denied_policy_ids = [
            "policy:scope:default:shell",
            "policy:scope:default:github:extra",
            "policy:scope:default",
            "policy:scope::github",
            "policy:scope:../default:github",
            "policy:scope:../x:github",
            "policy:scope:./default:github",
            "policy:scope:a//b:github",
            "policy:scope:/default:github",
            "policy:scope:default/:github",
            "policy:scope:-default:github",
            "policy:scope:default-:github",
            "policy:scope:Default:github",
            "policy:scope:a:b:github",
            "policy:rbac",
            "policy:github",
            "task-1",
            too_long_id.as_str(),
            too_many_hops_id.as_str(),
        ];
        for bad_id in denied_policy_ids {
            let err = validate_github_scratch_bridge_request(
                BRIDGE_METHOD_STORE_READ,
                serde_json::to_value(BridgeReadParams {
                    store: None,
                    file: None,
                    req: StoreRead::Node { id: bad_id.into() },
                })
                .unwrap(),
            )
            .expect_err(bad_id);
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{bad_id}: {err}");
            let exec_err = graph
                .exec_read(&StoreRead::Node { id: bad_id.into() })
                .expect_err(bad_id);
            assert_eq!(
                exec_err.code,
                RpcErrorCode::Forbidden.code(),
                "{bad_id}: {exec_err}"
            );
        }

        // Whitespace inside scope_id is also rejected (InvalidParams from validate_id).
        assert!(validate_github_scratch_bridge_request(
            BRIDGE_METHOD_STORE_READ,
            serde_json::to_value(BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::Node {
                    id: "policy:scope: default :github".into(),
                },
            })
            .unwrap(),
        )
        .is_err());

        // Store alias, sibling file, and Edges targeting the policy node remain Forbidden.
        let denied_policy_reads = [
            BridgeReadParams {
                store: Some("other".into()),
                file: None,
                req: StoreRead::Node {
                    id: policy_id.into(),
                },
            },
            BridgeReadParams {
                store: None,
                file: Some("extra.db".into()),
                req: StoreRead::Node {
                    id: policy_id.into(),
                },
            },
            BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::Edges {
                    src: Some(policy_id.into()),
                    dst: None,
                    kind: Some("replies_to".into()),
                },
            },
            BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::Edges {
                    src: None,
                    dst: Some(format!("node:{policy_id}")),
                    kind: Some("replies_to".into()),
                },
            },
            BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::Snapshot {
                    reads: vec![StoreRead::Node {
                        id: "policy:scope:default:shell".into(),
                    }],
                },
            },
        ];
        for r in denied_policy_reads {
            let err = validate_github_scratch_bridge_request(
                BRIDGE_METHOD_STORE_READ,
                serde_json::to_value(r).unwrap(),
            )
            .expect_err("policy read must be denied");
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
        }

        // All Commit ops and NodeVersion preconditions targeting the policy node remain Forbidden.
        let denied_policy_commits = [
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![Precondition::NodeVersion {
                    id: policy_id.into(),
                    expected: 3,
                }],
                ops: vec![],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PutNode {
                    id: Some(policy_id.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PatchNode {
                    id: policy_id.into(),
                    patch: json!({ "denied_repos": [] }),
                    actor: OMITTED_ACTOR.into(),
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::DeleteNode {
                    id: policy_id.into(),
                    actor: OMITTED_ACTOR.into(),
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::AddTags {
                    id: policy_id.into(),
                    tags: vec!["x".into()],
                    actor: OMITTED_ACTOR.into(),
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::RemoveTags {
                    id: policy_id.into(),
                    tags: vec!["policy".into()],
                    actor: OMITTED_ACTOR.into(),
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: policy_id.into(),
                    dst: Handle::Node("gh:issue:org:repo:1".into()),
                    kind: Some("replies_to".into()),
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "gh:issue:org:repo:1".into(),
                    dst: Handle::Node(policy_id.into()),
                    kind: Some("replies_to".into()),
                }],
                client_op_id: None,
            },
            BridgeCommitParams {
                store: None,
                file: None,
                caller: Some("agent:plugin.github".into()),
                preconditions: vec![],
                ops: vec![CommitOp::DeleteEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "gh:issue:org:repo:1".into(),
                    dst: Handle::Node(policy_id.into()),
                    kind: Some("replies_to".into()),
                }],
                client_op_id: None,
            },
        ];
        for c in denied_policy_commits {
            let err = validate_github_scratch_bridge_request(
                BRIDGE_METHOD_STORE_COMMIT,
                serde_json::to_value(c).unwrap(),
            )
            .expect_err("policy commit must be denied");
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
        }
    }
}

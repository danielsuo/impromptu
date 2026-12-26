//! Flywheel source adapters (`FlywheelSource` trait + Store channel, GitHub issues/PRs, command).

use crate::channel::{FLYWHEEL_CHANNEL, TAG_FLYWHEEL_TASK_ROOT, query_all_nodes_by_tag};
use crate::config::{FlywheelSourceConfig, TriageMode};
use crate::github_http::{
    check_commit_landed, check_public_safe, close_issue, query_store_issues, sanitize_inline_title,
    sync_issues_to_store, upsert_issue_comment, RepoSlug,
};
use crate::landing_gate::has_tag;
use crate::triage::{
    author_matches_trusted, binding_node_id, is_human_principal, issue_revision_fingerprint,
    load_binding_node, normalize_author, pr_revision_fingerprint, ExecutionPhase, FlywheelBinding,
    LandedArtifact, ScopedFut, SourceItem, SourceItemKind, TriageState, FLYWHEEL_BINDING_PREFIX,
    FLYWHEEL_BINDING_TAG,
};
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use impromptu_store::backend::{validate_id, DEFAULT_HUMAN_PRINCIPAL, STORE_PRINCIPAL};
use impromptu_store::{
    epoch_now_ms, Caller, CommitError, CommitOp, Handle, Node, NodeQuery, Precondition, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::Arc;

pub const TAG_FLYWHEEL_SOURCE_REPLY: &str = "flywheel_source_reply";
const SOURCE_CMD_TIMEOUT_SECS: u64 = 30;
const STORE_QUERY_PAGE_LIMIT: usize = 500;
const TAG_FEEDBACK: &str = "feedback";
const TAG_STATUS_OPEN: &str = "status:open";
const TAG_TASK: &str = "task";
const TAG_GOAL: &str = "goal";
const EDGE_DERIVED_FROM: &str = "derived_from";
const EDGE_ADDRESSES: &str = "addresses";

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

    fn poll<'a>(&'a self, store: &'a Store) -> ScopedFut<'a, Result<Vec<SourceItem>, String>>;

    /// Idempotently removes malformed or stale `flywheel_binding` nodes belonging to this source.
    fn prune_stale_bindings<'a>(
        &'a self,
        _store: &'a Store,
        _caller: &'a Caller,
    ) -> ScopedFut<'a, Result<usize, String>> {
        Box::pin(async { Ok(0) })
    }

    fn report_progress<'a>(
        &'a self,
        store: &'a Store,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
        phase: ExecutionPhase,
        detail: Option<&'a str>,
    ) -> ScopedFut<'a, Result<bool, String>>;

    fn report_landed<'a>(
        &'a self,
        store: &'a Store,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
        artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<bool, String>>;

    fn check_oss_commit<'a>(
        &'a self,
        _store: &'a Store,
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
    if !cfg.enabled {
        return Ok(None);
    }
    let kind = cfg.effective_kind().to_ascii_lowercase();
    match kind.as_str() {
        "store_channel" => Ok(Some(Arc::new(StoreChannelSource::with_instance_owner(
            cfg.clone(),
            instance_owner,
        )))),
        "github_issues" => Ok(Some(Arc::new(GithubSource::new(cfg.clone(), false)?))),
        "github_prs" => Ok(Some(Arc::new(GithubSource::new(cfg.clone(), true)?))),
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

    fn trusted_authors_for_mode(&self, multi_user: bool) -> Vec<String> {
        if multi_user {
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

    fn poll<'a>(&'a self, store: &'a Store) -> ScopedFut<'a, Result<Vec<SourceItem>, String>> {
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

            let multi_user = store.is_multi_user()?;
            let effective_trusted = self.trusted_authors_for_mode(multi_user);
            let links = collect_task_feedback_links(store)?;
            let mut items = Vec::new();
            let mut seen_ids = HashSet::new();
            for node in candidates {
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
                }
                if let Some(item) = node_to_store_source_item(
                    &self.cfg.id,
                    &self.channel,
                    &node,
                    multi_user,
                    |a| author_matches_trusted(a, &effective_trusted),
                ) {
                    if seen_ids.insert(item.source_item_id.clone()) {
                        items.push(item);
                    }
                }
            }

            items.sort_by_key(|a| a.created_at_ms);
            Ok(items)
        })
    }

    fn prune_stale_bindings<'a>(
        &'a self,
        store: &'a Store,
        caller: &'a Caller,
    ) -> ScopedFut<'a, Result<usize, String>> {
        Box::pin(async move {
            prune_stale_store_channel_bindings(store, caller, &self.cfg.id, &self.channel)
        })
    }

    fn report_progress<'a>(
        &'a self,
        store: &'a Store,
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
        store: &'a Store,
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

fn collect_task_feedback_links(store: &Store) -> Result<TaskFeedbackLinks, String> {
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
    for kind in [EDGE_DERIVED_FROM, EDGE_ADDRESSES] {
        for edge in store.edge_list_kind(None, None, Some(kind))? {
            let src = edge.src.trim();
            if !links.live_tasks.contains(src) {
                continue;
            }
            if let Ok(Handle::Node(fid)) = Handle::parse(&edge.dst) {
                links.link(&fid, src);
            }
        }
    }
    Ok(links)
}

fn lookup_live_source_node(store: &Store, raw_id: &str) -> Result<Option<Node>, String> {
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
    store: &Store,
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

fn node_to_store_source_item(
    source_name: &str,
    channel: &str,
    node: &Node,
    multi_user: bool,
    is_trusted: impl Fn(&str) -> bool,
) -> Option<SourceItem> {
    let body = node
        .body
        .get("body")
        .or_else(|| node.body.get("text"))
        .or_else(|| node.body.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let title = node
        .body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let txt = node
                .body
                .get("text")
                .or_else(|| node.body.get("body"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(body.as_str());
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
    let (author, trusted_author) = if !multi_user && is_single_user_ui_principal(&node.owner) {
        match body_author {
            Some(candidate) if is_display_human_author(candidate) => {
                (candidate.to_string(), is_trusted(candidate))
            }
            Some(other) => (other.to_string(), false),
            None => (node.owner.clone(), is_trusted(&node.owner)),
        }
    } else if is_human_principal_ci(&node.owner)
        && (!multi_user || !is_single_user_ui_principal(&node.owner))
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
        metadata: json!({
            "origin_message_id": node.id,
            "channel": channel,
        }),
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
    store: &Store,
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

/// Polls GitHub issues or pull requests via Store `github_issue` + REST API and posts
/// strictly `public_safe`-verified single-comment progress + landed updates.
pub struct GithubSource {
    cfg: FlywheelSourceConfig,
    is_prs: bool,
    repo: String,
    slug: RepoSlug,
    oss_slug: RepoSlug,
}

impl GithubSource {
    pub fn new(cfg: FlywheelSourceConfig, is_prs: bool) -> Result<Self, String> {
        let repo_raw = cfg
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("github source '{}' missing repo", cfg.id))?;
        let slug = RepoSlug::parse(repo_raw)?;
        let repo = slug.full_name();
        let oss_raw = cfg
            .oss_repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&repo);
        let oss_slug = RepoSlug::parse(oss_raw)?;
        if let Some(st) = cfg.state.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !matches!(st.to_ascii_lowercase().as_str(), "open" | "closed" | "all") {
                return Err(format!("invalid GitHub issue state filter '{st}'"));
            }
        }
        Ok(Self { cfg, is_prs, repo, slug, oss_slug })
    }

    fn has_live_api_config(&self) -> bool {
        self.cfg.github_api_base.is_some()
            || self.cfg.github_token_env.is_some()
            || self.cfg.github_token_file.is_some()
            || self.cfg.allow_unauthenticated_read == Some(true)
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

    fn poll<'a>(&'a self, store: &'a Store) -> ScopedFut<'a, Result<Vec<SourceItem>, String>> {
        Box::pin(async move {
            // When live GitHub API settings are present, pull fresh items into Store first.
            if self.has_live_api_config() {
                let caller = Caller::agent("flywheel")?;
                sync_issues_to_store(store, &caller, &self.cfg, &self.slug, self.is_prs).await?;
            }

            let wanted_state = self
                .cfg
                .state
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("open");
            let state_filter = if wanted_state.eq_ignore_ascii_case("all") {
                None
            } else {
                Some(wanted_state)
            };

            let rows =
                query_store_issues(store, &self.slug, state_filter, &self.cfg.labels, 200)?;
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
        store: &'a Store,
        caller: &'a Caller,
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
            // Fail closed BEFORE hitting the GitHub client if any internal ref/path/host/secret appears.
            check_public_safe(&body, &self.cfg)
                .map_err(|v| format!("public_safe blocked outbound progress comment: {v}"))?;

            upsert_issue_comment(
                store,
                caller,
                &self.cfg,
                &self.slug,
                issue_number,
                &body,
                &binding.progress_comment_key,
            )
            .await?;
            Ok(true)
        })
    }

    fn report_landed<'a>(
        &'a self,
        store: &'a Store,
        caller: &'a Caller,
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
            // Fail closed on any internal reference, host, path, or secret.
            check_public_safe(&body, &self.cfg)
                .map_err(|v| format!("public_safe blocked outbound landed comment: {v}"))?;

            let landed_key = format!("fw-landed:{}:{}", binding.source_name, binding.source_item_id);
            upsert_issue_comment(
                store,
                caller,
                &self.cfg,
                &self.slug,
                issue_number,
                &body,
                &landed_key,
            )
            .await?;

            if self.cfg.close_on_land && !self.is_prs {
                close_issue(store, caller, &self.cfg, &self.slug, issue_number).await?;
            }
            Ok(true)
        })
    }

    fn check_oss_commit<'a>(
        &'a self,
        _store: &'a Store,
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
            // Fail closed BEFORE hitting any external GitHub API URL: never leak internal
            // change refs, bare decimal change IDs, or task IDs in `/commits/{sha}`.
            if !is_valid_git_sha(candidate) {
                return Ok(None);
            }
            match check_commit_landed(&self.cfg, &self.oss_slug, candidate).await {
                Ok(Some(info)) => Ok(Some(LandedArtifact {
                    change_ref: artifact.change_ref.clone(),
                    oss_commit_sha: Some(info.sha),
                    oss_commit_url: Some(info.html_url),
                    oss_commit_verified: true,
                    summary: artifact.summary.clone(),
                    landed_at_ms: artifact.landed_at_ms,
                })),
                _ => Ok(None),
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
        scrub_std_child_env(&mut cmd, &[]);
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

    fn poll<'a>(&'a self, _store: &'a Store) -> ScopedFut<'a, Result<Vec<SourceItem>, String>> {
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
        _store: &'a Store,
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
        _store: &'a Store,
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

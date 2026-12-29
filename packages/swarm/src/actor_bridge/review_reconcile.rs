//! Idempotent startup and periodic reconciliation for pending `status:in_review` tasks.
//!
//! Recovers tasks left unreviewed across a reviewer restart (including cursors already advanced
//! before a rollout, freshly spawned reviewers, un-notified `status:in_review` transitions, or a
//! second concurrent task skipped when a reviewer ended its turn after reviewing the first).

use super::has_tag;
use crate::actors::canonical_actor_id;
use crate::edges::{
    read_task_actor_edges, EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO,
    EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY, EDGE_KIND_WORKING_ON,
};
use crate::process::opt_trimmed;
use crate::review_gate::{DEFAULT_REVIEWER_ROLE_TAG, STATUS_IN_REVIEW_NAME};
use crate::store_util::statuses_of;
use crate::task_dispatch::{TAG_CIRCUIT_OPEN, TAG_PARKED, TAG_STATUS_IN_REVIEW, TAG_TASK};
use impromptu_core::{Event, EventQueue};
use impromptu_core::state::{Handle, Node, NodeQuery, STORE_PRINCIPAL};
use impromptu_core::state::{truncate_preview_chars, StoreBackend, StoreBackendExt};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Prefix placed on consolidated `in_review` reconciliation wake prompts.
pub const IN_REVIEW_RECONCILE_PREFIX: &str = "[in_review_reconcile]";
/// `payload.source` emitted on `external` wake events produced by [`InReviewReconciler`].
pub const IN_REVIEW_RECONCILE_SOURCE: &str = "actor_bridge:in_review_reconcile";
/// Default delay after startup before the first reconciliation sweep, giving `StoreWatcher` time
/// to replay any uncommitted events first without emitting a redundant wake.
pub const DEFAULT_IN_REVIEW_STARTUP_DELAY_MS: u64 = 1_000;
/// Default interval between periodic idle reconciliation sweeps.
pub const DEFAULT_IN_REVIEW_POLL_INTERVAL_MS: u64 = 60_000;
/// Default per-task cooldown between reconciliation wakes while a task remains pending.
pub const DEFAULT_IN_REVIEW_COOLDOWN_MS: u64 = 300_000;

const MAX_RECONCILE_CARDS: usize = 16;
const MAX_CARD_TITLE_CHARS: usize = 120;
const MAX_CARD_META_CHARS: usize = 128;
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(10);
const IN_REVIEW_QUERY_LIMIT: usize = 200;

/// Timing knobs for [`InReviewReconciler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InReviewReconcileConfig {
    pub startup_delay: Duration,
    pub poll_interval: Duration,
    pub cooldown: Duration,
}

impl Default for InReviewReconcileConfig {
    fn default() -> Self {
        Self {
            startup_delay: Duration::from_millis(DEFAULT_IN_REVIEW_STARTUP_DELAY_MS),
            poll_interval: Duration::from_millis(DEFAULT_IN_REVIEW_POLL_INTERVAL_MS),
            cooldown: Duration::from_millis(DEFAULT_IN_REVIEW_COOLDOWN_MS),
        }
    }
}

/// A `status:in_review` task currently awaiting a verdict from a given reviewer actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingReviewCard {
    pub id: String,
    pub title: String,
    pub thread_id: Option<String>,
    pub channel: Option<String>,
    pub assigned: bool,
    pub updated_at: i64,
}

type BusyPredicate = Arc<dyn Fn() -> bool + Send + Sync>;

fn matches_actor(raw: &str, actor_id: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == STORE_PRINCIPAL {
        return false;
    }
    canonical_actor_id(trimmed).is_ok_and(|cid| cid == actor_id)
}

fn is_author_or_implementer(store: &dyn StoreBackend, node: &Node, actor_id: &str) -> Result<bool, String> {
    if matches_actor(&node.owner, actor_id) {
        return Ok(true);
    }
    for key in ["owner", "created_by", "creator", "dispatched_worker"] {
        if let Some(raw) = node.body.get(key).and_then(Value::as_str) {
            if matches_actor(raw, actor_id) {
                return Ok(true);
            }
        }
    }
    for kind in [EDGE_KIND_ASSIGNED_TO, EDGE_KIND_WORKING_ON] {
        let edges = read_task_actor_edges(store, &node.id, kind).map_err(|e| e.to_string())?;
        if edges.actors.iter().any(|a| a == actor_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_active_in_review_task(node: &Node) -> bool {
    if node.deleted || has_tag(node, TAG_PARKED) || has_tag(node, TAG_CIRCUIT_OPEN) {
        return false;
    }
    let in_review = STATUS_IN_REVIEW_NAME;
    let statuses = statuses_of(&node.tags, &node.body);
    if statuses.len() != 1 || !statuses.contains(in_review) {
        return false;
    }
    if let Some(body_status) = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))
    {
        if !body_status.eq_ignore_ascii_case(in_review) {
            return false;
        }
    }
    let parked_reason = node
        .body
        .get("parked_reason")
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)));
    parked_reason.is_none()
}

/// Loads all non-parked `status:in_review` tasks eligible for `principal` to review, ordered
/// oldest-updated first.
///
/// Tasks with explicit `review_by` edges match only listed actors (or `role:reviewer` when
/// `is_reviewer_role` is `true`); unassigned tasks match when `is_reviewer_role` is `true`.
/// Excludes self-authored/implemented tasks, `required_approvals == 0`, tasks already approved by
/// `principal`, tasks with a `requests_changes` verdict recorded at or after `node.updated_at`, and
/// tasks that have already reached approval quorum with no outstanding `requests_changes`.
pub fn load_pending_in_review_cards(
    store: &dyn StoreBackend,
    principal: &str,
    is_reviewer_role: bool,
) -> Result<Vec<PendingReviewCard>, String> {
    let actor_id = canonical_actor_id(principal)?;
    let mut nodes = store.node_query(NodeQuery {
        tags: vec![TAG_TASK.into(), TAG_STATUS_IN_REVIEW.into()],
        limit: Some(IN_REVIEW_QUERY_LIMIT),
        ..Default::default()
    })?;
    nodes.sort_by(|a, b| a.updated_at.cmp(&b.updated_at).then_with(|| a.id.cmp(&b.id)));

    let mut out = Vec::new();
    for node in nodes {
        if !is_active_in_review_task(&node) {
            continue;
        }
        let explicit_req =
            node.body.get("required_approvals").and_then(Value::as_u64).map(|n| n as usize);
        if explicit_req == Some(0) {
            continue;
        }
        if is_author_or_implementer(store, &node, &actor_id)? {
            continue;
        }
        let reviewers = read_task_actor_edges(store, &node.id, EDGE_KIND_REVIEW_BY)
            .map_err(|e| e.to_string())?
            .actors;
        let assigned = reviewers.iter().any(|r| r == &actor_id);
        let role_assigned = is_reviewer_role
            && reviewers.iter().any(|r| r.eq_ignore_ascii_case(DEFAULT_REVIEWER_ROLE_TAG));
        if !reviewers.is_empty() {
            if !assigned && !role_assigned {
                continue;
            }
        } else if !is_reviewer_role {
            continue;
        }

        let task_dst = Handle::Node(node.id.clone()).as_str();
        let mut approvers: BTreeSet<String> = store
            .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_APPROVES))?
            .into_iter()
            .filter_map(|e| canonical_actor_id(&e.src).ok())
            .collect();
        let mut changes_by: BTreeMap<String, i64> = BTreeMap::new();
        for edge in store.edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_REQUESTS_CHANGES))? {
            if let Ok(cid) = canonical_actor_id(&edge.src) {
                let entry = changes_by.entry(cid).or_insert(edge.created_at);
                *entry = (*entry).max(edge.created_at);
            }
        }
        for c in changes_by.keys() {
            approvers.remove(c);
        }
        if approvers.contains(&actor_id) {
            continue;
        }
        // A `requests_changes` edge at or after `node.updated_at` means the current revision was
        // already reviewed and awaits worker rework; an older edge allows re-review after update.
        if changes_by.values().any(|&ts| ts >= node.updated_at) {
            continue;
        }
        let required = explicit_req.unwrap_or_else(|| reviewers.len().max(1));
        if changes_by.is_empty() && approvers.len() >= required {
            continue;
        }

        let raw_title = node
            .body
            .get("title")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .unwrap_or_else(|| "(untitled)".into());
        let title = truncate_preview_chars(&raw_title, MAX_CARD_TITLE_CHARS).0;
        let thread_id = node
            .body
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_CARD_META_CHARS).0);
        let channel = node
            .body
            .get("channel")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_CARD_META_CHARS).0);
        out.push(PendingReviewCard {
            id: node.id,
            title,
            thread_id,
            channel,
            assigned,
            updated_at: node.updated_at,
        });
    }
    Ok(out)
}

fn build_reconcile_event(
    eligible: &[&PendingReviewCard],
    total_pending: usize,
    store_alias: Option<&str>,
) -> Event {
    let mut lines = Vec::with_capacity(eligible.len() + 3);
    lines.push(format!(
        "{IN_REVIEW_RECONCILE_PREFIX} Found {} pending status:in_review task(s) awaiting review (possibly orphaned across a restart or missed wakeup):",
        eligible.len()
    ));
    for c in eligible {
        let mut line = format!("- {} — {}", c.id, c.title);
        if let Some(ref ch) = c.channel {
            line.push_str(&format!(" (channel: {ch})"));
        }
        if let Some(ref tid) = c.thread_id {
            line.push_str(&format!(" (thread: {tid})"));
        }
        line.push_str(if c.assigned { " [assigned]" } else { " [unassigned]" });
        lines.push(line);
    }
    if total_pending > eligible.len() {
        lines.push(format!(
            "- ...and {} additional pending task(s) deferred by batch cap or cooldown",
            total_pending - eligible.len()
        ));
    }
    lines.push(
        "Inspect each listed task (`node_get`) and its thread (`store_conversation`), verify the diff and checks, and record your verdict via `task_review` (skip any task already reviewed or no longer `status:in_review`)."
            .into(),
    );
    let task_ids: Vec<&str> = eligible.iter().map(|c| c.id.as_str()).collect();
    let mut payload = json!({
        "source": IN_REVIEW_RECONCILE_SOURCE,
        "text": lines.join("\n"),
        "turn": true,
        "task_ids": task_ids,
    });
    if let Some(alias) = store_alias {
        payload["store"] = json!(alias);
        payload["store_alias"] = json!(alias);
    }
    Event::new("external", payload)
}

/// Cooldown-gated reconciler that wakes an idle reviewer with one consolidated `external` event
/// whenever unreviewed `status:in_review` tasks remain pending in `Store`.
#[derive(Clone)]
pub struct InReviewReconciler {
    store: Arc<dyn StoreBackend>,
    store_alias: Option<String>,
    principal: String,
    is_reviewer_role: bool,
    cfg: InReviewReconcileConfig,
    busy: Option<BusyPredicate>,
    last_nudged: BTreeMap<String, Instant>,
}

impl InReviewReconciler {
    pub fn new(
        store: Arc<dyn StoreBackend>,
        principal: impl Into<String>,
        is_reviewer_role: bool,
        cfg: InReviewReconcileConfig,
    ) -> Self {
        Self {
            store,
            store_alias: None,
            principal: principal.into(),
            is_reviewer_role,
            cfg,
            busy: None,
            last_nudged: BTreeMap::new(),
        }
    }

    pub fn with_store_alias(mut self, alias: impl Into<String>) -> Self {
        self.store_alias = opt_trimmed(Some(&alias.into()));
        self
    }

    pub fn with_busy_predicate(
        mut self,
        pred: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.busy = Some(Arc::new(pred));
        self
    }

    fn is_busy(&self) -> bool {
        self.busy.as_ref().is_some_and(|f| f())
    }

    fn select_event(&mut self, pending: &[PendingReviewCard], now: Instant) -> Option<Event> {
        let pending_ids: BTreeSet<&str> = pending.iter().map(|c| c.id.as_str()).collect();
        self.last_nudged.retain(|id, _| pending_ids.contains(id.as_str()));
        let eligible: Vec<&PendingReviewCard> = pending
            .iter()
            .filter(|c| {
                self.last_nudged
                    .get(&c.id)
                    .is_none_or(|&prev| now.saturating_duration_since(prev) >= self.cfg.cooldown)
            })
            .take(MAX_RECONCILE_CARDS)
            .collect();
        if eligible.is_empty() {
            return None;
        }
        for c in &eligible {
            self.last_nudged.insert(c.id.clone(), now);
        }
        Some(build_reconcile_event(&eligible, pending.len(), self.store_alias.as_deref()))
    }

    /// Runs a single synchronous reconciliation pass at `now`.
    pub fn reconcile_once(&mut self, now: Instant) -> Result<Option<Event>, String> {
        if self.is_busy() {
            return Ok(None);
        }
        let pending =
            load_pending_in_review_cards(self.store.as_ref(), &self.principal, self.is_reviewer_role)?;
        if self.is_busy() {
            return Ok(None);
        }
        Ok(self.select_event(&pending, now))
    }

    /// Runs the startup and periodic reconciliation loop until `stop` is cancelled.
    pub async fn run(mut self, sink: EventQueue, stop: CancellationToken) {
        if !self.cfg.startup_delay.is_zero() {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(self.cfg.startup_delay) => {}
            }
        }
        let interval = self.cfg.poll_interval.max(MIN_POLL_INTERVAL);
        loop {
            if stop.is_cancelled() {
                return;
            }
            if !self.is_busy() {
                let st = self.store.clone();
                let principal = self.principal.clone();
                let is_rev = self.is_reviewer_role;
                let fetched = tokio::task::spawn_blocking(move || {
                    load_pending_in_review_cards(st.as_ref(), &principal, is_rev)
                })
                .await;
                if stop.is_cancelled() {
                    return;
                }
                match fetched {
                    Ok(Ok(pending)) => {
                        // Re-check busy after the blocking query so a turn starting concurrently
                        // neither gets a redundant wake nor consumes per-task cooldown.
                        if !self.is_busy() {
                            if let Some(ev) = self.select_event(&pending, Instant::now()) {
                                sink.push(ev);
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        eprintln!(
                            "[in-review-reconcile] query failed for {}: {err}",
                            self.principal
                        );
                    }
                    Err(err) => {
                        eprintln!(
                            "[in-review-reconcile] query join failed for {}: {err}",
                            self.principal
                        );
                    }
                }
            }
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(interval) => {}
            }
        }
    }
}

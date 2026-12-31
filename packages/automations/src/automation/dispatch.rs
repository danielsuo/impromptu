//! Push-based automation trigger matching, deterministic pre-gates, `when`/`do` execution,
//! fenced Store `Lease` dedup, and background daemon loops (`specs/automations.md` §§3.2–4).

use super::callable::{
    debit_usage, effective_deadline_duration, narrow_allowed_tools, tighten_budget,
    validate_output_value, when_verdict_schema, BudgetUsage, CallContext, CallError,
    CallErrorCode, CallResult, CallStatus, CallTraceEntry, Callable, CallableDispatchRequest,
    CallableDispatcher, RunBudgetLedger, WhenDecision, WhenVerdict,
};
use super::store::{
    store_commit_automation_run, store_fire_window_stats, store_get_automation,
    store_list_all_active_automations, CommitRunRequest, PostRunRuleTransition,
};
use super::types::{
    automation_node_id, new_run_id, parse_automation_node_id, Automation, AutomationListItem,
    AutomationRun, AutomationSource, AutomationSourceKind,
};
use super::{
    AutomationError, AUTOMATION_ID_PREFIX, AUTOMATION_KIND, AUTOMATION_RUN_EDGE_KIND,
    AUTOMATION_RUN_ID_PREFIX, AUTOMATION_RUN_KIND, MAX_ORIGIN_CHAIN_LEN, ONE_HOUR_MS,
};
use crate::schedule::{resolve_tz, CronExpr};
use crate::trigger::{normalize_tenant_id, DEFAULT_TENANT_ID};
use crate::{epoch_now_ms, CronRuntime, CronSlotLease};
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::state::{
    redact_uri_passwords_in_text, sha256_hex_json, Caller, StoreBackend, StoreBackendExt,
    StoreEvent, StoreEventKind, StoreProfile,
};
use impromptu_core::tool::glob_match;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex as AsyncMutex, Notify};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const EVENT_CATCHUP_BATCH: usize = 256;
const MAX_CATCHUP_PAGES: usize = 8;
const STORE_RECONCILE_POLL_MS: u64 = 1_000;
const LEASE_RELEASE_TIMEOUT_MS: u64 = 500;
const GIT_COMMIT_EVENT_KINDS: &[&str] = &["git.commit", "git_commit", "github.push"];
const MAX_PER_NODE_LOCKS: usize = 2_048;
const MAX_QUEUED_AUTOMATION_SIGNALS: usize = 1_024;

pub(crate) type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// In-memory automation runtime state embedded inside [`CronRuntime`].
#[derive(Clone)]
pub(crate) struct AutomationRuntimeState {
    pub dispatcher: Arc<StdMutex<Option<Arc<dyn CallableDispatcher>>>>,
    pub peer_dispatcher: Arc<StdMutex<Option<Arc<dyn CallableDispatcher>>>>,
    pub tool_ceiling: Arc<StdMutex<Option<BTreeSet<String>>>>,
    pub clock: Arc<StdMutex<Option<ClockFn>>>,
    pub ledger: Arc<StdMutex<RunBudgetLedger>>,
    pub automations: Arc<StdMutex<BTreeMap<String, AutomationListItem>>>,
    pub epoch: Arc<AtomicU64>,
    pub notify: Arc<Notify>,
    pub store_notify: Arc<Notify>,
    pub signal_tx: mpsc::Sender<AutomationSignal>,
    pub signal_rx: Arc<StdMutex<Option<mpsc::Receiver<AutomationSignal>>>>,
    locks: Arc<StdMutex<BTreeMap<String, Arc<AsyncMutex<()>>>>>,
}

impl Default for AutomationRuntimeState {
    fn default() -> Self {
        let (signal_tx, signal_rx) = mpsc::channel(MAX_QUEUED_AUTOMATION_SIGNALS);
        Self {
            dispatcher: Arc::new(StdMutex::new(None)),
            peer_dispatcher: Arc::new(StdMutex::new(None)),
            tool_ceiling: Arc::new(StdMutex::new(None)),
            clock: Arc::new(StdMutex::new(None)),
            ledger: Arc::new(StdMutex::new(RunBudgetLedger::default())),
            automations: Arc::new(StdMutex::new(BTreeMap::new())),
            epoch: Arc::new(AtomicU64::new(0)),
            notify: Arc::new(Notify::new()),
            store_notify: Arc::new(Notify::new()),
            signal_tx,
            signal_rx: Arc::new(StdMutex::new(Some(signal_rx))),
            locks: Arc::new(StdMutex::new(BTreeMap::new())),
        }
    }
}

impl AutomationRuntimeState {
    pub fn effective_dispatcher(&self) -> Option<Arc<dyn CallableDispatcher>> {
        if let Some(d) = lock_or_recover(&self.dispatcher).clone() {
            return Some(d);
        }
        lock_or_recover(&self.peer_dispatcher).clone()
    }

    pub fn now_ms(&self, store: Option<&dyn StoreBackend>) -> i64 {
        if let Some(clk) = lock_or_recover(&self.clock).clone() {
            return clk();
        }
        if let Some(s) = store {
            return s.now_ms();
        }
        i64::try_from(epoch_now_ms()).unwrap_or(i64::MAX)
    }

    pub fn ledger(&self) -> RunBudgetLedger {
        lock_or_recover(&self.ledger).clone()
    }

    pub fn tool_ceiling(&self) -> Option<BTreeSet<String>> {
        lock_or_recover(&self.tool_ceiling).clone()
    }

    pub fn node_lock(&self, node_id: &str) -> Arc<AsyncMutex<()>> {
        let mut map = lock_or_recover(&self.locks);
        if let Some(existing) = map.get(node_id) {
            return Arc::clone(existing);
        }
        if map.len() >= MAX_PER_NODE_LOCKS {
            map.retain(|_, m| Arc::strong_count(m) > 1);
        }
        let lock = Arc::new(AsyncMutex::new(()));
        map.insert(node_id.to_string(), Arc::clone(&lock));
        lock
    }

    pub fn clear_for_store_swap(&self) {
        let mut map = lock_or_recover(&self.automations);
        map.clear();
        self.epoch.fetch_add(1, Ordering::Release);
    }

    pub fn upsert_cached(&self, item: AutomationListItem) {
        {
            let mut map = lock_or_recover(&self.automations);
            map.insert(item.node_id.clone(), item);
            self.epoch.fetch_add(1, Ordering::Release);
        }
        self.notify.notify_waiters();
    }

    pub fn remove_cached(&self, node_id: &str) {
        {
            let mut map = lock_or_recover(&self.automations);
            map.remove(node_id);
            self.epoch.fetch_add(1, Ordering::Release);
        }
        self.notify.notify_waiters();
    }

    pub fn snapshot(&self) -> Vec<AutomationListItem> {
        lock_or_recover(&self.automations)
            .values()
            .cloned()
            .collect()
    }
}

/// Authenticated inbound webhook signal (untrusted `payload` stays strictly nested).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebhookSignal {
    pub tenant_id: Option<String>,
    pub target_node_id: Option<String>,
    pub provider: String,
    pub event: Option<String>,
    pub delivery_id: Option<String>,
    pub payload: Value,
    pub origin_automation_id: Option<String>,
    pub origin_chain: Vec<String>,
}

/// Inbound git commit / push signal (raw `payload` stays strictly nested).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitCommitSignal {
    pub tenant_id: Option<String>,
    pub target_node_id: Option<String>,
    pub repo: String,
    pub branch: Option<String>,
    pub sha: Option<String>,
    pub paths: Vec<String>,
    pub payload: Value,
    pub origin_automation_id: Option<String>,
    pub origin_chain: Vec<String>,
}

/// Push signal routed into the automation daemon (e.g. from `cron/signal_ingest`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AutomationSignal {
    Webhook(WebhookSignal),
    GitCommit(GitCommitSignal),
}

/// Deterministic zero-token reason an automation dispatch was skipped without running `when`/`do`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateReason {
    Disabled,
    SourceMismatch,
    SelfRun,
    OriginChainLimit,
    Backoff { next_check_at_ms: i64 },
    Cooldown { retry_at_ms: i64 },
    RateLimited,
    Duplicate { dedup_key: String },
    LeaseHeld,
    InvokerUnavailable,
}

/// Result of attempting to dispatch a single automation trigger.
#[derive(Debug, Clone, PartialEq)]
pub enum DispatchOutcome {
    Executed(Box<AutomationRun>),
    Gated(GateReason),
}

impl DispatchOutcome {
    pub fn into_run(self) -> Option<AutomationRun> {
        match self {
            Self::Executed(run) => Some(*run),
            Self::Gated(_) => None,
        }
    }
}

/// Caller-derived bounds attached when `automation.run_now` is invoked from a nested `Callable`
/// carrying a trusted `call_context`.
#[derive(Debug, Clone)]
pub(crate) struct CallerScope {
    pub max_remaining_depth: u32,
    pub tool_ceiling: BTreeSet<String>,
    pub max_timeout_s: u64,
}

pub(crate) struct TriggerEnvelope {
    pub tenant_id: String,
    pub automation_id: String,
    pub source_kind: AutomationSourceKind,
    pub payload: Value,
    pub slot_key: Option<(String, u64)>,
    pub origin_automation_id: Option<String>,
    pub origin_chain: Vec<String>,
    pub is_manual: bool,
    pub from_turn: bool,
    pub skip_when: bool,
    pub suppress_self_run_record: bool,
    pub now_override_ms: Option<i64>,
    pub caller_scope: Option<CallerScope>,
}

impl TriggerEnvelope {
    /// True when a live agent turn invokes `automation.run_now` on a `conversation` rule.
    fn is_conversation_turn_trigger(&self, automation: &Automation) -> bool {
        self.is_manual
            && self.from_turn
            && automation.source.kind() == AutomationSourceKind::Conversation
    }

    /// True when pre-gate guardrails (`enabled`, backoff, rate limit, cooldown, dedup) apply.
    fn enforces_pre_gates(&self, automation: &Automation) -> bool {
        !self.is_manual || self.is_conversation_turn_trigger(automation)
    }

    /// Source kind recorded on the resulting `AutomationRun` audit node.
    fn effective_source_kind(&self, automation: &Automation) -> AutomationSourceKind {
        if self.is_conversation_turn_trigger(automation) {
            AutomationSourceKind::Conversation
        } else {
            self.source_kind
        }
    }
}

fn event_target_node_id(ev: &StoreEvent) -> &str {
    let trimmed = ev.target.trim();
    trimmed.strip_prefix("node:").unwrap_or(trimmed)
}

/// Returns `true` when `ev` mutates an `automation` node and should trigger reconciliation.
pub fn is_automation_store_event(ev: &StoreEvent) -> bool {
    match StoreEventKind::parse(&ev.kind) {
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            let target_id = event_target_node_id(ev);
            ev.payload
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(AUTOMATION_KIND)))
                || target_id.starts_with(AUTOMATION_ID_PREFIX)
                || ev
                    .payload
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with(AUTOMATION_ID_PREFIX))
        }
        Some(StoreEventKind::NodeDeleted) => {
            let target_id = event_target_node_id(ev);
            target_id.starts_with(AUTOMATION_ID_PREFIX)
                || ev
                    .payload
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with(AUTOMATION_ID_PREFIX))
        }
        _ => false,
    }
}

/// Returns `true` for daemon-owned execution bookkeeping writes (`lease:cron:*` nodes,
/// `automation_run:*` nodes, and `automation.run` edges) that must never re-trigger `store_event`
/// automations (preventing unbounded `when` loops on `node.put`, `node.tags_added`, or `edge.put`).
fn is_internal_automation_bookkeeping_event(ev: &StoreEvent) -> bool {
    let target_id = event_target_node_id(ev);
    match StoreEventKind::parse(&ev.kind) {
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved
            | StoreEventKind::NodeDeleted,
        ) => {
            target_id.starts_with(AUTOMATION_RUN_ID_PREFIX)
                || target_id.starts_with("lease:cron:")
                || ev
                    .payload
                    .get("tags")
                    .and_then(Value::as_array)
                    .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(AUTOMATION_RUN_KIND)))
        }
        Some(StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted) => {
            target_id.starts_with(AUTOMATION_RUN_ID_PREFIX)
                || ev.payload.get("kind").and_then(Value::as_str) == Some(AUTOMATION_RUN_EDGE_KIND)
                || ev
                    .payload
                    .get("dst")
                    .and_then(Value::as_str)
                    .is_some_and(|dst| {
                        let t = dst.trim();
                        t.strip_prefix("node:")
                            .unwrap_or(t)
                            .starts_with(AUTOMATION_RUN_ID_PREFIX)
                    })
        }
        _ => false,
    }
}

fn is_internal_automation_node_event(ev: &StoreEvent) -> bool {
    if !matches!(
        StoreEventKind::parse(&ev.kind),
        Some(
            StoreEventKind::NodePut
                | StoreEventKind::NodeTagsAdded
                | StoreEventKind::NodeTagsRemoved
                | StoreEventKind::NodeDeleted
        )
    ) {
        return false;
    }
    let target_id = event_target_node_id(ev);
    target_id.starts_with(AUTOMATION_ID_PREFIX)
        || target_id.starts_with(AUTOMATION_RUN_ID_PREFIX)
        || target_id.starts_with("lease:cron:")
        || ev.payload.get("tags").and_then(Value::as_array).is_some_and(|ts| {
            ts.iter().any(|t| {
                matches!(
                    t.as_str(),
                    Some(AUTOMATION_KIND) | Some(AUTOMATION_RUN_KIND)
                )
            })
        })
}

fn extract_event_origin(ev: &StoreEvent) -> (Option<String>, Vec<String>) {
    let mut origin = ev
        .payload
        .get("origin_automation_id")
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)));
    if origin.is_none() && is_internal_automation_node_event(ev) {
        origin = ev
            .payload
            .pointer("/body/automation_id")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .or_else(|| {
                let target = event_target_node_id(ev);
                parse_automation_node_id(target).map(|(_, id)| id)
            })
            .or_else(|| {
                let target = event_target_node_id(ev);
                let rest = target.strip_prefix(AUTOMATION_RUN_ID_PREFIX)?;
                let (auto_id, _) = rest.rsplit_once(':')?;
                opt_trimmed(Some(auto_id))
            });
    }
    let chain = ev
        .payload
        .get("origin_chain")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(|s| opt_trimmed(Some(s)))
                .take(MAX_ORIGIN_CHAIN_LEN + 1)
                .collect()
        })
        .unwrap_or_default();
    (origin, chain)
}

fn normalize_branch(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("refs/heads/").unwrap_or(t)
}

fn extract_git_paths(payload: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["paths", "files"] {
        if let Some(arr) = payload.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(s.to_string());
                }
            }
        }
    }
    if out.is_empty() {
        if let Some(s) = payload
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(s.to_string());
        }
    }
    out
}

/// Returns `true` when a `git_commit` source matches `(repo, branch, paths)`.
pub fn matches_git_commit(
    source: &AutomationSource,
    repo: &str,
    branch: Option<&str>,
    paths: &[String],
) -> bool {
    let AutomationSource::GitCommit {
        repo: want_repo,
        branch: want_branch,
        path_glob,
    } = source
    else {
        return false;
    };
    if repo.trim() != want_repo {
        return false;
    }
    if let Some(wb) = want_branch {
        let Some(got) = branch else {
            return false;
        };
        if normalize_branch(got) != normalize_branch(wb) {
            return false;
        }
    }
    if let Some(pattern) = path_glob {
        if !paths.iter().any(|p| glob_match(pattern, p)) {
            return false;
        }
    }
    true
}

/// Returns `true` when a `webhook` source matches `(provider, event)`.
pub fn matches_webhook(source: &AutomationSource, provider: &str, event: Option<&str>) -> bool {
    let AutomationSource::Webhook {
        provider: want_provider,
        event: want_event,
    } = source
    else {
        return false;
    };
    if provider.trim() != want_provider {
        return false;
    }
    if let Some(we) = want_event {
        return event.map(str::trim) == Some(we.as_str());
    }
    true
}

/// Returns `true` when a `store_event` or `git_commit` source matches `ev`.
pub fn matches_store_event(source: &AutomationSource, ev: &StoreEvent) -> bool {
    match source {
        AutomationSource::StoreEvent {
            event_kind,
            channel,
            topic,
        } => {
            if ev.kind != *event_kind {
                return false;
            }
            if let Some(want_ch) = channel {
                let got_ch = ev
                    .payload
                    .get("channel")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .or_else(|| ev.target.trim().strip_prefix("channel:"));
                if got_ch != Some(want_ch.as_str()) {
                    return false;
                }
            }
            if let Some(want_topic) = topic {
                let got_topic = ev
                    .payload
                    .get("topic")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .or_else(|| ev.target.trim().strip_prefix("topic:"));
                if got_topic != Some(want_topic.as_str()) {
                    return false;
                }
            }
            true
        }
        AutomationSource::GitCommit { .. } => {
            if !GIT_COMMIT_EVENT_KINDS.contains(&ev.kind.as_str()) {
                return false;
            }
            let Some(repo) = ev
                .payload
                .get("repo")
                .or_else(|| ev.payload.get("repository"))
                .and_then(Value::as_str)
            else {
                return false;
            };
            let branch = ev
                .payload
                .get("branch")
                .or_else(|| ev.payload.get("ref"))
                .and_then(Value::as_str);
            let paths = extract_git_paths(&ev.payload);
            matches_git_commit(source, repo, branch, &paths)
        }
        AutomationSource::Cron { .. }
        | AutomationSource::Webhook { .. }
        | AutomationSource::Conversation { .. }
        | AutomationSource::Manual => false,
    }
}

fn lookup_field<'a>(payload: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        return payload.pointer(trimmed);
    }
    let mut cur = payload;
    for seg in trimmed.split('.') {
        if seg.is_empty() {
            return None;
        }
        cur = cur.get(seg)?;
    }
    Some(cur)
}

fn value_to_key_part(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        other => Some(other.to_string()),
    }
}

/// Resolves `guardrails.dedup_key` (JSON pointer `/a/b`, dotted path `a.b`, or `{a.b}` template)
/// against `payload`. Returns `None` when any referenced field is missing, null, or blank.
pub fn resolve_automation_dedup_key(template: &str, payload: &Value) -> Option<String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('{') {
        return lookup_field(payload, trimmed).and_then(value_to_key_part);
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut rest = trimmed;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after.find('}')?;
        let key = &after[..close];
        let part = lookup_field(payload, key).and_then(value_to_key_part)?;
        out.push_str(&part);
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    (!out.trim().is_empty()).then_some(out)
}

/// Computes the next UTC epoch-ms wake and cron slot for an `AutomationSource::Cron`, honoring
/// `next_check_at_ms` adaptive backoff.
pub fn next_cron_wake_ms(
    expr: &CronExpr,
    tz: chrono_tz::Tz,
    now_ms: i64,
    next_check_at_ms: Option<i64>,
) -> Option<(i64, u64)> {
    let anchor_ms = match next_check_at_ms {
        Some(backoff) if backoff > now_ms => backoff.saturating_sub(1),
        _ => now_ms,
    };
    let anchor_secs = anchor_ms.div_euclid(1_000);
    let next_secs = expr.next_fire_after_in_tz(anchor_secs, tz, None)?;
    let fire_ms = next_secs.checked_mul(1_000)?;
    let wake_ms = match next_check_at_ms {
        Some(backoff) if backoff > fire_ms => backoff,
        _ => fire_ms,
    };
    let slot_ms = u64::try_from(wake_ms.max(0)).ok()?;
    Some((wake_ms, slot_ms))
}

/// Parses an inbound `cron/signal_ingest` request targeting an automation (`webhook` or
/// `git_commit`), keeping the raw `payload` strictly nested so untrusted fields cannot overwrite
/// envelope metadata or `origin_automation_id`.
pub(crate) fn parse_automation_signal_from_ingest(
    tenant_id: Option<&str>,
    target_node_id: Option<&str>,
    dedup_key: Option<&str>,
    raw_payload: Option<&Value>,
    expected_kind: Option<AutomationSourceKind>,
) -> Result<Option<AutomationSignal>, String> {
    let payload_val = raw_payload.cloned().unwrap_or_else(|| json!({}));
    let explicit_kind = payload_val
        .get("source_kind")
        .and_then(Value::as_str)
        .map(str::trim);
    let kind = match expected_kind {
        Some(k) => Some(k),
        None => match explicit_kind {
            Some("webhook") => Some(AutomationSourceKind::Webhook),
            Some("git_commit") => Some(AutomationSourceKind::GitCommit),
            _ => None,
        },
    };
    let Some(kind) = kind else {
        return Ok(None);
    };
    let tenant = Some(normalize_tenant_id(tenant_id)?);
    let target = target_node_id.map(str::to_string);
    match kind {
        AutomationSourceKind::Webhook => {
            let provider = payload_val
                .get("provider")
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
                .ok_or_else(|| "webhook signal payload requires non-empty `provider`".to_string())?;
            let event = payload_val
                .get("event")
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)));
            let delivery_id = payload_val
                .get("delivery_id")
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
                .or_else(|| opt_trimmed(dedup_key));
            Ok(Some(AutomationSignal::Webhook(WebhookSignal {
                tenant_id: tenant,
                target_node_id: target,
                provider,
                event,
                delivery_id,
                payload: payload_val,
                origin_automation_id: None,
                origin_chain: Vec::new(),
            })))
        }
        AutomationSourceKind::GitCommit => {
            let repo = payload_val
                .get("repo")
                .or_else(|| payload_val.get("repository"))
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
                .ok_or_else(|| {
                    "git_commit signal payload requires non-empty `repo`".to_string()
                })?;
            let branch = payload_val
                .get("branch")
                .or_else(|| payload_val.get("ref"))
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)));
            let sha = payload_val
                .get("sha")
                .or_else(|| payload_val.get("commit"))
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
                .or_else(|| opt_trimmed(dedup_key));
            let paths = extract_git_paths(&payload_val);
            Ok(Some(AutomationSignal::GitCommit(GitCommitSignal {
                tenant_id: tenant,
                target_node_id: target,
                repo,
                branch,
                sha,
                paths,
                payload: payload_val,
                origin_automation_id: None,
                origin_chain: Vec::new(),
            })))
        }
        other => Err(format!(
            "cron/signal_ingest only supports webhook or git_commit automations (got '{}')",
            other.as_str()
        )),
    }
}

async fn run_blocking<T, F>(f: F) -> Result<T, AutomationError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AutomationError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AutomationError::Internal(format!("cron worker join: {e}")))?
}

async fn release_leases_best_effort(
    rt: &CronRuntime,
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    leases: Vec<CronSlotLease>,
) {
    if leases.is_empty() {
        return;
    }
    let rt_c = rt.clone();
    let store_c = Arc::clone(store);
    let caller_c = caller.clone();
    let task = tokio::task::spawn_blocking(move || {
        for lease in &leases {
            let _ = rt_c.release_slot_lease_on(store_c.as_ref(), &caller_c, lease);
        }
    });
    let _ = tokio::time::timeout(Duration::from_millis(LEASE_RELEASE_TIMEOUT_MS), task).await;
}

async fn complete_leases_best_effort(
    rt: &CronRuntime,
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    leases: Vec<CronSlotLease>,
) {
    if leases.is_empty() {
        return;
    }
    let rt_c = rt.clone();
    let store_c = Arc::clone(store);
    let caller_c = caller.clone();
    let task = tokio::task::spawn_blocking(move || {
        for lease in &leases {
            let _ = rt_c.complete_slot_lease_on(store_c.as_ref(), &caller_c, lease);
        }
    });
    let _ = tokio::time::timeout(Duration::from_millis(LEASE_RELEASE_TIMEOUT_MS), task).await;
}

struct PhaseExecArgs<'a> {
    dispatcher: &'a Arc<dyn CallableDispatcher>,
    run_id: &'a str,
    callable: Callable,
    context: CallContext,
    ledger: &'a RunBudgetLedger,
    origin_chain: &'a [String],
    now_ms: i64,
    cancel: &'a CancellationToken,
}

async fn invoke_phase_bounded(args: PhaseExecArgs<'_>) -> Result<CallResult, CallError> {
    let timeout =
        effective_deadline_duration(args.context.timeout_s, args.context.budget.as_ref(), args.now_ms)?;
    let schema = args.callable.output_schema().cloned();
    let budget = args.context.budget;
    let child_cancel = args.cancel.child_token();
    let _drop_guard = child_cancel.clone().drop_guard();
    let req = CallableDispatchRequest {
        run_id: args.run_id.to_string(),
        callable: args.callable,
        context: args.context,
        ledger: args.ledger.clone(),
        origin_chain: args.origin_chain.to_vec(),
    };
    let res = tokio::select! {
        biased;
        _ = args.cancel.cancelled() => {
            return Err(CallError::new(CallErrorCode::Cancelled, "automation phase cancelled"));
        }
        _ = tokio::time::sleep(timeout) => {
            return Err(CallError::new(
                CallErrorCode::Timeout,
                format!("automation phase exceeded timeout ({} ms)", timeout.as_millis()),
            ));
        }
        out = args.dispatcher.dispatch(req, child_cancel) => out?,
    };
    res.usage.validate()?;
    if let Some(ref b) = budget {
        debit_usage(b, &res.usage)?;
    }
    if res.status != CallStatus::Succeeded {
        let code = match res.status {
            CallStatus::TimedOut => CallErrorCode::Timeout,
            CallStatus::Cancelled => CallErrorCode::Cancelled,
            _ => CallErrorCode::ExecutionFailed,
        };
        return Err(CallError::new(
            code,
            format!("callable finished with status '{}'", res.status.as_str()),
        ));
    }
    if let Some(ref s) = schema {
        validate_output_value(s, &res.output)?;
    }
    Ok(res)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn build_error_trace(
    run_id: &str,
    ctx: &CallContext,
    callable: &Callable,
    err: &CallError,
    duration_ms: u64,
) -> CallTraceEntry {
    CallTraceEntry {
        run_id: format!("{run_id}-err"),
        parent_run_id: ctx.parent_run_id.clone(),
        trace_id: ctx.trace_id.clone(),
        origin_automation_id: ctx.origin_automation_id.clone(),
        kind: callable.kind(),
        remaining_depth: ctx.remaining_depth,
        status: err.code.to_status(),
        duration_ms,
        error_code: Some(err.code),
        children: Vec::new(),
    }
}

struct PreGateReady {
    automation: Automation,
    resolved_dedup: Option<String>,
    leases: Vec<CronSlotLease>,
    now_ms: i64,
}

enum PreGateResult {
    Ready(Box<PreGateReady>),
    SelfRun {
        now_ms: i64,
        source_kind: AutomationSourceKind,
    },
    Gated(GateReason),
}

fn run_pre_gate_blocking(
    rt: &CronRuntime,
    store: &dyn StoreBackend,
    caller: &Caller,
    env: &TriggerEnvelope,
    dispatcher: Option<&dyn CallableDispatcher>,
) -> Result<PreGateResult, AutomationError> {
    let Some((automation, _)) =
        store_get_automation(store, Some(&env.tenant_id), &env.automation_id)?
    else {
        return Err(AutomationError::NotFound(format!(
            "automation '{}' not found",
            env.automation_id
        )));
    };
    let now_ms = env
        .now_override_ms
        .unwrap_or_else(|| rt.automation.now_ms(Some(store)));

    if !env.is_manual && automation.source.kind() != env.source_kind {
        return Ok(PreGateResult::Gated(GateReason::SourceMismatch));
    }
    let enforce_gates = env.enforces_pre_gates(&automation);
    if enforce_gates && !automation.enabled {
        return Ok(PreGateResult::Gated(GateReason::Disabled));
    }

    let is_self = env.origin_automation_id.as_deref() == Some(automation.id.as_str())
        || env.origin_chain.iter().any(|id| id == &automation.id);
    if automation.guardrails.ignore_self_runs && is_self {
        if env.suppress_self_run_record {
            return Ok(PreGateResult::Gated(GateReason::SelfRun));
        }
        return Ok(PreGateResult::SelfRun {
            now_ms,
            source_kind: env.effective_source_kind(&automation),
        });
    }

    if env.origin_chain.len() >= MAX_ORIGIN_CHAIN_LEN {
        return Ok(PreGateResult::Gated(GateReason::OriginChainLimit));
    }

    if let Some(ref scope) = env.caller_scope {
        narrow_allowed_tools(&scope.tool_ceiling, &automation.allowed_tools)
            .map_err(AutomationError::CapabilityEscalation)?;
    }

    if enforce_gates {
        if let Some(next_ms) = automation.next_check_at_ms {
            if now_ms < next_ms {
                return Ok(PreGateResult::Gated(GateReason::Backoff {
                    next_check_at_ms: next_ms,
                }));
            }
        }
        if automation.guardrails.max_fires_per_hour == 0 {
            return Ok(PreGateResult::Gated(GateReason::RateLimited));
        }
        let auto_node_id = automation_node_id(&env.tenant_id, &automation.id);
        let stats = store_fire_window_stats(
            store,
            &auto_node_id,
            &automation.id,
            now_ms,
            ONE_HOUR_MS,
        )?;
        if stats.fires_in_window >= automation.guardrails.max_fires_per_hour {
            return Ok(PreGateResult::Gated(GateReason::RateLimited));
        }
        if automation.guardrails.cooldown_s > 0 {
            if let Some(last_ms) = stats.latest_fire_ms {
                let cd_ms = i64::try_from(automation.guardrails.cooldown_s)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(1_000);
                let retry_at_ms = last_ms.saturating_add(cd_ms);
                if now_ms < retry_at_ms {
                    return Ok(PreGateResult::Gated(GateReason::Cooldown { retry_at_ms }));
                }
            }
        }
    }

    let Some(disp) = dispatcher else {
        if env.is_manual {
            return Err(AutomationError::InvokerUnavailable(
                "no CallableDispatcher configured for automation execution (attach a host dispatcher or grant 'tools.invoke')".into(),
            ));
        }
        return Ok(PreGateResult::Gated(GateReason::InvokerUnavailable));
    };
    if !env.is_manual {
        let when_ready = env.skip_when || disp.can_dispatch_callable(&automation.when);
        let do_ready = disp.can_dispatch_callable(&automation.action);
        if !when_ready || !do_ready {
            return Ok(PreGateResult::Gated(GateReason::InvokerUnavailable));
        }
    }

    let resolved_dedup = automation
        .guardrails
        .dedup_key
        .as_deref()
        .and_then(|tpl| resolve_automation_dedup_key(tpl, &env.payload));

    let mut leases = Vec::new();
    let auto_node_id = automation_node_id(&env.tenant_id, &automation.id);
    if enforce_gates {
        if let Some(ref dk) = resolved_dedup {
            let digest = sha256_hex_json(&json!([auto_node_id, dk]));
            let lease_key = format!("auto_dedup:{digest}");
            match rt
                .claim_slot_lease_on(store, caller, &lease_key, 0)
                .map_err(AutomationError::from_store_msg)?
            {
                Some(lease) => leases.push(lease),
                None => {
                    return Ok(PreGateResult::Gated(GateReason::Duplicate {
                        dedup_key: dk.clone(),
                    }));
                }
            }
        }
        if let Some((ref key, slot_ms)) = env.slot_key {
            match rt
                .claim_slot_lease_on(store, caller, key, slot_ms)
                .map_err(AutomationError::from_store_msg)
            {
                Ok(Some(lease)) => leases.push(lease),
                Ok(None) => {
                    for held in &leases {
                        let _ = rt.release_slot_lease_on(store, caller, held);
                    }
                    return Ok(PreGateResult::Gated(GateReason::LeaseHeld));
                }
                Err(err) => {
                    for held in &leases {
                        let _ = rt.release_slot_lease_on(store, caller, held);
                    }
                    return Err(err);
                }
            }
        }
    }

    Ok(PreGateResult::Ready(Box::new(PreGateReady {
        automation,
        resolved_dedup,
        leases,
        now_ms,
    })))
}

struct EvalOutcome {
    run: AutomationRun,
    transition: PostRunRuleTransition,
}

struct EvalContext<'a> {
    dispatcher: &'a Arc<dyn CallableDispatcher>,
    ledger: &'a RunBudgetLedger,
    tool_ceiling: Option<&'a BTreeSet<String>>,
    automation: &'a Automation,
    env: &'a TriggerEnvelope,
    resolved_dedup: Option<String>,
    origin_chain: &'a [String],
    started_at_ms: i64,
    cancel: &'a CancellationToken,
}

async fn evaluate_when_and_do(ec: EvalContext<'_>) -> EvalOutcome {
    let wall_start = Instant::now();
    let run_id = new_run_id();
    let trace_id = run_id.clone();
    let automation = ec.automation;

    let run_source_kind = ec.env.effective_source_kind(automation);
    let (remaining_depth, timeout_s) = match ec.env.caller_scope {
        Some(ref scope) => (
            automation.guardrails.max_depth.min(scope.max_remaining_depth),
            automation.timeout_s.min(scope.max_timeout_s),
        ),
        None => (automation.guardrails.max_depth, automation.timeout_s),
    };
    let budget = automation.budget.map(|mut b| {
        if ec.env.caller_scope.is_some() {
            b.max_depth = b.max_depth.min(i64::from(remaining_depth));
        }
        b
    });
    let mut base_ctx = CallContext {
        remaining_depth,
        trace_id: trace_id.clone(),
        parent_run_id: Some(run_id.clone()),
        origin_automation_id: Some(automation.id.clone()),
        allowed_tools: automation.allowed_tools.clone(),
        timeout_s,
        budget,
    };
    if let Some(ceiling) = ec.tool_ceiling {
        base_ctx = base_ctx.intersect_tools(ceiling);
    }
    if let Some(b) = base_ctx.budget {
        let _ = ec.ledger.seed_run(&trace_id, &run_id, b);
    }

    let mut evidence_blobs = Vec::new();
    let mut children = Vec::new();
    let mut total_usage = BudgetUsage::default();
    let mut when_verdict: Option<WhenVerdict> = None;
    let mut when_result: Option<CallResult> = None;

    let finish_ts = |start: Instant| -> (i64, u64) {
        let dur = elapsed_ms(start);
        let fin = ec
            .started_at_ms
            .saturating_add(i64::try_from(dur).unwrap_or(i64::MAX));
        (fin, dur)
    };

    let (do_reason, do_args) = if ec.env.is_manual && ec.env.skip_when {
        let reason = if ec.env.is_conversation_turn_trigger(automation) {
            "conversation run_now (skip_when)"
        } else {
            "manual run_now (skip_when)"
        };
        (reason.to_string(), json!({}))
    } else {
        let mut when_callable = automation.when.clone();
        let when_input = match when_callable.input() {
            None => ec.env.payload.clone(),
            Some(extra) => json!({ "event": ec.env.payload, "input": extra }),
        };
        when_callable.set_input(when_input);
        if let Callable::Agent(ref mut spec) = when_callable {
            if spec.output_schema.is_none() {
                spec.output_schema = Some(when_verdict_schema());
            }
        }
        let when_start = Instant::now();
        let when_step = match base_ctx.narrow_for_root(&when_callable) {
            Ok(when_ctx) => {
                let depth = when_ctx.remaining_depth;
                invoke_phase_bounded(PhaseExecArgs {
                    dispatcher: ec.dispatcher,
                    run_id: &run_id,
                    callable: when_callable.clone(),
                    context: when_ctx,
                    ledger: ec.ledger,
                    origin_chain: ec.origin_chain,
                    now_ms: ec.started_at_ms,
                    cancel: ec.cancel,
                })
                .await
                .map(|r| (r, depth))
            }
            Err(e) => Err(e),
        };

        let (w_res, w_depth) = match when_step {
            Ok(pair) => pair,
            Err(err) => {
                children.push(build_error_trace(
                    &run_id,
                    &base_ctx,
                    &when_callable,
                    &err,
                    elapsed_ms(when_start),
                ));
                let status = err.code.to_status();
                let transition = if status == CallStatus::Cancelled {
                    PostRunRuleTransition::None
                } else {
                    PostRunRuleTransition::Failed
                };
                let (finished_at_ms, duration_ms) = finish_ts(wall_start);
                ec.ledger.release_run(&trace_id, &run_id);
                return EvalOutcome {
                    run: AutomationRun {
                        run_id,
                        automation_id: automation.id.clone(),
                        trace_id,
                        source_kind: run_source_kind,
                        trigger_payload: ec.env.payload.clone(),
                        dedup_key: ec.resolved_dedup,
                        started_at_ms: ec.started_at_ms,
                        finished_at_ms,
                        duration_ms,
                        when_decision: WhenDecision::Skipped,
                        when_verdict: None,
                        when_result: None,
                        when_error: Some(err),
                        do_status: status,
                        do_output: None,
                        do_error: None,
                        evidence_blobs,
                        usage: total_usage,
                        children,
                        disabled_after_run: false,
                    },
                    transition,
                };
            }
        };

        total_usage = total_usage.saturating_add(&w_res.usage);
        evidence_blobs.extend(w_res.evidence_blobs.iter().cloned());
        children.push(w_res.to_trace_entry(w_depth));

        let verdict = match WhenVerdict::parse_value(&w_res.output) {
            Ok(v) => v,
            Err(err) => {
                let (finished_at_ms, duration_ms) = finish_ts(wall_start);
                ec.ledger.release_run(&trace_id, &run_id);
                return EvalOutcome {
                    run: AutomationRun {
                        run_id,
                        automation_id: automation.id.clone(),
                        trace_id,
                        source_kind: run_source_kind,
                        trigger_payload: ec.env.payload.clone(),
                        dedup_key: ec.resolved_dedup,
                        started_at_ms: ec.started_at_ms,
                        finished_at_ms,
                        duration_ms,
                        when_decision: WhenDecision::Skipped,
                        when_verdict: None,
                        when_result: Some(w_res),
                        when_error: Some(err),
                        do_status: CallStatus::Failed,
                        do_output: None,
                        do_error: None,
                        evidence_blobs,
                        usage: total_usage,
                        children,
                        disabled_after_run: false,
                    },
                    transition: PostRunRuleTransition::Failed,
                };
            }
        };

        if !verdict.fire {
            let (finished_at_ms, duration_ms) = finish_ts(wall_start);
            let next_check_at_ms = match verdict.next_check_after_s {
                Some(secs) => Some(finished_at_ms.saturating_add(
                    i64::try_from(secs)
                        .unwrap_or(i64::MAX)
                        .saturating_mul(1_000),
                )),
                None if !ec.env.enforces_pre_gates(automation) => automation.next_check_at_ms,
                None => None,
            };
            ec.ledger.release_run(&trace_id, &run_id);
            return EvalOutcome {
                run: AutomationRun {
                    run_id,
                    automation_id: automation.id.clone(),
                    trace_id,
                    source_kind: run_source_kind,
                    trigger_payload: ec.env.payload.clone(),
                    dedup_key: ec.resolved_dedup,
                    started_at_ms: ec.started_at_ms,
                    finished_at_ms,
                    duration_ms,
                    when_decision: WhenDecision::Skipped,
                    when_verdict: Some(verdict),
                    when_result: Some(w_res),
                    when_error: None,
                    do_status: CallStatus::Skipped,
                    do_output: None,
                    do_error: None,
                    evidence_blobs,
                    usage: total_usage,
                    children,
                    disabled_after_run: false,
                },
                transition: PostRunRuleTransition::Skipped { next_check_at_ms },
            };
        }

        // Debit `when`'s observed usage and clamp against any sibling reservations tracked in the
        // shared per-run ledger so `do` cannot double-spend `when`'s budget.
        if let Some(ref root_budget) = base_ctx.budget {
            match debit_usage(root_budget, &w_res.usage) {
                Ok(mut rem) => {
                    if let Some(ledger_rem) = ec.ledger.remaining(&trace_id, &run_id) {
                        rem = tighten_budget(&rem, &ledger_rem);
                    }
                    let _ = ec.ledger.seed_run(&trace_id, &run_id, rem);
                    base_ctx.budget = Some(rem);
                }
                Err(err) => {
                    let (finished_at_ms, duration_ms) = finish_ts(wall_start);
                    ec.ledger.release_run(&trace_id, &run_id);
                    return EvalOutcome {
                        run: AutomationRun {
                            run_id,
                            automation_id: automation.id.clone(),
                            trace_id,
                            source_kind: run_source_kind,
                            trigger_payload: ec.env.payload.clone(),
                            dedup_key: ec.resolved_dedup,
                            started_at_ms: ec.started_at_ms,
                            finished_at_ms,
                            duration_ms,
                            when_decision: WhenDecision::Fired,
                            when_verdict: Some(verdict),
                            when_result: Some(w_res),
                            when_error: None,
                            do_status: CallStatus::Failed,
                            do_output: None,
                            do_error: Some(err),
                            evidence_blobs,
                            usage: total_usage,
                            children,
                            disabled_after_run: false,
                        },
                        transition: PostRunRuleTransition::Failed,
                    };
                }
            }
        }

        let reason = verdict.reason.clone();
        let args = Value::Object(verdict.args.clone().unwrap_or_default());
        when_verdict = Some(verdict);
        when_result = Some(w_res);
        (reason, args)
    };

    let mut do_callable = automation.action.clone();
    let do_input = match do_callable.input() {
        None => json!({
            "event": ec.env.payload,
            "reason": do_reason,
            "args": do_args,
        }),
        Some(extra) => json!({
            "event": ec.env.payload,
            "reason": do_reason,
            "args": do_args,
            "input": extra,
        }),
    };
    do_callable.set_input(do_input);

    let do_now_ms = ec
        .started_at_ms
        .saturating_add(i64::try_from(elapsed_ms(wall_start)).unwrap_or(i64::MAX));
    let do_start = Instant::now();
    let do_step = match base_ctx.narrow_for_root(&do_callable) {
        Ok(do_ctx) => {
            let depth = do_ctx.remaining_depth;
            invoke_phase_bounded(PhaseExecArgs {
                dispatcher: ec.dispatcher,
                run_id: &run_id,
                callable: do_callable.clone(),
                context: do_ctx,
                ledger: ec.ledger,
                origin_chain: ec.origin_chain,
                now_ms: do_now_ms,
                cancel: ec.cancel,
            })
            .await
            .map(|r| (r, depth))
        }
        Err(e) => Err(e),
    };

    let (do_status, do_output, do_error, transition) = match do_step {
        Ok((d_res, d_depth)) => {
            total_usage = total_usage.saturating_add(&d_res.usage);
            evidence_blobs.extend(d_res.evidence_blobs.iter().cloned());
            children.push(d_res.to_trace_entry(d_depth));
            (
                CallStatus::Succeeded,
                Some(d_res.output),
                None,
                PostRunRuleTransition::Succeeded,
            )
        }
        Err(err) => {
            children.push(build_error_trace(
                &run_id,
                &base_ctx,
                &do_callable,
                &err,
                elapsed_ms(do_start),
            ));
            let status = err.code.to_status();
            let transition = if status == CallStatus::Cancelled {
                PostRunRuleTransition::None
            } else {
                PostRunRuleTransition::Failed
            };
            (status, None, Some(err), transition)
        }
    };

    let (finished_at_ms, duration_ms) = finish_ts(wall_start);
    ec.ledger.release_run(&trace_id, &run_id);
    EvalOutcome {
        run: AutomationRun {
            run_id,
            automation_id: automation.id.clone(),
            trace_id,
            source_kind: run_source_kind,
            trigger_payload: ec.env.payload.clone(),
            dedup_key: ec.resolved_dedup,
            started_at_ms: ec.started_at_ms,
            finished_at_ms,
            duration_ms,
            when_decision: WhenDecision::Fired,
            when_verdict,
            when_result,
            when_error: None,
            do_status,
            do_output,
            do_error,
            evidence_blobs,
            usage: total_usage,
            children,
            disabled_after_run: false,
        },
        transition,
    }
}

fn commit_self_run_skip_blocking(
    store: &dyn StoreBackend,
    caller: &Caller,
    env: &TriggerEnvelope,
    source_kind: AutomationSourceKind,
    now_ms: i64,
    origin_chain: &[String],
) -> Result<AutomationRun, AutomationError> {
    let run_id = new_run_id();
    let run = AutomationRun {
        run_id: run_id.clone(),
        automation_id: env.automation_id.clone(),
        trace_id: run_id,
        source_kind,
        trigger_payload: env.payload.clone(),
        dedup_key: None,
        started_at_ms: now_ms,
        finished_at_ms: now_ms,
        duration_ms: 0,
        when_decision: WhenDecision::SkippedSelfRun,
        when_verdict: None,
        when_result: None,
        when_error: None,
        do_status: CallStatus::Skipped,
        do_output: None,
        do_error: None,
        evidence_blobs: Vec::new(),
        usage: BudgetUsage::default(),
        children: Vec::new(),
        disabled_after_run: false,
    };
    store_commit_automation_run(
        store,
        caller,
        CommitRunRequest {
            tenant_id: &env.tenant_id,
            run,
            transition: PostRunRuleTransition::None,
            origin_chain,
        },
    )
}

pub(crate) async fn dispatch_envelope(
    rt: &CronRuntime,
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    env: TriggerEnvelope,
    sync_primary_cache: bool,
    cancel: CancellationToken,
) -> Result<DispatchOutcome, AutomationError> {
    let node_id = automation_node_id(&env.tenant_id, &env.automation_id);
    let env_arc = Arc::new(env);
    let mut next_chain = env_arc.origin_chain.clone();
    if let Some(ref orig) = env_arc.origin_automation_id {
        if !next_chain.iter().any(|id| id == orig) {
            next_chain.push(orig.clone());
        }
    }
    next_chain.push(env_arc.automation_id.clone());

    // Short-circuit `ignore_self_runs` before acquiring `node_lock` so a recursive
    // `automation.run_now` from an automation's own `when`/`do` returns `skipped_self_run`
    // immediately instead of deadlocking on its own mutex until `timeout_s`.
    let is_self = env_arc.origin_automation_id.as_deref() == Some(env_arc.automation_id.as_str())
        || env_arc
            .origin_chain
            .iter()
            .any(|id| id == &env_arc.automation_id);
    if is_self {
        let rt_s = rt.clone();
        let store_s = Arc::clone(&store);
        let caller_s = caller.clone();
        let env_s = Arc::clone(&env_arc);
        let chain_s = next_chain.clone();
        let early = run_blocking(move || {
            let Some((automation, _)) =
                store_get_automation(store_s.as_ref(), Some(&env_s.tenant_id), &env_s.automation_id)?
            else {
                return Err(AutomationError::NotFound(format!(
                    "automation '{}' not found",
                    env_s.automation_id
                )));
            };
            if !env_s.is_manual && automation.source.kind() != env_s.source_kind {
                return Ok(Some(DispatchOutcome::Gated(GateReason::SourceMismatch)));
            }
            if env_s.enforces_pre_gates(&automation) && !automation.enabled {
                return Ok(Some(DispatchOutcome::Gated(GateReason::Disabled)));
            }
            if !automation.guardrails.ignore_self_runs {
                return Ok(None);
            }
            if env_s.suppress_self_run_record {
                return Ok(Some(DispatchOutcome::Gated(GateReason::SelfRun)));
            }
            let now_ms = env_s
                .now_override_ms
                .unwrap_or_else(|| rt_s.automation.now_ms(Some(store_s.as_ref())));
            let committed = commit_self_run_skip_blocking(
                store_s.as_ref(),
                &caller_s,
                &env_s,
                env_s.effective_source_kind(&automation),
                now_ms,
                &chain_s,
            )?;
            Ok(Some(DispatchOutcome::Executed(Box::new(committed))))
        })
        .await?;
        if let Some(outcome) = early {
            return Ok(outcome);
        }
    }

    let lock = rt.automation.node_lock(&node_id);
    let _guard = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            return Err(AutomationError::Internal("automation dispatch cancelled".into()));
        }
        g = lock.lock() => g,
    };

    let dispatcher = rt.automation.effective_dispatcher();
    let dispatcher_gate = dispatcher.clone();
    let rt_gate = rt.clone();
    let store_gate = Arc::clone(&store);
    let caller_gate = caller.clone();
    let env_gate = Arc::clone(&env_arc);
    let gate = run_blocking(move || {
        run_pre_gate_blocking(
            &rt_gate,
            store_gate.as_ref(),
            &caller_gate,
            &env_gate,
            dispatcher_gate.as_deref(),
        )
    })
    .await?;

    let ready = match gate {
        PreGateResult::Gated(reason) => return Ok(DispatchOutcome::Gated(reason)),
        PreGateResult::SelfRun {
            now_ms,
            source_kind,
        } => {
            let store_c = Arc::clone(&store);
            let caller_c = caller.clone();
            let env_c = Arc::clone(&env_arc);
            let committed = run_blocking(move || {
                commit_self_run_skip_blocking(
                    store_c.as_ref(),
                    &caller_c,
                    &env_c,
                    source_kind,
                    now_ms,
                    &next_chain,
                )
            })
            .await?;
            return Ok(DispatchOutcome::Executed(Box::new(committed)));
        }
        PreGateResult::Ready(r) => *r,
    };

    let Some(dispatcher) = dispatcher else {
        release_leases_best_effort(rt, &store, &caller, ready.leases).await;
        return Ok(DispatchOutcome::Gated(GateReason::InvokerUnavailable));
    };

    let ledger = rt.automation.ledger();
    let ceiling = match (
        rt.automation.tool_ceiling(),
        env_arc.caller_scope.as_ref().map(|s| &s.tool_ceiling),
    ) {
        (Some(h), Some(c)) => Some(h.intersection(c).cloned().collect()),
        (Some(h), None) => Some(h),
        (None, Some(c)) => Some(c.clone()),
        (None, None) => None,
    };
    let outcome = evaluate_when_and_do(EvalContext {
        dispatcher: &dispatcher,
        ledger: &ledger,
        tool_ceiling: ceiling.as_ref(),
        automation: &ready.automation,
        env: &env_arc,
        resolved_dedup: ready.resolved_dedup,
        origin_chain: &next_chain,
        started_at_ms: ready.now_ms,
        cancel: &cancel,
    })
    .await;

    let hit_invoker_unavailable = outcome
        .run
        .when_error
        .as_ref()
        .is_some_and(|e| e.code == CallErrorCode::InvokerUnavailable)
        || outcome
            .run
            .do_error
            .as_ref()
            .is_some_and(|e| e.code == CallErrorCode::InvokerUnavailable);
    if !env_arc.is_manual && hit_invoker_unavailable {
        // Release held leases without committing a failed run so a live Model-capable host
        // can still claim this slot (covers TOCTOU host-context drop and aliased agent.invoke).
        release_leases_best_effort(rt, &store, &caller, ready.leases).await;
        return Ok(DispatchOutcome::Gated(GateReason::InvokerUnavailable));
    }

    let was_cancelled = outcome.run.do_status == CallStatus::Cancelled;
    let store_c = Arc::clone(&store);
    let caller_c = caller.clone();
    let tenant = env_arc.tenant_id.clone();
    let auto_id = env_arc.automation_id.clone();
    let rt_c = rt.clone();
    let commit_res = run_blocking(move || {
        let committed = store_commit_automation_run(
            store_c.as_ref(),
            &caller_c,
            CommitRunRequest {
                tenant_id: &tenant,
                run: outcome.run,
                transition: outcome.transition,
                origin_chain: &next_chain,
            },
        )?;
        if sync_primary_cache {
            match store_get_automation(store_c.as_ref(), Some(&tenant), &auto_id) {
                Ok(Some((updated, version))) => {
                    rt_c.automation.upsert_cached(AutomationListItem {
                        node_id: automation_node_id(&tenant, &auto_id),
                        tenant_id: tenant,
                        automation: updated,
                        version,
                    });
                }
                Ok(None) => {
                    rt_c.automation
                        .remove_cached(&automation_node_id(&tenant, &auto_id));
                }
                Err(_) => {}
            }
        }
        Ok(committed)
    })
    .await;

    match commit_res {
        Ok(committed) => {
            if was_cancelled {
                release_leases_best_effort(rt, &store, &caller, ready.leases).await;
            } else {
                complete_leases_best_effort(rt, &store, &caller, ready.leases).await;
            }
            Ok(DispatchOutcome::Executed(Box::new(committed)))
        }
        Err(err) => {
            release_leases_best_effort(rt, &store, &caller, ready.leases).await;
            Err(err)
        }
    }
}

pub(crate) fn sync_automations_from_store(rt: &CronRuntime) -> Result<bool, String> {
    let Some(store) = rt.current_store() else {
        return Ok(false);
    };
    for _ in 0..4 {
        let start_epoch = rt.automation.epoch.load(Ordering::Acquire);
        let items = store_list_all_active_automations(store.as_ref()).map_err(|e| e.to_string())?;
        let mut next = BTreeMap::new();
        for item in items {
            next.insert(item.node_id.clone(), item);
        }
        let mut map = lock_or_recover(&rt.automation.automations);
        if rt.automation.epoch.load(Ordering::Acquire) != start_epoch {
            continue;
        }
        let changed = *map != next;
        if changed {
            *map = next;
            rt.automation.epoch.fetch_add(1, Ordering::Release);
            drop(map);
            rt.automation.notify.notify_waiters();
        }
        return Ok(changed);
    }
    Ok(false)
}

pub(crate) fn build_webhook_payload(
    sig: &WebhookSignal,
    tenant_id: &str,
    occurred_at_ms: i64,
) -> Value {
    json!({
        "source_kind": "webhook",
        "tenant_id": tenant_id,
        "provider": sig.provider.trim(),
        "event": sig.event.as_deref().map(str::trim),
        "delivery_id": sig.delivery_id,
        "occurred_at_ms": occurred_at_ms,
        "trust_class": "untrusted",
        "payload": sig.payload,
    })
}

pub(crate) fn build_git_commit_payload(
    sig: &GitCommitSignal,
    tenant_id: &str,
    occurred_at_ms: i64,
) -> Value {
    json!({
        "source_kind": "git_commit",
        "tenant_id": tenant_id,
        "repo": sig.repo.trim(),
        "branch": sig.branch.as_deref().map(normalize_branch),
        "sha": sig.sha,
        "paths": sig.paths,
        "occurred_at_ms": occurred_at_ms,
        "payload": sig.payload,
    })
}

pub(crate) async fn dispatch_store_event(
    rt: &Arc<CronRuntime>,
    ev: &StoreEvent,
    stop: &CancellationToken,
) {
    if is_internal_automation_bookkeeping_event(ev) {
        return;
    }
    let snapshot = rt.automation.snapshot();
    if snapshot.is_empty() {
        return;
    }
    let ev_tenant = ev
        .payload
        .get("tenant_id")
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))
        .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string());
    let (origin_id, origin_chain) = extract_event_origin(ev);
    let internal_node = is_internal_automation_node_event(ev);

    let matching: Vec<AutomationListItem> = snapshot
        .into_iter()
        .filter(|item| {
            item.automation.enabled
                && item.tenant_id == ev_tenant
                && matches_store_event(&item.automation.source, ev)
        })
        .collect();
    if matching.is_empty() {
        return;
    }

    let rt_probe = Arc::clone(rt);
    let gate = tokio::task::spawn_blocking(move || {
        let (_, client_only, _) = rt_probe.resolve_primary_fire_gate();
        if client_only {
            return None;
        }
        rt_probe.automation_primary_store_and_caller().ok()
    })
    .await
    .ok()
    .flatten();
    let Some((store, caller)) = gate else {
        return;
    };

    for item in matching {
        if stop.is_cancelled() {
            break;
        }
        let source_kind = item.automation.source.kind();
        let slot_key = Some((format!("auto_ev:{}", item.node_id), ev.seq));
        let env = TriggerEnvelope {
            tenant_id: item.tenant_id,
            automation_id: item.automation.id,
            source_kind,
            payload: json!({
                "seq": ev.seq,
                "kind": ev.kind,
                "actor": ev.actor,
                "target": ev.target,
                "created_at": ev.created_at,
                "payload": ev.payload,
            }),
            slot_key,
            origin_automation_id: origin_id.clone(),
            origin_chain: origin_chain.clone(),
            is_manual: false,
            from_turn: false,
            skip_when: false,
            suppress_self_run_record: internal_node,
            now_override_ms: None,
            caller_scope: None,
        };
        if let Err(err) = dispatch_envelope(
            rt,
            Arc::clone(&store),
            caller.clone(),
            env,
            true,
            stop.child_token(),
        )
        .await
        {
            if !matches!(err, AutomationError::NotFound(_)) {
                eprintln!(
                    "[cron] warning: automation '{}' event dispatch failed: {}",
                    item.node_id,
                    redact_uri_passwords_in_text(&err.to_string())
                );
            }
        }
    }
}

async fn run_automation_watcher(rt: Arc<CronRuntime>, stop: CancellationToken) {
    loop {
        if stop.is_cancelled() {
            break;
        }
        let store_notif = rt.automation.store_notify.notified();
        tokio::pin!(store_notif);
        store_notif.as_mut().enable();
        let Some(store) = rt.current_store() else {
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = &mut store_notif => {},
            }
            continue;
        };
        // Subscribe BEFORE reading `head_seq` so events emitted during init are never missed.
        let mut sub = Some(store.subscribe_all());
        let rt_init = Arc::clone(&rt);
        let store_init = Arc::clone(&store);
        let init_task = tokio::task::spawn_blocking(move || {
            rt_init.ensure_primary_initialized()?;
            let seq = store_init.head_seq()?;
            let _ = sync_automations_from_store(&rt_init);
            Ok::<u64, String>(seq)
        });
        let init_res = tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            res = init_task => res,
        };
        let mut last_seq = match init_res {
            Ok(Ok(seq)) => seq,
            Ok(Err(_)) | Err(_) => {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = &mut store_notif => {},
                    _ = tokio::time::sleep(Duration::from_millis(STORE_RECONCILE_POLL_MS)) => {},
                }
                continue;
            }
        };

        let mut more_pending = false;
        loop {
            if stop.is_cancelled() {
                return;
            }
            enum Wake {
                Reattach,
                SubClosed,
                Drain,
            }
            let wake = {
                let store_notif = rt.automation.store_notify.notified();
                tokio::pin!(store_notif);
                store_notif.as_mut().enable();
                if more_pending {
                    more_pending = false;
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => return,
                        _ = &mut store_notif => Wake::Reattach,
                        _ = tokio::task::yield_now() => Wake::Drain,
                    }
                } else if let Some(ref mut s) = sub {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = &mut store_notif => Wake::Reattach,
                        notif = s.recv() => {
                            if notif.is_none() { Wake::SubClosed } else { Wake::Drain }
                        }
                    }
                } else {
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = &mut store_notif => Wake::Reattach,
                        _ = tokio::time::sleep(Duration::from_millis(STORE_RECONCILE_POLL_MS)) => Wake::Drain,
                    }
                }
            };
            match wake {
                Wake::Reattach => break,
                Wake::SubClosed => {
                    // `BridgeStoreBackend::subscribe_all` yields a closed channel immediately;
                    // fall back to bounded daemon cursor catch-up (never agent polling).
                    sub = None;
                    continue;
                }
                Wake::Drain => {}
            }

            for _ in 0..MAX_CATCHUP_PAGES {
                if stop.is_cancelled() {
                    return;
                }
                let rt_poll = Arc::clone(&rt);
                let store_poll = Arc::clone(&store);
                let cursor = last_seq;
                let fetch = tokio::task::spawn_blocking(move || {
                    if rt_poll.ensure_primary_initialized().is_err() {
                        return None;
                    }
                    let evs = store_poll
                        .events_since(cursor, Some(EVENT_CATCHUP_BATCH))
                        .ok()?;
                    if evs.iter().any(is_automation_store_event) {
                        let _ = sync_automations_from_store(&rt_poll);
                    }
                    Some(evs)
                });
                let evs = tokio::select! {
                    biased;
                    _ = stop.cancelled() => return,
                    res = fetch => res.ok().flatten(),
                };
                let Some(evs) = evs else {
                    more_pending = false;
                    break;
                };
                if evs.is_empty() {
                    more_pending = false;
                    break;
                }
                let full_page = evs.len() >= EVENT_CATCHUP_BATCH;
                more_pending = full_page;
                for ev in evs {
                    if ev.seq > last_seq {
                        last_seq = ev.seq;
                    }
                    dispatch_store_event(&rt, &ev, &stop).await;
                    if stop.is_cancelled() {
                        return;
                    }
                }
                if !full_page {
                    break;
                }
            }
        }
    }
}

async fn run_automation_signal_loop(rt: Arc<CronRuntime>, stop: CancellationToken) {
    let Some(mut rx) = lock_or_recover(&rt.automation.signal_rx).take() else {
        return;
    };
    loop {
        let sig = tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            msg = rx.recv() => match msg {
                Some(s) => s,
                None => break,
            },
        };
        let rt_probe = Arc::clone(&rt);
        let client_only = tokio::task::spawn_blocking(move || {
            rt_probe.resolve_primary_fire_gate().1
        })
        .await
        .unwrap_or(true);
        if client_only {
            continue;
        }
        let res = match sig {
            AutomationSignal::Webhook(w) => rt.dispatch_webhook(w, stop.child_token()).await,
            AutomationSignal::GitCommit(g) => rt.dispatch_git_commit(g, stop.child_token()).await,
        };
        if let Err(err) = res {
            eprintln!(
                "[cron] warning: automation signal dispatch failed: {}",
                redact_uri_passwords_in_text(&err.to_string())
            );
        }
    }
}

async fn run_single_cron_automation(
    rt: Arc<CronRuntime>,
    item: AutomationListItem,
    stop: CancellationToken,
) {
    let AutomationSource::Cron { ref expr, ref tz } = item.automation.source else {
        return;
    };
    let Ok(parsed) = CronExpr::parse(expr) else {
        return;
    };
    let Ok(tz) = resolve_tz(tz.as_deref()) else {
        return;
    };
    let mut backoff_ms = item.automation.next_check_at_ms;
    loop {
        let now_ms = rt.automation.now_ms(rt.current_store().as_deref());
        let Some((wake_ms, slot_ms)) = next_cron_wake_ms(&parsed, tz, now_ms, backoff_ms) else {
            break;
        };
        let delay_ms = u64::try_from(wake_ms.saturating_sub(now_ms).max(1)).unwrap_or(1);
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
        }
        let woke_ms = rt.automation.now_ms(rt.current_store().as_deref());
        if woke_ms < wake_ms {
            continue;
        }
        let rt_probe = Arc::clone(&rt);
        let (_, client_only, _) =
            tokio::task::spawn_blocking(move || rt_probe.resolve_primary_fire_gate())
                .await
                .unwrap_or((StoreProfile::Shared, true, true));
        if client_only {
            backoff_ms = None;
            continue;
        }
        match rt
            .dispatch_cron_tick_at(
                &item.tenant_id,
                &item.automation.id,
                slot_ms,
                woke_ms,
                stop.child_token(),
            )
            .await
        {
            Ok(DispatchOutcome::Executed(run)) => {
                if run.disabled_after_run {
                    break;
                }
                backoff_ms = run
                    .when_verdict
                    .as_ref()
                    .filter(|v| !v.fire)
                    .and_then(|v| v.next_check_after_s)
                    .map(|s| {
                        run.finished_at_ms.saturating_add(
                            i64::try_from(s).unwrap_or(i64::MAX).saturating_mul(1_000),
                        )
                    });
            }
            Ok(DispatchOutcome::Gated(GateReason::Backoff { next_check_at_ms })) => {
                backoff_ms = Some(next_check_at_ms);
            }
            Ok(DispatchOutcome::Gated(GateReason::Disabled | GateReason::SourceMismatch))
            | Err(AutomationError::NotFound(_)) => break,
            Ok(DispatchOutcome::Gated(_)) => {
                backoff_ms = None;
            }
            Err(err) => {
                eprintln!(
                    "[cron] warning: automation '{}' cron tick failed: {}",
                    item.node_id,
                    redact_uri_passwords_in_text(&err.to_string())
                );
                backoff_ms = None;
            }
        }
    }
}

/// Runs the push-based automation daemon (live Store subscriber, inbound signal loop, and
/// reconciled 5-field `cron` timers) until `stop` is cancelled.
pub(crate) async fn run_automation_daemon_tasks(rt: Arc<CronRuntime>, stop: CancellationToken) {
    let mut infra = JoinSet::new();
    infra.spawn(run_automation_watcher(Arc::clone(&rt), stop.clone()));
    infra.spawn(run_automation_signal_loop(Arc::clone(&rt), stop.clone()));

    let mut running: HashMap<String, (u64, CancellationToken, tokio::task::JoinHandle<()>)> =
        HashMap::new();
    loop {
        let notif = rt.automation.notify.notified();
        tokio::pin!(notif);
        notif.as_mut().enable();

        let active: HashMap<String, AutomationListItem> = rt
            .automation
            .snapshot()
            .into_iter()
            .filter(|i| {
                i.automation.enabled
                    && matches!(i.automation.source, AutomationSource::Cron { .. })
            })
            .map(|i| (i.node_id.clone(), i))
            .collect();

        let to_stop: Vec<String> = running
            .iter()
            .filter_map(|(id, (ver, _, _))| {
                let keep = active.get(id).is_some_and(|i| i.version == *ver);
                (!keep).then(|| id.clone())
            })
            .collect();
        let mut stopping = Vec::with_capacity(to_stop.len());
        for id in to_stop {
            if let Some((_, tok, jh)) = running.remove(&id) {
                tok.cancel();
                stopping.push(jh);
            }
        }
        for jh in stopping {
            let _ = jh.await;
        }

        for (id, item) in active {
            if running.get(&id).is_some_and(|(ver, _, _)| *ver == item.version) {
                continue;
            }
            let ver = item.version;
            let child_stop = stop.child_token();
            let jh = tokio::spawn(run_single_cron_automation(
                Arc::clone(&rt),
                item,
                child_stop.clone(),
            ));
            running.insert(id, (ver, child_stop, jh));
        }

        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = &mut notif => {}
        }
    }

    for (_, (_, tok, jh)) in running.drain() {
        tok.cancel();
        let _ = jh.await;
    }
    while infra.join_next().await.is_some() {}
    infra.abort_all();
}

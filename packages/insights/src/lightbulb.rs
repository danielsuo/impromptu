//! `Lightbulb`: silent background friction/learning policy decoupled from the `Tape` capability.
//!
//! Contract (`name() == "lightbulb"`, Agent scope):
//! - `requires = ["turn"]`
//! - `on = ["turn.done", "tool.done", "turn.error"]`
//! - `emits = ["insights.idea_proposed"]`
//! - `state`: read/write `["lightbulb.signals"]`
//! - Never edits `messages` or the system prompt; when a `Store` is attached (and the event is
//!   not a `dry_run`), silently commits deduplicated `idea` Nodes (`["idea", "status:open",
//!   "scope:<scope>"]`) subject to Store-scope `AttentionCap`, and leaves the capability `Tape`
//!   completely unaffected when disabled (`[plugins.lightbulb] enabled = false`).

use crate::local_io::try_load_config_section;
use crate::tape_io::InsightsPartition;
use impromptu_core::annotate_contract;
use impromptu_core::pkg::runtime::config_path as default_config_path;
pub use impromptu_core::state::normalize_fingerprint;
#[cfg(feature = "store")]
use impromptu_core::state::epoch_now_ms;
#[cfg(feature = "store")]
use impromptu_core::tool::TrustedConfig;
#[cfg(feature = "store")]
use impromptu_core::Input;
use impromptu_core::{Context, Event, Func, Output, Plugin, StateFn};
#[cfg(feature = "store")]
use impromptu_store::adapter::{verify_pinned_store_uid, StoreProfile};
#[cfg(feature = "store")]
use impromptu_store::tools::{
    has_ambient_store_auth, load_config_attachments, resolve_turn_store, StoreAccessKind,
    TurnRouteOpts, TurnStoreChoice,
};
#[cfg(feature = "store")]
use impromptu_store::{
    Caller, CommitError, CommitOp, Precondition, RpcStoreOpener, Store, StoreOpener, StoreTarget,
    STORE_SOCKET_ENV,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "store")]
use std::path::PathBuf;
use std::path::Path;
#[cfg(feature = "store")]
use std::sync::Arc;

pub const LIGHTBULB_NAME: &str = "lightbulb";
pub const LIGHTBULB_PRINCIPAL: &str = "agent:lightbulb";
pub const EVENT_INSIGHTS_IDEA_PROPOSED: &str = "insights.idea_proposed";
pub const EVENT_TURN_ERROR: &str = "turn.error";
pub const STATE_LIGHTBULB_SIGNALS: &str = "lightbulb.signals";

pub const KIND_IDEA: &str = "idea";
pub const IDEA_STATUS_OPEN: &str = "status:open";
pub const IDEA_STATUS_PROMOTED: &str = "status:promoted";
pub const IDEA_STATUS_DISMISSED: &str = "status:dismissed";
pub const EDGE_IDEA_PROMOTED_TO: &str = "promoted_to";
pub const EDGE_IDEA_DISMISSED_BY: &str = "dismissed_by";

pub const LIGHTBULB_EVENTS: &[&str] = &["turn.done", "tool.done", EVENT_TURN_ERROR];

const MAX_TRACKED_BUCKETS: usize = 64;
const MAX_PROPOSED_KEYS: usize = 128;

fn default_true() -> bool {
    true
}
fn default_min_occurrences() -> u32 {
    2
}
fn default_repeat_call_threshold() -> u32 {
    3
}
fn default_min_confidence() -> u8 {
    55
}
fn default_max_ideas_per_turn() -> usize {
    3
}

/// Deterministic stable key for an `idea` item (`<prefix>_<16-hex>`).
pub fn stable_idea_key(prefix: &str, kind: &str, title: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b":");
    hasher.update(kind.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b":");
    hasher.update(normalize_fingerprint(title).as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("{prefix}_{}", &digest[..16])
}

/// Validates an idea key and converts it to its canonical Store Node ID (`idea_<key>`).
pub fn idea_node_id(key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    if trimmed.is_empty()
        || trimmed.len() > 96
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("invalid idea key".into());
    }
    if trimmed.starts_with("idea_") {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("idea_{trimmed}"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalBucket {
    pub signal_kind: String,
    pub subject: String,
    pub sample: String,
    pub count: u32,
    pub last_turn: u64,
}

/// Persisted per-agent signal accumulator stored under `state["lightbulb.signals"]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightbulbSignals {
    #[serde(default)]
    pub buckets: BTreeMap<String, SignalBucket>,
    #[serde(default)]
    pub last_tool_signature: Option<String>,
    #[serde(default)]
    pub consecutive_tool_calls: u32,
    #[serde(default)]
    pub proposed_keys: BTreeSet<String>,
    #[serde(default)]
    pub turns_observed: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdeaProposal {
    pub idea_id: String,
    pub key: String,
    pub fingerprint: String,
    pub kind: String,
    pub title: String,
    pub summary: String,
    pub action_hint: String,
    pub confidence: u8,
    pub scope: String,
    pub signal_kinds: Vec<String>,
    pub committed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capped_reason: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct LightbulbEval {
    pub signals_changed: bool,
    pub signals: LightbulbSignals,
    pub proposals: Vec<IdeaProposal>,
    pub emit: Vec<Event>,
}

/// Silent background learning policy (`name() == "lightbulb"`).
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Lightbulb {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_min_occurrences")]
    pub min_occurrences: u32,
    #[serde(default = "default_repeat_call_threshold")]
    pub repeat_call_threshold: u32,
    #[serde(default = "default_min_confidence")]
    pub min_confidence: u8,
    #[serde(default = "default_max_ideas_per_turn")]
    pub max_ideas_per_turn: usize,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(skip)]
    pub(crate) principal: Option<String>,
    #[serde(skip)]
    #[cfg(feature = "store")]
    store: Option<Store>,
}

impl std::fmt::Debug for Lightbulb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(feature = "store")]
        let has_store = self.store.is_some();
        #[cfg(not(feature = "store"))]
        let has_store = false;
        f.debug_struct("Lightbulb")
            .field("enabled", &self.enabled)
            .field("min_occurrences", &self.min_occurrences)
            .field("repeat_call_threshold", &self.repeat_call_threshold)
            .field("min_confidence", &self.min_confidence)
            .field("max_ideas_per_turn", &self.max_ideas_per_turn)
            .field("scope", &self.scope)
            .field("has_store", &has_store)
            .finish()
    }
}

impl PartialEq for Lightbulb {
    fn eq(&self, other: &Self) -> bool {
        self.enabled == other.enabled
            && self.min_occurrences == other.min_occurrences
            && self.repeat_call_threshold == other.repeat_call_threshold
            && self.min_confidence == other.min_confidence
            && self.max_ideas_per_turn == other.max_ideas_per_turn
            && self.scope == other.scope
    }
}

impl Eq for Lightbulb {}

impl Default for Lightbulb {
    fn default() -> Self {
        Self {
            enabled: true,
            min_occurrences: default_min_occurrences(),
            repeat_call_threshold: default_repeat_call_threshold(),
            min_confidence: default_min_confidence(),
            max_ideas_per_turn: default_max_ideas_per_turn(),
            scope: None,
            principal: None,
            #[cfg(feature = "store")]
            store: None,
        }
    }
}

impl Lightbulb {
    /// Sets the authenticated Store caller principal (e.g. `"agent:worker1"`) used when committing
    /// silent `idea` Nodes against principal-scoped HMAC-armed stores.
    pub fn with_principal(mut self, principal: impl Into<String>) -> Self {
        let p = principal.into();
        let trimmed = p.trim();
        self.principal = (!trimmed.is_empty()).then(|| normalize_idea_principal(trimmed));
        self
    }

    pub fn with_optional_principal(mut self, principal: Option<String>) -> Self {
        self.principal = principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_idea_principal);
        self
    }
    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        if let Some(obj) = val.as_object() {
            if obj.is_empty() {
                return Ok(Self::default());
            }
        }
        serde_json::from_value(val.clone()).map_err(|e| format!("invalid lightbulb config: {e}"))
    }

    pub fn from_config_path(config_path: Option<&Path>) -> Result<Option<Self>, String> {
        let cfg = match config_path
            .map(std::path::PathBuf::from)
            .or_else(|| default_config_path(&BTreeMap::new()))
        {
            Some(p) => try_load_config_section::<Self>(&p, "plugins.lightbulb")?,
            None => Self::default(),
        };
        Ok(cfg.enabled.then_some(cfg))
    }

    #[cfg(feature = "store")]
    pub fn with_store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    #[cfg(feature = "store")]
    pub fn with_optional_store(mut self, store: Option<Store>) -> Self {
        self.store = store;
        self
    }

    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        let clean = sanitize_scope(&scope.into());
        self.scope = (!clean.is_empty()).then_some(clean);
        self
    }

    pub fn effective_scope(&self, fallback: Option<&str>) -> String {
        if let Some(ref s) = self.scope {
            let clean = sanitize_scope(s);
            if !clean.is_empty() {
                return clean;
            }
        }
        if let Some(fb) = fallback {
            let clean = sanitize_scope(fb);
            if !clean.is_empty() {
                return clean;
            }
        }
        "default".into()
    }

    /// Evaluates one `tool.done` / `turn.error` / `turn.done` event asynchronously without ever
    /// touching conversation `messages`. When `dry_run` is false and a [`Store`] is attached,
    /// qualifying `idea` Nodes are silently committed via `commit_async_as` with a
    /// `Precondition::NodeVersion { id, version: 0 }` guard under the authenticated agent caller.
    pub async fn evaluate_event(
        &self,
        kind: &str,
        turn: u64,
        payload: &Value,
        mut signals: LightbulbSignals,
        dry_run: bool,
        agent_id: Option<&str>,
    ) -> LightbulbEval {
        if !self.enabled {
            return LightbulbEval {
                signals_changed: false,
                signals,
                proposals: Vec::new(),
                emit: Vec::new(),
            };
        }
        match kind {
            "tool.done" => {
                let changed = self.record_tool_done(turn, payload, &mut signals);
                LightbulbEval {
                    signals_changed: changed,
                    signals,
                    proposals: Vec::new(),
                    emit: Vec::new(),
                }
            }
            EVENT_TURN_ERROR => {
                let changed = self.record_turn_error(turn, payload, &mut signals);
                LightbulbEval {
                    signals_changed: changed,
                    signals,
                    proposals: Vec::new(),
                    emit: Vec::new(),
                }
            }
            "turn.done" => self.finalize_turn(turn, payload, signals, dry_run, agent_id).await,
            _ => LightbulbEval {
                signals_changed: false,
                signals,
                proposals: Vec::new(),
                emit: Vec::new(),
            },
        }
    }

    fn record_tool_done(&self, turn: u64, payload: &Value, signals: &mut LightbulbSignals) -> bool {
        let tool = payload
            .get("name")
            .or_else(|| payload.get("tool"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("tool");

        let err_text = extract_tool_error(payload);
        let target = extract_tool_target(payload);
        let call_sig = format!("{tool}:{}", normalize_fingerprint(&target));

        let mut changed = false;
        if signals.last_tool_signature.as_deref() == Some(call_sig.as_str()) && !target.is_empty() {
            signals.consecutive_tool_calls = signals.consecutive_tool_calls.saturating_add(1);
            changed = true;
            if signals.consecutive_tool_calls >= self.repeat_call_threshold.max(2) {
                let bkey = format!("retry:{call_sig}");
                upsert_bucket(
                    &mut signals.buckets,
                    bkey,
                    "tool_retry_loop",
                    tool,
                    &target,
                    turn,
                    signals.consecutive_tool_calls,
                );
            }
        } else {
            if signals.last_tool_signature.as_deref() != Some(call_sig.as_str())
                || signals.consecutive_tool_calls != 1
            {
                changed = true;
            }
            signals.last_tool_signature = Some(call_sig);
            signals.consecutive_tool_calls = 1;
        }

        if let Some(err) = err_text {
            let head = first_line_trimmed(&err, 120);
            let fp = normalize_fingerprint(&head);
            let sig = if fp.is_empty() {
                format!("tool_error:{tool}")
            } else {
                let short: String = fp.chars().take(64).collect();
                format!("tool_error:{tool}:{short}")
            };
            increment_bucket(
                &mut signals.buckets,
                sig,
                "repeated_tool_error",
                tool,
                &head,
                turn,
            );
            changed = true;
        }
        changed
    }

    fn record_turn_error(&self, turn: u64, payload: &Value, signals: &mut LightbulbSignals) -> bool {
        let err = payload
            .get("error")
            .or_else(|| payload.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("turn error");
        let head = first_line_trimmed(err, 120);
        let fp = normalize_fingerprint(&head);
        let short: String = fp.chars().take(64).collect();
        let bkey = format!("turn_error:{short}");
        increment_bucket(
            &mut signals.buckets,
            bkey,
            "repeated_turn_error",
            "turn",
            &head,
            turn,
        );
        true
    }

    async fn finalize_turn(
        &self,
        turn: u64,
        payload: &Value,
        mut signals: LightbulbSignals,
        dry_run: bool,
        agent_id: Option<&str>,
    ) -> LightbulbEval {
        signals.turns_observed = signals.turns_observed.saturating_add(1);
        if payload.get("status").and_then(Value::as_str) == Some("error") {
            if let Some(err) = payload.get("error").and_then(Value::as_str) {
                if !err.trim().is_empty() {
                    let _ = self.record_turn_error(turn, payload, &mut signals);
                }
            }
        }

        let min_occ = self.min_occurrences.max(1);
        let scope = self.effective_scope(
            payload
                .get("scope")
                .and_then(Value::as_str)
                .or(agent_id),
        );

        let mut ranked: Vec<&SignalBucket> = signals
            .buckets
            .values()
            .filter(|b| {
                let threshold = if b.signal_kind == "tool_retry_loop" {
                    self.repeat_call_threshold.max(2)
                } else {
                    min_occ
                };
                b.count >= threshold
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.signal_kind.cmp(&b.signal_kind))
                .then_with(|| a.subject.cmp(&b.subject))
                .then_with(|| a.sample.cmp(&b.sample))
        });

        let mut proposals = Vec::new();
        let mut emit = Vec::new();
        for bucket in ranked {
            if proposals.len() >= self.max_ideas_per_turn {
                break;
            }
            let confidence = compute_confidence(bucket);
            if confidence < self.min_confidence {
                continue;
            }
            let (kind, title, summary, action_hint) = synthesize_proposal(bucket);
            let key = stable_idea_key("suggestion", &kind, &title);
            if signals.proposed_keys.contains(&key) {
                continue;
            }
            let idea_id = match idea_node_id(&key) {
                Ok(id) => id,
                Err(_) => continue,
            };
            let fingerprint = normalize_fingerprint(&format!("{kind} {title}"));
            let signal_kinds = vec![bucket.signal_kind.clone()];

            #[cfg(feature = "store")]
            let caller_principal = self
                .principal
                .as_deref()
                .map(str::to_string)
                .or_else(|| {
                    agent_id
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(normalize_idea_principal)
                });
            #[cfg(feature = "store")]
            let (committed, capped_reason) = if !dry_run {
                if let Some(ref store) = self.store {
                    commit_silent_idea(
                        store,
                        caller_principal.as_deref(),
                        &IdeaDraft {
                            idea_id: &idea_id,
                            key: &key,
                            fingerprint: &fingerprint,
                            kind: &kind,
                            title: &title,
                            summary: &summary,
                            action_hint: &action_hint,
                            confidence,
                            scope: &scope,
                            agent_id,
                            signal_kinds: &signal_kinds,
                        },
                    )
                    .await
                } else {
                    (false, None)
                }
            } else {
                (false, None)
            };
            #[cfg(not(feature = "store"))]
            let (committed, capped_reason): (bool, Option<String>) = {
                let _ = dry_run;
                (false, None)
            };

            let proposal = IdeaProposal {
                idea_id,
                key: key.clone(),
                fingerprint,
                kind,
                title,
                summary,
                action_hint,
                confidence,
                scope: scope.clone(),
                signal_kinds,
                committed,
                capped_reason,
            };
            emit.push(Event::new(
                EVENT_INSIGHTS_IDEA_PROPOSED,
                serde_json::to_value(&proposal).unwrap_or_else(|_| json!({})),
            ));
            proposals.push(proposal);
            if signals.proposed_keys.len() >= MAX_PROPOSED_KEYS {
                if let Some(first) = signals.proposed_keys.iter().next().cloned() {
                    signals.proposed_keys.remove(&first);
                }
            }
            signals.proposed_keys.insert(key);
        }

        LightbulbEval {
            signals_changed: true,
            signals,
            proposals,
            emit,
        }
    }
}

#[cfg(feature = "store")]
struct IdeaDraft<'a> {
    idea_id: &'a str,
    key: &'a str,
    fingerprint: &'a str,
    kind: &'a str,
    title: &'a str,
    summary: &'a str,
    action_hint: &'a str,
    confidence: u8,
    scope: &'a str,
    agent_id: Option<&'a str>,
    signal_kinds: &'a [String],
}

fn normalize_idea_principal(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        LIGHTBULB_PRINCIPAL.to_string()
    } else if trimmed.starts_with("agent:") || trimmed.starts_with("human:") {
        trimmed.to_string()
    } else {
        format!("agent:{trimmed}")
    }
}

#[cfg(feature = "store")]
async fn commit_silent_idea(
    store: &Store,
    caller_principal: Option<&str>,
    draft: &IdeaDraft<'_>,
) -> (bool, Option<String>) {
    let now_ms = epoch_now_ms();
    let caller = Caller::new(
        caller_principal
            .map(normalize_idea_principal)
            .unwrap_or_else(|| LIGHTBULB_PRINCIPAL.to_string()),
    );
    let tags = vec![
        KIND_IDEA.to_string(),
        IDEA_STATUS_OPEN.to_string(),
        format!("scope:{}", draft.scope),
    ];
    let body = json!({
        "key": draft.key,
        "fingerprint": draft.fingerprint,
        "kind": draft.kind,
        "title": draft.title,
        "summary": draft.summary,
        "rationale": draft.summary,
        "action_hint": draft.action_hint,
        "confidence": draft.confidence,
        "scope": draft.scope,
        "agent_id": draft.agent_id,
        "signal_kinds": draft.signal_kinds,
        "source": LIGHTBULB_NAME,
        "created_ms": now_ms,
        "updated_ms": now_ms,
    });
    // Guard creation with `NodeVersion { id, version: 0 }` so a pre-existing or concurrently
    // dismissed/promoted `idea` Node is never overwritten, and commit via `commit_async_as` under
    // the authenticated agent principal without blocking the async worker.
    let preconds = [Precondition::NodeVersion {
        id: draft.idea_id.to_string(),
        expected: 0,
    }];
    let ops = [CommitOp::PutNode {
        id: Some(draft.idea_id.to_string()),
        tags,
        owner: caller.principal.clone(),
        body,
    }];
    match store.commit_async_as(&caller, &preconds, &ops).await {
        Ok(_) => (true, None),
        Err(CommitError::PreconditionFailed(_)) => (false, Some("already_exists".into())),
        Err(e) => (false, Some(e.to_string())),
    }
}

fn sanitize_scope(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().trim_start_matches('#').chars() {
        if out.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

fn extract_tool_error(payload: &Value) -> Option<String> {
    if let Some(err) = payload.get("error").and_then(Value::as_str) {
        if !err.trim().is_empty() {
            return Some(err.to_string());
        }
    }
    let failed = payload.get("ok").and_then(Value::as_bool) == Some(false)
        || payload.get("is_error").and_then(Value::as_bool) == Some(true)
        || payload
            .get("exit_code")
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 0);
    if !failed {
        return None;
    }
    for field in ["stderr", "output", "result", "message"] {
        if let Some(s) = payload.get(field).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    if let Some(code) = payload.get("exit_code").and_then(Value::as_i64) {
        return Some(format!("exit code {code}"));
    }
    Some("tool call failed".into())
}

fn extract_tool_target(payload: &Value) -> String {
    let args = payload.get("args").unwrap_or(payload);
    for field in ["path", "file_path", "command", "cmd", "url", "query"] {
        if let Some(s) = args.get(field).and_then(Value::as_str) {
            let trimmed = first_line_trimmed(s, 96);
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }
    String::new()
}

fn first_line_trimmed(raw: &str, max_chars: usize) -> String {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    line.chars().take(max_chars).collect()
}

fn increment_bucket(
    buckets: &mut BTreeMap<String, SignalBucket>,
    key: String,
    signal_kind: &str,
    subject: &str,
    sample: &str,
    turn: u64,
) {
    if !buckets.contains_key(&key) && buckets.len() >= MAX_TRACKED_BUCKETS {
        if let Some(evict) = buckets
            .iter()
            .min_by_key(|(_, b)| (b.count, b.last_turn))
            .map(|(k, _)| k.clone())
        {
            buckets.remove(&evict);
        }
    }
    let entry = buckets.entry(key).or_insert_with(|| SignalBucket {
        signal_kind: signal_kind.to_string(),
        subject: subject.to_string(),
        sample: sample.to_string(),
        count: 0,
        last_turn: turn,
    });
    entry.count = entry.count.saturating_add(1);
    entry.last_turn = turn;
    if !sample.is_empty() {
        entry.sample = sample.to_string();
    }
}

fn upsert_bucket(
    buckets: &mut BTreeMap<String, SignalBucket>,
    key: String,
    signal_kind: &str,
    subject: &str,
    sample: &str,
    turn: u64,
    count: u32,
) {
    if !buckets.contains_key(&key) && buckets.len() >= MAX_TRACKED_BUCKETS {
        return;
    }
    let entry = buckets.entry(key).or_insert_with(|| SignalBucket {
        signal_kind: signal_kind.to_string(),
        subject: subject.to_string(),
        sample: sample.to_string(),
        count,
        last_turn: turn,
    });
    entry.count = entry.count.max(count);
    entry.last_turn = turn;
}

fn compute_confidence(bucket: &SignalBucket) -> u8 {
    let base: u32 = match bucket.signal_kind.as_str() {
        "repeated_tool_error" => 55,
        "repeated_turn_error" => 60,
        "tool_retry_loop" => 50,
        _ => 50,
    };
    base.saturating_add(bucket.count.saturating_mul(10))
        .min(95) as u8
}

fn synthesize_proposal(bucket: &SignalBucket) -> (String, String, String, String) {
    match bucket.signal_kind.as_str() {
        "repeated_tool_error" => (
            "guardrail".into(),
            format!("Prevent recurring `{}` error: {}", bucket.subject, bucket.sample),
            format!(
                "`{}` failed {} time(s) with `{}`.",
                bucket.subject, bucket.count, bucket.sample
            ),
            format!(
                "Capture a skill check or preflight rule for `{}` to avoid `{}`.",
                bucket.subject, bucket.sample
            ),
        ),
        "tool_retry_loop" => (
            "skill".into(),
            format!("Streamline repeated `{}` retries on {}", bucket.subject, bucket.sample),
            format!(
                "`{}` ran {} consecutive times on `{}`.",
                bucket.subject, bucket.count, bucket.sample
            ),
            format!(
                "Document a direct workflow or helper for `{}` on `{}`.",
                bucket.subject, bucket.sample
            ),
        ),
        _ => (
            "decision".into(),
            format!("Mitigate recurring turn error: {}", bucket.sample),
            format!(
                "Turn execution failed {} time(s) with `{}`.",
                bucket.count, bucket.sample
            ),
            "Record a durable workaround or policy rule for this failure mode.".into(),
        ),
    }
}

async fn load_signals(state: Option<&StateFn>) -> LightbulbSignals {
    let Some(sf) = state else {
        return LightbulbSignals::default();
    };
    match sf(STATE_LIGHTBULB_SIGNALS.to_string()).await {
        Ok(Some(v)) if !v.is_null() => serde_json::from_value(v).unwrap_or_default(),
        _ => LightbulbSignals::default(),
    }
}

#[cfg(feature = "store")]
fn primary_is_explicitly_shared(
    trusted: &BTreeMap<String, Value>,
    alias: &str,
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> bool {
    if let Some(entry) = trusted
        .get("stores")
        .and_then(Value::as_object)
        .and_then(|m| m.get(alias))
        .and_then(Value::as_object)
    {
        return match entry.get("profile") {
            Some(Value::String(p)) => p.trim() == "shared",
            None | Some(Value::Null) => entry.get("remote").and_then(Value::as_bool) == Some(true),
            Some(_) => false,
        };
    }
    load_config_attachments(cfg_path, primary_target, preconfigured)
        .ok()
        .and_then(|atts| atts.into_iter().find(|a| a.alias == alias))
        .is_some_and(|att| att.profile == Some(StoreProfile::Shared))
}

#[cfg(feature = "store")]
pub(crate) fn open_existing_primary_store(path: &Path) -> Option<Store> {
    let raw = path.to_string_lossy().into_owned();
    let is_remote = impromptu_store::is_remote_store_target(&raw);
    if !is_remote && std::env::var_os(STORE_SOCKET_ENV).is_none() && !path.is_file() {
        return None;
    }
    let target = StoreTarget::parse(&raw).ok()?;
    RpcStoreOpener::default().open(&target).ok()
}

#[cfg(feature = "store")]
fn route_lightbulb_choice(
    ctx: Arc<Context>,
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
    fallback_principal: Option<&str>,
) -> Option<TurnStoreChoice> {
    let fallback_caller = Caller::new(
        fallback_principal
            .map(normalize_idea_principal)
            .unwrap_or_else(|| LIGHTBULB_PRINCIPAL.to_string()),
    );
    let opts = TurnRouteOpts {
        label: LIGHTBULB_NAME,
        cfg_path,
        primary_target,
        primary_socket: None,
        cfg_store_id: None,
        preconfigured,
        fallback_caller: &fallback_caller,
        has_ambient_auth: has_ambient_store_auth(),
    };
    let inp = Input::new(LIGHTBULB_NAME, Event::new("turn.done", Value::Null), 0).with_ctx(ctx);
    resolve_turn_store(None, Some(&inp), StoreAccessKind::Write, &opts).ok()
}

#[cfg(feature = "store")]
fn resolve_lightbulb_store_sync(
    ctx: Arc<Context>,
    cfg_path: Option<&Path>,
    primary_store_path: Option<&Path>,
    primary_store: Option<Store>,
    fallback_principal: Option<&str>,
    is_shared_turn: bool,
) -> Option<(Store, String)> {
    let trusted = TrustedConfig::get_from(&ctx);
    let primary_target =
        primary_store_path.and_then(|p| StoreTarget::parse(&p.to_string_lossy()).ok());
    let preconfigured = primary_store.is_some();
    let choice = route_lightbulb_choice(
        ctx,
        cfg_path,
        primary_target.as_ref(),
        preconfigured,
        fallback_principal,
    )?;
    match choice {
        TurnStoreChoice::Primary { alias, caller, pinned_uid, write_deny: None, .. } => {
            if is_shared_turn
                && !primary_is_explicitly_shared(
                    &trusted,
                    &alias,
                    cfg_path,
                    primary_target.as_ref(),
                    preconfigured,
                )
            {
                return None;
            }
            let store =
                primary_store.or_else(|| primary_store_path.and_then(open_existing_primary_store))?;
            if let Some(uid) = pinned_uid.as_deref() {
                verify_pinned_store_uid(&alias, &store, uid).ok()?;
            }
            Some((store, caller.principal))
        }
        TurnStoreChoice::Opened { store, caller, is_primary, write_deny: None, .. } => {
            if is_shared_turn && is_primary {
                let alias = trusted
                    .get("turn_store")
                    .and_then(|v| v.get("origin_alias"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        let map = trusted.get("stores")?.as_object()?;
                        map.iter()
                            .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
                            .or_else(|| map.iter().next())
                            .map(|(k, _)| k.as_str())
                    })?;
                if !primary_is_explicitly_shared(
                    &trusted,
                    alias,
                    cfg_path,
                    primary_target.as_ref(),
                    preconfigured,
                ) {
                    return None;
                }
            }
            Some(((*store).clone(), caller.principal))
        }
        _ => None,
    }
}

#[cfg(feature = "store")]
pub(crate) async fn resolve_lightbulb_store_from_trusted(
    trusted: BTreeMap<String, Value>,
    cfg_path: Option<PathBuf>,
    primary_store_path: Option<PathBuf>,
    fallback_principal: Option<String>,
    is_shared_turn: bool,
) -> Option<(Store, String)> {
    tokio::task::spawn_blocking(move || {
        let mut ctx = Context::new();
        TrustedConfig::set_map_on(&mut ctx, Arc::new(trusted));
        resolve_lightbulb_store_sync(
            Arc::new(ctx),
            cfg_path.as_deref(),
            primary_store_path.as_deref(),
            None,
            fallback_principal.as_deref(),
            is_shared_turn,
        )
    })
    .await
    .ok()
    .flatten()
}

#[cfg(feature = "store")]
pub(crate) enum PrimaryStoreWrite {
    Deny,
    AllowDefault,
    AllowOpened(Box<Store>),
}

#[cfg(feature = "store")]
pub(crate) async fn resolve_primary_store_write(
    trusted: BTreeMap<String, Value>,
    cfg_path: Option<PathBuf>,
    primary_store_path: Option<PathBuf>,
    primary_store: Option<Store>,
    fallback_principal: Option<String>,
) -> PrimaryStoreWrite {
    if trusted.get("turn_store").is_none_or(Value::is_null)
        && trusted.get("stores").is_none_or(Value::is_null)
    {
        return PrimaryStoreWrite::AllowDefault;
    }
    tokio::task::spawn_blocking(move || {
        let mut ctx = Context::new();
        TrustedConfig::set_map_on(&mut ctx, Arc::new(trusted));
        let primary_target = primary_store_path
            .as_deref()
            .and_then(|p| StoreTarget::parse(&p.to_string_lossy()).ok());
        match route_lightbulb_choice(
            Arc::new(ctx),
            cfg_path.as_deref(),
            primary_target.as_ref(),
            primary_store.is_some(),
            fallback_principal.as_deref(),
        ) {
            Some(TurnStoreChoice::Primary { alias, pinned_uid, write_deny: None, .. }) => {
                let Some(uid) = pinned_uid.as_deref() else {
                    return PrimaryStoreWrite::AllowDefault;
                };
                if let Some(ref st) = primary_store {
                    return if verify_pinned_store_uid(&alias, st, uid).is_ok() {
                        PrimaryStoreWrite::AllowDefault
                    } else {
                        PrimaryStoreWrite::Deny
                    };
                }
                let Some(st) = primary_store_path.as_deref().and_then(open_existing_primary_store)
                else {
                    return PrimaryStoreWrite::Deny;
                };
                if verify_pinned_store_uid(&alias, &st, uid).is_ok() {
                    PrimaryStoreWrite::AllowOpened(Box::new(st))
                } else {
                    PrimaryStoreWrite::Deny
                }
            }
            Some(TurnStoreChoice::Opened { store, is_primary: true, write_deny: None, .. }) => {
                PrimaryStoreWrite::AllowOpened(Box::new((*store).clone()))
            }
            _ => PrimaryStoreWrite::Deny,
        }
    })
    .await
    .unwrap_or(PrimaryStoreWrite::Deny)
}

impl Plugin for Lightbulb {
    fn name(&self) -> &str {
        LIGHTBULB_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let policy = self.clone();
        let func = annotate_contract(
            Func::on(
                "lightbulb.policy",
                LIGHTBULB_EVENTS.iter().copied(),
                move |inp, state| {
                    #[cfg(feature = "store")]
                    let mut policy = policy.clone();
                    #[cfg(not(feature = "store"))]
                    let policy = policy.clone();
                    async move {
                        let dry_run = inp
                            .event
                            .meta
                            .get("dry_run")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        #[cfg(feature = "store")]
                        {
                            let mut scoped_ctx = None;
                            let mut is_shared_turn = false;
                            if let Some(c) = inp.ctx() {
                                let trusted = TrustedConfig::get_from(c);
                                match InsightsPartition::from_trusted_non_default(&trusted) {
                                    Ok(part) => {
                                        is_shared_turn = part.as_ref().is_some_and(|p| {
                                            p.trust_tier == TrustedConfig::TRUST_TIER_SHARED
                                        });
                                    }
                                    Err(_) => return Ok(Output::default()),
                                }
                                let has_ts =
                                    trusted.get("turn_store").is_some_and(|v| !v.is_null());
                                let has_stores =
                                    trusted.get("stores").is_some_and(|v| !v.is_null());
                                if has_ts || has_stores {
                                    let mut cloned = c.clone();
                                    cloned.cancel = c.cancel.child_token();
                                    is_shared_turn |=
                                        impromptu_core::tool::classify_turn_store_trust(&trusted)
                                            .is_shared();
                                    scoped_ctx = Some(Arc::new(cloned));
                                }
                            }
                            if let Some(sc) = scoped_ctx {
                                if inp.event.kind == "turn.done" && !dry_run {
                                    let cfg_path = TrustedConfig::get_from(&sc)
                                        .get("config_path")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(PathBuf::from);
                                    let pri_store = policy.store.clone();
                                    let fallback_p = policy.principal.clone();
                                    let resolved = tokio::task::spawn_blocking(move || {
                                        resolve_lightbulb_store_sync(
                                            sc,
                                            cfg_path.as_deref(),
                                            None,
                                            pri_store,
                                            fallback_p.as_deref(),
                                            is_shared_turn,
                                        )
                                    })
                                    .await
                                    .ok()
                                    .flatten();
                                    policy = match resolved {
                                        Some((st, p)) => policy.with_store(st).with_principal(p),
                                        None => policy.with_optional_store(None),
                                    };
                                } else {
                                    policy = policy.with_optional_store(None);
                                }
                            }
                        }
                        #[cfg(not(feature = "store"))]
                        if let Some(c) = inp.ctx() {
                            let trusted = impromptu_core::tool::TrustedConfig::get_from(c);
                            if InsightsPartition::from_trusted_non_default(&trusted).is_err() {
                                return Ok(Output::default());
                            }
                        }
                        let turn = inp
                            .event
                            .payload
                            .get("turn")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let agent_id = inp
                            .event
                            .meta
                            .get("agent_id")
                            .or_else(|| inp.event.payload.get("agent_id"))
                            .and_then(Value::as_str);
                        let prev = load_signals(state.as_ref()).await;
                        let eval = policy
                            .evaluate_event(
                                &inp.event.kind,
                                turn,
                                &inp.event.payload,
                                prev,
                                dry_run,
                                agent_id,
                            )
                            .await;
                        let mut out = Output::default();
                        if eval.signals_changed {
                            if let Ok(encoded) = serde_json::to_value(&eval.signals) {
                                out.state_patch
                                    .insert(STATE_LIGHTBULB_SIGNALS.to_string(), Some(encoded));
                            }
                        }
                        out.emit = eval.emit;
                        Ok(out)
                    }
                },
            )
            .with_priority(1_000_000),
            "Silent background friction/learning detector that proposes deduplicated idea Nodes",
            &[EVENT_INSIGHTS_IDEA_PROPOSED],
            &[STATE_LIGHTBULB_SIGNALS],
            &[STATE_LIGHTBULB_SIGNALS],
            &["turn"],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

#[cfg(all(test, feature = "store"))]
mod tests {
    use super::*;
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_store::adapter::StoreAccessMode;
    use impromptu_store::tools::{StoreRouter, StoreSlot};
    use impromptu_store::{in_memory_store, NodeQuery};
    use impromptu_turn::ContextTurnExt as _;

    #[tokio::test]
    async fn m1_3b_lightbulb_routes_to_origin_store_and_skips_ro_and_malformed() {
        let personal = in_memory_store();
        let team_a = in_memory_store();
        let team_b = in_memory_store();
        let router = StoreRouter::from_stores(vec![
            StoreSlot {
                alias: "personal".into(),
                store: personal.clone(),
                default_caller: Caller::new("agent:lead"),
                primary: true,
            },
            StoreSlot {
                alias: "team-a".into(),
                store: team_a.clone(),
                default_caller: Caller::new("agent:alice--lead"),
                primary: false,
            },
            StoreSlot {
                alias: "team-b".into(),
                store: team_b.clone(),
                default_caller: Caller::new("agent:alice--lead"),
                primary: false,
            },
        ])
        .unwrap()
        .with_mode("team-b", StoreAccessMode::Ro);

        let mut ctx = Context::new();
        ctx.enable_memory_state();
        ctx.extensions.insert(router);
        ctx.set_trusted(
            "stores",
            json!({
                "personal": { "primary": true, "mode": "rw", "profile": "personal" },
                "team-a": { "primary": false, "mode": "rw", "profile": "shared" },
                "team-b": { "primary": false, "mode": "ro", "profile": "shared" }
            }),
        );
        Lightbulb::default()
            .with_store(personal.clone())
            .with_principal("agent:lead")
            .register(&mut ctx)
            .unwrap();
        let q = EventQueue::default();
        let stop = CancellationToken::new();

        // 1. team-a rw turn: emits idea into team-a, never personal.
        ctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "team-a",
                "origin_profile": "shared",
                "origin_remote": true,
                "acl_hash": "sec",
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"]
            }),
        );
        for _ in 0..2 {
            ctx.dispatch_turn_event(
                Event::new("tool.done", json!({"name": "node_get", "ok": false, "error": "LB_A_ERR"})),
                1,
                &q,
                &stop,
            )
            .await
            .unwrap();
        }
        ctx.dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 1, "status": "completed"})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();

        // 2. team-b ro turn: skips writes to both team-b and personal.
        ctx.plugin_state_remove(STATE_LIGHTBULB_SIGNALS);
        ctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "team-b",
                "origin_profile": "shared",
                "origin_remote": true,
                "acl_hash": "",
                "allowed_read": ["team-b"],
                "allowed_write": []
            }),
        );
        for _ in 0..2 {
            ctx.dispatch_turn_event(
                Event::new("tool.done", json!({"name": "node_get", "ok": false, "error": "LB_B_ERR"})),
                2,
                &q,
                &stop,
            )
            .await
            .unwrap();
        }
        ctx.dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 2, "status": "completed"})),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();

        // 3. Malformed / fail-closed turn_store on turn.done: never writes to personal, returns Ok.
        ctx.plugin_state_remove(STATE_LIGHTBULB_SIGNALS);
        ctx.set_trusted(
            "turn_store",
            json!({"origin_alias": "", "origin_profile": "shared", "allowed_read": [], "allowed_write": []}),
        );
        for _ in 0..2 {
            let _ = ctx
                .dispatch_turn_event(
                    Event::new("tool.done", json!({"name": "node_get", "ok": false, "error": "LB_BAD"})),
                    3,
                    &q,
                    &stop,
                )
                .await;
        }
        ctx.dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 3, "status": "completed"})),
            3,
            &q,
            &stop,
        )
        .await
        .unwrap();

        let q_ideas = || NodeQuery { tags: vec![KIND_IDEA.into()], ..Default::default() };
        assert!(personal.node_query(q_ideas()).unwrap().is_empty(), "personal leaked team idea");
        assert_eq!(team_a.node_query(q_ideas()).unwrap().len(), 1, "team-a should receive idea");
        assert!(team_b.node_query(q_ideas()).unwrap().is_empty(), "ro team-b must stay empty");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn m1_3b_oop_tape_runtime_lightbulb_routes_over_armed_uds_and_skips_ro() {
        use crate::plugin_rpc::{run_plugin_io, InsightsEnvConfig};
        use impromptu_core::plugin::lifecycle::EventEnvelope;
        use impromptu_core::plugin::{
            EventHandleResult, EventParams, HelloParams, HelloReply, ShutdownParams,
            CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
            METHOD_PLUGIN_SHUTDOWN,
        };
        use impromptu_core::rpc::{RpcError, RpcPeer, RpcRegistry};
        use impromptu_store::{
            mint_store_auth_token, run_io_store_server_with_env, MemoryBackend, OpenedStore,
            StoreBackend, StoreOpenParams, StoreServerOpener, STORE_ADMIN_TOKEN_ENV,
            STORE_AUTH_SCOPE_ENV, STORE_PLUGIN_ROOTS_ENV,
        };
        use std::sync::atomic::{AtomicU64, Ordering};
        use tokio::io::BufReader;

        struct DirGuard(PathBuf);
        impl Drop for DirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        struct FixedOpener(Arc<dyn StoreBackend>);
        impl StoreServerOpener for FixedOpener {
            fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
                Ok(OpenedStore {
                    backend: Arc::clone(&self.0),
                    backend_name: "memory".into(),
                    path: None,
                    shared_hooks: None,
                })
            }
        }
        fn spawn_store(
            sock: &Path,
            seed: u8,
            principal: &str,
        ) -> (Store, String, tokio::task::JoinHandle<()>) {
            let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
            let store = Store::from_backend(Arc::clone(&be));
            let sec = [seed; 32];
            let tok = mint_store_auth_token(&sec, None, principal).unwrap();
            let env = BTreeMap::from([
                (STORE_ADMIN_TOKEN_ENV.to_string(), hex::encode(sec)),
                ("IMP_STORE_TARGET".to_string(), "memory".to_string()),
                ("IMP_STORE_PATH".to_string(), String::new()),
                ("IMP_CONFIG_PATH".to_string(), String::new()),
                (STORE_PLUGIN_ROOTS_ENV.to_string(), String::new()),
                (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
            ]);
            let listener = tokio::net::UnixListener::bind(sock).unwrap();
            let opener: Arc<dyn StoreServerOpener> = Arc::new(FixedOpener(be));
            let task = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (r, w) = tokio::io::split(stream);
                    let (op, ev) = (Arc::clone(&opener), env.clone());
                    tokio::spawn(async move {
                        let _ =
                            run_io_store_server_with_env("store-lb", Some("0.1.0"), op, &ev, r, w)
                                .await;
                    });
                }
            });
            (store, tok, task)
        }

        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "it-lb-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = DirGuard(dir.clone());
        let (p_sock, a_sock, b_sock) = (dir.join("p.sock"), dir.join("a.sock"), dir.join("b.sock"));
        let (personal, p_tok, p_srv) = spawn_store(&p_sock, 0x11, "agent:lead");
        let (team_a, a_tok, a_srv) = spawn_store(&a_sock, 0x22, "agent:alice--lead");
        let (team_b, b_tok, b_srv) = spawn_store(&b_sock, 0x33, "agent:alice--lead");

        let cfg = InsightsEnvConfig {
            tape_path: Some(dir.join("tape.jsonl")),
            state_dir: Some(dir.clone()),
            principal: Some("agent:lead".into()),
            ..Default::default()
        };
        let (c_in, p_in) = tokio::io::duplex(64 * 1024);
        let (p_out, c_out) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(async move { run_plugin_io(p_in, p_out, cfg).await });
        let peer = RpcPeer::spawn(BufReader::new(c_out), c_in, RpcRegistry::new());
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "agent:lead".into(),
                    runtime_id: 1,
                    granted: vec!["events.blocking".into(), "events.async".into(), "events.emit".into()],
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        let stores = json!({
            "personal": { "path": "memory", "socket": p_sock.to_string_lossy(), "auth_token": p_tok, "primary": true, "mode": "rw", "profile": "personal", "principal": "agent:lead" },
            "team-a": { "path": "memory", "socket": a_sock.to_string_lossy(), "auth_token": a_tok, "primary": false, "mode": "rw", "profile": "shared", "principal": "agent:alice--lead" },
            "team-b": { "path": "memory", "socket": b_sock.to_string_lossy(), "auth_token": b_tok, "primary": false, "mode": "ro", "profile": "shared", "principal": "agent:alice--lead" }
        });
        let run_err_turn = |turn: u64, alias: &str, profile: &str, err: &str, stores_v: Value, writable: bool| {
            let trusted = BTreeMap::from([
                ("stores".into(), stores_v),
                (
                    "turn_store".into(),
                    json!({
                        "origin_alias": alias,
                        "origin_profile": profile,
                        "origin_remote": profile == "shared",
                        "acl_hash": if alias == "team-a" { "sec" } else { "" },
                        "allowed_read": [alias],
                        "allowed_write": if writable { json!([alias]) } else { json!([]) }
                    }),
                ),
            ]);
            let (err_s, peer_ref) = (err.to_string(), &peer);
            async move {
                let _: EventHandleResult = peer_ref
                    .call_typed(
                        METHOD_EVENT_HANDLE,
                        &EventEnvelope::from_parts(
                            &EventParams { kind: "turn.start".into(), turn, payload: json!({"turn": turn}), ..Default::default() },
                            trusted.clone(),
                        ),
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                for _ in 0..2 {
                    let _: EventHandleResult = peer_ref
                        .call_typed(
                            METHOD_EVENT_HANDLE,
                            &EventParams {
                                kind: "tool.done".into(),
                                turn,
                                payload: json!({"name": "node_get", "ok": false, "error": err_s}),
                                ..Default::default()
                            },
                            None,
                            None,
                        )
                        .await
                        .unwrap();
                }
                peer_ref
                    .call_typed::<EventEnvelope, EventHandleResult>(
                        METHOD_EVENT_HANDLE,
                        &EventEnvelope::from_parts(
                            &EventParams { kind: "turn.done".into(), turn, payload: json!({"turn": turn, "status": "completed"}), ..Default::default() },
                            trusted,
                        ),
                        None,
                        None,
                    )
                    .await
                    .unwrap()
            }
        };

        // 1. Personal rw turn attaches personal store and commits only its own idea.
        let _ = run_err_turn(1, "personal", "personal", "PRI_UDS_ERR", stores.clone(), true).await;
        // 2. team-a rw turn (with personal already attached) commits only to team-a as agent:alice--lead.
        let _ = run_err_turn(2, "team-a", "shared", "TEAM_A_UDS_ERR", stores.clone(), true).await;
        // 3. team-b mode=ro skips writes even if allowed_write lists team-b.
        let _ = run_err_turn(3, "team-b", "shared", "TEAM_B_UDS_ERR", stores.clone(), true).await;
        // 4. Personal mode=ro skips writes even with personal already attached.
        let mut ro_stores = stores.clone();
        ro_stores["personal"]["mode"] = json!("ro");
        let _ = run_err_turn(4, "personal", "personal", "PRI_RO_ERR", ro_stores, false).await;

        let _ = peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
            )
            .await;
        drop(peer);
        srv.await.unwrap().unwrap();
        for t in [p_srv, a_srv, b_srv] {
            t.abort();
        }

        let q_ideas = || NodeQuery { tags: vec![KIND_IDEA.into()], ..Default::default() };
        let p_ideas = personal.node_query(q_ideas()).unwrap();
        let a_ideas = team_a.node_query(q_ideas()).unwrap();
        let b_ideas = team_b.node_query(q_ideas()).unwrap();
        assert_eq!(p_ideas.len(), 1, "personal ideas: {p_ideas:?}");
        let p_dump = json!(p_ideas).to_string();
        assert!(p_dump.contains("PRI_UDS_ERR") && !p_dump.contains("TEAM_") && !p_dump.contains("PRI_RO_ERR"));
        assert_eq!(a_ideas.len(), 1, "team-a ideas: {a_ideas:?}");
        assert_eq!(a_ideas[0].body["agent_id"], json!("agent:alice--lead"));
        let a_dump = json!(a_ideas).to_string();
        assert!(a_dump.contains("TEAM_A_UDS_ERR") && !a_dump.contains("PRI_"));
        assert!(b_ideas.is_empty(), "ro team-b must stay empty: {b_ideas:?}");
    }
}

//! `Lightbulb`: silent background friction/learning policy decoupled from the `Tape` capability.
//!
//! Contract (`name() == "lightbulb"`, Agent scope):
//! - `requires = ["turn"]`
//! - `on = ["turn.done", "tool.done", "turn.error"]`
//! - `emits = ["trace.idea_proposed"]`
//! - `state`: read/write `["lightbulb.signals"]`
//! - Never edits `messages` or the system prompt; when a [`Store`] is attached (and the event is
//!   not a `dry_run`), silently commits deduplicated `idea` Nodes (`["idea", "status:open",
//!   "scope:<scope>"]`) subject to Store-scope `AttentionCap`, and leaves the capability `Tape`
//!   completely unaffected when disabled (`[plugins.lightbulb] enabled = false`).

use impromptu_core::{Context, Event, Func, Output, Plugin, StateFn};
use impromptu_host::annotate_contract;
use impromptu_host::config::{config_path as default_config_path, try_load_config_section};
use impromptu_store::{epoch_now_ms, Caller, CommitError, CommitOp, Precondition, Store};
pub use impromptu_store::normalize_fingerprint;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const LIGHTBULB_NAME: &str = "lightbulb";
pub const LIGHTBULB_PRINCIPAL: &str = "agent:lightbulb";
pub const EVENT_TRACE_IDEA_PROPOSED: &str = "trace.idea_proposed";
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
    store: Option<Store>,
}

impl std::fmt::Debug for Lightbulb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lightbulb")
            .field("enabled", &self.enabled)
            .field("min_occurrences", &self.min_occurrences)
            .field("repeat_call_threshold", &self.repeat_call_threshold)
            .field("min_confidence", &self.min_confidence)
            .field("max_ideas_per_turn", &self.max_ideas_per_turn)
            .field("scope", &self.scope)
            .field("has_store", &self.store.is_some())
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

    pub fn with_store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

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
                EVENT_TRACE_IDEA_PROPOSED,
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
                    let policy = policy.clone();
                    async move {
                        let dry_run = inp
                            .event
                            .meta
                            .get("dry_run")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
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
            &[EVENT_TRACE_IDEA_PROPOSED],
            &[STATE_LIGHTBULB_SIGNALS],
            &[STATE_LIGHTBULB_SIGNALS],
            &["turn"],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

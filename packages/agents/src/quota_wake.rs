//! Durable, deduplicated `reset_at_ms + jitter` quota-reset one-shot auto-resume scheduler layered
//! directly on Store-backed `cron_trigger` nodes (`source_kind = "quota_reset"`).
//!
//! Safety invariants:
//! 1. **At most one active trigger per `(session_id, effective_bucket_key)`** (enforced structurally
//!    by a deterministic trigger node ID + Store `NodeVersion` CAS).
//! 2. **Bounded consecutive retry cap** (`default = 3`, configurable down to `0` to disable):
//!    once `attempts_used >= max_retries` without a successful turn, no further wake is scheduled
//!    and the record transitions to `Paused` with `stop_reason = "retry_cap_exhausted"`.
//! 3. **Zero fabricated timers / zero blind polling:** when a rate-limited turn provides no
//!    `reset_at_ms` (`None` or `<= 0`), zero triggers are created.
//! 4. **Never auto-retries `AuthRequired`, `BillingExhausted`, or `OneWayDenied`:** only quota/rate
//!    limit exhaustion (`TurnFailureCode::QuotaBlocked` or `call.rate_limited == true`) with a
//!    concrete `reset_at_ms` is eligible, and explicit user cancel, session close, or manual early
//!    resume immediately cancels any pending wake.

use crate::mcp_bridge::{
    cron_trigger_node_id, list_cron_triggers, persist_cron_trigger, CronTriggerRecord,
    CronTriggerSourceKind, CronTriggerStatus, NODE_KIND_CRON_TRIGGER,
};
use crate::usage_bridge::{effective_bucket_key, validate_bucket_key_str, UsageBridge};
use crate::wire::{AgentUsageReport, QuotaSnapshot, TurnFailure, TurnFailureCode};
use impromptu_core::state::{Caller, CommitError, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const QUOTA_RESET_SOURCE_KIND: &str = CronTriggerSourceKind::QuotaReset.as_str();
pub const QUOTA_RESET_TENANT_ID: &str = "agents";
pub const DEFAULT_QUOTA_AUTO_RESUME_MAX_RETRIES: u32 = 3;
pub const DEFAULT_QUOTA_AUTO_RESUME_MIN_JITTER_MS: u64 = 1_000;
pub const DEFAULT_QUOTA_AUTO_RESUME_MAX_JITTER_MS: u64 = 5_000;
pub const DEFAULT_QUOTA_AUTO_RESUME_PROMPT: &str =
    "Continue the interrupted task after the quota window reset.";

const CFG_BUCKET_KEY: &str = "effective_bucket_key";
const CFG_CONSTRAINT_ID: &str = "constraint_id";
const CFG_RESET_AT_MS: &str = "reset_at_ms";
const CFG_JITTER_MS: &str = "jitter_ms";
const CFG_WAKE_AT_MS: &str = "wake_at_ms";
const CFG_ATTEMPTS_USED: &str = "attempts_used";
const CFG_SCHEDULED_ATTEMPT: &str = "scheduled_attempt";
const CFG_MAX_RETRIES: &str = "max_retries";
const CFG_STOP_REASON: &str = "stop_reason";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QuotaAutoResumePolicy {
    pub enabled: bool,
    pub max_retries: u32,
    pub min_jitter_ms: u64,
    pub max_jitter_ms: u64,
    pub resume_prompt: String,
}

impl Default for QuotaAutoResumePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: DEFAULT_QUOTA_AUTO_RESUME_MAX_RETRIES,
            min_jitter_ms: DEFAULT_QUOTA_AUTO_RESUME_MIN_JITTER_MS,
            max_jitter_ms: DEFAULT_QUOTA_AUTO_RESUME_MAX_JITTER_MS,
            resume_prompt: DEFAULT_QUOTA_AUTO_RESUME_PROMPT.to_string(),
        }
    }
}

impl QuotaAutoResumePolicy {
    /// Deterministic de-synchronized jitter in `[min_jitter_ms, max(min_jitter_ms, max_jitter_ms)]`
    /// derived from `(session_id, effective_bucket_key, attempt)`.
    pub fn compute_jitter_ms(&self, session_id: &str, bucket_key: &str, attempt: u32) -> u64 {
        let lo = self.min_jitter_ms;
        let hi = self.max_jitter_ms.max(lo);
        let span = hi.saturating_sub(lo);
        if span == 0 {
            return lo;
        }
        let mut h = Sha256::new();
        h.update(b"impromptu:quota_reset_jitter:v1:");
        h.update(session_id.as_bytes());
        h.update(b"\0");
        h.update(bucket_key.as_bytes());
        h.update(b"\0");
        h.update(attempt.to_le_bytes());
        let digest = h.finalize();
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&digest[..8]);
        let sample = u64::from_le_bytes(buf);
        let offset = match span.checked_add(1) {
            Some(m) => sample % m,
            None => sample,
        };
        lo.saturating_add(offset)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QuotaAutoResumeRecord {
    pub trigger_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_id: Option<String>,
    pub effective_bucket_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraint_id: Option<String>,
    pub reset_at_ms: i64,
    pub jitter_ms: u64,
    pub wake_at_ms: i64,
    pub attempt: u32,
    pub attempts_used: u32,
    pub max_retries: u32,
    pub status: CronTriggerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_wake_error: Option<String>,
    pub updated_at_ms: i64,
}

impl QuotaAutoResumeRecord {
    pub fn from_trigger(trig: &CronTriggerRecord) -> Option<Self> {
        if trig.source_kind != CronTriggerSourceKind::QuotaReset {
            return None;
        }
        let session_id = trig.target_session_id.clone()?;
        let cfg = &trig.source_config;
        let effective_bucket_key = cfg.get(CFG_BUCKET_KEY)?.as_str()?.to_string();
        let reset_at_ms = cfg.get(CFG_RESET_AT_MS)?.as_i64()?;
        let jitter_ms = cfg.get(CFG_JITTER_MS).and_then(Value::as_u64).unwrap_or(0);
        let wake_at_ms = trig
            .next_fire_at_ms
            .or_else(|| cfg.get(CFG_WAKE_AT_MS).and_then(Value::as_i64))
            .unwrap_or_else(|| reset_at_ms.saturating_add(jitter_ms.min(i64::MAX as u64) as i64));
        let attempts_used = cfg
            .get(CFG_ATTEMPTS_USED)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let attempt = cfg
            .get(CFG_SCHEDULED_ATTEMPT)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or_else(|| attempts_used.max(1));
        let max_retries = cfg
            .get(CFG_MAX_RETRIES)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(DEFAULT_QUOTA_AUTO_RESUME_MAX_RETRIES);
        let constraint_id = cfg
            .get(CFG_CONSTRAINT_ID)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let stop_reason = cfg
            .get(CFG_STOP_REASON)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Some(Self {
            trigger_id: trig.id.clone(),
            session_id,
            agent_id: trig.target_agent_id.clone(),
            runtime_id: trig.target_runtime_id.clone(),
            effective_bucket_key,
            constraint_id,
            reset_at_ms,
            jitter_ms,
            wake_at_ms,
            attempt,
            attempts_used,
            max_retries,
            status: trig.status,
            stop_reason,
            last_fired_at_ms: trig.last_fired_at_ms,
            last_wake_error: trig.last_wake_error.clone(),
            updated_at_ms: trig.updated_at_ms,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaResetSignal {
    pub effective_bucket_key: String,
    pub constraint_id: Option<String>,
    pub reset_at_ms: i64,
}

pub struct ScheduleQuotaWakeInput<'a> {
    pub session_id: &'a str,
    pub agent_id: &'a str,
    pub runtime_id: &'a str,
    pub signal: QuotaResetSignal,
    pub prompt_override: Option<&'a str>,
    pub now_ms: i64,
}

pub fn quota_reset_trigger_name(session_id: &str, effective_bucket_key: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"impromptu:quota_reset_trigger:v1:");
    h.update(session_id.trim().as_bytes());
    h.update(b"\0");
    h.update(effective_bucket_key.trim().as_bytes());
    format!("qreset-{}", &hex::encode(h.finalize())[..24])
}

pub fn quota_reset_trigger_id(session_id: &str, effective_bucket_key: &str) -> String {
    cron_trigger_node_id(
        QUOTA_RESET_TENANT_ID,
        &quota_reset_trigger_name(session_id, effective_bucket_key),
    )
}

pub fn is_quota_reset_trigger(trig: &CronTriggerRecord) -> bool {
    trig.source_kind == CronTriggerSourceKind::QuotaReset
}

/// Returns `true` when `code` may be woken by a scheduled `quota_reset` trigger after `reset_at_ms`.
/// `AuthRequired`, `BillingExhausted`, and `OneWayDenied` are unconditionally rejected.
pub fn can_wake_failure_for_quota_reset(code: TurnFailureCode) -> bool {
    !matches!(
        code,
        TurnFailureCode::AuthRequired
            | TurnFailureCode::BillingExhausted
            | TurnFailureCode::OneWayDenied
    )
}

fn is_snapshot_exhausted(snap: &QuotaSnapshot, turn_quota_blocked: bool) -> bool {
    turn_quota_blocked
        || snap.errors_429 > 0
        || snap
            .effective_remaining_fraction()
            .is_some_and(|f| f <= 0.0)
}

/// Extracts deduplicated `(effective_bucket_key -> binding reset_at_ms)` signals from a failed
/// quota/rate-limited turn. Never fabricates a `reset_at_ms` when none was reported by the runtime.
pub fn extract_quota_reset_signals(
    runtime_id: &str,
    failure: Option<&TurnFailure>,
    usage: Option<&AgentUsageReport>,
    bridge: &UsageBridge,
    now_ms: i64,
) -> Vec<QuotaResetSignal> {
    if failure.is_some_and(|f| {
        matches!(
            f.code,
            TurnFailureCode::AuthRequired
                | TurnFailureCode::BillingExhausted
                | TurnFailureCode::OneWayDenied
        )
    }) {
        return Vec::new();
    }
    let quota_blocked = failure.is_some_and(|f| f.code == TurnFailureCode::QuotaBlocked);
    let call_rate_limited = usage.is_some_and(|u| u.call.rate_limited);
    if !quota_blocked && !call_rate_limited {
        return Vec::new();
    }

    let mut by_bucket: BTreeMap<String, QuotaResetSignal> = BTreeMap::new();
    if let Some(rep) = usage {
        for snap in &rep.quota_snapshots {
            if !is_snapshot_exhausted(snap, quota_blocked) {
                continue;
            }
            let Some(reset_ms) = snap.reset_at_ms.filter(|&r| r > 0) else {
                continue;
            };
            let Ok(bucket) = validate_bucket_key_str(&snap.bucket_key) else {
                continue;
            };
            let cid = (!snap.constraint_id.trim().is_empty())
                .then(|| snap.constraint_id.trim().to_string());
            match by_bucket.get_mut(&bucket) {
                Some(cur) if reset_ms > cur.reset_at_ms => {
                    cur.reset_at_ms = reset_ms;
                    cur.constraint_id = cid;
                }
                Some(_) => {}
                None => {
                    by_bucket.insert(
                        bucket.clone(),
                        QuotaResetSignal {
                            effective_bucket_key: bucket,
                            constraint_id: cid,
                            reset_at_ms: reset_ms,
                        },
                    );
                }
            }
        }

        // If the turn failed with QuotaBlocked and had no inline snapshot, consult an already-
        // recorded exhausted snapshot for the report's primary effective_bucket_key (never blind).
        if by_bucket.is_empty() {
            if let Ok(primary) =
                effective_bucket_key(&rep.provider_family, runtime_id, &rep.credential)
            {
                if let Some(snap) = bridge
                    .bucket_summary(&primary)
                    .and_then(|b| b.latest_quota)
                    .filter(|s| is_snapshot_exhausted(s, false))
                {
                    if let Some(reset_ms) = snap.reset_at_ms.filter(|&r| r > now_ms) {
                        let cid = (!snap.constraint_id.trim().is_empty())
                            .then(|| snap.constraint_id.trim().to_string());
                        by_bucket.insert(
                            primary.clone(),
                            QuotaResetSignal {
                                effective_bucket_key: primary,
                                constraint_id: cid,
                                reset_at_ms: reset_ms,
                            },
                        );
                    }
                }
            }
        }
    }
    by_bucket.into_values().collect()
}

/// Schedules or updates the single deduped durable one-shot `quota_reset` wake for
/// `(input.session_id, input.signal.effective_bucket_key)`. Returns `Ok(None)` when disabled,
/// `reset_at_ms <= 0`, or the consecutive retry cap has been reached.
pub fn schedule_quota_reset_wake(
    store: &dyn StoreBackend,
    caller: &Caller,
    policy: &QuotaAutoResumePolicy,
    input: ScheduleQuotaWakeInput<'_>,
) -> Result<Option<QuotaAutoResumeRecord>, String> {
    if !policy.enabled || policy.max_retries == 0 || input.signal.reset_at_ms <= 0 {
        return Ok(None);
    }
    let bucket = validate_bucket_key_str(&input.signal.effective_bucket_key)?;
    let name = quota_reset_trigger_name(input.session_id, &bucket);
    let trig_id = cron_trigger_node_id(QUOTA_RESET_TENANT_ID, &name);

    for _ in 0..8 {
        let existing_node = store
            .node_get(&trig_id)?
            .filter(|n| !n.deleted && n.has_tag(NODE_KIND_CRON_TRIGGER));
        let (expected_version, owner, prev_trig) = match &existing_node {
            Some(n) => (
                n.version,
                n.owner.clone(),
                Some(CronTriggerRecord::from_node(n)?),
            ),
            None => (0, caller.principal.clone(), None),
        };
        let prev_fire_count = prev_trig.as_ref().map_or(0, |t| t.fire_count);
        let attempts_used = prev_trig
            .as_ref()
            .and_then(|t| t.source_config.get(CFG_ATTEMPTS_USED))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);

        if attempts_used >= policy.max_retries {
            if let Some(mut exhausted) = prev_trig {
                exhausted.status = CronTriggerStatus::Paused;
                exhausted.next_fire_at_ms = None;
                exhausted
                    .source_config
                    .insert(CFG_STOP_REASON.into(), json!("retry_cap_exhausted"));
                exhausted
                    .source_config
                    .insert(CFG_MAX_RETRIES.into(), json!(policy.max_retries));
                exhausted.updated_at_ms = input.now_ms;
                match persist_cron_trigger(
                    store,
                    caller,
                    &exhausted,
                    &owner,
                    expected_version,
                    false,
                ) {
                    Ok(_) => return Ok(None),
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(e) => return Err(format!("mark quota_reset exhausted '{trig_id}': {e}")),
                }
            }
            return Ok(None);
        }

        let next_attempt = attempts_used.saturating_add(1);
        let jitter_ms = policy.compute_jitter_ms(input.session_id, &bucket, next_attempt);
        let jitter_i64 = jitter_ms.min(i64::MAX as u64) as i64;
        let base_ms = input.signal.reset_at_ms.max(input.now_ms);
        let wake_at_ms = base_ms.saturating_add(jitter_i64);

        let prompt = input
            .prompt_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                prev_trig
                    .as_ref()
                    .filter(|t| t.status == CronTriggerStatus::Active)
                    .and_then(|t| t.prompt.clone())
            })
            .unwrap_or_else(|| policy.resume_prompt.clone());

        let mut source_config = BTreeMap::new();
        source_config.insert(CFG_BUCKET_KEY.into(), json!(bucket));
        if let Some(ref cid) = input.signal.constraint_id {
            source_config.insert(CFG_CONSTRAINT_ID.into(), json!(cid));
        }
        source_config.insert(CFG_RESET_AT_MS.into(), json!(input.signal.reset_at_ms));
        source_config.insert(CFG_JITTER_MS.into(), json!(jitter_ms));
        source_config.insert(CFG_WAKE_AT_MS.into(), json!(wake_at_ms));
        source_config.insert(CFG_ATTEMPTS_USED.into(), json!(attempts_used));
        source_config.insert(CFG_SCHEDULED_ATTEMPT.into(), json!(next_attempt));
        source_config.insert(CFG_MAX_RETRIES.into(), json!(policy.max_retries));

        let rec = CronTriggerRecord {
            id: trig_id.clone(),
            tenant_id: QUOTA_RESET_TENANT_ID.into(),
            name: name.clone(),
            source_kind: CronTriggerSourceKind::QuotaReset,
            status: CronTriggerStatus::Active,
            every_secs: 0,
            cron: None,
            prompt: Some(prompt),
            max_ticks: Some(prev_fire_count.saturating_add(1)),
            signal_only: false,
            source_config,
            target_session_id: Some(input.session_id.to_string()),
            target_agent_id: Some(input.agent_id.to_string()),
            target_runtime_id: Some(input.runtime_id.to_string()),
            fire_count: prev_fire_count,
            last_fired_at_ms: prev_trig.as_ref().and_then(|t| t.last_fired_at_ms),
            next_fire_at_ms: Some(wake_at_ms),
            last_wake_error: None,
            version: expected_version,
            updated_at_ms: input.now_ms,
        };

        match persist_cron_trigger(
            store,
            caller,
            &rec,
            &owner,
            expected_version,
            expected_version == 0,
        ) {
            Ok(saved) => return Ok(QuotaAutoResumeRecord::from_trigger(&saved)),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("schedule quota_reset wake '{trig_id}': {e}")),
        }
    }
    Err(format!(
        "CAS contention scheduling quota_reset wake '{trig_id}'"
    ))
}

/// Increments `attempts_used` on a `quota_reset` trigger when it is claimed for firing.
pub(crate) fn advance_quota_reset_claim(trig: &mut CronTriggerRecord) {
    if !is_quota_reset_trigger(trig) {
        return;
    }
    let prev = trig
        .source_config
        .get(CFG_ATTEMPTS_USED)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let next = prev.saturating_add(1);
    let max = trig
        .source_config
        .get(CFG_MAX_RETRIES)
        .and_then(Value::as_u64)
        .unwrap_or(u64::from(DEFAULT_QUOTA_AUTO_RESUME_MAX_RETRIES));
    trig.source_config
        .insert(CFG_ATTEMPTS_USED.into(), json!(next));
    trig.status = CronTriggerStatus::Paused;
    trig.next_fire_at_ms = None;
    if next >= max {
        trig.source_config
            .insert(CFG_STOP_REASON.into(), json!("retry_cap_exhausted"));
    } else {
        trig.source_config
            .insert(CFG_STOP_REASON.into(), json!("fired"));
    }
}

/// Keeps a claimed `quota_reset` trigger paused (preserving its incremented `attempts_used` and
/// clearing `next_fire_at_ms`) when `resume_session` or `start_turn` fails, preventing runaway
/// immediate-retry loops on a past `next_fire_at_ms`.
pub(crate) fn mark_quota_reset_wake_failed(trig: &mut CronTriggerRecord) {
    if !is_quota_reset_trigger(trig) {
        return;
    }
    let used = trig
        .source_config
        .get(CFG_ATTEMPTS_USED)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max = trig
        .source_config
        .get(CFG_MAX_RETRIES)
        .and_then(Value::as_u64)
        .unwrap_or(u64::from(DEFAULT_QUOTA_AUTO_RESUME_MAX_RETRIES));
    trig.status = CronTriggerStatus::Paused;
    trig.next_fire_at_ms = None;
    let reason = if used >= max {
        "retry_cap_exhausted"
    } else {
        "wake_failed"
    };
    trig.source_config
        .insert(CFG_STOP_REASON.into(), json!(reason));
}

/// Cancels any active `quota_reset` triggers for `session_id` (and optionally resets the
/// consecutive retry counter, e.g. on manual early resume or successful turn completion).
pub fn cancel_session_quota_wakes(
    store: &dyn StoreBackend,
    caller: &Caller,
    session_id: &str,
    reason: &str,
    reset_attempts: bool,
    now_ms: i64,
) -> Result<usize, String> {
    let triggers = list_cron_triggers(store, Some(QUOTA_RESET_TENANT_ID), None, Some(session_id))?;
    let mut cancelled = 0usize;
    for trig in triggers {
        if !is_quota_reset_trigger(&trig) {
            continue;
        }
        let was_active = trig.status == CronTriggerStatus::Active;
        let has_attempts = trig
            .source_config
            .get(CFG_ATTEMPTS_USED)
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0;
        if !(was_active || (reset_attempts && has_attempts)) {
            continue;
        }
        for _ in 0..6 {
            let Some(node) = store
                .node_get(&trig.id)?
                .filter(|n| !n.deleted && n.has_tag(NODE_KIND_CRON_TRIGGER))
            else {
                break;
            };
            let mut cur = CronTriggerRecord::from_node(&node)?;
            let cur_active = cur.status == CronTriggerStatus::Active;
            cur.status = CronTriggerStatus::Paused;
            cur.next_fire_at_ms = None;
            if reset_attempts {
                cur.source_config.insert(CFG_ATTEMPTS_USED.into(), json!(0));
            }
            cur.source_config
                .insert(CFG_STOP_REASON.into(), json!(reason));
            cur.updated_at_ms = now_ms;
            match persist_cron_trigger(store, caller, &cur, &node.owner, node.version, false) {
                Ok(_) => {
                    if cur_active {
                        cancelled += 1;
                    }
                    break;
                }
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => return Err(format!("cancel quota_reset '{}': {e}", trig.id)),
            }
        }
    }
    Ok(cancelled)
}

pub fn list_quota_auto_resumes(
    store: &dyn StoreBackend,
    session_id: Option<&str>,
    active_only: bool,
) -> Result<Vec<QuotaAutoResumeRecord>, String> {
    let status = active_only.then_some(CronTriggerStatus::Active);
    let triggers = list_cron_triggers(store, Some(QUOTA_RESET_TENANT_ID), status, session_id)?;
    let mut out: Vec<QuotaAutoResumeRecord> = triggers
        .iter()
        .filter_map(QuotaAutoResumeRecord::from_trigger)
        .collect();
    out.sort_by(|a, b| {
        a.wake_at_ms
            .cmp(&b.wake_at_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| a.effective_bucket_key.cmp(&b.effective_bucket_key))
    });
    Ok(out)
}

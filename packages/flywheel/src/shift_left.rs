//! Idempotent `review.shift_left` & recurring incident-to-verifier ratchet subscriber.
//!
//! Consumes `review.shift_left`, `review.defect_recorded`, `review.fast_track_invalidated`,
//! canary/promote rollback traces, landing-gate blocks, and resolved `P0` `source:human_feedback`
//! tasks strictly inside `packages/flywheel/` (0 LOC in `core/`, 0 `swarm -> flywheel` dep).
//!
//! Deduplicates occurrences via CAS-guarded Store state (`flywheel:shift_left:state`), rolling
//! window, per-fingerprint cooldown, and open `audit-key:shift-left:<fingerprint>` checks,
//! proposing deterministic verifier guard tasks targeting `tools/verify/doctor.sh` / `tools/eval/`.

use crate::channel::{FLYWHEEL_CHANNEL, FLYWHEEL_CHANNEL_TAG};
use crate::cleanup::{read_node_state, read_nodes_state};
use crate::config::{FlywheelConfig, ShiftLeftConfig, TriageModeKind};
use crate::executor::ImpromptuExecutor;
use crate::landing_gate::has_tag;
use crate::promote_train::BatchTier;
use crate::triage::{
    binding_node_id, clamp_auto_self_priority, classify_self_auto_triage_risk,
    is_active_dispatched_auto_self_binding, is_local_impromptu_executor, ExecutionPhase,
    FlywheelBinding, FlywheelTriage, SelfAutoTriageInput, SelfAutoTriageRisk, SourceItem,
    SourceItemKind, TriageState, AUTO_TRIAGE_HOLD_REASON_KEY, FLYWHEEL_BINDING_PREFIX,
    FLYWHEEL_BINDING_TAG, MAX_ACTIVE_AUTO_SELF_TASKS,
};
use crate::triage_context::{
    attach_shift_left_item_context, build_shift_left_dispatch_copy, distill_incident_detail,
    distill_incident_summary, format_shift_left_headline, format_shift_left_task_description,
    is_shareable_flywheel_node, lookup_shift_left_guidance, ShiftLeftHydration, TriageContext,
    MAX_SHIFT_LEFT_REFS_PER_BINDING,
};
use impromptu_core::{Output, StateFn};
use impromptu_core::state::{normalize_tags, validate_id};
use impromptu_core::state::{
    epoch_now_ms, opt_trimmed_str, CommitOp, Handle, Node, Precondition, StoreBackend, StoreBackendExt, StoreAfterCommit,
    StoreEvent, STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const SHIFT_LEFT_GROUP_NAME: &str = "shift_left";
pub const SHIFT_LEFT_STATE_NODE_ID: &str = "flywheel:shift_left:state";
pub const SHIFT_LEFT_STATE_TAG: &str = "shift_left_state";
pub const SHIFT_LEFT_SOURCE_NAME: &str = "shift_left";
pub const METHOD_FLYWHEEL_SHIFT_LEFT_STATUS: &str = "flywheel/shift_left_status";

pub const EVENT_REVIEW_SHIFT_LEFT: &str = "review.shift_left";
pub const EVENT_REVIEW_DEFECT_RECORDED: &str = "review.defect_recorded";
pub const EVENT_REVIEW_FAST_TRACK_INVALIDATED: &str = "review.fast_track_invalidated";
pub const EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN: &str = "trace.flywheel_promote_train";
pub const EVENT_TRACE_FLYWHEEL_LANDING_BLOCKED: &str = "trace.flywheel_landing_blocked";
pub const EVENT_TRACE_FLYWHEEL_SHIFT_LEFT_PROPOSED: &str = "trace.flywheel_shift_left_proposed";

pub const AUDIT_KEY_TAG_PREFIX: &str = "audit-key:shift-left:";
const MAX_OCCURRENCES_PER_FP: usize = 64;
const MAX_FINGERPRINTS: usize = 256;
const MAX_SAMPLE_IDS: usize = 8;
const MAX_SLUG_LEN: usize = 48;
const SLUG_HASH_HEX_LEN: usize = 8;
const MAX_FAILED_TARGETS: usize = 16;

/// Normalized category of signal feeding [`ShiftLeftSubscriber`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShiftLeftSourceKind {
    ReviewShiftLeft,
    ReviewDefect,
    FastTrackEscape,
    CanaryRollback,
    LandingBlocked,
    HumanFeedbackIncident,
    HealthAxiomDrift,
}

impl ShiftLeftSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReviewShiftLeft => "review_shift_left",
            Self::ReviewDefect => "review_defect",
            Self::FastTrackEscape => "fast_track_escape",
            Self::CanaryRollback => "canary_rollback",
            Self::LandingBlocked => "landing_blocked",
            Self::HumanFeedbackIncident => "human_feedback_incident",
            Self::HealthAxiomDrift => "health_axiom_drift",
        }
    }
}

/// One distinct recorded occurrence contributing toward a shift-left fingerprint threshold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ShiftLeftOccurrence {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub ts_ms: i64,
}

/// Per-fingerprint rolling state persisted inside [`SHIFT_LEFT_STATE_NODE_ID`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ShiftLeftEntry {
    pub fingerprint: String,
    pub defect_class: String,
    pub source_kind: ShiftLeftSourceKind,
    #[serde(default)]
    pub occurrences: Vec<ShiftLeftOccurrence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_proposed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_binding_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_task_id: Option<String>,
    #[serde(default)]
    pub proposals_emitted: u64,
}

/// Durable ledger persisted on [`SHIFT_LEFT_STATE_NODE_ID`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ShiftLeftLedger {
    #[serde(default)]
    pub entries: BTreeMap<String, ShiftLeftEntry>,
}

/// Normalized incoming signal extracted from a `StoreEvent` or direct `review.shift_left` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShiftLeftSignal {
    pub fingerprint: String,
    pub defect_class: String,
    pub source_kind: ShiftLeftSourceKind,
    pub occurrences: Vec<ShiftLeftOccurrence>,
    /// Minimum threshold requested by upstream rollup (if any); effective threshold is
    /// `max(cfg.shift_left.min_occurrences, signal_min_threshold)`.
    pub signal_min_threshold: usize,
    /// Optional explicit sample count from `review.shift_left` (must still have `>= threshold`).
    pub reported_count: Option<usize>,
    /// Optional `shift_left` gate boolean from `review.shift_left` (`Some(false)` stays silent).
    pub explicit_shift_left_flag: Option<bool>,
    pub detail_summary: Option<String>,
}

/// Proposal metadata returned/emitted when a recurring defect class crosses threshold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ShiftLeftProposal {
    pub fingerprint: String,
    pub audit_key: String,
    pub defect_class: String,
    pub source_kind: ShiftLeftSourceKind,
    pub count: usize,
    pub threshold: usize,
    pub binding_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub auto_accepted: bool,
    pub sample_task_ids: Vec<String>,
    pub sample_review_ids: Vec<String>,
    pub target_paths: Vec<String>,
    pub proposed_at_ms: i64,
}

/// Read-only snapshot returned by `flywheel/shift_left_status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ShiftLeftStatusReport {
    pub enabled: bool,
    pub min_occurrences: usize,
    pub window_ms: i64,
    pub cooldown_ms: i64,
    pub tracked_fingerprints: usize,
    pub total_proposals_emitted: u64,
    pub entries: Vec<ShiftLeftEntry>,
}

fn slugify_unbounded(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if matches!(ch, '_' | '-' | ':' | '.' | '/' | ' ') && !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    out.trim_matches('_').to_string()
}

fn slugify_token(raw: &str) -> String {
    let trimmed = slugify_unbounded(raw);
    if trimmed.len() > MAX_SLUG_LEN {
        trimmed.chars().take(MAX_SLUG_LEN).collect()
    } else {
        trimmed
    }
}

fn short_sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

fn cap_slug_with_hash(slug: &str, canonical_key: &str) -> String {
    let hash = short_sha256_hex(canonical_key);
    let max_prefix = MAX_SLUG_LEN - SLUG_HASH_HEX_LEN - 1;
    let head = if slug.len() > max_prefix {
        slug[..max_prefix].trim_end_matches('_')
    } else {
        slug.trim_end_matches('_')
    };
    if head.is_empty() {
        hash
    } else {
        format!("{head}_{hash}")
    }
}

fn slugify_bounded(raw: &str, canonical_key: &str) -> String {
    let slug = slugify_unbounded(raw);
    if slug.len() <= MAX_SLUG_LEN {
        slug
    } else {
        cap_slug_with_hash(&slug, canonical_key)
    }
}

fn is_bare_batch_tier(slug: &str) -> bool {
    slug == BatchTier::DocsOnly.as_str()
        || slug == BatchTier::UiOnly.as_str()
        || slug == BatchTier::Binary.as_str()
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|x| opt_trimmed_str(x.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_ts_ms(raw: Option<i64>, fallback: i64) -> i64 {
    raw.filter(|&t| t > 0).unwrap_or(fallback)
}

fn parse_direct_review_shift_left(
    payload: &Value,
    target: &str,
    fallback_ts_ms: i64,
) -> Option<ShiftLeftSignal> {
    let raw_class = opt_trimmed_str(payload.get("defect_class").and_then(Value::as_str))?;
    let defect_class = slugify_token(raw_class);
    if defect_class.is_empty() {
        return None;
    }
    let explicit_flag = payload.get("shift_left").and_then(Value::as_bool);
    let reported_count = payload
        .get("count")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let threshold = payload
        .get("threshold")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(2)
        .max(2);
    let ts_ms = normalize_ts_ms(
        payload.get("last_seen_ms").and_then(Value::as_i64),
        fallback_ts_ms,
    );
    let task_ids = str_list(payload.get("task_ids"));
    let review_ids = str_list(payload.get("review_ids"));
    let reviewers = str_list(payload.get("reviewers"));
    let trigger_task = opt_trimmed_str(payload.get("trigger_task_id").and_then(Value::as_str))
        .map(str::to_string);
    let trigger_review = opt_trimmed_str(payload.get("trigger_review_id").and_then(Value::as_str))
        .map(str::to_string);
    let trigger_reviewer =
        opt_trimmed_str(payload.get("trigger_reviewer").and_then(Value::as_str))
            .map(str::to_string);

    let mut occurrences = Vec::new();
    let max_len = task_ids.len().max(review_ids.len());
    for idx in 0..max_len {
        let tid = task_ids.get(idx).cloned().or_else(|| trigger_task.clone());
        let rid = review_ids.get(idx).cloned();
        let rev = reviewers.get(idx).cloned().or_else(|| trigger_reviewer.clone());
        let key = match (&tid, &rid) {
            (Some(t), Some(r)) => format!("shift-left:{defect_class}:{t}:{r}"),
            (Some(t), None) => format!("shift-left:{defect_class}:{t}"),
            (None, Some(r)) => format!("shift-left:{defect_class}:{r}"),
            (None, None) => format!("shift-left:{defect_class}:idx-{idx}"),
        };
        occurrences.push(ShiftLeftOccurrence {
            key,
            task_id: tid,
            review_id: rid,
            actor: rev,
            summary: None,
            ts_ms,
        });
    }
    if let Some(ref tid) = trigger_task {
        let key = match &trigger_review {
            Some(rid) => format!("shift-left:{defect_class}:{tid}:{rid}"),
            None => format!("shift-left:{defect_class}:{tid}"),
        };
        if !occurrences.iter().any(|o| o.key == key) {
            occurrences.push(ShiftLeftOccurrence {
                key,
                task_id: Some(tid.clone()),
                review_id: trigger_review,
                actor: trigger_reviewer,
                summary: None,
                ts_ms,
            });
        }
    } else if occurrences.is_empty() && !target.trim().is_empty() {
        occurrences.push(ShiftLeftOccurrence {
            key: format!("shift-left:{defect_class}:{}", target.trim()),
            task_id: None,
            review_id: None,
            actor: trigger_reviewer,
            summary: None,
            ts_ms,
        });
    }

    Some(ShiftLeftSignal {
        fingerprint: format!("defect:{defect_class}"),
        defect_class,
        source_kind: ShiftLeftSourceKind::ReviewShiftLeft,
        occurrences,
        signal_min_threshold: threshold,
        reported_count,
        explicit_shift_left_flag: explicit_flag,
        detail_summary: None,
    })
}

fn parse_review_defect_recorded(
    ev: &StoreEvent,
    fallback_ts_ms: i64,
) -> Option<ShiftLeftSignal> {
    let p = &ev.payload;
    if p.get("duplicate").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if let Some(verdict) = opt_trimmed_str(p.get("verdict").and_then(Value::as_str)) {
        if !verdict.eq_ignore_ascii_case("changes") {
            return None;
        }
    }
    let raw_class = opt_trimmed_str(p.get("defect_class").and_then(Value::as_str))?;
    let defect_class = slugify_token(raw_class);
    if defect_class.is_empty() {
        return None;
    }
    let task_id = opt_trimmed_str(p.get("task_id").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(Some(ev.target.as_str())))
        .map(str::to_string);
    let review_id =
        opt_trimmed_str(p.get("review_id").and_then(Value::as_str)).map(str::to_string);
    let reviewer = opt_trimmed_str(p.get("reviewer").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(Some(ev.actor.as_str())))
        .map(str::to_string);
    let task_rev = opt_trimmed_str(p.get("task_revision").and_then(Value::as_str)).unwrap_or("v0");
    let ts_ms = normalize_ts_ms(p.get("created_ms").and_then(Value::as_i64), fallback_ts_ms);
    let key = format!(
        "defect:{defect_class}:{}:{}:{}",
        task_id.as_deref().unwrap_or("unknown"),
        reviewer.as_deref().unwrap_or("unknown"),
        task_rev
    );
    Some(ShiftLeftSignal {
        fingerprint: format!("defect:{defect_class}"),
        defect_class,
        source_kind: ShiftLeftSourceKind::ReviewDefect,
        occurrences: vec![ShiftLeftOccurrence {
            key,
            task_id,
            review_id,
            actor: reviewer,
            summary: None,
            ts_ms,
        }],
        signal_min_threshold: 2,
        reported_count: None,
        explicit_shift_left_flag: None,
        detail_summary: None,
    })
}

fn parse_fast_track_invalidated(
    ev: &StoreEvent,
    fallback_ts_ms: i64,
) -> Option<ShiftLeftSignal> {
    let p = &ev.payload;
    let task_id = opt_trimmed_str(p.get("task_id").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(Some(ev.target.as_str())))
        .map(str::to_string);
    let change_id =
        opt_trimmed_str(p.get("change_id").and_then(Value::as_str)).unwrap_or("unknown");
    let scope = opt_trimmed_str(p.get("scope").and_then(Value::as_str))
        .map(slugify_token)
        .filter(|s| !s.is_empty());
    let (fp, cls) = match scope {
        Some(sc) => (
            format!("incident:fast_track_escape:{sc}"),
            format!("fast_track_escape_{sc}"),
        ),
        None => (
            "incident:fast_track_escape".to_string(),
            "fast_track_escape".to_string(),
        ),
    };
    let key = format!(
        "ft-inv:{}:{}",
        task_id.as_deref().unwrap_or("unknown"),
        change_id
    );
    let reason = opt_trimmed_str(p.get("reason").and_then(Value::as_str)).map(str::to_string);
    let summary = reason.as_deref().and_then(distill_incident_summary);
    Some(ShiftLeftSignal {
        fingerprint: fp,
        defect_class: cls,
        source_kind: ShiftLeftSourceKind::FastTrackEscape,
        occurrences: vec![ShiftLeftOccurrence {
            key,
            task_id,
            review_id: None,
            actor: opt_trimmed_str(Some(ev.actor.as_str())).map(str::to_string),
            summary,
            ts_ms: fallback_ts_ms,
        }],
        signal_min_threshold: 2,
        reported_count: None,
        explicit_shift_left_flag: None,
        detail_summary: reason,
    })
}

/// Structured failure attribution derived from a promotion or canary error message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromoteFailureClass {
    /// Deterministic `<= 48`-char slug identifying the failure class, or `None` when the error
    /// carries no recognizable target, gate, or stage-exit signature.
    pub culprit_class: Option<String>,
    /// Sorted, deduplicated normalized failing test/build targets (capped at 16 entries).
    pub failed_targets: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FailedTargetKind {
    Test,
    Timeout,
    Build,
}

impl FailedTargetKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Timeout => "timeout",
            Self::Build => "build",
        }
    }
}

fn iter_error_lines(raw: &str) -> impl Iterator<Item = &str> {
    raw.split('\n')
        .flat_map(|line| line.split("\\n"))
        .map(|seg| seg.trim_end_matches('\r').trim_end_matches("\\r").trim())
        .filter(|seg| !seg.is_empty())
}

fn unwrap_error_line(line: &str) -> &str {
    let s = line
        .strip_prefix("Error:")
        .map(|rest| rest.trim_start().trim_start_matches('"'))
        .unwrap_or(line)
        .trim();
    s.strip_suffix("\\\"")
        .or_else(|| s.strip_suffix('"'))
        .unwrap_or(s)
        .trim()
}

fn normalize_build_label(tok: &str) -> Option<String> {
    let after_slashes = if let Some(rest) = tok.strip_prefix("//") {
        rest
    } else {
        let rest = tok.strip_prefix('@')?;
        let (repo, after) = rest.split_once("//")?;
        if repo.is_empty()
            || !repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
        {
            return None;
        }
        after
    };
    let (pkg, name) = after_slashes.split_once(':')?;
    let valid_part = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'+'))
    };
    if name.is_empty() || name == "..." || !valid_part(pkg) || !valid_part(name) {
        return None;
    }
    let segs: Vec<&str> = pkg.split('/').filter(|s| !s.is_empty()).collect();
    if segs.iter().any(|&s| matches!(s, "." | ".." | "...")) {
        return None;
    }
    let rel_segs = match segs.iter().position(|&s| s == "impromptu") {
        Some(pos) => &segs[pos + 1..],
        None => &segs[..],
    };
    if rel_segs.is_empty() {
        Some(name.to_string())
    } else {
        Some(format!("{}:{name}", rel_segs.join("/")))
    }
}

fn parse_build_label_failure(line: &str) -> Option<(String, FailedTargetKind)> {
    let s = unwrap_error_line(line);
    if let Some(rest) = s.strip_prefix("FAIL:") {
        let tok = rest.split_whitespace().next()?;
        return normalize_build_label(tok).map(|label| (label, FailedTargetKind::Test));
    }
    let mut parts = s.split_whitespace();
    let label = normalize_build_label(parts.next()?)?;
    let mut status = parts.next()?;
    if status == "(cached)" {
        status = parts.next()?;
    }
    match status.trim_end_matches([',', ';', '.']) {
        "FAILED" => {
            let is_build = parts.next() == Some("TO")
                && parts
                    .next()
                    .is_some_and(|w| w.trim_end_matches([',', ';', '.']) == "BUILD");
            let kind = if is_build {
                FailedTargetKind::Build
            } else {
                FailedTargetKind::Test
            };
            Some((label, kind))
        }
        "TIMEOUT" => Some((label, FailedTargetKind::Timeout)),
        _ => None,
    }
}

fn parse_libtest_failure(line: &str) -> Option<String> {
    let s = unwrap_error_line(line);
    let rest = s.strip_prefix("test ")?;
    let before = rest.strip_suffix("... FAILED")?.trim();
    let name = before.strip_suffix("- should panic").unwrap_or(before).trim();
    if name.is_empty() || name.starts_with("result:") || slugify_unbounded(name).is_empty() {
        return None;
    }
    Some(name.to_string())
}

fn format_target_class(prefix: &str, canonical: &str) -> String {
    let full_key = format!("{prefix}:{canonical}");
    let full_slug = slugify_unbounded(&full_key);
    if full_slug.len() <= MAX_SLUG_LEN {
        return full_slug;
    }
    let short_target = if !canonical.contains("::") {
        if let Some((pkg, name)) = canonical.split_once(':') {
            let segs: Vec<&str> = pkg.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() > 2 {
                format!("{}:{name}", segs[segs.len() - 2..].join("/"))
            } else {
                canonical.to_string()
            }
        } else {
            canonical.to_string()
        }
    } else {
        canonical.to_string()
    };
    let short_slug = slugify_unbounded(&format!("{prefix}:{short_target}"));
    cap_slug_with_hash(&short_slug, &full_key)
}

fn classify_failed_targets(targets: &BTreeMap<String, FailedTargetKind>) -> Option<String> {
    if targets.is_empty() {
        return None;
    }
    if targets.len() == 1 {
        let (target, kind) = targets.iter().next()?;
        return Some(format_target_class(kind.prefix(), target));
    }
    let prefix = if targets.values().all(|&k| k == FailedTargetKind::Build) {
        FailedTargetKind::Build.prefix()
    } else if targets.values().all(|&k| k == FailedTargetKind::Timeout) {
        FailedTargetKind::Timeout.prefix()
    } else {
        FailedTargetKind::Test.prefix()
    };
    let mut canonical = String::new();
    for (target, kind) in targets {
        canonical.push_str(kind.prefix());
        canonical.push(':');
        canonical.push_str(target);
        canonical.push('\n');
    }
    Some(format!(
        "{prefix}_multi_{}_{}",
        targets.len(),
        short_sha256_hex(&canonical)
    ))
}

fn parse_stage_prefix(raw: &str) -> (Option<String>, &str) {
    let trimmed = raw.trim_start();
    let Some((stage, rest)) = trimmed.split_once(' ') else {
        return (None, trimmed);
    };
    if stage.is_empty()
        || !stage
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return (None, trimmed);
    }
    if let Some(after_exited) = rest.strip_prefix("exited ") {
        if let Some((code, body)) = after_exited.split_once(':') {
            let code = code.trim();
            let digits = code.strip_prefix('-').unwrap_or(code);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                let code_slug = code.replace('-', "neg");
                let raw_cls = format!("{stage}_exit_{code_slug}");
                return (Some(slugify_bounded(&raw_cls, &raw_cls)), body.trim_start());
            }
        }
    }
    if let Some(after_run) = rest.strip_prefix("failed to run ") {
        let raw_cls = format!("{stage}_spawn_failed");
        return (Some(slugify_bounded(&raw_cls, &raw_cls)), after_run.trim_start());
    }
    (None, trimmed)
}

fn extract_error_body(after_stage: &str) -> &str {
    let mut offset = 0;
    for line in after_stage.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("Error:")
            || trimmed.starts_with("error:")
            || trimmed.starts_with("error[")
        {
            let lead = line.len() - trimmed.len();
            return &after_stage[offset + lead..];
        }
        offset += line.len();
    }
    after_stage
}

const HEALTH_PROBE_ENDPOINTS: &[&str] = &[
    "/healthz",
    "/readyz",
    "/api/state",
    "/api/models",
    "/api/models/catalog",
];

fn contains_probe_endpoint(low: &str, endpoint: &str) -> bool {
    let bytes = low.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = low[search_from..].find(endpoint) {
        let start = search_from + rel;
        let end = start + endpoint.len();
        let right_ok = bytes.get(end).is_none_or(|b| {
            !(b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
        });
        let left_ok = if start == 0 {
            true
        } else {
            let prev = bytes[start - 1];
            if !(prev.is_ascii_alphanumeric()
                || matches!(prev, b'/' | b'_' | b'-' | b'.' | b':' | b']'))
            {
                true
            } else {
                let tok_start = low[..start]
                    .rfind(|c: char| {
                        c.is_ascii_whitespace()
                            || matches!(c, '(' | '"' | '\'' | '`' | ',' | ';' | '=')
                    })
                    .map_or(0, |i| i + 1);
                let prefix = low[tok_start..start].trim_start_matches('[');
                prefix.starts_with("http://") || prefix.starts_with("https://")
            }
        };
        if left_ok && right_ok {
            return true;
        }
        search_from = start + 1;
    }
    false
}

fn contains_probe_failure_phrase(low: &str) -> bool {
    if low.contains("failed health probe") {
        return true;
    }
    let bytes = low.as_bytes();
    for phrase in ["probe failed", "probes failed"] {
        let mut search_from = 0;
        while let Some(rel) = low[search_from..].find(phrase) {
            let start = search_from + rel;
            let left_ok = start == 0
                || !matches!(bytes[start - 1], b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
            if left_ok {
                return true;
            }
            search_from = start + 1;
        }
    }
    false
}

fn parse_probe_http_failure(probe_low: &str) -> Option<String> {
    const NEEDLE: &str = " returned ";
    let mut search_from = 0;
    while let Some(rel) = probe_low[search_from..].find(NEEDLE) {
        let pos = search_from + rel;
        let after = &probe_low[pos + NEEDLE.len()..];
        search_from = pos + NEEDLE.len();
        let Some(code_rest) = after
            .strip_prefix("http ")
            .or_else(|| after.strip_prefix("unexpected http "))
        else {
            continue;
        };
        let code_bytes = code_rest.as_bytes();
        if code_bytes.len() < 3
            || !code_bytes[..3].iter().all(u8::is_ascii_digit)
            || code_bytes.get(3).is_some_and(u8::is_ascii_digit)
        {
            continue;
        }
        let Ok(status) = code_rest[..3].parse::<u16>() else {
            continue;
        };
        if !(100..=599).contains(&status) || (200..300).contains(&status) {
            continue;
        }
        let Some(raw_target) = probe_low[..pos].split_whitespace().next_back() else {
            continue;
        };
        let target = raw_target
            .trim_start_matches(['(', '[', '"', '\'', '`', '\\'])
            .trim_end_matches(['"', '\'', '`']);
        let target_no_query = target.split(['?', '#']).next().unwrap_or("");
        let path = if let Some(rest) = target_no_query
            .strip_prefix("http://")
            .or_else(|| target_no_query.strip_prefix("https://"))
        {
            rest.find('/').map_or("/", |slash| &rest[slash..])
        } else if target_no_query.starts_with('/') {
            target_no_query
        } else {
            continue;
        };
        let trimmed = path.trim_end_matches('/');
        let canonical_path = if trimmed.is_empty() { "/" } else { trimmed };
        let route_slug = if canonical_path == "/" {
            "root".to_string()
        } else {
            slugify_unbounded(canonical_path)
        };
        if route_slug.is_empty() {
            continue;
        }
        let raw_cls = format!("health_probe_{status}_{route_slug}");
        let canonical_key = format!("health_probe:{status}:{canonical_path}");
        return Some(slugify_bounded(&raw_cls, &canonical_key));
    }
    None
}

/// Returns `true` when `msg` reports a transient `ETXTBSY` / `Text file busy` exec error.
pub(crate) fn is_exec_file_busy(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    low.contains("text file busy") || low.contains("etxtbsy") || low.contains("(os error 26)")
}

fn classify_error_body(body: &str) -> Option<String> {
    let low = body.to_ascii_lowercase();
    let first_line = iter_error_lines(body)
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if is_exec_file_busy(&low) {
        return Some("exec_file_busy".to_string());
    }
    if low.contains("unexpected argument")
        || low.contains("unrecognized subcommand")
        || low.contains("unknown option")
        || low.contains("required arguments were not provided")
    {
        return Some("cli_arg_error".to_string());
    }
    if first_line.contains("pre_push_audit.sh") || low.contains("[oss-denylist]") {
        return Some("gate_pre_push_audit".to_string());
    }
    if first_line.contains("doctor.sh")
        || low.contains("[commit-before-ratchet]")
        || low.contains("[typed-edge-writes]")
        || low.contains("[role-prompt-budget]")
        || low.contains("[stock-prompt-ban]")
    {
        return Some("gate_doctor".to_string());
    }
    if first_line.contains("build_frontend.sh") {
        return Some("gate_frontend_build".to_string());
    }
    let probe_low = low
        .split_once("server log tail:")
        .map_or(low.as_str(), |(head, _)| head);
    if probe_low.contains("ui probes failed")
        || probe_low.contains("ui probe failed")
        || probe_low.contains("ui asset probe failed")
        || probe_low.contains("ui asset probes failed")
    {
        return Some("ui_probe_failed".to_string());
    }
    let has_probe_endpoint = HEALTH_PROBE_ENDPOINTS
        .iter()
        .any(|ep| contains_probe_endpoint(probe_low, ep));
    let has_probe_failure = probe_low.contains("failed")
        || probe_low.contains("ok=false")
        || probe_low.contains("unhealthy")
        || probe_low.contains("returned ")
        || probe_low.contains("still warming")
        || probe_low.contains("response missing ")
        || probe_low.contains("not a json object")
        || probe_low.contains("invalid ");
    if contains_probe_failure_phrase(probe_low) || (has_probe_endpoint && has_probe_failure) {
        return Some(
            parse_probe_http_failure(probe_low)
                .unwrap_or_else(|| "health_probe_failed".to_string()),
        );
    }
    if low.contains("restart failed") {
        return Some("restart_failed".to_string());
    }
    if low.contains("panicked at") || low.contains("task panicked") {
        return Some("panic".to_string());
    }
    if low.contains("build failed")
        || low.contains("failed to build")
        || low.contains("could not compile")
        || low.contains("build did not complete successfully")
    {
        return Some("build_failed".to_string());
    }
    if low.contains("tests failed")
        || low.contains("test failed")
        || low.contains("test result: failed")
    {
        return Some("tests_failed".to_string());
    }
    if low.contains("timed out") || low.contains("deadline exceeded") {
        return Some("timeout".to_string());
    }
    None
}

/// Extracts a deterministic failure class and normalized failing targets from a promotion or
/// canary error string (handling both literal newlines and escaped `\n` inside debug-formatted
/// `Error: "..."` payloads).
///
/// Build-label targets (`//pkg:target`) take precedence over individual libtest lines when both
/// appear so fingerprints stay stable when test-output tails are truncated.
pub fn classify_promote_failure(error: &str) -> PromoteFailureClass {
    let (stage_fallback, after_stage) = parse_stage_prefix(error);
    let mut label_targets: BTreeMap<String, FailedTargetKind> = BTreeMap::new();
    let mut libtest_targets: BTreeMap<String, FailedTargetKind> = BTreeMap::new();
    for line in iter_error_lines(after_stage) {
        if let Some((label, kind)) = parse_build_label_failure(line) {
            label_targets
                .entry(label)
                .and_modify(|cur| *cur = (*cur).max(kind))
                .or_insert(kind);
        } else if let Some(name) = parse_libtest_failure(line) {
            libtest_targets.insert(name, FailedTargetKind::Test);
        }
    }
    let targets = if !label_targets.is_empty() {
        label_targets
    } else {
        libtest_targets
    };
    if let Some(culprit_class) = classify_failed_targets(&targets) {
        let failed_targets = targets.into_keys().take(MAX_FAILED_TARGETS).collect();
        return PromoteFailureClass {
            culprit_class: Some(culprit_class),
            failed_targets,
        };
    }

    let body = extract_error_body(after_stage);
    let culprit_class = classify_error_body(body).or(stage_fallback);
    PromoteFailureClass {
        culprit_class,
        failed_targets: Vec::new(),
    }
}

fn non_tier_slug(raw: Option<&str>) -> Option<String> {
    let s = opt_trimmed_str(raw)?;
    let slug = slugify_bounded(s, s);
    (!slug.is_empty() && !is_bare_batch_tier(&slug)).then_some(slug)
}

fn classify_payload_failed_targets(value: Option<&Value>) -> Option<String> {
    let mut targets = BTreeMap::new();
    for raw in str_list(value) {
        if let Some(label) = normalize_build_label(&raw) {
            targets.insert(label, FailedTargetKind::Test);
        } else if !slugify_unbounded(&raw).is_empty() {
            targets.insert(raw, FailedTargetKind::Test);
        }
    }
    classify_failed_targets(&targets)
}

fn parse_positive_ascii_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&n| n > 0)
}

/// Extracts the positive numeric revision from a canonical `promote-rb:rev:<u64>` or legacy
/// persisted `promote-rb:<task>:<u64>` rollback occurrence key so deferred tail probes and
/// `canary_failed` -> `bisect_culprit` transitions on the same culprit revision deduplicate once,
/// without collapsing colon-containing string revisions (e.g. `abc:1` vs `def:1`) or `seq-*` keys.
fn promote_rb_numeric_rev(occ: &ShiftLeftOccurrence) -> Option<u64> {
    if let Some(rev) = occ.key.strip_prefix("promote-rb:rev:") {
        return parse_positive_ascii_u64(rev);
    }
    let rest = occ.key.strip_prefix("promote-rb:")?;
    let task = occ.task_id.as_deref().unwrap_or("unknown");
    let rev = rest
        .strip_prefix(task)
        .and_then(|s| s.strip_prefix(':'))
        .or_else(|| rest.split_once(':').map(|(_, r)| r))?;
    parse_positive_ascii_u64(rev)
}

fn parse_promote_train_rollback(
    ev: &StoreEvent,
    fallback_ts_ms: i64,
) -> Option<ShiftLeftSignal> {
    let p = &ev.payload;
    let outcome = opt_trimmed_str(p.get("outcome").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(p.get("event").and_then(Value::as_str)))
        .or_else(|| opt_trimmed_str(p.get("status").and_then(Value::as_str)))
        .unwrap_or("");
    let low = outcome.to_ascii_lowercase();
    let is_rollback = p.get("rollback").and_then(Value::as_bool) == Some(true)
        || p.get("canary_failed").and_then(Value::as_bool) == Some(true)
        || matches!(
            low.as_str(),
            "rollback" | "canary_failed" | "bisect_culprit" | "promote_failed" | "lkg_rollback"
        )
        || low.contains("rollback")
        || low.contains("canary_fail");
    if !is_rollback {
        return None;
    }
    let error_str = opt_trimmed_str(p.get("error").and_then(Value::as_str));
    let reason_str = opt_trimmed_str(p.get("reason").and_then(Value::as_str));
    let cls = non_tier_slug(p.get("culprit_class").and_then(Value::as_str))
        .or_else(|| classify_payload_failed_targets(p.get("failed_targets")))
        .or_else(|| non_tier_slug(reason_str))
        .or_else(|| error_str.and_then(|err| classify_promote_failure(err).culprit_class))
        .or_else(|| {
            opt_trimmed_str(p.get("tier").and_then(Value::as_str))
                .map(slugify_token)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "canary_rollback".to_string());
    let task_id = opt_trimmed_str(p.get("culprit_task_id").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(p.get("task_id").and_then(Value::as_str)))
        .map(str::to_string)
        .or_else(|| {
            p.get("task_ids")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find_map(|v| opt_trimmed_str(v.as_str())))
                .map(str::to_string)
        })
        .or_else(|| opt_trimmed_str(Some(ev.target.as_str())).map(str::to_string));
    // Key by culprit/blocked-culprit revision before target_rev/rev so deferred tail probes behind
    // one unfixed culprit (and canary_failed -> bisect_culprit on the same rev) count once per
    // fingerprint instead of double-counting innocent queued tasks.
    let resolved_rev = ["culprit_cl", "blocked_culprit_cl", "target_rev", "rev"]
        .into_iter()
        .find_map(|field| p.get(field).and_then(Value::as_u64).filter(|&n| n > 0))
        .map(|n| n.to_string())
        .or_else(|| opt_trimmed_str(p.get("rev").and_then(Value::as_str)).map(str::to_string));
    let key = match resolved_rev {
        Some(rev) => format!("promote-rb:rev:{rev}"),
        None => format!(
            "promote-rb:{}:seq-{}",
            task_id.as_deref().unwrap_or("unknown"),
            ev.seq
        ),
    };
    let detail = error_str.or(reason_str).map(str::to_string);
    let summary = detail.as_deref().and_then(distill_incident_summary);
    Some(ShiftLeftSignal {
        fingerprint: format!("incident:canary_rollback:{cls}"),
        defect_class: format!("canary_rollback_{cls}"),
        source_kind: ShiftLeftSourceKind::CanaryRollback,
        occurrences: vec![ShiftLeftOccurrence {
            key,
            task_id,
            review_id: None,
            actor: opt_trimmed_str(Some(ev.actor.as_str())).map(str::to_string),
            summary,
            ts_ms: fallback_ts_ms,
        }],
        signal_min_threshold: 2,
        reported_count: None,
        explicit_shift_left_flag: None,
        detail_summary: detail,
    })
}

/// Explicit trace hook for `trace.flywheel_landing_blocked` events (emitted by callers or
/// explicit landing-gate instrumentation; `LandingGate::on_before` currently vetoes synchronously).
fn parse_landing_blocked(
    ev: &StoreEvent,
    fallback_ts_ms: i64,
) -> Option<ShiftLeftSignal> {
    let p = &ev.payload;
    let gate_raw = opt_trimmed_str(p.get("gate").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(p.get("reason").and_then(Value::as_str)))
        .unwrap_or("landing_gate");
    let cls_slug = slugify_token(gate_raw);
    let cls = if cls_slug.is_empty() {
        "landing_gate".to_string()
    } else {
        cls_slug
    };
    let task_id = opt_trimmed_str(p.get("task_id").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(Some(ev.target.as_str())))
        .map(str::to_string);
    let key = format!(
        "landing-blk:{}:{}",
        task_id.as_deref().unwrap_or("unknown"),
        cls
    );
    let detail = opt_trimmed_str(p.get("detail").and_then(Value::as_str))
        .or_else(|| opt_trimmed_str(p.get("reason").and_then(Value::as_str)))
        .map(str::to_string);
    let summary = detail.as_deref().and_then(distill_incident_summary);
    Some(ShiftLeftSignal {
        fingerprint: format!("incident:landing_blocked:{cls}"),
        defect_class: format!("landing_blocked_{cls}"),
        source_kind: ShiftLeftSourceKind::LandingBlocked,
        occurrences: vec![ShiftLeftOccurrence {
            key,
            task_id,
            review_id: None,
            actor: opt_trimmed_str(Some(ev.actor.as_str())).map(str::to_string),
            summary,
            ts_ms: fallback_ts_ms,
        }],
        signal_min_threshold: 2,
        reported_count: None,
        explicit_shift_left_flag: None,
        detail_summary: detail,
    })
}

/// Promotes recurring (`>= 2` distinct close-and-reintroduce occurrences) coordination-axiom,
/// typed-DAG, and skill/prompt health regressions from `trace.flywheel_health` into deduplicated
/// shift-left verifier-guard proposals. Emits one signal per violated rule keyed by
/// `(suite_id, rule_id, occurrence)` so concurrent failing rules never shadow each other and
/// repeated polls while a single occurrence remains open never emit duplicate noise.
fn parse_health_axiom_drift(ev: &StoreEvent, fallback_ts_ms: i64) -> Vec<ShiftLeftSignal> {
    let p = &ev.payload;
    if p.get("report_kind").and_then(Value::as_str)
        != Some(crate::coordination_health::COORDINATION_AXIOMS_KIND)
        || p.get("status").and_then(Value::as_str) != Some("fail")
    {
        return Vec::new();
    }
    let suite_raw = opt_trimmed_str(p.get("suite_id").and_then(Value::as_str))
        .unwrap_or(crate::coordination_health::COORDINATION_AXIOMS_SUITE_ID);
    let suite_slug = {
        let s = slugify_token(suite_raw);
        if s.is_empty() {
            "coordination_axioms".to_string()
        } else {
            s
        }
    };
    let Some(rule_map) = p.get("error_rule_occurrences").and_then(Value::as_object) else {
        return Vec::new();
    };
    let actor = opt_trimmed_str(Some(ev.actor.as_str())).map(str::to_string);
    let mut entries: Vec<(&str, String, u64)> = rule_map
        .iter()
        .filter_map(|(k, v)| {
            let occ = v.as_u64().filter(|&n| n >= 1)?;
            let slug = slugify_token(k);
            if slug.is_empty() {
                return None;
            }
            Some((k.as_str(), slug, occ))
        })
        .collect();
    entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
    entries
        .into_iter()
        .map(|(rule_raw, rule_slug, occ)| {
            let detail = format!("suite '{rule_suite}' rule '{rule_raw}' regressed (occurrence #{occ})", rule_suite = suite_raw);
            let summary = distill_incident_summary(&detail);
            ShiftLeftSignal {
                fingerprint: format!("health_axiom:{suite_slug}:{rule_slug}"),
                defect_class: format!("axiom_drift_{rule_slug}"),
                source_kind: ShiftLeftSourceKind::HealthAxiomDrift,
                occurrences: vec![ShiftLeftOccurrence {
                    key: format!("health-drift:{suite_slug}:{rule_slug}:occ-{occ}"),
                    task_id: None,
                    review_id: None,
                    actor: actor.clone(),
                    summary,
                    ts_ms: fallback_ts_ms,
                }],
                signal_min_threshold: 2,
                reported_count: None,
                explicit_shift_left_flag: None,
                detail_summary: Some(detail),
            }
        })
        .collect()
}

fn is_task_resolved(node: &Node) -> bool {
    node.tags
        .iter()
        .any(|t| t == "status:done" || t == "status:resolved")
        || matches!(
            opt_trimmed_str(node.body.get("status").and_then(Value::as_str))
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("done" | "resolved")
        )
}

fn is_p0_human_feedback_task(node: &Node) -> bool {
    if node.deleted
        || !has_tag(&node.tags, "task")
        || !has_tag(&node.tags, "source:human_feedback")
        || !is_task_resolved(node)
    {
        return false;
    }
    has_tag(&node.tags, "priority:0") || node.body.get("priority").and_then(Value::as_i64) == Some(0)
}

fn parse_resolved_p0_feedback_task(node: &Node, fallback_ts_ms: i64) -> Option<ShiftLeftSignal> {
    if !is_p0_human_feedback_task(node) {
        return None;
    }
    let class_raw = node
        .tags
        .iter()
        .find_map(|t| t.strip_prefix("defect:").or_else(|| t.strip_prefix("area:")))
        .or_else(|| opt_trimmed_str(node.body.get("defect_class").and_then(Value::as_str)))
        .or_else(|| opt_trimmed_str(node.body.get("incident_class").and_then(Value::as_str)))
        .or_else(|| node.tags.iter().find_map(|t| t.strip_prefix("scope:")))
        .or_else(|| {
            node.body
                .get("file_scopes")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find_map(|v| opt_trimmed_str(v.as_str())))
        })
        .or_else(|| opt_trimmed_str(node.body.get("title").and_then(Value::as_str)))?;
    let cls = slugify_token(class_raw);
    if cls.is_empty() {
        return None;
    }
    let ts_ms = normalize_ts_ms(
        node.body
            .get("updated_at_ms")
            .and_then(Value::as_i64)
            .or_else(|| node.body.get("updated_ms").and_then(Value::as_i64)),
        fallback_ts_ms,
    );
    let detail = if is_shareable_flywheel_node(node, "task") {
        opt_trimmed_str(node.body.get("title").and_then(Value::as_str)).map(str::to_string)
    } else {
        None
    };
    let summary = detail.as_deref().and_then(distill_incident_summary);
    Some(ShiftLeftSignal {
        fingerprint: format!("feedback:{cls}"),
        defect_class: format!("feedback_{cls}"),
        source_kind: ShiftLeftSourceKind::HumanFeedbackIncident,
        occurrences: vec![ShiftLeftOccurrence {
            key: format!("fb-task:{}", node.id),
            task_id: Some(node.id.clone()),
            review_id: None,
            actor: opt_trimmed_str(Some(node.owner.as_str())).map(str::to_string),
            summary,
            ts_ms,
        }],
        signal_min_threshold: 2,
        reported_count: None,
        explicit_shift_left_flag: None,
        detail_summary: detail,
    })
}

fn collect_entry_sample_ids(entry: &ShiftLeftEntry) -> (Vec<String>, Vec<String>) {
    let mut sample_tasks = Vec::new();
    let mut seen_t = BTreeSet::new();
    let mut sample_reviews = Vec::new();
    let mut seen_r = BTreeSet::new();
    for occ in entry.occurrences.iter().rev() {
        if let Some(ref tid) = occ.task_id {
            if seen_t.insert(tid.clone()) && sample_tasks.len() < MAX_SAMPLE_IDS {
                sample_tasks.push(tid.clone());
            }
        }
        if let Some(ref rid) = occ.review_id {
            if seen_r.insert(rid.clone()) && sample_reviews.len() < MAX_SAMPLE_IDS {
                sample_reviews.push(rid.clone());
            }
        }
    }
    (sample_tasks, sample_reviews)
}

async fn hydrate_shift_left_entry(
    entry: &ShiftLeftEntry,
    sf: &StateFn,
) -> ShiftLeftHydration {
    let (sample_tasks, sample_reviews) = collect_entry_sample_ids(entry);
    let mut hydration = ShiftLeftHydration::default();
    let mut fetched_tasks = BTreeSet::new();
    for raw in sample_tasks.iter().take(MAX_SHIFT_LEFT_REFS_PER_BINDING) {
        let Ok(tid) = validate_id("sample_task_id", raw) else {
            continue;
        };
        if fetched_tasks.insert(tid.to_string()) {
            if let Ok(Some(node)) = read_node_state(sf, tid).await {
                hydration.ingest_task_node(tid, &node);
            }
        }
    }
    let mut extra_tasks = Vec::new();
    for raw in sample_reviews.iter().take(MAX_SHIFT_LEFT_REFS_PER_BINDING) {
        let Ok(rid) = validate_id("sample_review_id", raw) else {
            continue;
        };
        if let Ok(Some(node)) = read_node_state(sf, rid).await {
            hydration.ingest_review_node(rid, &node);
            if let Some(tid) = hydration.reviews.get(rid).and_then(|r| r.task_id.clone()) {
                if !fetched_tasks.contains(&tid) && extra_tasks.len() < MAX_SHIFT_LEFT_REFS_PER_BINDING
                {
                    extra_tasks.push(tid);
                }
            }
        }
    }
    for tid in extra_tasks {
        if validate_id("sample_task_id", &tid).is_ok() && fetched_tasks.insert(tid.clone()) {
            if let Ok(Some(node)) = read_node_state(sf, &tid).await {
                hydration.ingest_task_node(&tid, &node);
            }
        }
    }
    let mut ledger = ShiftLeftLedger::default();
    ledger.entries.insert(entry.fingerprint.clone(), entry.clone());
    hydration.ledger = Some(ledger);
    hydration
}

struct ShiftLeftItemInput<'a> {
    entry: &'a ShiftLeftEntry,
    count: usize,
    threshold: usize,
    detail_summary: Option<&'a str>,
    now_ms: i64,
    cfg: &'a ShiftLeftConfig,
    hydration: &'a ShiftLeftHydration,
}

fn build_shift_left_source_item(inp: ShiftLeftItemInput<'_>) -> (SourceItem, TriageContext) {
    let ShiftLeftItemInput {
        entry,
        count,
        threshold,
        detail_summary,
        now_ms,
        cfg,
        hydration,
    } = inp;
    let epoch = entry.proposals_emitted + 1;
    let audit_key = format!("{AUDIT_KEY_TAG_PREFIX}{}", entry.fingerprint);
    let source_item_id = format!("{}:epoch-{epoch}", entry.fingerprint);
    let dedup_key = format!("shift-left:{}", entry.fingerprint);
    let (sample_tasks, sample_reviews) = collect_entry_sample_ids(entry);

    let kind_str = entry.source_kind.as_str();
    let guidance = lookup_shift_left_guidance(Some(kind_str), Some(&entry.defect_class));
    let title = format_shift_left_headline(
        Some(kind_str),
        Some(&entry.defect_class),
        Some(count),
        &guidance,
    );
    let seed_body = detail_summary
        .and_then(|d| distill_incident_detail(d, 1_200))
        .map_or_else(String::new, |d| format!("Detail: {d}"));

    let mut item = SourceItem {
        source_name: SHIFT_LEFT_SOURCE_NAME.to_string(),
        source_item_id,
        dedup_key,
        item_kind: SourceItemKind::Custom("shift_left_ratchet".to_string()),
        author: SHIFT_LEFT_SOURCE_NAME.to_string(),
        trusted_author: true,
        title,
        body: seed_body,
        url: None,
        labels: vec![
            "shift-left".to_string(),
            "verifier-ratchet".to_string(),
            audit_key.clone(),
            format!("defect-class:{}", entry.defect_class),
        ],
        file_scopes: vec!["tools/verify/doctor.sh".to_string(), "tools/eval/".to_string()],
        revision_fingerprint: String::new(),
        head_sha: None,
        snapshot_id: None,
        priority: 1,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        metadata: json!({
            "fingerprint": entry.fingerprint,
            "audit_key": audit_key,
            "defect_class": entry.defect_class,
            "source_kind": kind_str,
            "count": count,
            "threshold": threshold,
            "epoch": epoch,
            "sample_task_ids": sample_tasks,
            "sample_review_ids": sample_reviews,
            "target_paths": ["tools/verify/doctor.sh", "tools/eval/"],
        }),
    };
    let ctx = attach_shift_left_item_context(&mut item, cfg, hydration);
    item.body = format_shift_left_task_description(
        &ctx,
        Some(&audit_key),
        Some(&entry.fingerprint),
        &ctx.related_task_ids,
    );

    let mut hasher = Sha256::new();
    hasher.update(entry.fingerprint.as_bytes());
    hasher.update(b"\0");
    hasher.update(epoch.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(item.title.as_bytes());
    hasher.update(b"\0");
    hasher.update(item.body.as_bytes());
    item.revision_fingerprint = format!("shift_left:{:x}", hasher.finalize());
    (item, ctx)
}

fn binding_is_open(b: &FlywheelBinding) -> bool {
    !matches!(b.triage_state, TriageState::Rejected { .. }) && !b.execution_phase.is_terminal()
}

async fn binding_is_truly_open(b: &FlywheelBinding, sf: &StateFn) -> Result<bool, String> {
    if !binding_is_open(b) {
        return Ok(false);
    }
    if let Some(ref tid) = b.execution_id {
        if let Some(tnode) = read_node_state(sf, tid).await? {
            if !task_is_open(&tnode) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn task_is_open(node: &Node) -> bool {
    !node.deleted
        && !node.tags.iter().any(|t| {
            matches!(
                t.as_str(),
                "status:done"
                    | "status:resolved"
                    | "status:cancelled"
                    | "status:canceled"
                    | "status:archived"
            )
        })
        && !matches!(
            opt_trimmed_str(node.body.get("status").and_then(Value::as_str))
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("done" | "resolved" | "cancelled" | "canceled" | "archived")
        )
}

async fn count_active_auto_self_dispatched(sf: &StateFn) -> Result<usize, String> {
    let nodes = read_nodes_state(
        sf,
        &format!(
            "nodes?tag={FLYWHEEL_BINDING_TAG}&tag=triage:accepted&exclude_tag=phase:landed,phase:cancelled&limit=500"
        ),
    )
    .await?;
    let mut active = 0usize;
    for bnode in nodes {
        if bnode.deleted {
            continue;
        }
        let Ok(b) = serde_json::from_value::<FlywheelBinding>(bnode.body) else {
            continue;
        };
        if !is_active_dispatched_auto_self_binding(&b) {
            continue;
        }
        if let Some(ref tid) = b.execution_id {
            if let Some(tnode) = read_node_state(sf, tid).await? {
                if !task_is_open(&tnode) {
                    continue;
                }
            }
        }
        active += 1;
    }
    Ok(active)
}

fn build_auto_task_commit_op(
    binding: &FlywheelBinding,
    ctx: &TriageContext,
    task_id: &str,
    executor_id: &str,
    now_ms: i64,
) -> Result<CommitOp, String> {
    let effective_priority = clamp_auto_self_priority(binding.priority);
    let mut tags = vec![
        "task".to_string(),
        "status:todo".to_string(),
        "flywheel".to_string(),
        FLYWHEEL_CHANNEL_TAG.to_string(),
        format!("priority:{effective_priority}"),
        format!("source:{}", binding.source_name),
    ];
    for lbl in &binding.labels {
        let clean = lbl.trim();
        if !clean.is_empty() {
            tags.push(clean.to_string());
        }
    }
    let tags = normalize_tags(tags)?;
    let (task_title, task_description, acceptance) = build_shift_left_dispatch_copy(binding, ctx);
    let body = json!({
        "title": task_title,
        "description": task_description,
        "status": "todo",
        "channel": FLYWHEEL_CHANNEL,
        "flywheel": true,
        "priority": effective_priority,
        "source": binding.source_name,
        "source_item_id": binding.source_item_id,
        "dedup_key": binding.dedup_key,
        "item_kind": binding.item_kind.as_str(),
        "executor": executor_id,
        "binding_id": binding.binding_id,
        "accepted_revision": binding.revision_fingerprint,
        "file_scopes": binding.file_scopes,
        "acceptance": acceptance,
        "audit_key": binding.metadata.get("audit_key").cloned().unwrap_or(Value::Null),
        "created_ms": now_ms,
        "updated_at_ms": now_ms,
    });
    Ok(CommitOp::PutNode {
        id: Some(task_id.to_string()),
        tags,
        owner: STORE_PRINCIPAL.to_string(),
        body,
    })
}

fn load_ledger_from_node(node: Option<&Node>) -> Result<(u64, ShiftLeftLedger), String> {
    match node {
        Some(n) if !n.deleted => {
            let ledger = serde_json::from_value::<ShiftLeftLedger>(n.body.clone())
                .map_err(|e| format!("decode {SHIFT_LEFT_STATE_NODE_ID}: {e}"))?;
            Ok((n.version, ledger))
        }
        Some(n) => Ok((n.version, ShiftLeftLedger::default())),
        None => Ok((0, ShiftLeftLedger::default())),
    }
}

fn evict_oldest_ledger_entry_if_needed(ledger: &mut ShiftLeftLedger) {
    while ledger.entries.len() >= MAX_FINGERPRINTS {
        let oldest_key = ledger
            .entries
            .iter()
            .min_by_key(|(_, e)| {
                (
                    e.last_proposed_at_ms.unwrap_or(0),
                    e.occurrences.last().map_or(0, |o| o.ts_ms),
                )
            })
            .map(|(k, _)| k.clone());
        match oldest_key {
            Some(k) => {
                ledger.entries.remove(&k);
            }
            None => break,
        }
    }
}

/// Store-scope subscriber (`group = "shift_left"`, `kind = "policy"`) converting repeated review
/// defects and post-approval / `.lkg` / `P0` feedback incidents into deduped verifier-ratchet
/// proposals targeting `tools/verify/doctor.sh` and `tools/eval/`.
#[derive(Clone, Debug, Default)]
pub struct ShiftLeftSubscriber {
    pub config: FlywheelConfig,
}

impl ShiftLeftSubscriber {
    pub fn new(config: FlywheelConfig) -> Self {
        Self { config }
    }

    /// Evaluates a `store.commit.after` `StoreEvent` payload.
    pub async fn on_after(
        &self,
        payload: &Value,
        sf: &StateFn,
        now_ms: i64,
    ) -> Result<Output, String> {
        // Strict source-only intake invariant: shift-left never emits triage items or tasks unless
        // an enabled `kind = "self"` source (routed to a configured executor) is active and
        // `shift_left.enabled` is true.
        if !self.config.is_shift_left_intake_enabled() {
            return Ok(Output::default());
        }
        let Ok(ev) = serde_json::from_value::<StoreEvent>(payload.clone()) else {
            return Ok(Output::default());
        };
        let target = ev.target.trim();
        if target == SHIFT_LEFT_STATE_NODE_ID || target.starts_with(FLYWHEEL_BINDING_PREFIX) {
            return Ok(Output::default());
        }
        let ev_ts = normalize_ts_ms(Some(ev.created_at), now_ms);
        if ev.kind.as_str() == crate::health::EVENT_TRACE_FLYWHEEL_HEALTH {
            return self
                .apply_signals(parse_health_axiom_drift(&ev, ev_ts), sf, ev_ts)
                .await;
        }
        let signal = match ev.kind.as_str() {
            EVENT_REVIEW_SHIFT_LEFT => {
                parse_direct_review_shift_left(&ev.payload, &ev.target, ev_ts)
            }
            EVENT_REVIEW_DEFECT_RECORDED => parse_review_defect_recorded(&ev, ev_ts),
            EVENT_REVIEW_FAST_TRACK_INVALIDATED => parse_fast_track_invalidated(&ev, ev_ts),
            EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN => parse_promote_train_rollback(&ev, ev_ts),
            EVENT_TRACE_FLYWHEEL_LANDING_BLOCKED => parse_landing_blocked(&ev, ev_ts),
            "node.put" | "node.tags_added" if !target.is_empty() => {
                let Some(node) = read_node_state(sf, target).await? else {
                    return Ok(Output::default());
                };
                parse_resolved_p0_feedback_task(&node, ev_ts)
            }
            _ => None,
        };
        let Some(signal) = signal else {
            return Ok(Output::default());
        };
        self.apply_signal(signal, sf, ev_ts).await
    }

    /// Convenience helper for direct synchronous `Store` evaluation in tests / maintenance sweeps.
    pub async fn process_store_event(
        &self,
        store: impl Into<std::sync::Arc<dyn StoreBackend>>,
        caller: &impromptu_core::state::Caller,
        ev: &StoreEvent,
        now_ms: i64,
    ) -> Result<Option<ShiftLeftProposal>, String> {
        let store: std::sync::Arc<dyn StoreBackend> = store.into();
        let store_c = std::sync::Arc::clone(&store);
        let sf: StateFn = std::sync::Arc::new(move |query: String| {
            let st = store_c.clone();
            Box::pin(async move {
                if let Some(id) = query.strip_prefix("node:") {
                    let node = st.node_get(id).map_err(|e| e.to_string())?;
                    return Ok(node.map(|n| serde_json::to_value(n).unwrap_or(Value::Null)));
                }
                if let Some(rest) = query.strip_prefix("nodes?") {
                    let mut tags = Vec::new();
                    let mut exclude_tags = Vec::new();
                    let mut limit = None;
                    for part in rest.split('&') {
                        if let Some(t) = part.strip_prefix("tag=") {
                            for item in t.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                                tags.push(item.to_string());
                            }
                        } else if let Some(t) = part.strip_prefix("exclude_tag=") {
                            for item in t.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                                exclude_tags.push(item.to_string());
                            }
                        } else if let Some(l) = part.strip_prefix("limit=") {
                            limit = l.parse::<usize>().ok();
                        }
                    }
                    let nodes = st
                        .node_query(impromptu_core::state::NodeQuery {
                            tags,
                            exclude_tags,
                            limit,
                            ..Default::default()
                        })
                        .map_err(|e| e.to_string())?;
                    return Ok(Some(serde_json::to_value(nodes).map_err(|e| e.to_string())?));
                }
                Ok(None)
            })
        });
        let payload = serde_json::to_value(ev).map_err(|e| e.to_string())?;
        let out = self.on_after(&payload, &sf, now_ms).await?;
        let mut proposal = None;
        for emitted in out.emit {
            if emitted.kind == impromptu_core::state::EVENT_STORE_COMMIT_APPLY {
                let req: StoreAfterCommit =
                    serde_json::from_value(emitted.payload).map_err(|e| e.to_string())?;
                for follow in &req.on_ok_emit {
                    if follow.kind == EVENT_TRACE_FLYWHEEL_SHIFT_LEFT_PROPOSED {
                        proposal = serde_json::from_value::<ShiftLeftProposal>(follow.payload.clone()).ok();
                    }
                }
                if !req.ops.is_empty() {
                    store
                        .commit_as(caller, &req.preconditions, &req.ops)
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(proposal)
    }

    async fn apply_signal(
        &self,
        signal: ShiftLeftSignal,
        sf: &StateFn,
        now_ms: i64,
    ) -> Result<Output, String> {
        self.apply_signals(vec![signal], sf, now_ms).await
    }

    async fn apply_signals(
        &self,
        signals: Vec<ShiftLeftSignal>,
        sf: &StateFn,
        now_ms: i64,
    ) -> Result<Output, String> {
        if signals.is_empty() {
            return Ok(Output::default());
        }
        let window_ms = self.config.shift_left.window_ms.max(1);
        let cutoff_ms = now_ms.saturating_sub(window_ms);

        let state_node = read_node_state(sf, SHIFT_LEFT_STATE_NODE_ID).await?;
        let (state_ver, ledger) = load_ledger_from_node(state_node.as_ref())?;
        struct BatchCommit {
            ledger: ShiftLeftLedger,
            pre: Vec<Precondition>,
            ops: Vec<CommitOp>,
            on_ok_emit: Vec<impromptu_core::Event>,
            any_changed: bool,
            active_auto_dispatched: Option<usize>,
        }
        let mut batch = BatchCommit {
            ledger,
            pre: vec![Precondition::NodeVersion {
                id: SHIFT_LEFT_STATE_NODE_ID.to_string(),
                expected: state_ver,
            }],
            ops: Vec::new(),
            on_ok_emit: Vec::new(),
            any_changed: false,
            active_auto_dispatched: None,
        };

        for signal in signals {
            let min_threshold = self
                .config
                .shift_left
                .min_occurrences
                .max(signal.signal_min_threshold)
                .max(2);
            if !batch.ledger.entries.contains_key(&signal.fingerprint) {
                evict_oldest_ledger_entry_if_needed(&mut batch.ledger);
            }
            let ledger = &mut batch.ledger;
            let pre = &mut batch.pre;
            let ops = &mut batch.ops;
            let on_ok_emit = &mut batch.on_ok_emit;
            let any_changed = &mut batch.any_changed;

        let entry = ledger
            .entries
            .entry(signal.fingerprint.clone())
            .or_insert_with(|| ShiftLeftEntry {
                fingerprint: signal.fingerprint.clone(),
                defect_class: signal.defect_class.clone(),
                source_kind: signal.source_kind,
                occurrences: Vec::new(),
                last_proposed_at_ms: None,
                last_binding_id: None,
                last_task_id: None,
                proposals_emitted: 0,
            });
        entry.defect_class = signal.defect_class.clone();
        entry.source_kind = signal.source_kind;

        // Prune expired occurrences outside the rolling window first.
        entry.occurrences.retain(|o| o.ts_ms >= cutoff_ms);
        let mut ledger_changed = false;
        for occ in signal.occurrences {
            if occ.ts_ms < cutoff_ms {
                continue;
            }
            let occ_rb_rev = promote_rb_numeric_rev(&occ);
            let already_recorded = entry.occurrences.iter().any(|existing| {
                existing.key == occ.key
                    || occ_rb_rev.is_some_and(|rev| promote_rb_numeric_rev(existing) == Some(rev))
                    || occ.review_id.as_deref().is_some_and(|rid| {
                        !rid.is_empty() && existing.review_id.as_deref() == Some(rid)
                    })
            });
            if !already_recorded {
                entry.occurrences.push(occ);
                ledger_changed = true;
            }
        }
        if entry.occurrences.len() > MAX_OCCURRENCES_PER_FP {
            let drop_n = entry.occurrences.len() - MAX_OCCURRENCES_PER_FP;
            entry.occurrences.drain(0..drop_n);
        }

        let distinct_count = entry
            .occurrences
            .len()
            .max(signal.reported_count.unwrap_or(0));
        let threshold_met = signal.explicit_shift_left_flag != Some(false)
            && distinct_count >= min_threshold
            && entry.occurrences.len() >= min_threshold;

        let audit_key = format!("{AUDIT_KEY_TAG_PREFIX}{}", entry.fingerprint);
        let dedup_key = format!("shift-left:{}", entry.fingerprint);

        let in_cooldown = entry.last_proposed_at_ms.is_some_and(|last| {
            self.config.shift_left.cooldown_ms > 0
                && now_ms.saturating_sub(last) < self.config.shift_left.cooldown_ms
        });

        let mut open_exists = false;
        if threshold_met && !in_cooldown {
            if let Some(ref last_bid) = entry.last_binding_id {
                if let Some(bnode) = read_node_state(sf, last_bid).await? {
                    if !bnode.deleted {
                        if let Ok(b) = serde_json::from_value::<FlywheelBinding>(bnode.body) {
                            if binding_is_truly_open(&b, sf).await? {
                                open_exists = true;
                            }
                        }
                    }
                }
            }
            if !open_exists {
                let existing_bindings = read_nodes_state(
                    sf,
                    &format!(
                        "nodes?tag={FLYWHEEL_BINDING_TAG}&tag=source:{SHIFT_LEFT_SOURCE_NAME}&limit=500"
                    ),
                )
                .await?;
                for bnode in existing_bindings {
                    if bnode.deleted {
                        continue;
                    }
                    if let Ok(b) = serde_json::from_value::<FlywheelBinding>(bnode.body) {
                        if b.dedup_key == dedup_key && binding_is_truly_open(&b, sf).await? {
                            open_exists = true;
                            break;
                        }
                    }
                }
            }
            if !open_exists {
                let open_tasks =
                    read_nodes_state(sf, &format!("nodes?tag={audit_key}&limit=50")).await?;
                open_exists = open_tasks.iter().any(task_is_open);
            }
        }

        let should_propose = threshold_met && !in_cooldown && !open_exists;
        if !ledger_changed && !should_propose {
            continue;
        }
        *any_changed = true;

        if should_propose {
            let Some(self_src) = self.config.active_self_source() else {
                continue;
            };
            let target_exec = self
                .config
                .resolve_source_executor(self_src)
                .unwrap_or(crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID);
            let exec_is_impromptu = is_local_impromptu_executor(&self.config, Some(target_exec));
            let hydration = hydrate_shift_left_entry(entry, sf).await;
            let (item, ctx) = build_shift_left_source_item(ShiftLeftItemInput {
                entry,
                count: distinct_count,
                threshold: min_threshold,
                detail_summary: signal.detail_summary.as_deref(),
                now_ms,
                cfg: &self.config.shift_left,
                hydration: &hydration,
            });
            let (auto_accepted, hold_reason) = if self_src.triage == TriageModeKind::Auto {
                match classify_self_auto_triage_risk(&SelfAutoTriageInput::from_source_item(
                    &item,
                    &self.config,
                    Some(target_exec),
                )) {
                    SelfAutoTriageRisk::LowRisk => (true, None),
                    SelfAutoTriageRisk::Hold { reason } => (false, Some(reason)),
                }
            } else {
                (false, None)
            };
            let triage_mode = if auto_accepted {
                crate::config::TriageMode::Auto
            } else {
                crate::config::TriageMode::Manual
            };
            let triage = FlywheelTriage::evaluate_initial(&triage_mode, &item, now_ms);
            let mut binding =
                FlywheelBinding::from_source_item(&item, triage, Some(target_exec), now_ms);
            if let Some(reason) = hold_reason {
                if !binding.metadata.is_object() {
                    binding.metadata = Value::Object(serde_json::Map::new());
                }
                if let Some(obj) = binding.metadata.as_object_mut() {
                    obj.insert(
                        AUTO_TRIAGE_HOLD_REASON_KEY.to_string(),
                        Value::String(reason),
                    );
                }
            }
            let mut created_task_id = None;
            if auto_accepted {
                binding.priority = clamp_auto_self_priority(binding.priority);
                binding.execution_phase = ExecutionPhase::Queued;
                if exec_is_impromptu {
                    let active_count = match batch.active_auto_dispatched {
                        Some(n) => n,
                        None => {
                            let n = count_active_auto_self_dispatched(sf).await?;
                            batch.active_auto_dispatched = Some(n);
                            n
                        }
                    };
                    if active_count < MAX_ACTIVE_AUTO_SELF_TASKS {
                        let tid = ImpromptuExecutor::deterministic_task_id(&binding);
                        binding.executor_name = Some(target_exec.to_string());
                        binding.execution_id = Some(tid.clone());
                        pre.push(Precondition::NodeVersion { id: tid.clone(), expected: 0 });
                        ops.push(build_auto_task_commit_op(
                            &binding,
                            &ctx,
                            &tid,
                            target_exec,
                            now_ms,
                        )?);
                        created_task_id = Some(tid);
                        batch.active_auto_dispatched = Some(active_count + 1);
                    }
                }
            }
            let bid = binding.binding_id.clone();
            debug_assert_eq!(bid, binding_node_id(&item.source_name, &item.source_item_id));
            let binding_tags = binding.node_tags();
            let binding_body = serde_json::to_value(&binding)
                .map_err(|e| format!("serialize shift-left binding: {e}"))?;
            pre.push(Precondition::NodeVersion { id: bid.clone(), expected: 0 });
            ops.push(CommitOp::PutNode {
                id: Some(bid.clone()),
                tags: binding_tags,
                owner: STORE_PRINCIPAL.to_string(),
                body: binding_body,
            });
            if let Some(ref tid) = created_task_id {
                ops.push(CommitOp::PutEdge {
                    actor: STORE_PRINCIPAL.to_string(),
                    src: bid.clone(),
                    dst: Handle::Node(tid.clone()),
                    kind: Some(FLYWHEEL_BINDING_TAG.to_string()),
                });
            }

            let sample_task_ids: Vec<String> = binding
                .metadata
                .get("sample_task_ids")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let sample_review_ids: Vec<String> = binding
                .metadata
                .get("sample_review_ids")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            entry.last_proposed_at_ms = Some(now_ms);
            entry.last_binding_id = Some(bid.clone());
            entry.last_task_id = created_task_id.clone();
            entry.proposals_emitted = entry.proposals_emitted.saturating_add(1);

            let proposal = ShiftLeftProposal {
                fingerprint: entry.fingerprint.clone(),
                audit_key,
                defect_class: entry.defect_class.clone(),
                source_kind: entry.source_kind,
                count: distinct_count,
                threshold: min_threshold,
                binding_id: bid,
                task_id: created_task_id,
                auto_accepted,
                sample_task_ids,
                sample_review_ids,
                target_paths: vec!["tools/verify/doctor.sh".to_string(), "tools/eval/".to_string()],
                proposed_at_ms: now_ms,
            };
            let prop_val = serde_json::to_value(&proposal)
                .map_err(|e| format!("serialize shift-left proposal: {e}"))?;
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_TRACE_FLYWHEEL_SHIFT_LEFT_PROPOSED.to_string(),
                target: proposal.binding_id.clone(),
                actor: STORE_PRINCIPAL.to_string(),
                payload: prop_val.clone(),
            });
            on_ok_emit.push(impromptu_core::Event::new(
                EVENT_TRACE_FLYWHEEL_SHIFT_LEFT_PROPOSED,
                prop_val,
            ));
        }
        }
        if !batch.any_changed {
            return Ok(Output::default());
        }
        let state_tags = normalize_tags(["state", SHIFT_LEFT_STATE_TAG])?;
        let state_body = serde_json::to_value(&batch.ledger)
            .map_err(|e| format!("serialize shift-left ledger: {e}"))?;
        batch.ops.insert(
            0,
            CommitOp::PutNode {
                id: Some(SHIFT_LEFT_STATE_NODE_ID.to_string()),
                tags: state_tags,
                owner: STORE_PRINCIPAL.to_string(),
                body: state_body,
            },
        );
        let commit = StoreAfterCommit {
            preconditions: batch.pre,
            ops: batch.ops,
            on_ok_emit: batch.on_ok_emit,
        };
        Ok(Output::default().with_emit(commit.into_event()))
    }
}

/// Reads the persisted [`ShiftLeftLedger`] and returns a summary snapshot.
pub fn query_shift_left_status(
    store: &dyn StoreBackend,
    config: &FlywheelConfig,
    _now_ms: i64,
) -> Result<ShiftLeftStatusReport, String> {
    let node = store
        .node_get(SHIFT_LEFT_STATE_NODE_ID)
        .map_err(|e| e.to_string())?;
    let (_, ledger) = load_ledger_from_node(node.as_ref())?;
    let entries: Vec<ShiftLeftEntry> = ledger.entries.into_values().collect();
    let total_proposals_emitted = entries.iter().map(|e| e.proposals_emitted).sum();
    Ok(ShiftLeftStatusReport {
        enabled: config.is_shift_left_intake_enabled(),
        min_occurrences: config.shift_left.min_occurrences,
        window_ms: config.shift_left.window_ms,
        cooldown_ms: config.shift_left.cooldown_ms,
        tracked_fingerprints: entries.len(),
        total_proposals_emitted,
        entries,
    })
}

/// Convenience helper returning current UTC epoch ms for [`ShiftLeftSubscriber`].
pub fn shift_left_now_ms() -> i64 {
    epoch_now_ms()
}

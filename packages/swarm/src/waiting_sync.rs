//! Thread <-> goal/task human wait synchronization, reply auto-clear, and
//! pre-post `store_reply` decision-ask guardrail (sole owner: `packages/swarm`).

use crate::store_host::StoreError;
use crate::activity::normalize_node_ref;
use crate::actors::{actor_get, canonical_actor_id, strip_agent_prefix, TAG_ACTOR};
use crate::conversation::{
    is_reply_edge_kind, is_valid_thread_parent, reply_in_store, walk_to_thread_root, ReplyReq,
    BRANCH_TAG, MAX_THREAD_ROOT_HOPS, MESSAGE_TAG, REPLY_PARENT_BODY_KEYS,
};
use crate::edges::{
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_STEP_OF, EDGE_KIND_SUBTASK_OF, MAIN_CHANNEL, TAG_GOAL,
    TAG_TASK,
};
use crate::task_shepherd::{
    actor_bound_node_refs, task_origin_thread_id, is_shepherd_terminal_node, is_pm_instance_principal,
    is_pm_shepherd_actor_sync, node_declared_pm_owner, parent_child_ids,
    resolve_active_pm_for_node_sync,
};
use crate::store_util::{has_tag, read_edges, read_node, read_nodes, read_state_typed, status_of};
use crate::waiting::{
    authorize_waiting_mutation, collect_waiting_tags, extract_explicit_human_target_from_body,
    infer_default_human_attention, is_external_store_origin_tags,
    is_human_or_privileged_role_target, is_human_wait_tag, is_human_wait_view,
    is_inactive_work_node, is_shared_state, is_shared_store,
    is_protected_root_grant_label, is_wait_message_node, is_waiting_tag, list_active_waits,
    load_waiting_tag_sources, node_should_clear_waits, node_wait_requester, non_empty_str,
    plan_attention_tag_ops, project_waiting_on, set_waiting_on_typed, wait_target_for_actor,
    ActiveWaitNodeKind, ActiveWaitsSnapshot, AttentionReason, SetWaitingOnReq, WaitEventCtx,
    WaitTagDelta, WaitTarget, WaitTargetKind, WaitTargetView, WaitingError, EDGE_KIND_AWAITS,
    MULTI_USER_ADMIN_WAIT_TAG, MULTI_USER_FALLBACK_WAIT_TAG, MULTI_USER_FALLBACK_WAIT_TARGET,
    WAITING_TAG_PREFIX, WAIT_REASON_CLEARED, WAIT_REASON_CLOSED, WAIT_REASON_REPLIED,
};
use impromptu_core::state::{
    canonical_caller_principal, is_agent_principal, is_human_principal, is_store_principal,
    opt_trimmed, validate_id, Caller, CommitOp, Edge, Handle, Node, NodeQuery, NodeTagEntry,
    Precondition, StoreEvent, StoreRead, StoreReadResult, DEFAULT_HUMAN_PRINCIPAL,
    MAX_SNAPSHOT_READS, STORE_PRINCIPAL,
};
use impromptu_core::{Event, StateFn};
use impromptu_core::state::{ApprovalPolicy, PolicyRole};
use impromptu_core::state::{next_numbered_id, CommitError, StoreAfterCommit, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum character count for `ReplyDecision` text fields (`question`, `why_blocked`, `recommendation`).
pub const MAX_REPLY_DECISION_TEXT_CHARS: usize = 500;
/// Maximum number of options in a [`ReplyDecision`] packet.
pub const MAX_REPLY_DECISION_OPTIONS: usize = 6;
/// Maximum character count for each individual option in a [`ReplyDecision`] packet.
pub const MAX_REPLY_DECISION_OPTION_CHARS: usize = 160;
/// Maximum trimmed Unicode scalar count for an agent `store_reply` body carrying a human
/// `waiting_on` target, keeping human-wait asks scannable without scrolling.
pub const MAX_HUMAN_WAIT_REPLY_CHARS: usize = 1_500;
/// Maximum UTF-8 byte length for [`ReplyPolicyGrant::reason`] (matches
/// `packages/services::PolicyGrantSpec`).
const MAX_POLICY_GRANT_REASON_BYTES: usize = 512;

/// Reversibility classification for a [`ReplyDecisionOption`] (wire-compatible with
/// `packages/services::decision::DecisionDoor`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplyDecisionDoor {
    #[default]
    TwoWay,
    OneWay,
}

/// Kind of evidence item attached to a [`ReplyDecision`] (wire-compatible with
/// `packages/services::decision::DecisionEvidenceKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplyDecisionEvidenceKind {
    Diff,
    Log,
    Link,
    Error,
    Thread,
}

/// Typed evidence item supporting a [`ReplyDecision`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyDecisionEvidence {
    pub label: String,
    pub kind: ReplyDecisionEvidenceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// Typed selectable option in a [`ReplyDecision`] (wire-compatible with
/// `packages/services::decision::DecisionOption`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyDecisionOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tradeoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what_happens_next: Option<String>,
    #[serde(default)]
    pub door: ReplyDecisionDoor,
}

/// Protected repository root governed by `policy:flywheel.protected_root_approvals`
/// (wire-compatible with `packages/services::rbac::ProtectedRoot`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReplyProtectedRoot {
    Core,
    Imp,
}

impl ReplyProtectedRoot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Imp => "imp",
        }
    }
}

/// Typed protected-root grant request emitted at `body.metadata.policy_grant` on a canonical
/// `decision:v1` node (wire-compatible with `packages/services::PolicyGrantSpec`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyPolicyGrant {
    pub task_id: String,
    pub origin_message_id: String,
    pub roots: Vec<ReplyProtectedRoot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional `options[].id` pinning which `one_way` option authorizes this grant.
    /// Required unless `options` contains exactly one `one_way` option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    /// Optional bare external wait target (e.g. `"external:core-root-grant"`) cleared in step 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_target: Option<String>,
}

fn de_reply_decision_options<'de, D>(
    deserializer: D,
) -> Result<Vec<ReplyDecisionOption>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<Vec<Value>> = Option::deserialize(deserializer)?;
    let Some(items) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.into_iter().enumerate() {
        match item {
            Value::String(label) => out.push(ReplyDecisionOption {
                id: String::new(),
                label,
                ..ReplyDecisionOption::default()
            }),
            Value::Object(_) => {
                let opt: ReplyDecisionOption =
                    serde_json::from_value(item).map_err(serde::de::Error::custom)?;
                if opt.id.trim().is_empty() {
                    return Err(serde::de::Error::custom(format!(
                        "decision.options[{idx}].id must not be empty"
                    )));
                }
                out.push(opt);
            }
            _ => {
                return Err(serde::de::Error::custom(format!(
                    "decision.options[{idx}] must be a string label or typed option object"
                )));
            }
        }
    }
    Ok(out)
}

fn de_null_evidence<'de, D>(deserializer: D) -> Result<Vec<ReplyDecisionEvidence>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<ReplyDecisionEvidence>>::deserialize(deserializer)?.unwrap_or_default())
}

/// Optional structured decision packet emitted as a canonical `decision:v1` `inbox`
/// (`decision_request`) node by `reply_in_store` (never dual-written to `message.body.decision`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyDecision {
    /// Concise plain-English decision headline/question (`1..=500` chars, no control chars,
    /// no raw `msg-<uuid>` / `node-<ts>` IDs). Also accepts alias `headline`.
    #[serde(alias = "headline")]
    pub question: String,
    /// Optional plain-English context explaining why the decision is needed (`<= 500` chars;
    /// blank -> omitted; no raw `msg-<uuid>` / `node-<ts>` IDs). Also accepts alias `context`.
    #[serde(default, alias = "context", skip_serializing_if = "Option::is_none")]
    pub why_blocked: Option<String>,
    /// Optional consequence of doing nothing (`<= 500` chars; blank -> omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_ignored: Option<String>,
    /// Optional typed evidence links/snippets (raw IDs and URLs belong here, not in headline/context).
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "de_null_evidence"
    )]
    pub evidence: Vec<ReplyDecisionEvidence>,
    /// Optional untruncated collapsible technical details (blank -> omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub technical_details: Option<String>,
    /// Optional typed choices (`<= 6` entries; each label `1..=160` chars, no control chars;
    /// also accepts legacy string-label shorthand, deduplicated preserving first-seen order).
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "de_reply_decision_options"
    )]
    pub options: Vec<ReplyDecisionOption>,
    /// Optional foreign key into `options[].id`, validated fail-closed at write time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_option_id: Option<String>,
    /// Optional rationale for the recommended option (`<= 500` chars; blank -> omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation_rationale: Option<String>,
    /// Optional legacy recommended option label/ID or prose (`<= 500` chars; blank -> omitted).
    /// Exact ID/label matches bind `recommended_option_id`; unmatched prose stays in
    /// `recommendation_rationale` (never falls back to `options[0]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// Optional typed protected-root grant request emitted at `body.metadata.policy_grant`
    /// (never option-only) for the two-step RBAC-preserving approval flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_grant: Option<ReplyPolicyGrant>,
}

fn is_uuid_token(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 32 {
        return b.iter().all(u8::is_ascii_hexdigit);
    }
    b.len() == 36
        && b.iter().enumerate().all(|(i, ch)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
}

fn is_epoch_ts_token(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    first.len() >= 10
        && first.bytes().all(|b| b.is_ascii_digit())
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn find_raw_machine_id(text: &str) -> Option<&str> {
    for raw in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        let tok = raw.trim_matches('-');
        if tok.len() > 4 && tok[..4].eq_ignore_ascii_case("msg-") {
            let rest = &tok[4..];
            if is_uuid_token(rest) || is_epoch_ts_token(rest) {
                return Some(tok);
            }
        } else if tok.len() > 5
            && tok[..5].eq_ignore_ascii_case("node-")
            && is_epoch_ts_token(&tok[5..])
        {
            return Some(tok);
        }
    }
    None
}

fn validate_reply_evidence_url(label: &str, url: &str) -> Result<(), StoreError> {
    let compact: String = url
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if compact.is_empty() {
        return Err(StoreError::BadRequest(format!(
            "decision evidence '{label}' url must not be empty"
        )));
    }
    let allowed = compact.starts_with("https://")
        || compact.starts_with("http://")
        || compact.starts_with("aux://")
        || (compact.starts_with('/') && !compact.starts_with("//") && !compact.starts_with("/\\"))
        || compact.starts_with('?')
        || compact.starts_with('#');
    if !allowed {
        return Err(StoreError::BadRequest(format!(
            "decision evidence '{label}' url uses a disallowed scheme"
        )));
    }
    Ok(())
}

fn validate_reply_decision_text(
    field: &str,
    raw: &str,
    max_chars: usize,
) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::BadRequest(format!("decision.{field} must not be empty")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(StoreError::BadRequest(format!(
            "decision.{field} must not contain control characters"
        )));
    }
    if trimmed.chars().count() > max_chars {
        return Err(StoreError::BadRequest(format!(
            "decision.{field} exceeds maximum of {max_chars} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_opt_reply_decision_text(
    field: &str,
    raw: Option<String>,
) -> Result<Option<String>, StoreError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    validate_reply_decision_text(field, trimmed, MAX_REPLY_DECISION_TEXT_CHARS).map(Some)
}

fn validate_exact_policy_grant_id(field: &str, raw: &str) -> Result<(), String> {
    if raw != raw.trim() {
        return Err(format!("{field} '{raw}' must not have leading or trailing whitespace"));
    }
    validate_id(field, raw)?;
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '*' | '?' | '[' | ']'))
    {
        return Err(format!(
            "{field} '{raw}' must not contain wildcards or control characters"
        ));
    }
    Ok(())
}

fn validate_reply_policy_grant(
    grant: ReplyPolicyGrant,
    options: &[ReplyDecisionOption],
) -> Result<ReplyPolicyGrant, StoreError> {
    validate_exact_policy_grant_id("task_id", &grant.task_id).map_err(StoreError::BadRequest)?;
    validate_exact_policy_grant_id("origin_message_id", &grant.origin_message_id)
        .map_err(StoreError::BadRequest)?;
    if grant.roots.is_empty() {
        return Err(StoreError::BadRequest(format!(
            "policy_grant for '{}' must specify at least one protected root",
            grant.task_id
        )));
    }
    let mut seen = BTreeSet::new();
    for root in &grant.roots {
        if !seen.insert(*root) {
            return Err(StoreError::BadRequest(format!(
                "policy_grant for '{}' contains duplicate root '{}'",
                grant.task_id,
                root.as_str()
            )));
        }
    }
    if grant
        .reason
        .as_ref()
        .is_some_and(|r| r.len() > MAX_POLICY_GRANT_REASON_BYTES)
    {
        return Err(StoreError::BadRequest(format!(
            "policy_grant for '{}' reason exceeds {MAX_POLICY_GRANT_REASON_BYTES} bytes",
            grant.task_id
        )));
    }
    match grant.option_id.as_deref() {
        Some(oid) => {
            if oid.trim().is_empty() {
                return Err(StoreError::BadRequest(
                    "policy_grant option_id must not be empty".into(),
                ));
            }
            if oid != oid.trim() {
                return Err(StoreError::BadRequest(format!(
                    "policy_grant option_id '{oid}' must not have leading or trailing whitespace"
                )));
            }
            let Some(opt) = options.iter().find(|o| o.id == oid) else {
                let valid: Vec<&str> = options.iter().map(|o| o.id.as_str()).collect();
                return Err(StoreError::BadRequest(format!(
                    "policy_grant option_id '{oid}' does not match any option id in {valid:?}"
                )));
            };
            if opt.door != ReplyDecisionDoor::OneWay {
                return Err(StoreError::BadRequest(format!(
                    "policy_grant option_id '{oid}' must reference an option with door = 'one_way'"
                )));
            }
        }
        None => {
            let one_way_count = options
                .iter()
                .filter(|o| o.door == ReplyDecisionDoor::OneWay)
                .count();
            if one_way_count != 1 {
                return Err(StoreError::BadRequest(format!(
                    "policy_grant requires option_id unless decision.options has exactly one 'one_way' option (found {one_way_count})"
                )));
            }
        }
    }
    let mut wait_target = grant.wait_target;
    if let Some(ref wt) = wait_target {
        let trimmed = wt.trim().to_ascii_lowercase();
        let Some(label) = trimmed.strip_prefix("external:") else {
            return Err(StoreError::BadRequest(format!(
                "policy_grant wait_target '{wt}' must start with 'external:'"
            )));
        };
        if label.is_empty() || label.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(StoreError::BadRequest(format!(
                "policy_grant wait_target '{wt}' must carry a non-empty single-token label"
            )));
        }
        let root_strs: Vec<&str> = grant.roots.iter().map(|r| r.as_str()).collect();
        if !is_protected_root_grant_label(label, &root_strs) {
            return Err(StoreError::BadRequest(format!(
                "policy_grant wait_target '{wt}' must match the protected-root grant label grammar for the granted roots"
            )));
        }
        wait_target = Some(trimmed);
    }
    Ok(ReplyPolicyGrant { wait_target, ..grant })
}

fn validate_policy_grant_targets(
    store: &dyn StoreBackend,
    grant: &ReplyPolicyGrant,
) -> Result<(), StoreError> {
    let tid = grant.task_id.as_str();
    let origin_id = grant.origin_message_id.as_str();
    let task_node = store
        .node_get(tid)
        .map_err(StoreError::Internal)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            StoreError::BadRequest(format!("policy_grant target task '{tid}' does not exist"))
        })?;
    if !has_tag(&task_node.tags, TAG_TASK) {
        return Err(StoreError::BadRequest(format!(
            "policy_grant target '{tid}' is not a task node"
        )));
    }
    if is_external_store_origin_tags(&task_node.tags) {
        return Err(StoreError::BadRequest(format!(
            "policy_grant target task '{tid}' carries 'origin:external_store' and cannot receive a protected-root grant"
        )));
    }
    if non_empty_str(&task_node.body, "origin_message_id") != Some(origin_id) {
        return Err(StoreError::BadRequest(format!(
            "policy_grant origin_message_id '{origin_id}' does not match task '{tid}' origin_message_id"
        )));
    }
    let msg_node = store
        .node_get(origin_id)
        .map_err(StoreError::Internal)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            StoreError::BadRequest(format!(
                "policy_grant origin_message_id '{origin_id}' for '{tid}' does not exist"
            ))
        })?;
    if !has_tag(&msg_node.tags, MESSAGE_TAG) {
        return Err(StoreError::BadRequest(format!(
            "policy_grant origin_message_id '{origin_id}' for '{tid}' is not a message node"
        )));
    }
    if is_external_store_origin_tags(&msg_node.tags) {
        return Err(StoreError::BadRequest(format!(
            "policy_grant origin_message_id '{origin_id}' for '{tid}' carries 'origin:external_store' and cannot authorize a protected-root grant"
        )));
    }
    let msg_owner = msg_node.owner.trim();
    let is_reserved_human = msg_owner.strip_prefix("human:").is_some_and(|bare| {
        bare.eq_ignore_ascii_case(STORE_PRINCIPAL)
            || ["system", "plugin", "agent", "role", "human"]
                .iter()
                .any(|tok| bare.eq_ignore_ascii_case(tok))
    });
    if !is_human_principal(msg_owner) || is_reserved_human {
        return Err(StoreError::BadRequest(format!(
            "policy_grant origin_message_id '{origin_id}' for '{tid}' must be owned by a human:* principal (got '{msg_owner}')"
        )));
    }
    Ok(())
}

/// Validates and normalizes a [`ReplyDecision`] fail-closed before `reply_in_store` commits.
pub fn validate_reply_decision(
    dec: ReplyDecision,
    desired_waits: &BTreeSet<String>,
    in_side_question: bool,
) -> Result<ReplyDecision, StoreError> {
    if in_side_question {
        return Err(StoreError::BadRequest(
            "decision is not allowed on read-only side-question threads".into(),
        ));
    }
    if !desired_waits.iter().any(|t| is_human_wait_tag(t)) {
        return Err(StoreError::BadRequest(
            "decision requires waiting_on to include at least one human target (human:<id>, role:human, role:owner, or role:admin)"
                .into(),
        ));
    }
    let question =
        validate_reply_decision_text("question", &dec.question, MAX_REPLY_DECISION_TEXT_CHARS)?;
    if let Some(tok) = find_raw_machine_id(&question) {
        return Err(StoreError::BadRequest(format!(
            "decision headline must not contain raw machine ID '{tok}'; place IDs in evidence[] or technical_details"
        )));
    }
    let why_blocked = validate_opt_reply_decision_text("why_blocked", dec.why_blocked)?;
    if let Some(ref ctx) = why_blocked {
        if let Some(tok) = find_raw_machine_id(ctx) {
            return Err(StoreError::BadRequest(format!(
                "decision context must not contain raw machine ID '{tok}'; place IDs in evidence[] or technical_details"
            )));
        }
    }
    let if_ignored = validate_opt_reply_decision_text("if_ignored", dec.if_ignored)?;
    let technical_details = dec
        .technical_details
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut evidence = Vec::with_capacity(dec.evidence.len());
    for ev in dec.evidence {
        let label = validate_reply_decision_text(
            "evidence.label",
            &ev.label,
            MAX_REPLY_DECISION_OPTION_CHARS,
        )?;
        let url = match ev.url {
            Some(u) => {
                let trimmed = u.trim().to_string();
                validate_reply_evidence_url(&label, &trimmed)?;
                Some(trimmed)
            }
            None => None,
        };
        let snippet =
            ev.snippet.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        evidence.push(ReplyDecisionEvidence { label, kind: ev.kind, url, snippet });
    }
    let recommendation = validate_opt_reply_decision_text("recommendation", dec.recommendation)?;
    let mut recommendation_rationale =
        validate_opt_reply_decision_text("recommendation_rationale", dec.recommendation_rationale)?;
    if dec.options.len() > MAX_REPLY_DECISION_OPTIONS {
        return Err(StoreError::BadRequest(format!(
            "decision.options exceeds maximum of {MAX_REPLY_DECISION_OPTIONS}"
        )));
    }
    let mut options: Vec<ReplyDecisionOption> = Vec::with_capacity(dec.options.len());
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut seen_shorthand_labels: BTreeSet<String> = BTreeSet::new();
    for opt in dec.options {
        let label =
            validate_reply_decision_text("options", &opt.label, MAX_REPLY_DECISION_OPTION_CHARS)?;
        let is_shorthand = opt.id.is_empty();
        if is_shorthand && !seen_shorthand_labels.insert(label.clone()) {
            continue;
        }
        let id = if is_shorthand {
            let mut idx = options.len();
            loop {
                let cand = format!("opt_{idx}");
                if !seen_ids.contains(&cand) {
                    break cand;
                }
                idx += 1;
            }
        } else {
            let trimmed_id = opt.id.trim();
            if trimmed_id != opt.id {
                return Err(StoreError::BadRequest(format!(
                    "decision option id '{}' must not have leading or trailing whitespace",
                    opt.id
                )));
            }
            validate_reply_decision_text("options.id", trimmed_id, MAX_REPLY_DECISION_OPTION_CHARS)?
        };
        if !seen_ids.insert(id.clone()) {
            return Err(StoreError::BadRequest(format!("duplicate decision option id '{id}'")));
        }
        options.push(ReplyDecisionOption {
            id,
            label,
            summary: validate_opt_reply_decision_text("options.summary", opt.summary)?,
            tradeoff: validate_opt_reply_decision_text("options.tradeoff", opt.tradeoff)?,
            what_happens_next: validate_opt_reply_decision_text(
                "options.what_happens_next",
                opt.what_happens_next,
            )?,
            door: opt.door,
        });
    }
    let recommended_option_id = match dec.recommended_option_id {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() || !seen_ids.contains(&trimmed) {
                let valid: Vec<&str> = seen_ids.iter().map(String::as_str).collect();
                return Err(StoreError::BadRequest(format!(
                    "recommended_option_id '{trimmed}' does not match any option id in {valid:?}"
                )));
            }
            Some(trimmed)
        }
        None => {
            let matched = recommendation.as_deref().and_then(|r| {
                options
                    .iter()
                    .find(|o| o.id == r || o.label.eq_ignore_ascii_case(r))
                    .map(|o| o.id.clone())
            });
            if matched.is_none() && recommendation_rationale.is_none() {
                recommendation_rationale = recommendation.clone();
            }
            matched
        }
    };
    let policy_grant = dec
        .policy_grant
        .map(|g| validate_reply_policy_grant(g, &options))
        .transpose()?;
    Ok(ReplyDecision {
        question,
        why_blocked,
        if_ignored,
        evidence,
        technical_details,
        options,
        recommended_option_id,
        recommendation_rationale,
        recommendation,
        policy_grant,
    })
}

/// Registered target node kinds that an `inbox_for` edge may reference.
///
/// Kept in lockstep with `packages/services::INBOX_SUBJECT_NODE_KINDS` and
/// `packages/flywheel::INBOX_SUBJECT_NODE_KINDS` (no sibling crate dependency).
pub const INBOX_SUBJECT_NODE_KINDS: &[&str] = &[
    "task",
    "goal",
    "message",
    "feedback",
    "knowledge",
    "digest",
    "branch",
    "request",
    "plugin",
    "flywheel_binding",
    "cos.draft",
    "cos.loop_run",
    "cos.commitment",
];

fn is_valid_inbox_subject(node: &Node) -> bool {
    !node.deleted && INBOX_SUBJECT_NODE_KINDS.iter().any(|k| has_tag(&node.tags, k))
}

pub(crate) struct ReplyDecisionEmitSpec<'a> {
    pub(crate) decision: &'a ReplyDecision,
    pub(crate) actor: &'a str,
    pub(crate) msg_id: &'a str,
    pub(crate) msg_body: &'a str,
    pub(crate) thread_id: Option<&'a str>,
    pub(crate) channel: Option<&'a str>,
    pub(crate) target_node: Option<&'a Node>,
    pub(crate) thread_node: Option<&'a Node>,
    pub(crate) desired_waits: &'a BTreeSet<String>,
    pub(crate) now_ms: i64,
}

/// Allocates a candidate `inbox_decision_<N>` ID and builds the atomic `PutNode`, `inbox_for`
/// `PutEdge`, and `decision.requested` `EmitEvent` ops for a canonical `decision:v1` node emitted
/// from `reply_in_store`.
pub(crate) fn plan_reply_decision_ops(
    store: &dyn StoreBackend,
    spec: &ReplyDecisionEmitSpec<'_>,
    attempt: usize,
) -> Result<(String, Precondition, Vec<CommitOp>), StoreError> {
    if let Some(ref grant) = spec.decision.policy_grant {
        validate_policy_grant_targets(store, grant)?;
    }
    let existing: Vec<String> = store
        .node_query(NodeQuery {
            tags: vec![TAG_INBOX_READ.into()],
            ..Default::default()
        })
        .map_err(StoreError::Internal)?
        .into_iter()
        .map(|n| n.id)
        .collect();
    let mut inbox_id = next_numbered_id("inbox_decision", existing.iter().map(String::as_str));
    if attempt > 0 {
        let suffix = inbox_id
            .strip_prefix("inbox_decision")
            .and_then(|n| n.parse::<u64>().ok())
            .map(|n| n + attempt as u64)
            .unwrap_or(attempt as u64 + 1);
        inbox_id = format!("inbox_decision{suffix}");
    }
    let dec = spec.decision;
    let trimmed_body = spec.msg_body.trim();
    let mut technical_details = dec.technical_details.clone();
    let context = if let Some(ref ctx) = dec.why_blocked {
        ctx.clone()
    } else if !trimmed_body.is_empty() && find_raw_machine_id(trimmed_body).is_none() {
        // `DecisionPacket::validate_structural` rejects control characters (including `\n`)
        // in `context`; flatten multi-line reply bodies and preserve the original in
        // `technical_details` so `store_reply(decision=...)` succeeds without `why_blocked`.
        if trimmed_body.chars().any(char::is_control) {
            if technical_details.is_none() {
                technical_details = Some(trimmed_body.to_string());
            }
            let flat = trimmed_body
                .split(char::is_control)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !flat.is_empty() && find_raw_machine_id(&flat).is_none() {
                flat
            } else {
                dec.question.clone()
            }
        } else {
            trimmed_body.to_string()
        }
    } else {
        if !trimmed_body.is_empty() && technical_details.is_none() {
            technical_details = Some(trimmed_body.to_string());
        }
        dec.question.clone()
    };
    let mut packet = serde_json::Map::new();
    packet.insert("headline".into(), json!(dec.question));
    packet.insert("context".into(), json!(context));
    if let Some(ref v) = dec.if_ignored {
        packet.insert("if_ignored".into(), json!(v));
    }
    if !dec.evidence.is_empty() {
        packet.insert("evidence".into(), json!(dec.evidence));
    }
    if let Some(ref v) = technical_details {
        packet.insert("technical_details".into(), json!(v));
    }
    if !dec.options.is_empty() {
        packet.insert("options".into(), json!(dec.options));
    }
    if let Some(ref v) = dec.recommended_option_id {
        packet.insert("recommended_option_id".into(), json!(v));
    }
    if let Some(ref v) = dec.recommendation_rationale {
        packet.insert("recommendation_rationale".into(), json!(v));
    }
    let target_handles: Vec<String> = spec
        .desired_waits
        .iter()
        .filter(|t| is_human_wait_tag(t))
        .filter_map(|t| t.strip_prefix(WAITING_TAG_PREFIX))
        .map(str::to_string)
        .collect();
    let grant_task_id = dec.policy_grant.as_ref().map(|g| g.task_id.as_str());
    let subject_id = spec
        .target_node
        .filter(|n| is_valid_inbox_subject(n))
        .map(|n| n.id.as_str())
        .or(grant_task_id)
        .or_else(|| spec.thread_node.filter(|n| is_valid_inbox_subject(n)).map(|n| n.id.as_str()))
        .unwrap_or(spec.msg_id);
    let eff_thread_id = spec.thread_id.unwrap_or(spec.msg_id);
    let dkind = if dec.options.len() >= 2 { "choice" } else { "question" };
    let mut metadata = serde_json::Map::new();
    metadata.insert("source".into(), json!("swarm.reply"));
    metadata.insert("message_id".into(), json!(spec.msg_id));
    if let Some(ref grant) = dec.policy_grant {
        metadata.insert("policy_grant".into(), json!(grant));
    }
    let mut inbox_body = json!({
        "inbox_kind": "decision_request",
        "status": "pending",
        "attention_reason": "decision",
        "blocked_kind": "decision_request",
        "request_id": inbox_id,
        "decision_kind": dkind,
        "title": dec.question,
        "prompt": dec.question,
        "context": context,
        "principal": spec.actor,
        "requested_by": spec.actor,
        "created_at": spec.now_ms,
        "decision_packet": Value::Object(packet),
        "decision_status": "open",
        "target_ref": subject_id,
        "thread_id": eff_thread_id,
        "metadata": Value::Object(metadata),
    });
    if let Some(obj) = inbox_body.as_object_mut() {
        if let Some(ch) = spec.channel.map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert("channel".into(), json!(ch));
        }
        if !dec.options.is_empty() {
            obj.insert("options".into(), json!(dec.options));
        }
        if !target_handles.is_empty() {
            obj.insert("handles".into(), json!(target_handles));
        }
    }
    let mut ev_payload = inbox_body.clone();
    if let Some(ev_obj) = ev_payload.as_object_mut() {
        ev_obj.insert("node_id".into(), json!(inbox_id));
        if !ev_obj.contains_key("handles") {
            ev_obj.insert(
                "handles".into(),
                json!(["role:human", spec.actor, format!("node:{inbox_id}")]),
            );
        }
    }
    let mut inbox_tags = vec![
        AttentionReason::Decision.tag_str().to_string(),
        TAG_DECISION_NODE.to_string(),
        TAG_INBOX_READ.to_string(),
        TAG_STATUS_PENDING.to_string(),
    ];
    if let Ok(thread_tag) = impromptu_core::state::normalize_tag(&format!("thread:{eff_thread_id}"))
    {
        inbox_tags.push(thread_tag);
    }
    let pre = Precondition::NodeVersion { id: inbox_id.clone(), expected: 0 };
    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(inbox_id.clone()),
            tags: inbox_tags,
            owner: spec.actor.to_string(),
            body: inbox_body,
        },
        CommitOp::PutEdge {
            actor: spec.actor.to_string(),
            src: inbox_id.clone(),
            dst: Handle::Node(subject_id.to_string()),
            kind: Some(EDGE_KIND_INBOX_FOR_READ.to_string()),
        },
    ];
    if let Some(tid) = grant_task_id.filter(|&tid| tid != subject_id) {
        ops.push(CommitOp::PutEdge {
            actor: spec.actor.to_string(),
            src: inbox_id.clone(),
            dst: Handle::Node(tid.to_string()),
            kind: Some(EDGE_KIND_INBOX_FOR_READ.to_string()),
        });
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_REQUESTED.to_string(),
        actor: spec.actor.to_string(),
        target: inbox_id.clone(),
        payload: ev_payload,
    });
    Ok((inbox_id, pre, ops))
}

/// Canonical `reason` recorded when a human wait on a reply syncs onto a linked goal/task.
pub const WAIT_REASON_THREAD_ASK: &str = "thread_ask";
/// Canonical `reason` recorded when transitioning a legacy goal to `status:waiting_on_human`
/// opens a default human wait.
pub const WAIT_REASON_GOAL_WAITING: &str = "waiting_on_human";

const SYNC_QUERY_LIMIT: usize = 500;
const MAX_REPLY_CLEAR_RETRIES: usize = 3;
const TERMINAL_WORK_EXCLUDE_TAGS: &[&str] = &[
    "status:done",
    "status:archived",
    "status:closed",
    "status:cancelled",
    "status:canceled",
    "status:shipped",
    "status:resolved",
    "status:completed",
    "status:superseded",
    "superseded",
];
const WORK_THREAD_LINK_KEYS: &[&str] = &[
    "origin_thread_id",
    "origin_message_id",
    "origin_thread",
    "origin_node",
    "source_message_id",
    "feedback_id",
    "message_id",
    "thread_id",
    "threadId",
    "activity_thread_id",
    "node_id",
];
const DECISION_ASK_PHRASES: &[&str] = &[
    "say the word",
    "give me the go-ahead",
    "give the go-ahead",
    "give me the green light",
    "give the green light",
    "please confirm",
    "please approve",
    "please decide",
    "please choose",
    "please pick",
    "please sign off",
    "please review and approve",
    "confirm if you",
    "confirm whether",
    "confirm you'd like",
    "confirm you want",
    "reply to confirm",
    "reply to approve",
    "reply with your",
    "let me know which",
    "let me know whether",
    "let me know if you want",
    "let me know if you'd like",
    "let me know if i should",
    "let me know if we should",
    "let me know how you'd like",
    "let me know how you want",
    "need your decision",
    "need your approval",
    "need your confirmation",
    "need your sign-off",
    "need your sign off",
    "need your call",
    "need your go-ahead",
    "need your input",
    "needs your decision",
    "needs your approval",
    "needs your confirmation",
    "needs your sign-off",
    "needs your sign off",
    "needs your go-ahead",
    "waiting for your approval",
    "waiting for your confirmation",
    "waiting for your decision",
    "waiting for your go-ahead",
    "waiting for your sign-off",
    "awaiting your approval",
    "awaiting your confirmation",
    "awaiting your decision",
    "awaiting your go-ahead",
    "awaiting your sign-off",
    "your call on",
];
const NEGATABLE_DECISION_PHRASES: &[&str] = &[
    "decision needed",
    "approval needed",
    "confirmation needed",
    "sign-off needed",
    "sign off needed",
];
const CODE_PLACEHOLDER: &str = " impcode ";

fn body_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn is_isolated_branch(node: &Node) -> bool {
    has_tag(&node.tags, BRANCH_TAG) && node.body["isolated"].as_bool().unwrap_or(true)
}

/// Returns `true` when `node` is a live legacy `goal` node without the canonical `task` tag.
pub fn is_pure_goal_node(node: &Node) -> bool {
    !node.deleted && has_tag(&node.tags, TAG_GOAL) && !has_tag(&node.tags, TAG_TASK)
}

/// Coarse lifecycle status for read-compatible legacy `goal` nodes (retained for wait
/// synchronization and UI projection until `task_migrate` converts them to `task` nodes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyGoalStatus {
    Active,
    WaitingOnHuman,
    Shipped,
    Archived,
}

impl LegacyGoalStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::WaitingOnHuman => "waiting_on_human",
            Self::Shipped => "shipped",
            Self::Archived => "archived",
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::Active => "status:active",
            Self::WaitingOnHuman => "status:waiting_on_human",
            Self::Shipped => "status:shipped",
            Self::Archived => "status:archived",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Shipped | Self::Archived)
    }

    /// Maps a legacy goal or canonical task status string onto [`LegacyGoalStatus`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" | "todo" | "in_progress" | "in_review" | "approved" | "blocked" => {
                Some(Self::Active)
            }
            "waiting_on_human" | "needs_decision" => Some(Self::WaitingOnHuman),
            "shipped" | "done" | "resolved" => Some(Self::Shipped),
            "archived" | "cancelled" | "canceled" | "closed" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Resolves the effective [`LegacyGoalStatus`] from a legacy `goal` node's `status:*` tags
/// (falling back to `body.status`, then [`LegacyGoalStatus::Active`]).
pub fn legacy_goal_status(tags: &[String], body: &Value) -> LegacyGoalStatus {
    let mut from_tags: Option<LegacyGoalStatus> = None;
    let rank = |st: LegacyGoalStatus| match st {
        LegacyGoalStatus::Archived => 0u8,
        LegacyGoalStatus::Shipped => 1,
        LegacyGoalStatus::WaitingOnHuman => 2,
        LegacyGoalStatus::Active => 3,
    };
    for t in tags {
        if t.len() > 7 && t.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("status:")) {
            if let Some(st) = LegacyGoalStatus::parse(&t[7..]) {
                if from_tags.is_none_or(|cur| rank(st) < rank(cur)) {
                    from_tags = Some(st);
                }
            }
        }
    }
    from_tags
        .or_else(|| body.get("status").and_then(Value::as_str).and_then(LegacyGoalStatus::parse))
        .unwrap_or(LegacyGoalStatus::Active)
}

fn is_auto_goal(node: &Node) -> bool {
    node.id.starts_with("goal-auto-")
        || node.id.starts_with("goal-autoh-")
        || body_str(&node.body, "origin_task_id").is_some()
}

fn is_active_work_node(node: &Node) -> bool {
    !node.deleted
        && (has_tag(&node.tags, TAG_GOAL) || has_tag(&node.tags, TAG_TASK))
        && !node_should_clear_waits(&node.tags, &node.body)
        && !is_inactive_work_node(node)
}

fn is_actor_or_inbox(node: &Node) -> bool {
    node.id.starts_with("agent:")
        || node.id.starts_with("human:")
        || has_tag(&node.tags, TAG_ACTOR)
        || has_tag(&node.tags, "inbox")
        || has_tag(&node.tags, "digest")
}

pub(crate) fn has_human_wait_tag<'a>(tags: impl IntoIterator<Item = &'a String>) -> bool {
    tags.into_iter().any(|t| is_human_wait_tag(t))
}

fn is_generic_human_id(id: &str) -> bool {
    matches!(id, "human" | "owner" | "local" | "user" | "you")
}

fn default_human_wait_tag() -> Option<String> {
    WaitTarget::parse(DEFAULT_HUMAN_PRINCIPAL).ok().map(|t| t.to_tag())
}

fn parse_human_wait_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    let cand = if low.contains(':') {
        low
    } else {
        format!("human:{}", low.trim_start_matches('@'))
    };
    WaitTarget::parse(&cand).ok().filter(|t| t.kind() == WaitTargetKind::Human).map(|t| t.to_tag())
}

fn node_body_human_author_tag(node: &Node) -> Option<String> {
    node_body_human_author_tag_from_body(&node.body)
}

fn node_human_owner_or_author_tag(node: &Node) -> Option<String> {
    if is_human_principal(&node.owner) {
        if let Some(tag) = wait_target_for_actor(&node.owner)
            .filter(|t| t.kind() == WaitTargetKind::Human)
            .map(|t| t.to_tag())
        {
            return Some(tag);
        }
    }
    node_body_human_author_tag(node)
}

fn is_human_authored_message(node: &Node) -> bool {
    is_wait_message_node(node)
        && (is_human_principal(&node.owner) || node_body_human_author_tag(node).is_some())
}

fn accept_origin_human_tag(node: &Node, shared: bool) -> Option<String> {
    let default_tag = default_human_wait_tag();
    let keep = |tag: &String| !shared || default_tag.as_ref() != Some(tag);
    node_human_owner_or_author_tag(node)
        .filter(keep)
        .or_else(|| node_body_human_author_tag(node).filter(keep))
}

fn default_human_wait_tag_for_body(store: &dyn StoreBackend, body: &Value) -> Option<String> {
    let shared = is_shared_store(store);
    if let Some(t) = extract_explicit_human_target_from_body(body, shared) {
        return Some(t.to_tag());
    }
    for key in ["origin_message_id", "origin_thread_id", "thread_id"] {
        if let Some(id) = body_str(body, key).and_then(normalize_node_ref) {
            if let Some(node) = store.node_get(&id).ok().flatten().filter(|n| !n.deleted) {
                if let Some(tag) = accept_origin_human_tag(&node, shared) {
                    return Some(tag);
                }
            }
        }
    }
    if shared {
        Some(MULTI_USER_FALLBACK_WAIT_TAG.to_string())
    } else {
        default_human_wait_tag()
    }
}

/// Builds `RemoveTags` / `AddTags` / `PatchNode` ops transitioning a pure legacy `goal` node
/// to `next` in sync with `body.status`.
pub(crate) fn goal_status_transition_ops(
    node: &Node,
    next: LegacyGoalStatus,
    actor: &str,
    now_ms: i64,
) -> Vec<CommitOp> {
    if !is_pure_goal_node(node) || legacy_goal_status(&node.tags, &node.body) == next {
        return Vec::new();
    }
    let next_tag = next.tag();
    let old_status_tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| {
            t.len() > 7
                && t.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("status:"))
                && !t.eq_ignore_ascii_case(next_tag)
        })
        .cloned()
        .collect();
    let mut ops = Vec::new();
    if !old_status_tags.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: old_status_tags,
            actor: actor.to_string(),
        });
    }
    if !has_tag(&node.tags, next_tag) {
        ops.push(CommitOp::AddTags {
            id: node.id.clone(),
            tags: vec![next_tag.to_string()],
            actor: actor.to_string(),
        });
    }
    ops.push(CommitOp::PatchNode {
        id: node.id.clone(),
        patch: json!({ "status": next.as_str(), "updated_at_ms": now_ms }),
        actor: actor.to_string(),
    });
    ops
}

/// Returns status-sync ops when a `WaitTagDelta` flips human-wait presence on a pure `goal`.
pub(crate) fn goal_status_ops_for_wait_delta(
    node: &Node,
    current: &BTreeSet<String>,
    delta: &WaitTagDelta,
    actor: &str,
    now_ms: i64,
) -> Vec<CommitOp> {
    if !is_pure_goal_node(node) || !is_active_work_node(node) {
        return Vec::new();
    }
    let had_human = has_human_wait_tag(current.iter());
    let has_human = has_human_wait_tag(delta.remaining.iter());
    match (legacy_goal_status(&node.tags, &node.body), had_human, has_human) {
        (LegacyGoalStatus::Active, false, true) => {
            goal_status_transition_ops(node, LegacyGoalStatus::WaitingOnHuman, actor, now_ms)
        }
        (LegacyGoalStatus::WaitingOnHuman, true, false) => {
            goal_status_transition_ops(node, LegacyGoalStatus::Active, actor, now_ms)
        }
        _ => Vec::new(),
    }
}

fn effective_human_attention(node: &Node) -> AttentionReason {
    AttentionReason::from_tags(&node.tags)
        .ok()
        .flatten()
        .unwrap_or_else(|| infer_default_human_attention(node))
}

/// CAS-guarded status transition for a live legacy `goal` node, keeping `waiting:*`,
/// `attention:*`, `AwaitsEdge`, and paired `wait.opened`/`wait.resolved` events in sync.
pub fn transition_legacy_goal_status(
    store: &dyn StoreBackend,
    caller: &Caller,
    goal_id: &str,
    next: LegacyGoalStatus,
    expected_version: Option<u64>,
) -> Result<Node, CommitError> {
    let actor = canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
    let goal = store
        .node_get(goal_id)
        .map_err(CommitError::Backend)?
        .filter(is_pure_goal_node)
        .ok_or_else(|| CommitError::Validation(format!("legacy goal '{goal_id}' not found")))?;
    let expected = expected_version.unwrap_or(goal.version);
    if goal.version != expected {
        return Err(CommitError::PreconditionFailed(format!(
            "goal '{goal_id}' version is {}, expected {expected}",
            goal.version
        )));
    }
    let prev = legacy_goal_status(&goal.tags, &goal.body);
    let cur_waits = collect_waiting_tags(&goal.tags);
    let (desired_waits, open_reason, resolve_reason) = if next.is_terminal() {
        (BTreeSet::new(), None, Some(WAIT_REASON_CLOSED))
    } else if next == LegacyGoalStatus::WaitingOnHuman && !has_human_wait_tag(cur_waits.iter()) {
        let mut desired = cur_waits.clone();
        if let Some(tag) = default_human_wait_tag_for_body(store, &goal.body) {
            desired.insert(tag);
        }
        (desired, Some(WAIT_REASON_GOAL_WAITING), None)
    } else if next == LegacyGoalStatus::Active
        && prev == LegacyGoalStatus::WaitingOnHuman
        && has_human_wait_tag(cur_waits.iter())
    {
        let desired = cur_waits.iter().filter(|tag| !is_human_wait_tag(tag)).cloned().collect();
        (desired, None, Some(WAIT_REASON_CLEARED))
    } else {
        (cur_waits.clone(), None, None)
    };
    let delta =
        WaitTagDelta::from_sets(&cur_waits, &desired_waits).map_err(CommitError::Validation)?;
    let tag_sources = if delta.removed.is_empty() {
        BTreeMap::new()
    } else {
        load_waiting_tag_sources(store, &goal.id)
    };
    if !delta.is_empty() && !next.is_terminal() {
        authorize_waiting_mutation(store, &actor, &goal, &delta, &tag_sources)
            .map_err(CommitError::PermissionDenied)?;
    }
    let remaining_has_human = has_human_wait_tag(delta.remaining.iter());
    let attn_ops =
        plan_attention_tag_ops(&goal, &actor, None, remaining_has_human, delta.remaining.is_empty());
    let status_ops = goal_status_transition_ops(&goal, next, &actor, store.now_ms());
    if delta.is_empty() && attn_ops.is_empty() && status_ops.is_empty() {
        return Ok(goal);
    }
    let mut ops = delta.tag_ops(&goal.id, &actor);
    ops.extend(attn_ops);
    ops.extend(status_ops);
    if !delta.is_empty() {
        let fallback = work_fallback_requester(&goal);
        let event_attn = remaining_has_human.then(|| effective_human_attention(&goal));
        ops.extend(delta.event_ops_with_attention(
            &WaitEventCtx {
                node_id: &goal.id,
                actor: &actor,
                resolved_by: None,
                open_reason,
                resolve_reason,
                tag_sources: Some(&tag_sources),
                fallback_requester: fallback.as_deref().or(Some(&actor)),
                wake_via_lifecycle: false,
            },
            event_attn,
        ));
    }
    store.commit_as(
        &Caller::new(&actor),
        &[Precondition::NodeVersion { id: goal.id.clone(), expected }],
        &ops,
    )?;
    store
        .node_get(goal_id)
        .map_err(CommitError::Backend)?
        .ok_or_else(|| CommitError::Backend(format!("legacy goal '{goal_id}' missing after commit")))
}

const PROJECTED_LEGACY_GOAL_KEY: &str = "_projected_legacy_goal";
const PROJECTED_UNTAGGED_WAIT_KEY: &str = "_projected_untagged_waiting_goal";
const TAG_TASK_CONTAINER: &str = "task:container";
const MAX_WAIT_ASK_CHARS: usize = 180;

fn commit_err_to_waiting(err: CommitError) -> WaitingError {
    match err {
        CommitError::PreconditionFailed(m) | CommitError::IdempotencyConflict(m) => {
            WaitingError::Conflict(m)
        }
        CommitError::PermissionDenied(m) => WaitingError::Forbidden(m),
        CommitError::Vetoed { .. } => WaitingError::Forbidden(err.to_string()),
        CommitError::Validation(m) => WaitingError::Invalid(m),
        CommitError::DepthExceeded { .. } | CommitError::Backend(_) => {
            WaitingError::Internal(err.to_string())
        }
    }
}

fn store_err_to_waiting(err: StoreError) -> WaitingError {
    match err {
        StoreError::NotFound(m) => WaitingError::NotFound(m),
        StoreError::BadRequest(m) => WaitingError::Invalid(m),
        StoreError::Internal(m) => WaitingError::Internal(m),
    }
}

fn is_projected_legacy_goal(node: &Node) -> bool {
    has_tag(&node.tags, TAG_GOAL)
        && node.body.get(PROJECTED_LEGACY_GOAL_KEY).and_then(Value::as_bool) == Some(true)
}

/// Returns `true` when `node` is an in-memory projected legacy `goal` carrying
/// `status:waiting_on_human` with no explicit `waiting:human:*` tags.
pub fn is_projected_untagged_waiting_goal(node: &Node) -> bool {
    is_projected_legacy_goal(node)
        && node.body.get(PROJECTED_UNTAGGED_WAIT_KEY).and_then(Value::as_bool) == Some(true)
}

/// Returns the fallback `node:<id>` origin handle for a projected legacy `goal` lacking a
/// `derived_from` edge (returns `None` for canonical `task` nodes).
pub fn projected_legacy_goal_origin(node: &Node) -> Option<String> {
    if !is_projected_legacy_goal(node) {
        return None;
    }
    ["origin_message_id", "origin_thread_id"]
        .into_iter()
        .find_map(|k| body_str(&node.body, k).and_then(normalize_node_ref))
        .map(|id| format!("node:{id}"))
}

/// Projects a live legacy `goal` node into a read-only, in-memory `task`-shaped [`Node`] clone
/// (never persisted) so unified Tasks list/summary/detail projections handle it uniformly.
pub fn project_legacy_goal_as_task_node(store: &dyn StoreBackend, goal: &Node) -> Node {
    let has_children = parent_child_ids(store, &goal.id).is_ok_and(|ids| !ids.is_empty());
    let has_human = has_human_wait_tag(goal.tags.iter());
    let has_human_target = project_waiting_on(&goal.tags).iter().any(is_human_wait_view);
    let status = legacy_goal_status(&goal.tags, &goal.body);
    let mapped = match status {
        LegacyGoalStatus::Shipped => "done",
        LegacyGoalStatus::Archived => "archived",
        LegacyGoalStatus::WaitingOnHuman => "needs_decision",
        LegacyGoalStatus::Active if has_human => "needs_decision",
        LegacyGoalStatus::Active => "in_progress",
    };
    let mut out = goal.clone();
    out.tags
        .retain(|t| !(t.len() > 7 && t.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("status:"))));
    if !has_tag(&out.tags, TAG_TASK) {
        out.tags.push(TAG_TASK.to_string());
    }
    out.tags.push(format!("status:{mapped}"));
    if has_children && !has_tag(&out.tags, TAG_TASK_CONTAINER) {
        out.tags.push(TAG_TASK_CONTAINER.to_string());
    }
    if !out.body.is_object() {
        out.body = json!({});
    }
    if let Some(obj) = out.body.as_object_mut() {
        obj.insert("status".into(), json!(mapped));
        obj.insert(PROJECTED_LEGACY_GOAL_KEY.into(), json!(true));
        if status == LegacyGoalStatus::WaitingOnHuman && !has_human_target {
            obj.insert(PROJECTED_UNTAGGED_WAIT_KEY.into(), json!(true));
        } else {
            obj.remove(PROJECTED_UNTAGGED_WAIT_KEY);
        }
    }
    out
}

fn is_goal_waiting_for_viewer(
    node: &Node,
    waits: &[WaitTargetView],
    matches_viewer: &impl Fn(&WaitTargetView) -> bool,
    shared: bool,
) -> bool {
    if !is_pure_goal_node(node)
        || is_shepherd_terminal_node(node)
        || node_should_clear_waits(&node.tags, &node.body)
    {
        return false;
    }
    if waits.iter().any(is_human_wait_view) {
        waits.iter().any(matches_viewer)
    } else if legacy_goal_status(&node.tags, &node.body) == LegacyGoalStatus::WaitingOnHuman {
        !shared
            || WaitTarget::parse(MULTI_USER_FALLBACK_WAIT_TARGET)
                .ok()
                .is_some_and(|t| matches_viewer(&WaitTargetView::from(t)))
    } else {
        false
    }
}

/// Loads live legacy `goal` nodes awaiting the viewer (including untagged
/// `status:waiting_on_human` goals), projected as read-only in-memory `task`-shaped [`Node`]s.
pub fn load_waiting_legacy_goals_as_tasks(
    store: &dyn StoreBackend,
    active_waits: &ActiveWaitsSnapshot,
    include_superseded: bool,
    matches_viewer: impl Fn(&WaitTargetView) -> bool,
) -> Result<Vec<Node>, String> {
    let mut waits_by_id = BTreeMap::new();
    let mut goal_ids = Vec::new();
    for item in &active_waits.items {
        if item.kind == ActiveWaitNodeKind::Goal {
            if item.waiting_on.iter().any(&matches_viewer) {
                goal_ids.push(item.node_id.clone());
            }
            waits_by_id.insert(item.node_id.clone(), item.waiting_on.clone());
        }
    }
    let mut goals: BTreeMap<String, Node> = BTreeMap::new();
    for chunk in goal_ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        if let StoreReadResult::Snapshot(res) = store.read(StoreRead::Snapshot { reads })? {
            for item in res.results {
                if let StoreReadResult::Node(Some(node)) = item {
                    goals.insert(node.id.clone(), node);
                }
            }
        }
    }
    for node in store.node_query(NodeQuery {
        tags: vec![TAG_GOAL.into(), LegacyGoalStatus::WaitingOnHuman.tag().into()],
        limit: Some(SYNC_QUERY_LIMIT),
        ..Default::default()
    })? {
        goals.entry(node.id.clone()).or_insert(node);
    }
    let shared = !goals.is_empty() && is_shared_store(store);
    Ok(goals
        .into_values()
        .filter(|n| {
            if !include_superseded && has_tag(&n.tags, "superseded") {
                return false;
            }
            let waits =
                waits_by_id.get(&n.id).cloned().unwrap_or_else(|| project_waiting_on(&n.tags));
            is_goal_waiting_for_viewer(n, &waits, &matches_viewer, shared)
        })
        .map(|g| project_legacy_goal_as_task_node(store, &g))
        .collect())
}

/// Inputs for [`patch_legacy_goal`] (status, reply/comment, snooze, and `waiting_on` updates on
/// a read-compatible legacy `goal` node; metadata edits are rejected before any mutation).
pub struct LegacyGoalPatch<'a> {
    pub expected_version: Option<u64>,
    pub has_unsupported_fields: bool,
    pub status: Option<LegacyGoalStatus>,
    pub reply: Option<&'a str>,
    pub source_view: Option<&'a str>,
    pub comment: Option<&'a str>,
    pub deferred_until_ms: Option<i64>,
    pub wait_req: Option<SetWaitingOnReq>,
    pub extra_human_handles: &'a [&'a str],
}

/// Applies a CAS-guarded status/reply/comment/snooze/`waiting_on` update to a live legacy `goal`
/// node, rejecting unsupported task metadata edits before posting any reply. Returns the
/// projected in-memory `task`-shaped [`Node`] and any posted reply message ID.
pub fn patch_legacy_goal(
    store: &dyn StoreBackend,
    caller: &Caller,
    mut goal: Node,
    patch: LegacyGoalPatch<'_>,
) -> Result<(Node, Option<String>), WaitingError> {
    if let Some(exp) = patch.expected_version {
        if goal.version != exp {
            return Err(WaitingError::Conflict(format!(
                "PreconditionFailed: goal '{}' version is {}, expected {exp}",
                goal.id, goal.version
            )));
        }
    }
    if patch.has_unsupported_fields {
        return Err(WaitingError::Invalid(format!(
            "legacy goal '{}' only supports status, reply/comment, deferred_until_ms, and waiting_on updates; run task_migrate before editing task fields",
            goal.id
        )));
    }
    let reload = |id: &str| -> Result<Node, WaitingError> {
        store
            .node_get(id)
            .map_err(WaitingError::Internal)?
            .filter(|n| !n.deleted)
            .ok_or_else(|| WaitingError::NotFound(format!("goal '{id}' not found")))
    };
    let reply_body = patch
        .reply
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| patch.comment.map(str::trim).filter(|s| !s.is_empty()));
    let source_view = patch
        .source_view
        .map(crate::conversation::validate_source_view)
        .transpose()
        .map_err(WaitingError::Invalid)?
        .map(str::to_string);
    if source_view.is_some() && reply_body.is_none() {
        return Err(WaitingError::Invalid("source_view requires a non-empty reply".into()));
    }
    let mut posted_human_reply = false;
    let mut reply_id = None;
    if let Some(text) = reply_body {
        let thread_id = task_origin_thread_id(&goal)
            .filter(|tid| store.node_get(tid).ok().flatten().is_some_and(|n| !n.deleted));
        let out = reply_in_store(
            store,
            caller,
            ReplyReq {
                body: text.to_string(),
                thread_id,
                node_id: Some(goal.id.clone()),
                source_view,
                ..Default::default()
            },
        )
        .map_err(store_err_to_waiting)?;
        if caller.is_human() && !patch.extra_human_handles.is_empty() {
            if let Err(e) = resolve_human_reply_waits_in_store(
                store,
                caller,
                &out.message,
                patch.extra_human_handles,
            ) {
                eprintln!("[swarm] resolve_human_reply_waits (patch_legacy_goal): {e}");
            }
        }
        posted_human_reply = caller.is_human();
        reply_id = Some(out.message.id);
        goal = reload(&goal.id)?;
    }
    let apply_status = match patch.status {
        Some(LegacyGoalStatus::Active)
            if posted_human_reply && has_human_wait_tag(goal.tags.iter()) =>
        {
            None
        }
        other => other,
    };
    if let Some(next) = apply_status {
        goal = transition_legacy_goal_status(store, caller, &goal.id, next, Some(goal.version))
            .map_err(commit_err_to_waiting)?;
    }
    if let Some(until_ms) = patch.deferred_until_ms {
        let actor = canonical_caller_principal(&caller.principal).map_err(WaitingError::Invalid)?;
        let body_patch = if until_ms <= 0 {
            json!({ "deferred_until_ms": null, "deferred_at_ms": null })
        } else {
            json!({ "deferred_until_ms": until_ms, "deferred_at_ms": store.now_ms() })
        };
        store
            .commit_as(
                &Caller::new(&actor),
                &[Precondition::NodeVersion { id: goal.id.clone(), expected: goal.version }],
                &[CommitOp::PatchNode { id: goal.id.clone(), patch: body_patch, actor }],
            )
            .map_err(commit_err_to_waiting)?;
        goal = reload(&goal.id)?;
    }
    if let Some(wr) = patch.wait_req {
        set_waiting_on_typed(store, caller, wr)?;
        goal = reload(&goal.id)?;
    }
    Ok((project_legacy_goal_as_task_node(store, &goal), reply_id))
}

/// Evaluates a typed `waiting` query filter (`me`, `human`, `@<agent>`, or canonical
/// `WaitTarget`, with optional `waiting:` prefix) against projected [`WaitTargetView`]s.
pub fn matches_wait_filter(
    raw: &str,
    waits: &[WaitTargetView],
    matches_viewer: impl Fn(&WaitTargetView) -> bool,
) -> Result<bool, String> {
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix(WAITING_TAG_PREFIX).unwrap_or(trimmed).trim();
    if bare.eq_ignore_ascii_case("me") || bare.eq_ignore_ascii_case("human") {
        return Ok(waits.iter().any(matches_viewer));
    }
    let normalized = if let Some(agent) = bare.strip_prefix('@') {
        format!("agent:{}", agent.trim().to_ascii_lowercase())
    } else {
        bare.to_ascii_lowercase()
    };
    let target =
        WaitTarget::parse(&normalized).map_err(|e| format!("invalid wait filter '{raw}': {e}"))?;
    Ok(waits.iter().any(|w| w.wait_target == target))
}

/// Parses a `PATCH` `waiting_on` field (either a replacement array of target strings or a
/// [`SetWaitingOnReq`] update object) scoped to `node_id`.
pub fn parse_patch_wait_req(node_id: &str, raw: Value) -> Result<SetWaitingOnReq, WaitingError> {
    match raw {
        Value::Array(items) => {
            let mut set = Vec::with_capacity(items.len());
            for it in items {
                let s = it.as_str().ok_or_else(|| {
                    WaitingError::Invalid("waiting_on entries must be strings".into())
                })?;
                set.push(s.to_string());
            }
            Ok(SetWaitingOnReq {
                node_id: node_id.to_string(),
                set: Some(set),
                ..Default::default()
            })
        }
        Value::Object(_) => SetWaitingOnReq::from_node_json(node_id, raw),
        _ => Err(WaitingError::Invalid(
            "waiting_on must be an array of targets or an update object".into(),
        )),
    }
}

/// Viewer-waiting message snippets indexed by directly linked work ID and by `thread_id`.
#[derive(Debug, Default)]
pub struct WaitingMessageAsks {
    pub by_task: HashMap<String, (Option<i64>, String)>,
    by_thread: HashMap<String, (Option<i64>, String)>,
}

impl WaitingMessageAsks {
    /// Collects single-line ask snippets for `msg_wait_ids` awaiting the viewer.
    pub fn collect(
        msg_wait_ids: &[String],
        aux_nodes: &BTreeMap<String, Node>,
        waits_by_node: &HashMap<String, Vec<WaitTargetView>>,
        derived_from: &BTreeMap<String, BTreeSet<String>>,
        non_terminal_ids: &BTreeSet<String>,
        matches_viewer: impl Fn(&WaitTargetView) -> bool,
    ) -> Self {
        let mut out = Self::default();
        if msg_wait_ids.is_empty() {
            return out;
        }
        let mut tasks_by_origin: HashMap<String, Vec<String>> = HashMap::new();
        for (tid, origs) in derived_from {
            if !non_terminal_ids.contains(tid) {
                continue;
            }
            for h in origs {
                let oid = normalize_node_ref(h).unwrap_or_else(|| h.trim().to_string());
                tasks_by_origin.entry(oid).or_default().push(tid.clone());
            }
        }
        for mid in msg_wait_ids {
            let Some(mn) = aux_nodes.get(mid).filter(|n| !n.deleted) else { continue };
            let since = waits_by_node
                .get(mid)
                .and_then(|ws| {
                    ws.iter().filter(|w| matches_viewer(w)).filter_map(|w| w.since_ms).min()
                })
                .or(Some(mn.updated_at));
            let text = body_str(&mn.body, "body")
                .or_else(|| body_str(&mn.body, "text"))
                .map(|raw| {
                    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                    let mut chars = flat.chars();
                    let mut s: String = chars.by_ref().take(MAX_WAIT_ASK_CHARS).collect();
                    if chars.next().is_some() {
                        s.push('…');
                    }
                    s
                })
                .unwrap_or_else(|| "Question awaiting your reply".to_string());
            if let Some(nid) = body_str(&mn.body, "node_id") {
                if non_terminal_ids.contains(nid) {
                    out.by_task.entry(nid.to_string()).or_insert_with(|| (since, text.clone()));
                }
            }
            if let Some(ts) = tasks_by_origin.get(mid) {
                for tid in ts {
                    out.by_task.entry(tid.clone()).or_insert_with(|| (since, text.clone()));
                }
            }
            if !is_isolated_branch(mn) {
                if let Some(th) = body_str(&mn.body, "thread_id").and_then(normalize_node_ref) {
                    match out.by_thread.entry(th) {
                        std::collections::hash_map::Entry::Occupied(mut e) => {
                            if since > e.get().0 {
                                e.insert((since, text));
                            }
                        }
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert((since, text));
                        }
                    }
                }
            }
        }
        out
    }

    /// Returns the newest waiting-message snippet on `node`'s linked thread (used strictly to
    /// label a work node that already carries a viewer wait, never to mark sibling work waiting).
    pub fn thread_question_for(&self, node: &Node) -> Option<String> {
        ["origin_thread_id", "discussion_thread_id", "thread_id"]
            .into_iter()
            .find_map(|k| {
                body_str(&node.body, k)
                    .and_then(normalize_node_ref)
                    .and_then(|tid| self.by_thread.get(&tid))
            })
            .map(|(_, text)| text.clone())
    }
}

fn work_body_link_ids(node: &Node) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        if let Some(id) = normalize_node_ref(raw) {
            if id != node.id {
                out.insert(id);
            }
        }
    };
    for key in WORK_THREAD_LINK_KEYS {
        if let Some(raw) = body_str(&node.body, key) {
            push(raw);
        }
    }
    for key in ["origin_message_ids", "origins"] {
        if let Some(arr) = node.body.get(key).and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                push(raw);
            }
        }
    }
    out
}

fn add_work_edge_link_ids(node_id: &str, edges: &[Edge], out: &mut BTreeSet<String>) {
    for e in edges {
        if matches!(e.kind.trim(), EDGE_KIND_DERIVED_FROM | "origin") && e.dst.starts_with("node:")
        {
            if let Some(id) = normalize_node_ref(&e.dst) {
                if id != node_id {
                    out.insert(id);
                }
            }
        }
    }
}

fn work_directly_matches_msg(node: &Node, edges: &[Edge], msg_id: &str) -> bool {
    if body_str(&node.body, "origin_message_id")
        .and_then(normalize_node_ref)
        .as_deref()
        == Some(msg_id)
    {
        return true;
    }
    edges.iter().any(|e| {
        e.kind.trim() == EDGE_KIND_DERIVED_FROM
            && normalize_node_ref(&e.dst).as_deref() == Some(msg_id)
    })
}

fn work_owns_activity_thread(node: &Node, root_id: &str) -> bool {
    ["thread_id", "threadId", "activity_thread_id"].into_iter().any(|k| {
        body_str(&node.body, k).and_then(normalize_node_ref).as_deref() == Some(root_id)
    })
}

fn work_links_to_root_sync(
    store: &dyn StoreBackend,
    node: &Node,
    root_id: &str,
    anchors: &BTreeSet<String>,
) -> bool {
    let mut links = work_body_link_ids(node);
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return true;
    }
    if let Ok(edges) = store.edge_list(Some(&node.id), None) {
        add_work_edge_link_ids(&node.id, &edges, &mut links);
    }
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return true;
    }
    for lid in links {
        if let Some(ln) = store.node_get(&lid).ok().flatten().filter(is_valid_thread_parent) {
            if walk_to_thread_root(store, ln).is_some_and(|r| r.id == root_id) {
                return true;
            }
        }
    }
    false
}

fn actor_matches_work_node(node: &Node, actor: &str, bound: &BTreeSet<String>) -> bool {
    if bound.contains(&node.id) {
        return true;
    }
    let bare = strip_agent_prefix(actor);
    if node_declared_pm_owner(node).as_deref() == Some(actor) {
        return true;
    }
    for key in ["owner", "dispatched_worker"] {
        if let Some(raw) = body_str(&node.body, key) {
            if raw.eq_ignore_ascii_case(actor)
                || strip_agent_prefix(raw).eq_ignore_ascii_case(bare)
            {
                return true;
            }
        }
    }
    false
}

fn resolve_reply_sync_work_nodes(
    store: &dyn StoreBackend,
    actor: &str,
    target_node: Option<&Node>,
    thread_node: Option<&Node>,
    isolated_branch: bool,
) -> Result<Vec<Node>, String> {
    if isolated_branch {
        return Ok(Vec::new());
    }
    if let Some(tn) = target_node {
        if is_active_work_node(tn) {
            return Ok(vec![tn.clone()]);
        }
    }
    let Some(root) = thread_node
        .filter(|n| is_valid_thread_parent(n))
        .and_then(|n| walk_to_thread_root(store, n.clone()))
    else {
        return Ok(Vec::new());
    };
    if is_isolated_branch(&root) {
        return Ok(Vec::new());
    }
    let mut anchors = BTreeSet::from([root.id.clone()]);
    if let Some(tn) = thread_node {
        anchors.insert(tn.id.clone());
    }
    if let Some(tn) = target_node.filter(|n| is_wait_message_node(n)) {
        anchors.insert(tn.id.clone());
    }

    let bound: BTreeSet<String> = actor_get(store, actor)
        .ok()
        .flatten()
        .map(|a| actor_bound_node_refs(&a).into_iter().collect())
        .unwrap_or_default();
    let canon_actor = canonical_actor_id(actor).unwrap_or_else(|_| actor.to_string());
    let is_pm = is_pm_instance_principal(&canon_actor) || is_pm_shepherd_actor_sync(store, &canon_actor);

    let exclude_tags: Vec<String> =
        TERMINAL_WORK_EXCLUDE_TAGS.iter().map(|s| (*s).to_string()).collect();
    let mut candidates: BTreeMap<String, Node> = BTreeMap::new();
    for bid in &bound {
        if let Some(n) = store.node_get(bid)?.filter(is_active_work_node) {
            if work_links_to_root_sync(store, &n, &root.id, &anchors) {
                candidates.insert(n.id.clone(), n);
            }
        }
    }
    for aid in &anchors {
        let dst = format!("node:{aid}");
        for e in store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_DERIVED_FROM))? {
            if !candidates.contains_key(&e.src) {
                if let Some(n) = store.node_get(&e.src)?.filter(is_active_work_node) {
                    candidates.insert(n.id.clone(), n);
                }
            }
        }
    }
    for tag in [TAG_GOAL, TAG_TASK] {
        let rows = store.node_query(NodeQuery {
            tags: vec![tag.into()],
            exclude_tags: exclude_tags.clone(),
            limit: Some(SYNC_QUERY_LIMIT),
            ..Default::default()
        })?;
        for n in rows {
            if candidates.contains_key(&n.id) || !is_active_work_node(&n) {
                continue;
            }
            let links = work_body_link_ids(&n);
            if links.contains(&root.id) || links.iter().any(|id| anchors.contains(id)) {
                candidates.insert(n.id.clone(), n);
            }
        }
    }
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // A scoped PM shepherd syncs strictly to its own shepherded goal/task on this thread,
    // never to a peeled-off sibling task or a spun-off PM's goal sharing `origin_thread_id`.
    if is_pm {
        let owned: Vec<Node> = candidates
            .values()
            .filter(|n| {
                node_declared_pm_owner(n).as_deref() == Some(canon_actor.as_str())
                    || bound.contains(&n.id)
            })
            .cloned()
            .collect();
        let owned_goals: Vec<Node> =
            owned.iter().filter(|n| is_pure_goal_node(n)).cloned().collect();
        if !owned_goals.is_empty() {
            return Ok(owned_goals);
        }
        return Ok(owned);
    }

    let mut pool: Vec<Node> = candidates.into_values().collect();
    if let Some(sub_msg) = target_node.filter(|n| is_wait_message_node(n) && n.id != root.id) {
        let narrowed: Vec<Node> = pool
            .iter()
            .filter(|n| {
                let edges = store
                    .edge_list_kind(Some(&n.id), None, Some(EDGE_KIND_DERIVED_FROM))
                    .unwrap_or_default();
                work_directly_matches_msg(n, &edges, &sub_msg.id)
            })
            .cloned()
            .collect();
        if !narrowed.is_empty() {
            pool = narrowed;
        }
    }
    let activity_owners: Vec<Node> =
        pool.iter().filter(|n| work_owns_activity_thread(n, &root.id)).cloned().collect();
    if !activity_owners.is_empty() {
        pool = activity_owners;
    }

    let manual_goals: Vec<Node> =
        pool.iter().filter(|n| is_pure_goal_node(n) && !is_auto_goal(n)).cloned().collect();
    if manual_goals.len() == 1 {
        return Ok(manual_goals);
    }
    if manual_goals.len() > 1 {
        if let Some(shep) = resolve_active_pm_for_node_sync(store, &root.id, true).ok().flatten() {
            if let Some(g) = manual_goals.into_iter().find(|n| n.id == shep.goal_id) {
                return Ok(vec![g]);
            }
        }
        return Ok(Vec::new());
    }

    let tasks: Vec<Node> = pool.iter().filter(|n| has_tag(&n.tags, TAG_TASK)).cloned().collect();
    if !tasks.is_empty() {
        let task_ids: BTreeSet<String> = tasks.iter().map(|t| t.id.clone()).collect();
        let top_tasks: Vec<Node> = tasks
            .into_iter()
            .filter(|t| {
                let edges = store.edge_list(Some(&t.id), None).unwrap_or_default();
                !edges.iter().any(|e| {
                    matches!(e.kind.trim(), EDGE_KIND_SUBTASK_OF | EDGE_KIND_STEP_OF)
                        && normalize_node_ref(&e.dst).is_some_and(|pid| task_ids.contains(&pid))
                })
            })
            .collect();
        if top_tasks.len() == 1 {
            return Ok(top_tasks);
        }
        let mine: Vec<Node> = top_tasks
            .into_iter()
            .filter(|t| actor_matches_work_node(t, &canon_actor, &bound))
            .collect();
        if mine.len() == 1 {
            return Ok(mine);
        }
        return Ok(Vec::new());
    }

    let auto_goals: Vec<Node> = pool.into_iter().filter(is_pure_goal_node).collect();
    if auto_goals.len() == 1 {
        return Ok(auto_goals);
    }
    Ok(Vec::new())
}

/// Inputs for [`append_reply_work_wait_sync_ops`].
pub(crate) struct ReplyWorkWaitSyncSpec<'a> {
    pub actor: &'a str,
    pub desired_waits: &'a BTreeSet<String>,
    pub target_node: Option<&'a Node>,
    pub thread_node: Option<&'a Node>,
    pub isolated_branch: bool,
    pub now_ms: i64,
}

/// Appends CAS preconditions and ops syncing newly opened `waiting:human:*` tags from an agent
/// reply onto its linked active `goal`/`task` (with `wake_via_lifecycle: true` to avoid
/// double-waking the human alongside the reply message's own `wait.opened`).
pub(crate) fn append_reply_work_wait_sync_ops(
    store: &dyn StoreBackend,
    spec: &ReplyWorkWaitSyncSpec<'_>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    let actor = spec.actor;
    if is_human_principal(actor) || is_store_principal(actor) || spec.isolated_branch {
        return Ok(());
    }
    let human_waits: BTreeSet<String> = spec
        .desired_waits
        .iter()
        .filter(|t| WaitTarget::from_tag(t).is_ok_and(|wt| is_human_or_privileged_role_target(&wt)))
        .cloned()
        .collect();
    if human_waits.is_empty() {
        return Ok(());
    }
    let empty_sources = BTreeMap::new();
    for work in resolve_reply_sync_work_nodes(
        store,
        actor,
        spec.target_node,
        spec.thread_node,
        spec.isolated_branch,
    )? {
        let cur = collect_waiting_tags(&work.tags);
        let mut next = cur.clone();
        next.extend(human_waits.iter().cloned());
        let delta = WaitTagDelta::from_sets(&cur, &next)?;
        let status_ops = if is_pure_goal_node(&work)
            && legacy_goal_status(&work.tags, &work.body) == LegacyGoalStatus::Active
        {
            goal_status_transition_ops(&work, LegacyGoalStatus::WaitingOnHuman, actor, spec.now_ms)
        } else {
            Vec::new()
        };
        let attn_ops = plan_attention_tag_ops(&work, actor, None, true, false);
        if delta.is_empty() && status_ops.is_empty() && attn_ops.is_empty() {
            continue;
        }
        if authorize_waiting_mutation(store, actor, &work, &delta, &empty_sources).is_err() {
            continue;
        }
        pre.push(Precondition::NodeVersion { id: work.id.clone(), expected: work.version });
        ops.extend(delta.tag_ops(&work.id, actor));
        ops.extend(attn_ops);
        ops.extend(status_ops);
        if !delta.is_empty() {
            let attn = effective_human_attention(&work);
            ops.extend(delta.event_ops_with_attention(
                &WaitEventCtx {
                    node_id: &work.id,
                    actor,
                    resolved_by: None,
                    open_reason: Some(WAIT_REASON_THREAD_ASK),
                    resolve_reason: None,
                    tag_sources: None,
                    fallback_requester: Some(actor),
                    wake_via_lifecycle: true,
                },
                Some(attn),
            ));
        }
    }
    Ok(())
}

fn reply_parent_refs(
    msg_id: &str,
    body: &Value,
    edges: &[Edge],
) -> (Vec<String>, Option<String>) {
    let mut parents = Vec::new();
    let mut push = |raw: &str| {
        if let Some(id) = normalize_node_ref(raw) {
            if id != msg_id && !parents.contains(&id) {
                parents.push(id);
            }
        }
    };
    for key in REPLY_PARENT_BODY_KEYS {
        if let Some(raw) = body_str(body, key) {
            push(raw);
        }
    }
    for e in edges {
        if is_reply_edge_kind(&e.kind) && e.dst.starts_with("node:") {
            push(&e.dst);
        }
    }
    let explicit_node = ["node_id", "nodeId"]
        .into_iter()
        .find_map(|k| body_str(body, k).and_then(normalize_node_ref))
        .filter(|id| id != msg_id);
    if let Some(ref nid) = explicit_node {
        push(nid);
    }
    (parents, explicit_node)
}

#[derive(Clone, Copy, Default)]
struct HumanClearRoles {
    owner: bool,
    admin: bool,
}

impl HumanClearRoles {
    fn from_tags(tags: &[String]) -> Self {
        Self { owner: has_tag(tags, "role:owner"), admin: has_tag(tags, "role:admin") }
    }
}

fn compute_human_clear_tags(
    actor: &str,
    msg_body: &Value,
    msg_own_waits: &BTreeSet<String>,
    extra_human_handles: &[&str],
    thread_root: Option<&Node>,
    actor_roles: HumanClearRoles,
    shared: bool,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if !is_human_principal(actor) {
        return out;
    }
    let Some(actor_target) =
        wait_target_for_actor(actor).filter(|t| t.kind() == WaitTargetKind::Human)
    else {
        return out;
    };
    let actor_tag = actor_target.to_tag();
    out.insert(actor_tag.clone());
    if !shared && is_generic_human_id(actor_target.id()) {
        if let Some(def) = default_human_wait_tag() {
            out.insert(def);
        }
        let mut added_extra = false;
        for raw in extra_human_handles {
            if let Some(tag) = parse_human_wait_tag(raw) {
                if WaitTarget::from_tag(&tag).is_ok_and(|t| !is_generic_human_id(t.id())) {
                    out.insert(tag);
                    added_extra = true;
                }
            }
        }
        if !added_extra {
            if let Some(author_tag) = node_body_human_author_tag_from_body(msg_body) {
                out.insert(author_tag);
            }
        }
    } else if !shared {
        // Concrete human principal (`human:alice`): never trust `body.author` or extra handles
        // so `human:bob` cannot clear `human:alice`. Also clear generic `waiting:human:owner`
        // only when this caller holds `role:owner` or matches the concrete `body.author` of a
        // `human:owner`-owned thread root.
        let root_matches_owner = thread_root.is_some_and(|root| {
            root.owner.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && node_body_human_author_tag(root).as_ref() == Some(&actor_tag)
        });
        if actor_roles.owner || root_matches_owner {
            if let Some(def) = default_human_wait_tag() {
                out.insert(def);
            }
        }
    } else {
        if actor_roles.owner {
            out.insert(MULTI_USER_FALLBACK_WAIT_TAG.to_string());
        }
        if actor_roles.admin {
            out.insert(MULTI_USER_ADMIN_WAIT_TAG.to_string());
        }
    }
    for own in msg_own_waits {
        out.remove(own);
    }
    out
}

fn node_body_human_author_tag_from_body(body: &Value) -> Option<String> {
    let raw = body_str(body, "author")?;
    let low = raw.to_ascii_lowercase();
    low.starts_with("human:").then(|| parse_human_wait_tag(&low)).flatten()
}

fn work_fallback_requester(node: &Node) -> Option<String> {
    node_declared_pm_owner(node)
        .or_else(|| {
            body_str(&node.body, "owner")
                .filter(|s| !is_store_principal(s))
                .map(str::to_string)
        })
        .or_else(|| node_wait_requester(node))
}

const TAG_INBOX_READ: &str = "inbox";
const EDGE_KIND_INBOX_FOR_READ: &str = "inbox_for";
const TAG_DECISION_NODE: &str = "decision:v1";
const TAG_STATUS_PENDING: &str = "status:pending";
const EVENT_DECISION_REQUESTED: &str = "decision.requested";
const EVENT_DECISION_CLARIFYING: &str = "decision.clarifying";
const EVENT_DECISION_REOPENED: &str = "decision.reopened";
const EVENT_DECISION_ANSWERED: &str = "decision.answered";
const EVENT_DECISION_RESOLVED: &str = "decision.resolved";
const COMPUTER_APPROVAL_TRIGGERS: &[&str] =
    &["host_session_open", "safety_decision_require_confirmation"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HumanReplyIntent {
    Clarify,
    Decide,
}

fn reply_text_of(body: &Value) -> Option<&str> {
    body_str(body, "body").or_else(|| body_str(body, "text"))
}

fn explicit_decision_action(body: &Value) -> Option<HumanReplyIntent> {
    if let Some(raw) = body_str(body, "decision_action").or_else(|| body_str(body, "action")) {
        match raw.to_ascii_lowercase().as_str() {
            "ask_question" | "clarify" | "question" => return Some(HumanReplyIntent::Clarify),
            "decide" | "choose" | "other_direction" | "resolve" => {
                return Some(HumanReplyIntent::Decide);
            }
            _ => {}
        }
    }
    if body_str(body, "option_id").is_some() || body_str(body, "other_direction").is_some() {
        return Some(HumanReplyIntent::Decide);
    }
    None
}

fn strip_leading_filler(mut s: &str) -> &str {
    const FILLERS: &[&str] = &[
        "either way",
        "otherwise",
        "anyways",
        "anyway",
        "please",
        "let's",
        "still",
        "also",
        "lets",
        "okay",
        "plus",
        "sure",
        "yeah",
        "and",
        "btw",
        "but",
        "yep",
        "yes",
        "oh",
        "ok",
        "so",
        "i",
    ];
    loop {
        let trimmed = s.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ':');
        let mut next = None;
        for prefix in FILLERS {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                if rest.starts_with(|c: char| c.is_whitespace() || c == ',' || c == ':') {
                    next = Some(rest);
                    break;
                }
            }
        }
        match next {
            Some(r) => s = r,
            None => return trimmed,
        }
    }
}

fn starts_with_decision_clause(clause: &str) -> bool {
    let low = clause.trim().replace('\u{2019}', "'").to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    let core = strip_leading_filler(&low);
    const EXACT_OR_PREFIX: &[&str] = &[
        "approved",
        "approve",
        "lgtm",
        "ship it",
        "go ahead",
        "go with",
        "choose",
        "pick",
        "select",
        "proceed",
        "reject",
        "rejected",
        "denied",
        "deny",
        "cancel",
        "do option",
        "take option",
        "sounds good, go",
    ];
    EXACT_OR_PREFIX.iter().any(|p| {
        core.strip_prefix(p).is_some_and(|rest| {
            rest.is_empty()
                || rest.starts_with(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | '.' | '!' | ':' | ';')
                })
        })
    })
}

fn is_standalone_option_choice(sentence: &str, option_sets: &[Option<&Value>]) -> bool {
    let stem = sentence.trim().trim_end_matches(['.', '!', ';', ' ']).trim();
    if stem.is_empty() {
        return false;
    }
    if option_sets.iter().any(|opts| text_matches_any_option_exact(stem, *opts)) {
        return true;
    }
    let low = stem.replace('\u{2019}', "'").to_ascii_lowercase();
    let core = strip_leading_filler(&low);
    core.strip_prefix("option ").is_some_and(|rest| {
        let tok = rest.trim();
        !tok.is_empty() && tok.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    })
}

fn text_matches_any_option_exact(text: &str, options: Option<&Value>) -> bool {
    let want = text.trim();
    if want.is_empty() {
        return false;
    }
    let Some(arr) = options.and_then(Value::as_array) else {
        return false;
    };
    arr.iter().any(|item| match item {
        Value::String(s) => s.trim().eq_ignore_ascii_case(want),
        Value::Object(_) => {
            body_str(item, "id").is_some_and(|id| id.eq_ignore_ascii_case(want))
                || body_str(item, "label").is_some_and(|l| l.eq_ignore_ascii_case(want))
        }
        _ => false,
    })
}

/// Classifies a human reply targeting a decision as either a clarifying question (preserving
/// `options[]` and `waiting:human:*`) or an explicit decision (`Answered`).
fn classify_human_reply_intent(
    msg_body: &Value,
    option_sets: &[Option<&Value>],
) -> HumanReplyIntent {
    if let Some(explicit) = explicit_decision_action(msg_body) {
        return explicit;
    }
    let Some(raw_text) = reply_text_of(msg_body) else {
        return HumanReplyIntent::Decide;
    };
    if option_sets.iter().any(|opts| text_matches_any_option_exact(raw_text, *opts)) {
        return HumanReplyIntent::Decide;
    }
    let stripped = strip_markdown_for_ask_scan(raw_text);
    let mut cleaned_tokens = Vec::new();
    let mut has_question = false;
    for tok in stripped.split_whitespace() {
        if is_url_like_token(tok) {
            continue;
        }
        let tail = tok.trim_end_matches([')', ']', '"', '\'', '!', '*', '_']);
        if tail.ends_with('?') && !tail.contains('=') {
            let stem = tail.trim_end_matches('?');
            if stem.chars().any(|c| c.is_ascii_alphanumeric()) {
                has_question = true;
            }
        }
        cleaned_tokens.push(tok);
    }
    if !has_question {
        return HumanReplyIntent::Decide;
    }
    // If a non-question sentence (or leading comma-separated decision clause such as
    // "Approved, can you also add a test?") explicitly commits a decision, treat as Decide.
    let joined = cleaned_tokens.join(" ");
    for seg in joined.split_inclusive(['.', '!', '?', '\n', ';']) {
        let s = seg.trim();
        if s.is_empty() {
            continue;
        }
        let ends_q = s.trim_end_matches([')', ']', '"', '\'', '*', '_']).ends_with('?');
        if !ends_q
            && (starts_with_decision_clause(s) || is_standalone_option_choice(s, option_sets))
        {
            return HumanReplyIntent::Decide;
        }
        if ends_q {
            let low = s.replace('\u{2019}', "'").to_ascii_lowercase();
            let core = strip_leading_filler(&low);
            if let Some((head, tail)) = core.split_once(',') {
                let tail_low = tail.trim();
                let is_tag_q = tail_low.starts_with("or ")
                    || matches!(
                        tail_low.trim_end_matches('?').trim(),
                        "right" | "ok" | "okay" | "yes" | "no" | "yeah" | "correct" | "sure"
                    );
                if !is_tag_q && starts_with_decision_clause(head) {
                    return HumanReplyIntent::Decide;
                }
            }
        }
    }
    HumanReplyIntent::Clarify
}

fn match_chosen_option_id(msg_body: &Value, packet: &Value) -> Option<(String, String)> {
    let arr = packet.get("options").and_then(Value::as_array)?;
    let opts: Vec<(&str, &str)> =
        arr.iter().filter_map(|o| Some((body_str(o, "id")?, body_str(o, "label")?))).collect();
    if opts.is_empty() {
        return None;
    }
    if let Some(oid) = body_str(msg_body, "option_id") {
        return opts
            .iter()
            .find(|(id, _)| *id == oid)
            .map(|(id, l)| ((*id).to_string(), (*l).to_string()));
    }
    let raw = reply_text_of(msg_body)?.trim();
    if let Some((id, l)) =
        opts.iter().find(|(id, l)| id.eq_ignore_ascii_case(raw) || l.eq_ignore_ascii_case(raw))
    {
        return Some(((*id).to_string(), (*l).to_string()));
    }
    let low = raw.replace('\u{2019}', "'").to_ascii_lowercase();
    let trimmed = low.trim_end_matches(['.', '!', ',', ';', ' ']);
    let mut core = strip_leading_filler(trimmed);
    for verb in ["choose ", "pick ", "select ", "go with ", "take ", "do ", "approve "] {
        if let Some(rest) = core.strip_prefix(verb) {
            core = rest.trim_start();
            break;
        }
    }
    if matches!(
        core,
        "recommended"
            | "the recommended"
            | "the recommended option"
            | "recommended option"
            | "default"
    ) {
        if let Some(rec) = body_str(packet, "recommended_option_id") {
            return opts
                .iter()
                .find(|(id, _)| *id == rec)
                .map(|(id, l)| ((*id).to_string(), (*l).to_string()));
        }
    }
    let without_opt = core.strip_prefix("option ").map(str::trim).unwrap_or(core);
    if let Some((id, l)) = opts.iter().find(|(id, l)| {
        id.eq_ignore_ascii_case(core)
            || l.eq_ignore_ascii_case(core)
            || id.eq_ignore_ascii_case(without_opt)
            || l.eq_ignore_ascii_case(without_opt)
    }) {
        return Some(((*id).to_string(), (*l).to_string()));
    }
    if !without_opt.is_empty() && !without_opt.contains(char::is_whitespace) {
        let opt_under = format!("option_{without_opt}");
        let opt_dash = format!("option-{without_opt}");
        let opt_pref = format!("option {without_opt}");
        let mut hits = opts.iter().filter(|(id, label)| {
            let id_l = id.to_ascii_lowercase();
            let lb_l = label.to_ascii_lowercase();
            let label_starts = |pref: &str| {
                lb_l.strip_prefix(pref).is_some_and(|r| r.starts_with(['.', ':', ')', ' ', '-']))
            };
            id_l == opt_under
                || id_l == opt_dash
                || label_starts(without_opt)
                || label_starts(&opt_pref)
        });
        if let (Some((id, l)), None) = (hits.next(), hits.next()) {
            return Some(((*id).to_string(), (*l).to_string()));
        }
    }
    None
}

fn is_open_or_clarifying_embedded_decision(body: &Value) -> bool {
    let Some(dec) = body.get("decision").filter(|v| v.is_object()) else {
        return false;
    };
    match body_str(dec, "status").or_else(|| body_str(dec, "decision_status")) {
        None => true,
        Some(s) => matches!(s.to_ascii_lowercase().as_str(), "open" | "clarifying"),
    }
}

fn is_canonical_decision_inbox_candidate(node: &Node, want_statuses: &[&str]) -> bool {
    if node.deleted
        || !has_tag(&node.tags, TAG_INBOX_READ)
        || has_tag(&node.tags, TAG_TASK)
        || has_tag(&node.tags, TAG_GOAL)
        || has_tag(&node.tags, "knowledge")
    {
        return false;
    }
    let b = &node.body;
    if !body_str(b, "inbox_kind").is_some_and(|k| k.eq_ignore_ascii_case("decision_request"))
        || !body_str(b, "status").is_some_and(|s| s.eq_ignore_ascii_case("pending"))
        || !b.get("decision_packet").is_some_and(Value::is_object)
    {
        return false;
    }
    // Never auto-transition computer-use approvals or quorum/command-gated decision requests;
    // reuse ApprovalPolicy::from_node_body so malformed fields fail closed.
    if b.pointer("/metadata/trigger")
        .and_then(Value::as_str)
        .is_some_and(|s| COMPUTER_APPROVAL_TRIGGERS.contains(&s.trim()))
        || body_str(b, "command_id").is_some()
        || !matches!(ApprovalPolicy::from_node_body(b, PolicyRole::Owner), Ok((_, false)))
    {
        return false;
    }
    body_str(b, "decision_status")
        .is_some_and(|s| want_statuses.iter().any(|w| s.eq_ignore_ascii_case(w)))
}

fn decision_allows_clear_tags(
    node: &Node,
    awaits_edges: &[Edge],
    clear_tags: &BTreeSet<String>,
    actor_roles: HumanClearRoles,
) -> bool {
    let mut human_tags = BTreeSet::new();
    let mut role_human = false;
    let mut role_owner = false;
    let mut role_admin = false;
    fn collect_handle(
        raw: &str,
        human_tags: &mut BTreeSet<String>,
        role_human: &mut bool,
        role_owner: &mut bool,
        role_admin: &mut bool,
    ) {
        let s = raw.trim();
        if is_human_principal(s) {
            if let Some(tag) = parse_human_wait_tag(s) {
                human_tags.insert(tag);
            }
        } else if s.eq_ignore_ascii_case("role:human") {
            *role_human = true;
        } else if s.eq_ignore_ascii_case("role:owner") {
            *role_owner = true;
        } else if s.eq_ignore_ascii_case("role:admin") {
            *role_admin = true;
        }
    }
    for e in awaits_edges {
        if e.kind == EDGE_KIND_AWAITS {
            collect_handle(&e.dst, &mut human_tags, &mut role_human, &mut role_owner, &mut role_admin);
        }
    }
    for t in collect_waiting_tags(&node.tags) {
        if is_human_wait_tag(&t) {
            human_tags.insert(t);
        }
    }
    if human_tags.is_empty() && !role_human && !role_owner && !role_admin {
        for key in ["handles", "target_handles"] {
            if let Some(arr) = node.body.get(key).and_then(Value::as_array) {
                for raw in arr.iter().filter_map(Value::as_str) {
                    collect_handle(
                        raw,
                        &mut human_tags,
                        &mut role_human,
                        &mut role_owner,
                        &mut role_admin,
                    );
                }
            }
        }
    }
    (human_tags.is_empty() && !role_owner && !role_admin)
        || role_human
        || human_tags.iter().any(|t| clear_tags.contains(t))
        || (role_owner && actor_roles.owner)
        || (role_admin && (actor_roles.owner || actor_roles.admin))
}

struct DecisionLinkScope<'a> {
    explicit_decision_id: Option<&'a str>,
    explicit_work_id: Option<&'a str>,
    thread_root_id: Option<&'a str>,
    anchor_ids: &'a BTreeSet<String>,
    in_isolated_branch: bool,
}

fn decision_subject_ref(node: &Node, edges: &[Edge]) -> Option<String> {
    edges
        .iter()
        .find(|e| e.kind == EDGE_KIND_INBOX_FOR_READ)
        .and_then(|e| normalize_node_ref(&e.dst))
        .or_else(|| {
            ["target_ref", "task_id", "node_id"]
                .into_iter()
                .find_map(|k| body_str(&node.body, k).and_then(normalize_node_ref))
        })
}

fn decision_matches_scope(node: &Node, edges: &[Edge], scope: &DecisionLinkScope<'_>) -> bool {
    if scope.in_isolated_branch {
        return false;
    }
    if let Some(did) = scope.explicit_decision_id {
        return node.id == did;
    }
    let subj = decision_subject_ref(node, edges);
    if let Some(wid) = scope.explicit_work_id {
        if let Some(ref s) = subj {
            return s == wid;
        }
    }
    if subj.as_ref().is_some_and(|s| scope.anchor_ids.contains(s)) {
        return true;
    }
    let dec_th = body_str(&node.body, "thread_id").and_then(normalize_node_ref);
    dec_th.is_some_and(|th| {
        scope.thread_root_id == Some(th.as_str()) || scope.anchor_ids.contains(&th)
    })
}

fn decision_event_handles(node: &Node, include_human: bool) -> Vec<String> {
    let mut handles = vec![format!("node:{}", node.id)];
    if let Some(req) = body_str(&node.body, "requested_by")
        .or_else(|| body_str(&node.body, "principal"))
        .and_then(|r| canonical_caller_principal(r).ok())
    {
        if !handles.contains(&req) {
            handles.push(req);
        }
    }
    if include_human {
        if let Some(arr) = node.body.get("handles").and_then(Value::as_array) {
            for h in arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if !handles.iter().any(|x| x == h) {
                    handles.push(h.to_string());
                }
            }
        } else {
            handles.push("role:human".into());
        }
    }
    handles
}

fn rewrite_decision_tags(
    existing: &[String],
    inbox_status_tag: &str,
    keep_attention: bool,
    drop_waits: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let mut out: Vec<String> = existing
        .iter()
        .filter(|t| {
            !t.starts_with("status:")
                && (keep_attention || !t.starts_with("attention:"))
                && !drop_waits.is_some_and(|dw| dw.contains(*t))
        })
        .cloned()
        .collect();
    out.push(inbox_status_tag.to_string());
    if !out.iter().any(|t| t == TAG_DECISION_NODE) {
        out.push(TAG_DECISION_NODE.to_string());
    }
    if keep_attention && !out.iter().any(|t| t.starts_with("attention:")) {
        out.push("attention:decision".to_string());
    }
    out
}

struct DecisionReplyCtx<'a> {
    commit_actor: &'a str,
    reply_actor: &'a str,
    msg_id: &'a str,
    msg_body: &'a Value,
    now_ms: i64,
}

fn append_clarify_decision_ops(
    dec: &Node,
    rctx: &DecisionReplyCtx<'_>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> bool {
    let Some(question) = reply_text_of(rctx.msg_body) else {
        return false;
    };
    let mut qa =
        dec.body.get("clarifications").and_then(Value::as_array).cloned().unwrap_or_default();
    if qa.iter().any(|c| body_str(c, "question_message_id") == Some(rctx.msg_id)) {
        return false;
    }
    let entry = json!({
        "question": question,
        "asked_by": rctx.reply_actor,
        "asked_at_ms": rctx.now_ms,
        "question_message_id": rctx.msg_id,
    });
    qa.push(entry.clone());
    let mut body = dec.body.clone();
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let prev_st = body_str(&dec.body, "decision_status").unwrap_or("open");
    obj.insert("decision_status".into(), json!("clarifying"));
    obj.insert("clarifications".into(), Value::Array(qa));
    let tags = rewrite_decision_tags(&dec.tags, TAG_STATUS_PENDING, true, None);
    pre.push(Precondition::NodeVersion { id: dec.id.clone(), expected: dec.version });
    ops.push(CommitOp::PutNode { id: Some(dec.id.clone()), tags, owner: dec.owner.clone(), body });
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_CLARIFYING.into(),
        actor: rctx.commit_actor.to_string(),
        target: dec.id.clone(),
        payload: json!({
            "node_id": dec.id,
            "request_id": dec.id,
            "status": "pending",
            "prev_decision_status": prev_st,
            "decision_status": "clarifying",
            "actor": rctx.reply_actor,
            "at_ms": rctx.now_ms,
            "clarification": entry,
            "handles": decision_event_handles(dec, false),
        }),
    });
    true
}

fn options_have_policy_grant(options: Option<&Value>) -> bool {
    options
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|o| o.get("policy_grant").is_some_and(|v| !v.is_null())))
}

fn decision_has_policy_grant(body: &Value) -> bool {
    body.pointer("/metadata/policy_grant").is_some_and(|v| !v.is_null())
        || options_have_policy_grant(body.get("options"))
        || options_have_policy_grant(body.pointer("/decision_packet/options"))
}

fn is_open_policy_grant_decision(node: &Node) -> bool {
    if node.deleted
        || !has_tag(&node.tags, TAG_INBOX_READ)
        || !has_tag(&node.tags, TAG_DECISION_NODE)
        || !decision_has_policy_grant(&node.body)
    {
        return false;
    }
    let status_pending = match body_str(&node.body, "status") {
        Some(s) => s.eq_ignore_ascii_case("pending"),
        None => has_tag(&node.tags, TAG_STATUS_PENDING),
    };
    status_pending
        && body_str(&node.body, "decision_status")
            .is_some_and(|s| s.eq_ignore_ascii_case("open") || s.eq_ignore_ascii_case("clarifying"))
}

/// Returns `true` when a chat reply may auto-answer `dec` with `chosen_option_id`.
///
/// Decisions carrying a non-null `metadata.policy_grant` or `options[].policy_grant` require a
/// direct owner co-commit for grant/one-way choices, so chat replies fail closed on free-text,
/// malformed grants, option-level grants, `one_way` options, and the grant-pinned `option_id`.
/// Only an explicit match to a non-grant `two_way` option on a valid `metadata.policy_grant`
/// decision may resolve via chat.
fn policy_grant_allows_chat_answer(
    dec_body: &Value,
    packet: &Value,
    chosen_option_id: Option<&str>,
) -> bool {
    if !decision_has_policy_grant(dec_body) {
        return true;
    }
    if options_have_policy_grant(dec_body.get("options"))
        || options_have_policy_grant(packet.get("options"))
    {
        return false;
    }
    let Some(chosen_id) = chosen_option_id else {
        return false;
    };
    let Some(raw_grant) = dec_body.pointer("/metadata/policy_grant").filter(|v| !v.is_null())
    else {
        return false;
    };
    let Ok(grant) = serde_json::from_value::<ReplyPolicyGrant>(raw_grant.clone()) else {
        return false;
    };
    let Some(raw_opts) = packet.get("options").and_then(Value::as_array) else {
        return false;
    };
    let mut options = Vec::with_capacity(raw_opts.len());
    for item in raw_opts {
        let Ok(opt) = serde_json::from_value::<ReplyDecisionOption>(item.clone()) else {
            return false;
        };
        if opt.id.trim().is_empty() || opt.id != opt.id.trim() {
            return false;
        }
        options.push(opt);
    }
    let Ok(validated) = validate_reply_policy_grant(grant, &options) else {
        return false;
    };
    if validated.option_id.as_deref() == Some(chosen_id) {
        return false;
    }
    let mut matches = options.iter().filter(|o| o.id == chosen_id);
    let (Some(chosen_opt), None) = (matches.next(), matches.next()) else {
        return false;
    };
    if chosen_opt.door != ReplyDecisionDoor::TwoWay {
        return false;
    }
    if let Some(top_opts) = dec_body.get("options").and_then(Value::as_array) {
        if top_opts.iter().any(|o| {
            body_str(o, "id") == Some(chosen_id)
                && o.get("door").is_some_and(|d| d.as_str() != Some("two_way"))
        }) {
            return false;
        }
    }
    true
}

#[derive(Default)]
struct KeptOpenPolicyGrantGuards {
    decision_ids: BTreeSet<String>,
    work_ids: BTreeSet<String>,
}

impl KeptOpenPolicyGrantGuards {
    fn record(&mut self, dec: &Node, subj: Option<&str>, preserve_work: bool) {
        self.decision_ids.insert(dec.id.clone());
        if !preserve_work {
            return;
        }
        if let Some(sid) = subj {
            self.work_ids.insert(sid.to_string());
        }
        for key in ["target_ref", "task_id", "node_id"] {
            if let Some(id) = body_str(&dec.body, key).and_then(normalize_node_ref) {
                self.work_ids.insert(id);
            }
        }
        if let Some(tid) = dec
            .body
            .pointer("/metadata/policy_grant/task_id")
            .and_then(Value::as_str)
            .and_then(normalize_node_ref)
        {
            self.work_ids.insert(tid);
        }
    }

    fn protects(&self, cand: &Node) -> bool {
        if self.decision_ids.is_empty() {
            return false;
        }
        if self.decision_ids.contains(&cand.id) {
            return true;
        }
        if has_tag(&cand.tags, TAG_GOAL) || has_tag(&cand.tags, TAG_TASK) {
            return self.work_ids.contains(&cand.id);
        }
        is_wait_message_node(cand)
            && body_str(&cand.body, "decision_id")
                .and_then(normalize_node_ref)
                .is_some_and(|did| self.decision_ids.contains(&did))
    }
}

fn plan_decision_answer_ops(
    linked_decisions: &[(Node, Option<String>)],
    matched_cands: &[(Node, bool)],
    clear_tags: &BTreeSet<String>,
    rctx: &DecisionReplyCtx<'_>,
    guards: &mut KeptOpenPolicyGrantGuards,
) -> (Vec<Precondition>, Vec<CommitOp>) {
    let mut dec_pre = Vec::new();
    let mut dec_ops = Vec::new();
    for (dn, subj) in linked_decisions {
        let answered = !subject_keeps_other_human_wait(subj.as_deref(), matched_cands, clear_tags)
            && append_answer_decision_ops(dn, rctx, clear_tags, &mut dec_pre, &mut dec_ops);
        if !answered && decision_has_policy_grant(&dn.body) {
            guards.record(dn, subj.as_deref(), true);
        }
    }
    (dec_pre, dec_ops)
}

fn append_answer_decision_ops(
    dec: &Node,
    rctx: &DecisionReplyCtx<'_>,
    clear_tags: &BTreeSet<String>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> bool {
    if rctx.now_ms <= 0 {
        return false;
    }
    let Some(packet) = dec.body.get("decision_packet").filter(|v| v.is_object()) else {
        return false;
    };
    let chosen = match_chosen_option_id(rctx.msg_body, packet);
    if chosen.is_none() && rctx.msg_body.get("option_id").is_some_and(|v| !v.is_null()) {
        return false;
    }
    if !policy_grant_allows_chat_answer(&dec.body, packet, chosen.as_ref().map(|(id, _)| id.as_str()))
    {
        return false;
    }
    let raw_text =
        body_str(rctx.msg_body, "other_direction").or_else(|| reply_text_of(rctx.msg_body));
    let (legacy_answer, response_val, chosen_id, answer_text) = match (chosen, raw_text) {
        (Some((oid, label)), txt) => {
            let mut resp = json!({
                "option_id": oid,
                "label": label,
                "value": oid,
                "text": label,
            });
            if let Some(t) = txt {
                resp["note"] = json!(t);
            }
            (label, resp, Some(oid), txt.map(str::to_string))
        }
        (None, Some(t)) => (
            t.to_string(),
            json!({ "other_direction": t, "text": t, "value": t }),
            None,
            Some(t.to_string()),
        ),
        (None, None) => return false,
    };
    let mut body = dec.body.clone();
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let prev_st = body_str(&dec.body, "decision_status").unwrap_or("open");
    obj.insert("status".into(), json!("responded"));
    obj.insert("decision_status".into(), json!("answered"));
    if let Some(ref oid) = chosen_id {
        obj.insert("chosen_option_id".into(), json!(oid));
    } else {
        obj.remove("chosen_option_id");
    }
    if let Some(ref txt) = answer_text {
        obj.insert("answer_text".into(), json!(txt));
    } else {
        obj.remove("answer_text");
    }
    obj.insert("answered_at_ms".into(), json!(rctx.now_ms));
    obj.insert("answered_by".into(), json!(rctx.reply_actor));
    obj.insert("answer".into(), json!(legacy_answer));
    obj.insert("response".into(), response_val.clone());
    obj.insert("resolved_by".into(), json!(rctx.reply_actor));
    obj.insert("resolved_at".into(), json!(rctx.now_ms));
    let tags = rewrite_decision_tags(&dec.tags, "status:responded", false, Some(clear_tags));
    let handles = decision_event_handles(dec, false);
    pre.push(Precondition::NodeVersion { id: dec.id.clone(), expected: dec.version });
    ops.push(CommitOp::PutNode { id: Some(dec.id.clone()), tags, owner: dec.owner.clone(), body });
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_ANSWERED.into(),
        actor: rctx.commit_actor.to_string(),
        target: dec.id.clone(),
        payload: json!({
            "node_id": dec.id,
            "request_id": dec.id,
            "status": "responded",
            "prev_decision_status": prev_st,
            "decision_status": "answered",
            "chosen_option_id": chosen_id,
            "answer_text": answer_text,
            "actor": rctx.reply_actor,
            "at_ms": rctx.now_ms,
            "handles": handles,
        }),
    });
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_RESOLVED.into(),
        actor: rctx.commit_actor.to_string(),
        target: dec.id.clone(),
        payload: json!({
            "node_id": dec.id,
            "request_id": dec.id,
            "status": "responded",
            "decision_status": "answered",
            "cancelled": false,
            "answer": legacy_answer,
            "response": response_val,
            "chosen_option_id": chosen_id,
            "answer_text": answer_text,
            "resolved_by": rctx.reply_actor,
            "resolved_at": rctx.now_ms,
            "handles": handles,
        }),
    });
    true
}

fn append_reopen_decision_ops(
    dec: &Node,
    rctx: &DecisionReplyCtx<'_>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> bool {
    let Some(answer) = reply_text_of(rctx.msg_body) else {
        return false;
    };
    let mut qa =
        dec.body.get("clarifications").and_then(Value::as_array).cloned().unwrap_or_default();
    if qa.iter().any(|c| body_str(c, "answer_message_id") == Some(rctx.msg_id)) {
        return false;
    }
    let Some(slot) = qa
        .iter_mut()
        .rev()
        .find(|c| c.get("answer").is_none_or(Value::is_null))
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    slot.insert("answer".into(), json!(answer));
    slot.insert("answered_by".into(), json!(rctx.reply_actor));
    slot.insert("answered_at_ms".into(), json!(rctx.now_ms));
    slot.insert("answer_message_id".into(), json!(rctx.msg_id));
    let updated_entry = Value::Object(slot.clone());
    let mut body = dec.body.clone();
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    obj.insert("decision_status".into(), json!("open"));
    obj.insert("clarifications".into(), Value::Array(qa));
    let tags = rewrite_decision_tags(&dec.tags, TAG_STATUS_PENDING, true, None);
    pre.push(Precondition::NodeVersion { id: dec.id.clone(), expected: dec.version });
    ops.push(CommitOp::PutNode { id: Some(dec.id.clone()), tags, owner: dec.owner.clone(), body });
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_DECISION_REOPENED.into(),
        actor: rctx.commit_actor.to_string(),
        target: dec.id.clone(),
        payload: json!({
            "node_id": dec.id,
            "request_id": dec.id,
            "status": "pending",
            "prev_decision_status": "clarifying",
            "decision_status": "open",
            "actor": rctx.reply_actor,
            "at_ms": rctx.now_ms,
            "clarification": updated_entry,
            "handles": decision_event_handles(dec, true),
        }),
    });
    true
}

fn append_clarify_embedded_decision_op(
    cand: &Node,
    rctx: &DecisionReplyCtx<'_>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> bool {
    if !is_open_or_clarifying_embedded_decision(&cand.body) {
        return false;
    }
    let Some(question) = reply_text_of(rctx.msg_body) else {
        return false;
    };
    let Some(dec) = cand.body.get("decision").filter(|v| v.is_object()) else {
        return false;
    };
    let mut qa = dec.get("clarifications").and_then(Value::as_array).cloned().unwrap_or_default();
    if qa.iter().any(|c| body_str(c, "question_message_id") == Some(rctx.msg_id)) {
        return false;
    }
    qa.push(json!({
        "question": question,
        "asked_by": rctx.reply_actor,
        "asked_at_ms": rctx.now_ms,
        "question_message_id": rctx.msg_id,
    }));
    pre.push(Precondition::NodeVersion { id: cand.id.clone(), expected: cand.version });
    ops.push(CommitOp::PatchNode {
        id: cand.id.clone(),
        patch: json!({
            "decision": {
                "status": "clarifying",
                "clarifications": qa,
            }
        }),
        actor: rctx.commit_actor.to_string(),
    });
    true
}

fn has_decision_reply_context(
    msg_body: &Value,
    matched: &[(Node, bool)],
    linked_decisions: &[(Node, Option<String>)],
) -> bool {
    explicit_decision_action(msg_body) == Some(HumanReplyIntent::Clarify)
        || !linked_decisions.is_empty()
        || matched.iter().any(|(n, _)| {
            is_open_or_clarifying_embedded_decision(&n.body)
                || has_tag(&n.tags, "attention:decision")
                || (has_tag(&n.tags, TAG_TASK)
                    && (status_of(&n.tags, &n.body).as_deref() == Some("needs_decision")
                        || (status_of(&n.tags, &n.body).as_deref() == Some("blocked")
                            && body_str(&n.body, "blocked_kind")
                                .is_some_and(|bk| bk.eq_ignore_ascii_case("owner")))))
        })
}

struct ClearEmitCtx<'a> {
    commit_actor: &'a str,
    resolved_by: Option<&'a str>,
    now_ms: i64,
    clear_tags: &'a BTreeSet<String>,
    msg_body: &'a Value,
    mark_embedded_answered: bool,
    woken: &'a mut BTreeSet<(String, String)>,
}

fn append_clear_ops_for_node(
    cand: &Node,
    tag_sources: &BTreeMap<String, String>,
    allow_untagged_goal_resume: bool,
    ctx: &mut ClearEmitCtx<'_>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<bool, String> {
    let cur = collect_waiting_tags(&cand.tags);
    let mut next = cur.clone();
    for tag in ctx.clear_tags {
        next.remove(tag);
    }
    let delta = WaitTagDelta::from_sets(&cur, &next)?;
    let status_ops = if is_pure_goal_node(cand)
        && legacy_goal_status(&cand.tags, &cand.body) == LegacyGoalStatus::WaitingOnHuman
        && !has_human_wait_tag(next.iter())
        && (!delta.removed.is_empty() || allow_untagged_goal_resume)
    {
        goal_status_transition_ops(cand, LegacyGoalStatus::Active, ctx.commit_actor, ctx.now_ms)
    } else {
        Vec::new()
    };
    let cleared_last_human = ctx.now_ms > 0
        && delta.removed.iter().any(|t| is_human_wait_tag(t))
        && !has_human_wait_tag(next.iter());
    let mut patch_map = serde_json::Map::new();
    if cleared_last_human
        && has_tag(&cand.tags, TAG_TASK)
        && status_of(&cand.tags, &cand.body).as_deref() == Some("blocked")
        && body_str(&cand.body, "blocked_kind").is_some_and(|bk| bk.eq_ignore_ascii_case("owner"))
    {
        // Kept for legacy pre-Decision rows and task-list projections until S2/S4 complete.
        patch_map.insert("owner_replied_at_ms".into(), json!(ctx.now_ms));
        if ctx.mark_embedded_answered && !cand.body.get("decision").is_some_and(Value::is_object) {
            patch_map.insert("decision_status".into(), json!("answered"));
            patch_map.insert("decision_answered_at_ms".into(), json!(ctx.now_ms));
        }
    }
    if cleared_last_human && is_open_or_clarifying_embedded_decision(&cand.body) {
        let reply_actor = ctx.resolved_by.unwrap_or(ctx.commit_actor);
        let mut dec_patch = serde_json::Map::new();
        dec_patch.insert("status".into(), json!("answered"));
        dec_patch.insert("answered_at_ms".into(), json!(ctx.now_ms));
        dec_patch.insert("answered_by".into(), json!(reply_actor));
        if let Some(txt) = reply_text_of(ctx.msg_body) {
            dec_patch.insert("answer_text".into(), json!(txt));
        }
        if let Some(dec) = cand.body.get("decision") {
            if let Some((oid, _)) = match_chosen_option_id(ctx.msg_body, dec) {
                dec_patch.insert("chosen_option_id".into(), json!(oid));
            }
        }
        patch_map.insert("decision".into(), Value::Object(dec_patch));
    }
    let owner_reply_op = (!patch_map.is_empty()).then(|| CommitOp::PatchNode {
        id: cand.id.clone(),
        patch: Value::Object(patch_map),
        actor: ctx.commit_actor.to_string(),
    });
    if delta.is_empty() && status_ops.is_empty() {
        return Ok(false);
    }
    let fallback = if has_tag(&cand.tags, TAG_GOAL) || has_tag(&cand.tags, TAG_TASK) {
        work_fallback_requester(cand)
    } else {
        node_wait_requester(cand)
    };
    pre.push(Precondition::NodeVersion { id: cand.id.clone(), expected: cand.version });
    ops.extend(delta.tag_ops(&cand.id, ctx.commit_actor));
    ops.extend(status_ops);
    if let Some(op) = owner_reply_op {
        ops.push(op);
    }
    for tag in &delta.removed {
        let req = tag_sources
            .get(tag)
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty() && !is_store_principal(s))
            .or(fallback.as_deref())
            .unwrap_or("")
            .to_string();
        let already_woken = !req.is_empty() && !ctx.woken.insert((req, tag.clone()));
        let single = WaitTagDelta {
            added: Vec::new(),
            removed: vec![tag.clone()],
            remaining: Vec::new(),
        };
        ops.extend(single.event_ops(&WaitEventCtx {
            node_id: &cand.id,
            actor: ctx.commit_actor,
            resolved_by: ctx.resolved_by,
            open_reason: None,
            resolve_reason: Some(WAIT_REASON_REPLIED),
            tag_sources: Some(tag_sources),
            fallback_requester: fallback.as_deref(),
            wake_via_lifecycle: already_woken,
        }));
    }
    Ok(true)
}

/// Plans CAS-guarded ops clearing matching `waiting:human:*` tags across the thread root,
/// child reply messages, and linked active `goal`/`task` nodes for a human reply.
pub(crate) struct HumanReplyClearSpec<'a> {
    pub actor: &'a str,
    pub msg_id: &'a str,
    pub msg_body: &'a Value,
    pub msg_own_waits: &'a BTreeSet<String>,
    pub msg_edges: &'a [Edge],
    pub extra_human_handles: &'a [&'a str],
    pub now_ms: i64,
}

fn is_synthetic_status_prefix(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("[task] ")
        || trimmed.starts_with("[goal] ")
        || trimmed.starts_with("[flywheel] ")
        || trimmed.starts_with("[unblock] ")
}

fn is_non_human_or_synthetic_reply(msg_body: &Value, msg_node: Option<&Node>) -> bool {
    if crate::role_fork::is_flywheel_source_reply_item(msg_body, msg_node) {
        return true;
    }
    let bridged = msg_node.map_or_else(
        || crate::role_fork::is_bridged_body(msg_body),
        crate::role_fork::node_bridged,
    );
    if body_str(msg_body, "author")
        .is_some_and(|a| crate::role_fork::is_non_human_author(a, false, bridged))
    {
        return true;
    }
    node_body_human_author_tag_from_body(msg_body).is_none()
        && ["body", "text"]
            .into_iter()
            .filter_map(|k| msg_body.get(k).and_then(Value::as_str))
            .any(is_synthetic_status_prefix)
}

pub(crate) fn plan_human_reply_clear_sync(
    store: &dyn StoreBackend,
    spec: &HumanReplyClearSpec<'_>,
) -> Result<(Vec<Precondition>, Vec<CommitOp>, usize), String> {
    plan_human_reply_clear_sync_with_node(store, spec, None)
}

fn plan_human_reply_clear_sync_with_node(
    store: &dyn StoreBackend,
    spec: &HumanReplyClearSpec<'_>,
    msg_node: Option<&Node>,
) -> Result<(Vec<Precondition>, Vec<CommitOp>, usize), String> {
    if !is_human_principal(spec.actor)
        || is_non_human_or_synthetic_reply(spec.msg_body, msg_node)
    {
        return Ok((Vec::new(), Vec::new(), 0));
    }
    let (parents, explicit_node_id) = reply_parent_refs(spec.msg_id, spec.msg_body, spec.msg_edges);
    if parents.is_empty() {
        return Ok((Vec::new(), Vec::new(), 0));
    }
    let (trusted, _roster_populated) =
        crate::commit_policy::check_human_reply_trust_in_store(store, spec.actor)?;
    if !trusted {
        return Ok((Vec::new(), Vec::new(), 0));
    }
    let parent_set: BTreeSet<String> = parents.iter().cloned().collect();
    let thread_root = parents
        .iter()
        .find_map(|pid| store.node_get(pid).ok().flatten().filter(is_valid_thread_parent))
        .and_then(|n| walk_to_thread_root(store, n));
    let in_isolated_branch = thread_root.as_ref().is_some_and(is_isolated_branch);
    let explicit_work_id = explicit_node_id.as_deref().and_then(|nid| {
        store.node_get(nid).ok().flatten().filter(is_active_work_node).map(|n| n.id)
    });
    let actor_roles = actor_get(store, spec.actor)
        .ok()
        .flatten()
        .map(|a| HumanClearRoles::from_tags(&a.tags))
        .unwrap_or_default();
    let shared = is_shared_store(store);
    let clear_tags = compute_human_clear_tags(
        spec.actor,
        spec.msg_body,
        spec.msg_own_waits,
        spec.extra_human_handles,
        thread_root.as_ref(),
        actor_roles,
        shared,
    );
    if clear_tags.is_empty() {
        return Ok((Vec::new(), Vec::new(), 0));
    }

    let mut cands: BTreeMap<String, Node> = BTreeMap::new();
    for n in store.node_query(NodeQuery {
        any_tags: clear_tags.iter().cloned().collect(),
        limit: Some(SYNC_QUERY_LIMIT),
        ..Default::default()
    })? {
        cands.insert(n.id.clone(), n);
    }
    if !in_isolated_branch {
        for n in store.node_query(NodeQuery {
            tags: vec![TAG_GOAL.into(), LegacyGoalStatus::WaitingOnHuman.tag().into()],
            limit: Some(SYNC_QUERY_LIMIT),
            ..Default::default()
        })? {
            cands.entry(n.id.clone()).or_insert(n);
        }
    }

    // Process messages before work nodes so the message's `wait.resolved` carries the primary wake.
    let mut ordered: Vec<Node> = cands.into_values().collect();
    ordered.sort_by_key(|n| {
        let is_work = has_tag(&n.tags, TAG_GOAL) || has_tag(&n.tags, TAG_TASK);
        (is_work, n.id.clone())
    });

    let mut matched_cands: Vec<(Node, bool)> = Vec::new();
    for cand in ordered {
        if cand.deleted || cand.id == spec.msg_id || is_actor_or_inbox(&cand) {
            continue;
        }
        let is_work = has_tag(&cand.tags, TAG_GOAL) || has_tag(&cand.tags, TAG_TASK);
        let (matched, allow_untagged) = if is_work {
            if in_isolated_branch || !is_active_work_node(&cand) {
                (false, false)
            } else {
                let hit = match explicit_work_id.as_deref() {
                    Some(wid) => cand.id == wid,
                    None => thread_root
                        .as_ref()
                        .is_some_and(|r| work_links_to_root_sync(store, &cand, &r.id, &parent_set)),
                };
                let untagged_ok = hit
                    && is_pure_goal_node(&cand)
                    && default_human_wait_tag_for_body(store, &cand.body)
                        .is_some_and(|t| clear_tags.contains(&t));
                (hit, untagged_ok)
            }
        } else if is_wait_message_node(&cand) {
            let hit = match thread_root.as_ref() {
                Some(root) => {
                    cand.id == root.id
                        || walk_to_thread_root(store, cand.clone()).is_some_and(|r| r.id == root.id)
                }
                None => !in_isolated_branch && parent_set.contains(&cand.id),
            };
            (hit, false)
        } else {
            (false, false)
        };
        if matched {
            matched_cands.push((cand, allow_untagged));
        }
    }

    let anchor_ids = build_decision_anchors(
        &matched_cands,
        explicit_work_id.as_deref(),
        thread_root.as_ref().map(|r| r.id.as_str()),
        &parent_set,
    );
    let explicit_dec_id = body_str(spec.msg_body, "decision_id").and_then(normalize_node_ref);
    let dec_scope = DecisionLinkScope {
        explicit_decision_id: explicit_dec_id.as_deref(),
        explicit_work_id: explicit_work_id.as_deref(),
        thread_root_id: thread_root.as_ref().map(|r| r.id.as_str()),
        anchor_ids: &anchor_ids,
        in_isolated_branch,
    };
    let mut linked_decisions: Vec<(Node, Option<String>)> = Vec::new();
    let mut pg_guards = KeptOpenPolicyGrantGuards::default();
    if !in_isolated_branch {
        let dec_rows = store.node_query(NodeQuery {
            tags: vec![
                TAG_INBOX_READ.into(),
                TAG_STATUS_PENDING.into(),
                TAG_DECISION_NODE.into(),
            ],
            limit: Some(SYNC_QUERY_LIMIT),
            ..Default::default()
        })?;
        for dn in dec_rows {
            let is_open_pg = is_open_policy_grant_decision(&dn);
            if !is_canonical_decision_inbox_candidate(&dn, &["open", "clarifying"]) {
                if is_open_pg {
                    pg_guards.record(&dn, None, false);
                }
                continue;
            }
            let awaits = store.edge_list_kind(Some(&dn.id), None, Some(EDGE_KIND_AWAITS))?;
            if !decision_allows_clear_tags(&dn, &awaits, &clear_tags, actor_roles) {
                if is_open_pg {
                    pg_guards.record(&dn, None, false);
                }
                continue;
            }
            let edges = store.edge_list_kind(Some(&dn.id), None, Some(EDGE_KIND_INBOX_FOR_READ))?;
            let subj = decision_subject_ref(&dn, &edges);
            if decision_matches_scope(&dn, &edges, &dec_scope) {
                linked_decisions.push((dn, subj));
            } else if is_open_pg {
                pg_guards.record(&dn, subj.as_deref(), true);
            }
        }
        linked_decisions.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    }

    let rctx = DecisionReplyCtx {
        commit_actor: spec.actor,
        reply_actor: spec.actor,
        msg_id: spec.msg_id,
        msg_body: spec.msg_body,
        now_ms: spec.now_ms,
    };
    if should_clarify_reply(spec.msg_body, &matched_cands, &linked_decisions) {
        let (pre, ops) = plan_clarify_ops(&matched_cands, &linked_decisions, &rctx);
        return Ok((pre, ops, 0));
    }

    // Plan decision answers first so kept-open policy_grant decisions shield their linked
    // messages and subject work nodes from wait clearing, while keeping clear ops ordered first.
    let (dec_pre, dec_ops) = plan_decision_answer_ops(
        &linked_decisions,
        &matched_cands,
        &clear_tags,
        &rctx,
        &mut pg_guards,
    );
    let mut pre = Vec::new();
    let mut ops = Vec::new();
    let mut woken = BTreeSet::new();
    let mut count = 0usize;
    let mark_embedded_answered = linked_decisions.is_empty()
        && matched_cands.iter().any(|(n, _)| is_open_or_clarifying_embedded_decision(&n.body));
    let mut ctx = ClearEmitCtx {
        commit_actor: spec.actor,
        resolved_by: None,
        now_ms: spec.now_ms,
        clear_tags: &clear_tags,
        msg_body: spec.msg_body,
        mark_embedded_answered,
        woken: &mut woken,
    };
    for (cand, allow_untagged) in &matched_cands {
        if pg_guards.protects(cand) {
            continue;
        }
        let sources = load_waiting_tag_sources(store, &cand.id);
        if append_clear_ops_for_node(cand, &sources, *allow_untagged, &mut ctx, &mut pre, &mut ops)?
        {
            count += 1;
        }
    }
    pre.extend(dec_pre);
    ops.extend(dec_ops);
    Ok((pre, ops, count))
}

fn build_decision_anchors(
    matched: &[(Node, bool)],
    explicit_work_id: Option<&str>,
    thread_root_id: Option<&str>,
    parent_set: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut out = parent_set.clone();
    if let Some(wid) = explicit_work_id {
        out.insert(wid.to_string());
    }
    if let Some(rid) = thread_root_id {
        out.insert(rid.to_string());
    }
    for (n, _) in matched {
        out.insert(n.id.clone());
    }
    out
}

fn should_clarify_reply(
    msg_body: &Value,
    matched: &[(Node, bool)],
    linked_decisions: &[(Node, Option<String>)],
) -> bool {
    if !has_decision_reply_context(msg_body, matched, linked_decisions) {
        return false;
    }
    let mut option_sets: Vec<Option<&Value>> =
        Vec::with_capacity(linked_decisions.len() + matched.len());
    for (dn, _) in linked_decisions {
        option_sets.push(dn.body.pointer("/decision_packet/options"));
    }
    for (n, _) in matched {
        option_sets.push(n.body.pointer("/decision/options"));
    }
    classify_human_reply_intent(msg_body, &option_sets) == HumanReplyIntent::Clarify
}

fn plan_clarify_ops(
    matched: &[(Node, bool)],
    linked_decisions: &[(Node, Option<String>)],
    rctx: &DecisionReplyCtx<'_>,
) -> (Vec<Precondition>, Vec<CommitOp>) {
    let mut pre = Vec::new();
    let mut ops = Vec::new();
    for (cand, _) in matched {
        append_clarify_embedded_decision_op(cand, rctx, &mut pre, &mut ops);
    }
    for (dn, _) in linked_decisions {
        append_clarify_decision_ops(dn, rctx, &mut pre, &mut ops);
    }
    (pre, ops)
}

fn subject_keeps_other_human_wait(
    subj: Option<&str>,
    matched: &[(Node, bool)],
    clear_tags: &BTreeSet<String>,
) -> bool {
    let Some(sid) = subj else {
        return false;
    };
    matched.iter().any(|(n, _)| {
        n.id == sid
            && collect_waiting_tags(&n.tags)
                .into_iter()
                .any(|t| !clear_tags.contains(&t) && is_human_wait_tag(&t))
    })
}

/// Idempotently clears matching `waiting:human:*` tags after a newly created (`version == 1`)
/// human reply node is committed (e.g. standalone UI `/api/commit` or `/api/reply` without
/// in-process `Swarm` hooks, or when an authenticated proxy header supplies `human:<viewer>`).
pub fn resolve_human_reply_waits_in_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    msg: &Node,
    extra_human_handles: &[&str],
) -> Result<usize, String> {
    if msg.deleted
        || msg.version != 1
        || !is_wait_message_node(msg)
        || is_actor_or_inbox(msg)
        || !is_human_principal(&msg.owner)
        || is_non_human_or_synthetic_reply(&msg.body, Some(msg))
    {
        return Ok(0);
    }
    let actor = canonical_caller_principal(&caller.principal)?;
    if !is_human_principal(&actor) {
        return Ok(0);
    }
    let own_waits = collect_waiting_tags(&msg.tags);
    let edges = store.edge_list(Some(&msg.id), None).unwrap_or_default();
    let commit_caller = Caller::new(&actor);
    for attempt in 0..=MAX_REPLY_CLEAR_RETRIES {
        let spec = HumanReplyClearSpec {
            actor: &actor,
            msg_id: &msg.id,
            msg_body: &msg.body,
            msg_own_waits: &own_waits,
            msg_edges: &edges,
            extra_human_handles,
            now_ms: store.now_ms(),
        };
        let (pre, ops, count) = plan_human_reply_clear_sync_with_node(store, &spec, Some(msg))?;
        if ops.is_empty() {
            return Ok(0);
        }
        match store.commit_as(&commit_caller, &pre, &ops) {
            Ok(_) => return Ok(count),
            Err(CommitError::PreconditionFailed(_)) if attempt < MAX_REPLY_CLEAR_RETRIES => {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(0)
}

async fn walk_to_thread_root_state(sf: &StateFn, start: Node) -> Result<Option<Node>, String> {
    let mut cur = start;
    let mut seen = HashSet::from([cur.id.clone()]);
    for _ in 0..MAX_THREAD_ROOT_HOPS {
        if cur.has_tag(BRANCH_TAG) {
            break;
        }
        let explicit_thread_present = ["thread_id", "threadId"]
            .into_iter()
            .any(|k| body_str(&cur.body, k).and_then(normalize_node_ref).is_some());
        let mut next_node = None;
        for key in REPLY_PARENT_BODY_KEYS {
            if let Some(nid) = body_str(&cur.body, key).and_then(normalize_node_ref) {
                if nid != cur.id && !seen.contains(&nid) {
                    if let Some(p) = read_node(sf, &nid).await?.filter(is_valid_thread_parent) {
                        next_node = Some(p);
                        break;
                    }
                }
            }
        }
        if next_node.is_none() && !explicit_thread_present {
            if let Some(nid) = ["node_id", "nodeId"]
                .into_iter()
                .find_map(|k| body_str(&cur.body, k).and_then(normalize_node_ref))
                .filter(|id| id != &cur.id && !seen.contains(id))
            {
                next_node = read_node(sf, &nid).await?.filter(is_valid_thread_parent);
            }
        }
        if next_node.is_none() {
            for e in read_edges(sf, &format!("edges?src={}", cur.id)).await? {
                let kind = e.kind.trim();
                if !(is_reply_edge_kind(kind) || kind.is_empty()) || !e.dst.starts_with("node:") {
                    continue;
                }
                if let Some(nid) = normalize_node_ref(&e.dst).filter(|id| !seen.contains(id)) {
                    if let Some(p) = read_node(sf, &nid).await?.filter(is_valid_thread_parent) {
                        next_node = Some(p);
                        break;
                    }
                }
            }
        }
        let Some(parent) = next_node else {
            break;
        };
        seen.insert(parent.id.clone());
        cur = parent;
    }
    Ok(is_valid_thread_parent(&cur).then_some(cur))
}

async fn work_links_to_root_state(
    sf: &StateFn,
    node: &Node,
    root_id: &str,
    anchors: &BTreeSet<String>,
) -> Result<bool, String> {
    let mut links = work_body_link_ids(node);
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return Ok(true);
    }
    let edges = read_edges(sf, &format!("edges?src={}", node.id)).await?;
    add_work_edge_link_ids(&node.id, &edges, &mut links);
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return Ok(true);
    }
    for lid in links {
        if let Some(ln) = read_node(sf, &lid).await?.filter(is_valid_thread_parent) {
            if walk_to_thread_root_state(sf, ln).await?.is_some_and(|r| r.id == root_id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

async fn default_human_wait_tag_for_body_state(
    sf: &StateFn,
    body: &Value,
) -> Result<Option<String>, String> {
    let shared = is_shared_state(sf).await;
    if let Some(t) = extract_explicit_human_target_from_body(body, shared) {
        return Ok(Some(t.to_tag()));
    }
    for key in ["origin_message_id", "origin_thread_id", "thread_id"] {
        if let Some(id) = body_str(body, key).and_then(normalize_node_ref) {
            if let Some(node) = read_node(sf, &id).await?.filter(|n| !n.deleted) {
                if let Some(tag) = accept_origin_human_tag(&node, shared) {
                    return Ok(Some(tag));
                }
            }
        }
    }
    if shared {
        Ok(Some(MULTI_USER_FALLBACK_WAIT_TAG.to_string()))
    } else {
        Ok(default_human_wait_tag())
    }
}

async fn reconcile_agent_clarification_reply_after_commit(
    ev: &StoreEvent,
    msg: &Node,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    if !is_agent_principal(&ev.actor)
        || msg.body.get("side_question").and_then(Value::as_bool) == Some(true)
        || body_str(&msg.body, "audience").is_some_and(|a| a.eq_ignore_ascii_case("internal"))
        || reply_text_of(&msg.body).is_none_or(is_synthetic_status_prefix)
    {
        return Ok(None);
    }
    let msg_edges = read_edges(sf, &format!("edges?src={}", msg.id)).await?;
    let (parents, explicit_node_id) = reply_parent_refs(&msg.id, &msg.body, &msg_edges);
    if parents.is_empty() {
        return Ok(None);
    }
    let clarifying: Vec<Node> = read_nodes(
        sf,
        &format!(
            "nodes?tags={TAG_INBOX_READ},{TAG_STATUS_PENDING},{TAG_DECISION_NODE}&limit={SYNC_QUERY_LIMIT}"
        ),
    )
    .await?
    .into_iter()
    .filter(|dn| is_canonical_decision_inbox_candidate(dn, &["clarifying"]))
    .collect();
    if clarifying.is_empty() {
        return Ok(None);
    }
    let parent_set: BTreeSet<String> = parents.iter().cloned().collect();
    let mut thread_root = None;
    for pid in &parents {
        if let Some(p) = read_node(sf, pid).await?.filter(is_valid_thread_parent) {
            thread_root = walk_to_thread_root_state(sf, p).await?;
            break;
        }
    }
    let in_isolated_branch = thread_root.as_ref().is_some_and(is_isolated_branch);
    if in_isolated_branch {
        return Ok(None);
    }
    let explicit_work_id = match explicit_node_id.as_deref() {
        Some(nid) => read_node(sf, nid).await?.filter(is_active_work_node).map(|n| n.id),
        None => None,
    };
    let anchor_ids = build_decision_anchors(
        &[],
        explicit_work_id.as_deref(),
        thread_root.as_ref().map(|r| r.id.as_str()),
        &parent_set,
    );
    let explicit_dec_id = body_str(&msg.body, "decision_id").and_then(normalize_node_ref);
    let scope = DecisionLinkScope {
        explicit_decision_id: explicit_dec_id.as_deref(),
        explicit_work_id: explicit_work_id.as_deref(),
        thread_root_id: thread_root.as_ref().map(|r| r.id.as_str()),
        anchor_ids: &anchor_ids,
        in_isolated_branch: false,
    };
    let now_ms = if ev.created_at > 0 { ev.created_at } else { msg.updated_at };
    let rctx = DecisionReplyCtx {
        commit_actor: STORE_PRINCIPAL,
        reply_actor: ev.actor.as_str(),
        msg_id: &msg.id,
        msg_body: &msg.body,
        now_ms,
    };
    let mut pre = Vec::new();
    let mut ops = Vec::new();
    let mut rows = clarifying;
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    for dn in rows {
        if !is_canonical_decision_inbox_candidate(&dn, &["clarifying"]) {
            continue;
        }
        // When a decision is explicitly bound to a thread, ignore agent chatter on other threads
        // (e.g. a task's internal worker thread) unless the reply explicitly names `decision_id`.
        let dec_th = body_str(&dn.body, "thread_id").and_then(normalize_node_ref);
        if explicit_dec_id.is_none() {
            if let Some(ref th) = dec_th {
                let on_dec_thread = thread_root.as_ref().is_some_and(|r| r.id == *th)
                    || parent_set.contains(th);
                if !on_dec_thread {
                    continue;
                }
            }
        }
        let edges =
            read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_INBOX_FOR_READ}", dn.id)).await?;
        let mut hit = decision_matches_scope(&dn, &edges, &scope);
        if !hit && explicit_dec_id.is_none() && explicit_work_id.is_none() && dec_th.is_none() {
            if let (Some(ref root), Some(sid)) = (&thread_root, decision_subject_ref(&dn, &edges)) {
                if let Some(sn) = read_node(sf, &sid).await?.filter(is_active_work_node) {
                    hit = work_links_to_root_state(sf, &sn, &root.id, &parent_set).await?;
                }
            }
        }
        if hit {
            append_reopen_decision_ops(&dn, &rctx, &mut pre, &mut ops);
        }
    }
    if ops.is_empty() {
        return Ok(None);
    }
    Ok(Some(StoreAfterCommit { preconditions: pre, ops, on_ok_emit: Vec::new() }.into_event()))
}

/// `store.commit.after` hook handler reconciling human and agent thread replies against
/// `waiting:human:*` tags and linked canonical `Decision` lifecycle states on fresh
/// (`version == 1`) message `PutNode`s (e.g. Chat UI `/api/commit`).
pub(crate) async fn reconcile_human_reply_after_commit(
    ev: &StoreEvent,
    meta: &Value,
    msg: &Node,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    let event_version = ev.payload.get("version").and_then(Value::as_u64).unwrap_or(msg.version);
    if event_version != 1 || msg.deleted || !is_wait_message_node(msg) || is_actor_or_inbox(msg) {
        return Ok(None);
    }
    let explicit_prov = crate::commit_policy::effective_after_event_provenance(ev, meta);
    if explicit_prov == Some(impromptu_core::state::CommitProvenance::UntrustedData) {
        return Ok(None);
    }
    if !is_human_principal(&msg.owner) || !is_human_principal(&ev.actor) {
        return reconcile_agent_clarification_reply_after_commit(ev, msg, sf).await;
    }
    if is_non_human_or_synthetic_reply(&msg.body, Some(msg)) {
        return Ok(None);
    }
    let msg_edges = read_edges(sf, &format!("edges?src={}", msg.id)).await?;
    let (parents, explicit_node_id) = reply_parent_refs(&msg.id, &msg.body, &msg_edges);
    if parents.is_empty() {
        return Ok(None);
    }
    if meta.get("provenance").is_none() {
        let (trusted, _) =
            crate::commit_policy::check_human_reply_trust_state(sf, &ev.actor).await?;
        if !trusted {
            return Ok(None);
        }
    }
    let parent_set: BTreeSet<String> = parents.iter().cloned().collect();
    let mut thread_root = None;
    for pid in &parents {
        if let Some(p) = read_node(sf, pid).await?.filter(is_valid_thread_parent) {
            thread_root = walk_to_thread_root_state(sf, p).await?;
            break;
        }
    }
    let in_isolated_branch = thread_root.as_ref().is_some_and(is_isolated_branch);
    let explicit_work_id = match explicit_node_id.as_deref() {
        Some(nid) => read_node(sf, nid).await?.filter(is_active_work_node).map(|n| n.id),
        None => None,
    };
    let actor_roles = read_node(sf, &ev.actor)
        .await?
        .filter(|n| !n.deleted)
        .map(|n| HumanClearRoles::from_tags(&n.tags))
        .unwrap_or_default();
    let shared = is_shared_state(sf).await;
    let own_waits = collect_waiting_tags(&msg.tags);
    let clear_tags = compute_human_clear_tags(
        &ev.actor,
        &msg.body,
        &own_waits,
        &[],
        thread_root.as_ref(),
        actor_roles,
        shared,
    );
    if clear_tags.is_empty() {
        return Ok(None);
    }

    let any_csv = clear_tags.iter().cloned().collect::<Vec<_>>().join(",");
    let mut cands: BTreeMap<String, Node> = BTreeMap::new();
    for n in read_nodes(sf, &format!("nodes?any_tags={any_csv}&limit={SYNC_QUERY_LIMIT}")).await? {
        cands.insert(n.id.clone(), n);
    }
    if !in_isolated_branch {
        let q = format!(
            "nodes?tags={TAG_GOAL},{}&limit={SYNC_QUERY_LIMIT}",
            LegacyGoalStatus::WaitingOnHuman.tag()
        );
        for n in read_nodes(sf, &q).await? {
            cands.entry(n.id.clone()).or_insert(n);
        }
    }
    let dec_rows = if in_isolated_branch {
        Vec::new()
    } else {
        read_nodes(
            sf,
            &format!(
                "nodes?tags={TAG_INBOX_READ},{TAG_STATUS_PENDING},{TAG_DECISION_NODE}&limit={SYNC_QUERY_LIMIT}"
            ),
        )
        .await?
    };
    if cands.is_empty() && dec_rows.is_empty() {
        return Ok(None);
    }

    let mut ordered: Vec<Node> = cands.into_values().collect();
    ordered.sort_by_key(|n| {
        let is_work = has_tag(&n.tags, TAG_GOAL) || has_tag(&n.tags, TAG_TASK);
        (is_work, n.id.clone())
    });

    let mut matched_cands: Vec<(Node, bool)> = Vec::new();
    for cand in ordered {
        if cand.deleted || cand.id == msg.id || is_actor_or_inbox(&cand) {
            continue;
        }
        let is_work = has_tag(&cand.tags, TAG_GOAL) || has_tag(&cand.tags, TAG_TASK);
        let (matched, allow_untagged) = if is_work {
            if in_isolated_branch || !is_active_work_node(&cand) {
                (false, false)
            } else {
                let hit = match explicit_work_id.as_deref() {
                    Some(wid) => cand.id == wid,
                    None => match thread_root.as_ref() {
                        Some(r) => work_links_to_root_state(sf, &cand, &r.id, &parent_set).await?,
                        None => false,
                    },
                };
                let untagged_ok = if hit && is_pure_goal_node(&cand) {
                    default_human_wait_tag_for_body_state(sf, &cand.body)
                        .await?
                        .is_some_and(|t| clear_tags.contains(&t))
                } else {
                    false
                };
                (hit, untagged_ok)
            }
        } else if is_wait_message_node(&cand) {
            let hit = match thread_root.as_ref() {
                Some(root) => {
                    cand.id == root.id
                        || walk_to_thread_root_state(sf, cand.clone())
                            .await?
                            .is_some_and(|r| r.id == root.id)
                }
                None => !in_isolated_branch && parent_set.contains(&cand.id),
            };
            (hit, false)
        } else {
            (false, false)
        };
        if matched {
            matched_cands.push((cand, allow_untagged));
        }
    }

    let anchor_ids = build_decision_anchors(
        &matched_cands,
        explicit_work_id.as_deref(),
        thread_root.as_ref().map(|r| r.id.as_str()),
        &parent_set,
    );
    let explicit_dec_id = body_str(&msg.body, "decision_id").and_then(normalize_node_ref);
    let dec_scope = DecisionLinkScope {
        explicit_decision_id: explicit_dec_id.as_deref(),
        explicit_work_id: explicit_work_id.as_deref(),
        thread_root_id: thread_root.as_ref().map(|r| r.id.as_str()),
        anchor_ids: &anchor_ids,
        in_isolated_branch,
    };
    let mut linked_decisions: Vec<(Node, Option<String>)> = Vec::new();
    let mut pg_guards = KeptOpenPolicyGrantGuards::default();
    for dn in dec_rows {
        let is_open_pg = is_open_policy_grant_decision(&dn);
        if !is_canonical_decision_inbox_candidate(&dn, &["open", "clarifying"]) {
            if is_open_pg {
                pg_guards.record(&dn, None, false);
            }
            continue;
        }
        let awaits =
            read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_AWAITS}", dn.id)).await?;
        if !decision_allows_clear_tags(&dn, &awaits, &clear_tags, actor_roles) {
            if is_open_pg {
                pg_guards.record(&dn, None, false);
            }
            continue;
        }
        let edges =
            read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_INBOX_FOR_READ}", dn.id)).await?;
        let subj = decision_subject_ref(&dn, &edges);
        if decision_matches_scope(&dn, &edges, &dec_scope) {
            linked_decisions.push((dn, subj));
        } else if is_open_pg {
            pg_guards.record(&dn, subj.as_deref(), true);
        }
    }
    linked_decisions.sort_by(|a, b| a.0.id.cmp(&b.0.id));

    let now_ms = if ev.created_at > 0 { ev.created_at } else { msg.updated_at };
    let rctx = DecisionReplyCtx {
        commit_actor: STORE_PRINCIPAL,
        reply_actor: ev.actor.as_str(),
        msg_id: &msg.id,
        msg_body: &msg.body,
        now_ms,
    };
    if should_clarify_reply(&msg.body, &matched_cands, &linked_decisions) {
        let (pre, ops) = plan_clarify_ops(&matched_cands, &linked_decisions, &rctx);
        if ops.is_empty() {
            return Ok(None);
        }
        return Ok(Some(
            StoreAfterCommit { preconditions: pre, ops, on_ok_emit: Vec::new() }.into_event(),
        ));
    }

    // Plan decision answers first so kept-open policy_grant decisions shield their linked
    // messages and subject work nodes from wait clearing, while keeping clear ops ordered first.
    let (dec_pre, dec_ops) = plan_decision_answer_ops(
        &linked_decisions,
        &matched_cands,
        &clear_tags,
        &rctx,
        &mut pg_guards,
    );
    let mut pre = Vec::new();
    let mut ops = Vec::new();
    let mut woken = BTreeSet::new();
    let mark_embedded_answered = linked_decisions.is_empty()
        && matched_cands.iter().any(|(n, _)| is_open_or_clarifying_embedded_decision(&n.body));
    let mut ctx = ClearEmitCtx {
        commit_actor: STORE_PRINCIPAL,
        resolved_by: Some(ev.actor.as_str()),
        now_ms,
        clear_tags: &clear_tags,
        msg_body: &msg.body,
        mark_embedded_answered,
        woken: &mut woken,
    };
    for (cand, allow_untagged) in &matched_cands {
        if pg_guards.protects(cand) {
            continue;
        }
        let mut sources = BTreeMap::new();
        if let Ok(Some(entries)) =
            read_state_typed::<Vec<NodeTagEntry>>(sf, &format!("tag_entries:{}", cand.id)).await
        {
            for entry in entries {
                if is_waiting_tag(&entry.tag) && !entry.source.trim().is_empty() {
                    sources.insert(entry.tag, entry.source);
                }
            }
        }
        append_clear_ops_for_node(cand, &sources, *allow_untagged, &mut ctx, &mut pre, &mut ops)?;
    }
    pre.extend(dec_pre);
    ops.extend(dec_ops);
    if ops.is_empty() {
        return Ok(None);
    }
    Ok(Some(StoreAfterCommit { preconditions: pre, ops, on_ok_emit: Vec::new() }.into_event()))
}

fn strip_markdown_for_ask_scan(text: &str) -> String {
    use pulldown_cmark::{Event as MdEvent, LinkType, Parser, Tag, TagEnd};
    let mut out = String::with_capacity(text.len());
    let (mut code_depth, mut quote_depth, mut autolink_depth, mut html_code_depth) =
        (0usize, 0usize, 0usize, 0usize);
    for ev in Parser::new(text) {
        match ev {
            MdEvent::Start(Tag::CodeBlock(_)) => code_depth += 1,
            MdEvent::End(TagEnd::CodeBlock) => {
                code_depth = code_depth.saturating_sub(1);
                out.push('\n');
            }
            MdEvent::Start(Tag::BlockQuote(_)) => quote_depth += 1,
            MdEvent::End(TagEnd::BlockQuote(_)) => {
                quote_depth = quote_depth.saturating_sub(1);
                out.push('\n');
            }
            MdEvent::Start(Tag::Link { link_type: LinkType::Autolink | LinkType::Email, .. }) => {
                autolink_depth += 1;
            }
            MdEvent::End(TagEnd::Link) if autolink_depth > 0 => {
                autolink_depth -= 1;
                out.push(' ');
            }
            MdEvent::InlineHtml(h) | MdEvent::Html(h) => {
                let low = h.to_ascii_lowercase();
                for tag in ["<code", "<pre"] {
                    html_code_depth += low.matches(tag).count();
                }
                for tag in ["</code", "</pre"] {
                    html_code_depth = html_code_depth.saturating_sub(low.matches(tag).count());
                }
                out.push(' ');
            }
            MdEvent::Code(_) => {
                if code_depth == 0 && quote_depth == 0 && autolink_depth == 0 && html_code_depth == 0
                {
                    // Keep a compact word token so ``switch to `foo`?`` preserves the trailing `?`.
                    out.push_str(CODE_PLACEHOLDER.trim_end());
                }
            }
            MdEvent::Text(t) => {
                if code_depth == 0 && quote_depth == 0 && autolink_depth == 0 && html_code_depth == 0
                {
                    out.push_str(&t);
                }
            }
            MdEvent::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::Heading(_)) => {
                html_code_depth = 0;
                out.push(' ');
            }
            MdEvent::SoftBreak | MdEvent::HardBreak => {
                out.push(' ');
            }
            _ => {}
        }
    }
    out
}

fn is_url_like_token(tok: &str) -> bool {
    let trimmed = tok.trim_matches(['(', ')', '[', ']', '<', '>', '"', '\'', ',', ';']);
    let low = trimmed.to_ascii_lowercase();
    low.contains("://")
        || low.starts_with("www.")
        || low.starts_with("mailto:")
        || low.starts_with("/?")
        || (low.starts_with('/') && low.contains('?'))
}

fn is_negated_prefix(before: &str) -> bool {
    let trimmed = before.trim_end();
    if trimmed.ends_with("no longer")
        && trimmed[..trimmed.len() - "no longer".len()]
            .bytes()
            .last()
            .is_none_or(|b| !b.is_ascii_alphanumeric())
    {
        return true;
    }
    trimmed.split_whitespace().next_back().is_some_and(|w| {
        matches!(
            w.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()),
            "no" | "zero" | "without" | "not" | "don't" | "doesn't" | "didn't" | "never"
        )
    })
}

fn contains_phrase_at_boundary(hay: &str, phrase: &str) -> bool {
    let bytes = hay.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = hay[start..].find(phrase) {
        let idx = start + rel;
        let end = idx + phrase.len();
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok && !is_negated_prefix(&hay[..idx]) {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Returns `true` when `body` (ignoring markdown code, blockquotes, and URLs) contains a
/// sentence-ending question mark or an explicit human confirmation/decision/go-ahead prompt.
pub fn looks_like_human_decision_ask(body: &str) -> bool {
    let stripped = strip_markdown_for_ask_scan(body);
    let mut words = Vec::new();
    for raw_tok in stripped.split_whitespace() {
        if is_url_like_token(raw_tok) {
            continue;
        }
        let tail_trimmed = raw_tok.trim_end_matches([')', ']', '"', '\'', '!', '*', '_']);
        if tail_trimmed.ends_with('?') && !tail_trimmed.contains('=') {
            let stem = tail_trimmed.trim_end_matches('?');
            if stem.chars().any(|c| c.is_ascii_alphanumeric()) {
                return true;
            }
        }
        words.push(raw_tok);
    }
    if words.is_empty() {
        return false;
    }
    let normalized = words.join(" ").replace('\u{2019}', "'").to_ascii_lowercase();
    DECISION_ASK_PHRASES
        .iter()
        .chain(NEGATABLE_DECISION_PHRASES.iter())
        .any(|p| contains_phrase_at_boundary(&normalized, p))
}

fn is_human_recipient(raw: &str) -> bool {
    let low = raw.trim().trim_start_matches('@').to_ascii_lowercase();
    low.starts_with("human:")
        || matches!(low.as_str(), "human" | "owner" | "role:owner" | "role:human")
}

fn thread_already_has_human_wait(
    store: &dyn StoreBackend,
    thread_root: Option<&Node>,
    linked_work: &[Node],
) -> bool {
    if !linked_work.is_empty() {
        return linked_work.iter().any(|w| has_human_wait_tag(w.tags.iter()));
    }
    let Some(root) = thread_root else {
        return false;
    };
    if has_human_wait_tag(root.tags.iter()) {
        return true;
    }
    list_active_waits(store).ok().is_some_and(|snap| {
        snap.items.iter().any(|it| {
            it.waiting_on.iter().any(|w| w.kind == WaitTargetKind::Human)
                && (it.node_id == root.id
                    || it.thread_id.as_deref() == Some(root.id.as_str())
                    || it.linked_message_ids.iter().any(|m| m == &root.id))
        })
    })
}

/// Pre-post `store_reply` tool guardrail invoked only when `waiting_on` was omitted (or `null`).
///
/// Rejects (without posting or auto-tagging) when a non-human agent sends a human-directed
/// question or explicit confirmation/decision ask while no human wait is active on the linked
/// goal/task (or thread), prompting explicit `waiting_on: ["human:<id>"]` or `waiting_on: []`.
pub(crate) fn check_untagged_human_decision_reply(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: &ReplyReq,
) -> Result<(), String> {
    let Ok(actor) = canonical_caller_principal(&caller.principal) else {
        return Ok(());
    };
    if is_human_principal(&actor) || is_store_principal(&actor) {
        return Ok(());
    }
    let to_clean: Vec<String> =
        req.to.iter().filter_map(|s| opt_trimmed(Some(s.as_str()))).collect();
    let to_has_human = to_clean.iter().any(|s| is_human_recipient(s));
    let to_has_non_human = to_clean.iter().any(|s| !is_human_recipient(s));
    if !to_has_human && to_has_non_human {
        return Ok(());
    }
    if !looks_like_human_decision_ask(&req.body) {
        return Ok(());
    }

    let lookup = |raw: Option<&str>| -> Option<Node> {
        let id = opt_trimmed(raw)?;
        store.node_get(&id).ok().flatten().filter(|n| !n.deleted)
    };
    let target_node = lookup(req.node_id.as_deref());
    let explicit_thread = lookup(req.thread_id.as_deref());
    if (opt_trimmed(req.node_id.as_deref()).is_some() && target_node.is_none())
        || (opt_trimmed(req.thread_id.as_deref()).is_some() && explicit_thread.is_none())
    {
        return Ok(());
    }
    let thread_node = explicit_thread.or_else(|| {
        target_node
            .as_ref()
            .filter(|n| is_valid_thread_parent(n))
            .and_then(|n| walk_to_thread_root(store, n.clone()))
    });
    let thread_root = thread_node
        .as_ref()
        .filter(|n| is_valid_thread_parent(n))
        .and_then(|n| walk_to_thread_root(store, n.clone()));
    if thread_node.as_ref().is_some_and(is_isolated_branch)
        || thread_root.as_ref().is_some_and(is_isolated_branch)
    {
        return Ok(());
    }

    let stripped_body = strip_markdown_for_ask_scan(&req.body);
    let (prose_direct, prose_roles) =
        crate::wake_router::extract_mentions_and_roles(&stripped_body, &json!({}));
    let is_human_role = |r: &String| {
        r.eq_ignore_ascii_case("owner") || r.eq_ignore_ascii_case("human")
    };
    let mut mentioned_human: Option<String> = None;
    let mut mentions_human = prose_roles.iter().any(is_human_role);
    let mut mentions_agent = prose_roles.iter().any(|r| !is_human_role(r));
    let root_author_handle = thread_root
        .as_ref()
        .or(target_node.as_ref())
        .and_then(node_body_human_author_tag)
        .and_then(|t| WaitTarget::from_tag(&t).ok())
        .map(|t| t.id().to_string());
    for raw in &prose_direct {
        let low = raw.to_ascii_lowercase();
        if low.starts_with("human:") {
            mentions_human = true;
            if mentioned_human.is_none() {
                mentioned_human = WaitTarget::parse(&low)
                    .ok()
                    .filter(|t| t.kind() == WaitTargetKind::Human)
                    .map(|t| t.as_target_string());
            }
        } else if matches!(low.as_str(), "owner" | "human")
            || root_author_handle.as_deref() == Some(low.as_str())
        {
            mentions_human = true;
        } else if low.starts_with("agent:") || low.starts_with("agent://") {
            mentions_agent = true;
        } else {
            let hid = format!("human:{low}");
            if store.node_get(&hid).ok().flatten().is_some_and(|n| !n.deleted) {
                mentions_human = true;
                if mentioned_human.is_none() {
                    mentioned_human = WaitTarget::parse(&hid)
                        .ok()
                        .filter(|t| t.kind() == WaitTargetKind::Human)
                        .map(|t| t.as_target_string());
                }
            } else if actor_get(store, raw).ok().flatten().is_some() {
                mentions_agent = true;
            }
        }
    }

    let on_human_thread = thread_root.as_ref().is_some_and(is_human_authored_message)
        || thread_node.as_ref().is_some_and(is_human_authored_message)
        || target_node.as_ref().is_some_and(is_human_authored_message);
    let is_main_root = thread_node.is_none()
        && target_node.is_none()
        && opt_trimmed(req.channel.as_deref())
            .is_none_or(|ch| ch.trim_start_matches("channel:").eq_ignore_ascii_case(MAIN_CHANNEL))
        && !mentions_agent;
    let human_thread_ask = on_human_thread && (!mentions_agent || mentions_human || to_has_human);
    if !(to_has_human || human_thread_ask || mentions_human || is_main_root) {
        return Ok(());
    }

    let linked_work = resolve_reply_sync_work_nodes(
        store,
        &actor,
        target_node.as_ref(),
        thread_node.as_ref(),
        false,
    )
    .unwrap_or_default();
    if thread_already_has_human_wait(store, thread_root.as_ref(), &linked_work) {
        return Ok(());
    }

    let shared = is_shared_store(store);
    let suggested = to_clean
        .iter()
        .find_map(|s| {
            let low = s.trim_start_matches('@').to_ascii_lowercase();
            low.starts_with("human:")
                .then(|| WaitTarget::parse(&low).ok())
                .flatten()
                .filter(|t| t.kind() == WaitTargetKind::Human)
                .map(|t| t.as_target_string())
                .filter(|s| !shared || s != DEFAULT_HUMAN_PRINCIPAL)
        })
        .or_else(|| {
            thread_root
                .as_ref()
                .or(target_node.as_ref())
                .and_then(|n| accept_origin_human_tag(n, shared))
                .and_then(|tag| WaitTarget::from_tag(&tag).ok())
                .map(|t| t.as_target_string())
        })
        .or(mentioned_human.filter(|s| !shared || s != DEFAULT_HUMAN_PRINCIPAL))
        .unwrap_or_else(|| {
            if shared {
                MULTI_USER_FALLBACK_WAIT_TARGET.to_string()
            } else {
                DEFAULT_HUMAN_PRINCIPAL.to_string()
            }
        });
    let work_hint = if linked_work.is_empty() {
        String::new()
    } else {
        let ids: Vec<&str> = linked_work.iter().map(|n| n.id.as_str()).collect();
        format!(" and linked `{}`", ids.join("`, `"))
    };
    Err(format!(
        "store_reply not posted: this human-directed reply appears to ask a question, \
         confirmation, or decision without an explicit `waiting_on`. If the action is safe and \
         reversible, proceed autonomously and report back with `waiting_on: []`. Otherwise re-call \
         `store_reply` with `waiting_on: [\"{suggested}\"]` AND a structured `decision` \
         (`question`, `why_blocked`, `options`, `recommendation`) to render a Decision Card and \
         mark the thread{work_hint} as waiting on the human (auto-clears on reply), or pass \
         `waiting_on: []` if no human reply is needed."
    ))
}

/// Pre-post `store_reply` tool guardrail enforcing a scannable length ceiling on agent replies
/// that explicitly wait on a human (`human:<id>`, `role:human`, `role:owner`, or `role:admin`).
///
/// Performs zero Store reads or commits. Malformed `waiting_on` targets and non-human waits pass
/// through unchanged so `reply_in_store_with_peers` emits canonical `BadRequest` errors.
pub(crate) fn check_human_wait_reply_length(
    caller: &Caller,
    req: &ReplyReq,
) -> Result<(), String> {
    let Ok(actor) = canonical_caller_principal(&caller.principal) else {
        return Ok(());
    };
    if is_human_principal(&actor) || is_store_principal(&actor) {
        return Ok(());
    }
    let Ok(desired_waits) = crate::waiting::parse_waiting_tags(&req.waiting_on) else {
        return Ok(());
    };
    if !desired_waits.iter().any(|t| is_human_wait_tag(t)) {
        return Ok(());
    }
    let len = req.body.trim().chars().count();
    if len <= MAX_HUMAN_WAIT_REPLY_CHARS {
        return Ok(());
    }
    Err(format!(
        "store_reply not posted: human-wait body is {len} chars (max {MAX_HUMAN_WAIT_REPLY_CHARS} \
         for agent replies waiting on a human). Rewrite as a scannable ask with concise `Context`, \
         distinct `Situations` or `Options`, and a single `Ask`. Post long status, recaps, or \
         background first in a separate `store_reply` with `waiting_on: []` (or place verbose logs \
         and details in `decision.technical_details`); do not wrap long prose in raw HTML."
    ))
}

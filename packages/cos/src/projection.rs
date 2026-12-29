//! Bounded, zero-LLM direct-Store 5-band CoS Cockpit projection.
//!
//! Reads strictly through [`StoreBackend::read`] with `limit <=
//! MAX_COCKPIT_QUERY_LIMIT`, so callers passing a scope-bound `Store` handle
//! (`Store::with_scope_token`) automatically enforce Store-side `read_scopes`
//! isolation and live epoch revocation across every band without merging
//! Scopes into a single LLM context.

use crate::catalog::{
    current_status_values, read_cos_scope_policy, CatalogStatus, CosManifestUpgradeDiff,
    FIELD_PENDING_UPGRADE_DIFF,
};
use crate::event::validate_key;
use crate::loop_sm::{CosDraft, CosLoopRun, LoopRunStatus};
use crate::reactions::{PreferenceProposal, PreferenceProposalStatus};
use crate::{
    CosError, CosErrorCode, DEFAULT_MAX_OPEN_FLAGS_PER_SCOPE, MAX_COCKPIT_QUERY_LIMIT,
    NODE_KIND_ARTIFACT, NODE_KIND_COMMITMENT, NODE_KIND_DRAFT, NODE_KIND_INBOX,
    NODE_KIND_LOOP_BINDING, NODE_KIND_LOOP_DEF, NODE_KIND_LOOP_RUN, NODE_KIND_TRIGGER_DEF,
    TAG_COS_PREFERENCE_PROPOSAL, TAG_KB_PROPOSED, TAG_PREFIX_COS_SCOPE, TAG_PREFIX_SCOPE_ID,
};
use impromptu_core::state::{Node, StoreBackend, StoreRead, StoreReadResult};
use impromptu_core::types::TrustClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_SCOPE_ID: &str = "default";
const DEFAULT_LIMIT_PER_KIND: usize = 100;
const STATUS_PENDING: &str = "pending";
const STATUS_OPEN: &str = "open";
const STATUS_RESOLVED: &str = "resolved";
const STATUS_RESPONDED: &str = "responded";
const STATUS_CANCELLED: &str = "cancelled";
const STATUS_DENIED: &str = "denied";
const STATUS_DISMISSED: &str = "dismissed";
const STATUS_EXPIRED: &str = "expired";

/// Canonical 4-bucket attention reason matching the inbox surface contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    Decision,
    Review,
    Triage,
    Stalled,
}

impl AttentionReason {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "decision" => Self::Decision,
            "review" => Self::Review,
            "stalled" => Self::Stalled,
            _ => Self::Triage,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Review => "review",
            Self::Triage => "triage",
            Self::Stalled => "stalled",
        }
    }
}

/// Typed `cos.commitment` body matching `state/schemas/commitment.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosCommitment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterparty: Option<String>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at_ms: Option<i64>,
    pub hwm_trust_class: TrustClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_run_id: Option<String>,
    pub owner_principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
    pub scope_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub title: String,
    pub updated_at_ms: i64,
}

/// Query options for [`project_cockpit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitQueryOpts {
    pub scope_filter: Option<String>,
    pub viewer_principal: Option<String>,
    pub now_ms: i64,
    pub limit_per_kind: usize,
    pub include_snoozed: bool,
    pub include_done_runs: bool,
}

impl CockpitQueryOpts {
    pub fn at(now_ms: i64) -> Self {
        Self {
            scope_filter: None,
            viewer_principal: None,
            now_ms,
            limit_per_kind: DEFAULT_LIMIT_PER_KIND,
            include_snoozed: false,
            include_done_runs: false,
        }
    }
}

/// Per-Scope `policy:scope:<id>:cos` pause state (fail-closed on malformed policy).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitScopeStatus {
    pub scope_id: String,
    pub paused: bool,
    pub pause_reason: Option<String>,
    pub policy_version: u64,
    pub policy_error: Option<String>,
}

/// Band 1 item: pending `inbox` attention entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitAttentionItem {
    pub id: String,
    pub version: u64,
    pub scope_id: String,
    pub reason: AttentionReason,
    pub title: String,
    pub status: String,
    pub draft_id: Option<String>,
    pub loop_run_id: Option<String>,
    pub approver_principal: Option<String>,
    pub on_edit: Option<String>,
    pub for_viewer: bool,
    pub updated_at: i64,
}

/// Band 2 item: staged `cos.draft` awaiting human sign-off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitDraftItem {
    pub id: String,
    pub version: u64,
    pub scope_id: String,
    pub can_edit: bool,
    pub expired: bool,
    pub draft: CosDraft,
}

/// Band 3 item: open `cos.commitment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitCommitmentItem {
    pub id: String,
    pub version: u64,
    pub scope_id: String,
    pub overdue: bool,
    pub commitment: CosCommitment,
}

/// Band 4 item: live `cos.loop_run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitLoopRunItem {
    pub id: String,
    pub version: u64,
    pub scope_id: String,
    pub status: LoopRunStatus,
    pub run: CosLoopRun,
}

/// Band 4/5 item: catalog `cos.trigger_def` summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitTriggerItem {
    pub id: String,
    pub version: u64,
    pub scope_id: String,
    pub status: String,
    pub trigger_id: String,
    pub title: String,
    pub provider_pkg: String,
    pub provider_ring: String,
    pub provider_sha256: String,
    pub listener_kind: String,
    pub schedule: Option<String>,
    pub every_secs: Option<u64>,
    pub coalesce_window_ms: u64,
    pub listening: bool,
}

/// Band 5 item: catalog `cos.loop_def` summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitLoopDefItem {
    pub id: String,
    pub version: u64,
    pub scope_id: String,
    pub status: String,
    pub loop_id: String,
    pub title: String,
    pub provider_pkg: String,
    pub provider_ring: String,
    pub provider_sha256: String,
    pub max_iterations: u64,
    pub min_cooldown_ms: u64,
    pub step_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_upgrade_diff: Option<CosManifestUpgradeDiff>,
}

/// Band 5 item: `cos.loop_binding` summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CockpitBindingItem {
    pub id: String,
    pub version: u64,
    pub scope_id: String,
    pub status: String,
    pub loop_def_id: Option<String>,
    pub enabled: bool,
}

/// Complete 5-band direct-Store CoS Cockpit snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CosCockpitProjection {
    pub as_of_seq: u64,
    pub now_ms: i64,
    pub scopes: Vec<CockpitScopeStatus>,
    pub attention: Vec<CockpitAttentionItem>,
    pub proposed_preferences: Vec<PreferenceProposal>,
    pub drafts: Vec<CockpitDraftItem>,
    pub commitments: Vec<CockpitCommitmentItem>,
    pub loop_runs: Vec<CockpitLoopRunItem>,
    pub trigger_defs: Vec<CockpitTriggerItem>,
    pub loop_defs: Vec<CockpitLoopDefItem>,
    pub loop_bindings: Vec<CockpitBindingItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_upgrade_diffs: Vec<CosManifestUpgradeDiff>,
    pub open_flags_count: usize,
    pub max_open_flags_per_scope: u32,
    pub listening_count: usize,
    pub paused_trigger_count: usize,
}

/// Resolves a node's single `scope_id` across `scope_id:` tag, `cos:scope:`
/// tag, and `body.scope_id`, returning `None` on conflicting signals and
/// `Some("default")` when no explicit scope signal is present.
pub fn resolve_node_envelope_scope(node: &Node) -> Option<String> {
    let mut resolved: Option<String> = None;
    let merge = |acc: &mut Option<String>, cand: &str| -> bool {
        let trimmed = cand.trim();
        if trimmed.is_empty() {
            return false;
        }
        match acc {
            Some(prev) => prev == trimmed,
            None => {
                *acc = Some(trimmed.to_string());
                true
            }
        }
    };
    for tag in &node.tags {
        if let Some(rest) = tag
            .strip_prefix(TAG_PREFIX_SCOPE_ID)
            .or_else(|| tag.strip_prefix(TAG_PREFIX_COS_SCOPE))
        {
            if !merge(&mut resolved, rest) {
                return None;
            }
        }
    }
    if let Some(val) = node.body.get("scope_id").filter(|v| !v.is_null()) {
        let s = val.as_str()?;
        if !merge(&mut resolved, s) {
            return None;
        }
    }
    Some(resolved.unwrap_or_else(|| DEFAULT_SCOPE_ID.to_string()))
}

fn extract_pending_upgrade_diff(node: &Node, status: &str) -> Option<CosManifestUpgradeDiff> {
    if status != CatalogStatus::PendingApproval.as_str() {
        return None;
    }
    let provider_sha = node.body.get("provider_sha256").and_then(Value::as_str)?;
    if node.body.get("approved_sha256").and_then(Value::as_str) == Some(provider_sha) {
        return None;
    }
    let raw = node.body.get(FIELD_PENDING_UPGRADE_DIFF)?;
    let diff = serde_json::from_value::<CosManifestUpgradeDiff>(raw.clone()).ok()?;
    (diff.requires_approval && diff.candidate_sha256 == provider_sha).then_some(diff)
}

fn read_bounded_nodes(
    store: &dyn StoreBackend,
    tags: Vec<String>,
    limit: usize,
) -> Result<Vec<Node>, CosError> {
    let label = tags.first().cloned().unwrap_or_else(|| "nodes".to_string());
    let mut nodes = match store
        .read(StoreRead::Nodes {
            owner: None,
            tags,
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(limit),
        })
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, &label, msg))?
    {
        StoreReadResult::Nodes(ns) => ns,
        _ => {
            return Err(CosError::at(
                CosErrorCode::StoreError,
                &label,
                "unexpected StoreReadResult for Nodes",
            ));
        }
    };
    nodes.retain(|n| !n.deleted);
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(nodes)
}

fn is_snoozed(body: &Value, now_ms: i64, include_snoozed: bool) -> bool {
    if include_snoozed {
        return false;
    }
    body.get("snoozed_until_ms")
        .and_then(Value::as_i64)
        .is_some_and(|until| until > now_ms)
}

fn opt_str(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn primary_status(node: &Node, fallback: &str) -> String {
    current_status_values(node)
        .into_iter()
        .next()
        .or_else(|| opt_str(&node.body, "status").map(|s| s.to_ascii_lowercase()))
        .unwrap_or_else(|| fallback.to_string())
}

fn scope_matches(scope_id: &str, filter: Option<&str>) -> bool {
    filter.is_none_or(|want| want == scope_id)
}

/// Projects the 5-band CoS Cockpit directly from `store` using bounded reads.
pub fn project_cockpit(
    store: &dyn StoreBackend,
    opts: &CockpitQueryOpts,
) -> Result<CosCockpitProjection, CosError> {
    let filter = match opts.scope_filter.as_deref() {
        Some(raw) => {
            validate_key(raw, "scope_filter")?;
            Some(raw)
        }
        None => None,
    };
    let limit = opts.limit_per_kind.clamp(1, MAX_COCKPIT_QUERY_LIMIT);

    let as_of_seq = match store
        .read(StoreRead::HeadSeq)
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, "head_seq", msg))?
    {
        StoreReadResult::HeadSeq(seq) => seq,
        _ => {
            return Err(CosError::at(
                CosErrorCode::StoreError,
                "head_seq",
                "unexpected StoreReadResult for HeadSeq",
            ));
        }
    };

    let inbox_nodes = read_bounded_nodes(store, vec![NODE_KIND_INBOX.to_string()], limit)?;
    let draft_nodes = read_bounded_nodes(store, vec![NODE_KIND_DRAFT.to_string()], limit)?;
    let commit_nodes = read_bounded_nodes(store, vec![NODE_KIND_COMMITMENT.to_string()], limit)?;
    let run_nodes = read_bounded_nodes(store, vec![NODE_KIND_LOOP_RUN.to_string()], limit)?;
    let trig_nodes = read_bounded_nodes(store, vec![NODE_KIND_TRIGGER_DEF.to_string()], limit)?;
    let def_nodes = read_bounded_nodes(store, vec![NODE_KIND_LOOP_DEF.to_string()], limit)?;
    let bind_nodes = read_bounded_nodes(store, vec![NODE_KIND_LOOP_BINDING.to_string()], limit)?;
    let prop_nodes = read_bounded_nodes(
        store,
        vec![
            NODE_KIND_ARTIFACT.to_string(),
            TAG_KB_PROPOSED.to_string(),
            TAG_COS_PREFERENCE_PROPOSAL.to_string(),
        ],
        limit,
    )?;

    let mut observed_scopes = BTreeSet::new();
    let mut draft_edit_map: BTreeMap<String, bool> = BTreeMap::new();
    let mut attention = Vec::new();
    let viewer = opts.viewer_principal.as_deref().map(str::trim);

    for node in inbox_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        let draft_id = opt_str(&node.body, "draft_id");
        let on_edit = opt_str(&node.body, "on_edit");
        if let Some(ref did) = draft_id {
            draft_edit_map.insert(did.clone(), on_edit.is_some());
        }
        if !scope_matches(&scope_id, filter) {
            continue;
        }
        let status = primary_status(&node, STATUS_PENDING);
        if matches!(
            status.as_str(),
            STATUS_RESOLVED
                | STATUS_RESPONDED
                | STATUS_CANCELLED
                | STATUS_DENIED
                | STATUS_DISMISSED
                | STATUS_EXPIRED
        ) {
            continue;
        }
        if is_snoozed(&node.body, opts.now_ms, opts.include_snoozed) {
            continue;
        }
        let reason_raw = opt_str(&node.body, "attention_reason").unwrap_or_else(|| {
            if draft_id.is_some() {
                "decision".to_string()
            } else {
                "triage".to_string()
            }
        });
        let reason = AttentionReason::parse(&reason_raw);
        let title = opt_str(&node.body, "title")
            .or_else(|| opt_str(&node.body, "preview_summary"))
            .or_else(|| opt_str(&node.body, "summary"))
            .unwrap_or_else(|| node.id.clone());
        let approver =
            opt_str(&node.body, "approver_principal").or_else(|| opt_str(&node.body, "assignee"));
        let for_viewer = match (viewer, approver.as_deref()) {
            (Some(v), Some(a)) if !v.is_empty() => v.eq_ignore_ascii_case(a),
            _ => matches!(reason, AttentionReason::Decision | AttentionReason::Review),
        };
        attention.push(CockpitAttentionItem {
            id: node.id,
            version: node.version,
            scope_id,
            reason,
            title,
            status,
            draft_id,
            loop_run_id: opt_str(&node.body, "loop_run_id"),
            approver_principal: approver,
            on_edit,
            for_viewer,
            updated_at: node.updated_at,
        });
    }
    attention.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));

    let mut proposed_preferences = Vec::new();
    for node in prop_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        if !scope_matches(&scope_id, filter) {
            continue;
        }
        if let Ok(prop) = serde_json::from_value::<PreferenceProposal>(node.body) {
            if prop.status == PreferenceProposalStatus::Proposed {
                proposed_preferences.push(prop);
            }
        }
    }
    proposed_preferences.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then(a.id.cmp(&b.id)));

    let mut drafts = Vec::new();
    for node in draft_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        if !scope_matches(&scope_id, filter)
            || is_snoozed(&node.body, opts.now_ms, opts.include_snoozed)
        {
            continue;
        }
        let draft: CosDraft = serde_json::from_value(node.body).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                format!("invalid cos.draft body: {err}"),
            )
        })?;
        if draft.approval_decision.is_some() {
            continue;
        }
        let expired = draft.expires_at_ms.is_some_and(|exp| exp <= opts.now_ms);
        let can_edit = draft_edit_map.get(&node.id).copied().unwrap_or(true);
        drafts.push(CockpitDraftItem {
            id: node.id,
            version: node.version,
            scope_id,
            can_edit,
            expired,
            draft,
        });
    }
    drafts.sort_by(|a, b| {
        b.draft
            .created_at_ms
            .cmp(&a.draft.created_at_ms)
            .then(a.id.cmp(&b.id))
    });

    let mut commitments = Vec::new();
    for node in commit_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        if !scope_matches(&scope_id, filter)
            || is_snoozed(&node.body, opts.now_ms, opts.include_snoozed)
        {
            continue;
        }
        let commitment: CosCommitment = serde_json::from_value(node.body).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                format!("invalid cos.commitment body: {err}"),
            )
        })?;
        if commitment.resolved_at_ms.is_some() {
            continue;
        }
        let overdue = commitment.due_at_ms.is_some_and(|due| due < opts.now_ms);
        commitments.push(CockpitCommitmentItem {
            id: node.id,
            version: node.version,
            scope_id,
            overdue,
            commitment,
        });
    }
    commitments.sort_by(|a, b| {
        a.commitment
            .due_at_ms
            .unwrap_or(i64::MAX)
            .cmp(&b.commitment.due_at_ms.unwrap_or(i64::MAX))
            .then(a.id.cmp(&b.id))
    });

    let mut loop_runs = Vec::new();
    for node in run_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        if !scope_matches(&scope_id, filter) {
            continue;
        }
        let status_vals = current_status_values(&node);
        let status = match status_vals.as_slice() {
            [s] => LoopRunStatus::parse(s).ok_or_else(|| {
                CosError::at(
                    CosErrorCode::InvalidState,
                    &node.id,
                    format!("unknown cos.loop_run status '{s}'"),
                )
            })?,
            _ => {
                return Err(CosError::at(
                    CosErrorCode::InvalidState,
                    &node.id,
                    format!(
                        "cos.loop_run must have exactly one status:* tag (got {status_vals:?})"
                    ),
                ));
            }
        };
        if status == LoopRunStatus::Done && !opts.include_done_runs {
            continue;
        }
        let run: CosLoopRun = serde_json::from_value(node.body).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                format!("invalid cos.loop_run body: {err}"),
            )
        })?;
        loop_runs.push(CockpitLoopRunItem {
            id: node.id,
            version: node.version,
            scope_id,
            status,
            run,
        });
    }
    loop_runs.sort_by(|a, b| {
        b.run
            .updated_at_ms
            .cmp(&a.run.updated_at_ms)
            .then(a.id.cmp(&b.id))
    });

    let mut pending_diffs_by_pkg: BTreeMap<String, CosManifestUpgradeDiff> = BTreeMap::new();
    let mut trigger_defs = Vec::new();
    for node in trig_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        if !scope_matches(&scope_id, filter) {
            continue;
        }
        let status = primary_status(&node, CatalogStatus::Available.as_str());
        if let Some(diff) = extract_pending_upgrade_diff(&node, &status) {
            pending_diffs_by_pkg
                .entry(diff.provider_pkg.clone())
                .or_insert(diff);
        }
        let trigger_id = opt_str(&node.body, "id").unwrap_or_else(|| node.id.clone());
        let title = opt_str(&node.body, "title").unwrap_or_else(|| trigger_id.clone());
        trigger_defs.push(CockpitTriggerItem {
            id: node.id,
            version: node.version,
            scope_id,
            status,
            trigger_id,
            title,
            provider_pkg: opt_str(&node.body, "provider_pkg")
                .unwrap_or_else(|| "unknown".to_string()),
            provider_ring: opt_str(&node.body, "provider_ring")
                .unwrap_or_else(|| "ring3a".to_string()),
            provider_sha256: opt_str(&node.body, "provider_sha256").unwrap_or_default(),
            listener_kind: opt_str(&node.body, "listener_kind")
                .unwrap_or_else(|| "signal".to_string()),
            schedule: opt_str(&node.body, "schedule"),
            every_secs: node.body.get("every_secs").and_then(Value::as_u64),
            coalesce_window_ms: node
                .body
                .get("coalesce_window_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            listening: false,
        });
    }

    let mut loop_defs = Vec::new();
    for node in def_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        if !scope_matches(&scope_id, filter) {
            continue;
        }
        let status = primary_status(&node, CatalogStatus::Available.as_str());
        let loop_id = opt_str(&node.body, "id").unwrap_or_else(|| node.id.clone());
        let title = opt_str(&node.body, "title").unwrap_or_else(|| loop_id.clone());
        let step_ids = node
            .body
            .get("steps")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|st| st.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(Vec::new);
        let pending_upgrade_diff = extract_pending_upgrade_diff(&node, &status);
        if let Some(ref diff) = pending_upgrade_diff {
            pending_diffs_by_pkg
                .entry(diff.provider_pkg.clone())
                .or_insert_with(|| diff.clone());
        }
        loop_defs.push(CockpitLoopDefItem {
            id: node.id,
            version: node.version,
            scope_id,
            status,
            loop_id,
            title,
            provider_pkg: opt_str(&node.body, "provider_pkg")
                .unwrap_or_else(|| "unknown".to_string()),
            provider_ring: opt_str(&node.body, "provider_ring")
                .unwrap_or_else(|| "ring3a".to_string()),
            provider_sha256: opt_str(&node.body, "provider_sha256").unwrap_or_default(),
            max_iterations: node
                .body
                .get("max_iterations")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            min_cooldown_ms: node
                .body
                .get("min_cooldown_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            step_ids,
            pending_upgrade_diff,
        });
    }

    let mut loop_bindings = Vec::new();
    for node in bind_nodes {
        let Some(scope_id) = resolve_node_envelope_scope(&node) else {
            continue;
        };
        observed_scopes.insert(scope_id.clone());
        if !scope_matches(&scope_id, filter) {
            continue;
        }
        let status = primary_status(&node, STATUS_OPEN);
        let enabled = node
            .body
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        loop_bindings.push(CockpitBindingItem {
            id: node.id,
            version: node.version,
            scope_id,
            status,
            loop_def_id: opt_str(&node.body, "loop_def_id"),
            enabled,
        });
    }

    let mut scopes = Vec::with_capacity(observed_scopes.len());
    let mut paused_scopes = BTreeSet::new();
    for scope_id in observed_scopes {
        match read_cos_scope_policy(store, &scope_id) {
            Ok(snap) => {
                if snap.policy.paused {
                    paused_scopes.insert(scope_id.clone());
                }
                scopes.push(CockpitScopeStatus {
                    scope_id,
                    paused: snap.policy.paused,
                    pause_reason: snap.policy.pause_reason,
                    policy_version: snap.version,
                    policy_error: None,
                });
            }
            Err(err) => {
                paused_scopes.insert(scope_id.clone());
                scopes.push(CockpitScopeStatus {
                    scope_id,
                    paused: true,
                    pause_reason: Some("malformed_policy".to_string()),
                    policy_version: 0,
                    policy_error: Some(err.message),
                });
            }
        }
    }

    let mut listening_count = 0usize;
    let mut paused_trigger_count = 0usize;
    for trig in &mut trigger_defs {
        if trig.status == CatalogStatus::Available.as_str() {
            if paused_scopes.contains(&trig.scope_id) {
                paused_trigger_count = paused_trigger_count.saturating_add(1);
            } else {
                trig.listening = true;
                listening_count = listening_count.saturating_add(1);
            }
        }
    }

    let open_flags_count = attention.len();
    Ok(CosCockpitProjection {
        as_of_seq,
        now_ms: opts.now_ms,
        scopes,
        attention,
        proposed_preferences,
        drafts,
        commitments,
        loop_runs,
        trigger_defs,
        loop_defs,
        loop_bindings,
        pending_upgrade_diffs: pending_diffs_by_pkg.into_values().collect(),
        open_flags_count,
        max_open_flags_per_scope: DEFAULT_MAX_OPEN_FLAGS_PER_SCOPE,
        listening_count,
        paused_trigger_count,
    })
}

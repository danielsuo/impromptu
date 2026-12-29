//! Owner-gated preference learning from `cos_reactions` to `kb:proposed` (`OD-4`).
//!
//! User dismissals, edits, rejections, and explicit accept notes are recorded in
//! `cos_reactions` (`silent: true`) and staged strictly as provisional,
//! owner-only `artifact` nodes tagged `kb:proposed` and `status:proposed`.
//! Staging never auto-promotes open-channel, `Request`, or even `Directive`
//! reactions into endorsed `L0` memory (`kb:lessons`, `kb:decisions`,
//! `kind:decision`, `scope:shared`, `scope:l0`, `permanent`, or
//! `provenance:owner-approved:*`). `UntrustedData` provenance and
//! `UntrustedExternal` trust class are rejected fail-closed with
//! [`CosErrorCode::TaintBlocked`].

use crate::catalog::{append_status_tag_ops, current_status_values, read_live_node};
use crate::event::{derive_reaction_pk, hash_parts, validate_key};
use crate::loop_sm::truncate_text;
use crate::tables::{
    cos_reactions_spec, map_commit_err, plan_lru_evictions, table_get, table_query,
    table_version_pre, ReactionRow,
};
use crate::{
    CosError, CosErrorCode, DEFAULT_CAS_RETRIES, DEFAULT_MAX_REACTION_ROWS,
    DEFAULT_PREFERENCE_TTL_MS, DEFAULT_PROPOSE_DISMISS_THRESHOLD, EVENT_PREFERENCE_ENDORSED,
    EVENT_PREFERENCE_PROPOSED, EVENT_PREFERENCE_REJECTED, MAX_COCKPIT_QUERY_LIMIT,
    MAX_DESCRIPTION_BYTES, MAX_TEXT_BYTES, NODE_KIND_ARTIFACT, SCOPE_POLICY_PREFIX,
    TABLE_COS_REACTIONS, TAG_COS_PREFERENCE_PROPOSAL, TAG_KB_ENDORSED, TAG_KB_PROPOSED,
    TAG_PREFIX_COS_SCOPE, TAG_PREFIX_OWNER_APPROVED, TAG_PREFIX_SCOPE_ID,
    TAG_VISIBILITY_OWNER_ONLY,
};
use impromptu_core::state::{
    is_human_principal, sha256_hex_json, CommitError, CommitMeta, CommitOp, CommitProvenance,
    Filter, Node, Precondition, StoreBackend, StoreRead, StoreReadResult, TableQuery,
};
use impromptu_core::types::TrustClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const PROPOSAL_ID_PREFIX: &str = "kn-cos-pref-";
const PROPOSAL_ID_HEX_LEN: usize = 24;
const MAX_EVIDENCE_FINGERPRINTS: usize = 16;
const MAX_ENDORSEMENT_REF_BYTES: usize = 64;
const MAX_SCOPE_ENVELOPE_BYTES: usize = 128;
const TAG_KIND_NOTE: &str = "kind:note";
const STATUS_PROPOSED: &str = "proposed";
const STATUS_ENDORSED: &str = "endorsed";
const STATUS_REJECTED: &str = "rejected";
const TARGET_LAYER_L0: &str = "l0";
const SKIP_SAFETY_ALERT: &str = "safety_alert_never_silenced";
const SKIP_BELOW_THRESHOLD: &str = "below_proposal_threshold";
const SKIP_NO_NOTE: &str = "no_explicit_note";
const SKIP_ALREADY_DECIDED: &str = "already_decided";

/// Tags that must never appear on an unendorsed, staged `kb:proposed` node.
pub const FORBIDDEN_STAGED_PREFERENCE_TAGS: &[&str] = &[
    "kind:decision",
    "scope:shared",
    "scope:l0",
    "scope:self",
    "kb:lessons",
    "kb:decisions",
    "kb:map",
    "kb:runbook",
    "kb:index",
    TAG_KB_ENDORSED,
    "permanent",
    "status:permanent",
    "status:endorsed",
];

fn default_untrusted_provenance() -> CommitProvenance {
    CommitProvenance::UntrustedData
}

fn default_untrusted_trust_class() -> TrustClass {
    TrustClass::UntrustedExternal
}

/// Closed set of human reaction signals captured in `cos_reactions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReactionKind {
    Dismiss,
    Reject,
    Edit,
    Accept,
}

impl ReactionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dismiss => "dismiss",
            Self::Reject => "reject",
            Self::Edit => "edit",
            Self::Accept => "accept",
        }
    }

    pub const fn increments_dismiss_count(self) -> bool {
        matches!(self, Self::Dismiss | Self::Reject)
    }

    const fn is_suppression(self) -> bool {
        matches!(self, Self::Dismiss | Self::Reject)
    }
}

/// Source surface of a human reaction. All origins (including `Private`) stage
/// strictly as `kb:proposed`; `OpenChannel` never auto-promotes into `L0`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReactionOrigin {
    #[default]
    OpenChannel,
    Scope,
    Private,
}

impl ReactionOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenChannel => "open_channel",
            Self::Scope => "scope",
            Self::Private => "private",
        }
    }
}

/// Lifecycle state of a staged CoS preference proposal (`artifact` node).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceProposalStatus {
    Proposed,
    Endorsed,
    Rejected,
}

impl PreferenceProposalStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => STATUS_PROPOSED,
            Self::Endorsed => STATUS_ENDORSED,
            Self::Rejected => STATUS_REJECTED,
        }
    }
}

/// Request to record a human reaction in `cos_reactions` and (when warranted)
/// stage a `kb:proposed` preference proposal.
///
/// Omitted `provenance` and `trust_class` default to `UntrustedData` and
/// `UntrustedExternal` so callers must explicitly supply verified provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordReactionReq {
    pub scope_id: String,
    pub category: String,
    pub fingerprint: String,
    pub kind: ReactionKind,
    #[serde(default)]
    pub origin: ReactionOrigin,
    pub actor: String,
    #[serde(default = "default_untrusted_provenance")]
    pub provenance: CommitProvenance,
    #[serde(default = "default_untrusted_trust_class")]
    pub trust_class: TrustClass,
    #[serde(default)]
    pub severity: i64,
    #[serde(default)]
    pub revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    #[serde(default)]
    pub safety: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_principal: Option<String>,
}

/// Request to stage a `kb:proposed` proposal from existing `cos_reactions` rows
/// (for example after `CosIngress::record_dismissal` or a `cos/control` draft
/// edit/rejection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StagePreferenceReq {
    pub scope_id: String,
    pub category: String,
    pub kind: ReactionKind,
    #[serde(default)]
    pub origin: ReactionOrigin,
    pub actor: String,
    #[serde(default = "default_untrusted_provenance")]
    pub provenance: CommitProvenance,
    #[serde(default = "default_untrusted_trust_class")]
    pub trust_class: TrustClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    #[serde(default)]
    pub safety: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_principal: Option<String>,
}

/// Request for the designated human owner to explicitly endorse a staged
/// `kb:proposed` preference proposal (`OD-4`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EndorsePreferenceReq {
    pub proposal_id: String,
    pub caller_principal: String,
    #[serde(default = "default_untrusted_provenance")]
    pub provenance: CommitProvenance,
    pub expected_proposal_sha256: String,
    pub endorsement_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

/// Request for the designated human owner to reject a staged `kb:proposed`
/// preference proposal without promoting it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectPreferenceReq {
    pub proposal_id: String,
    pub caller_principal: String,
    #[serde(default = "default_untrusted_provenance")]
    pub provenance: CommitProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Typed `artifact` node body for a CoS preference proposal (`kb:proposed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreferenceProposal {
    pub id: String,
    pub kind: String,
    pub format: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub author: String,
    pub visibility: String,
    pub user_facing: bool,
    pub tags: Vec<String>,
    pub scope_id: String,
    pub category: String,
    pub reaction_kind: ReactionKind,
    pub origin: ReactionOrigin,
    pub target_layer: String,
    pub status: PreferenceProposalStatus,
    pub requires_owner_endorsement: bool,
    pub owner_principal: String,
    pub evidence_count: u64,
    pub evidence_fingerprints: Vec<String>,
    pub source_trust_class: TrustClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    pub proposal_sha256: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub expires_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endorsed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endorsed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endorsement_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_reason: Option<String>,
}

impl PreferenceProposal {
    /// Computes the canonical SHA-256 hex digest over the reviewable proposal
    /// fields so owner endorsement is bound to the exact staged content.
    pub fn compute_digest(&self) -> String {
        sha256_hex_json(&json!({
            "id": self.id,
            "scope_id": self.scope_id,
            "category": self.category,
            "reaction_kind": self.reaction_kind.as_str(),
            "origin": self.origin.as_str(),
            "target_layer": self.target_layer,
            "owner_principal": self.owner_principal,
            "title": self.title,
            "summary": self.summary,
            "body": self.body,
            "evidence_count": self.evidence_count,
            "evidence_fingerprints": self.evidence_fingerprints,
            "last_note": self.last_note,
            "target_ref": self.target_ref,
        }))
    }
}

/// Outcome returned by [`record_reaction`] and [`stage_preference_proposal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReactionOutcome {
    pub reaction_pk: Option<String>,
    pub dismiss_count: u64,
    pub category_dismiss_count: u64,
    pub proposal_id: Option<String>,
    pub proposal_sha256: Option<String>,
    pub proposal_status: Option<PreferenceProposalStatus>,
    pub staged: bool,
    pub skipped_reason: Option<String>,
}

/// Outcome returned by [`endorse_preference_proposal`] and
/// [`reject_preference_proposal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreferenceDecisionOutcome {
    pub proposal_id: String,
    pub status: PreferenceProposalStatus,
    pub store_seq: u64,
    pub proposal_sha256: String,
    pub decided_by: String,
}

/// Returns the deterministic `[A-Za-z0-9_-]{1,64}` `artifact` ID for a staged
/// CoS preference proposal (`kn-cos-pref-<sha256[..24]>`).
pub fn derive_preference_proposal_id(scope_id: &str, category: &str, kind: ReactionKind) -> String {
    let digest = hash_parts(
        "cos_pref_proposal:v1",
        &[Some(scope_id), Some(category), Some(kind.as_str())],
    );
    format!("{PROPOSAL_ID_PREFIX}{}", &digest[..PROPOSAL_ID_HEX_LEN])
}

/// Returns `true` when `scope_id` conforms to the Store `scope_id:<id>`
/// envelope tag grammar (lowercase `[a-z0-9._-]` `/`-delimited segments).
pub(crate) fn is_valid_scope_envelope_id(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_SCOPE_ENVELOPE_BYTES {
        return false;
    }
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('-') || seg.ends_with('-')
        {
            return false;
        }
        if !seg.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        }) {
            return false;
        }
    }
    true
}

fn require_canonical_human(raw: &str, field: &str) -> Result<String, CosError> {
    let trimmed = raw.trim();
    if trimmed != raw || !is_human_principal(trimmed) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            field,
            format!("'{raw}' must be a canonical human:* principal"),
        ));
    }
    Ok(trimmed.to_string())
}

fn reject_untrusted_reaction(
    provenance: CommitProvenance,
    trust_class: TrustClass,
) -> Result<(), CosError> {
    if provenance == CommitProvenance::UntrustedData {
        return Err(CosError::at(
            CosErrorCode::TaintBlocked,
            "provenance",
            "untrusted_data provenance cannot record CoS reactions or stage preference proposals",
        ));
    }
    if trust_class == TrustClass::UntrustedExternal {
        return Err(CosError::at(
            CosErrorCode::TaintBlocked,
            "trust_class",
            "untrusted_external trust class cannot record CoS reactions or stage preference proposals",
        ));
    }
    Ok(())
}

fn require_owner_directive(
    caller_raw: &str,
    provenance: CommitProvenance,
) -> Result<String, CosError> {
    match provenance {
        CommitProvenance::UntrustedData => {
            return Err(CosError::at(
                CosErrorCode::TaintBlocked,
                "provenance",
                "untrusted_data provenance cannot endorse or reject preference proposals",
            ));
        }
        CommitProvenance::Request => {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                "provenance",
                "endorsing or rejecting a preference proposal requires verified human 'directive' provenance",
            ));
        }
        CommitProvenance::Directive => {}
    }
    require_canonical_human(caller_raw, "caller_principal")
}

fn sanitize_note(raw: Option<&str>, field: &str) -> Result<Option<String>, CosError> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            "text must not contain control characters other than newline or tab",
        ));
    }
    Ok(Some(truncate_text(trimmed, MAX_DESCRIPTION_BYTES)))
}

fn validate_endorsement_ref(raw: &str) -> Result<String, CosError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed.len() > MAX_ENDORSEMENT_REF_BYTES
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            "endorsement_ref",
            "endorsement_ref must match [A-Za-z0-9._:-]{1,64}",
        ));
    }
    Ok(trimmed.to_string())
}

fn read_scope_descriptor_owner(
    store: &dyn StoreBackend,
    scope_id: &str,
) -> Result<Option<String>, CosError> {
    if !is_valid_scope_envelope_id(scope_id) {
        return Ok(None);
    }
    let desc_id = format!("{SCOPE_POLICY_PREFIX}{scope_id}");
    let Some(node) = read_live_node(store, &desc_id)? else {
        return Ok(None);
    };
    let Some(owner_val) = node.body.get("owner") else {
        return Ok(None);
    };
    let owner = owner_val.as_str().map(str::trim).ok_or_else(|| {
        CosError::at(
            CosErrorCode::PolicyViolation,
            &desc_id,
            "scope descriptor owner must be a string",
        )
    })?;
    if owner.is_empty() {
        return Ok(None);
    }
    Ok(Some(owner.to_string()))
}

fn resolve_proposal_owner(
    store: &dyn StoreBackend,
    scope_id: &str,
    requested: Option<&str>,
) -> Result<String, CosError> {
    let desc_owner = read_scope_descriptor_owner(store, scope_id)?;
    let req_owner = match requested {
        Some(raw) => Some(require_canonical_human(raw, "owner_principal")?),
        None => None,
    };
    match (desc_owner, req_owner) {
        (Some(desc), Some(req)) => {
            if !desc.eq_ignore_ascii_case(&req) {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    "owner_principal",
                    format!(
                        "owner_principal '{req}' does not match scope descriptor owner '{desc}'"
                    ),
                ));
            }
            Ok(req)
        }
        (Some(desc), None) => require_canonical_human(&desc, "owner_principal"),
        (None, Some(req)) => Ok(req),
        (None, None) => Err(CosError::at(
            CosErrorCode::InvalidField,
            "owner_principal",
            "owner_principal is required when no policy:scope:<id> descriptor specifies an owner",
        )),
    }
}

fn ensure_reactions_table(store: &dyn StoreBackend) -> Result<(), CosError> {
    let spec = cos_reactions_spec();
    store
        .ensure_table_spec(&spec)
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, &spec.name, msg))
}

fn read_category_rows(
    store: &dyn StoreBackend,
    scope_id: &str,
    category: &str,
) -> Result<Vec<ReactionRow>, CosError> {
    let query = TableQuery::new()
        .filter(Filter::eq("scope_id", scope_id))
        .filter(Filter::eq("category", category));
    let rows = table_query(store, TABLE_COS_REACTIONS, query)?;
    let mut parsed = Vec::with_capacity(rows.len());
    for row in &rows {
        parsed.push(ReactionRow::from_row(row)?);
    }
    parsed.sort_by(|a, b| a.updated_at_ms.cmp(&b.updated_at_ms).then(a.pk.cmp(&b.pk)));
    Ok(parsed)
}

pub(crate) struct ReactionWriteSpec<'a> {
    pub scope_id: &'a str,
    pub category: &'a str,
    pub fingerprint: &'a str,
    pub kind: ReactionKind,
    pub severity: i64,
    pub revision: i64,
    pub actor: &'a str,
    pub now_ms: i64,
}

/// Appends CAS-guarded `silent: true` `cos_reactions` upsert (and LRU eviction)
/// operations for a single reaction into `out`.
pub(crate) fn append_reaction_row_ops(
    store: &dyn StoreBackend,
    spec: &ReactionWriteSpec<'_>,
    max_rows: usize,
    out: (&mut Vec<Precondition>, &mut Vec<CommitOp>),
) -> Result<(String, u64), CosError> {
    let (pre, ops) = out;
    let pk = derive_reaction_pk(spec.scope_id, spec.fingerprint);
    let existing = table_get(store, TABLE_COS_REACTIONS, &pk)?
        .map(|r| ReactionRow::from_row(&r))
        .transpose()?;
    if existing.is_none() {
        for (p, o) in plan_lru_evictions(
            store,
            TABLE_COS_REACTIONS,
            "updated_at_ms",
            &pk,
            max_rows,
            spec.actor,
        )? {
            pre.push(p);
            ops.push(o);
        }
    }
    let expected = existing.as_ref().map_or(0, |r| r.version);
    let delta = u64::from(spec.kind.increments_dismiss_count());
    let next = match existing {
        Some(mut cur) => {
            cur.category = spec.category.to_string();
            cur.dismiss_count = cur.dismiss_count.saturating_add(delta);
            cur.last_severity = cur.last_severity.max(spec.severity);
            cur.last_revision = cur.last_revision.max(spec.revision);
            cur.updated_at_ms = cur.updated_at_ms.max(spec.now_ms);
            cur
        }
        None => ReactionRow {
            pk: pk.clone(),
            scope_id: spec.scope_id.to_string(),
            category: spec.category.to_string(),
            fingerprint: spec.fingerprint.to_string(),
            dismiss_count: delta,
            last_severity: spec.severity,
            last_revision: spec.revision,
            mute_offered: false,
            updated_at_ms: spec.now_ms,
            version: 0,
        },
    };
    let count = next.dismiss_count;
    pre.push(table_version_pre(TABLE_COS_REACTIONS, &pk, expected));
    ops.push(next.to_put_op(spec.actor)?);
    Ok((pk, count))
}

fn render_proposal_copy(
    category: &str,
    kind: ReactionKind,
    origin: ReactionOrigin,
    evidence_count: u64,
    note: Option<&str>,
) -> (String, String, String) {
    let verb = match kind {
        ReactionKind::Dismiss => "Quiet repeated alerts",
        ReactionKind::Reject => "Adjust rejected draft defaults",
        ReactionKind::Edit => "Refine draft style from edit",
        ReactionKind::Accept => "Keep accepted draft pattern",
    };
    let title = truncate_text(
        &format!("Proposed preference: {verb} ({category})"),
        MAX_TEXT_BYTES,
    );
    let summary = truncate_text(
        &format!(
            "Staged from {evidence_count} {kind_s} reaction(s) in {origin_s} for '{category}'; awaits explicit owner endorsement.",
            kind_s = kind.as_str(),
            origin_s = origin.as_str(),
        ),
        MAX_TEXT_BYTES,
    );
    let mut body = format!(
        "Category: {category}\nReaction: {}\nOrigin: {}\nEvidence count: {evidence_count}\nTarget layer: {TARGET_LAYER_L0} (pending owner endorsement; not active)",
        kind.as_str(),
        origin.as_str(),
    );
    if let Some(n) = note {
        body.push_str("\nLatest note: ");
        body.push_str(n);
    }
    (
        title,
        summary,
        truncate_text(&body, MAX_DESCRIPTION_BYTES * 2),
    )
}

fn staged_body_tags() -> Vec<String> {
    vec![
        TAG_KB_PROPOSED.to_string(),
        TAG_COS_PREFERENCE_PROPOSAL.to_string(),
        TAG_VISIBILITY_OWNER_ONLY.to_string(),
    ]
}

fn staged_node_tags(scope_id: &str) -> Vec<String> {
    let mut tags = vec![
        NODE_KIND_ARTIFACT.to_string(),
        TAG_KIND_NOTE.to_string(),
        TAG_KB_PROPOSED.to_string(),
        format!("status:{STATUS_PROPOSED}"),
        TAG_VISIBILITY_OWNER_ONLY.to_string(),
        TAG_COS_PREFERENCE_PROPOSAL.to_string(),
        format!("{TAG_PREFIX_COS_SCOPE}{scope_id}"),
    ];
    if is_valid_scope_envelope_id(scope_id) {
        tags.push(format!("{TAG_PREFIX_SCOPE_ID}{scope_id}"));
    }
    tags
}

fn merge_fingerprints(existing: &[String], incoming: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(MAX_EVIDENCE_FINGERPRINTS);
    for fp in existing.iter().chain(incoming.iter()) {
        if out.len() >= MAX_EVIDENCE_FINGERPRINTS {
            break;
        }
        if !out.iter().any(|cur| cur == fp) {
            out.push(fp.clone());
        }
    }
    out
}

fn should_stage(
    kind: ReactionKind,
    safety: bool,
    category_dismiss_count: u64,
    has_note: bool,
    row_count: usize,
) -> Option<&'static str> {
    if safety && kind.is_suppression() {
        return Some(SKIP_SAFETY_ALERT);
    }
    match kind {
        ReactionKind::Dismiss => (category_dismiss_count < DEFAULT_PROPOSE_DISMISS_THRESHOLD)
            .then_some(SKIP_BELOW_THRESHOLD),
        ReactionKind::Reject => (category_dismiss_count < DEFAULT_PROPOSE_DISMISS_THRESHOLD
            && !has_note)
            .then_some(SKIP_BELOW_THRESHOLD),
        ReactionKind::Edit => (row_count == 0).then_some(SKIP_BELOW_THRESHOLD),
        ReactionKind::Accept => (!has_note).then_some(SKIP_NO_NOTE),
    }
}

struct StageInput<'a> {
    scope_id: &'a str,
    category: &'a str,
    kind: ReactionKind,
    origin: ReactionOrigin,
    actor: &'a str,
    owner_principal: &'a str,
    trust_class: TrustClass,
    note: Option<String>,
    target_ref: Option<String>,
    fingerprints: Vec<String>,
    base_evidence_count: u64,
    increment_existing: bool,
}

fn upsert_proposed_artifact(
    store: &dyn StoreBackend,
    input: &StageInput<'_>,
    now_ms: i64,
) -> Result<(String, String, PreferenceProposalStatus, bool), CosError> {
    let proposal_id = derive_preference_proposal_id(input.scope_id, input.category, input.kind);
    // Clamp staging commit provenance to Request so staging itself never
    // confers owner-endorsement Directive authority.
    let meta = CommitMeta {
        provenance: Some(CommitProvenance::Request),
        ..CommitMeta::default()
    };
    for _ in 0..DEFAULT_CAS_RETRIES {
        let existing_node = read_live_node(store, &proposal_id)?;
        let (expected_ver, proposal, is_new) = match existing_node {
            Some(node) => {
                let mut cur: PreferenceProposal = serde_json::from_value(node.body.clone())
                    .map_err(|err| {
                        CosError::at(
                            CosErrorCode::ParseError,
                            &proposal_id,
                            format!("invalid preference proposal body: {err}"),
                        )
                    })?;
                if cur.status != PreferenceProposalStatus::Proposed {
                    return Ok((proposal_id, cur.proposal_sha256, cur.status, false));
                }
                let next_count = if input.increment_existing {
                    cur.evidence_count
                        .saturating_add(1)
                        .max(input.base_evidence_count)
                } else {
                    cur.evidence_count.max(input.base_evidence_count)
                };
                cur.evidence_count = next_count;
                cur.evidence_fingerprints =
                    merge_fingerprints(&cur.evidence_fingerprints, &input.fingerprints);
                if let Some(ref n) = input.note {
                    cur.last_note = Some(n.clone());
                }
                if let Some(ref tr) = input.target_ref {
                    cur.target_ref = Some(tr.clone());
                }
                // Keep the strictest (most-tainted) trust class and never
                // overwrite the original designated owner_principal.
                cur.source_trust_class = cur.source_trust_class.join(input.trust_class);
                cur.origin = match (cur.origin, input.origin) {
                    (ReactionOrigin::OpenChannel, _) | (_, ReactionOrigin::OpenChannel) => {
                        ReactionOrigin::OpenChannel
                    }
                    (ReactionOrigin::Scope, _) | (_, ReactionOrigin::Scope) => {
                        ReactionOrigin::Scope
                    }
                    (ReactionOrigin::Private, ReactionOrigin::Private) => ReactionOrigin::Private,
                };
                let (title, summary, body) = render_proposal_copy(
                    &cur.category,
                    cur.reaction_kind,
                    cur.origin,
                    cur.evidence_count,
                    cur.last_note.as_deref(),
                );
                cur.title = title;
                cur.summary = summary;
                cur.body = body;
                cur.tags = staged_body_tags();
                cur.requires_owner_endorsement = true;
                cur.updated_ms = cur.updated_ms.max(now_ms);
                cur.expires_at_ms = now_ms.saturating_add(DEFAULT_PREFERENCE_TTL_MS);
                cur.proposal_sha256 = cur.compute_digest();
                (node.version, cur, false)
            }
            None => {
                let fps = merge_fingerprints(&[], &input.fingerprints);
                let evidence_count = input.base_evidence_count.max(1);
                let (title, summary, body) = render_proposal_copy(
                    input.category,
                    input.kind,
                    input.origin,
                    evidence_count,
                    input.note.as_deref(),
                );
                let mut prop = PreferenceProposal {
                    id: proposal_id.clone(),
                    kind: "note".to_string(),
                    format: "markdown".to_string(),
                    title,
                    summary,
                    body,
                    author: input.actor.to_string(),
                    visibility: "owner_only".to_string(),
                    user_facing: false,
                    tags: staged_body_tags(),
                    scope_id: input.scope_id.to_string(),
                    category: input.category.to_string(),
                    reaction_kind: input.kind,
                    origin: input.origin,
                    target_layer: TARGET_LAYER_L0.to_string(),
                    status: PreferenceProposalStatus::Proposed,
                    requires_owner_endorsement: true,
                    owner_principal: input.owner_principal.to_string(),
                    evidence_count,
                    evidence_fingerprints: fps,
                    source_trust_class: input.trust_class,
                    last_note: input.note.clone(),
                    target_ref: input.target_ref.clone(),
                    proposal_sha256: String::new(),
                    created_ms: now_ms,
                    updated_ms: now_ms,
                    expires_at_ms: now_ms.saturating_add(DEFAULT_PREFERENCE_TTL_MS),
                    endorsed_by: None,
                    endorsed_at_ms: None,
                    endorsement_ref: None,
                    rejected_by: None,
                    rejected_at_ms: None,
                    rejection_reason: None,
                };
                prop.proposal_sha256 = prop.compute_digest();
                (0, prop, true)
            }
        };

        let body_val = serde_json::to_value(&proposal)
            .map_err(|err| CosError::at(CosErrorCode::ParseError, &proposal_id, err.to_string()))?;
        let digest = proposal.proposal_sha256.clone();
        let pre = [Precondition::NodeVersion {
            id: proposal_id.clone(),
            expected: expected_ver,
        }];
        let mut ops = Vec::with_capacity(2);
        if is_new {
            ops.push(CommitOp::PutNode {
                id: Some(proposal_id.clone()),
                tags: staged_node_tags(input.scope_id),
                owner: input.actor.to_string(),
                body: body_val,
            });
        } else {
            ops.push(CommitOp::PatchNode {
                id: proposal_id.clone(),
                patch: body_val,
                actor: input.actor.to_string(),
            });
        }
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_PREFERENCE_PROPOSED.to_string(),
            actor: input.actor.to_string(),
            target: format!("node:{proposal_id}"),
            payload: json!({
                "proposal_id": proposal_id,
                "scope_id": input.scope_id,
                "category": input.category,
                "reaction_kind": input.kind.as_str(),
                "origin": input.origin.as_str(),
                "status": STATUS_PROPOSED,
                "proposal_sha256": digest,
                "evidence_count": proposal.evidence_count,
                "owner_principal": proposal.owner_principal,
            }),
        });
        match store.commit_with_meta(input.actor, &pre, &ops, &meta) {
            Ok(_) => {
                return Ok((
                    proposal_id,
                    digest,
                    PreferenceProposalStatus::Proposed,
                    true,
                ));
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(err) => return Err(map_commit_err(&proposal_id, err)),
        }
    }
    Err(CosError::at(
        CosErrorCode::CasConflict,
        &proposal_id,
        "exceeded CAS retries staging kb:proposed preference proposal",
    ))
}

fn commit_reaction_row(
    store: &dyn StoreBackend,
    spec: &ReactionWriteSpec<'_>,
) -> Result<(String, u64), CosError> {
    let meta = CommitMeta {
        provenance: Some(CommitProvenance::Request),
        ..CommitMeta::default()
    };
    for _ in 0..DEFAULT_CAS_RETRIES {
        let mut pre = Vec::new();
        let mut ops = Vec::new();
        let (pk, count) =
            append_reaction_row_ops(store, spec, DEFAULT_MAX_REACTION_ROWS, (&mut pre, &mut ops))?;
        match store.commit_with_meta(spec.actor, &pre, &ops, &meta) {
            Ok(_) => return Ok((pk, count)),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(err) => return Err(map_commit_err(TABLE_COS_REACTIONS, err)),
        }
    }
    Err(CosError::at(
        CosErrorCode::CasConflict,
        TABLE_COS_REACTIONS,
        "exceeded CAS retries recording reaction",
    ))
}

/// Records a verified human reaction in `cos_reactions` and stages a strictly
/// unendorsed `kb:proposed` `artifact` when the reaction meets the proposal
/// threshold.
pub fn record_reaction(
    store: &dyn StoreBackend,
    req: &RecordReactionReq,
    now_ms: i64,
) -> Result<ReactionOutcome, CosError> {
    reject_untrusted_reaction(req.provenance, req.trust_class)?;
    let actor = require_canonical_human(&req.actor, "actor")?;
    validate_key(&req.scope_id, "scope_id")?;
    validate_key(&req.category, "category")?;
    validate_key(&req.fingerprint, "fingerprint")?;
    let target_ref = match req.target_ref.as_deref() {
        Some(tr) => {
            validate_key(tr, "target_ref")?;
            Some(tr.to_string())
        }
        None => None,
    };
    let note = sanitize_note(req.note.as_deref(), "note")?;
    let owner_principal =
        resolve_proposal_owner(store, &req.scope_id, req.owner_principal.as_deref())?;

    ensure_reactions_table(store)?;
    let (pk, dismiss_count) = commit_reaction_row(
        store,
        &ReactionWriteSpec {
            scope_id: &req.scope_id,
            category: &req.category,
            fingerprint: &req.fingerprint,
            kind: req.kind,
            severity: req.severity,
            revision: req.revision,
            actor: &actor,
            now_ms,
        },
    )?;

    let rows = read_category_rows(store, &req.scope_id, &req.category)?;
    let category_dismiss_count = rows
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.dismiss_count));
    if let Some(reason) = should_stage(
        req.kind,
        req.safety,
        category_dismiss_count,
        note.is_some(),
        rows.len(),
    ) {
        return Ok(ReactionOutcome {
            reaction_pk: Some(pk),
            dismiss_count,
            category_dismiss_count,
            proposal_id: None,
            proposal_sha256: None,
            proposal_status: None,
            staged: false,
            skipped_reason: Some(reason.to_string()),
        });
    }

    let fingerprints: Vec<String> = rows.iter().map(|r| r.fingerprint.clone()).collect();
    let base_evidence = if req.kind.increments_dismiss_count() {
        category_dismiss_count.max(1)
    } else {
        1
    };
    let (proposal_id, digest, status, staged) = upsert_proposed_artifact(
        store,
        &StageInput {
            scope_id: &req.scope_id,
            category: &req.category,
            kind: req.kind,
            origin: req.origin,
            actor: &actor,
            owner_principal: &owner_principal,
            trust_class: req.trust_class,
            note,
            target_ref,
            fingerprints,
            base_evidence_count: base_evidence,
            increment_existing: true,
        },
        now_ms,
    )?;
    Ok(ReactionOutcome {
        reaction_pk: Some(pk),
        dismiss_count,
        category_dismiss_count,
        proposal_id: Some(proposal_id),
        proposal_sha256: Some(digest),
        proposal_status: Some(status),
        staged,
        skipped_reason: (!staged).then(|| SKIP_ALREADY_DECIDED.to_string()),
    })
}

/// Stages a strictly unendorsed `kb:proposed` `artifact` from existing
/// `cos_reactions` rows for `(scope_id, category)` without inserting a new
/// reaction row.
pub fn stage_preference_proposal(
    store: &dyn StoreBackend,
    req: &StagePreferenceReq,
    now_ms: i64,
) -> Result<ReactionOutcome, CosError> {
    reject_untrusted_reaction(req.provenance, req.trust_class)?;
    let actor = require_canonical_human(&req.actor, "actor")?;
    validate_key(&req.scope_id, "scope_id")?;
    validate_key(&req.category, "category")?;
    let target_ref = match req.target_ref.as_deref() {
        Some(tr) => {
            validate_key(tr, "target_ref")?;
            Some(tr.to_string())
        }
        None => None,
    };
    let note = sanitize_note(req.note.as_deref(), "note")?;
    let owner_principal =
        resolve_proposal_owner(store, &req.scope_id, req.owner_principal.as_deref())?;

    ensure_reactions_table(store)?;
    let rows = read_category_rows(store, &req.scope_id, &req.category)?;
    let category_dismiss_count = rows
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.dismiss_count));
    if rows.is_empty() {
        return Ok(ReactionOutcome {
            reaction_pk: None,
            dismiss_count: 0,
            category_dismiss_count: 0,
            proposal_id: None,
            proposal_sha256: None,
            proposal_status: None,
            staged: false,
            skipped_reason: Some(SKIP_BELOW_THRESHOLD.to_string()),
        });
    }
    if let Some(reason) = should_stage(
        req.kind,
        req.safety,
        category_dismiss_count,
        note.is_some(),
        rows.len(),
    ) {
        return Ok(ReactionOutcome {
            reaction_pk: None,
            dismiss_count: category_dismiss_count,
            category_dismiss_count,
            proposal_id: None,
            proposal_sha256: None,
            proposal_status: None,
            staged: false,
            skipped_reason: Some(reason.to_string()),
        });
    }

    let fingerprints: Vec<String> = rows.iter().map(|r| r.fingerprint.clone()).collect();
    let base_evidence = if req.kind.increments_dismiss_count() {
        category_dismiss_count.max(1)
    } else {
        (rows.len() as u64).max(1)
    };
    let (proposal_id, digest, status, staged) = upsert_proposed_artifact(
        store,
        &StageInput {
            scope_id: &req.scope_id,
            category: &req.category,
            kind: req.kind,
            origin: req.origin,
            actor: &actor,
            owner_principal: &owner_principal,
            trust_class: req.trust_class,
            note,
            target_ref,
            fingerprints,
            base_evidence_count: base_evidence,
            increment_existing: false,
        },
        now_ms,
    )?;
    Ok(ReactionOutcome {
        reaction_pk: None,
        dismiss_count: category_dismiss_count,
        category_dismiss_count,
        proposal_id: Some(proposal_id),
        proposal_sha256: Some(digest),
        proposal_status: Some(status),
        staged,
        skipped_reason: (!staged).then(|| SKIP_ALREADY_DECIDED.to_string()),
    })
}

fn load_pending_proposal_for_owner(
    store: &dyn StoreBackend,
    proposal_id: &str,
    caller: &str,
    expected_version: Option<u64>,
) -> Result<(Node, PreferenceProposal), CosError> {
    validate_key(proposal_id, "proposal_id")?;
    let node = read_live_node(store, proposal_id)?.ok_or_else(|| {
        CosError::at(
            CosErrorCode::NotFound,
            proposal_id,
            format!("preference proposal '{proposal_id}' not found"),
        )
    })?;
    if let Some(exp) = expected_version {
        if node.version != exp {
            return Err(CosError::at(
                CosErrorCode::CasConflict,
                proposal_id,
                format!(
                    "expected version {exp} for '{proposal_id}', found {}",
                    node.version
                ),
            ));
        }
    }
    let has_proposed_tag = node
        .tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(TAG_KB_PROPOSED));
    let has_cos_tag = node
        .tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(TAG_COS_PREFERENCE_PROPOSAL));
    if !has_cos_tag {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            proposal_id,
            "node is not a CoS preference proposal",
        ));
    }
    let proposal: PreferenceProposal =
        serde_json::from_value(node.body.clone()).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                proposal_id,
                format!("invalid preference proposal body: {err}"),
            )
        })?;
    if !proposal.owner_principal.eq_ignore_ascii_case(caller) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            proposal_id,
            format!(
                "caller '{caller}' is not designated owner_principal '{}'",
                proposal.owner_principal
            ),
        ));
    }
    if let Some(desc_owner) = read_scope_descriptor_owner(store, &proposal.scope_id)? {
        if !desc_owner.eq_ignore_ascii_case(caller) {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                proposal_id,
                format!("caller '{caller}' is not scope descriptor owner '{desc_owner}'"),
            ));
        }
    }
    let statuses = current_status_values(&node);
    if !has_proposed_tag
        || proposal.status != PreferenceProposalStatus::Proposed
        || statuses.as_slice() != [STATUS_PROPOSED]
    {
        return Err(CosError::at(
            CosErrorCode::InvalidState,
            proposal_id,
            "preference proposal is no longer in 'proposed' state",
        ));
    }
    Ok((node, proposal))
}

/// Explicitly endorses a staged `kb:proposed` preference proposal as the
/// designated human owner, bound to `expected_proposal_sha256` and CAS version.
pub fn endorse_preference_proposal(
    store: &dyn StoreBackend,
    req: &EndorsePreferenceReq,
    now_ms: i64,
) -> Result<PreferenceDecisionOutcome, CosError> {
    let caller = require_owner_directive(&req.caller_principal, req.provenance)?;
    let endorsement_ref = validate_endorsement_ref(&req.endorsement_ref)?;
    let (node, proposal) =
        load_pending_proposal_for_owner(store, &req.proposal_id, &caller, req.expected_version)?;

    if proposal.expires_at_ms <= now_ms {
        return Err(CosError::at(
            CosErrorCode::ApprovalRequired,
            &req.proposal_id,
            format!(
                "preference proposal '{}' expired ({} <= {now_ms})",
                req.proposal_id, proposal.expires_at_ms
            ),
        ));
    }
    let actual_digest = proposal.compute_digest();
    if actual_digest != proposal.proposal_sha256
        || !req
            .expected_proposal_sha256
            .eq_ignore_ascii_case(&actual_digest)
    {
        return Err(CosError::at(
            CosErrorCode::ApprovalRequired,
            "expected_proposal_sha256",
            "expected_proposal_sha256 does not match staged preference proposal digest",
        ));
    }

    let prov_tag = format!("{TAG_PREFIX_OWNER_APPROVED}{endorsement_ref}");
    let next_body_tags = vec![
        TAG_KB_ENDORSED.to_string(),
        TAG_COS_PREFERENCE_PROPOSAL.to_string(),
        TAG_VISIBILITY_OWNER_ONLY.to_string(),
        prov_tag.clone(),
    ];
    let pre = [Precondition::NodeVersion {
        id: node.id.clone(),
        expected: node.version,
    }];
    let mut ops = vec![
        CommitOp::PatchNode {
            id: node.id.clone(),
            patch: json!({
                "status": STATUS_ENDORSED,
                "requires_owner_endorsement": false,
                "endorsed_by": caller,
                "endorsed_at_ms": now_ms,
                "endorsement_ref": endorsement_ref,
                "updated_ms": proposal.updated_ms.max(now_ms),
                "tags": next_body_tags,
            }),
            actor: caller.clone(),
        },
        CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: vec![TAG_KB_PROPOSED.to_string()],
            actor: caller.clone(),
        },
        CommitOp::AddTags {
            id: node.id.clone(),
            tags: vec![TAG_KB_ENDORSED.to_string(), prov_tag],
            actor: caller.clone(),
        },
    ];
    append_status_tag_ops(&node, STATUS_ENDORSED, &caller, &mut ops);
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_PREFERENCE_ENDORSED.to_string(),
        actor: caller.clone(),
        target: format!("node:{}", node.id),
        payload: json!({
            "proposal_id": node.id,
            "scope_id": proposal.scope_id,
            "category": proposal.category,
            "target_layer": proposal.target_layer,
            "proposal_sha256": actual_digest,
            "endorsed_by": caller,
            "endorsement_ref": endorsement_ref,
        }),
    });
    let meta = CommitMeta {
        provenance: Some(CommitProvenance::Directive),
        ..CommitMeta::default()
    };
    let res = store
        .commit_with_meta(&caller, &pre, &ops, &meta)
        .map_err(|err| map_commit_err(&node.id, err))?;
    Ok(PreferenceDecisionOutcome {
        proposal_id: node.id,
        status: PreferenceProposalStatus::Endorsed,
        store_seq: res.head_seq,
        proposal_sha256: actual_digest,
        decided_by: caller,
    })
}

/// Rejects a staged `kb:proposed` preference proposal as the designated human
/// owner without promoting it into `L0`.
pub fn reject_preference_proposal(
    store: &dyn StoreBackend,
    req: &RejectPreferenceReq,
    now_ms: i64,
) -> Result<PreferenceDecisionOutcome, CosError> {
    let caller = require_owner_directive(&req.caller_principal, req.provenance)?;
    let reason = sanitize_note(req.reason.as_deref(), "reason")?;
    let (node, proposal) =
        load_pending_proposal_for_owner(store, &req.proposal_id, &caller, req.expected_version)?;

    let pre = [Precondition::NodeVersion {
        id: node.id.clone(),
        expected: node.version,
    }];
    let mut ops = vec![
        CommitOp::PatchNode {
            id: node.id.clone(),
            patch: json!({
                "status": STATUS_REJECTED,
                "requires_owner_endorsement": false,
                "rejected_by": caller,
                "rejected_at_ms": now_ms,
                "rejection_reason": reason.as_deref().map_or(Value::Null, |s| Value::String(s.to_string())),
                "updated_ms": proposal.updated_ms.max(now_ms),
                "tags": [TAG_COS_PREFERENCE_PROPOSAL, TAG_VISIBILITY_OWNER_ONLY],
            }),
            actor: caller.clone(),
        },
        CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: vec![TAG_KB_PROPOSED.to_string()],
            actor: caller.clone(),
        },
    ];
    append_status_tag_ops(&node, STATUS_REJECTED, &caller, &mut ops);
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_PREFERENCE_REJECTED.to_string(),
        actor: caller.clone(),
        target: format!("node:{}", node.id),
        payload: json!({
            "proposal_id": node.id,
            "scope_id": proposal.scope_id,
            "category": proposal.category,
            "proposal_sha256": proposal.proposal_sha256,
            "rejected_by": caller,
        }),
    });
    let meta = CommitMeta {
        provenance: Some(CommitProvenance::Directive),
        ..CommitMeta::default()
    };
    let res = store
        .commit_with_meta(&caller, &pre, &ops, &meta)
        .map_err(|err| map_commit_err(&node.id, err))?;
    Ok(PreferenceDecisionOutcome {
        proposal_id: node.id,
        status: PreferenceProposalStatus::Rejected,
        store_seq: res.head_seq,
        proposal_sha256: proposal.proposal_sha256,
        decided_by: caller,
    })
}

/// Lists pending `kb:proposed` CoS preference proposals visible through `store`
/// (optionally filtered to `scope_id`), bounded to [`MAX_COCKPIT_QUERY_LIMIT`].
pub fn list_proposed_preferences(
    store: &dyn StoreBackend,
    scope_id: Option<&str>,
    limit: usize,
) -> Result<Vec<PreferenceProposal>, CosError> {
    if let Some(sid) = scope_id {
        validate_key(sid, "scope_id")?;
    }
    let clamped = limit.clamp(1, MAX_COCKPIT_QUERY_LIMIT);
    let mut tags = vec![
        NODE_KIND_ARTIFACT.to_string(),
        TAG_KB_PROPOSED.to_string(),
        TAG_COS_PREFERENCE_PROPOSAL.to_string(),
    ];
    if let Some(sid) = scope_id {
        tags.push(format!("{TAG_PREFIX_COS_SCOPE}{sid}"));
    }
    let nodes = match store
        .read(StoreRead::Nodes {
            owner: None,
            tags,
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(clamped),
        })
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, TAG_KB_PROPOSED, msg))?
    {
        StoreReadResult::Nodes(ns) => ns,
        _ => {
            return Err(CosError::at(
                CosErrorCode::StoreError,
                TAG_KB_PROPOSED,
                "unexpected StoreReadResult for Nodes",
            ));
        }
    };
    let mut out = Vec::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let prop: PreferenceProposal = serde_json::from_value(node.body).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                &node.id,
                format!("invalid preference proposal body: {err}"),
            )
        })?;
        if prop.status == PreferenceProposalStatus::Proposed {
            out.push(prop);
        }
    }
    out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then(a.id.cmp(&b.id)));
    Ok(out)
}

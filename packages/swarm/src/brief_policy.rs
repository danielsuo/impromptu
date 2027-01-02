//! Fail-closed [`CommitValidator`] for retired per-`(store, principal)` Brief overlay state nodes
//! (`state:<caller>:swarm.brief.<hash>`).
//!
//! Brief-only `snoozed` and `dismissed` overlays are retired in favor of canonical
//! `snoozed_until_ms` written directly on the decision or subject node. This validator stays
//! registered so legacy `swarm.brief.*` nodes remain human-only, self-owned, and untainted,
//! allowing deletion or empty clearing writes while rejecting any non-empty `snoozed` or
//! `dismissed` entries.

use crate::schema::STATE_BRIEF_PREFIX;
use impromptu_core::{state_get_typed, StateFn};
use impromptu_core::state::{
    has_create_if_absent_node_pre, CommitProvenance, DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_core::state::parse_actor_state_node_id;
use impromptu_core::state::{
    apply_json_merge_patch, is_human_principal, normalize_tag, CommitError, CommitOp, Node,
    Precondition, STORE_PRINCIPAL,
};
use impromptu_core::state::{
    CommitValidateContext, CommitValidator, PipelineFut, PERMISSION_DENIED_PREFIX,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

/// Stable [`CommitValidator`] registration name for [`BriefOverlayValidator`].
pub const BRIEF_OVERLAY_VALIDATOR_NAME: &str = "swarm.brief_overlay";

/// Supported `schema_version` for persisted `swarm.brief.*` overlay state nodes.
pub const BRIEF_SCHEMA_VERSION: u32 = 1;
/// Maximum allowed snooze horizon relative to `server_now_ms` (365 days).
pub const MAX_BRIEF_SNOOZE_HORIZON_MS: i64 = 365 * 24 * 3_600_000;
/// Maximum number of active snoozed entries per `swarm.brief.*` node (`0`: overlay retired).
pub const MAX_BRIEF_SNOOZED_ITEMS: usize = 0;
/// Maximum number of dismissed entries per `swarm.brief.*` node (`0`: overlay retired).
pub const MAX_BRIEF_DISMISSED_ITEMS: usize = 0;
/// Maximum byte length of a Brief overlay `item_id` key.
pub const MAX_BRIEF_ITEM_ID_LEN: usize = 256;
/// Maximum byte length of a Brief overlay `revision` token.
pub const MAX_BRIEF_REVISION_LEN: usize = 128;
/// Maximum byte length of persisted `store_id` and `viewer_principal` metadata fields.
const MAX_BRIEF_META_LEN: usize = 256;
const STATE_TAG: &str = "state";
const STATE_STORE_PREFIX: &str = "state:store:";

/// Prior caught-up watermark snapshot stored for one-step undo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefPriorWatermark {
    #[serde(default)]
    pub caught_up_at_ms: Option<i64>,
    #[serde(default)]
    pub caught_up_seq: Option<u64>,
}

/// Single snoozed Brief item overlay entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefSnoozeEntry {
    pub until_ms: i64,
    pub snoozed_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

/// Single revision-fenced dismissed Brief item overlay entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefDismissEntry {
    pub revision: String,
    pub dismissed_at_ms: i64,
}

/// Persisted `state:<caller>:swarm.brief.<hash>` overlay document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefOverlayState {
    #[serde(default = "default_brief_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub store_id: String,
    #[serde(default)]
    pub viewer_principal: String,
    #[serde(default)]
    pub caught_up_at_ms: Option<i64>,
    #[serde(default)]
    pub caught_up_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_watermark: Option<BriefPriorWatermark>,
    #[serde(default)]
    pub snoozed: BTreeMap<String, BriefSnoozeEntry>,
    #[serde(default)]
    pub dismissed: BTreeMap<String, BriefDismissEntry>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

fn default_brief_schema_version() -> u32 {
    BRIEF_SCHEMA_VERSION
}

/// Parses a `state:<owner>:swarm.brief.<suffix>` node ID into `(owner, suffix)`.
pub fn parse_brief_state_node_id(node_id: &str) -> Option<(String, &str)> {
    let clean = node_id.trim();
    if let Some((actor, key)) = parse_actor_state_node_id(clean) {
        let suffix = key.strip_prefix(STATE_BRIEF_PREFIX)?;
        return Some((actor, suffix));
    }
    let key = clean.strip_prefix(STATE_STORE_PREFIX)?;
    let suffix = key.strip_prefix(STATE_BRIEF_PREFIX)?;
    Some((STORE_PRINCIPAL.to_string(), suffix))
}

fn deny(msg: impl Into<String>) -> CommitError {
    CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}brief_policy: {}", msg.into()))
}

fn invalid(msg: impl Into<String>) -> CommitError {
    CommitError::Validation(format!("brief_policy: {}", msg.into()))
}

fn validate_meta_field(field: &str, raw: &str) -> Result<(), CommitError> {
    if raw.len() > MAX_BRIEF_META_LEN || raw.chars().any(char::is_control) {
        return Err(invalid(format!(
            "invalid '{field}': must be <= {MAX_BRIEF_META_LEN} bytes without control characters"
        )));
    }
    Ok(())
}

fn normalize_tag_list(tags: &[String]) -> Result<Vec<String>, CommitError> {
    let mut out = BTreeSet::new();
    for raw in tags {
        out.insert(normalize_tag(raw).map_err(CommitError::Validation)?);
    }
    Ok(out.into_iter().collect())
}

fn validate_watermark_ts(
    field: &str,
    next: Option<i64>,
    prev: Option<i64>,
    server_now_ms: i64,
) -> Result<(), CommitError> {
    let Some(ts) = next else {
        return Ok(());
    };
    if prev == Some(ts) {
        return Ok(());
    }
    if ts <= 0 || ts > server_now_ms {
        return Err(invalid(format!(
            "{field} must be positive and <= server now_ms ({server_now_ms}), got {ts}"
        )));
    }
    Ok(())
}

/// Validates a projected `swarm.brief.*` overlay body against `prev` and `server_now_ms`.
pub fn validate_brief_overlay_body(
    node_id: &str,
    prev: Option<&BriefOverlayState>,
    body: &Value,
    server_now_ms: i64,
) -> Result<BriefOverlayState, CommitError> {
    let parsed: BriefOverlayState = serde_json::from_value(body.clone())
        .map_err(|e| invalid(format!("invalid brief state body on '{node_id}': {e}")))?;
    if parsed.schema_version != BRIEF_SCHEMA_VERSION {
        return Err(invalid(format!(
            "unsupported brief state schema_version {} on '{node_id}'",
            parsed.schema_version
        )));
    }
    validate_meta_field("store_id", &parsed.store_id)?;
    validate_meta_field("viewer_principal", &parsed.viewer_principal)?;
    if parsed.updated_at_ms < 0 {
        return Err(invalid("updated_at_ms must be >= 0"));
    }
    validate_watermark_ts(
        "caught_up_at_ms",
        parsed.caught_up_at_ms,
        prev.and_then(|p| p.caught_up_at_ms),
        server_now_ms,
    )?;
    if let Some(prior) = parsed.prior_watermark {
        let prev_prior = prev.and_then(|p| p.prior_watermark.and_then(|w| w.caught_up_at_ms));
        let prev_cur = prev.and_then(|p| p.caught_up_at_ms);
        let unchanged = prior.caught_up_at_ms.is_some()
            && (prior.caught_up_at_ms == prev_prior || prior.caught_up_at_ms == prev_cur);
        if !unchanged {
            validate_watermark_ts(
                "prior_watermark.caught_up_at_ms",
                prior.caught_up_at_ms,
                None,
                server_now_ms,
            )?;
        }
    }
    if !parsed.snoozed.is_empty() {
        return Err(invalid(
            "Brief-only 'snoozed' overlay is retired; write canonical snoozed_until_ms on the decision or subject node",
        ));
    }
    if !parsed.dismissed.is_empty() {
        return Err(invalid(
            "Brief-only 'dismissed' overlay is retired; use canonical snooze or resolve the item",
        ));
    }
    Ok(parsed)
}

#[derive(Debug, Clone)]
struct ProjectedBrief {
    prev: Option<BriefOverlayState>,
    existed: bool,
    deleted: bool,
    touched_body: bool,
    tags: Vec<String>,
    body: Value,
}

impl ProjectedBrief {
    fn from_node(node: Option<Node>) -> Self {
        match node.filter(|n| !n.deleted) {
            Some(n) => {
                let prev = serde_json::from_value::<BriefOverlayState>(n.body.clone()).ok();
                Self {
                    prev,
                    existed: true,
                    deleted: false,
                    touched_body: false,
                    tags: n.tags,
                    body: n.body,
                }
            }
            None => Self {
                prev: None,
                existed: false,
                deleted: false,
                touched_body: false,
                tags: Vec::new(),
                body: json!({}),
            },
        }
    }
}

/// Composable, idempotent [`CommitValidator`] enforcing `swarm.brief.*` overlay bounds.
#[derive(Debug, Clone, Copy, Default)]
pub struct BriefOverlayValidator;

impl BriefOverlayValidator {
    async fn validate_async(
        &self,
        ctx: &CommitValidateContext,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        let mut target_ids: BTreeMap<String, (String, String)> = BTreeMap::new();
        for op in ops {
            let raw_id = match op {
                CommitOp::PutNode { id, .. } => id.as_deref(),
                CommitOp::PatchNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. }
                | CommitOp::DeleteNode { id, .. } => Some(id.as_str()),
                _ => None,
            };
            let Some(nid) = raw_id.map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if let Some((owner, suffix)) = parse_brief_state_node_id(nid) {
                target_ids
                    .entry(nid.to_string())
                    .or_insert_with(|| (owner, suffix.to_string()));
            }
        }
        if target_ids.is_empty() {
            return Ok(());
        }

        let caller = ctx.caller.principal.trim();
        let untrusted = ctx.auth.provenance == Some(CommitProvenance::UntrustedData)
            || ctx.meta.provenance == Some(CommitProvenance::UntrustedData);
        if untrusted {
            return Err(deny(format!(
                "untrusted provenance cannot modify brief overlay state (caller '{caller}')"
            )));
        }
        if !is_human_principal(caller) {
            return Err(deny(format!(
                "non-human caller '{caller}' cannot modify brief overlay state"
            )));
        }
        if caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            if caller != DEFAULT_HUMAN_PRINCIPAL {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify brief overlay state"
                )));
            }
            let Some(sf) = state.as_ref() else {
                return Err(CommitError::Backend(
                    "brief_policy: missing state reader for roster check".into(),
                ));
            };
            let rostered = crate::commit_policy::resolve_store_member_human_state(sf, caller)
                .await?
                .is_some_and(|(_, prov)| prov != CommitProvenance::UntrustedData);
            if !rostered {
                return Err(deny(format!(
                    "unrostered caller '{caller}' cannot modify brief overlay state"
                )));
            }
        }
        for (nid, (owner, suffix)) in &target_ids {
            if owner != caller {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify foreign brief overlay '{nid}'"
                )));
            }
            if suffix.is_empty() {
                return Err(invalid(format!(
                    "brief overlay node id '{nid}' must include a non-empty key suffix"
                )));
            }
        }

        let mut projected: BTreeMap<String, ProjectedBrief> = BTreeMap::new();
        for nid in target_ids.keys() {
            let node = if has_create_if_absent_node_pre(preconditions, nid) {
                None
            } else {
                if state.is_none() {
                    return Err(CommitError::Backend(
                        "brief_policy: missing state reader for commit validation".into(),
                    ));
                }
                state_get_typed::<Node>(state, &format!("node:{nid}"))
                    .await
                    .map_err(CommitError::Backend)?
            };
            projected.insert(nid.clone(), ProjectedBrief::from_node(node));
        }

        for op in ops {
            match op {
                CommitOp::PutNode { id, tags, body, .. } => {
                    let Some(nid) = id.as_deref().map(str::trim) else {
                        continue;
                    };
                    let Some(entry) = projected.get_mut(nid) else {
                        continue;
                    };
                    let norm = normalize_tag_list(tags)?;
                    let live_before = !entry.deleted && (entry.existed || entry.touched_body);
                    if entry.deleted {
                        entry.tags.clear();
                        entry.prev = None;
                    }
                    if !(norm.is_empty() && live_before) {
                        entry.tags = norm;
                    }
                    entry.body = body.clone();
                    entry.deleted = false;
                    entry.touched_body = true;
                }
                CommitOp::PatchNode { id, patch, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    let mut next = if entry.deleted {
                        entry.tags.clear();
                        entry.prev = None;
                        json!({})
                    } else if !entry.existed && !entry.touched_body {
                        json!({})
                    } else {
                        entry.body.clone()
                    };
                    apply_json_merge_patch(&mut next, patch)
                        .map_err(|e| invalid(format!("PatchNode '{}': {e}", id.trim())))?;
                    entry.body = next;
                    entry.deleted = false;
                    entry.touched_body = true;
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    for tag in normalize_tag_list(tags)? {
                        if !entry.tags.contains(&tag) {
                            entry.tags.push(tag);
                        }
                    }
                    entry.tags.sort();
                }
                CommitOp::RemoveTags { id, tags, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    let rem = normalize_tag_list(tags)?;
                    entry.tags.retain(|t| !rem.contains(t));
                }
                CommitOp::DeleteNode { id, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    entry.deleted = true;
                    entry.tags.clear();
                    entry.body = json!({});
                }
                _ => {}
            }
        }

        for (nid, entry) in &projected {
            if entry.deleted {
                continue;
            }
            if !entry.tags.iter().any(|t| t == STATE_TAG) {
                return Err(invalid(format!(
                    "brief overlay node '{nid}' must carry the '{STATE_TAG}' tag"
                )));
            }
            if entry.touched_body {
                validate_brief_overlay_body(
                    nid,
                    entry.prev.as_ref(),
                    &entry.body,
                    ctx.server_now_ms,
                )?;
            }
        }
        Ok(())
    }
}

impl CommitValidator for BriefOverlayValidator {
    fn name(&self) -> &str {
        BRIEF_OVERLAY_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.validate_async(ctx, preconditions, ops, state))
    }
}

/// Returns a shared, idempotently registerable [`BriefOverlayValidator`].
pub fn brief_overlay_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<BriefOverlayValidator>> = OnceLock::new();
    VALIDATOR.get_or_init(|| Arc::new(BriefOverlayValidator)).clone()
}

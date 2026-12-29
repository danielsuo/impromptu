//! Opt-in pure `imp store` boundary for `packages/flywheel`: `IMP_FLYWHEEL_PURE_STORE` parsing,
//! `flywheel_landing_receipt` `NodeKind` schema, `O(1)` `StateFn` receipt verification, and the
//! composable [`LandingReceiptValidator`] (`CommitValidator`, zero extra `store.commit.before`
//! hooks, zero subprocesses, zero filesystem I/O).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use impromptu_core::StateFn;
use impromptu_core::state::{is_multi_user_state, owned_agent_namespace_owner};
use impromptu_core::state::{
    apply_json_merge_patch, is_agent_principal, is_human_principal, is_store_principal,
    normalize_tag, normalize_tags, validate_id, Caller, CommitCallerAuth, CommitError, CommitMeta,
    CommitOp, CommitPrivilege, CommitProvenance, CommitValidateContext, CommitValidator, Node,
    NodeKind, NodeSchema, PipelineFut, Precondition, DEFAULT_HUMAN_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{sanitize_slug, FlywheelConfig};
use crate::landing_gate::sanitize_submitted_slug;

/// Environment variable overriding `[plugins.flywheel].pure_store` (`1`/`0`, `true`/`false`).
pub const ENV_FLYWHEEL_PURE_STORE: &str = "IMP_FLYWHEEL_PURE_STORE";

/// Canonical `NodeKind` tag for out-of-band landing-verification receipt nodes.
pub const FLYWHEEL_LANDING_RECEIPT_TAG: &str = "flywheel_landing_receipt";

/// Canonical node-ID prefix for [`LandingVerificationReceipt`] nodes.
pub const FLYWHEEL_LANDING_RECEIPT_PREFIX: &str = "flywheel_landing_receipt:";

/// Current schema version for [`LandingVerificationReceipt`].
pub const LANDING_RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Stable identifier returned by [`LandingReceiptValidator::name`].
pub const LANDING_RECEIPT_VALIDATOR_NAME: &str = "flywheel.landing_receipt";

const STORE_MEMBERS_TABLE: &str = "store_members";
const REVOKED_PRINCIPAL_TAGS: &[&str] = &[
    "disabled",
    "status:suspended",
    "role:revoked",
    "rbac:denied",
];
const MAX_NODE_ID_BYTES: usize = 256;

/// Parses an optional `IMP_FLYWHEEL_PURE_STORE` boolean value, failing closed on invalid tokens.
pub fn parse_pure_store_env(raw: Option<&str>) -> Result<Option<bool>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(Some(true)),
        "0" | "false" | "no" | "off" => Ok(Some(false)),
        _ => Err(format!(
            "invalid {ENV_FLYWHEEL_PURE_STORE} value '{trimmed}': expected boolean (1/0, true/false)"
        )),
    }
}

/// Applies an optional `IMP_FLYWHEEL_PURE_STORE` override onto `cfg`.
pub fn apply_pure_store_env(cfg: &mut FlywheelConfig, raw: Option<&str>) -> Result<(), String> {
    if let Some(enabled) = parse_pure_store_env(raw)? {
        cfg.pure_store = enabled;
    }
    Ok(())
}

/// Validates `[plugins.flywheel.landing].receipt_writers` entries (`agent:<id>`, `human:<id>`,
/// or `role:<name>` with no wildcards or unprivileged `role:guest`/`role:revoked`).
pub fn validate_receipt_writers(writers: &[String]) -> Result<(), String> {
    for (idx, raw) in writers.iter().enumerate() {
        let trimmed = raw.trim();
        let field = format!("flywheel.landing.receipt_writers[{idx}]");
        if trimmed.is_empty() || trimmed.contains('*') || trimmed.chars().any(char::is_whitespace) {
            return Err(format!(
                "invalid {field} '{raw}': expected canonical agent:<id>, human:<id>, or role:<name>"
            ));
        }
        let Some((prefix, rest)) = trimmed.split_once(':') else {
            return Err(format!(
                "invalid {field} '{raw}': expected canonical agent:<id>, human:<id>, or role:<name>"
            ));
        };
        match prefix {
            "agent" if is_agent_principal(trimmed) => {
                sanitize_slug(&field, rest)?;
            }
            "human" if is_human_principal(trimmed) => {
                sanitize_slug(&field, rest)?;
            }
            "role" => {
                let role = sanitize_slug(&field, rest)?.to_ascii_lowercase();
                if matches!(role.as_str(), "guest" | "revoked") {
                    return Err(format!(
                        "invalid {field} '{raw}': role '{role}' cannot be granted receipt write authority"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "invalid {field} '{raw}': expected canonical agent:<id>, human:<id>, or role:<name>"
                ));
            }
        }
    }
    Ok(())
}

/// Computes the deterministic, collision-free Store node ID for a `(task_id, submitted_change)`
/// landing-verification receipt (falling back to a `::`-prefixed SHA-256 digest when the plain ID
/// would exceed the 256-byte Store node-ID ceiling).
pub fn landing_receipt_node_id(task_id: &str, submitted_change: &str) -> Result<String, String> {
    let clean_task = sanitize_slug("task_id", task_id)?;
    let clean_change = sanitize_submitted_slug(submitted_change)?;
    let plain = format!("{FLYWHEEL_LANDING_RECEIPT_PREFIX}{clean_task}:{clean_change}");
    let id = if plain.len() <= MAX_NODE_ID_BYTES {
        plain
    } else {
        let mut hasher = Sha256::new();
        hasher.update(clean_task.as_bytes());
        hasher.update([0u8]);
        hasher.update(clean_change.as_bytes());
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            let _ = write!(hex, "{b:02x}");
        }
        // Empty task slugs are rejected by sanitize_slug, so `::` cannot collide with plain IDs.
        format!("{FLYWHEEL_LANDING_RECEIPT_PREFIX}:{hex}")
    };
    validate_id("landing receipt node id", &id)?;
    Ok(id)
}

/// Returns the [`NodeSchema`] registered for [`FLYWHEEL_LANDING_RECEIPT_TAG`].
pub fn landing_receipt_node_schema() -> Result<NodeSchema, String> {
    Ok(NodeSchema::new(NodeKind::new(FLYWHEEL_LANDING_RECEIPT_TAG)?).with_required_fields([
        "schema_version",
        "task_id",
        "submitted_change",
        "verified",
        "verified_by",
        "verified_at_ms",
    ]))
}

/// Out-of-band submission verification receipt persisted at [`landing_receipt_node_id`] and
/// checked in `O(1)` by `LandingGate` when `pure_store` is enabled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LandingVerificationReceipt {
    pub schema_version: u32,
    pub task_id: String,
    pub submitted_change: String,
    pub verified: bool,
    pub verified_by: String,
    pub verified_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl LandingVerificationReceipt {
    /// Constructs a canonical `schema_version = 1` verified receipt.
    pub fn verified(
        task_id: impl Into<String>,
        submitted_change: impl Into<String>,
        verified_by: impl Into<String>,
        verified_at_ms: i64,
    ) -> Result<Self, String> {
        let raw_task = task_id.into();
        let raw_change = submitted_change.into();
        let receipt = Self {
            schema_version: LANDING_RECEIPT_SCHEMA_VERSION,
            task_id: sanitize_slug("task_id", &raw_task)?.to_string(),
            submitted_change: sanitize_submitted_slug(&raw_change)?,
            verified: true,
            verified_by: verified_by.into().trim().to_string(),
            verified_at_ms,
            verifier: None,
            detail: None,
        };
        receipt.validate()?;
        Ok(receipt)
    }

    /// Validates receipt fields and returns its canonical `(task_id, submitted_change, node_id)`.
    pub fn validate(&self) -> Result<(String, String, String), String> {
        if self.schema_version != LANDING_RECEIPT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported landing receipt schema_version {} (expected {LANDING_RECEIPT_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        let clean_task = sanitize_slug("task_id", &self.task_id)?.to_string();
        let clean_change = sanitize_submitted_slug(&self.submitted_change)?;
        let by = self.verified_by.trim();
        if !is_human_principal(by) && !is_agent_principal(by) {
            return Err(format!(
                "invalid landing receipt verified_by '{by}': expected canonical human:<id> or agent:<id>"
            ));
        }
        if self.verified_at_ms <= 0 {
            return Err(format!(
                "invalid landing receipt verified_at_ms {}: must be positive",
                self.verified_at_ms
            ));
        }
        let node_id = landing_receipt_node_id(&clean_task, &clean_change)?;
        Ok((clean_task, clean_change, node_id))
    }
}

/// Builds a validated [`CommitOp::PutNode`] for `receipt` (pass `OMITTED_ACTOR` or the existing
/// owner when updating an existing receipt so `ProtectedWrites` preserves `node.owner`).
pub fn build_landing_receipt_put_op(
    receipt: &LandingVerificationReceipt,
    owner: &str,
) -> Result<CommitOp, String> {
    let (_, _, node_id) = receipt.validate()?;
    let body = serde_json::to_value(receipt)
        .map_err(|e| format!("encode landing receipt '{node_id}': {e}"))?;
    Ok(CommitOp::PutNode {
        id: Some(node_id),
        tags: vec![FLYWHEEL_LANDING_RECEIPT_TAG.to_string()],
        owner: owner.to_string(),
        body,
    })
}

pub(crate) fn has_landing_receipt_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| {
        let clean = normalize_tag(t).unwrap_or_else(|_| t.trim().to_ascii_lowercase());
        clean == FLYWHEEL_LANDING_RECEIPT_TAG || clean == "kind:flywheel_landing_receipt"
    })
}

pub(crate) fn is_landing_receipt_id(id: &str) -> bool {
    id.trim().starts_with(FLYWHEEL_LANDING_RECEIPT_PREFIX)
}

fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn deny_perm(msg: impl Into<String>) -> CommitError {
    CommitError::PermissionDenied(format!("permission denied: {}", msg.into()))
}

pub(crate) async fn read_live_node(
    state: &Option<StateFn>,
    id: &str,
) -> Result<Option<Node>, CommitError> {
    let clean = id.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    let Some(sf) = state.as_ref() else {
        return Err(CommitError::Backend(format!(
            "cannot inspect node '{clean}' without state reader"
        )));
    };
    let Some(val) = sf(format!("node:{clean}"))
        .await
        .map_err(CommitError::Backend)?
    else {
        return Ok(None);
    };
    let node: Node = serde_json::from_value(val)
        .map_err(|e| CommitError::Backend(format!("invalid node '{clean}': {e}")))?;
    Ok((!node.deleted).then_some(node))
}

pub(crate) fn node_has_any_tag(node: &Node, wanted: &[&str]) -> bool {
    node.tags.iter().any(|t| {
        let clean = t.trim();
        wanted.iter().any(|w| clean.eq_ignore_ascii_case(w))
    })
}

pub(crate) fn node_is_revoked(node: &Node) -> bool {
    node_has_any_tag(node, REVOKED_PRINCIPAL_TAGS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberTier {
    Owner,
    Admin,
    Member,
    GuestOrInactive,
}

fn parse_member_tier(row: &Value, principal: &str) -> Result<MemberTier, CommitError> {
    let status = row
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| CommitError::Backend(format!("invalid store_members status for '{principal}'")))?;
    let role = row
        .get("role")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| CommitError::Backend(format!("invalid store_members role for '{principal}'")))?;
    match status.as_str() {
        "active" => {}
        "suspended" | "revoked" => return Ok(MemberTier::GuestOrInactive),
        other => {
            return Err(CommitError::Backend(format!(
                "invalid store_members status '{other}' for '{principal}'"
            )));
        }
    }
    match role.as_str() {
        "owner" => Ok(MemberTier::Owner),
        "admin" => Ok(MemberTier::Admin),
        "member" => Ok(MemberTier::Member),
        "guest" => Ok(MemberTier::GuestOrInactive),
        other => Err(CommitError::Backend(format!(
            "invalid store_members role '{other}' for '{principal}'"
        ))),
    }
}

/// Bounded `O(1)` lookup on `store_members` (`?pk=<principal>`, then `?limit=1` on miss).
/// Returns `Ok(None)` when absent/empty, or `Ok(Some(Option<MemberTier>))` when populated.
async fn lookup_member_tier_if_populated(
    state: &Option<StateFn>,
    principal: &str,
) -> Result<Option<Option<MemberTier>>, CommitError> {
    let Some(sf) = state.as_ref() else {
        return Ok(None);
    };
    let clean = principal.trim();
    if !clean.is_empty() {
        let key = format!("table:{STORE_MEMBERS_TABLE}?pk={}", encode_query_component(clean));
        match sf(key).await.map_err(CommitError::Backend)? {
            None => {}
            Some(row @ Value::Object(_)) => {
                return Ok(Some(Some(parse_member_tier(&row, clean)?)));
            }
            Some(_) => {
                return Err(CommitError::Backend(format!(
                    "invalid store_members point-lookup payload for '{clean}'"
                )));
            }
        }
    }
    match sf(format!("table:{STORE_MEMBERS_TABLE}?limit=1"))
        .await
        .map_err(CommitError::Backend)?
    {
        None => Ok(None),
        Some(Value::Array(rows)) if rows.is_empty() => Ok(None),
        Some(Value::Array(_)) => Ok(Some(None)),
        Some(_) => Err(CommitError::Backend(
            "invalid store_members state payload".into(),
        )),
    }
}

fn same_human_principal(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

pub(crate) fn is_untrusted_ctx(ctx: &CommitValidateContext) -> bool {
    ctx.auth.provenance == Some(CommitProvenance::UntrustedData)
        || ctx.meta.provenance == Some(CommitProvenance::UntrustedData)
}

/// Authorizes an active `human:*` caller as Store `Owner` or `Admin` in `MultiUser` mode, or as
/// the configured owner (any active `human:*` when `single_user_owner` is `None`) in `SingleUser`.
///
/// Returns [`CommitError::PermissionDenied`] on strict-first `(multi_user = true, privilege = None)`
/// so `ProtectedWrites` retries once with resolved `(multi_user, privilege)`.
pub(crate) async fn authorize_owner_or_admin_human(
    ctx: &CommitValidateContext,
    single_user_owner: Option<&str>,
    state: &Option<StateFn>,
    action: &str,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    if !is_human_principal(caller) {
        return Err(deny_perm(format!(
            "principal '{caller}' cannot {action} (human principal required)"
        )));
    }
    if is_untrusted_ctx(ctx) {
        return Err(deny_perm(format!(
            "principal '{caller}' cannot {action} with untrusted_data provenance"
        )));
    }
    let is_request = ctx.auth.provenance == Some(CommitProvenance::Request)
        || ctx.meta.provenance == Some(CommitProvenance::Request);
    let direct_init = ctx
        .meta
        .initiating_principal
        .as_deref()
        .is_none_or(|i| same_human_principal(i, caller))
        && ctx
            .auth
            .initiating_principal
            .as_deref()
            .is_none_or(|i| same_human_principal(i, caller));

    let caller_node = if state.is_some() {
        read_live_node(state, caller).await?
    } else {
        None
    };
    if caller_node.as_ref().is_some_and(node_is_revoked) {
        return Err(deny_perm(format!(
            "principal '{caller}' is suspended or revoked"
        )));
    }

    let member_entry = lookup_member_tier_if_populated(state, caller).await?;
    let multi_user = ctx.auth.multi_user
        || member_entry.is_some()
        || (state.is_some()
            && is_multi_user_state(state)
                .await
                .map_err(CommitError::Backend)?);

    if multi_user {
        if caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(deny_perm(format!(
                "principal '{caller}' cannot {action} on multi-user store"
            )));
        }
        let clamped_none = ctx.meta.caller_privilege == Some(CommitPrivilege::None)
            && !(is_request && ctx.auth.privilege >= CommitPrivilege::Admin);
        if let Some(entry) = member_entry {
            let allowed = match entry {
                Some(MemberTier::Owner) => {
                    !is_request
                        && direct_init
                        && ctx
                            .meta
                            .caller_privilege
                            .is_none_or(|cp| cp >= CommitPrivilege::Admin)
                }
                Some(MemberTier::Admin) => direct_init && !clamped_none,
                _ => false,
            };
            if allowed {
                return Ok(());
            }
            return Err(deny_perm(format!(
                "principal '{caller}' requires owner or admin role to {action}"
            )));
        }

        if ctx.auth.privilege == CommitPrivilege::Owner && !is_request && direct_init {
            return Ok(());
        }
        if ctx.auth.privilege == CommitPrivilege::Admin && direct_init {
            return Ok(());
        }
        // Standalone callers without pre-resolved CommitCallerAuth (e.g. OOP LandingGate) rely on
        // active role:owner/role:admin tags when store_members is empty and caller is not clamped.
        if ctx.auth.provenance.is_none() && ctx.meta.caller_privilege.is_none() {
            if let Some(ref node) = caller_node {
                if (node.has_tag("role:owner") && !is_request && direct_init)
                    || (node.has_tag("role:admin") && direct_init)
                {
                    return Ok(());
                }
            }
        }
        return Err(deny_perm(format!(
            "principal '{caller}' requires owner or admin role to {action}"
        )));
    }

    if let Some(owner) = single_user_owner.map(str::trim).filter(|s| !s.is_empty()) {
        if !caller.eq_ignore_ascii_case(owner) {
            return Err(deny_perm(format!(
                "principal '{caller}' requires configured owner '{owner}' to {action}"
            )));
        }
    }
    Ok(())
}

async fn matches_configured_receipt_writer(
    principal: &str,
    writers: &[String],
    state: &Option<StateFn>,
    multi_user_hint: bool,
) -> Result<bool, CommitError> {
    let clean = principal.trim();
    if writers.is_empty()
        || is_store_principal(clean)
        || (!is_agent_principal(clean) && !is_human_principal(clean))
    {
        return Ok(false);
    }
    let exact_match = writers.iter().any(|w| {
        let wt = w.trim();
        !wt.starts_with("role:") && wt.eq_ignore_ascii_case(clean)
    });
    let wanted_roles: Vec<String> = writers
        .iter()
        .map(|w| w.trim())
        .filter(|w| w.starts_with("role:"))
        .map(str::to_ascii_lowercase)
        .collect();
    if !exact_match && wanted_roles.is_empty() {
        return Ok(false);
    }
    let pnode = if state.is_some() {
        read_live_node(state, clean).await?
    } else {
        None
    };
    if pnode.as_ref().is_some_and(node_is_revoked) {
        return Ok(false);
    }
    if !exact_match {
        let Some(ref node) = pnode else {
            return Ok(false);
        };
        if !wanted_roles.iter().any(|r| node.has_tag(r)) {
            return Ok(false);
        }
    }
    let human_to_check = if is_human_principal(clean) {
        Some(clean.to_string())
    } else {
        owned_agent_namespace_owner(clean)
    };
    if let Some(human) = human_to_check {
        if !human.eq_ignore_ascii_case(clean)
            && state.is_some()
            && read_live_node(state, &human)
                .await?
                .as_ref()
                .is_some_and(node_is_revoked)
        {
            return Ok(false);
        }
        if let Some(entry) = lookup_member_tier_if_populated(state, &human).await? {
            if human.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
                return Ok(false);
            }
            if !matches!(
                entry,
                Some(MemberTier::Owner | MemberTier::Admin | MemberTier::Member)
            ) {
                return Ok(false);
            }
        } else if human.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            && (multi_user_hint
                || (state.is_some()
                    && is_multi_user_state(state)
                        .await
                        .map_err(CommitError::Backend)?))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn authorize_receipt_writer(
    ctx: &CommitValidateContext,
    writers: &[String],
    single_user_owner: Option<&str>,
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    if is_untrusted_ctx(ctx) {
        return Err(deny_perm(format!(
            "principal '{caller}' cannot write landing receipt with untrusted_data provenance"
        )));
    }
    if is_human_principal(caller) {
        match authorize_owner_or_admin_human(
            ctx,
            single_user_owner,
            state,
            "write landing verification receipt",
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(CommitError::PermissionDenied(_)) => {}
            Err(other) => return Err(other),
        }
    }
    if matches_configured_receipt_writer(caller, writers, state, ctx.auth.multi_user).await? {
        return Ok(());
    }
    Err(deny_perm(format!(
        "principal '{caller}' is not authorized to mutate '{FLYWHEEL_LANDING_RECEIPT_TAG}' nodes (requires configured landing.receipt_writers, Owner, or Admin)"
    )))
}

async fn is_trusted_persisted_receipt_author(
    principal: &str,
    config: &FlywheelConfig,
    sf: &StateFn,
) -> Result<bool, String> {
    let clean = principal.trim();
    let state = Some(sf.clone());
    if is_human_principal(clean) {
        let ctx = CommitValidateContext {
            caller: Caller::raw(clean.to_string()),
            ..Default::default()
        };
        match authorize_owner_or_admin_human(
            &ctx,
            None,
            &state,
            "attest landing verification receipt",
        )
        .await
        {
            Ok(()) => return Ok(true),
            Err(CommitError::PermissionDenied(_)) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    matches_configured_receipt_writer(clean, &config.landing.receipt_writers, &state, false)
        .await
        .map_err(|e| e.to_string())
}

/// Composable, idempotent [`CommitValidator`] restricting [`FLYWHEEL_LANDING_RECEIPT_TAG`] writes
/// to configured `landing.receipt_writers` principals/roles or Store `Owner`/`Admin`, and enforcing
/// canonical receipt ID, schema, and `verified_by == caller`.
#[derive(Clone, Debug, Default)]
pub struct LandingReceiptValidator {
    receipt_writers: Vec<String>,
    single_user_owner: Option<String>,
}

impl LandingReceiptValidator {
    pub fn new(receipt_writers: Vec<String>) -> Result<Self, String> {
        validate_receipt_writers(&receipt_writers)?;
        Ok(Self {
            receipt_writers,
            single_user_owner: None,
        })
    }

    pub fn from_config(config: &FlywheelConfig) -> Self {
        Self {
            receipt_writers: config.landing.receipt_writers.clone(),
            single_user_owner: None,
        }
    }

    pub fn with_single_user_owner(mut self, owner: Option<String>) -> Self {
        self.single_user_owner = owner
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    pub fn receipt_writers(&self) -> &[String] {
        &self.receipt_writers
    }
}

impl CommitValidator for LandingReceiptValidator {
    fn name(&self) -> &str {
        LANDING_RECEIPT_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        _preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(validate_landing_receipt_ops(
            ctx,
            &self.receipt_writers,
            self.single_user_owner.as_deref(),
            ops,
            state,
        ))
    }
}

struct StagedReceipt {
    was_receipt: bool,
    body_changed: bool,
    deleted: bool,
    tags: Vec<String>,
    body: Value,
}

/// Validates every [`FLYWHEEL_LANDING_RECEIPT_TAG`] mutation inside `ops`.
pub(crate) async fn validate_landing_receipt_ops(
    ctx: &CommitValidateContext,
    writers: &[String],
    single_user_owner: Option<&str>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let mut candidate_ids = BTreeSet::new();
    let mut explicit_ids = BTreeSet::new();
    let mut anon_receipt = false;
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, .. } => {
                let tagged = has_landing_receipt_tag(tags);
                match id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(nid) => {
                        if tagged || is_landing_receipt_id(nid) {
                            explicit_ids.insert(nid.to_string());
                            candidate_ids.insert(nid.to_string());
                        } else if !nid.starts_with("state:") {
                            candidate_ids.insert(nid.to_string());
                        }
                    }
                    None if tagged => anon_receipt = true,
                    None => {}
                }
            }
            CommitOp::PatchNode { id, .. } | CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                if is_landing_receipt_id(nid) {
                    explicit_ids.insert(nid.to_string());
                    candidate_ids.insert(nid.to_string());
                } else if !nid.is_empty() && !nid.starts_with("state:") {
                    candidate_ids.insert(nid.to_string());
                }
            }
            CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                let nid = id.trim();
                if !nid.is_empty() && (is_landing_receipt_id(nid) || has_landing_receipt_tag(tags)) {
                    explicit_ids.insert(nid.to_string());
                    candidate_ids.insert(nid.to_string());
                }
            }
            _ => {}
        }
    }
    if anon_receipt {
        authorize_receipt_writer(ctx, writers, single_user_owner, state).await?;
        return Err(CommitError::Validation(format!(
            "'{FLYWHEEL_LANDING_RECEIPT_TAG}' node requires an explicit canonical node id"
        )));
    }
    if candidate_ids.is_empty() {
        return Ok(());
    }

    let mut staged: BTreeMap<String, StagedReceipt> = BTreeMap::new();
    for nid in candidate_ids {
        let is_explicit = explicit_ids.contains(&nid);
        if !is_explicit && state.is_none() {
            continue;
        }
        let prev = if state.is_some() {
            read_live_node(state, &nid).await?
        } else {
            None
        };
        let prev_is_receipt = prev
            .as_ref()
            .is_some_and(|n| is_landing_receipt_id(&n.id) || has_landing_receipt_tag(&n.tags));
        if !is_explicit && !prev_is_receipt {
            continue;
        }
        staged.insert(
            nid,
            match prev {
                Some(n) => StagedReceipt {
                    was_receipt: prev_is_receipt,
                    body_changed: false,
                    deleted: false,
                    tags: n.tags,
                    body: n.body,
                },
                None => StagedReceipt {
                    was_receipt: false,
                    body_changed: true,
                    deleted: false,
                    tags: Vec::new(),
                    body: Value::Object(Default::default()),
                },
            },
        );
    }
    if staged.is_empty() {
        return Ok(());
    }

    authorize_receipt_writer(ctx, writers, single_user_owner, state).await?;
    let caller = ctx.caller.principal.trim();

    for op in ops {
        match op {
            CommitOp::PutNode { id: Some(id), tags, body, .. } => {
                let Some(entry) = staged.get_mut(id.trim()) else {
                    continue;
                };
                if entry.deleted {
                    entry.tags.clear();
                }
                let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                if !norm.is_empty() {
                    entry.tags = norm;
                }
                if &entry.body != body || !entry.was_receipt || entry.deleted {
                    entry.body_changed = true;
                }
                entry.body = body.clone();
                entry.deleted = false;
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let Some(entry) = staged.get_mut(id.trim()) else {
                    continue;
                };
                if entry.deleted {
                    entry.deleted = false;
                    entry.tags.clear();
                    entry.body = Value::Object(Default::default());
                    entry.body_changed = true;
                }
                let before = entry.body.clone();
                apply_json_merge_patch(&mut entry.body, patch).map_err(CommitError::Validation)?;
                if entry.body != before {
                    entry.body_changed = true;
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                if let Some(entry) = staged.get_mut(id.trim()) {
                    entry.deleted = true;
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                let Some(entry) = staged.get_mut(id.trim()) else {
                    continue;
                };
                let mut merged = entry.tags.clone();
                merged.extend(tags.iter().cloned());
                entry.tags = normalize_tags(&merged).map_err(CommitError::Validation)?;
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let Some(entry) = staged.get_mut(id.trim()) else {
                    continue;
                };
                let drop_set = normalize_tags(tags).map_err(CommitError::Validation)?;
                entry.tags.retain(|t| !drop_set.contains(t));
            }
            _ => {}
        }
    }

    for (nid, entry) in &staged {
        if entry.deleted {
            continue;
        }
        if !entry.tags.iter().any(|t| t == FLYWHEEL_LANDING_RECEIPT_TAG) {
            let reason = if entry.was_receipt {
                "cannot strip canonical tag from"
            } else {
                "missing canonical tag on"
            };
            return Err(CommitError::Validation(format!(
                "{reason} landing receipt '{nid}' (expected '{FLYWHEEL_LANDING_RECEIPT_TAG}')"
            )));
        }
        let receipt: LandingVerificationReceipt = serde_json::from_value(entry.body.clone())
            .map_err(|e| {
                CommitError::Validation(format!("invalid landing receipt '{nid}': {e}"))
            })?;
        let (_, _, expected_id) = receipt.validate().map_err(CommitError::Validation)?;
        if nid != &expected_id {
            return Err(CommitError::Validation(format!(
                "landing receipt id '{nid}' does not match canonical id '{expected_id}'"
            )));
        }
        if entry.body_changed && receipt.verified_by.trim() != caller {
            return Err(deny_perm(format!(
                "landing receipt '{nid}' verified_by '{}' must match caller '{caller}'",
                receipt.verified_by.trim()
            )));
        }
    }
    Ok(())
}

/// Adapter invoked by `LandingGate` so standalone OOP `impromptu-flywheel` also rejects forged
/// landing-receipt mutations even before `LandingReceiptValidator` is attached to `ProtectedWrites`.
pub(crate) async fn validate_landing_receipt_ops_from_before(
    config: &FlywheelConfig,
    caller: &str,
    meta: &Value,
    ops: &[CommitOp],
    sf: &StateFn,
) -> Result<(), String> {
    let provenance = match meta.get("provenance") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData))
        }
        Some(_) => Some(CommitProvenance::UntrustedData),
    };
    let initiating_principal = match meta.get("initiating_principal") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.trim().to_string()),
        Some(_) => Some(String::new()),
    };
    let caller_privilege = match meta.get("caller_privilege") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(CommitPrivilege::parse(s).unwrap_or(CommitPrivilege::None))
        }
        Some(_) => Some(CommitPrivilege::None),
    };
    let auth = match meta.get("multi_user") {
        Some(Value::Bool(mu)) => CommitCallerAuth {
            multi_user: *mu,
            privilege: caller_privilege.unwrap_or(CommitPrivilege::None),
            provenance,
            initiating_principal: initiating_principal.clone(),
        },
        _ => CommitCallerAuth::default(),
    };
    let ctx = CommitValidateContext {
        caller: Caller::raw(caller.trim().to_string()),
        auth,
        meta: CommitMeta {
            provenance,
            initiating_principal,
            caller_privilege,
            ..Default::default()
        },
        ..Default::default()
    };
    let state = Some(sf.clone());
    validate_landing_receipt_ops(&ctx, &config.landing.receipt_writers, None, ops, &state)
        .await
        .map_err(|e| e.to_string())
}

/// Returns `true` when `pure_store` mode requires an `O(1)` [`LandingVerificationReceipt`] before
/// closing a task with a `submitted_change` as `status:done`.
pub(crate) fn requires_landing_receipt(config: &FlywheelConfig) -> bool {
    config.pure_store
        && (config.landing.verify_submitted_cmd.is_some()
            || !config.landing.receipt_writers.is_empty())
}

/// Validates a persisted (or in-batch) [`LandingVerificationReceipt`] in `O(1)` via `StateFn`
/// without spawning any subprocess or touching the filesystem.
pub async fn check_landing_receipt_state(
    config: &FlywheelConfig,
    task_id: &str,
    submitted_change: &str,
    sf: &StateFn,
) -> Result<LandingVerificationReceipt, String> {
    let clean_task = sanitize_slug("task_id", task_id)?;
    let clean_change = sanitize_submitted_slug(submitted_change)?;
    let node_id = landing_receipt_node_id(clean_task, &clean_change)?;
    let raw = sf(format!("node:{node_id}")).await?;
    let Some(val) = raw else {
        return Err(format!(
            "cannot close '{task_id}' as status:done: missing landing verification receipt '{node_id}' for submitted_cl '{clean_change}' (pure_store mode forbids spawning verify_submitted_cmd)"
        ));
    };
    let node: Node = serde_json::from_value(val).map_err(|e| {
        format!(
            "cannot close '{task_id}' as status:done: invalid landing verification receipt node '{node_id}': {e}"
        )
    })?;
    if node.deleted || !node.has_tag(FLYWHEEL_LANDING_RECEIPT_TAG) {
        return Err(format!(
            "cannot close '{task_id}' as status:done: missing landing verification receipt '{node_id}' for submitted_cl '{clean_change}'"
        ));
    }
    let receipt: LandingVerificationReceipt = serde_json::from_value(node.body).map_err(|e| {
        format!(
            "cannot close '{task_id}' as status:done: corrupt landing verification receipt '{node_id}': {e}"
        )
    })?;
    let (rec_task, rec_change, expected_id) = receipt.validate().map_err(|e| {
        format!("cannot close '{task_id}' as status:done: invalid landing receipt '{node_id}': {e}")
    })?;
    if expected_id != node_id || rec_task != clean_task || rec_change != clean_change {
        return Err(format!(
            "cannot close '{task_id}' as status:done: landing receipt '{node_id}' targets '{rec_task}'/'{rec_change}', expected '{clean_task}'/'{clean_change}'"
        ));
    }
    if !receipt.verified {
        return Err(format!(
            "cannot close '{task_id}' as status:done: landing receipt '{node_id}' is not verified"
        ));
    }
    if !is_trusted_persisted_receipt_author(&node.owner, config, sf).await? {
        return Err(format!(
            "cannot close '{task_id}' as status:done: landing receipt '{node_id}' owner '{}' is not an authorized receipt writer",
            node.owner.trim()
        ));
    }
    if !receipt.verified_by.trim().eq_ignore_ascii_case(node.owner.trim())
        && !is_trusted_persisted_receipt_author(&receipt.verified_by, config, sf).await?
    {
        return Err(format!(
            "cannot close '{task_id}' as status:done: landing receipt '{node_id}' verified_by '{}' is not an authorized receipt writer",
            receipt.verified_by.trim()
        ));
    }
    Ok(receipt)
}

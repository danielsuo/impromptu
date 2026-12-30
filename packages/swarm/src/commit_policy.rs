//! Composable `CommitNormalizer` and `CommitValidator` adapters for `packages/swarm`
//! (reactions, monotonic read markers, waiting/attention provenance and multi-user inbox
//! retargeting, message-view tags, plus bundle registration with `brief_policy`),
//! along with bounded `StateFn` table point-lookup and `store_members` provenance helpers.
//!
//! Adds zero extra `store.commit.before` hooks and performs zero DDL.

use crate::brief_policy::brief_overlay_commit_validator;
use crate::conversation;
use crate::reactions::{self, ReactionAuth};
use crate::read_markers;
use crate::waiting::{
    caller_matches_wait_target_async, can_caller_remove_attention_tag_with_prefixes,
    check_non_privileged_waiting_node_class, is_attention_tag, is_human_wait_tag, is_waiting_tag,
    node_should_clear_waits, non_empty_str, tag_enters_attention_namespace,
    tag_enters_waiting_namespace, validate_waiting_before_commit_async, wait_tag_to_actor_handle,
    wait_target_for_actor, WaitTargetKind,
};
use impromptu_core::{state_get_typed, StateFn};
use impromptu_core::state::{
    canonical_caller_principal, has_create_if_absent_node_pre, validate_multi_user_principal,
    ColSpec, ColType, CommitPrivilege, CommitProvenance, StoreRead, StoreReadResult, TableSpec,
    DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_core::state::is_multi_user_state;
use impromptu_core::state::{
    apply_json_merge_patch, is_human_principal, is_store_principal, normalize_tag, CommitError,
    CommitOp, Node, NodeTagEntry, Precondition, SqlVal, StoreEvent, TableQuery,
};
use impromptu_core::state::{
    CommitNormalizeContext, CommitNormalizer, CommitValidateContext, CommitValidator, PipelineFut,
    StoreBackend, StoreBackendExt, PERMISSION_DENIED_PREFIX,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

/// Declared `state_reads` glob covering bounded `store_members` lookups.
pub(crate) const STATE_STORE_MEMBERS_GLOB: &str = "table:store_members?*";

const TABLE_STORE_MEMBERS: &str = "store_members";
const INBOX_TAG: &str = "inbox";
const GUARDED_INBOX_KINDS: &[&str] = &[
    "input_request",
    "decision_request",
    "decision",
    "tool_access_request",
    "elevation_request",
];
const REVOKED_OWNER_TAGS: &[&str] = &[
    "disabled",
    "status:suspended",
    "role:revoked",
    "rbac:denied",
];

/// Stable [`CommitNormalizer`] registration name for [`ReactionNormalizer`].
pub const REACTION_NORMALIZER_NAME: &str = "swarm.reactions";
/// Stable [`CommitValidator`] registration name for [`ReactionValidator`].
pub const REACTION_VALIDATOR_NAME: &str = "swarm.reactions";
/// Stable [`CommitNormalizer`] registration name for [`ReadMarkerNormalizer`].
pub const READ_MARKER_NORMALIZER_NAME: &str = "swarm.read_markers";
/// Stable [`CommitValidator`] registration name for [`ReadMarkerValidator`].
pub const READ_MARKER_VALIDATOR_NAME: &str = "swarm.read_markers";
/// Stable [`CommitValidator`] registration name for [`WaitingValidator`].
pub const WAITING_VALIDATOR_NAME: &str = "swarm.waiting";
/// Stable [`CommitValidator`] registration name for [`MessageViewValidator`].
pub const MESSAGE_VIEW_VALIDATOR_NAME: &str = "swarm.message_view";

fn deny_waiting(msg: impl Into<String>) -> CommitError {
    CommitError::PermissionDenied(format!(
        "{PERMISSION_DENIED_PREFIX}waiting_policy: {}",
        msg.into()
    ))
}

fn percent_encode_query_value(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Executes a bounded `table:<table>?pk=<val>` `StateFn` point lookup (never combining `pk` and
/// `limit`) so `BeforeStateRecorder` records `Precondition::TableVersion` without full scans.
pub(crate) async fn read_table_row_by_pk(
    sf: &StateFn,
    table: &str,
    pk: &str,
) -> Result<Option<Map<String, Value>>, CommitError> {
    let key = format!("table:{table}?pk={}", percent_encode_query_value(pk));
    match sf(key).await.map_err(CommitError::Backend)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(CommitError::Backend(format!(
            "invalid table:{table}?pk state payload (expected flat JSON object)"
        ))),
    }
}

pub(crate) async fn store_members_populated_state(sf: &StateFn) -> Result<bool, CommitError> {
    match sf(format!("table:{TABLE_STORE_MEMBERS}?limit=1"))
        .await
        .map_err(CommitError::Backend)?
    {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Array(rows)) => Ok(!rows.is_empty()),
        Some(_) => Err(CommitError::Backend(
            "invalid store_members state payload".into(),
        )),
    }
}

/// Fail-closed `MultiUser` check over `StateFn`, consulting `store:meta` via
/// [`is_multi_user_state`] and `table:store_members?limit=1`.
pub(crate) async fn is_effective_multi_user_state(
    state: &Option<StateFn>,
) -> Result<bool, CommitError> {
    let Some(sf) = state.as_ref() else {
        return Err(CommitError::Backend(
            "missing state reader for multi-user tenancy check".into(),
        ));
    };
    if is_multi_user_state(state)
        .await
        .map_err(CommitError::Backend)?
    {
        return Ok(true);
    }
    store_members_populated_state(sf).await
}

fn parse_member_role_status(
    role: &str,
    status: &str,
) -> Result<(CommitPrivilege, CommitProvenance), String> {
    let tier = match role.trim().to_ascii_lowercase().as_str() {
        "owner" => (CommitPrivilege::Owner, CommitProvenance::Directive),
        "admin" => (CommitPrivilege::Admin, CommitProvenance::Request),
        "member" => (CommitPrivilege::None, CommitProvenance::Request),
        "guest" => (CommitPrivilege::None, CommitProvenance::UntrustedData),
        other => return Err(format!("invalid store_members role '{other}'")),
    };
    match status.trim().to_ascii_lowercase().as_str() {
        "active" => Ok(tier),
        "suspended" | "revoked" => Ok((CommitPrivilege::None, CommitProvenance::UntrustedData)),
        other => Err(format!("invalid store_members status '{other}'")),
    }
}

/// Returns `true` when `node` is non-deleted and carries any baseline revocation tag
/// (trimmed, ASCII case-insensitive).
pub(crate) fn node_is_revoked(node: &Node) -> bool {
    !node.deleted
        && node.tags.iter().any(|tag| {
            let t = tag.trim();
            REVOKED_OWNER_TAGS
                .iter()
                .any(|rev| t.eq_ignore_ascii_case(rev))
        })
}

fn node_is_active_owner(node: &Node) -> bool {
    !node.deleted && node.has_tag("role:owner") && !node_is_revoked(node)
}

fn read_node_in_store(store: &dyn StoreBackend, id: &str) -> Result<Option<Node>, String> {
    match store.read(StoreRead::Node { id: id.to_string() })? {
        StoreReadResult::Node(node) => Ok(node),
        other => Err(format!("unexpected node read result for '{id}': {other:?}")),
    }
}

fn store_members_read_spec() -> TableSpec {
    TableSpec {
        name: TABLE_STORE_MEMBERS.into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn store_members_populated_in_store(store: &dyn StoreBackend) -> Result<bool, String> {
    let req = StoreRead::TableQuery {
        table: TABLE_STORE_MEMBERS.into(),
        query: TableQuery::new().limit(1),
    };
    match store
        .try_read_table_spec(&store_members_read_spec(), req)?
    {
        None => Ok(false),
        Some(StoreReadResult::TableRows(rows)) => Ok(!rows.is_empty()),
        Some(other) => Err(format!("unexpected store_members read result: {other:?}")),
    }
}

fn resolve_store_member_human_in_store(
    store: &dyn StoreBackend,
    actor: &str,
) -> Result<Option<(CommitPrivilege, CommitProvenance)>, String> {
    let h = actor.trim();
    if !is_human_principal(h) || h.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Ok(store_members_populated_in_store(store)?
            .then_some((CommitPrivilege::None, CommitProvenance::UntrustedData)));
    }
    let req = StoreRead::TableGet {
        table: TABLE_STORE_MEMBERS.into(),
        pk: SqlVal::Text(h.to_string()),
    };
    match store
        .try_read_table_spec(&store_members_read_spec(), req)?
    {
        None => Ok(None),
        Some(StoreReadResult::TableRow(Some(row))) => {
            let txt = |k: &str| match row.columns.get(k) {
                Some(SqlVal::Text(s)) => s.as_str(),
                _ => "",
            };
            let (priv_tier, prov) = parse_member_role_status(txt("role"), txt("status"))?;
            if prov != CommitProvenance::UntrustedData
                && read_node_in_store(store, h)?
                    .as_ref()
                    .is_some_and(node_is_revoked)
            {
                return Ok(Some((
                    CommitPrivilege::None,
                    CommitProvenance::UntrustedData,
                )));
            }
            Ok(Some((priv_tier, prov)))
        }
        Some(StoreReadResult::TableRow(None)) => Ok(store_members_populated_in_store(store)?
            .then_some((CommitPrivilege::None, CommitProvenance::UntrustedData))),
        Some(other) => Err(format!("unexpected store_members read result: {other:?}")),
    }
}

/// Resolves `(multi_user, privilege, provenance)` for a human caller from `store_members` (when
/// populated, lazily checking `node:<caller>` revocation on non-`UntrustedData` rows), otherwise
/// `store:meta` and `node:<caller>`, without running DDL.
pub(crate) fn resolve_human_auth_in_store(
    store: &dyn StoreBackend,
    caller: &str,
) -> Result<(bool, CommitPrivilege, Option<CommitProvenance>), String> {
    let c = caller.trim();
    if let Some((priv_tier, prov)) = resolve_store_member_human_in_store(store, c)? {
        return Ok((true, priv_tier, Some(prov)));
    }
    if !store.is_multi_user()? {
        return Ok((false, CommitPrivilege::Owner, None));
    }
    if c.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) || !is_human_principal(c) {
        return Ok((true, CommitPrivilege::None, None));
    }
    let priv_tier = if read_node_in_store(store, c)?
        .as_ref()
        .is_some_and(node_is_active_owner)
    {
        CommitPrivilege::Owner
    } else {
        CommitPrivilege::None
    };
    Ok((true, priv_tier, None))
}

pub(crate) async fn resolve_store_member_human_state(
    sf: &StateFn,
    actor: &str,
) -> Result<Option<(CommitPrivilege, CommitProvenance)>, CommitError> {
    let h = actor.trim();
    if !is_human_principal(h) || h.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Ok(store_members_populated_state(sf)
            .await?
            .then_some((CommitPrivilege::None, CommitProvenance::UntrustedData)));
    }
    match read_table_row_by_pk(sf, TABLE_STORE_MEMBERS, h).await? {
        Some(row) => {
            let role = row.get("role").and_then(Value::as_str).unwrap_or("");
            let status = row.get("status").and_then(Value::as_str).unwrap_or("");
            let (priv_tier, prov) =
                parse_member_role_status(role, status).map_err(CommitError::Backend)?;
            if prov != CommitProvenance::UntrustedData {
                let opt = Some(Arc::clone(sf));
                let node: Option<Node> = state_get_typed(&opt, &format!("node:{h}"))
                    .await
                    .map_err(CommitError::Backend)?;
                if node.as_ref().is_some_and(node_is_revoked) {
                    return Ok(Some((
                        CommitPrivilege::None,
                        CommitProvenance::UntrustedData,
                    )));
                }
            }
            Ok(Some((priv_tier, prov)))
        }
        None => Ok(store_members_populated_state(sf)
            .await?
            .then_some((CommitPrivilege::None, CommitProvenance::UntrustedData))),
    }
}

pub(crate) async fn resolve_caller_auth_state(
    sf: &StateFn,
    caller: &str,
) -> Result<(bool, CommitPrivilege), CommitError> {
    let c = caller.trim();
    let opt = Some(Arc::clone(sf));
    if !is_human_principal(c) {
        let mu = is_effective_multi_user_state(&opt).await?;
        return Ok((mu, CommitPrivilege::None));
    }
    if let Some((priv_tier, _)) = resolve_store_member_human_state(sf, c).await? {
        return Ok((true, priv_tier));
    }
    if !is_multi_user_state(&opt)
        .await
        .map_err(CommitError::Backend)?
    {
        return Ok((false, CommitPrivilege::Owner));
    }
    if c.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Ok((true, CommitPrivilege::None));
    }
    let node: Option<Node> = state_get_typed(&opt, &format!("node:{c}"))
        .await
        .map_err(CommitError::Backend)?;
    let priv_tier = if node.as_ref().is_some_and(node_is_active_owner) {
        CommitPrivilege::Owner
    } else {
        CommitPrivilege::None
    };
    Ok((true, priv_tier))
}

pub(crate) fn clamp_provenance(
    a: Option<CommitProvenance>,
    b: Option<CommitProvenance>,
) -> Option<CommitProvenance> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

pub(crate) fn parse_provenance_field(container: &Value) -> Option<CommitProvenance> {
    let raw = container.get("provenance")?;
    Some(
        raw.as_str()
            .and_then(CommitProvenance::parse)
            .unwrap_or(CommitProvenance::UntrustedData),
    )
}

/// Combines `event.meta["provenance"]` and persisted `ev.payload["provenance"]`, picking the
/// least-trusted value and mapping any present malformed value to `UntrustedData`.
pub(crate) fn effective_after_event_provenance(
    ev: &StoreEvent,
    meta: &Value,
) -> Option<CommitProvenance> {
    clamp_provenance(
        parse_provenance_field(meta),
        parse_provenance_field(&ev.payload),
    )
}

/// Returns `(trusted_to_clear_waits, store_members_populated)` for a human reply actor via
/// bounded `table:store_members?pk=<actor>` (plus a lazy `node:<actor>` revocation check on
/// non-`UntrustedData` rows, and `table:store_members?limit=1` on miss).
pub(crate) async fn check_human_reply_trust_state(
    sf: &StateFn,
    actor: &str,
) -> Result<(bool, bool), String> {
    match resolve_store_member_human_state(sf, actor)
        .await
        .map_err(|e| e.to_string())?
    {
        None => Ok((true, false)),
        Some((_, prov)) => Ok((prov != CommitProvenance::UntrustedData, true)),
    }
}

/// Synchronous counterpart of [`check_human_reply_trust_state`] for `Store`-backed wait clearing.
pub(crate) fn check_human_reply_trust_in_store(
    store: &dyn StoreBackend,
    actor: &str,
) -> Result<(bool, bool), String> {
    match resolve_store_member_human_in_store(store, actor)? {
        None => Ok((true, false)),
        Some((_, prov)) => Ok((prov != CommitProvenance::UntrustedData, true)),
    }
}

/// Returns `true` when `store.commit.before` `event.meta` forces `MultiUser` enforcement:
/// `false` for `null` or an object with missing/`false` `multi_user`, and `true` for `true`,
/// malformed `multi_user`, or any non-null non-object `meta`.
pub(crate) fn meta_forces_multi_user(meta: &Value) -> bool {
    match meta {
        Value::Null => false,
        Value::Object(map) => !matches!(map.get("multi_user"), None | Some(Value::Bool(false))),
        _ => true,
    }
}

/// Strict-first, fail-closed `ui_read_markers` check for `Swarm`'s `store.commit.before` hook.
pub(crate) async fn validate_read_marker_before_commit_strict_async(
    caller: &str,
    ops: &[CommitOp],
    meta: &Value,
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    match read_markers::validate_read_marker_before_commit_with_mode(caller, ops, true) {
        Ok(()) => Ok(()),
        Err(CommitError::PermissionDenied(msg)) => {
            if meta_forces_multi_user(meta) || is_effective_multi_user_state(state).await? {
                return Err(CommitError::PermissionDenied(msg));
            }
            read_markers::validate_read_marker_before_commit_with_mode(caller, ops, false)
        }
        Err(other) => Err(other),
    }
}

fn canonicalize_caller_for_mode(caller: &str, multi_user: bool) -> Result<String, CommitError> {
    if multi_user {
        validate_multi_user_principal("caller", caller)
    } else {
        canonical_caller_principal(caller).map_err(CommitError::PermissionDenied)
    }
}

// ---------------------------------------------------------------------------
// Reactions normalizer & validator
// ---------------------------------------------------------------------------

/// Composable [`CommitNormalizer`] for `message_reactions` and `reaction_catalog` ops using
/// bounded `table:<table>?pk=<val>` lookups (zero DDL, zero full-table scans).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReactionNormalizer;

impl ReactionNormalizer {
    async fn normalize_async(
        &self,
        ctx: &CommitNormalizeContext,
        state: &StateFn,
        ops: &mut [CommitOp],
    ) -> Result<(), CommitError> {
        if !reactions::ops_touch_reactions(ops) {
            return Ok(());
        }
        let eff_prov = clamp_provenance(
            ctx.caller_auth.as_ref().and_then(|a| a.provenance),
            ctx.meta.provenance,
        );
        let untrusted = eff_prov == Some(CommitProvenance::UntrustedData);
        let raw_caller = ctx.caller.principal.as_str();

        if let Some(ref a) = ctx.caller_auth {
            if a.multi_user {
                let caller_norm = canonicalize_caller_for_mode(raw_caller, true)?;
                let auth = ReactionAuth {
                    caller_norm: &caller_norm,
                    multi_user: true,
                    privilege: a.privilege,
                    untrusted,
                };
                return reactions::validate_and_normalize_reaction_ops_with_state(
                    auth,
                    ctx.server_now_ms,
                    state,
                    ops,
                )
                .await;
            }
        }

        // Strict-first so canonical self-owned local reactions perform zero tenancy reads.
        let mut candidate = ops.to_vec();
        let strict_res = match canonicalize_caller_for_mode(raw_caller, true) {
            Ok(caller_norm) => {
                let auth = ReactionAuth {
                    caller_norm: &caller_norm,
                    multi_user: true,
                    privilege: CommitPrivilege::None,
                    untrusted,
                };
                reactions::validate_and_normalize_reaction_ops_with_state(
                    auth,
                    ctx.server_now_ms,
                    state,
                    &mut candidate,
                )
                .await
            }
            Err(e) => Err(e),
        };
        match strict_res {
            Ok(()) => {
                ops.clone_from_slice(&candidate);
                Ok(())
            }
            Err(CommitError::PermissionDenied(msg)) => {
                let (mu, mut priv_tier) = resolve_caller_auth_state(state, raw_caller).await?;
                if mu {
                    if untrusted
                        || (priv_tier == CommitPrivilege::Owner
                            && eff_prov == Some(CommitProvenance::Request))
                    {
                        priv_tier = CommitPrivilege::None;
                    }
                    if let Some(cp) = ctx.meta.caller_privilege {
                        priv_tier = priv_tier.min(cp);
                    }
                }
                if mu && priv_tier == CommitPrivilege::None {
                    return Err(CommitError::PermissionDenied(msg));
                }
                let caller_norm = canonicalize_caller_for_mode(raw_caller, mu)?;
                let auth = ReactionAuth {
                    caller_norm: &caller_norm,
                    multi_user: mu,
                    privilege: priv_tier,
                    untrusted,
                };
                reactions::validate_and_normalize_reaction_ops_with_state(
                    auth,
                    ctx.server_now_ms,
                    state,
                    ops,
                )
                .await
            }
            Err(other) => Err(other),
        }
    }
}

impl CommitNormalizer for ReactionNormalizer {
    fn name(&self) -> &str {
        REACTION_NORMALIZER_NAME
    }

    fn normalize<'a>(
        &'a self,
        ctx: &'a CommitNormalizeContext,
        state: &'a StateFn,
        ops: &'a mut [CommitOp],
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.normalize_async(ctx, state, ops))
    }
}

/// Composable, idempotent [`CommitValidator`] for `message_reactions` and `reaction_catalog`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReactionValidator;

impl ReactionValidator {
    async fn validate_async(
        &self,
        ctx: &CommitValidateContext,
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        if !reactions::ops_touch_reactions(ops) {
            return Ok(());
        }
        let Some(sf) = state.as_ref() else {
            return Err(CommitError::Backend(
                "reaction_policy: missing state reader for commit validation".into(),
            ));
        };
        let untrusted = clamp_provenance(ctx.auth.provenance, ctx.meta.provenance)
            == Some(CommitProvenance::UntrustedData);
        let raw_caller = ctx.caller.principal.as_str();
        if ctx.auth.multi_user {
            let caller_norm = canonicalize_caller_for_mode(raw_caller, true)?;
            let auth = ReactionAuth {
                caller_norm: &caller_norm,
                multi_user: true,
                privilege: ctx.auth.privilege,
                untrusted,
            };
            return reactions::validate_reaction_ops_with_state(auth, sf, ops).await;
        }
        let strict_res = match canonicalize_caller_for_mode(raw_caller, true) {
            Ok(caller_norm) => {
                let auth = ReactionAuth {
                    caller_norm: &caller_norm,
                    multi_user: true,
                    privilege: CommitPrivilege::None,
                    untrusted,
                };
                reactions::validate_reaction_ops_with_state(auth, sf, ops).await
            }
            Err(e) => Err(e),
        };
        match strict_res {
            Ok(()) => Ok(()),
            Err(CommitError::PermissionDenied(msg)) => {
                if is_effective_multi_user_state(state).await? {
                    return Err(CommitError::PermissionDenied(msg));
                }
                let caller_norm = canonicalize_caller_for_mode(raw_caller, false)?;
                let auth = ReactionAuth {
                    caller_norm: &caller_norm,
                    multi_user: false,
                    privilege: ctx.auth.privilege,
                    untrusted,
                };
                reactions::validate_reaction_ops_with_state(auth, sf, ops).await
            }
            Err(other) => Err(other),
        }
    }
}

impl CommitValidator for ReactionValidator {
    fn name(&self) -> &str {
        REACTION_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        _preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.validate_async(ctx, ops, state))
    }
}

// ---------------------------------------------------------------------------
// Monotonic read-markers normalizer & validator
// ---------------------------------------------------------------------------

/// Composable [`CommitNormalizer`] canonicalizing and monotonically clamping `ui_read_markers`
/// `TablePut` ops via bounded `table:ui_read_markers?pk=<val>` lookups (preserving pre-clamp
/// `client_op_id` request hashes because `StoreHooks` runs normalizers after dedupe hashing).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadMarkerNormalizer;

impl ReadMarkerNormalizer {
    async fn normalize_async(
        &self,
        ctx: &CommitNormalizeContext,
        state: &StateFn,
        ops: &mut [CommitOp],
    ) -> Result<(), CommitError> {
        if !read_markers::ops_touch_read_markers(ops) {
            return Ok(());
        }
        let mut candidate = ops.to_vec();
        match read_markers::validate_and_normalize_read_marker_ops_with_mode(
            &ctx.caller,
            true,
            &mut candidate,
        ) {
            Ok(()) => ops.clone_from_slice(&candidate),
            Err(CommitError::PermissionDenied(msg)) => {
                let auth_mu = ctx.caller_auth.as_ref().is_some_and(|a| a.multi_user);
                let opt = Some(Arc::clone(state));
                if auth_mu || is_effective_multi_user_state(&opt).await? {
                    return Err(CommitError::PermissionDenied(msg));
                }
                read_markers::validate_and_normalize_read_marker_ops_with_mode(
                    &ctx.caller,
                    false,
                    ops,
                )?;
            }
            Err(other) => return Err(other),
        }
        read_markers::clamp_read_marker_ops_with_state(state, ops).await
    }
}

impl CommitNormalizer for ReadMarkerNormalizer {
    fn name(&self) -> &str {
        READ_MARKER_NORMALIZER_NAME
    }

    fn normalize<'a>(
        &'a self,
        ctx: &'a CommitNormalizeContext,
        state: &'a StateFn,
        ops: &'a mut [CommitOp],
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.normalize_async(ctx, state, ops))
    }
}

/// Composable, idempotent [`CommitValidator`] enforcing `ui_read_markers` ownership,
/// strict-first `MultiUser` mode, `silent = true`, and monotonic `last_read_seq`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadMarkerValidator;

impl ReadMarkerValidator {
    async fn validate_async(
        &self,
        ctx: &CommitValidateContext,
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        if !read_markers::ops_touch_read_markers(ops) {
            return Ok(());
        }
        let caller = ctx.caller.principal.as_str();
        match read_markers::validate_read_marker_before_commit_with_mode(caller, ops, true) {
            Ok(()) => {}
            Err(CommitError::PermissionDenied(msg)) => {
                if ctx.auth.multi_user || is_effective_multi_user_state(state).await? {
                    return Err(CommitError::PermissionDenied(msg));
                }
                read_markers::validate_read_marker_before_commit_with_mode(caller, ops, false)?;
            }
            Err(other) => return Err(other),
        }
        let Some(sf) = state.as_ref() else {
            return Err(CommitError::Backend(
                "read_marker_policy: missing state reader for commit validation".into(),
            ));
        };
        read_markers::verify_read_marker_monotonic_with_state(sf, ops).await
    }
}

impl CommitValidator for ReadMarkerValidator {
    fn name(&self) -> &str {
        READ_MARKER_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        _preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.validate_async(ctx, ops, state))
    }
}

// ---------------------------------------------------------------------------
// Waiting & attention validator (+ MultiUser inbox retargeting guard)
// ---------------------------------------------------------------------------

/// Returns `true` when `node` is an existing, non-terminal `inbox` node carrying a guarded
/// `inbox_kind` (with null/empty-skipping fallback to `kind`), even if co-tagged `knowledge`,
/// `goal`, or `task`.
pub(crate) fn is_guarded_pending_inbox_node(node: &Node) -> bool {
    if node.deleted
        || !node
            .tags
            .iter()
            .any(|t| normalize_tag(t).is_ok_and(|n| n == INBOX_TAG))
    {
        return false;
    }
    if node_should_clear_waits(&node.tags, &node.body) {
        return false;
    }
    let Some(kind) =
        non_empty_str(&node.body, "inbox_kind").or_else(|| non_empty_str(&node.body, "kind"))
    else {
        return false;
    };
    let low = kind.to_ascii_lowercase();
    GUARDED_INBOX_KINDS.contains(&low.as_str())
}

pub(crate) struct InboxWaitMutation<'a> {
    pub caller: &'a str,
    pub node_id: &'a str,
    pub multi_user: bool,
    pub privilege: CommitPrivilege,
    pub provenance: Option<CommitProvenance>,
    pub prev_waits: &'a BTreeSet<String>,
    pub added_waits: &'a BTreeSet<String>,
    pub removed_waits: &'a BTreeSet<String>,
    pub next_waits: &'a BTreeSet<String>,
    pub next_is_terminal: bool,
}

/// Blocks non-`Owner` (or `untrusted_data`/`Request`-provenance) human callers on `MultiUser`
/// stores from retargeting `waiting:*` tags on an existing pending guarded `inbox` node.
///
/// Permits a listed, non-untrusted target human to remove strictly their own
/// `waiting:human:<caller>` tag only when another `awaits`-bearing target remains or the node
/// transitions to terminal in the same batch.
pub(crate) fn check_human_inbox_waiting_mutation(m: InboxWaitMutation<'_>) -> Result<(), String> {
    if !m.multi_user {
        return Ok(());
    }
    if m.provenance == Some(CommitProvenance::UntrustedData) {
        return Err(format!(
            "untrusted caller '{}' cannot modify waiting tags on pending inbox request '{}'",
            m.caller, m.node_id
        ));
    }
    if m.privilege == CommitPrivilege::Owner && m.provenance != Some(CommitProvenance::Request) {
        return Ok(());
    }
    let self_tag = wait_target_for_actor(m.caller)
        .filter(|t| t.kind() == WaitTargetKind::Human)
        .map(|t| t.to_tag());
    if let Some(ref st) = self_tag {
        let only_self_removed = m.added_waits.is_empty()
            && m.prev_waits.contains(st)
            && m.removed_waits.len() == 1
            && m.removed_waits.contains(st)
            && !m.next_waits.contains(st);
        let other_target_remains = m
            .next_waits
            .iter()
            .any(|t| t != st && wait_tag_to_actor_handle(t).is_some());
        if only_self_removed && (other_target_remains || m.next_is_terminal) {
            return Ok(());
        }
    }
    Err(format!(
        "caller '{}' cannot retarget waiting tags on pending inbox request '{}' in multi-user mode (requires Store Owner)",
        m.caller, m.node_id
    ))
}

fn check_waiting_node_class(
    caller: &str,
    node_id: Option<&str>,
    owner: &str,
    tags: &[String],
    allow_inbox_attn: bool,
) -> Result<(), CommitError> {
    if allow_inbox_attn {
        // Still enforce foreign-actor, protected-node, and non-collaborative store-owned checks
        // when allowing a requester agent to set/clear attention:* on its own inbox node.
        let without_inbox: Vec<String> =
            tags.iter().filter(|t| t.as_str() != INBOX_TAG).cloned().collect();
        return check_non_privileged_waiting_node_class(caller, node_id, owner, &without_inbox)
            .map_err(deny_waiting);
    }
    check_non_privileged_waiting_node_class(caller, node_id, owner, tags).map_err(deny_waiting)
}

fn normalize_tag_set(tags: &[String]) -> Result<BTreeSet<String>, CommitError> {
    let mut out = BTreeSet::new();
    for raw in tags {
        out.insert(normalize_tag(raw).map_err(CommitError::Validation)?);
    }
    Ok(out)
}

fn source_rank(src: &str) -> u8 {
    if is_human_principal(src) {
        3
    } else if is_store_principal(src) {
        2
    } else {
        1
    }
}

fn insert_strongest_source(map: &mut BTreeMap<String, String>, tag: String, src: String) {
    match map.get(&tag) {
        Some(cur) if source_rank(cur) >= source_rank(&src) => {}
        _ => {
            map.insert(tag, src);
        }
    }
}

async fn load_wait_and_attn_sources_state(
    sf: &StateFn,
    node_id: &str,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>), CommitError> {
    let opt = Some(Arc::clone(sf));
    let entries: Vec<NodeTagEntry> = state_get_typed(&opt, &format!("tag_entries:{node_id}"))
        .await
        .map_err(CommitError::Backend)?
        .unwrap_or_default();
    let mut wait_map = BTreeMap::new();
    let mut attn_map = BTreeMap::new();
    for entry in entries {
        if entry.source.trim().is_empty() {
            continue;
        }
        let norm_tag = normalize_tag(&entry.tag).unwrap_or(entry.tag);
        if is_waiting_tag(&norm_tag) {
            insert_strongest_source(&mut wait_map, norm_tag, entry.source);
        } else if is_attention_tag(&norm_tag) {
            insert_strongest_source(&mut attn_map, norm_tag, entry.source);
        }
    }
    Ok((wait_map, attn_map))
}

#[derive(Debug, Clone)]
struct ProjectedWaitNode {
    prior: Option<Node>,
    prev_tags: Vec<String>,
    prev_waits: BTreeSet<String>,
    prev_attn: BTreeSet<String>,
    tags: BTreeSet<String>,
    body: Value,
    deleted: bool,
    body_touched: bool,
    ever_removed_wait: BTreeSet<String>,
    ever_removed_attn: BTreeSet<String>,
}

impl ProjectedWaitNode {
    fn from_node(prior: Option<Node>) -> Self {
        match prior.filter(|n| !n.deleted) {
            Some(n) => {
                let tags: BTreeSet<String> = n
                    .tags
                    .iter()
                    .map(|t| normalize_tag(t).unwrap_or_else(|_| t.clone()))
                    .collect();
                let prev_waits = tags.iter().filter(|t| is_waiting_tag(t)).cloned().collect();
                let prev_attn = tags
                    .iter()
                    .filter(|t| is_attention_tag(t))
                    .cloned()
                    .collect();
                let prev_tags = tags.iter().cloned().collect();
                Self {
                    body: n.body.clone(),
                    prior: Some(n),
                    prev_tags,
                    prev_waits,
                    prev_attn,
                    tags,
                    deleted: false,
                    body_touched: false,
                    ever_removed_wait: BTreeSet::new(),
                    ever_removed_attn: BTreeSet::new(),
                }
            }
            None => Self {
                prior: None,
                prev_tags: Vec::new(),
                prev_waits: BTreeSet::new(),
                prev_attn: BTreeSet::new(),
                tags: BTreeSet::new(),
                body: json!({}),
                deleted: false,
                body_touched: false,
                ever_removed_wait: BTreeSet::new(),
                ever_removed_attn: BTreeSet::new(),
            },
        }
    }

    fn record_all_prev_removed(&mut self) {
        self.ever_removed_wait.extend(self.prev_waits.iter().cloned());
        self.ever_removed_attn.extend(self.prev_attn.iter().cloned());
    }
}

/// Composable, idempotent [`CommitValidator`] enforcing canonical `waiting:*`/`attention:*`
/// syntax, caps, node-class authorization, `tag_entries` provenance (including non-empty
/// `PutNode` tag drops and remove-plus-re-add laundering), and `MultiUser` pending-inbox
/// `waiting:*` retargeting protection.
#[derive(Debug, Clone, Copy, Default)]
pub struct WaitingValidator;

impl WaitingValidator {
    async fn validate_async(
        &self,
        ctx: &CommitValidateContext,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        let caller = ctx.caller.principal.trim();
        if !is_store_principal(caller) {
            authorize_waiting_commit_ops(ctx, preconditions, ops, state).await?;
        }
        validate_waiting_before_commit_async(caller, ops, state)
            .await
            .map_err(CommitError::Validation)?;
        crate::waiting::validate_linked_decision_wait_clear_async(caller, ops, state).await?;
        crate::waiting::validate_message_notice_fields_async(ops, ctx.server_now_ms, state)
            .await
            .map_err(CommitError::Validation)
    }
}

async fn authorize_waiting_commit_ops(
    ctx: &CommitValidateContext,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    let eff_prov = clamp_provenance(ctx.auth.provenance, ctx.meta.provenance);
    let untrusted = eff_prov == Some(CommitProvenance::UntrustedData);
    let is_trusted_human = is_human_principal(caller) && !untrusted;

    let mut candidate_ids = BTreeSet::new();
    let mut seen_deleted = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, .. } => {
                let touches_wait = tags.iter().any(|t| tag_enters_waiting_namespace(t));
                let touches_attn = tags.iter().any(|t| tag_enters_attention_namespace(t));
                let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    if !is_trusted_human && (touches_wait || touches_attn) {
                        let norm: Vec<String> = normalize_tag_set(tags)?.into_iter().collect();
                        let allow_inbox_attn = !untrusted
                            && !touches_wait
                            && norm.iter().any(|t| t == INBOX_TAG);
                        check_waiting_node_class(caller, None, caller, &norm, allow_inbox_attn)?;
                    }
                    continue;
                };
                let create_only = has_create_if_absent_node_pre(preconditions, nid);
                if (!tags.is_empty() && !create_only)
                    || touches_wait
                    || touches_attn
                    || seen_deleted.contains(nid)
                {
                    candidate_ids.insert(nid.to_string());
                }
            }
            CommitOp::PatchNode { id, .. } => {
                let nid = id.trim();
                if !nid.is_empty() && seen_deleted.contains(nid) {
                    candidate_ids.insert(nid.to_string());
                }
            }
            CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                let nid = id.trim();
                if !nid.is_empty()
                    && tags
                        .iter()
                        .any(|t| tag_enters_waiting_namespace(t) || tag_enters_attention_namespace(t))
                {
                    candidate_ids.insert(nid.to_string());
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                if !nid.is_empty() {
                    seen_deleted.insert(nid.to_string());
                }
            }
            _ => {}
        }
    }
    if candidate_ids.is_empty() {
        return Ok(());
    }

    let mut projected: BTreeMap<String, ProjectedWaitNode> = BTreeMap::new();
    for nid in &candidate_ids {
        let prior = if has_create_if_absent_node_pre(preconditions, nid) {
            None
        } else {
            if state.is_none() {
                return Err(CommitError::Backend(
                    "waiting_policy: missing state reader for commit validation".into(),
                ));
            }
            state_get_typed::<Node>(state, &format!("node:{nid}"))
                .await
                .map_err(CommitError::Backend)?
        };
        projected.insert(nid.clone(), ProjectedWaitNode::from_node(prior));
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
                let norm = normalize_tag_set(tags)?;
                let live_before = !entry.deleted && (entry.prior.is_some() || entry.body_touched);
                if entry.deleted {
                    entry.record_all_prev_removed();
                    entry.tags.clear();
                }
                if !(norm.is_empty() && live_before) {
                    if entry.prior.is_some() {
                        for t in &entry.prev_waits {
                            if !norm.contains(t) {
                                entry.ever_removed_wait.insert(t.clone());
                            }
                        }
                        for t in &entry.prev_attn {
                            if !norm.contains(t) {
                                entry.ever_removed_attn.insert(t.clone());
                            }
                        }
                    }
                    entry.tags = norm;
                }
                entry.body = body.clone();
                entry.deleted = false;
                entry.body_touched = true;
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let Some(entry) = projected.get_mut(id.trim()) else {
                    continue;
                };
                let mut next = if entry.deleted {
                    entry.record_all_prev_removed();
                    entry.tags.clear();
                    json!({})
                } else if entry.prior.is_none() && !entry.body_touched {
                    json!({})
                } else {
                    entry.body.clone()
                };
                apply_json_merge_patch(&mut next, patch)
                    .map_err(|e| CommitError::Validation(format!("waiting_policy: {e}")))?;
                entry.body = next;
                entry.deleted = false;
                entry.body_touched = true;
            }
            CommitOp::AddTags { id, tags, .. } => {
                let Some(entry) = projected.get_mut(id.trim()) else {
                    continue;
                };
                entry.tags.extend(normalize_tag_set(tags)?);
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let Some(entry) = projected.get_mut(id.trim()) else {
                    continue;
                };
                let rem = normalize_tag_set(tags)?;
                if entry.prior.is_some() {
                    for t in &rem {
                        if entry.prev_waits.contains(t) {
                            entry.ever_removed_wait.insert(t.clone());
                        }
                        if entry.prev_attn.contains(t) {
                            entry.ever_removed_attn.insert(t.clone());
                        }
                    }
                }
                for t in rem {
                    entry.tags.remove(&t);
                }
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
        let next_waits: BTreeSet<String> =
            entry.tags.iter().filter(|t| is_waiting_tag(t)).cloned().collect();
        let next_attn: BTreeSet<String> = entry
            .tags
            .iter()
            .filter(|t| is_attention_tag(t))
            .cloned()
            .collect();
        let added_waits: BTreeSet<String> =
            next_waits.difference(&entry.prev_waits).cloned().collect();
        let added_attn: BTreeSet<String> =
            next_attn.difference(&entry.prev_attn).cloned().collect();
        let wait_mutated = !added_waits.is_empty() || !entry.ever_removed_wait.is_empty();
        let attn_mutated = !added_attn.is_empty() || !entry.ever_removed_attn.is_empty();
        if !wait_mutated && !attn_mutated {
            continue;
        }

        let next_tags: Vec<String> = entry.tags.iter().cloned().collect();
        if is_trusted_human {
            if wait_mutated {
                if let Some(ref prev) = entry.prior {
                    if is_guarded_pending_inbox_node(prev) {
                        let next_is_terminal = next_tags.iter().any(|t| t == INBOX_TAG)
                            && node_should_clear_waits(&next_tags, &entry.body);
                        let strict_check = check_human_inbox_waiting_mutation(InboxWaitMutation {
                            caller,
                            node_id: nid,
                            multi_user: true,
                            privilege: if ctx.auth.multi_user {
                                ctx.auth.privilege
                            } else {
                                CommitPrivilege::None
                            },
                            provenance: eff_prov,
                            prev_waits: &entry.prev_waits,
                            added_waits: &added_waits,
                            removed_waits: &entry.ever_removed_wait,
                            next_waits: &next_waits,
                            next_is_terminal,
                        });
                        if let Err(msg) = strict_check {
                            if ctx.auth.multi_user || is_effective_multi_user_state(state).await? {
                                return Err(deny_waiting(msg));
                            }
                        }
                    }
                }
            }
            continue;
        }

        let is_inbox_node = entry.prev_tags.iter().any(|t| t == INBOX_TAG)
            || next_tags.iter().any(|t| t == INBOX_TAG);
        let allow_own_inbox_attn = !untrusted
            && !wait_mutated
            && attn_mutated
            && is_inbox_node
            && entry
                .prior
                .as_ref()
                .is_none_or(|p| p.owner.trim() == caller && entry.prev_tags.iter().any(|t| t == INBOX_TAG));
        if let Some(ref prev) = entry.prior {
            check_waiting_node_class(
                caller,
                Some(nid),
                &prev.owner,
                &entry.prev_tags,
                allow_own_inbox_attn,
            )?;
            check_waiting_node_class(
                caller,
                Some(nid),
                &prev.owner,
                &next_tags,
                allow_own_inbox_attn,
            )?;
        } else {
            check_waiting_node_class(caller, Some(nid), caller, &next_tags, allow_own_inbox_attn)?;
        }

        if entry.prior.is_some()
            && (!entry.ever_removed_wait.is_empty() || !entry.ever_removed_attn.is_empty())
        {
            let Some(sf) = state.as_ref() else {
                return Err(CommitError::Backend(
                    "waiting_policy: missing state reader for tag provenance check".into(),
                ));
            };
            let (wait_sources, attn_sources) = load_wait_and_attn_sources_state(sf, nid).await?;
            for tag in &entry.ever_removed_wait {
                let Some(src) = wait_sources.get(tag) else {
                    continue;
                };
                if is_human_principal(src) || is_store_principal(src) {
                    let allowed =
                        !untrusted && caller_matches_wait_target_async(sf, caller, tag).await;
                    if !allowed {
                        return Err(deny_waiting(format!(
                            "caller '{caller}' cannot clear privileged wait '{tag}' placed by '{src}' on '{nid}'"
                        )));
                    }
                }
            }
            let next_has_human_wait = next_waits.iter().any(|t| is_human_wait_tag(t));
            let next_is_terminal = node_should_clear_waits(&next_tags, &entry.body);
            for tag in &entry.ever_removed_attn {
                let removable = can_caller_remove_attention_tag_with_prefixes(
                    &ctx.mutable_tag_prefixes,
                    caller,
                    untrusted,
                    nid,
                    tag,
                    &attn_sources,
                )
                .map_err(deny_waiting)?;
                if let Some(src) = attn_sources.get(tag) {
                    let drops_active_human_attn =
                        next_has_human_wait && next_attn.is_empty() && !next_is_terminal;
                    let launders_same_tag = next_attn.contains(tag);
                    if is_store_principal(src)
                        && (!removable
                            || untrusted
                            || is_inbox_node
                            || drops_active_human_attn
                            || launders_same_tag)
                    {
                        return Err(deny_waiting(format!(
                            "caller '{caller}' cannot clear privileged attention tag '{tag}' placed by '{src}' on '{nid}'"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

impl CommitValidator for WaitingValidator {
    fn name(&self) -> &str {
        WAITING_VALIDATOR_NAME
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

// ---------------------------------------------------------------------------
// Message-view validator
// ---------------------------------------------------------------------------

/// Composable, idempotent [`CommitValidator`] enforcing at most one canonical single-segment
/// `view:<slug>` tag on `message`/`post` nodes.
#[derive(Debug, Clone, Copy, Default)]
pub struct MessageViewValidator;

impl MessageViewValidator {
    async fn validate_async(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        if state.is_none() {
            let needs_state = ops.iter().any(|op| match op {
                CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                    let nid = id.trim();
                    !nid.is_empty()
                        && !has_create_if_absent_node_pre(preconditions, nid)
                        && tags.iter().any(|t| {
                            normalize_tag(t).is_ok_and(|n| {
                                n.starts_with(conversation::VIEW_TAG_PREFIX)
                                    || n == conversation::MESSAGE_TAG
                                    || n == "post"
                            })
                        })
                }
                _ => false,
            });
            if needs_state {
                return Err(CommitError::Backend(
                    "message_view_policy: missing state reader for commit validation".into(),
                ));
            }
        }
        conversation::validate_message_view_before_commit_async(ops, state)
            .await
            .map_err(CommitError::Validation)
    }
}

impl CommitValidator for MessageViewValidator {
    fn name(&self) -> &str {
        MESSAGE_VIEW_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        _ctx: &'a CommitValidateContext,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.validate_async(preconditions, ops, state))
    }
}

// ---------------------------------------------------------------------------
// Shared singletons & DDL-free bundle registration
// ---------------------------------------------------------------------------

/// Returns a shared, idempotently registerable [`ReactionNormalizer`].
pub fn reaction_commit_normalizer() -> Arc<dyn CommitNormalizer> {
    static NORMALIZER: OnceLock<Arc<ReactionNormalizer>> = OnceLock::new();
    NORMALIZER
        .get_or_init(|| Arc::new(ReactionNormalizer))
        .clone()
}

/// Returns a shared, idempotently registerable [`ReactionValidator`].
pub fn reaction_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<ReactionValidator>> = OnceLock::new();
    VALIDATOR
        .get_or_init(|| Arc::new(ReactionValidator))
        .clone()
}

/// Returns a shared, idempotently registerable [`ReadMarkerNormalizer`].
pub fn read_marker_commit_normalizer() -> Arc<dyn CommitNormalizer> {
    static NORMALIZER: OnceLock<Arc<ReadMarkerNormalizer>> = OnceLock::new();
    NORMALIZER
        .get_or_init(|| Arc::new(ReadMarkerNormalizer))
        .clone()
}

/// Returns a shared, idempotently registerable [`ReadMarkerValidator`].
pub fn read_marker_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<ReadMarkerValidator>> = OnceLock::new();
    VALIDATOR
        .get_or_init(|| Arc::new(ReadMarkerValidator))
        .clone()
}

/// Returns a shared, idempotently registerable [`WaitingValidator`].
pub fn waiting_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<WaitingValidator>> = OnceLock::new();
    VALIDATOR
        .get_or_init(|| Arc::new(WaitingValidator))
        .clone()
}

/// Returns a shared, idempotently registerable [`MessageViewValidator`].
pub fn message_view_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<MessageViewValidator>> = OnceLock::new();
    VALIDATOR
        .get_or_init(|| Arc::new(MessageViewValidator))
        .clone()
}

/// Returns all composable `packages/swarm` [`CommitNormalizer`] adapters (reactions and
/// monotonic read markers).
pub fn swarm_commit_normalizers() -> Vec<Arc<dyn CommitNormalizer>> {
    vec![
        reaction_commit_normalizer(),
        read_marker_commit_normalizer(),
    ]
}

/// Returns all composable `packages/swarm` [`CommitValidator`] adapters (reactions,
/// monotonic read markers, waiting/attention, message-view, and `swarm.brief.*` overlay bounds).
pub fn swarm_commit_validators() -> Vec<Arc<dyn CommitValidator>> {
    vec![
        reaction_commit_validator(),
        read_marker_commit_validator(),
        waiting_commit_validator(),
        message_view_commit_validator(),
        brief_overlay_commit_validator(),
    ]
}

/// Idempotently registers all `packages/swarm` [`CommitNormalizer`] and [`CommitValidator`]
/// adapters onto `hooks` when `ProtectedWrites` is active on its hooks (no-op on unhooked/remote
/// stores; zero DDL and zero extra `store.commit.before` hooks).
pub fn register_swarm_commit_pipeline(
    hooks: &dyn crate::store_host::SwarmHookRegistrar,
) -> Result<(), String> {
    if !hooks.has_schema_registry() {
        return Ok(());
    }
    for normalizer in swarm_commit_normalizers() {
        if !hooks.has_commit_normalizer(normalizer.name()) {
            hooks.register_commit_normalizer(normalizer)?;
        }
    }
    for validator in swarm_commit_validators() {
        if !hooks.has_commit_validator(validator.name()) {
            hooks.register_commit_validator(validator)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use impromptu_core::state::{
        CommitResult, Handle, StoreBackend, StoreSubscription, TableSchema, STORE_PRINCIPAL,
    };
    use impromptu_store::{store_read_state_fn, MemoryBackend};
    use std::sync::Mutex;

    const REVOCATION_TAGS: [&str; 8] = [
        "disabled",
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        " DISABLED ",
        "STATUS:SUSPENDED",
        " Role:Revoked ",
        "\tRBAC:DENIED\n",
    ];

    #[derive(Default)]
    struct NodeProbeState {
        node_gets: Vec<String>,
        node_overrides: BTreeMap<String, Result<StoreReadResult, String>>,
    }

    struct NodeProbeBackend {
        inner: Arc<dyn StoreBackend>,
        state: Arc<Mutex<NodeProbeState>>,
    }

    impl StoreBackend for NodeProbeBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                let mut st = self.state.lock().unwrap();
                st.node_gets.push(id.clone());
                if let Some(res) = st.node_overrides.get(id) {
                    return res.clone();
                }
            }
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn raw_node(id: &str, tags: &[&str], deleted: bool) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        }
    }

    fn actor_node_gets(gets: &[String]) -> Vec<String> {
        gets.iter()
            .filter(|id| id.as_str() != impromptu_store::policy::STORE_META_NODE_ID)
            .cloned()
            .collect()
    }

    fn actor_state_node_reads(reads: &[String]) -> Vec<String> {
        let meta_key = format!("node:{}", impromptu_store::policy::STORE_META_NODE_ID);
        reads
            .iter()
            .filter(|k| k.starts_with("node:") && k.as_str() != meta_key)
            .cloned()
            .collect()
    }

    fn seed_members(backend: &dyn StoreBackend, rows: &[(&str, &str, &str)]) {
        backend.ensure_table_spec(&store_members_read_spec()).unwrap();
        if rows.is_empty() {
            return;
        }
        let ops: Vec<CommitOp> = rows
            .iter()
            .map(|(principal, role, status)| CommitOp::TablePut {
                actor: STORE_PRINCIPAL.into(),
                table: TABLE_STORE_MEMBERS.into(),
                pk: SqlVal::Text((*principal).into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text((*principal).into())),
                    ("role".into(), SqlVal::Text((*role).into())),
                    ("status".into(), SqlVal::Text((*status).into())),
                ]),
                silent: false,
            })
            .collect();
        backend.commit(&[], &ops).unwrap();
    }

    type SfOverrides = Arc<Mutex<BTreeMap<String, Result<Option<Value>, String>>>>;

    struct ProbeEnv {
        store: Store,
        probe: Arc<Mutex<NodeProbeState>>,
        sf: StateFn,
        sf_reads: Arc<Mutex<Vec<String>>>,
        sf_overrides: SfOverrides,
    }

    fn make_probe() -> ProbeEnv {
        let probe = Arc::new(Mutex::new(NodeProbeState::default()));
        let backend: Arc<dyn StoreBackend> = Arc::new(NodeProbeBackend {
            inner: Arc::new(MemoryBackend::new()),
            state: Arc::clone(&probe),
        });
        let base_sf = store_read_state_fn(Arc::clone(&backend), STORE_PRINCIPAL);
        let sf_reads = Arc::new(Mutex::new(Vec::new()));
        let sf_overrides: SfOverrides = Arc::new(Mutex::new(BTreeMap::new()));
        let reads_c = Arc::clone(&sf_reads);
        let ov_c = Arc::clone(&sf_overrides);
        let sf: StateFn = Arc::new(move |key: String| {
            reads_c.lock().unwrap().push(key.clone());
            if let Some(res) = ov_c.lock().unwrap().get(&key).cloned() {
                return Box::pin(async move { res });
            }
            base_sf(key)
        });
        ProbeEnv {
            store: Store::from_backend_unhooked(backend),
            probe,
            sf,
            sf_reads,
            sf_overrides,
        }
    }

    #[tokio::test]
    async fn m2_2a27_member_resolvers_revocation_errors_and_lazy_reads() {
        let ProbeEnv { store, probe, sf, sf_reads, sf_overrides } = make_probe();

        // 1. SingleUser (absent, then empty store_members): 0 actor node reads even on Err.
        probe
            .lock()
            .unwrap()
            .node_overrides
            .insert("human:alice".into(), Err("must not read".into()));
        sf_overrides
            .lock()
            .unwrap()
            .insert("node:human:alice".into(), Err("must not read".into()));
        for with_empty in [false, true] {
            if with_empty {
                seed_members(&store, &[]);
            }
            for actor in ["human:alice", "human:owner", "agent:alice--bot", "store"] {
                probe.lock().unwrap().node_gets.clear();
                sf_reads.lock().unwrap().clear();
                assert_eq!(resolve_store_member_human_in_store(&store, actor).unwrap(), None);
                assert_eq!(resolve_store_member_human_state(&sf, actor).await.unwrap(), None);
                assert_eq!(check_human_reply_trust_in_store(&store, actor).unwrap(), (true, false));
                assert_eq!(
                    check_human_reply_trust_state(&sf, actor).await.unwrap(),
                    (true, false)
                );
                assert!(probe.lock().unwrap().node_gets.is_empty(), "empty={with_empty} {actor}");
                assert!(
                    sf_reads.lock().unwrap().iter().all(|k| !k.starts_with("node:")),
                    "empty={with_empty} {actor}: {:?}",
                    *sf_reads.lock().unwrap()
                );

                assert_eq!(
                    resolve_human_auth_in_store(&store, actor).unwrap(),
                    (false, CommitPrivilege::Owner, None)
                );
                let exp_priv = if is_human_principal(actor) {
                    CommitPrivilege::Owner
                } else {
                    CommitPrivilege::None
                };
                assert_eq!(
                    resolve_caller_auth_state(&sf, actor).await.unwrap(),
                    (false, exp_priv)
                );
                assert!(actor_node_gets(&probe.lock().unwrap().node_gets).is_empty());
                assert!(actor_state_node_reads(&sf_reads.lock().unwrap()).is_empty());
            }
        }

        // 2. Populated store_members (store:meta unset).
        seed_members(
            &store,
            &[
                ("human:alice", "owner", "active"),
                ("human:carol", "admin", "active"),
                ("human:bob", "member", "active"),
                ("human:guest", "guest", "active"),
                ("human:susp", "owner", "suspended"),
                ("human:rev", "admin", "revoked"),
                ("human:badrole", "superuser", "active"),
                ("human:badstatus", "owner", "paused"),
                ("human:owner", "owner", "active"),
                ("human:OWNER", "owner", "active"),
            ],
        );

        let active_tiers = [
            ("human:alice", CommitPrivilege::Owner, CommitProvenance::Directive),
            ("human:carol", CommitPrivilege::Admin, CommitProvenance::Request),
            ("human:bob", CommitPrivilege::None, CommitProvenance::Request),
        ];

        // 2a. All 4 canonical + 4 raw unnormalized revocation tags downgrade to
        //     (None, UntrustedData) while keeping store_members_populated == true.
        for (actor, _, _) in active_tiers {
            for tag in REVOCATION_TAGS {
                let revoked = raw_node(actor, &["actor", "human", "role:owner", tag], false);
                probe.lock().unwrap().node_overrides.clear();
                probe
                    .lock()
                    .unwrap()
                    .node_overrides
                    .insert(actor.into(), Ok(StoreReadResult::Node(Some(revoked.clone()))));
                sf_overrides.lock().unwrap().clear();
                sf_overrides.lock().unwrap().insert(
                    format!("node:{actor}"),
                    Ok(Some(serde_json::to_value(&revoked).unwrap())),
                );

                probe.lock().unwrap().node_gets.clear();
                assert_eq!(
                    resolve_store_member_human_in_store(&store, actor).unwrap(),
                    Some((CommitPrivilege::None, CommitProvenance::UntrustedData)),
                    "sync {actor} tag={tag:?}"
                );
                assert_eq!(probe.lock().unwrap().node_gets, vec![actor.to_string()]);

                sf_reads.lock().unwrap().clear();
                assert_eq!(
                    resolve_store_member_human_state(&sf, actor).await.unwrap(),
                    Some((CommitPrivilege::None, CommitProvenance::UntrustedData)),
                    "state {actor} tag={tag:?}"
                );
                assert_eq!(
                    actor_state_node_reads(&sf_reads.lock().unwrap()),
                    vec![format!("node:{actor}")]
                );

                assert_eq!(
                    resolve_human_auth_in_store(&store, actor).unwrap(),
                    (true, CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
                    "human_auth {actor} tag={tag:?}"
                );
                assert_eq!(
                    resolve_caller_auth_state(&sf, actor).await.unwrap(),
                    (true, CommitPrivilege::None),
                    "caller_auth {actor} tag={tag:?}"
                );
                assert_eq!(
                    check_human_reply_trust_in_store(&store, actor).unwrap(),
                    (false, true),
                    "reply_trust sync {actor} tag={tag:?}"
                );
                assert_eq!(
                    check_human_reply_trust_state(&sf, actor).await.unwrap(),
                    (false, true),
                    "reply_trust state {actor} tag={tag:?}"
                );
            }
        }

        // Trimmed input still reads exact trimmed node:<h>.
        probe.lock().unwrap().node_overrides.clear();
        probe.lock().unwrap().node_overrides.insert(
            "human:alice".into(),
            Ok(StoreReadResult::Node(Some(raw_node("human:alice", &[" DISABLED "], false)))),
        );
        sf_overrides.lock().unwrap().clear();
        probe.lock().unwrap().node_gets.clear();
        assert_eq!(
            resolve_store_member_human_in_store(&store, " human:alice ").unwrap(),
            Some((CommitPrivilege::None, CommitProvenance::UntrustedData))
        );
        assert_eq!(probe.lock().unwrap().node_gets, vec!["human:alice".to_string()]);
        sf_reads.lock().unwrap().clear();
        assert_eq!(
            resolve_store_member_human_state(&sf, " human:alice ").await.unwrap(),
            Some((CommitPrivilege::None, CommitProvenance::UntrustedData))
        );
        assert_eq!(
            actor_state_node_reads(&sf_reads.lock().unwrap()),
            vec!["node:human:alice".to_string()]
        );

        // 2b. Absent, null, unrevoked, and deleted: true (even with all 4 tags) stay active.
        for (actor, exp_priv, exp_prov) in active_tiers {
            let deleted_rev = raw_node(
                actor,
                &["actor", "human", "disabled", "status:suspended", "role:revoked", "rbac:denied"],
                true,
            );
            let plain = raw_node(actor, &["actor", "human", "role:owner"], false);
            let cases = [
                ("absent", None, None),
                ("null", None, Some(Value::Null)),
                ("plain", Some(plain.clone()), Some(serde_json::to_value(&plain).unwrap())),
                (
                    "deleted",
                    Some(deleted_rev.clone()),
                    Some(serde_json::to_value(&deleted_rev).unwrap()),
                ),
            ];
            for (label, backend_node, sf_val) in cases {
                probe.lock().unwrap().node_overrides.clear();
                probe
                    .lock()
                    .unwrap()
                    .node_overrides
                    .insert(actor.into(), Ok(StoreReadResult::Node(backend_node)));
                sf_overrides.lock().unwrap().clear();
                sf_overrides.lock().unwrap().insert(format!("node:{actor}"), Ok(sf_val));

                assert_eq!(
                    resolve_store_member_human_in_store(&store, actor).unwrap(),
                    Some((exp_priv, exp_prov)),
                    "{label} sync {actor}"
                );
                assert_eq!(
                    resolve_store_member_human_state(&sf, actor).await.unwrap(),
                    Some((exp_priv, exp_prov)),
                    "{label} state {actor}"
                );
                assert_eq!(
                    resolve_human_auth_in_store(&store, actor).unwrap(),
                    (true, exp_priv, Some(exp_prov)),
                    "{label} human_auth {actor}"
                );
                assert_eq!(
                    resolve_caller_auth_state(&sf, actor).await.unwrap(),
                    (true, exp_priv),
                    "{label} caller_auth {actor}"
                );
                assert_eq!(check_human_reply_trust_in_store(&store, actor).unwrap(), (true, true));
                assert_eq!(
                    check_human_reply_trust_state(&sf, actor).await.unwrap(),
                    (true, true)
                );
            }
        }

        // 2c. Fail-closed backend read errors, unexpected StoreReadResult, and malformed StateFn.
        for (actor, _, _) in active_tiers {
            for (fault, needle) in [
                (Err("node io boom".to_string()), "node io boom"),
                (Ok(StoreReadResult::HeadSeq(7)), "unexpected node read result"),
            ] {
                probe.lock().unwrap().node_overrides.clear();
                probe.lock().unwrap().node_overrides.insert(actor.into(), fault);
                let e1 = resolve_store_member_human_in_store(&store, actor).unwrap_err();
                assert!(e1.contains(needle), "{actor}: {e1}");
                let e2 = resolve_human_auth_in_store(&store, actor).unwrap_err();
                assert!(e2.contains(needle), "{actor}: {e2}");
                let e3 = check_human_reply_trust_in_store(&store, actor).unwrap_err();
                assert!(e3.contains(needle), "{actor}: {e3}");
            }
            let sf_faults = [
                Err("sf node boom".to_string()),
                Ok(Some(json!("not-a-node"))),
                Ok(Some(json!(42))),
                Ok(Some(json!([]))),
                Ok(Some(json!({ "id": actor }))),
                Ok(Some(json!({
                    "id": actor,
                    "tags": "disabled",
                    "owner": STORE_PRINCIPAL,
                    "body": {},
                    "version": 1,
                    "updated_at": 1,
                }))),
            ];
            for fault in sf_faults {
                sf_overrides.lock().unwrap().clear();
                sf_overrides.lock().unwrap().insert(format!("node:{actor}"), fault.clone());
                let e1 = resolve_store_member_human_state(&sf, actor).await.unwrap_err();
                assert!(matches!(e1, CommitError::Backend(_)), "{actor} {fault:?}: {e1:?}");
                let e2 = resolve_caller_auth_state(&sf, actor).await.unwrap_err();
                assert!(matches!(e2, CommitError::Backend(_)), "{actor} {fault:?}: {e2:?}");
                assert!(
                    check_human_reply_trust_state(&sf, actor).await.is_err(),
                    "{actor} {fault:?}"
                );
            }
        }

        // 2d. Lazy 0 node reads for UntrustedData, unlisted, default human, non-human, invalid row.
        let zero_read_actors = [
            "human:guest",
            "human:susp",
            "human:rev",
            "human:unlisted",
            "human:owner",
            "human:OWNER",
            "HUMAN:Owner",
            "agent:w1",
            "agent:alice--bot",
            "store",
            "human",
            "",
        ];
        {
            let mut p = probe.lock().unwrap();
            let mut s = sf_overrides.lock().unwrap();
            p.node_overrides.clear();
            s.clear();
            for id in zero_read_actors
                .iter()
                .copied()
                .chain(["human:alice", "human:badrole", "human:badstatus"])
            {
                p.node_overrides.insert(id.into(), Err("must not read".into()));
                s.insert(format!("node:{id}"), Err("must not read".into()));
            }
        }
        for actor in zero_read_actors {
            probe.lock().unwrap().node_gets.clear();
            sf_reads.lock().unwrap().clear();
            assert_eq!(
                resolve_store_member_human_in_store(&store, actor).unwrap(),
                Some((CommitPrivilege::None, CommitProvenance::UntrustedData)),
                "{actor}"
            );
            assert_eq!(
                resolve_store_member_human_state(&sf, actor).await.unwrap(),
                Some((CommitPrivilege::None, CommitProvenance::UntrustedData)),
                "{actor}"
            );
            assert_eq!(check_human_reply_trust_in_store(&store, actor).unwrap(), (false, true));
            assert_eq!(check_human_reply_trust_state(&sf, actor).await.unwrap(), (false, true));
            assert!(probe.lock().unwrap().node_gets.is_empty(), "{actor}");
            assert!(
                sf_reads.lock().unwrap().iter().all(|k| !k.starts_with("node:")),
                "{actor}: {:?}",
                *sf_reads.lock().unwrap()
            );
        }
        for bad in ["human:badrole", "human:badstatus"] {
            probe.lock().unwrap().node_gets.clear();
            sf_reads.lock().unwrap().clear();
            assert!(resolve_store_member_human_in_store(&store, bad).is_err(), "{bad}");
            assert!(
                matches!(
                    resolve_store_member_human_state(&sf, bad).await,
                    Err(CommitError::Backend(_))
                ),
                "{bad}"
            );
            assert!(probe.lock().unwrap().node_gets.is_empty(), "{bad}");
            assert!(sf_reads.lock().unwrap().iter().all(|k| !k.starts_with("node:")));
        }

        // 3. store:meta-only MultiUser (empty store_members): unnormalized revocation tags deny
        //    node_is_active_owner while check_human_reply_trust_* stays (true, false).
        let ProbeEnv {
            store: mstore,
            probe: mprobe,
            sf: msf,
            sf_reads: msf_reads,
            sf_overrides: msf_overrides,
        } = make_probe();
        seed_members(&mstore, &[]);
        mstore.set_multi_user(true).unwrap();

        assert!(node_is_active_owner(&raw_node("human:alice", &["role:owner"], false)));
        assert!(!node_is_active_owner(&raw_node("human:alice", &["role:owner"], true)));
        assert!(!node_is_active_owner(&raw_node("human:alice", &[" ROLE:OWNER "], false)));
        for tag in REVOCATION_TAGS {
            let n = raw_node("human:alice", &["actor", "human", "role:owner", tag], false);
            assert!(!node_is_active_owner(&n), "tag={tag:?}");
            mprobe
                .lock()
                .unwrap()
                .node_overrides
                .insert("human:alice".into(), Ok(StoreReadResult::Node(Some(n.clone()))));
            msf_overrides.lock().unwrap().insert(
                "node:human:alice".into(),
                Ok(Some(serde_json::to_value(&n).unwrap())),
            );
            assert_eq!(
                resolve_human_auth_in_store(&mstore, "human:alice").unwrap(),
                (true, CommitPrivilege::None, None),
                "tag={tag:?}"
            );
            assert_eq!(
                resolve_caller_auth_state(&msf, "human:alice").await.unwrap(),
                (true, CommitPrivilege::None),
                "tag={tag:?}"
            );
        }
        let ok_owner = raw_node("human:alice", &["actor", "human", "role:owner"], false);
        mprobe
            .lock()
            .unwrap()
            .node_overrides
            .insert("human:alice".into(), Ok(StoreReadResult::Node(Some(ok_owner.clone()))));
        msf_overrides.lock().unwrap().insert(
            "node:human:alice".into(),
            Ok(Some(serde_json::to_value(&ok_owner).unwrap())),
        );
        assert_eq!(
            resolve_human_auth_in_store(&mstore, "human:alice").unwrap(),
            (true, CommitPrivilege::Owner, None)
        );
        assert_eq!(
            resolve_caller_auth_state(&msf, "human:alice").await.unwrap(),
            (true, CommitPrivilege::Owner)
        );

        mprobe
            .lock()
            .unwrap()
            .node_overrides
            .insert("human:alice".into(), Ok(StoreReadResult::HeadSeq(7)));
        assert!(resolve_human_auth_in_store(&mstore, "human:alice").is_err());
        msf_overrides
            .lock()
            .unwrap()
            .insert("node:human:alice".into(), Ok(Some(json!("bad"))));
        assert!(matches!(
            resolve_caller_auth_state(&msf, "human:alice").await,
            Err(CommitError::Backend(_))
        ));

        mprobe.lock().unwrap().node_gets.clear();
        msf_reads.lock().unwrap().clear();
        assert_eq!(check_human_reply_trust_in_store(&mstore, "human:alice").unwrap(), (true, false));
        assert_eq!(
            check_human_reply_trust_state(&msf, "human:alice").await.unwrap(),
            (true, false)
        );
        assert!(mprobe.lock().unwrap().node_gets.is_empty());
        assert!(msf_reads.lock().unwrap().iter().all(|k| !k.starts_with("node:")));
    }
}

//! Bounded `StateFn` table lookups, unified `channel_acls` decoding/enforcement,
//! `silent: true` ACL-table guards, `MultiUser` `owner_only` / `service:*` checks,
//! and extracted elevation/agent/inbox-approver commit validation helpers for [`super::Rbac`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use impromptu_core::StateFn;
use impromptu_core::state::{
    approval_vote_node_id, canonical_caller_principal, effective_controller_backend,
    effective_controller_state, evaluate_approval_tally, evaluate_scope_chain, is_agent_principal,
    is_human_principal, is_multi_user_backend, is_multi_user_state, node_visibility_markers,
    normalize_tag, owned_agent_namespace_owner, parse_actor_state_node_id, parse_scope_acl_entry,
    sha256_hex_json, validate_id, ApprovalPolicy, ApprovalTallyOutcome, ApprovalVerdict,
    ApprovalVoteBody, CommitError, CommitOp, CommitPrivilege, CommitProvenance,
    CommitValidateContext, Handle, Node, PolicyRole, Precondition, ScopeAclEntry, ScopeOpKind,
    ScopeSubject, SqlVal, StoreBackend, StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL,
    MAX_SCOPE_INHERITANCE_HOPS, OPAQUE_PERMISSION_DENIED, PERMISSION_DENIED_PREFIX,
};
use serde_json::Value;

use crate::elevations::{
    check_admin_elevation_approval_async, sql_int, sql_text, sql_val_to_json,
    tenancy_has_human_admin, tenancy_has_human_member_or_above, tenancy_has_human_owner,
    AdminElevationApprovalCtx, PowerGroup, ELEVATIONS_TABLE, REVOKED_PRINCIPAL_TAGS,
};

use super::elev_match::elevs_grant_group;
use super::inbox_guard::{
    build_effective_eligible, fallback_approver_role, fold_approver_role, has_single_verdict_tag,
    inbox_approval_proposer, member_approver_role, norm_tag_eq, read_human_actor_flags_in_store,
    read_human_actor_flags_state, reconcile_proposed_controller, requires_non_empty_eligible,
    HumanActorNodeFlags,
};
use super::members::{
    load_members_from_backend, StoreMember, StoreMemberRole, StoreMemberStatus,
    STORE_MEMBERS_TABLE,
};
use super::{
    json_node_has_any_tag, json_node_tags, rbac_deny, state_is_human_owner, CommitOpCtx,
    PrincipalRole, RbacConfig, TenancyMode, CHANNEL_ACLS_TABLE,
};

/// Percent-encodes a query-parameter component for `StateFn` URLs (`table:<table>?pk=...`,
/// `edges?...`), leaving RFC 3986 unreserved ASCII bytes intact.
pub(crate) fn encode_query_component(raw: &str) -> String {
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

/// Formats a bounded `table:<table>?pk=<encoded>` `StateFn` key (never combining `pk` and `limit`)
/// so `StoreHooks` records `Precondition::TableVersion` on primary-backend reads.
pub(crate) fn table_pk_query(table: &str, pk: &str) -> String {
    format!("table:{table}?pk={}", encode_query_component(pk))
}

/// Fetches a single flat JSON row via `table:<table>?pk=<val>`, returning `Ok(None)` when the row
/// or table is absent and failing closed on missing `StateFn`, read errors, or non-object payloads.
pub(crate) async fn fetch_table_row_by_pk(
    state: &Option<StateFn>,
    table: &str,
    pk: &str,
) -> Result<Option<Value>, String> {
    let clean = pk.trim();
    if clean.is_empty() {
        return Err(format!("cannot look up '{table}' row with empty primary key"));
    }
    let Some(sf) = state.as_ref() else {
        return Err(format!("cannot verify existing '{table}' row '{clean}' without state"));
    };
    match sf(table_pk_query(table, clean)).await? {
        None => Ok(None),
        Some(v @ Value::Object(_)) => Ok(Some(v)),
        Some(_) => Err(format!("invalid '{table}' point-lookup state payload for '{clean}'")),
    }
}

/// Matches backend missing/unregistered-table error messages across Memory, SQLite, Postgres,
/// distributed SQL, and RPC backends so callers treat absent ORM tables as empty while failing
/// closed on authorization denials and all other errors.
pub(crate) fn is_missing_table_err(err: &str) -> bool {
    let lc = err.to_ascii_lowercase();
    !lc.contains(PERMISSION_DENIED_PREFIX)
        && (lc.contains("no such table")
            || lc.contains("is not registered")
            || lc.contains("table not found")
            || (lc.contains("table") && lc.contains("does not exist") && !lc.contains("row '")))
}

pub(crate) fn is_acl_auth_table_name(raw: &str) -> bool {
    let clean = raw.trim();
    clean.eq_ignore_ascii_case(CHANNEL_ACLS_TABLE)
        || clean.eq_ignore_ascii_case(ELEVATIONS_TABLE)
        || clean.eq_ignore_ascii_case(STORE_MEMBERS_TABLE)
}

/// Rejects `silent: true` mutations on `channel_acls`, `elevations`, and `store_members` for every
/// caller (including `system`, `store`, and `Owner`) because silent writes suppress `table.*`
/// events needed for `ReadAuthorizer` cache invalidation.
pub(super) fn reject_silent_acl_table_writes(ops: &[CommitOp]) -> Result<(), String> {
    for op in ops {
        let table = match op {
            CommitOp::TablePut { table, silent: true, .. }
            | CommitOp::TablePatch { table, silent: true, .. }
            | CommitOp::TableDelete { table, silent: true, .. } => table.trim(),
            _ => continue,
        };
        if is_acl_auth_table_name(table) {
            let t_lc = table.to_ascii_lowercase();
            return Err(rbac_deny(&format!(
                "silent writes to '{t_lc}' are forbidden (table events are required for ACL cache invalidation)"
            )));
        }
    }
    Ok(())
}

/// Parses an optional JSON provenance value, mapping any malformed non-null value to
/// [`CommitProvenance::UntrustedData`].
pub(crate) fn parse_provenance_value(raw: Option<&Value>) -> Option<CommitProvenance> {
    match raw {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData))
        }
        Some(_) => Some(CommitProvenance::UntrustedData),
    }
}

fn is_normalized_owner_only(raw: &str, require_prefix: bool) -> bool {
    let Ok(norm) = normalize_tag(raw) else {
        return false;
    };
    let bare = if require_prefix {
        let Some(rest) = norm.strip_prefix("visibility:") else {
            return false;
        };
        rest
    } else {
        norm.strip_prefix("visibility:").unwrap_or(&norm)
    };
    matches!(bare, "owner_only" | "owner-only")
}

/// Returns `true` when `tags`, `body["visibility"]`, or `body["tags"]` carries `owner_only`
/// (including `owner-only`, unnormalized forms folded by [`normalize_tag`] such as
/// `visibility:owner only` or leading/trailing dashes, arrays, and `visibility:`-prefixed strings).
pub(crate) fn has_owner_only_visibility(tags: &[String], body: Option<&Value>) -> bool {
    let b = body.unwrap_or(&Value::Null);
    node_visibility_markers(tags, b)
        .iter()
        .any(|m| m == "owner_only" || is_normalized_owner_only(m, false))
        || tags.iter().any(|t| is_normalized_owner_only(t, true))
        || b.get("tags")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .any(|t| is_normalized_owner_only(t, true))
            })
}

/// Returns `true` when `id` or normalized `tags` identifies a `service_descriptor` (`service:*`).
pub(super) fn is_service_descriptor_target(id: &str, norm_tags: &[String]) -> bool {
    id.starts_with("service:")
        || norm_tags
            .iter()
            .any(|t| matches!(t.as_str(), "service_descriptor" | "kind:service_descriptor"))
}

/// Returns `true` when `tag` (trimmed, ASCII case-insensitive) is a policy node kind tag.
pub(super) fn is_policy_kind_tag(tag: &str) -> bool {
    let clean = tag.trim();
    clean.eq_ignore_ascii_case("kind:policy")
        || clean.eq_ignore_ascii_case("kind:rbac_policy")
        || clean.eq_ignore_ascii_case("kind:plugin_policy")
}

/// Returns `true` when `id` or any tag (trimmed, ASCII case-insensitive) identifies a policy,
/// RBAC, or plugin-policy node.
pub(super) fn is_policy_node_target(id: &str, tags: &[String]) -> bool {
    let clean = id.trim();
    clean.starts_with("policy:")
        || clean.starts_with("rbac:")
        || tags.iter().any(|t| is_policy_kind_tag(t))
}

/// Rejects `Precondition::NodeVersion` (and `EdgeExists`) probes against live
/// `visibility:owner_only` nodes for non-owner callers on `MultiUser` stores.
pub(super) async fn check_owner_only_preconditions(
    caller: &str,
    preconditions: &[Precondition],
    state: &Option<StateFn>,
) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for pre in preconditions {
        match pre {
            Precondition::NodeVersion { id, .. } => {
                let nid = id.trim();
                if !nid.is_empty() {
                    ids.insert(nid.to_string());
                }
            }
            Precondition::EdgeExists { src, dst, .. } => {
                let nid = src.trim();
                if !nid.is_empty() {
                    ids.insert(nid.to_string());
                }
                if let Handle::Node(id) = dst {
                    let d = id.trim();
                    if !d.is_empty() {
                        ids.insert(d.to_string());
                    }
                }
            }
            Precondition::TableVersion { .. } => {}
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    let Some(sf) = state.as_ref() else {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot evaluate node preconditions on multi-user store without state"
        )));
    };
    for nid in ids {
        let node = sf(format!("node:{nid}"))
            .await
            .map_err(|e| rbac_deny(&format!("failed to verify precondition node '{nid}': {e}")))?;
        if let Some(n) = node.filter(|n| n.get("deleted").and_then(Value::as_bool) != Some(true)) {
            let tags = json_node_tags(&n);
            let body = n.get("body");
            if has_owner_only_visibility(&tags, body) {
                return Err(OPAQUE_PERMISSION_DENIED.to_string());
            }
            let markers = node_visibility_markers(&tags, body.unwrap_or(&Value::Null));
            let owner = n.get("owner").and_then(Value::as_str).map(str::trim).unwrap_or("");
            if markers.iter().any(|m| m == "private" || m == "self") && owner != caller.trim() {
                return Err(OPAQUE_PERMISSION_DENIED.to_string());
            }
        }
    }
    Ok(())
}

/// Fetches a live existing node, failing closed on `StateFn` errors in `MultiUser` mode.
pub(super) async fn fetch_existing_node_checked(
    state: &Option<StateFn>,
    id: &str,
    strict_err: bool,
) -> Result<Option<Value>, String> {
    if id.is_empty() {
        return Ok(None);
    }
    let Some(sf) = state.as_ref() else {
        return if strict_err {
            Err(rbac_deny(&format!(
                "cannot verify existing node '{id}' on multi-user store without state"
            )))
        } else {
            Ok(None)
        };
    };
    match sf(format!("node:{id}")).await {
        Ok(v) => Ok(v),
        Err(e) if strict_err => {
            Err(rbac_deny(&format!("failed to read existing node '{id}': {e}")))
        }
        Err(_) => Ok(None),
    }
}

/// Records `Precondition::TableVersion` on keyed `store_members` rows relied on by a commit and
/// refreshes `rows` with the point-read values so concurrent demotions/revocations cannot slip
/// between the roster scan and commit.
pub(super) async fn pin_store_member_rows(
    state: &Option<StateFn>,
    caller: &str,
    meta: &Value,
    ops: &[CommitOp],
    rows: &mut Vec<StoreMember>,
) -> Result<(), String> {
    let touches = super::members::ops_touch_store_members(ops);
    if state.is_none() || (rows.is_empty() && !touches) {
        return Ok(());
    }
    let mut keys = BTreeSet::new();
    if is_human_principal(caller) {
        keys.insert(caller.trim().to_string());
    }
    if let Some(ctrl) = owned_agent_namespace_owner(caller) {
        keys.insert(ctrl);
    }
    if let Some(init) = meta.get("initiating_principal").and_then(Value::as_str).map(str::trim) {
        if is_human_principal(init) {
            keys.insert(init.to_string());
        }
    }
    if touches {
        for op in ops {
            if let CommitOp::TablePut { table, pk: SqlVal::Text(s), .. }
            | CommitOp::TablePatch { table, pk: SqlVal::Text(s), .. }
            | CommitOp::TableDelete { table, pk: SqlVal::Text(s), .. } = op
            {
                let clean = s.trim();
                if table.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE) && !clean.is_empty() {
                    keys.insert(clean.to_string());
                }
            }
        }
    }
    for pk in keys {
        let fresh = fetch_table_row_by_pk(state, STORE_MEMBERS_TABLE, &pk).await?;
        rows.retain(|m| m.principal.trim() != pk);
        if let Some(val) = fresh {
            let member: StoreMember = serde_json::from_value(val)
                .map_err(|e| format!("invalid store_members row '{pk}': {e}"))?;
            rows.push(member);
        }
    }
    Ok(())
}

/// Checks whether `store_members` is populated (`?limit=1`) and looks up `actor` (`?pk=<actor>`).
/// Returns `Ok(None)` when `store_members` is absent/empty, or `Ok(Some(Option<StoreMember>))`
/// when populated.
pub(crate) async fn lookup_store_member_if_populated(
    state: &Option<StateFn>,
    actor: &str,
) -> Result<Option<Option<StoreMember>>, String> {
    let Some(sf) = state.as_ref() else {
        return Err("cannot verify store_members without state reader".into());
    };
    if let Some(val) = fetch_table_row_by_pk(state, STORE_MEMBERS_TABLE, actor).await? {
        let member: StoreMember = serde_json::from_value(val)
            .map_err(|e| format!("invalid store_members row '{actor}': {e}"))?;
        return Ok(Some(Some(member)));
    }
    match sf(format!("table:{STORE_MEMBERS_TABLE}?limit=1")).await? {
        None => Ok(None),
        Some(Value::Array(rows)) if rows.is_empty() => Ok(None),
        Some(Value::Array(_)) => Ok(Some(None)),
        Some(_) => Err("invalid store_members state payload".into()),
    }
}

/// Returns `true` when a `human:*` review-event actor is permitted to trigger `.after`
/// review-inbox resolution: treats provenance in `meta` and `event_payload` as strictly
/// downward-only (rejecting `untrusted_data` or malformed values), checks `node:{actor}` (and its
/// distinct lowercase alias) for deletion/revocation, and checks `store_members` and `store:meta`
/// so `Guest`, suspended, revoked, unlisted, guest-only, and multi-user `human:owner` actors are
/// skipped.
pub(crate) async fn human_review_actor_allowed_after(
    actor: &str,
    meta: &Value,
    event_payload: &Value,
    sf: &StateFn,
) -> Result<bool, String> {
    let clean = actor.trim();
    if !is_human_principal(clean) {
        return Ok(false);
    }
    let meta_prov = parse_provenance_value(meta.get("provenance"));
    let ev_prov = parse_provenance_value(event_payload.get("provenance"));
    if meta_prov == Some(CommitProvenance::UntrustedData)
        || ev_prov == Some(CommitProvenance::UntrustedData)
    {
        return Ok(false);
    }
    let flags = read_human_actor_flags_state(sf, clean).await?;
    let state = Some(sf.clone());
    match lookup_store_member_if_populated(&state, clean).await? {
        Some(Some(m)) => {
            let status = m.parsed_status()?;
            let role = m.parsed_role()?;
            Ok(!flags.blocked
                && !clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && status == StoreMemberStatus::Active
                && role != StoreMemberRole::Guest)
        }
        Some(None) => Ok(false),
        None => {
            if flags.blocked {
                return Ok(false);
            }
            let mu = is_multi_user_state(&state).await?;
            Ok(!(mu
                && (clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) || flags.is_guest_only())))
        }
    }
}

/// Resolved human responder authority for `InboxResponseValidator` (`(is_owner, is_admin, multi_user)`).
pub(crate) async fn resolve_inbox_human_authority(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    state: &Option<StateFn>,
) -> Result<(bool, bool, bool), CommitError> {
    let deny = |m: String| CommitError::PermissionDenied(format!("permission denied: {m}"));
    let caller = ctx.caller.principal.trim();
    if !is_human_principal(caller) {
        return Err(deny("only human callers may respond to inbox prompts".into()));
    }
    let is_untrusted = ctx.auth.provenance == Some(CommitProvenance::UntrustedData)
        || ctx.meta.provenance == Some(CommitProvenance::UntrustedData);
    if is_untrusted {
        return Err(deny(format!("caller '{caller}' has untrusted_data provenance")));
    }
    let is_request = ctx.auth.provenance == Some(CommitProvenance::Request)
        || ctx.meta.provenance == Some(CommitProvenance::Request);
    let is_direct = |init: Option<&str>| {
        init.is_none_or(|i| crate::elevations::same_human_or_exact_principal(i, caller))
    };
    let direct_initiator = is_direct(ctx.meta.initiating_principal.as_deref())
        && is_direct(ctx.auth.initiating_principal.as_deref());
    // StoreHooks sets meta.caller_privilege to None on Request provenance while keeping
    // resolved Admin on auth.privilege unless the caller explicitly clamped it lower.
    let clamp = |p: CommitPrivilege| {
        if is_request && p == CommitPrivilege::Owner {
            return CommitPrivilege::None;
        }
        match ctx.meta.caller_privilege {
            Some(_)
                if is_request
                    && p == CommitPrivilege::Admin
                    && ctx.auth.privilege >= CommitPrivilege::Admin =>
            {
                CommitPrivilege::Admin
            }
            Some(cp) => p.min(cp),
            None => p,
        }
    };
    let flags = match state.as_ref() {
        Some(sf) => read_human_actor_flags_state(sf, caller)
            .await
            .map_err(CommitError::Backend)?,
        None => HumanActorNodeFlags::default(),
    };
    if flags.blocked {
        return Err(deny(format!("caller '{caller}' is suspended or revoked")));
    }
    if state.is_some() {
        if let Some(entry) = lookup_store_member_if_populated(state, caller)
            .await
            .map_err(CommitError::Backend)?
        {
            if caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
                return Err(deny(format!("caller '{caller}' is not an active store member")));
            }
            let Some(m) = entry else {
                return Err(deny(format!("caller '{caller}' is not an active store member")));
            };
            let role = m.parsed_role().map_err(CommitError::Backend)?;
            let status = m.parsed_status().map_err(CommitError::Backend)?;
            if status != StoreMemberStatus::Active || role == StoreMemberRole::Guest {
                return Err(deny(format!(
                    "caller '{caller}' is not an active non-guest store member"
                )));
            }
            let priv_tier = clamp(role.privilege());
            return Ok((
                priv_tier == CommitPrivilege::Owner && !is_request && direct_initiator,
                priv_tier == CommitPrivilege::Admin && direct_initiator,
                true,
            ));
        }
    }
    if let Some(t) = tenancy {
        match t {
            TenancyMode::MultiUser { .. } => {
                if caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                    || !tenancy_has_human_member_or_above(t, caller)
                {
                    return Err(deny(format!("caller '{caller}' is not an active non-guest member")));
                }
                let raw = if tenancy_has_human_owner(t, caller) {
                    CommitPrivilege::Owner
                } else if tenancy_has_human_admin(t, caller) {
                    CommitPrivilege::Admin
                } else {
                    CommitPrivilege::None
                };
                let p = clamp(raw);
                return Ok((
                    p == CommitPrivilege::Owner && !is_request && direct_initiator,
                    p == CommitPrivilege::Admin && direct_initiator,
                    true,
                ));
            }
            TenancyMode::SingleUser { .. } => {
                if !tenancy_has_human_owner(t, caller) {
                    return Err(deny(format!("caller '{caller}' is not the configured board owner")));
                }
                let mu = if ctx.auth.multi_user {
                    true
                } else {
                    is_multi_user_state(state).await.map_err(CommitError::Backend)?
                };
                if mu {
                    return Err(deny(format!("caller '{caller}' is not an active store member")));
                }
                return Ok((!is_request, false, false));
            }
        }
    }
    let mu = if ctx.auth.multi_user {
        true
    } else {
        is_multi_user_state(state).await.map_err(CommitError::Backend)?
    };
    if mu {
        if caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(deny(format!("caller '{caller}' is not an active non-guest store member")));
        }
        let p = clamp(ctx.auth.privilege);
        let is_owner = p == CommitPrivilege::Owner && !is_request && direct_initiator;
        let is_admin = p == CommitPrivilege::Admin && direct_initiator;
        if !is_owner && !is_admin && (flags.is_guest || ctx.auth.provenance.is_none()) {
            return Err(deny(format!("caller '{caller}' requires resolved non-guest authority")));
        }
        return Ok((is_owner, is_admin, true));
    }
    let is_owner = !is_request
        && (flags.is_owner || caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL));
    Ok((is_owner, flags.is_admin && direct_initiator, false))
}

/// Resolves the stored MIME type of a `blob:<sha256>` `blob_ref` node visible to a resolved
/// non-guest human `caller` via `StateFn`, failing closed on missing state, invalid IDs,
/// missing/deleted nodes, foreign-private, non-owner `owner_only`, or `channel_acls`-denied blobs
/// (returning `PermissionDenied` on visibility denials so `ProtectedWrites` retries strict-first
/// human commits once with resolved privilege).
pub(crate) async fn lookup_visible_blob_mime_state(
    raw_sha: &str,
    caller: &str,
    (is_owner, is_admin, multi_user): (bool, bool, bool),
    state: &Option<StateFn>,
) -> Result<String, CommitError> {
    use crate::blobs::{blob_node_id, normalize_mime, validate_blob_id, BLOB_REF_TAG};
    let sha = validate_blob_id(raw_sha).map_err(CommitError::Validation)?;
    let Some(sf) = state.as_ref() else {
        return Err(CommitError::Validation(format!(
            "cannot verify referenced blob '{sha}' without state reader"
        )));
    };
    let not_found = || CommitError::Validation(format!("referenced blob '{sha}' not found"));
    let Some(val) = sf(format!("node:{}", blob_node_id(&sha)))
        .await
        .map_err(CommitError::Backend)?
    else {
        return Err(not_found());
    };
    let node: Node = serde_json::from_value(val)
        .map_err(|e| CommitError::Backend(format!("invalid blob_ref node '{sha}': {e}")))?;
    if node.deleted
        || !node.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(BLOB_REF_TAG))
        || node
            .body
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.trim() != sha)
    {
        return Err(not_found());
    }
    let clean_caller = caller.trim();
    let deny_blob = || {
        // Return PermissionDenied so ProtectedWrites retries strict-first human commits once
        // with resolved Owner/Admin privilege before rejecting unauthorized callers.
        CommitError::PermissionDenied(format!(
            "permission denied: caller '{clean_caller}' cannot reference blob '{sha}'"
        ))
    };
    let markers = node_visibility_markers(&node.tags, &node.body);
    let foreign_private = markers.iter().any(|m| m == "private" || m == "self")
        && node.owner.trim() != clean_caller;
    let denied_owner_only =
        multi_user && !is_owner && has_owner_only_visibility(&node.tags, Some(&node.body));
    if foreign_private || denied_owner_only {
        return Err(deny_blob());
    }
    let mut channels = extract_all_channels(&node.tags, &node.body);
    extend_body_channel_lists(&node.body, &mut channels);
    if !channels.is_empty() {
        let role = if is_owner {
            PrincipalRole::Owner
        } else if is_admin {
            PrincipalRole::Admin
        } else {
            PrincipalRole::Member
        };
        for ch in &channels {
            if let Some((_, acl)) = fetch_channel_acl_state(state, sf, ch)
                .await
                .map_err(CommitError::Backend)?
            {
                if !acl.allows_read(clean_caller, None, true, role, true) {
                    return Err(deny_blob());
                }
            }
        }
    }
    Ok(normalize_mime(node.body.get("mime_type").and_then(Value::as_str)))
}

fn mime_matches_pattern(mime: &str, pattern: &str) -> bool {
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let p = pattern.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if m.is_empty() || p.is_empty() {
        return false;
    }
    if p == "*/*" || p == "*" {
        return true;
    }
    if let Some(prefix) = p.strip_suffix("/*") {
        return m.split_once('/').is_some_and(|(ty, _)| !prefix.is_empty() && ty == prefix);
    }
    m == p
}

fn extract_local_blob_id(uri: &str) -> Option<&str> {
    let path = uri.trim().split(['?', '#']).next().unwrap_or("");
    path.strip_prefix("/api/v1/blobs/")
        .or_else(|| path.strip_prefix("/api/blobs/"))
        .or_else(|| path.strip_prefix(crate::blobs::BLOB_NODE_PREFIX))
}

/// Validates `input_schema` and `accept_media` declarations on an `input_request` inbox body.
pub(crate) fn parse_inbox_prompt_constraints(
    prompt_body: &Value,
) -> Result<(Option<&Value>, Vec<String>), CommitError> {
    let schema = match prompt_body.get("input_schema") {
        None | Some(Value::Null) => None,
        Some(s) if s.is_object() => Some(s),
        Some(_) => {
            return Err(CommitError::Validation(
                "invalid inbox input_schema: must be a JSON object".into(),
            ));
        }
    };
    let accept_media = match prompt_body.get("accept_media") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err(CommitError::Validation(
                        "invalid inbox accept_media: entries must be strings".into(),
                    ));
                };
                let clean = s.trim();
                if !clean.is_empty() {
                    out.push(clean.to_string());
                }
            }
            out
        }
        Some(_) => {
            return Err(CommitError::Validation(
                "invalid inbox accept_media: must be an array of MIME patterns".into(),
            ));
        }
    };
    Ok((schema, accept_media))
}

/// Validates an `input_request` response payload against `prompt_body`'s `input_schema`,
/// `accept_media`, `MAX_INBOX_MEDIA_ATTACHMENTS`, and stored `blob:<sha256>` MIME/visibility.
pub(crate) async fn validate_inbox_input_response_state(
    raw_resp: &Value,
    prompt_body: &Value,
    caller: &str,
    auth: (bool, bool, bool),
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    use crate::inbox::MAX_INBOX_MEDIA_ATTACHMENTS;
    use impromptu_core::agent::Part;
    let (schema, accept_media) = parse_inbox_prompt_constraints(prompt_body)?;
    let parsed = crate::input_bridge::parse_inbox_input_response(raw_resp, schema)
        .map_err(CommitError::Validation)?;
    let allowed = |mime: &str| accept_media.iter().any(|p| mime_matches_pattern(mime, p));
    if !parsed.parts.is_empty() && accept_media.is_empty() {
        return Err(CommitError::Validation(
            "this input prompt does not accept media attachments".into(),
        ));
    }
    if parsed.parts.len() > MAX_INBOX_MEDIA_ATTACHMENTS {
        return Err(CommitError::Validation(format!(
            "too many media attachments (max {MAX_INBOX_MEDIA_ATTACHMENTS})"
        )));
    }
    let mut blob_ids = BTreeSet::new();
    for part in &parsed.parts {
        match part {
            Part::InlineData { mime_type, .. } => {
                if !allowed(mime_type) {
                    return Err(CommitError::Validation(format!(
                        "attachment mime_type '{mime_type}' is not allowed by accept_media"
                    )));
                }
            }
            Part::FileUri { mime_type, uri } => {
                if !allowed(mime_type) {
                    return Err(CommitError::Validation(format!(
                        "attachment mime_type '{mime_type}' is not allowed by accept_media"
                    )));
                }
                if let Some(raw_sha) = extract_local_blob_id(uri) {
                    blob_ids.insert(raw_sha.to_string());
                }
            }
            _ => {}
        }
    }
    if let Some(arr) = raw_resp.get("media").and_then(Value::as_array) {
        for item in arr {
            if let Some(raw_sha) = item
                .get("blob_sha256")
                .or_else(|| item.get("sha256"))
                .or_else(|| item.get("blob_id"))
                .and_then(Value::as_str)
            {
                blob_ids.insert(raw_sha.trim().to_ascii_lowercase());
            }
        }
    }
    for raw_sha in blob_ids {
        let stored_mime = lookup_visible_blob_mime_state(&raw_sha, caller, auth, state).await?;
        if !allowed(&stored_mime) {
            return Err(CommitError::Validation(format!(
                "stored blob mime_type '{stored_mime}' is not allowed by accept_media"
            )));
        }
    }
    Ok(())
}

/// Async `StateFn` counterpart of `tool_access_aod::check_tool_access_approver` preserving
/// controller-only scoping for user-owned agents and `Owner`/`Admin` scoping for team runners.
pub(crate) async fn check_tool_access_approver_state(
    node: &Node,
    caller: &str,
    auth: (bool, bool, bool),
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let deny = |m: String| CommitError::PermissionDenied(format!("permission denied: {m}"));
    check_eligible_aod_approver(node, caller).map_err(|e| {
        if e.starts_with(PERMISSION_DENIED_PREFIX) {
            CommitError::PermissionDenied(e)
        } else {
            CommitError::Validation(e)
        }
    })?;
    let (is_owner, is_admin, multi_user) = auth;
    let raw_p = node
        .body
        .get("principal")
        .filter(|v| !v.is_null())
        .or_else(|| node.body.get("agent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let owner = node.owner.trim();
    let owner_ctrl = if is_agent_principal(owner) {
        effective_controller_state(state, owner, ops)
            .await
            .map_err(CommitError::Backend)?
    } else {
        None
    };
    let body_ctrl = match raw_p.and_then(|p| canonical_caller_principal(p).ok()) {
        Some(canon) => effective_controller_state(state, &canon, ops)
            .await
            .map_err(CommitError::Backend)?,
        None => None,
    };
    let ctrl = if is_agent_principal(owner) && raw_p.is_some() {
        let same = match (&owner_ctrl, &body_ctrl) {
            (Some(oc), Some(bc)) => oc.eq_ignore_ascii_case(bc),
            (None, None) => true,
            _ => false,
        };
        if !same {
            return Err(deny(format!(
                "tool_access_request '{}' owner controller mismatches principal controller",
                node.id
            )));
        }
        owner_ctrl
    } else {
        if let (Some(oc), Some(bc)) = (&owner_ctrl, &body_ctrl) {
            if !oc.eq_ignore_ascii_case(bc) {
                return Err(deny(format!(
                    "tool_access_request '{}' owner controller mismatches principal controller",
                    node.id
                )));
            }
        }
        if let Some(c) = owner_ctrl.or(body_ctrl) {
            Some(c)
        } else if raw_p.is_none() {
            effective_controller_state(state, owner, ops)
                .await
                .map_err(CommitError::Backend)?
        } else {
            None
        }
    };
    if let Some(ctrl) = ctrl {
        if !caller.eq_ignore_ascii_case(&ctrl) {
            return Err(deny(format!(
                "caller '{caller}' cannot resolve host-local tool_access_request '{}' controlled by '{ctrl}'",
                node.id
            )));
        }
        return Ok(());
    }
    if multi_user && !is_owner && !is_admin {
        return Err(deny(format!(
            "caller '{caller}' cannot resolve team tool_access_request '{}' (requires Store Owner or Admin)",
            node.id
        )));
    }
    Ok(())
}

/// Collects every distinct channel referenced by `tags` (`channel:*`), `body["channel"]`, and
/// `body["tags"]` (`channel:*`), including the [`normalize_tag`]-canonicalized channel alongside
/// any distinct raw tag value so unnormalized tags cannot bypass lowercase ACLs while mixed-case
/// `ChannelAcl` primary keys still match (canonical lowercase tags emit a single entry).
pub(super) fn extract_all_channels(tags: &[String], body: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let push_tag = |raw: &str, dst: &mut BTreeSet<String>| {
        let trimmed = raw.trim();
        if let Some((prefix, rest)) = trimmed.split_once(':') {
            if prefix.eq_ignore_ascii_case("channel") {
                let clean = rest.trim();
                if !clean.is_empty() {
                    dst.insert(clean.to_string());
                }
            }
        }
        if let Ok(norm) = normalize_tag(trimmed) {
            if let Some(rest) = norm.strip_prefix("channel:") {
                if !rest.is_empty() {
                    dst.insert(rest.to_string());
                }
            }
        }
    };
    for t in tags {
        push_tag(t, &mut out);
    }
    if let Some(ch) = body.get("channel").and_then(Value::as_str).map(str::trim) {
        if !ch.is_empty() {
            out.insert(ch.to_string());
        }
    }
    if let Some(arr) = body.get("tags").and_then(Value::as_array) {
        for t in arr.iter().filter_map(Value::as_str) {
            push_tag(t, &mut out);
        }
    }
    out
}

/// Appends non-empty channel names from `body["channels"]` and `body["visibility_channels"]`.
pub(super) fn extend_body_channel_lists(body: &Value, dst: &mut BTreeSet<String>) {
    for key in ["channels", "visibility_channels"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            for ch in arr.iter().filter_map(Value::as_str).map(str::trim) {
                if !ch.is_empty() {
                    dst.insert(ch.to_string());
                }
            }
        }
    }
}

pub(super) fn parse_json_string_list(v: Option<&Value>) -> Option<Vec<String>> {
    match v? {
        Value::Array(arr) => arr
            .iter()
            .map(|x| x.as_str().map(|s| s.trim().to_string()))
            .collect(),
        Value::String(s) => serde_json::from_str::<Vec<String>>(s)
            .ok()
            .map(|v| v.into_iter().map(|x| x.trim().to_string()).collect()),
        _ => None,
    }
}

fn parse_json_role_list(v: Option<&Value>) -> Option<Vec<PrincipalRole>> {
    match v? {
        Value::Array(_) => serde_json::from_value(v?.clone()).ok(),
        Value::String(s) => serde_json::from_str::<Vec<PrincipalRole>>(s).ok(),
        _ => None,
    }
}

fn parse_owner_only_bool(v: Option<&Value>, default_when_absent: bool) -> bool {
    match v {
        None | Some(Value::Null) => default_when_absent,
        Some(Value::Bool(b)) => *b,
        // Cold-opened SQLite schema introspection surfaces Bool columns as INTEGER (0/1).
        Some(Value::Number(n)) if n.as_i64() == Some(0) => false,
        _ => true,
    }
}

/// Returns `true` when `deny_principals` denies `principal` or `initiator` via exact `"*"`
/// (including when both principals are empty), exact match, or bare `human:`/`agent:`-stripped
/// name match.
pub(super) fn deny_list_matches(
    deny_principals: &[String],
    principal: &str,
    initiator: Option<&str>,
) -> bool {
    if deny_principals.iter().any(|d| d.trim() == "*") {
        return true;
    }
    let matches_one = |who: &str| {
        let clean = who.trim();
        if clean.is_empty() {
            return false;
        }
        let bare = clean
            .strip_prefix("human:")
            .or_else(|| clean.strip_prefix("agent:"))
            .unwrap_or(clean);
        deny_principals.iter().any(|d| {
            let entry = d.trim();
            !entry.is_empty() && (entry == clean || entry == bare)
        })
    };
    matches_one(principal) || initiator.is_some_and(matches_one)
}

/// Normalized channel ACL decoded from either `table:channel_acls` (including cold-opened SQLite
/// introspected JSON-as-text / bool-as-int values) or a legacy `node:channel_acl:<ch>` node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedChannelAcl {
    pub deny_all: bool,
    pub deny_principals: Vec<String>,
    pub allow_principals: Vec<String>,
    pub legacy_write_principals: Vec<String>,
    pub read_roles: Vec<PrincipalRole>,
    pub write_roles: Vec<PrincipalRole>,
    pub has_read_roles: bool,
    pub owner_only_write: bool,
    pub scope_entry: ScopeAclEntry,
}

impl ParsedChannelAcl {
    pub(super) fn from_table_row(row: &Value) -> Self {
        let (deny_all, deny_principals) = match parse_json_string_list(row.get("deny_principals")) {
            Some(list) => (false, list),
            None => (true, Vec::new()),
        };
        let mut scope_entry = parse_scope_acl_entry(row);
        if deny_all {
            scope_entry.corrupted_deny = true;
        }
        Self {
            deny_all,
            deny_principals,
            allow_principals: parse_json_string_list(row.get("allow_principals"))
                .unwrap_or_default(),
            legacy_write_principals: Vec::new(),
            read_roles: parse_json_role_list(row.get("read_roles")).unwrap_or_default(),
            write_roles: parse_json_role_list(row.get("write_roles")).unwrap_or_default(),
            has_read_roles: true,
            owner_only_write: parse_owner_only_bool(row.get("owner_only_write"), true),
            scope_entry,
        }
    }

    pub(super) fn from_legacy_node(body: &Value) -> Self {
        let (deny_all, deny_principals) = match body.get("deny_principals") {
            None | Some(Value::Null) => (false, Vec::new()),
            some => match parse_json_string_list(some) {
                Some(list) => (false, list),
                None => (true, Vec::new()),
            },
        };
        let mut scope_entry = parse_scope_acl_entry(body);
        if deny_all {
            scope_entry.corrupted_deny = true;
        }
        let has_read_roles = body.get("read_roles").is_some_and(|v| !v.is_null());
        Self {
            deny_all,
            deny_principals,
            allow_principals: parse_json_string_list(body.get("allow_principals"))
                .unwrap_or_default(),
            legacy_write_principals: parse_json_string_list(body.get("write_principals"))
                .unwrap_or_default(),
            read_roles: parse_json_role_list(body.get("read_roles")).unwrap_or_default(),
            write_roles: parse_json_role_list(body.get("write_roles")).unwrap_or_default(),
            has_read_roles,
            owner_only_write: parse_owner_only_bool(body.get("owner_only_write"), false),
            scope_entry,
        }
    }

    pub(super) fn uses_hierarchical_scope(&self) -> bool {
        self.scope_entry.parent_scope_id.is_some()
            || self.scope_entry.isolated
            || !self.scope_entry.member_roles.is_empty()
            || self.scope_entry.read_party.is_some()
            || self.scope_entry.write_party.is_some()
    }

    pub(super) fn denies(&self, principal: &str, initiator: Option<&str>) -> bool {
        self.deny_all || deny_list_matches(&self.deny_principals, principal, initiator)
    }

    pub(super) fn explicitly_allows(&self, principal: &str, is_human: bool) -> bool {
        let clean = principal.trim();
        let bare_human = is_human.then(|| clean.strip_prefix("human:").unwrap_or(clean));
        self.allow_principals
            .iter()
            .any(|a| a == clean || bare_human.is_some_and(|b| a == b))
    }

    pub(super) fn allows_read(
        &self,
        principal: &str,
        controller: Option<&str>,
        is_human: bool,
        role: PrincipalRole,
        is_authorized_non_guest: bool,
    ) -> bool {
        if self.denies(principal, controller) {
            return false;
        }
        if role == PrincipalRole::Guest {
            return self.has_read_roles && self.read_roles.contains(&PrincipalRole::Guest);
        }
        if role == PrincipalRole::Owner || self.explicitly_allows(principal, is_human) {
            return true;
        }
        if !self.has_read_roles {
            return is_authorized_non_guest;
        }
        self.read_roles.contains(&role)
    }

    fn legacy_allows_write(&self, principal: &str, bare: &str) -> bool {
        self.legacy_write_principals
            .iter()
            .any(|w| w == "*" || w == principal || w == bare)
    }
}

pub(super) fn to_policy_role(r: PrincipalRole) -> PolicyRole {
    match r {
        PrincipalRole::Owner => PolicyRole::Owner,
        PrincipalRole::Admin => PolicyRole::Admin,
        PrincipalRole::Member => PolicyRole::Member,
        PrincipalRole::Agent => PolicyRole::Agent,
        PrincipalRole::Guest => PolicyRole::Guest,
    }
}

fn commit_caller_role(ctx: &CommitOpCtx<'_>) -> PrincipalRole {
    if ctx.is_human_admin {
        return PrincipalRole::Admin;
    }
    if ctx.is_human {
        if ctx
            .tenancy
            .as_ref()
            .is_some_and(|t| tenancy_has_human_member_or_above(t, ctx.caller))
        {
            return PrincipalRole::Member;
        }
        return PrincipalRole::Guest;
    }
    if ctx.caller.starts_with("agent:")
        || ctx.caller.starts_with("worker")
        || ctx.caller.starts_with("plugin:")
    {
        return PrincipalRole::Agent;
    }
    PrincipalRole::Guest
}

async fn fetch_channel_acl_exact_state(
    state: &Option<StateFn>,
    sf: &StateFn,
    ch: &str,
) -> Result<Option<ParsedChannelAcl>, String> {
    match fetch_table_row_by_pk(state, CHANNEL_ACLS_TABLE, ch).await {
        Ok(Some(row)) => Ok(Some(ParsedChannelAcl::from_table_row(&row))),
        Ok(None) => {
            let node_id = format!("channel_acl:{ch}");
            if validate_id("node id", &node_id).is_err() {
                return Ok(None);
            }
            let node = sf(format!("node:{node_id}"))
                .await
                .map_err(|e| format!("failed to read channel ACL node for '{ch}': {e}"))?;
            Ok(node
                .filter(|n| n.get("deleted").and_then(Value::as_bool) != Some(true))
                .map(|n| ParsedChannelAcl::from_legacy_node(n.get("body").unwrap_or(&n))))
        }
        Err(e) => Err(format!("failed to read channel ACL for '{ch}': {e}")),
    }
}

async fn fetch_channel_acl_state(
    state: &Option<StateFn>,
    sf: &StateFn,
    ch: &str,
) -> Result<Option<(String, ParsedChannelAcl)>, String> {
    if let Some(acl) = fetch_channel_acl_exact_state(state, sf, ch).await? {
        return Ok(Some((ch.to_string(), acl)));
    }
    let lc = ch.to_ascii_lowercase();
    if lc != ch {
        if let Some(acl) = fetch_channel_acl_exact_state(state, sf, &lc).await? {
            return Ok(Some((lc, acl)));
        }
    }
    Ok(None)
}

/// Checks channel write access for a non-owner commit against `table:channel_acls?pk=<channel>`
/// (recording `Precondition::TableVersion`), falling back to legacy `node:channel_acl:<channel>`
/// only when no table row exists, and to the ASCII-lowercased key when `channel` is mixed-case.
pub(super) async fn check_channel_acl_write(
    ctx: &CommitOpCtx<'_>,
    channel: &str,
) -> Result<(), String> {
    let ch = channel.trim();
    if ch.is_empty() {
        return Ok(());
    }
    let Some(sf) = ctx.state.as_ref() else {
        return if ctx.is_multi_user {
            Err(rbac_deny(&format!(
                "cannot verify channel ACL for '{ch}' on multi-user store without state"
            )))
        } else {
            Ok(())
        };
    };
    let Some((matched_ch, acl)) = fetch_channel_acl_state(ctx.state, sf, ch)
        .await
        .map_err(|e| rbac_deny(&e))?
    else {
        return Ok(());
    };
    let owned_ctrl = ctx
        .is_multi_user
        .then(|| owned_agent_namespace_owner(ctx.caller))
        .flatten();
    let init = ctx
        .meta
        .get("initiating_principal")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let caller = ctx.caller;
    if acl.denies(caller, init) || acl.denies(caller, owned_ctrl.as_deref()) {
        return Err(rbac_deny(&format!(
            "channel ACL for '{matched_ch}' explicitly denies '{caller}'"
        )));
    }
    let role = commit_caller_role(ctx);
    if acl.uses_hierarchical_scope() {
        let mut chain = vec![Some(acl.scope_entry.clone())];
        let mut cur_parent = acl.scope_entry.parent_scope_id.clone();
        let mut visited = BTreeSet::from([matched_ch.to_ascii_lowercase()]);
        for _ in 0..MAX_SCOPE_INHERITANCE_HOPS {
            let Some(p) = cur_parent.take() else { break };
            let key = p.trim().to_ascii_lowercase();
            if key.is_empty() || !visited.insert(key) {
                break;
            }
            if let Some((_, p_acl)) = fetch_channel_acl_state(ctx.state, sf, &p)
                .await
                .map_err(|e| rbac_deny(&e))?
            {
                cur_parent = p_acl.scope_entry.parent_scope_id.clone();
                chain.push(Some(p_acl.scope_entry));
            } else {
                chain.push(None);
            }
        }
        let ctrl = owned_ctrl.as_deref().or(init);
        let eval = evaluate_scope_chain(
            ScopeSubject {
                principal: caller,
                controller: ctrl,
                is_human: ctx.is_human,
                role: to_policy_role(role),
            },
            ScopeOpKind::Write,
            PolicyRole::Admin,
            None,
            &chain,
        );
        if eval.allowed || elevs_grant_group(ctx.active_elevs, "channels_admin", Some(&matched_ch))
        {
            return Ok(());
        }
        return Err(rbac_deny(&format!(
            "channel ACL for '{matched_ch}' denies write to '{caller}'"
        )));
    }
    if acl.owner_only_write {
        return Err(rbac_deny(&format!(
            "channel '{matched_ch}' is owner-only write (denied '{caller}')"
        )));
    }
    if (role != PrincipalRole::Guest
        && (acl.explicitly_allows(caller, ctx.is_human)
            || acl.legacy_allows_write(caller, ctx.bare_caller)))
        || acl.write_roles.contains(&role)
        || elevs_grant_group(ctx.active_elevs, "channels_admin", Some(&matched_ch))
    {
        return Ok(());
    }
    Err(rbac_deny(&format!(
        "channel ACL for '{matched_ch}' denies write to '{caller}'"
    )))
}

pub(super) async fn check_channels_acl_write(
    ctx: &CommitOpCtx<'_>,
    channels: &BTreeSet<String>,
) -> Result<(), String> {
    for ch in channels {
        check_channel_acl_write(ctx, ch).await?;
    }
    Ok(())
}

pub(super) fn is_model_selection_state_node(id: &str) -> bool {
    let Some((actor, key)) = parse_actor_state_node_id(id.trim()) else {
        return false;
    };
    if !actor.starts_with("agent:") {
        return false;
    }
    key == "model_hint"
        || key == "models.active"
        || key == "models.branch"
        || key.starts_with("models.virtual.")
}

async fn state_has_live_message(sf: &StateFn, msg_id: &str) -> bool {
    let clean = msg_id.trim();
    if clean.is_empty() {
        return false;
    }
    sf(format!("node:{clean}"))
        .await
        .ok()
        .flatten()
        .is_some_and(|n| {
            n.get("deleted").and_then(Value::as_bool) != Some(true)
                && json_node_has_any_tag(&n, &["message"])
        })
}

pub(super) fn batch_consumes_one_shot_row(ops: &[CommitOp], target_id: &str) -> bool {
    let want = target_id.trim();
    !want.is_empty()
        && ops.iter().any(|op| match op {
            CommitOp::TablePut { table, pk, values, .. }
                if table.trim().eq_ignore_ascii_case("elevations") =>
            {
                matches!(pk, SqlVal::Text(s) if s.trim() == want)
                    && sql_text(values, "status") == Some("dropped")
                    && sql_int(values, "consumed_at").is_some()
                    && sql_text(values, "target_host").is_some_and(|s| !s.is_empty())
                    && sql_text(values, "one_shot_action").is_some_and(|s| !s.is_empty())
            }
            _ => false,
        })
}

async fn check_lead_active_elevation_insert(
    rbac_cfg: &RbacConfig,
    ctx: &CommitOpCtx<'_>,
    sf: &StateFn,
    pk_str: &str,
    principal: &str,
    values: &BTreeMap<String, SqlVal>,
) -> Result<(), String> {
    use crate::elevations::{
        canonicalize_agent_principal, normalize_role_name, ELEVATIONS_POLICY_NODE_ID,
        MAX_ELEVATION_TTL_MS, MAX_ONE_SHOT_ELEVATION_TTL_MS,
    };
    let caller = ctx.caller;
    let raw_policy = sf(format!("node:{ELEVATIONS_POLICY_NODE_ID}"))
        .await
        .map_err(|e| rbac_deny(&format!("failed to read '{ELEVATIONS_POLICY_NODE_ID}': {e}")))?
        .filter(|n| n.get("deleted").and_then(Value::as_bool) != Some(true));
    if let Some(ref pnode) = raw_policy {
        let powner = pnode.get("owner").and_then(Value::as_str).unwrap_or("");
        if !state_is_human_owner(ctx.tenancy, powner, sf).await {
            return Err(rbac_deny(&format!(
                "caller '{caller}' rejected: '{ELEVATIONS_POLICY_NODE_ID}' owned by non-owner '{powner}'"
            )));
        }
    }
    let policy_body = raw_policy.as_ref().and_then(|n| n.get("body"));
    let lead_role_tags: Vec<String> = match policy_body.and_then(|b| b.get("lead_roles")) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|r| normalize_role_name(r).ok())
            .map(|r| format!("role:{r}"))
            .collect(),
        Some(_) => {
            return Err(rbac_deny(&format!(
                "caller '{caller}' rejected: malformed lead_roles in '{ELEVATIONS_POLICY_NODE_ID}'"
            )));
        }
        None => rbac_cfg
            .elevation_lead_roles
            .iter()
            .filter_map(|r| normalize_role_name(r).ok())
            .map(|r| format!("role:{r}"))
            .collect(),
    };
    let lead_refs: Vec<&str> = lead_role_tags.iter().map(String::as_str).collect();
    let is_lead = caller.starts_with("agent:")
        && !lead_refs.is_empty()
        && ctx.caller_node.is_some_and(|n| {
            n.get("deleted").and_then(Value::as_bool) != Some(true)
                && json_node_has_any_tag(n, &lead_refs)
                && !json_node_has_any_tag(n, REVOKED_PRINCIPAL_TAGS)
        });
    if !is_lead {
        return Err(rbac_deny(&format!(
            "caller '{caller}' can only insert 'pending' elevations, got 'active'"
        )));
    }
    let initiator = sql_text(values, "initiating_principal").unwrap_or("");
    if matches!(
        ctx.eff_prov,
        Some(CommitProvenance::Request | CommitProvenance::UntrustedData)
    ) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' active elevation '{pk_str}' requires Directive provenance"
        )));
    }
    if !state_is_human_owner(ctx.tenancy, initiator, sf).await {
        return Err(rbac_deny(&format!(
            "caller '{caller}' active elevation '{pk_str}' requires human owner initiating_principal, got '{initiator}'"
        )));
    }
    for forbidden in ["dropped_by", "drop_reason", "dropped_at", "consumed_at"] {
        if values.get(forbidden).is_some_and(|v| !v.is_null()) {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot set '{forbidden}' on active elevation '{pk_str}'"
            )));
        }
    }
    if sql_text(values, "requested_by") != Some(caller)
        || sql_text(values, "approved_by") != Some(caller)
    {
        return Err(rbac_deny(&format!(
            "caller '{caller}' must record itself as requested_by and approved_by on '{pk_str}'"
        )));
    }
    let (Some(ttl_ms), Some(approved_at), Some(expires_at)) = (
        sql_int(values, "ttl_ms"),
        sql_int(values, "approved_at"),
        sql_int(values, "expires_at"),
    ) else {
        return Err(rbac_deny(&format!(
            "caller '{caller}' active elevation '{pk_str}' missing ttl_ms/approved_at/expires_at"
        )));
    };
    let has_target_host = values.get("target_host").is_some_and(|v| !v.is_null());
    let has_one_shot_action = values.get("one_shot_action").is_some_and(|v| !v.is_null());
    let target_host = sql_text(values, "target_host");
    let one_shot_action = sql_text(values, "one_shot_action");
    let is_one_shot = has_target_host || has_one_shot_action;
    let max_ttl = if is_one_shot {
        MAX_ONE_SHOT_ELEVATION_TTL_MS
    } else {
        MAX_ELEVATION_TTL_MS
    };
    if ttl_ms <= 0
        || ttl_ms > max_ttl
        || approved_at.checked_add(ttl_ms) != Some(expires_at)
        || approved_at > ctx.now_ms
        || expires_at > ctx.now_ms.saturating_add(max_ttl)
    {
        return Err(rbac_deny(&format!(
            "caller '{caller}' active elevation '{pk_str}' has invalid TTL window"
        )));
    }

    if is_one_shot {
        let (Some(host), Some(action)) = (target_host, one_shot_action) else {
            return Err(rbac_deny(&format!(
                "caller '{caller}' one-shot elevation '{pk_str}' requires target_host and one_shot_action"
            )));
        };
        let valid_target = principal.starts_with("agent:")
            && canonicalize_agent_principal("principal", principal)
                .is_ok_and(|c| c == principal && c != caller);
        if host.is_empty()
            || action.is_empty()
            || host.contains('*')
            || action.contains('*')
            || !valid_target
        {
            return Err(rbac_deny(&format!(
                "caller '{caller}' invalid one-shot target/host/action on '{pk_str}'"
            )));
        }
        if let Some(tnode) = sf(format!("node:{principal}"))
            .await
            .map_err(|e| rbac_deny(&format!("failed to read target node '{principal}': {e}")))?
            .filter(|n| n.get("deleted").and_then(Value::as_bool) != Some(true))
        {
            if json_node_has_any_tag(&tnode, REVOKED_PRINCIPAL_TAGS) {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot delegate one-shot elevation to suspended/revoked '{principal}'"
                )));
            }
        }
        let expected_scopes = serde_json::json!([action]);
        let actual_scopes = values.get("scopes").map(sql_val_to_json);
        if actual_scopes.as_ref() != Some(&expected_scopes) {
            return Err(rbac_deny(&format!(
                "caller '{caller}' one-shot elevation '{pk_str}' scopes must equal ['{action}']"
            )));
        }
        if values
            .get("request_message_id")
            .is_some_and(|v| !v.is_null())
        {
            let Some(msg_id) = sql_text(values, "request_message_id").filter(|s| !s.is_empty())
            else {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' one-shot request_message_id on '{pk_str}' must be non-empty text"
                )));
            };
            if !state_has_live_message(sf, msg_id).await {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cited request_message_id '{msg_id}' is not an active message"
                )));
            }
        }
        return Ok(());
    }

    if principal != caller && principal != ctx.bare_caller {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot self-serve elevation for principal '{principal}'"
        )));
    }
    let valid_scopes = values
        .get("scopes")
        .map(sql_val_to_json)
        .as_ref()
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().all(|v| {
                v.as_str()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty() && !s.contains('*'))
            })
        });
    if !valid_scopes {
        return Err(rbac_deny(&format!(
            "caller '{caller}' self-serve elevation '{pk_str}' carries invalid or wildcard scopes"
        )));
    }
    let Some(msg_id) = sql_text(values, "request_message_id").filter(|s| !s.is_empty()) else {
        return Err(rbac_deny(&format!(
            "caller '{caller}' self-serve elevation '{pk_str}' requires request_message_id"
        )));
    };
    if !state_has_live_message(sf, msg_id).await {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cited request_message_id '{msg_id}' is not an active message"
        )));
    }
    let group_key = sql_text(values, "power_group").unwrap_or("");
    let allowed = match policy_body.and_then(|b| b.get("self_serve_groups")) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|g| PowerGroup::parse_key(g).ok())
            .any(|pg| pg.as_key() == group_key),
        Some(_) => false,
        None => rbac_cfg
            .elevation_self_serve_groups
            .iter()
            .filter_map(|g| PowerGroup::parse_key(g).ok())
            .any(|pg| pg.as_key() == group_key),
    };
    if !allowed {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot self-serve non-allowlisted group '{group_key}'"
        )));
    }
    Ok(())
}

pub(super) async fn check_elevation_table_put(
    rbac_cfg: &RbacConfig,
    ctx: &CommitOpCtx<'_>,
    pk: &SqlVal,
    values: &BTreeMap<String, SqlVal>,
) -> Result<(), String> {
    let caller = ctx.caller;
    let bare_caller = ctx.bare_caller;
    let Some(sf) = ctx.state.as_ref() else {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify elevations table without state verification"
        )));
    };
    let pk_str = match pk {
        SqlVal::Text(s) => s.trim(),
        _ => "",
    };
    let row_id = sql_text(values, "id").unwrap_or("");
    if pk_str.is_empty() || row_id != pk_str {
        return Err(rbac_deny(&format!(
            "caller '{caller}' elevation row id '{row_id}' must match primary key '{pk_str}'"
        )));
    }
    let principal = sql_text(values, "principal").unwrap_or("");
    let next_status = sql_text(values, "status").unwrap_or("");
    let existing = fetch_table_row_by_pk(ctx.state, ELEVATIONS_TABLE, pk_str)
        .await
        .map_err(|e| rbac_deny(&format!("caller '{caller}' {e}")))?;
    match existing {
        None => {
            if next_status == "active" {
                return check_lead_active_elevation_insert(
                    rbac_cfg, ctx, sf, pk_str, principal, values,
                )
                .await;
            }
            if principal != caller && principal != bare_caller {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify elevation for principal '{principal}'"
                )));
            }
            if next_status != "pending" {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' can only insert 'pending' elevations, got '{next_status}'"
                )));
            }
            for forbidden in [
                "approved_by",
                "approved_at",
                "expires_at",
                "dropped_by",
                "drop_reason",
                "dropped_at",
                "consumed_at",
                "target_host",
                "one_shot_action",
            ] {
                if values.get(forbidden).is_some_and(|v| !v.is_null()) {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot set '{forbidden}' on pending elevation '{pk_str}'"
                    )));
                }
            }
            Ok(())
        }
        Some(prev) => {
            if next_status == "active"
                && prev.get("status").and_then(Value::as_str).map(str::trim) == Some("pending")
                && ctx.is_human
            {
                return check_admin_elevation_approval_async(&AdminElevationApprovalCtx {
                    tenancy: ctx.tenancy,
                    fallback: &rbac_cfg.elevation_approval_policy,
                    caller,
                    is_human_admin: ctx.is_human_admin,
                    pk_str,
                    prev: &prev,
                    values,
                    ops: ctx.ops,
                    state: ctx.state,
                    now_ms: ctx.now_ms,
                })
                .await
                .map_err(|e| rbac_deny(&e));
            }
            use crate::elevations::same_agent_principal;
            let prev_principal = prev
                .get("principal")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let prev_is_one_shot = prev
                .get("target_host")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                && prev
                    .get("one_shot_action")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
            let prev_consumed = prev.get("consumed_at").unwrap_or(&Value::Null);
            let prev_req_by = prev
                .get("requested_by")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let prev_app_by = prev
                .get("approved_by")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let is_holder = prev_principal == caller
                || prev_principal == bare_caller
                || (prev_is_one_shot && same_agent_principal(prev_principal, caller));
            let is_one_shot_issuer = prev_is_one_shot
                && prev_consumed.is_null()
                && same_agent_principal(prev_req_by, caller)
                && same_agent_principal(prev_app_by, caller);
            if !is_holder && !is_one_shot_issuer {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot drop elevation '{pk_str}' belonging to '{prev_principal}'"
                )));
            }
            if principal != prev_principal {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot alter immutable field 'principal' while dropping elevation '{pk_str}'"
                )));
            }
            let prev_status = prev
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if next_status != "dropped" || !matches!(prev_status, "pending" | "active") {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot transition elevation '{pk_str}' from '{prev_status}' to '{next_status}'"
                )));
            }
            for immutable in [
                "id",
                "principal",
                "initiating_principal",
                "power_group",
                "scopes",
                "ttl_ms",
                "reason",
                "request_message_id",
                "target_host",
                "one_shot_action",
                "requested_by",
                "created_at",
                "approved_by",
                "approved_at",
                "expires_at",
            ] {
                let prev_val = prev.get(immutable).unwrap_or(&Value::Null);
                let next_val = values.get(immutable).map(sql_val_to_json).unwrap_or(Value::Null);
                if &next_val != prev_val {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot alter immutable field '{immutable}' while dropping elevation '{pk_str}'"
                    )));
                }
            }
            let next_consumed = values
                .get("consumed_at")
                .map(sql_val_to_json)
                .unwrap_or(Value::Null);
            if &next_consumed != prev_consumed {
                let valid_one_shot_consume = is_holder
                    && prev_status == "active"
                    && prev_consumed.is_null()
                    && prev_is_one_shot
                    && next_consumed.as_i64().is_some_and(|ts| {
                        prev.get("expires_at")
                            .and_then(Value::as_i64)
                            .is_some_and(|exp| ts < exp)
                    });
                if !valid_one_shot_consume {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot alter immutable field 'consumed_at' while dropping elevation '{pk_str}'"
                    )));
                }
            }
            let dropped_by = sql_text(values, "dropped_by").unwrap_or("");
            if (dropped_by != caller && dropped_by != bare_caller)
                || sql_int(values, "dropped_at").is_none()
            {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' must record dropped_by/dropped_at when dropping '{pk_str}'"
                )));
            }
            Ok(())
        }
    }
}

pub(super) fn has_host_delegated_tags(meta: &Value) -> bool {
    let Some(arr) = meta.get("delegated_tags").and_then(Value::as_array) else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    !arr.iter().filter_map(Value::as_str).any(|t| {
        let clean = t.trim().to_ascii_lowercase();
        matches!(clean.as_str(), "role:owner" | "role:admin" | "role:editor")
    })
}

fn protected_agent_tags(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| {
            t == "agent"
                || t == "actor"
                || t.starts_with("model:")
                || t.starts_with("role:")
                || t.starts_with("kind:")
        })
        .collect()
}

fn json_obj_or_empty(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => serde_json::json!({}),
        Some(other) => other.clone(),
    }
}

fn json_arr_or_empty(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => serde_json::json!([]),
        Some(other) => other.clone(),
    }
}

fn meta_model_value(body: &Value) -> Option<&Value> {
    body.get("meta")
        .and_then(|m| m.get("model"))
        .filter(|v| !v.is_null())
}

pub(super) struct AgentNodePut<'a> {
    pub caller: &'a str,
    pub id: &'a str,
    pub tags: &'a [String],
    pub body: &'a Value,
    pub existing: Option<&'a Value>,
    pub existing_tags: &'a [String],
    pub host_delegated: bool,
}

pub(super) fn check_agent_node_put(req: AgentNodePut<'_>) -> Result<(), String> {
    let AgentNodePut {
        caller,
        id,
        tags,
        body,
        existing,
        existing_tags,
        host_delegated,
    } = req;
    if id.is_empty() || id != caller {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot create or modify agent node '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    let Some(ex) = existing else {
        if host_delegated {
            return Ok(());
        }
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot self-create agent node '{id}' without Owner directive or roster_admin elevation"
        )));
    };
    if host_delegated {
        return Ok(());
    }
    let ex_body = ex.get("body").unwrap_or(&Value::Null);
    if json_obj_or_empty(ex_body.get("spec")) != json_obj_or_empty(body.get("spec")) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate agent spec/model on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    if meta_model_value(ex_body) != meta_model_value(body) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate meta.model on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    if json_arr_or_empty(ex_body.get("endpoints")) != json_arr_or_empty(body.get("endpoints")) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate endpoints on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    if protected_agent_tags(tags) != protected_agent_tags(existing_tags) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate protected role/model tags on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    Ok(())
}

pub(crate) fn query_all_target_events_store(
    store: &dyn StoreBackend,
    target_id: &str,
) -> Result<Vec<impromptu_core::state::StoreEvent>, String> {
    const PAGE_LIMIT: usize = 500;
    const MAX_PAGES: usize = 20;
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..MAX_PAGES {
        let batch = store.events_query(impromptu_core::state::EventQuery {
            since_seq,
            any_of: vec![impromptu_core::state::EventFilter {
                targets: vec![target_id.to_string()],
                ..Default::default()
            }],
            limit: Some(PAGE_LIMIT),
            ..Default::default()
        })?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(format!(
        "event history for '{target_id}' exceeded maximum bounded pages"
    ))
}

pub(crate) fn resolve_aod_op_and_params_sha(
    node_body: &Value,
    policy: &ApprovalPolicy,
) -> (String, String) {
    let op = policy
        .op
        .clone()
        .or_else(|| {
            node_body
                .get("op")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "tool_access.grant".to_string());
    let params_sha = policy
        .params_sha256
        .clone()
        .or_else(|| {
            node_body
                .get("params_sha256")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            sha256_hex_json(&serde_json::json!({
                "tool": node_body.get("tool"),
                "scope": node_body.get("scope"),
                "action": node_body.get("action"),
                "target": node_body.get("target"),
            }))
        });
    (op, params_sha)
}

pub(crate) fn resolve_human_approver_role_in_store(
    store: &dyn StoreBackend,
    human: &str,
    tenancy: Option<&super::TenancyMode>,
) -> Result<(PolicyRole, bool), String> {
    let clean = human.trim();
    if !is_human_principal(clean) {
        return Ok((PolicyRole::Guest, false));
    }
    let flags = read_human_actor_flags_in_store(store, clean)?;
    let members = load_members_from_backend(store)?;
    if !members.is_empty() {
        let mut matched = None;
        for m in &members {
            if m.principal.trim().eq_ignore_ascii_case(clean) {
                matched = Some(fold_approver_role(matched, member_approver_role(m)?));
            }
        }
        if flags.blocked || clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Ok((PolicyRole::Guest, false));
        }
        return Ok(matched.unwrap_or((PolicyRole::Guest, false)));
    }
    let is_mu = matches!(tenancy, Some(super::TenancyMode::MultiUser { .. }))
        || is_multi_user_backend(store)?;
    Ok(fallback_approver_role(clean, tenancy, is_mu, flags))
}

pub(crate) fn compute_inbox_approval_eligibility(
    store: &dyn StoreBackend,
    node: &impromptu_core::state::Node,
    policy: &ApprovalPolicy,
    tenancy: Option<&super::TenancyMode>,
) -> Result<(Vec<String>, Option<String>, bool), String> {
    let members = load_members_from_backend(store)?;
    let is_mu = !members.is_empty()
        || matches!(tenancy, Some(super::TenancyMode::MultiUser { .. }))
        || is_multi_user_backend(store)?;
    let proposer = inbox_approval_proposer(node, policy);
    let resolved_ctrl = match proposer {
        Some(p) if is_agent_principal(p) || owned_agent_namespace_owner(p).is_some() => {
            effective_controller_backend(store, p)?
        }
        _ => None,
    };
    let proposed_ctrl = reconcile_proposed_controller(resolved_ctrl, policy)?;
    let effective = build_effective_eligible(
        policy,
        &members,
        tenancy,
        proposed_ctrl.as_deref(),
        is_mu,
    )?;
    Ok((effective, proposed_ctrl, is_mu))
}

pub(crate) struct InboxVoteCheckCtx<'a> {
    pub store: &'a dyn StoreBackend,
    pub inbox_id: &'a str,
    pub expected_op: &'a str,
    pub expected_params_sha: &'a str,
    pub policy: &'a ApprovalPolicy,
    pub effective_eligible: &'a [String],
    pub proposed_ctrl: Option<&'a str>,
    pub is_mu: bool,
    pub tenancy: Option<&'a super::TenancyMode>,
}

pub(crate) fn collect_verified_inbox_votes(
    ctx: InboxVoteCheckCtx<'_>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let InboxVoteCheckCtx {
        store,
        inbox_id,
        expected_op,
        expected_params_sha,
        policy,
        effective_eligible,
        proposed_ctrl,
        is_mu,
        tenancy,
    } = ctx;
    let dst_handle = Handle::Node(inbox_id.to_string());
    let target_ev_str = dst_handle.as_str();
    let mut voters: BTreeSet<String> = effective_eligible.iter().cloned().collect();
    for edge in store
        .edge_list_kind(None, Some(&target_ev_str), None)
        .map_err(|e| e.to_string())?
    {
        if edge.kind == ApprovalVerdict::Approve.edge_kind()
            || edge.kind == ApprovalVerdict::Reject.edge_kind()
        {
            let s = edge.src.trim().to_ascii_lowercase();
            if is_human_principal(&s) {
                voters.insert(s);
            }
        }
    }

    let mut approves = Vec::new();
    let mut rejects = Vec::new();
    let inbox_edge_events = query_all_target_events_store(store, &target_ev_str)?;

    for voter in voters {
        if is_mu && proposed_ctrl.is_some_and(|c| c.eq_ignore_ascii_case(&voter)) {
            continue;
        }
        if !effective_eligible.is_empty()
            && !effective_eligible
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&voter))
        {
            continue;
        }
        let vote_id = approval_vote_node_id(inbox_id, &voter);
        let Some(vn) = store.node_get(&vote_id).map_err(|e| e.to_string())? else {
            continue;
        };
        if vn.deleted || !vn.tags.iter().any(|t| norm_tag_eq(t, "approval_vote")) {
            continue;
        }
        let tag_verdict = if has_single_verdict_tag(&vn.tags, ApprovalVerdict::Approve) {
            ApprovalVerdict::Approve
        } else if has_single_verdict_tag(&vn.tags, ApprovalVerdict::Reject) {
            ApprovalVerdict::Reject
        } else {
            return Err(format!(
                "vote node '{vote_id}' must carry exactly one verdict:* tag"
            ));
        };
        if !vn.owner.trim().eq_ignore_ascii_case(&voter) {
            return Err(format!(
                "vote node '{vote_id}' owner '{}' != voter '{voter}'",
                vn.owner
            ));
        }
        let body: ApprovalVoteBody = serde_json::from_value(vn.body.clone())
            .map_err(|e| format!("invalid ApprovalVoteNode '{vote_id}': {e}"))?;
        if body.approval_id.trim() != inbox_id
            || !body.voter.trim().eq_ignore_ascii_case(&voter)
            || body.verdict != tag_verdict
        {
            return Err(format!(
                "vote node '{vote_id}' metadata/verdict mismatch"
            ));
        }
        if body.op.trim() != expected_op
            || !body.params_sha256.trim().eq_ignore_ascii_case(expected_params_sha)
        {
            return Err(format!(
                "vote node '{vote_id}' op/params_sha256 mismatch"
            ));
        }
        let (role, active) = resolve_human_approver_role_in_store(store, &voter, tenancy)?;
        if !active || role < policy.min_approver_role {
            return Err(format!(
                "voter '{voter}' on '{vote_id}' is inactive or lacks required role {}",
                policy.min_approver_role.as_str()
            ));
        }
        let vote_evs = query_all_target_events_store(store, &vote_id)?;
        let mutating_vote: Vec<_> = vote_evs
            .iter()
            .filter(|ev| {
                ev.kind == impromptu_core::state::StoreEventKind::NodePut.as_str()
                    || ev.kind == impromptu_core::state::StoreEventKind::NodeDeleted.as_str()
                    || ev.kind == impromptu_core::state::StoreEventKind::NodeTagsAdded.as_str()
                    || ev.kind == impromptu_core::state::StoreEventKind::NodeTagsRemoved.as_str()
            })
            .collect();
        if mutating_vote.is_empty()
            || !mutating_vote
                .iter()
                .all(|ev| ev.actor.eq_ignore_ascii_case(&voter))
        {
            return Err(format!(
                "vote node '{vote_id}' lacks uncompromised server-stamped provenance for '{voter}'"
            ));
        }
        let expected_edge = tag_verdict.edge_kind();
        let opp_edge = match tag_verdict {
            ApprovalVerdict::Approve => ApprovalVerdict::Reject.edge_kind(),
            ApprovalVerdict::Reject => ApprovalVerdict::Approve.edge_kind(),
        };
        let has_edge = !store
            .edge_list_kind(Some(&voter), Some(&target_ev_str), Some(expected_edge))
            .map_err(|e| e.to_string())?
            .is_empty();
        let has_opp = !store
            .edge_list_kind(Some(&voter), Some(&target_ev_str), Some(opp_edge))
            .map_err(|e| e.to_string())?
            .is_empty();
        if !has_edge || has_opp {
            return Err(format!(
                "vote node '{vote_id}' missing matching '{expected_edge}' edge for '{voter}'"
            ));
        }
        let has_edge_ev = inbox_edge_events.iter().any(|ev| {
            ev.kind == impromptu_core::state::StoreEventKind::EdgePut.as_str()
                && ev.actor.eq_ignore_ascii_case(&voter)
                && ev.payload.get("kind").and_then(Value::as_str) == Some(expected_edge)
        });
        if !has_edge_ev {
            return Err(format!(
                "vote '{vote_id}' edge '{expected_edge}' lacks server-stamped EdgePut event for '{voter}'"
            ));
        }
        match tag_verdict {
            ApprovalVerdict::Approve => approves.push(voter),
            ApprovalVerdict::Reject => rejects.push(voter),
        }
    }
    Ok((approves, rejects))
}

pub(crate) fn verify_aod_quorum_commits(
    store: &dyn StoreBackend,
    inbox_id: &str,
    payload: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    let body_val = Value::Object(payload.clone());
    let (policy, explicit_or_multi) = ApprovalPolicy::from_node_body(&body_val, PolicyRole::Admin)?;
    if !explicit_or_multi && policy.quorum_count.unwrap_or(1) <= 1 {
        return Ok(());
    }
    let Some(node) = store.node_get(inbox_id).map_err(|e| e.to_string())? else {
        return Err(format!("inbox node '{inbox_id}' not found"));
    };
    let (effective_eligible, proposed_ctrl, is_mu) =
        compute_inbox_approval_eligibility(store, &node, &policy, None)?;
    let (expected_op, expected_sha) = resolve_aod_op_and_params_sha(&node.body, &policy);
    let (approves, rejects) = collect_verified_inbox_votes(InboxVoteCheckCtx {
        store,
        inbox_id,
        expected_op: &expected_op,
        expected_params_sha: &expected_sha,
        policy: &policy,
        effective_eligible: &effective_eligible,
        proposed_ctrl: proposed_ctrl.as_deref(),
        is_mu,
        tenancy: None,
    })?;
    let req_non_empty = requires_non_empty_eligible(&policy, proposed_ctrl.as_deref(), is_mu);
    match evaluate_approval_tally(&policy, &effective_eligible, &approves, &rejects, req_non_empty)? {
        ApprovalTallyOutcome::Approved { .. } => Ok(()),
        ApprovalTallyOutcome::Pending { approves, required, .. } => Err(format!(
            "inbox node '{inbox_id}' has {approves}/{required} verified human approvals"
        )),
        ApprovalTallyOutcome::Rejected { reason, .. } => Err(format!(
            "inbox node '{inbox_id}' approval rejected: {reason}"
        )),
    }
}

pub(crate) fn check_eligible_aod_approver(
    node: &impromptu_core::state::Node,
    viewer: &str,
) -> Result<(), String> {
    let (policy, _) = ApprovalPolicy::from_node_body(&node.body, PolicyRole::Admin)?;
    if !policy.candidate_approvers.is_empty()
        && !policy
            .candidate_approvers
            .iter()
            .any(|a| a.eq_ignore_ascii_case(viewer.trim()))
    {
        return Err(format!(
            "permission denied: caller '{viewer}' is not in eligible approvers for tool_access_request '{}'",
            node.id
        ));
    }
    Ok(())
}

pub(crate) fn record_aod_quorum_vote(
    store: &dyn StoreBackend,
    caller: &impromptu_core::state::Caller,
    inbox: &mut crate::inbox::InboxNode,
    node: &impromptu_core::state::Node,
    decision: crate::tool_access::AoDDecision,
    tenancy: Option<&super::TenancyMode>,
    now: i64,
) -> Result<Option<Value>, String> {
    let inbox_node_id = node.id.as_str();
    let (policy, explicit_or_multi) = ApprovalPolicy::from_node_body(&node.body, PolicyRole::Admin)?;
    if !explicit_or_multi {
        return Ok(None);
    }
    let has_command_id = node
        .body
        .get("command_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let enforce_quorum_veto = explicit_or_multi || has_command_id;
    let (effective_eligible, proposed_ctrl, is_mu) =
        compute_inbox_approval_eligibility(store, node, &policy, tenancy)?;
    let resolved_by = caller.principal.trim().to_ascii_lowercase();
    if enforce_quorum_veto && is_mu && proposed_ctrl.as_deref() == Some(resolved_by.as_str()) {
        return Err(format!(
            "permission denied: E_APPROVAL_REQUIRED controller '{resolved_by}' cannot self-approve '{inbox_node_id}'"
        ));
    }
    let req_non_empty = enforce_quorum_veto
        && requires_non_empty_eligible(&policy, proposed_ctrl.as_deref(), is_mu);
    if enforce_quorum_veto && !effective_eligible.is_empty() {
        if !effective_eligible.iter().any(|e| e == &resolved_by) {
            return Err(format!(
                "permission denied: caller '{resolved_by}' is not in effective_eligible for '{inbox_node_id}'"
            ));
        }
    } else if req_non_empty && effective_eligible.is_empty() {
        return Err(
            "E_APPROVAL_REQUIRED: no independent eligible approver after controller self-approval veto"
                .to_string(),
        );
    }

    let (role, active) = resolve_human_approver_role_in_store(store, &resolved_by, tenancy)?;
    if !active || role < policy.min_approver_role {
        return Err(format!(
            "permission denied: caller '{resolved_by}' lacks active role {} for '{inbox_node_id}'",
            policy.min_approver_role.as_str()
        ));
    }

    let vote_id = approval_vote_node_id(inbox_node_id, &resolved_by);
    if store
        .node_get(&vote_id)
        .map_err(|e| e.to_string())?
        .is_some_and(|n| !n.deleted)
    {
        return Err(format!(
            "permission denied: caller '{resolved_by}' already voted on tool_access_request '{inbox_node_id}'"
        ));
    }

    let verdict = if decision == crate::tool_access::AoDDecision::Deny {
        ApprovalVerdict::Reject
    } else {
        ApprovalVerdict::Approve
    };
    let (expected_op, expected_sha) = resolve_aod_op_and_params_sha(&node.body, &policy);
    let (mut approves, mut rejects) = collect_verified_inbox_votes(InboxVoteCheckCtx {
        store,
        inbox_id: inbox_node_id,
        expected_op: &expected_op,
        expected_params_sha: &expected_sha,
        policy: &policy,
        effective_eligible: &effective_eligible,
        proposed_ctrl: proposed_ctrl.as_deref(),
        is_mu,
        tenancy,
    })?;
    match verdict {
        ApprovalVerdict::Approve => approves.push(resolved_by.clone()),
        ApprovalVerdict::Reject => rejects.push(resolved_by.clone()),
    }

    let tally = evaluate_approval_tally(
        &policy,
        &effective_eligible,
        &approves,
        &rejects,
        req_non_empty,
    )?;

    let vote_body = serde_json::to_value(ApprovalVoteBody {
        approval_id: inbox_node_id.to_string(),
        voter: resolved_by.clone(),
        verdict,
        op: expected_op,
        params_sha256: expected_sha,
        voted_at_ms: now,
    })
    .map_err(|e| e.to_string())?;
    let vote_op = impromptu_core::state::CommitOp::PutNode {
        id: Some(vote_id.clone()),
        tags: vec!["approval_vote".into(), verdict.tag_str().into()],
        owner: resolved_by.clone(),
        body: vote_body,
    };
    let edge_op = impromptu_core::state::CommitOp::PutEdge {
        src: resolved_by.clone(),
        dst: Handle::Node(inbox_node_id.to_string()),
        kind: Some(verdict.edge_kind().to_string()),
        actor: resolved_by.clone(),
    };

    let required_approvals = policy.effective_required_count(effective_eligible.len());
    let mut vote_entries: Vec<Value> = inbox
        .payload
        .get("approvals")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if verdict == ApprovalVerdict::Approve {
        vote_entries.push(serde_json::json!({
            "principal": resolved_by,
            "decision": decision.as_str(),
            "at": now,
            "vote_node_id": vote_id,
        }));
    }
    inbox.payload.insert("approvals".into(), serde_json::json!(vote_entries));
    inbox.payload.insert("approved_by_list".into(), serde_json::json!(approves));
    inbox.payload.insert("approval_count".into(), serde_json::json!(approves.len()));
    inbox.payload.insert("reject_count".into(), serde_json::json!(rejects.len()));
    inbox.payload.insert("rejections".into(), serde_json::json!(rejects));
    inbox.payload.insert("eligible_count".into(), serde_json::json!(effective_eligible.len()));
    inbox.payload.insert("required_approvals".into(), serde_json::json!(required_approvals));

    let meta = super::members::caller_commit_meta_for_tenancy(store, &caller.principal, tenancy)?;
    match tally {
        ApprovalTallyOutcome::Approved { .. } => {
            store
                .commit_with_meta(
                    &caller.principal,
                    &[Precondition::NodeVersion { id: vote_id, expected: 0 }],
                    &[vote_op, edge_op],
                    &meta,
                )
                .map_err(String::from)?;
            Ok(None)
        }
        ApprovalTallyOutcome::Pending { approves: a_cnt, rejects: r_cnt, eligible, required } => {
            let (next_tags, next_body) =
                inbox.transition_tags_and_body(&node.tags, crate::inbox::InboxItemStatus::Pending)?;
            let inbox_op = impromptu_core::state::CommitOp::PutNode {
                id: Some(inbox_node_id.to_string()),
                tags: next_tags,
                owner: node.owner.clone(),
                body: next_body,
            };
            store
                .commit_with_meta(
                    &caller.principal,
                    &[
                        Precondition::NodeVersion { id: vote_id, expected: 0 },
                        Precondition::NodeVersion {
                            id: inbox_node_id.to_string(),
                            expected: node.version,
                        },
                    ],
                    &[vote_op, edge_op, inbox_op],
                    &meta,
                )
                .map_err(String::from)?;
            Ok(Some(serde_json::json!({
                "status": crate::inbox::InboxItemStatus::Pending.as_str(),
                "decision": decision.as_str(),
                "approval_count": a_cnt,
                "reject_count": r_cnt,
                "eligible_count": eligible,
                "required_approvals": required,
                "rule": policy.rule.as_str(),
                "approvals": inbox.payload.get("approvals").cloned().unwrap_or(Value::Null),
                "inbox_node_id": inbox_node_id,
                "resolved_by": resolved_by,
                "resolved_at": now,
            })))
        }
        ApprovalTallyOutcome::Rejected { reason, approves: a_cnt, rejects: r_cnt, eligible } => {
            inbox.payload.insert("decision".into(), serde_json::json!("deny"));
            inbox.payload.insert("resolved_by".into(), serde_json::json!(resolved_by));
            inbox.payload.insert("resolved_at".into(), serde_json::json!(now));
            inbox.payload.insert("rejection_reason".into(), serde_json::json!(reason));
            let (next_tags, next_body) =
                inbox.transition_tags_and_body(&node.tags, crate::inbox::InboxItemStatus::Denied)?;
            let inbox_op = impromptu_core::state::CommitOp::PutNode {
                id: Some(inbox_node_id.to_string()),
                tags: next_tags,
                owner: node.owner.clone(),
                body: next_body,
            };
            let ev_op = impromptu_core::state::CommitOp::EmitEvent {
                kind: crate::inbox::TOOL_ACCESS_RESOLVED_EVENT.to_string(),
                actor: caller.principal.clone(),
                target: inbox_node_id.to_string(),
                payload: serde_json::json!({
                    "inbox_node_id": inbox_node_id,
                    "node_id": inbox_node_id,
                    "granted": false,
                    "decision": "deny",
                    "reason": reason,
                    "approval_count": a_cnt,
                    "reject_count": r_cnt,
                    "eligible_count": eligible,
                    "resolved_by": resolved_by,
                    "resolved_at": now,
                    "handles": [format!("node:{inbox_node_id}")],
                }),
            };
            store
                .commit_with_meta(
                    &caller.principal,
                    &[
                        Precondition::NodeVersion { id: vote_id, expected: 0 },
                        Precondition::NodeVersion {
                            id: inbox_node_id.to_string(),
                            expected: node.version,
                        },
                    ],
                    &[vote_op, edge_op, inbox_op, ev_op],
                    &meta,
                )
                .map_err(String::from)?;
            Ok(Some(serde_json::json!({
                "status": "denied",
                "granted": false,
                "decision": "deny",
                "reason": reason,
                "approval_count": a_cnt,
                "reject_count": r_cnt,
                "eligible_count": eligible,
                "inbox_node_id": inbox_node_id,
                "resolved_by": resolved_by,
                "resolved_at": now,
            })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::state::{Caller, CommitCallerAuth};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn mk_ctx(
        caller: &str,
        multi_user: bool,
        privilege: CommitPrivilege,
        provenance: CommitProvenance,
    ) -> CommitValidateContext {
        CommitValidateContext {
            caller: Caller::new(caller),
            auth: CommitCallerAuth {
                multi_user,
                privilege,
                provenance: Some(provenance),
                initiating_principal: Some(caller.into()),
            },
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn resolve_inbox_human_authority_single_read_and_unmasked_denials() {
        let nodes = BTreeMap::from([
            ("node:human:alice", json!({ "tags": ["actor", "human"] })),
            ("node:human:eve", json!({ "tags": ["role:member", " ROLE:GUEST "] })),
            ("node:store:meta", json!({ "body": { "multi_user": true } })),
        ]);
        let reads = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
        let r = Arc::clone(&reads);
        let sf: Option<StateFn> = Some(Arc::new(move |k: String| {
            *r.lock().unwrap().entry(k.clone()).or_insert(0) += 1;
            let out = nodes.get(k.as_str()).cloned();
            Box::pin(async move { Ok(out) })
        }));
        let cnt = |k: &str| reads.lock().unwrap().get(k).copied().unwrap_or(0);
        let mu_static = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".into(), "human:Alice".into(), "human:owner".into(), "human:OWNER".into()]),
            members: BTreeMap::new(),
        };
        let (dir, req) = (CommitProvenance::Directive, CommitProvenance::Request);
        let (own, adm, none) = (CommitPrivilege::Owner, CommitPrivilege::Admin, CommitPrivilege::None);

        let res = resolve_inbox_human_authority(&mk_ctx("human:alice", false, own, dir), Some(&mu_static), &sf).await;
        assert_eq!(res.unwrap(), (true, false, true));
        assert_eq!((cnt("node:human:alice"), cnt("node:store:meta")), (1, 0));

        reads.lock().unwrap().clear();
        let res = resolve_inbox_human_authority(&mk_ctx("human:Alice", false, own, dir), Some(&mu_static), &sf).await;
        assert_eq!(res.unwrap(), (true, false, true));
        assert_eq!((cnt("node:human:Alice"), cnt("node:human:alice"), cnt("node:store:meta")), (1, 1, 0));

        for who in ["human:owner", "human:OWNER"] {
            reads.lock().unwrap().clear();
            let s = resolve_inbox_human_authority(&mk_ctx(who, false, own, dir), Some(&mu_static), &sf).await;
            assert!(matches!(s, Err(CommitError::PermissionDenied(_))) && cnt("node:store:meta") == 0, "{who}: {s:?}");
            for p in [own, adm] {
                let n = resolve_inbox_human_authority(&mk_ctx(who, true, p, dir), None, &sf).await;
                assert!(matches!(n, Err(CommitError::PermissionDenied(_))), "{who} {p:?}: {n:?}");
            }
        }
        for who in ["human:eve", "human:Eve"] {
            let g = resolve_inbox_human_authority(&mk_ctx(who, true, none, req), None, &sf).await;
            assert!(matches!(g, Err(CommitError::PermissionDenied(_))), "{who}: {g:?}");
        }
        assert_eq!(resolve_inbox_human_authority(&mk_ctx("human:eve", true, adm, req), None, &sf).await.unwrap(), (false, true, true));
    }
}

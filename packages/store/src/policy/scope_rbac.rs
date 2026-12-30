//! Upward-cap hierarchical scope RBAC (`effective_scope_role`), `{ human, agent }` party
//! thresholds, and uniform no-existence-oracle read/precondition helpers (`INV-MP-11`, `INV-MP-12`).

use super::engine::{
    bare_node_id, extract_node_scopes, find_rbac_table_rule, owned_agent_controller,
    read_edges_state, read_node_state, read_table_row_state, resolve_read_subject,
};
use super::model::{
    guest_can_read_own_node, is_declarative_policy_node_id, is_global_control_plane_node_id,
    is_host_seal_key_self_access, is_policy_node_id, is_store_members_table_name, PolicyRbacDoc,
    PolicyRole, ScopeAclRule,
};
use super::tokens::{
    scope_id_tag, validate_scope_id, ScopeError, ScopeToken, DEFAULT_SCOPE_ID,
    INITIAL_SCOPE_EPOCH, SCOPE_ID_FIELD, SCOPE_ID_TAG_PREFIX,
};
use super::{effective_controller_state, node_visibility_markers};
use crate::backend::{
    apply_json_merge_patch, epoch_now_ms, has_create_if_absent_node_pre, is_actor_principal,
    is_human_principal, is_multi_user_backend, is_store_principal, node_has_tag_ci,
    node_is_active_owner, node_is_revoked, normalize_filter_tags, normalize_tags, opt_trimmed_str,
    read_active_backend_node, resolve_store_members_caller_auth_with_revocation, tags_match_query,
    validate_id, validate_snapshot_reads, ClockFn, CommitError, CommitOp, CommitPrivilege,
    CommitProvenance, CommitResult, Edge, EventQuery, Handle, Node, NodeTagEntry, Precondition,
    RowData, SqlVal, StoreBackend, StoreEvent, StoreEventKind, StoreNotification, StoreRead,
    StoreReadResult, StoreSnapshot, StoreSubscription, TagCount, DEFAULT_HUMAN_PRINCIPAL,
    OMITTED_ACTOR,
};
use crate::orm::{ColSpec, ColType, Filter, TableQuery, TableSpec};
use crate::pipeline::{ReadAuthContext, ReadAuthorizer, StoreReadFn};
use crate::plugin_bridge::{row_to_json, RowFormat};
use crate::pubsub::{collect_event_handles_isolated, WatchFilter};
use impromptu_core::StateFn;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Weak};
use std::time::Duration;

pub use impromptu_core::state::{
    approval_vote_node_id, compute_effective_eligible, entry_from_scope_acl_rule,
    evaluate_approval_tally, evaluate_scope_chain, parse_scope_acl_entry, ApprovalPolicy,
    ApprovalRule, ApprovalTallyOutcome, ApprovalVerdict, ApprovalVoteBody, EffectiveScopeEval,
    ScopeAclEntry, ScopeOpKind, ScopeSubject, MAX_SCOPE_INHERITANCE_HOPS,
    OPAQUE_PERMISSION_DENIED,
};

pub(super) fn opaque_deny() -> CommitError {
    CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string())
}

fn parse_bool_field(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

fn scope_lookup_candidates(rbac: &PolicyRbacDoc, scope: &str) -> Vec<String> {
    let clean = scope.trim();
    let mut out = vec![clean.to_string()];
    if let Some(tp) = rbac.scope_tag_prefix.as_deref() {
        if let Some(rest) = clean.strip_prefix(tp) {
            let r = rest.trim();
            if !r.is_empty() && !out.iter().any(|x| x == r) {
                out.push(r.to_string());
            }
        }
    }
    if let Some(np) = rbac.scope_node_id_prefix.as_deref() {
        if let Some(rest) = clean.strip_prefix(np) {
            let r = rest.trim();
            if !r.is_empty() && !out.iter().any(|x| x == r) {
                out.push(r.to_string());
            }
        }
    }
    out
}

fn find_scope_acl_rule<'a>(rbac: &'a PolicyRbacDoc, scope: &str) -> Option<&'a ScopeAclRule> {
    for cand in scope_lookup_candidates(rbac, scope) {
        if let Some(r) = rbac.scope_acl_rules.get(&cand) {
            return Some(r);
        }
    }
    None
}

fn parent_field_name(rbac: &PolicyRbacDoc) -> &str {
    rbac.scope_parent_body_field
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("parent_scope_id")
}

fn extract_node_parent_and_isolation(
    rbac: &PolicyRbacDoc,
    node: &Node,
) -> (Option<String>, bool) {
    let pf = parent_field_name(rbac);
    let parent = node
        .body
        .get(pf)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let markers = node_visibility_markers(&node.tags, &node.body);
    let isolated = parse_bool_field(node.body.get("isolated"))
        || node.tags.iter().any(|t| t.eq_ignore_ascii_case("isolated"))
        || markers
            .iter()
            .any(|m| m == "private" || m == "self" || m == "owner_only");
    (parent, isolated)
}

fn normalize_parent_scope_id(rbac: &PolicyRbacDoc, raw: &str) -> String {
    let clean = raw.trim();
    if let Some(tp) = rbac.scope_tag_prefix.as_deref() {
        if let Some(rest) = clean.strip_prefix(tp) {
            let r = rest.trim();
            if !r.is_empty() && rbac.scope_acl_table.is_some() {
                // Keep exact if it exists in table or strip prefix? Keep exact unless stripped lookup matches.
                return clean.to_string();
            }
        }
    }
    clean.to_string()
}

fn read_live_node_sync(read: &StoreReadFn<'_>, id: &str) -> Result<Option<Node>, String> {
    match read(StoreRead::Node { id: id.trim().to_string() })? {
        StoreReadResult::Node(n) => Ok(n.filter(|nd| !nd.deleted)),
        other => Err(format!("unexpected Node result: {other:?}")),
    }
}

pub(super) fn load_scope_acl_sync(
    rbac: &PolicyRbacDoc,
    scope: &str,
    read: &StoreReadFn<'_>,
) -> Result<(Option<ScopeAclEntry>, Option<String>), String> {
    let mut entry: Option<ScopeAclEntry> = None;
    let cands = scope_lookup_candidates(rbac, scope);
    if let Some(tbl) = rbac.scope_acl_table.as_deref() {
        for cand in &cands {
            match read(StoreRead::TableGet {
                table: tbl.to_string(),
                pk: SqlVal::Text(cand.clone()),
            }) {
                Ok(StoreReadResult::TableRow(Some(row))) => {
                    entry = Some(parse_scope_acl_entry(&row_to_json(&row, RowFormat::Flat)));
                    break;
                }
                Ok(StoreReadResult::TableRow(None)) => {}
                Ok(other) => return Err(format!("unexpected TableGet result: {other:?}")),
                Err(e) if super::engine::is_missing_table_str(&e) => break,
                Err(e) => return Err(e),
            }
        }
    }
    if entry.is_none() {
        if let Some(pfx) = rbac.scope_acl_node_prefix.as_deref() {
            for cand in &cands {
                let nid = format!("{pfx}{cand}");
                if let Some(n) = read_live_node_sync(read, &nid)? {
                    let v = serde_json::to_value(&n)
                        .map_err(|e| format!("failed to serialize scope ACL node '{nid}': {e}"))?;
                    entry = Some(parse_scope_acl_entry(&v));
                    break;
                }
            }
        }
    }
    if let Some(rule) = find_scope_acl_rule(rbac, scope) {
        match entry.as_mut() {
            Some(e) => e.merge_rule(rule),
            None => entry = Some(entry_from_scope_acl_rule(rule)),
        }
    }

    let mut parent = entry.as_ref().and_then(|e| e.parent_scope_id.clone());
    let mut node_ids_to_check = vec![scope.trim().to_string()];
    if let Some(np) = rbac.scope_node_id_prefix.as_deref() {
        for cand in &cands {
            let full = format!("{np}{cand}");
            if !node_ids_to_check.contains(&full) {
                node_ids_to_check.push(full);
            }
        }
    }
    for nid in &node_ids_to_check {
        if let Some(n) = read_live_node_sync(read, nid)? {
            let (np, n_iso) = extract_node_parent_and_isolation(rbac, &n);
            if n_iso {
                let e = entry.get_or_insert_with(ScopeAclEntry::default);
                e.isolated = true;
            }
            if parent.is_none() {
                parent = np;
            }
            break;
        }
    }
    if parent.is_none() {
        if let Some(ek) = rbac.scope_parent_edge_kind.as_deref() {
            for nid in &node_ids_to_check {
                let edges = match read(StoreRead::Edges {
                    src: Some(nid.clone()),
                    dst: None,
                    kind: Some(ek.to_string()),
                })? {
                    StoreReadResult::Edges(edges) => edges,
                    other => return Err(format!("unexpected Edges result: {other:?}")),
                };
                if let Some(edge) = edges.first() {
                    parent = Some(normalize_parent_scope_id(
                        rbac,
                        bare_node_id(&edge.dst),
                    ));
                    break;
                }
            }
        }
    }
    Ok((entry, parent))
}

pub(super) async fn load_scope_acl_async(
    rbac: &PolicyRbacDoc,
    scope: &str,
    sf: &StateFn,
) -> Result<(Option<ScopeAclEntry>, Option<String>), CommitError> {
    let mut entry: Option<ScopeAclEntry> = None;
    let cands = scope_lookup_candidates(rbac, scope);
    if let Some(tbl) = rbac.scope_acl_table.as_deref() {
        for cand in &cands {
            match read_table_row_state(sf, tbl, cand).await {
                Ok(Some(row)) => {
                    entry = Some(parse_scope_acl_entry(&row));
                    break;
                }
                Ok(None) => {}
                Err(CommitError::Backend(ref e)) if super::engine::is_missing_table_str(e) => break,
                Err(e) => return Err(e),
            }
        }
    }
    if entry.is_none() {
        if let Some(pfx) = rbac.scope_acl_node_prefix.as_deref() {
            for cand in &cands {
                let nid = format!("{pfx}{cand}");
                if let Some(n) = read_node_state(sf, &nid).await? {
                    let v = serde_json::to_value(&n).map_err(|e| {
                        CommitError::Backend(format!(
                            "failed to serialize scope ACL node '{nid}': {e}"
                        ))
                    })?;
                    entry = Some(parse_scope_acl_entry(&v));
                    break;
                }
            }
        }
    }
    if let Some(rule) = find_scope_acl_rule(rbac, scope) {
        match entry.as_mut() {
            Some(e) => e.merge_rule(rule),
            None => entry = Some(entry_from_scope_acl_rule(rule)),
        }
    }

    let mut parent = entry.as_ref().and_then(|e| e.parent_scope_id.clone());
    let mut node_ids_to_check = vec![scope.trim().to_string()];
    if let Some(np) = rbac.scope_node_id_prefix.as_deref() {
        for cand in &cands {
            let full = format!("{np}{cand}");
            if !node_ids_to_check.contains(&full) {
                node_ids_to_check.push(full);
            }
        }
    }
    for nid in &node_ids_to_check {
        if let Some(n) = read_node_state(sf, nid).await? {
            let (np, n_iso) = extract_node_parent_and_isolation(rbac, &n);
            if n_iso {
                let e = entry.get_or_insert_with(ScopeAclEntry::default);
                e.isolated = true;
            }
            if parent.is_none() {
                parent = np;
            }
            break;
        }
    }
    if parent.is_none() {
        if let Some(ek) = rbac.scope_parent_edge_kind.as_deref() {
            for nid in &node_ids_to_check {
                let edges = read_edges_state(sf, Some(nid), None, Some(ek)).await?;
                if let Some(edge) = edges.first() {
                    parent = Some(normalize_parent_scope_id(
                        rbac,
                        bare_node_id(&edge.dst),
                    ));
                    break;
                }
            }
        }
    }
    Ok((entry, parent))
}

pub fn eval_scope_access_sync(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    leaf_scope: &str,
    op: ScopeOpKind,
    read: &StoreReadFn<'_>,
) -> Result<EffectiveScopeEval, String> {
    let mut chain = Vec::new();
    let mut visited = BTreeSet::new();
    let mut cur = leaf_scope.trim().to_string();
    for hop in 0..=MAX_SCOPE_INHERITANCE_HOPS {
        if cur.is_empty() || !visited.insert(cur.clone()) {
            // Cyclic ancestor chain: treat as no unrestricted inheritance from cycle unless leaf explicitly grants.
            if hop > 0 {
                chain.push(None);
            }
            break;
        }
        let (entry, parent) = load_scope_acl_sync(rbac, &cur, read)?;
        let isolated = entry.as_ref().is_some_and(|e| e.isolated);
        chain.push(entry);
        if isolated && chain.len() == 1 {
            // Still record whether `leaf` has a parent so `has_parent` reflects child status.
            if parent.is_some() {
                chain.push(None);
            }
            break;
        }
        let Some(p) = parent else {
            break;
        };
        if hop == MAX_SCOPE_INHERITANCE_HOPS {
            // Truncated by hop bound: record that an ancestor exists so leaf is not treated as root.
            chain.push(None);
            break;
        }
        cur = p;
    }
    Ok(evaluate_scope_chain(
        subj,
        op,
        rbac.acl_manage_min_role,
        rbac.scope_acl_manage_party.as_ref(),
        &chain,
    ))
}

pub(super) async fn eval_scope_access_async(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    leaf_scope: &str,
    op: ScopeOpKind,
    sf: &StateFn,
) -> Result<EffectiveScopeEval, CommitError> {
    let mut chain = Vec::new();
    let mut visited = BTreeSet::new();
    let mut cur = leaf_scope.trim().to_string();
    for hop in 0..=MAX_SCOPE_INHERITANCE_HOPS {
        if cur.is_empty() || !visited.insert(cur.clone()) {
            if hop > 0 {
                chain.push(None);
            }
            break;
        }
        let (entry, parent) = load_scope_acl_async(rbac, &cur, sf).await?;
        let isolated = entry.as_ref().is_some_and(|e| e.isolated);
        chain.push(entry);
        if isolated && chain.len() == 1 {
            if parent.is_some() {
                chain.push(None);
            }
            break;
        }
        let Some(p) = parent else {
            break;
        };
        if hop == MAX_SCOPE_INHERITANCE_HOPS {
            chain.push(None);
            break;
        }
        cur = p;
    }
    Ok(evaluate_scope_chain(
        subj,
        op,
        rbac.acl_manage_min_role,
        rbac.scope_acl_manage_party.as_ref(),
        &chain,
    ))
}

/// Access mode for [`check_node_party_prior_and_next`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NodePartyMode {
    Read,
    Write,
    /// Write to a `policy:scope:*` node by its verified active human scope owner
    /// when `rbac.node_id_prefix_rules` carries an explicit `policy:scope:` rule.
    WriteDelegatedScopePolicy,
}

/// Evaluates whether `caller` passes `node_kind_rules` / `node_id_prefix_rules` `read_party`,
/// `write_party`, and `sender_and_assignee_only` checks.
pub(super) fn check_node_party_and_sender_assignee(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    nid: Option<&str>,
    tags: &[String],
    body: &Value,
    node_owner: Option<&str>,
    is_write: bool,
) -> bool {
    let mode = if is_write {
        NodePartyMode::Write
    } else {
        NodePartyMode::Read
    };
    check_node_party_inner(rbac, subj, nid, tags, body, node_owner, mode)
}

fn check_node_party_inner(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    nid: Option<&str>,
    tags: &[String],
    body: &Value,
    node_owner: Option<&str>,
    mode: NodePartyMode,
) -> bool {
    let is_write = !matches!(mode, NodePartyMode::Read);
    let delegate_scope_policy = matches!(mode, NodePartyMode::WriteDelegatedScopePolicy);
    let ScopeSubject {
        principal,
        is_human,
        role,
        ..
    } = subj;
    for (kind, rule) in &rbac.node_kind_rules {
        if delegate_scope_policy && kind == "policy" {
            continue;
        }
        if tags.iter().any(|t| t == kind) {
            let party = if is_write {
                rule.write_party.as_ref()
            } else {
                rule.read_party.as_ref()
            };
            if let Some(pt) = party {
                if !pt.allows(is_human, Some(role)) {
                    return false;
                }
            }
            if rule.sender_and_assignee_only {
                let owner_match = node_owner
                    .map(str::trim)
                    .is_some_and(|o| !o.is_empty() && o == principal);
                let assignee_col = rule.assignee_field.as_deref().unwrap_or("target_agent");
                let assignee_match = body
                    .get(assignee_col)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|a| !a.is_empty() && a == principal);
                if !owner_match && !assignee_match {
                    return false;
                }
            }
        }
    }
    if let Some(id) = nid {
        for (pfx, rule) in &rbac.node_id_prefix_rules {
            if delegate_scope_policy && pfx == "policy:" {
                continue;
            }
            if id.starts_with(pfx.as_str()) {
                let party = if is_write {
                    rule.write_party.as_ref()
                } else {
                    rule.read_party.as_ref()
                };
                if let Some(pt) = party {
                    if !pt.allows(is_human, Some(role)) {
                        return false;
                    }
                }
                if rule.sender_and_assignee_only {
                    let owner_match = node_owner
                        .map(str::trim)
                        .is_some_and(|o| !o.is_empty() && o == principal);
                    let assignee_col = rule.assignee_field.as_deref().unwrap_or("target_agent");
                    let assignee_match = body
                        .get(assignee_col)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|a| !a.is_empty() && a == principal);
                    if !owner_match && !assignee_match {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Checks whether a targeted node ID (absent or present) is authorized for read/probe under
/// `PolicyRbacDoc`, returning `false` on unauthorized scopes, restricted prefixes, or `Guest`
/// targets so absent and hidden nodes return indistinguishable `E_PERMISSION_DENIED` (`INV-MP-12`).
pub(super) fn is_target_id_read_authorized_sync(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    revoked: bool,
    target_id: &str,
    read: &StoreReadFn<'_>,
) -> Result<bool, String> {
    let ScopeSubject {
        principal,
        is_human,
        role,
        ..
    } = subj;
    if revoked {
        return Ok(false);
    }
    let clean = bare_node_id(target_id);
    if clean.is_empty() {
        return Ok(true);
    }
    if is_policy_node_id(clean) && role == PolicyRole::Guest {
        return Ok(false);
    }
    for (pfx, nrule) in &rbac.node_id_prefix_rules {
        if clean.starts_with(pfx.as_str()) {
            if let Some(pt) = nrule.read_party.as_ref() {
                if !pt.allows(is_human, Some(role)) {
                    return Ok(false);
                }
            }
            if let Some(min_r) = nrule.min_read_role {
                if role < min_r && !(nrule.self_owned_human_allowed && clean == principal) {
                    return Ok(false);
                }
            }
        }
    }
    let scopes = extract_node_scopes(rbac, Some(clean), &[], &Value::Null);
    let has_enforced_id_scope = !scopes.is_empty() && rbac.enforce_scope_acls;
    if has_enforced_id_scope {
        let prefix_scoped = role != PolicyRole::Owner
            && rbac
                .scope_node_id_prefix
                .as_deref()
                .is_some_and(|pfx| clean.starts_with(pfx));
        for sc in &scopes {
            if prefix_scoped {
                let (entry, parent) = load_scope_acl_sync(rbac, sc, read)?;
                if entry.is_none() && parent.is_none() {
                    return Ok(false);
                }
            }
            let eval = eval_scope_access_sync(rbac, subj, sc, ScopeOpKind::Read, read)?;
            if !eval.allowed {
                return Ok(false);
            }
        }
    }
    let live_node = if validate_id("node id", clean).is_ok() {
        read_live_node_sync(read, clean)?
    } else {
        None
    };
    if let Some(node) = live_node {
        let markers = node_visibility_markers(&node.tags, &node.body);
        if markers.iter().any(|m| m == "private" || m == "self")
            && node.owner.trim() != principal
        {
            return Ok(false);
        }
        if markers.iter().any(|m| m == "owner_only")
            && role != PolicyRole::Owner
            && !is_host_seal_key_self_access(principal, clean, &node.owner)
        {
            return Ok(false);
        }
        for (kind, nrule) in &rbac.node_kind_rules {
            if node.has_tag(kind) {
                if let Some(min_r) = nrule.min_read_role {
                    if role < min_r && !(nrule.self_owned_human_allowed && node.owner == principal) {
                        return Ok(false);
                    }
                }
            }
        }
        if !check_node_party_and_sender_assignee(
            rbac,
            subj,
            Some(clean),
            &node.tags,
            &node.body,
            Some(&node.owner),
            false,
        ) {
            return Ok(false);
        }
        let node_scopes = extract_node_scopes(rbac, Some(clean), &node.tags, &node.body);
        if !node_scopes.is_empty() && rbac.enforce_scope_acls {
            for sc in &node_scopes {
                if scopes.contains(sc) {
                    continue;
                }
                let eval = eval_scope_access_sync(rbac, subj, sc, ScopeOpKind::Read, read)?;
                if !eval.allowed {
                    return Ok(false);
                }
            }
        } else if role == PolicyRole::Guest {
            let tag_allowed = rbac.guest_read_allow_tags.iter().any(|t| node.has_tag(t));
            let own_ok = rbac.guest_allow_read_own_node
                && guest_can_read_own_node(clean, &node.owner, principal);
            if !tag_allowed && !own_ok {
                return Ok(false);
            }
        }
    } else if !has_enforced_id_scope && role == PolicyRole::Guest {
        let own_ok = rbac.guest_allow_read_own_node && clean == principal;
        if !own_ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Checks whether a targeted `StoreRead` (`Node`, non-blank `NodeTagEntries`, `Edges`, `TableGet`,
/// `TableQuery`, `Snapshot`) targets an unauthorized scope/node/table before revealing `Node(None)`
/// or empty results.
pub(super) fn check_targeted_read_authorized_sync(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    revoked: bool,
    req: &StoreRead,
    read: &StoreReadFn<'_>,
) -> Result<bool, String> {
    let ScopeSubject { is_human, role, .. } = subj;
    if revoked {
        return Ok(false);
    }
    match req {
        StoreRead::Node { id } => {
            is_target_id_read_authorized_sync(rbac, subj, revoked, id, read)
        }
        StoreRead::NodeTagEntries { id: Some(id), .. } if !id.trim().is_empty() => {
            is_target_id_read_authorized_sync(rbac, subj, revoked, id, read)
        }
        StoreRead::Edges { src, dst, .. } => {
            let mut prev_clean: Option<&str> = None;
            for id in [src.as_deref(), dst.as_deref()].into_iter().flatten() {
                let clean = bare_node_id(id);
                if prev_clean == Some(clean) {
                    continue;
                }
                prev_clean = Some(clean);
                if !is_target_id_read_authorized_sync(rbac, subj, revoked, id, read)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
            let clean = table.trim();
            if clean.is_empty() {
                return Ok(false);
            }
            if role == PolicyRole::Owner {
                if let Some(rule) = find_rbac_table_rule(&rbac.table_rules, clean) {
                    if let Some(ref pt) = rule.read_party {
                        return Ok(pt.allows(is_human, Some(role)));
                    }
                }
                return Ok(true);
            }
            let low = clean.to_ascii_lowercase();
            if rbac
                .restricted_read_tables
                .iter()
                .any(|t| t.trim().eq_ignore_ascii_case(&low))
            {
                return Ok(false);
            }
            if let Some(rule) = find_rbac_table_rule(&rbac.table_rules, clean) {
                if let Some(ref pt) = rule.read_party {
                    if !pt.allows(is_human, Some(role)) {
                        return Ok(false);
                    }
                }
                if let Some(min_r) = rule.read_min_role {
                    if role < min_r {
                        return Ok(false);
                    }
                }
            }
            if role == PolicyRole::Guest {
                return Ok(rbac
                    .guest_write_allow_tables
                    .iter()
                    .any(|t| t.trim().eq_ignore_ascii_case(&low)));
            }
            Ok(true)
        }
        StoreRead::Snapshot { reads } => {
            for sub in reads {
                if !check_targeted_read_authorized_sync(rbac, subj, revoked, sub, read)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

async fn check_precondition_node_id(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    nid: &str,
    prior_nodes: &BTreeMap<String, Option<Node>>,
    sf: &StateFn,
) -> Result<(), CommitError> {
    let ScopeSubject {
        principal, role, ..
    } = subj;
    let clean = bare_node_id(nid);
    if clean.is_empty() {
        return Ok(());
    }
    if is_policy_node_id(clean) && role == PolicyRole::Guest {
        return Err(opaque_deny());
    }
    if let Some(Some(prev)) = prior_nodes.get(clean) {
        let markers = node_visibility_markers(&prev.tags, &prev.body);
        if markers.iter().any(|m| m == "private" || m == "self")
            && prev.owner.trim() != principal
        {
            return Err(opaque_deny());
        }
        if markers.iter().any(|m| m == "owner_only")
            && role != PolicyRole::Owner
            && !is_host_seal_key_self_access(principal, clean, &prev.owner)
        {
            return Err(opaque_deny());
        }
        if !check_node_party_and_sender_assignee(
            rbac,
            subj,
            Some(clean),
            &prev.tags,
            &prev.body,
            Some(&prev.owner),
            false,
        ) {
            return Err(opaque_deny());
        }
        if rbac.enforce_scope_acls {
            let scopes = extract_node_scopes(rbac, Some(clean), &prev.tags, &prev.body);
            for sc in &scopes {
                let eval = eval_scope_access_async(rbac, subj, sc, ScopeOpKind::Read, sf).await?;
                if !eval.allowed {
                    return Err(opaque_deny());
                }
            }
        }
    } else if rbac.enforce_scope_acls {
        let scopes = extract_node_scopes(rbac, Some(clean), &[], &Value::Null);
        let prefix_scoped = role != PolicyRole::Owner
            && rbac
                .scope_node_id_prefix
                .as_deref()
                .is_some_and(|pfx| clean.starts_with(pfx));
        for sc in &scopes {
            if prefix_scoped {
                let (entry, parent) = load_scope_acl_async(rbac, sc, sf)
                    .await
                    .map_err(|_| opaque_deny())?;
                if entry.is_none() && parent.is_none() {
                    return Err(opaque_deny());
                }
            }
            let eval = eval_scope_access_async(rbac, subj, sc, ScopeOpKind::Read, sf).await?;
            if !eval.allowed {
                return Err(opaque_deny());
            }
        }
    }
    Ok(())
}

/// Validates commit `Precondition`s against readable scopes, node visibility, and table rules
/// before backend CAS execution so unauthorized precondition probes return opaque
/// `CommitError::PermissionDenied` instead of leaking `PreconditionFailed` (`INV-MP-12`).
pub(super) async fn validate_commit_preconditions_opaque(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    preconditions: &[Precondition],
    prior_nodes: &BTreeMap<String, Option<Node>>,
    sf: &StateFn,
) -> Result<(), CommitError> {
    for pre in preconditions {
        match pre {
            Precondition::NodeVersion { id, .. } => {
                check_precondition_node_id(rbac, subj, id, prior_nodes, sf).await?;
            }
            Precondition::EdgeExists { src, dst, .. } => {
                check_precondition_node_id(rbac, subj, src, prior_nodes, sf).await?;
                let ds = dst.as_str();
                check_precondition_node_id(rbac, subj, &ds, prior_nodes, sf).await?;
            }
            Precondition::TableVersion { table, .. } => {
                let low = table.trim().to_ascii_lowercase();
                if subj.role != PolicyRole::Owner
                    && rbac
                        .restricted_read_tables
                        .iter()
                        .any(|t| t.trim().eq_ignore_ascii_case(&low))
                {
                    return Err(opaque_deny());
                }
                if let Some(rule) = find_rbac_table_rule(&rbac.table_rules, table) {
                    if let Some(ref pt) = rule.read_party {
                        if !pt.allows(subj.is_human, Some(subj.role)) {
                            return Err(opaque_deny());
                        }
                    }
                    if subj.role != PolicyRole::Owner {
                        if let Some(min_r) = rule.read_min_role {
                            if subj.role < min_r {
                                return Err(opaque_deny());
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Checks whether a principal can execute a `TargetedRead` against `backend` using a
/// `PolicyRbacDoc` loaded directly from the backend.
pub fn check_backend_targeted_read(
    backend: &dyn StoreBackend,
    rbac: &PolicyRbacDoc,
    principal: &str,
    is_human: bool,
    multi_user: bool,
    req: &StoreRead,
) -> Result<bool, String> {
    let p = principal.trim();
    if p.is_empty() {
        return Ok(false);
    }
    if crate::backend::is_store_principal(p) {
        return Ok(true);
    }
    let read_fn = |r: StoreRead| backend.read(r);
    let rf: &StoreReadFn<'_> = &read_fn;
    let ctx = ReadAuthContext {
        principal: p.to_string(),
        is_human,
        multi_user,
    };
    let resolved = resolve_read_subject(&ctx, rbac, Some(rf))?;
    let subj = ScopeSubject {
        principal: &resolved.principal,
        controller: resolved.controller.as_deref(),
        is_human,
        role: resolved.role,
    };
    check_targeted_read_authorized_sync(rbac, subj, resolved.revoked, req, rf)
}

pub(super) fn node_matches_selector(nid: &str, tags: &[String], sel: &super::model::NodeSelector) -> bool {
    if sel.exclude_kinds.iter().any(|k| tags.iter().any(|t| t == k)) {
        return false;
    }
    if sel.exclude_id_prefixes.iter().any(|p| nid.starts_with(p.as_str())) {
        return false;
    }
    if !sel.require_tags.iter().all(|rt| tags.iter().any(|t| t == rt)) {
        return false;
    }
    let has_inc = !sel.kinds.is_empty() || !sel.id_prefixes.is_empty();
    if !has_inc {
        return true;
    }
    sel.kinds.iter().any(|k| tags.iter().any(|t| t == k))
        || sel.id_prefixes.iter().any(|p| nid.starts_with(p.as_str()))
}

pub(super) fn check_forbid_dst_prefixes(
    fdp: &super::model::ForbidDstPrefixesWhenSrcTags,
    src_node: Option<&Node>,
    src_bare: &str,
    dst_bare: &str,
    kind: &str,
) -> Result<(), CommitError> {
    let Some(sn) = src_node else {
        return Ok(());
    };
    match fdp {
        super::model::ForbidDstPrefixesWhenSrcTags::Map(m) => {
            for (src_tag, dst_prefixes) in m {
                if sn.has_tag(src_tag)
                    && dst_prefixes.iter().any(|p| dst_bare.starts_with(p.as_str()))
                {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: edge '{kind}' from '{src_bare}' (tag '{src_tag}') to forbidden target '{dst_bare}'"
                    )));
                }
            }
        }
        super::model::ForbidDstPrefixesWhenSrcTags::Rules(rs) => {
            for r in rs {
                if r.src_tags.iter().all(|t| sn.has_tag(t))
                    && r.dst_prefixes.iter().any(|p| dst_bare.starts_with(p.as_str()))
                {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: edge '{kind}' from '{src_bare}' to forbidden target '{dst_bare}'"
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn check_forbid_proto_keys(nid: &str, val: &Value) -> Result<(), CommitError> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(k.as_str(), "__proto__" | "constructor" | "prototype") {
                    return Err(CommitError::Validation(format!(
                        "node '{nid}' contains forbidden prototype-pollution key '{k}'"
                    )));
                }
                check_forbid_proto_keys(nid, v)?;
            }
        }
        Value::Array(arr) => {
            for item in arr {
                check_forbid_proto_keys(nid, item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn json_number_ge(next: &Value, prev: &Value) -> bool {
    if let (Some(n), Some(p)) = (next.as_i64(), prev.as_i64()) {
        return n >= p;
    }
    if let (Some(n), Some(p)) = (next.as_u64(), prev.as_u64()) {
        return n >= p;
    }
    match (next.as_f64(), prev.as_f64()) {
        (Some(n), Some(p)) => n >= p,
        _ => false,
    }
}

pub(super) fn check_forbidden_regex_on_body(
    nid: &str,
    body: &Value,
    fr: &super::model::ForbidRegexFieldsRule,
    patterns: &[super::pattern::CompiledRegex],
) -> Result<(), CommitError> {
    if fr.all_string_fields {
        check_json_strings_recursive(nid, body, patterns)?;
    } else {
        for f in &fr.fields {
            if let Some(v) = body.get(f) {
                check_json_strings_recursive(nid, v, patterns)?;
            }
        }
    }
    Ok(())
}

fn check_json_strings_recursive(
    nid: &str,
    val: &Value,
    patterns: &[super::pattern::CompiledRegex],
) -> Result<(), CommitError> {
    match val {
        Value::String(s) => {
            for re in patterns {
                if re.is_match(s) {
                    return Err(CommitError::Validation(format!(
                        "node '{nid}' matched forbidden pattern '{}'",
                        re.raw()
                    )));
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                check_json_strings_recursive(nid, item, patterns)?;
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                check_json_strings_recursive(nid, v, patterns)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn extract_lock_paths(
    body: &Value,
    paths_field: &str,
    path_field: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = body.get(paths_field).and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.push(s.to_string());
            }
        }
    }
    if out.is_empty() {
        if let Some(pf) = path_field {
            if let Some(s) = body
                .get(pf)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(s.to_string());
            }
        }
    }
    out
}

pub(super) fn is_lock_active(
    body: &Value,
    tags: &[String],
    lr: &super::model::UniqueActiveLockRule,
    now_ms: i64,
) -> bool {
    if tags
        .iter()
        .any(|t| matches!(t.as_str(), "status:released" | "status:expired" | "status:completed"))
    {
        return false;
    }
    if let Some(ref ef) = lr.expires_at_ms_field {
        if let Some(exp) = body.get(ef).and_then(Value::as_i64) {
            return exp > now_ms;
        }
    }
    true
}

pub(super) fn check_prior_node_visible_for_write(
    principal: &str,
    role: PolicyRole,
    prev: &Node,
) -> Result<(), CommitError> {
    let markers = node_visibility_markers(&prev.tags, &prev.body);
    if markers.iter().any(|m| m == "private" || m == "self") && prev.owner.trim() != principal {
        return Err(opaque_deny());
    }
    if markers.iter().any(|m| m == "owner_only")
        && role != PolicyRole::Owner
        && !is_host_seal_key_self_access(principal, &prev.id, &prev.owner)
    {
        return Err(opaque_deny());
    }
    Ok(())
}

pub(super) fn check_node_party_prior_and_next(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    nid: Option<&str>,
    tags: &[String],
    body: &Value,
    prev: Option<&Node>,
    mode: NodePartyMode,
) -> Result<(), CommitError> {
    let owner_for_check = prev.map(|p| p.owner.as_str()).unwrap_or(subj.principal);
    if !check_node_party_inner(
        rbac,
        subj,
        nid,
        tags,
        body,
        Some(owner_for_check),
        mode,
    ) {
        return Err(CommitError::PermissionDenied(format!(
            "permission denied: caller '{}' denied party/assignee access on node '{}'",
            subj.principal,
            nid.unwrap_or("<anonymous>")
        )));
    }
    if let Some(p) = prev {
        if !check_node_party_inner(
            rbac,
            subj,
            nid,
            &p.tags,
            &p.body,
            Some(&p.owner),
            mode,
        ) {
            return Err(CommitError::PermissionDenied(format!(
                "permission denied: caller '{}' denied party/assignee access on prior node '{}'",
                subj.principal,
                nid.unwrap_or("<anonymous>")
            )));
        }
    }
    Ok(())
}

async fn resolve_principal_controller_async(
    sf: &StateFn,
    principal: &str,
    fallback_ctrl: Option<&str>,
    ops: &[CommitOp],
) -> Result<Option<String>, CommitError> {
    let clean = principal.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    if is_human_principal(clean) {
        return Ok(Some(clean.to_ascii_lowercase()));
    }
    let state_opt = Some(std::sync::Arc::clone(sf));
    let mut ctrl = effective_controller_state(&state_opt, clean, ops)
        .await
        .map_err(CommitError::Backend)?;
    if ctrl.is_none() {
        ctrl = owned_agent_controller(clean).or_else(|| fallback_ctrl.map(str::to_string));
    }
    Ok(ctrl.map(|c| c.trim().to_ascii_lowercase()).filter(|c| !c.is_empty()))
}

/// Enforces controller conflict-of-interest checks on edges: rejects `agent -> controller`,
/// `human -> own-agent`, `proposed_by`/`proposed_controller` conflicts, and same-controller
/// sibling-agent edges on `approval`/`inbox` targets.
pub(super) async fn check_edge_controller_conflict_async(
    sf: &StateFn,
    caller: &str,
    caller_ctrl: Option<&str>,
    dst_node: Option<&Node>,
    dst_bare: &str,
    kind: &str,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    let Some(dn) = dst_node else {
        return Ok(());
    };
    let Some(cc) = resolve_principal_controller_async(sf, caller, caller_ctrl, ops).await? else {
        return Ok(());
    };
    let owner = dn.owner.trim();
    if !owner.is_empty() {
        let check_owner_ctrl = is_human_principal(caller)
            || owner.eq_ignore_ascii_case(&cc)
            || dn.has_tag("approval")
            || dn.has_tag("inbox");
        if check_owner_ctrl {
            if let Some(dc) = resolve_principal_controller_async(sf, owner, None, ops).await? {
                if dc.eq_ignore_ascii_case(&cc) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{caller}' controller '{cc}' conflicts with '{owner}' on edge '{kind}' -> '{dst_bare}'"
                    )));
                }
            }
        }
    }
    let mut proposal_refs: Vec<&str> = Vec::new();
    let ap_obj = dn.body.get("approval_policy").filter(|v| v.is_object());
    for obj in [Some(&dn.body), ap_obj].into_iter().flatten() {
        for key in ["proposed_by", "proposed_controller"] {
            if let Some(s) = obj.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                proposal_refs.push(s);
            }
        }
    }
    for target_principal in proposal_refs {
        if let Some(dc) = resolve_principal_controller_async(sf, target_principal, None, ops).await? {
            if dc.eq_ignore_ascii_case(&cc) {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: caller '{caller}' controller '{cc}' conflicts with '{target_principal}' on edge '{kind}' -> '{dst_bare}'"
                )));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Minimal domain-free Scoped State primitive (envelope, epoch, owner policy,
// scoped commit stamping, scoped read/query filtering, and scoped subscribe).
// ---------------------------------------------------------------------------

/// Node ID prefix for per-scope descriptors (`policy:scope:<scope_id>`) and opaque
/// owner-protected per-scope package policy nodes (`policy:scope:<scope_id>:<key>`).
pub const POLICY_SCOPE_PREFIX: &str = "policy:scope:";
/// Maximum byte length of the `<key>` suffix in `policy:scope:<scope_id>:<key>`.
pub const MAX_SCOPE_POLICY_KEY_LEN: usize = 128;
/// Canonical [`ReadAuthorizer::name`] for [`ScopeReadAuthorizer`].
pub const SCOPE_READ_AUTHORIZER_NAME: &str = "scope_token";

const SCOPED_NODE_PAGE_SIZE: usize = 500;
const SCOPED_EVENT_BATCH_SIZE: usize = 500;
const SCOPED_TAG_ENTRY_BATCH_SIZE: usize = 500;
const SCOPED_SUB_CHANNEL_CAP: usize = 1024;

/// Domain-free, owner-protected Scope descriptor stored at `policy:scope:<scope_id>`.
///
/// Contains only the scope identifier, a strictly monotonic revocation `epoch` (`>= 1`), and the
/// canonical human `owner` principal. Domain-specific package policies live as separate opaque
/// JSON nodes at `policy:scope:<scope_id>:<key>` (never parsed by the Store).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeDescriptor {
    pub scope_id: String,
    pub epoch: u64,
    pub owner: String,
}

/// Parsed form of a `policy:scope:*` node ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopePolicyNodeRef<'a> {
    /// `policy:scope:<scope_id>` — holds [`ScopeDescriptor`].
    Descriptor { scope_id: &'a str },
    /// `policy:scope:<scope_id>:<key>` — holds opaque package-owned policy JSON.
    Package { scope_id: &'a str, key: &'a str },
}

impl<'a> ScopePolicyNodeRef<'a> {
    pub fn scope_id(self) -> &'a str {
        match self {
            Self::Descriptor { scope_id } | Self::Package { scope_id, .. } => scope_id,
        }
    }
}

/// Returns `true` when `id` (trimmed) starts with [`POLICY_SCOPE_PREFIX`].
pub fn is_scope_policy_node_id(id: &str) -> bool {
    id.trim().starts_with(POLICY_SCOPE_PREFIX)
}

fn validate_scope_policy_key(raw: &str) -> Result<&str, ScopeError> {
    if raw.is_empty() || raw.len() > MAX_SCOPE_POLICY_KEY_LEN {
        return Err(ScopeError::InvalidDescriptor(format!(
            "scope policy key must be 1..={MAX_SCOPE_POLICY_KEY_LEN} bytes"
        )));
    }
    if raw != raw.trim()
        || raw.contains("://")
        || raw.starts_with(':')
        || raw.ends_with(':')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ScopeError::InvalidDescriptor(format!(
            "invalid scope policy key '{raw}'"
        )));
    }
    Ok(raw)
}

/// Formats the descriptor node ID `policy:scope:<scope_id>`.
pub fn scope_descriptor_node_id(scope_id: &str) -> Result<String, ScopeError> {
    let clean = validate_scope_id(scope_id)?;
    Ok(format!("{POLICY_SCOPE_PREFIX}{clean}"))
}

/// Formats an opaque package policy node ID `policy:scope:<scope_id>:<key>`.
pub fn scope_policy_node_id(scope_id: &str, key: &str) -> Result<String, ScopeError> {
    let clean = validate_scope_id(scope_id)?;
    let k = validate_scope_policy_key(key)?;
    Ok(format!("{POLICY_SCOPE_PREFIX}{clean}:{k}"))
}

/// Parses `id` if it starts with [`POLICY_SCOPE_PREFIX`], returning `None` for all other node IDs.
pub fn parse_scope_policy_node_id(id: &str) -> Option<Result<ScopePolicyNodeRef<'_>, ScopeError>> {
    let rest = id.trim().strip_prefix(POLICY_SCOPE_PREFIX)?;
    Some(match rest.split_once(':') {
        None => validate_scope_id(rest).map(|scope_id| ScopePolicyNodeRef::Descriptor { scope_id }),
        Some((sid, key)) => validate_scope_id(sid).and_then(|scope_id| {
            validate_scope_policy_key(key)
                .map(|key| ScopePolicyNodeRef::Package { scope_id, key })
        }),
    })
}

/// Strictly parses and validates a [`ScopeDescriptor`] JSON body for `expected_scope_id`.
pub fn parse_scope_descriptor(
    expected_scope_id: &str,
    body: &Value,
) -> Result<ScopeDescriptor, ScopeError> {
    let desc: ScopeDescriptor = serde_json::from_value(body.clone())
        .map_err(|e| ScopeError::InvalidDescriptor(format!("invalid JSON: {e}")))?;
    validate_scope_id(&desc.scope_id)?;
    if desc.scope_id != expected_scope_id {
        return Err(ScopeError::InvalidDescriptor(format!(
            "descriptor scope_id '{}' does not match node scope '{expected_scope_id}'",
            desc.scope_id
        )));
    }
    if desc.epoch < INITIAL_SCOPE_EPOCH {
        return Err(ScopeError::InvalidDescriptor(format!(
            "descriptor epoch must be >= {INITIAL_SCOPE_EPOCH} (got {})",
            desc.epoch
        )));
    }
    if desc.owner != desc.owner.trim() || !is_human_principal(&desc.owner) {
        return Err(ScopeError::InvalidDescriptor(format!(
            "descriptor owner must be a canonical 'human:<id>' principal (got '{}')",
            desc.owner
        )));
    }
    Ok(desc)
}

/// Extracts the single canonical `scope_id:<id>` envelope tag from `tags`, if any.
/// Fails closed on malformed or conflicting `scope_id:` tags.
pub(crate) fn extract_scope_tag(tags: &[String]) -> Result<Option<String>, ScopeError> {
    let mut found: Option<String> = None;
    for raw in tags {
        let low = raw.trim().to_ascii_lowercase();
        let Some(rest) = low.strip_prefix(SCOPE_ID_TAG_PREFIX) else {
            continue;
        };
        let valid = validate_scope_id(rest)?;
        match &found {
            Some(prev) if prev != valid => {
                return Err(ScopeError::ScopeEscape(format!(
                    "conflicting scope_id tags '{prev}' and '{valid}'"
                )));
            }
            Some(_) => {}
            None => found = Some(valid.to_string()),
        }
    }
    Ok(found)
}

fn extract_scope_tag_from_json(val: Option<&Value>) -> Result<Option<String>, ScopeError> {
    let Some(Value::Array(arr)) = val else {
        return Ok(None);
    };
    let mut found: Option<String> = None;
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let low = raw.trim().to_ascii_lowercase();
        let Some(rest) = low.strip_prefix(SCOPE_ID_TAG_PREFIX) else {
            continue;
        };
        let valid = validate_scope_id(rest)?;
        match &found {
            Some(prev) if prev != valid => {
                return Err(ScopeError::ScopeEscape(format!(
                    "conflicting scope_id tags '{prev}' and '{valid}'"
                )));
            }
            Some(_) => {}
            None => found = Some(valid.to_string()),
        }
    }
    Ok(found)
}

/// Returns `true` when `raw` is a colon-namespaced domain identifier (`<ns>:<rest>`)
/// rather than a canonical Store `scope_id` envelope (which forbids `:`).
///
/// `scope_id:<id>` tags, `policy:scope:*` node IDs, `policy:*` node bodies,
/// `ScopeDescriptor.scope_id`, top-level event `payload.scope_id`, and
/// [`validate_scope_id`] remain strict and never accept colons.
fn is_namespaced_domain_scope_ref(raw: &str) -> bool {
    if raw.is_empty()
        || raw != raw.trim()
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some((ns, rest)) = raw.split_once(':') else {
        return false;
    };
    !ns.is_empty()
        && !rest.is_empty()
        && !rest.starts_with("//")
        && !ns.eq_ignore_ascii_case(SCOPE_ID_FIELD)
        && ns.as_bytes()[0].is_ascii_alphanumeric()
        && ns
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(crate) fn extract_body_scope_field(body: &Value) -> Result<Option<String>, ScopeError> {
    extract_node_body_scope_field(body, true)
}

fn extract_node_body_scope_field(body: &Value, strict: bool) -> Result<Option<String>, ScopeError> {
    let Some(obj) = body.as_object() else {
        return Ok(None);
    };
    let Some(val) = obj.get(SCOPE_ID_FIELD) else {
        return Ok(None);
    };
    match val {
        Value::String(s) if !strict && is_namespaced_domain_scope_ref(s) => Ok(None),
        Value::String(s) => Ok(Some(validate_scope_id(s)?.to_string())),
        _ => Err(ScopeError::InvalidScopeId(
            "scope_id field must be a canonical string".into(),
        )),
    }
}

fn resolve_table_scope_val(val: Option<&SqlVal>) -> Result<&str, ScopeError> {
    match val {
        None => Ok(DEFAULT_SCOPE_ID),
        Some(SqlVal::Text(s)) if is_namespaced_domain_scope_ref(s) => Ok(DEFAULT_SCOPE_ID),
        Some(SqlVal::Text(s)) => validate_scope_id(s),
        Some(_) => Err(ScopeError::InvalidScopeId(
            "table scope_id column must be canonical text".into(),
        )),
    }
}

fn event_targets_policy_node(event: &StoreEvent) -> bool {
    is_policy_node_id(bare_node_id(&event.target))
        || event
            .payload
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| is_policy_node_id(bare_node_id(id)))
}

fn merge_scope_signal(
    acc: &mut Option<String>,
    next: Option<String>,
    label: &str,
) -> Result<(), ScopeError> {
    let Some(s) = next else {
        return Ok(());
    };
    match acc {
        Some(prev) if prev != &s => Err(ScopeError::ScopeEscape(format!(
            "conflicting scope_id '{prev}' vs {label} '{s}'"
        ))),
        Some(_) => Ok(()),
        None => {
            *acc = Some(s);
            Ok(())
        }
    }
}

/// Resolves a node's explicit `scope_id` across its `policy:scope:*` ID, `scope_id:` tag, and
/// optional `body.scope_id` field, failing closed on malformed or conflicting signals.
/// Returns `Ok(None)` when the node carries no explicit scope (implicit [`DEFAULT_SCOPE_ID`]).
fn resolve_node_scope_strict(
    id: Option<&str>,
    tags: &[String],
    body: &Value,
) -> Result<Option<String>, ScopeError> {
    let mut acc: Option<String> = None;
    if let Some(nid) = id {
        if let Some(parsed) = parse_scope_policy_node_id(nid) {
            merge_scope_signal(&mut acc, Some(parsed?.scope_id().to_string()), "node id")?;
        }
    }
    merge_scope_signal(&mut acc, extract_scope_tag(tags)?, "tag")?;
    let strict_body = id.is_some_and(is_policy_node_id);
    merge_scope_signal(
        &mut acc,
        extract_node_body_scope_field(body, strict_body)?,
        "body.scope_id",
    )?;
    Ok(acc)
}

/// Validates that an unscoped mutation on a node carrying a `scope_id:` envelope tag does not
/// remove, duplicate, or alter its scope (including via `body.scope_id` or same-batch
/// `DeleteNode` + `PutNode`). No-op (zero reads) for nodes without `scope_id:` tags.
pub(super) fn check_unscoped_scope_tag_transition(
    nid: &str,
    initial_tag_scope: Option<&str>,
    next_tags: &[String],
    next_body: &Value,
    patch: Option<&Value>,
) -> Result<(), CommitError> {
    let next_tag_scope = extract_scope_tag(next_tags)?;
    if let Some(prev) = initial_tag_scope {
        if let Some(p) = patch.and_then(Value::as_object) {
            if matches!(p.get(SCOPE_ID_FIELD), Some(Value::Null)) {
                return Err(ScopeError::ScopeEscape(format!(
                    "cannot clear scope_id on node '{nid}' via merge patch"
                ))
                .into());
            }
        }
        match next_tag_scope.as_deref() {
            Some(next) if next == prev => {}
            Some(next) => {
                return Err(ScopeError::ScopeEscape(format!(
                    "cannot move node '{nid}' from scope '{prev}' to '{next}'"
                ))
                .into());
            }
            None => {
                return Err(ScopeError::ScopeEscape(format!(
                    "cannot remove scope_id envelope tag from node '{nid}' (scope '{prev}')"
                ))
                .into());
            }
        }
        if let Some(bs) = extract_node_body_scope_field(next_body, is_policy_node_id(nid))? {
            if bs != prev {
                return Err(ScopeError::ScopeEscape(format!(
                    "cannot move node '{nid}' from scope '{prev}' to '{bs}'"
                ))
                .into());
            }
        }
    } else if let Some(ref next) = next_tag_scope {
        if let Some(bs) = extract_node_body_scope_field(next_body, is_policy_node_id(nid))? {
            if &bs != next {
                return Err(ScopeError::ScopeEscape(format!(
                    "conflicting scope_id tag '{next}' and body.scope_id '{bs}' on node '{nid}'"
                ))
                .into());
            }
        }
    }
    Ok(())
}

/// Stamps `payload["scope_id"]` on a backend-generated node or edge event ONLY when `node_id` is a
/// `policy:scope:*` node or `tags` carries an explicit canonical `scope_id:<id>` tag.
/// Leaves unscoped event payloads completely untouched.
pub(crate) fn stamp_event_payload_scope(payload: &mut Value, node_id: &str, tags: &[String]) {
    let scope = match parse_scope_policy_node_id(node_id) {
        Some(Ok(r)) => Some(r.scope_id().to_string()),
        Some(Err(_)) => None,
        None => extract_scope_tag(tags).ok().flatten(),
    };
    if let (Some(sid), Some(obj)) = (scope, payload.as_object_mut()) {
        obj.insert(SCOPE_ID_FIELD.to_string(), Value::String(sid));
    }
}

/// Stamps `payload["scope_id"]` on a backend-generated table event ONLY when the row carries a
/// `scope_id` `SqlVal::Text` value passing [`validate_scope_id`]. Leaves unscoped table event
/// payloads completely untouched.
pub(crate) fn stamp_table_event_payload_scope(payload: &mut Value, scope_val: Option<&SqlVal>) {
    let Some(SqlVal::Text(raw)) = scope_val else {
        return;
    };
    let Ok(sid) = validate_scope_id(raw) else {
        return;
    };
    if let Some(obj) = payload.as_object_mut() {
        obj.insert(SCOPE_ID_FIELD.to_string(), Value::String(sid.to_string()));
    }
}

/// Resolves the effective `scope_id` of a deleted node tombstone from its `policy:scope:*` ID (if
/// any) and retained `tags`, failing closed on malformed or conflicting signals and defaulting to
/// [`DEFAULT_SCOPE_ID`].
pub(crate) fn resolve_deleted_node_scope(id: &str, tags: &[String]) -> Result<String, ScopeError> {
    let mut acc: Option<String> = None;
    if let Some(parsed) = parse_scope_policy_node_id(id) {
        merge_scope_signal(&mut acc, Some(parsed?.scope_id().to_string()), "node id")?;
    }
    merge_scope_signal(&mut acc, extract_scope_tag(tags)?, "tag")?;
    Ok(acc.unwrap_or_else(|| DEFAULT_SCOPE_ID.to_string()))
}

/// Returns the effective canonical `scope_id` envelope of `node` (matching strict tag lowercasing
/// and [`validate_scope_id`] validation), defaulting to [`DEFAULT_SCOPE_ID`] when unset or invalid.
pub fn node_scope_id(node: &Node) -> Cow<'_, str> {
    match resolve_node_scope_strict(Some(&node.id), &node.tags, &node.body) {
        Ok(Some(s)) => Cow::Owned(s),
        Ok(None) | Err(_) => Cow::Borrowed(DEFAULT_SCOPE_ID),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ResolvedNodeScope {
    /// Node exists (live or deleted) or is `policy:scope:*` with an explicit valid scope.
    Explicit(String),
    /// Node exists (live or deleted) with no explicit scope (implicit `DEFAULT_SCOPE_ID`).
    ImplicitDefault,
    /// Node does not exist (neither live nor deleted tombstone).
    Absent,
    /// Node carries a malformed or conflicting scope envelope (fail closed).
    Invalid,
}

impl ResolvedNodeScope {
    fn effective_or_default(&self) -> Option<&str> {
        match self {
            Self::Explicit(s) => Some(s.as_str()),
            Self::ImplicitDefault | Self::Absent => Some(DEFAULT_SCOPE_ID),
            Self::Invalid => None,
        }
    }
}

type DeletedTagsFn<'a> = dyn Fn(&str) -> Option<Vec<String>> + 'a;

fn lookup_node_scope_with(
    id: &str,
    read: &StoreReadFn<'_>,
    deleted_tags: Option<&DeletedTagsFn<'_>>,
    memo: &mut HashMap<String, ResolvedNodeScope>,
) -> Result<ResolvedNodeScope, String> {
    let clean = bare_node_id(id);
    if clean.is_empty() {
        return Ok(ResolvedNodeScope::Absent);
    }
    if let Some(cached) = memo.get(clean) {
        return Ok(cached.clone());
    }
    let resolved = if let Some(parsed) = parse_scope_policy_node_id(clean) {
        match parsed {
            Ok(r) => ResolvedNodeScope::Explicit(r.scope_id().to_string()),
            Err(_) => ResolvedNodeScope::Invalid,
        }
    } else if validate_id("node id", clean).is_err() {
        ResolvedNodeScope::Absent
    } else if let Some(node) = read_live_node_sync(read, clean)? {
        match resolve_node_scope_strict(Some(&node.id), &node.tags, &node.body) {
            Ok(Some(s)) => ResolvedNodeScope::Explicit(s),
            Ok(None) => ResolvedNodeScope::ImplicitDefault,
            Err(_) => ResolvedNodeScope::Invalid,
        }
    } else if let Some(tags) = deleted_tags.and_then(|f| f(clean)) {
        match extract_scope_tag(&tags) {
            Ok(Some(s)) => ResolvedNodeScope::Explicit(s),
            Ok(None) => ResolvedNodeScope::ImplicitDefault,
            Err(_) => ResolvedNodeScope::Invalid,
        }
    } else {
        ResolvedNodeScope::Absent
    };
    memo.insert(clean.to_string(), resolved.clone());
    Ok(resolved)
}

/// Returns the effective `scope_id` envelope of `edge` (derived from its `src` node), defaulting
/// to [`DEFAULT_SCOPE_ID`].
pub fn edge_scope_id(edge: &Edge, backend: &dyn StoreBackend) -> Result<String, String> {
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let del = |id: &str| backend.deleted_node_tags(id);
    let mut memo = HashMap::new();
    let res = lookup_node_scope_with(&edge.src, read, Some(&del), &mut memo)?;
    res.effective_or_default()
        .map(str::to_string)
        .ok_or_else(|| format!("edge src '{}' has an invalid scope_id envelope", edge.src))
}

/// Returns the effective `scope_id` envelope of `event`, defaulting to [`DEFAULT_SCOPE_ID`].
pub fn event_scope_id(event: &StoreEvent, backend: &dyn StoreBackend) -> Result<String, String> {
    if let Some(s) = extract_body_scope_field(&event.payload).map_err(|e| e.to_string())? {
        return Ok(s);
    }
    if let Some(s) =
        extract_scope_tag_from_json(event.payload.get("tags")).map_err(|e| e.to_string())?
    {
        return Ok(s);
    }
    if let Some(body) = event.payload.get("body") {
        if let Some(s) = extract_node_body_scope_field(body, event_targets_policy_node(event))
            .map_err(|e| e.to_string())?
        {
            return Ok(s);
        }
    }
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let del = |id: &str| backend.deleted_node_tags(id);
    let mut memo = HashMap::new();
    let target_id = match StoreEventKind::parse(&event.kind) {
        Some(StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted) => {
            event.payload.get("src").and_then(Value::as_str)
        }
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeDeleted
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => event
            .payload
            .get("id")
            .and_then(Value::as_str)
            .or(Some(event.target.as_str())),
        Some(
            StoreEventKind::TablePut | StoreEventKind::TablePatch | StoreEventKind::TableDeleted,
        ) => None,
        _ => Some(event.target.as_str()),
    };
    if let Some(tid) = target_id {
        let res = lookup_node_scope_with(tid, read, Some(&del), &mut memo)?;
        return res
            .effective_or_default()
            .map(str::to_string)
            .ok_or_else(|| format!("event target '{tid}' has an invalid scope_id envelope"));
    }
    Ok(DEFAULT_SCOPE_ID.to_string())
}

pub(crate) fn can_read_node_for_scope(token: &ScopeToken, node: &Node) -> bool {
    match resolve_node_scope_strict(Some(&node.id), &node.tags, &node.body) {
        Ok(Some(s)) => token.can_read(&s),
        Ok(None) => token.can_read(DEFAULT_SCOPE_ID),
        Err(_) => false,
    }
}

fn can_read_table_row_for_scope(token: &ScopeToken, row: &RowData) -> bool {
    resolve_table_scope_val(row.columns.get(SCOPE_ID_FIELD)).is_ok_and(|s| token.can_read(s))
}

fn can_read_edge_with(
    token: &ScopeToken,
    src: &str,
    dst: &str,
    read: &StoreReadFn<'_>,
    deleted_tags: Option<&DeletedTagsFn<'_>>,
    memo: &mut HashMap<String, ResolvedNodeScope>,
) -> Result<bool, String> {
    let src_res = lookup_node_scope_with(src, read, deleted_tags, memo)?;
    if deleted_tags.is_none() && matches!(src_res, ResolvedNodeScope::Absent) {
        return Ok(false);
    }
    let Some(src_scope) = src_res.effective_or_default() else {
        return Ok(false);
    };
    if !token.can_read(src_scope) {
        return Ok(false);
    }
    match Handle::parse(dst) {
        Ok(Handle::Role(_)) => Ok(true),
        Ok(Handle::Human(_)) | Ok(Handle::Agent(_)) => {
            match lookup_node_scope_with(dst, read, deleted_tags, memo)? {
                ResolvedNodeScope::Explicit(s) => Ok(token.can_read(&s)),
                ResolvedNodeScope::ImplicitDefault | ResolvedNodeScope::Absent => Ok(true),
                ResolvedNodeScope::Invalid => Ok(false),
            }
        }
        Ok(Handle::Node(nid)) => {
            let dst_res = lookup_node_scope_with(&nid, read, deleted_tags, memo)?;
            if deleted_tags.is_none() && matches!(dst_res, ResolvedNodeScope::Absent) {
                return Ok(false);
            }
            Ok(dst_res
                .effective_or_default()
                .is_some_and(|s| token.can_read(s)))
        }
        Err(_) => {
            let dst_res = lookup_node_scope_with(dst, read, deleted_tags, memo)?;
            Ok(dst_res
                .effective_or_default()
                .is_some_and(|s| token.can_read(s)))
        }
    }
}

fn can_read_event_with(
    token: &ScopeToken,
    event: &StoreEvent,
    read: &StoreReadFn<'_>,
    deleted_tags: Option<&DeletedTagsFn<'_>>,
    memo: &mut HashMap<String, ResolvedNodeScope>,
) -> Result<bool, String> {
    let mut inline_scope: Option<String> = None;
    let Ok(pl_scope) = extract_body_scope_field(&event.payload) else {
        return Ok(false);
    };
    if merge_scope_signal(&mut inline_scope, pl_scope, "payload.scope_id").is_err() {
        return Ok(false);
    }
    let Ok(tag_scope) = extract_scope_tag_from_json(event.payload.get("tags")) else {
        return Ok(false);
    };
    if merge_scope_signal(&mut inline_scope, tag_scope, "payload.tags").is_err() {
        return Ok(false);
    }
    if let Some(body) = event.payload.get("body") {
        let Ok(body_scope) =
            extract_node_body_scope_field(body, event_targets_policy_node(event))
        else {
            return Ok(false);
        };
        if merge_scope_signal(&mut inline_scope, body_scope, "payload.body.scope_id").is_err() {
            return Ok(false);
        }
    }
    if let Some(ref s) = inline_scope {
        if !token.can_read(s) {
            return Ok(false);
        }
    }

    match StoreEventKind::parse(&event.kind) {
        Some(StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted) => {
            let (Some(src), Some(dst)) = (
                event.payload.get("src").and_then(Value::as_str),
                event.payload.get("dst").and_then(Value::as_str),
            ) else {
                return Ok(false);
            };
            can_read_edge_with(token, src, dst, read, deleted_tags, memo)
        }
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeDeleted
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            let nid = event
                .payload
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(event.target.as_str());
            if let Some(parsed) = parse_scope_policy_node_id(bare_node_id(nid)) {
                let Ok(r) = parsed else {
                    return Ok(false);
                };
                if inline_scope.as_deref().is_some_and(|s| s != r.scope_id()) {
                    return Ok(false);
                }
                return Ok(token.can_read(r.scope_id()));
            }
            if inline_scope.is_some() {
                return Ok(true);
            }
            let res = lookup_node_scope_with(nid, read, deleted_tags, memo)?;
            Ok(res.effective_or_default().is_some_and(|s| token.can_read(s)))
        }
        Some(
            StoreEventKind::TablePut | StoreEventKind::TablePatch | StoreEventKind::TableDeleted,
        ) => Ok(inline_scope.is_some() || token.can_read(DEFAULT_SCOPE_ID)),
        None => {
            let bare_tgt = bare_node_id(&event.target);
            if let Some(parsed) = parse_scope_policy_node_id(bare_tgt) {
                let Ok(r) = parsed else {
                    return Ok(false);
                };
                return Ok(token.can_read(r.scope_id()));
            }
            if inline_scope.is_some() {
                return Ok(true);
            }
            if !bare_tgt.is_empty() && !is_actor_principal(bare_tgt) {
                let res = lookup_node_scope_with(bare_tgt, read, deleted_tags, memo)?;
                return Ok(res.effective_or_default().is_some_and(|s| token.can_read(s)));
            }
            Ok(token.can_read(DEFAULT_SCOPE_ID))
        }
    }
}

/// Verifies that every item in a cached/replayed [`CommitResult`] remains within `token`'s current
/// `read_scopes` and `write_scopes` (failing closed on truncated outcomes, where event payloads are
/// stripped, and on silent `deleted_rows` lacking a matching `TableDeleted` event).
pub(crate) fn verify_commit_result_in_scope(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    res: &CommitResult,
) -> Result<(), CommitError> {
    if res.outcome_truncated {
        return Err(ScopeError::Unavailable.into());
    }
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let del = |id: &str| backend.deleted_node_tags(id);
    let mut memo = HashMap::new();
    for node in &res.nodes {
        let scope = resolve_node_scope_strict(Some(&node.id), &node.tags, &node.body)
            .map_err(|_| ScopeError::Unavailable)?
            .unwrap_or_else(|| DEFAULT_SCOPE_ID.to_string());
        if !token.can_read(&scope) || !token.can_write(&scope) {
            return Err(ScopeError::Unavailable.into());
        }
    }
    for edge in &res.edges {
        if !can_read_edge_with(token, &edge.src, &edge.dst, read, Some(&del), &mut memo)
            .map_err(CommitError::Backend)?
        {
            return Err(ScopeError::Unavailable.into());
        }
        let src_res = lookup_node_scope_with(&edge.src, read, Some(&del), &mut memo)
            .map_err(CommitError::Backend)?;
        let Some(src_scope) = src_res.effective_or_default() else {
            return Err(ScopeError::Unavailable.into());
        };
        if !token.can_write(src_scope) {
            return Err(ScopeError::Unavailable.into());
        }
    }
    for tr in &res.table_rows {
        let scope = resolve_table_scope_val(tr.row.columns.get(SCOPE_ID_FIELD))
            .map_err(|_| ScopeError::Unavailable)?;
        if !token.can_read(scope) || !token.can_write(scope) {
            return Err(ScopeError::Unavailable.into());
        }
    }
    for ev in &res.events {
        if !can_read_event_with(token, ev, read, Some(&del), &mut memo)
            .map_err(CommitError::Backend)?
        {
            return Err(ScopeError::Unavailable.into());
        }
        let ev_scope = event_scope_id(ev, backend).map_err(|_| ScopeError::Unavailable)?;
        if !token.can_write(&ev_scope) {
            return Err(ScopeError::Unavailable.into());
        }
    }
    for dr in &res.deleted_rows {
        let pk_str = dr.pk.display_key();
        let covered = res.events.iter().any(|ev| {
            StoreEventKind::parse(&ev.kind) == Some(StoreEventKind::TableDeleted)
                && ev.payload.get("table").and_then(Value::as_str) == Some(dr.table.as_str())
                && ev.payload.get("pk").and_then(Value::as_str) == Some(pk_str.as_str())
        });
        if !covered {
            return Err(ScopeError::Unavailable.into());
        }
    }
    Ok(())
}

/// Scope-gated `lookup_commit_dedupe`: requires `caller == token.actor()`, live token/epochs, and
/// verifies any cached [`CommitResult`] remains inside `token`'s current scopes before replay.
pub(crate) fn lookup_scoped_commit_dedupe(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    caller: &str,
    client_op_id: &str,
    request_hash: &str,
) -> Result<Option<CommitResult>, CommitError> {
    let caller_trim = caller.trim();
    if caller_trim != token.actor() {
        return Err(ScopeError::ActorMismatch {
            token_actor: token.actor().to_string(),
            caller: caller_trim.to_string(),
        }
        .into());
    }
    verify_scope_token_live(backend, token)?;
    let Some(cached) = backend.lookup_commit_dedupe(caller_trim, client_op_id, request_hash)?
    else {
        return Ok(None);
    };
    verify_commit_result_in_scope(backend, token, &cached)?;
    Ok(Some(cached))
}

/// Reads the live [`ScopeDescriptor`] and node version for `scope_id`, returning `Ok(None)` when
/// absent. Fails closed on malformed descriptor JSON or backend read errors.
pub(crate) fn read_scope_descriptor_with(
    read: &StoreReadFn<'_>,
    scope_id: &str,
) -> Result<Option<(ScopeDescriptor, u64)>, ScopeError> {
    let nid = scope_descriptor_node_id(scope_id)?;
    let node = read_live_node_sync(read, &nid).map_err(ScopeError::Backend)?;
    match node {
        Some(n) => Ok(Some((parse_scope_descriptor(scope_id, &n.body)?, n.version))),
        None => Ok(None),
    }
}

/// Verifies `token` expiry and checks that every `(scope_id, token_epoch)` in `token.epochs()`
/// matches the live monotonic epoch on `policy:scope:<scope_id>` (defaulting to
/// [`INITIAL_SCOPE_EPOCH`] when no descriptor exists yet). Returns `NodeVersion` CAS
/// preconditions pinning every inspected descriptor version against concurrent epoch bumps.
pub(crate) fn verify_scope_token_live_with(
    read: &StoreReadFn<'_>,
    token: &ScopeToken,
    now_ms: i64,
) -> Result<Vec<Precondition>, ScopeError> {
    token.check_not_expired(now_ms)?;
    let mut pre = Vec::with_capacity(token.epochs().len());
    for (scope_id, &token_epoch) in token.epochs() {
        let nid = scope_descriptor_node_id(scope_id)?;
        let (current_epoch, version) = match read_scope_descriptor_with(read, scope_id)? {
            Some((desc, ver)) => (desc.epoch, ver),
            None => (INITIAL_SCOPE_EPOCH, 0),
        };
        if token_epoch != current_epoch {
            return Err(ScopeError::EpochRevoked {
                scope_id: scope_id.clone(),
                token_epoch,
                current_epoch,
            });
        }
        pre.push(Precondition::NodeVersion {
            id: nid,
            expected: version,
        });
    }
    Ok(pre)
}

/// Verifies `token` expiry and live per-scope epochs against `backend`.
pub fn verify_scope_token_live(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
) -> Result<Vec<Precondition>, ScopeError> {
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    verify_scope_token_live_with(read, token, backend.now_ms())
}

/// Composable [`ReadAuthorizer`] enforcing a verified [`ScopeToken`]'s `actor`, `read_scopes`,
/// expiry, and live per-scope `epoch`s (for `SessionReadPolicy` / RPC / HTTP sessions).
#[derive(Clone)]
pub struct ScopeReadAuthorizer {
    token: ScopeToken,
    clock: ClockFn,
}

impl fmt::Debug for ScopeReadAuthorizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeReadAuthorizer")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl ScopeReadAuthorizer {
    pub fn new(token: ScopeToken) -> Self {
        Self {
            token,
            clock: Arc::new(epoch_now_ms),
        }
    }

    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    pub fn token(&self) -> &ScopeToken {
        &self.token
    }

    fn check_ctx_and_live(
        &self,
        ctx: &ReadAuthContext,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<(), String> {
        let caller = ctx.principal.trim();
        if caller != self.token.actor() {
            return Err(ScopeError::ActorMismatch {
                token_actor: self.token.actor().to_string(),
                caller: caller.to_string(),
            }
            .to_string());
        }
        let Some(read_fn) = read else {
            return Err(
                "permission denied: scope token epoch check requires a store reader".to_string(),
            );
        };
        verify_scope_token_live_with(read_fn, &self.token, (self.clock)())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

impl ReadAuthorizer for ScopeReadAuthorizer {
    fn name(&self) -> &str {
        SCOPE_READ_AUTHORIZER_NAME
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        self.check_ctx_and_live(ctx, read)?;
        Ok(can_read_node_for_scope(&self.token, node))
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        self.check_ctx_and_live(ctx, Some(read))?;
        let mut memo = HashMap::new();
        can_read_event_with(&self.token, event, read, None, &mut memo)
    }

    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        self.check_ctx_and_live(ctx, Some(read))?;
        let allows_id = |id: &str| {
            parse_scope_policy_node_id(bare_node_id(id))
                .is_none_or(|parsed| parsed.is_ok_and(|r| self.token.can_read(r.scope_id())))
        };
        let mut stack = vec![req];
        while let Some(cur) = stack.pop() {
            match cur {
                StoreRead::Node { id } => {
                    if !allows_id(id) {
                        return Ok(false);
                    }
                }
                StoreRead::NodeTagEntries { id: Some(id), .. } if !id.trim().is_empty() => {
                    if !allows_id(id) {
                        return Ok(false);
                    }
                }
                StoreRead::Edges { src, dst, .. } => {
                    if [src.as_deref(), dst.as_deref()]
                        .into_iter()
                        .flatten()
                        .any(|id| !allows_id(id))
                    {
                        return Ok(false);
                    }
                }
                StoreRead::Snapshot { reads } => stack.extend(reads.iter().rev()),
                _ => {}
            }
        }
        Ok(true)
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        is_scope_policy_node_id(bare_node_id(&event.target))
            || event
                .payload
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| is_scope_policy_node_id(bare_node_id(id)))
    }
}

// ---------------------------------------------------------------------------
// Scope-owner authorization & policy:* validation
// ---------------------------------------------------------------------------

fn parent_scope_prefixes(scope_id: &str) -> impl Iterator<Item = &str> {
    let mut cur = scope_id;
    std::iter::from_fn(move || {
        let (parent, _) = cur.rsplit_once('/')?;
        cur = parent;
        Some(parent)
    })
}

fn check_descriptor_transition(
    scope_id: &str,
    prev: Option<&ScopeDescriptor>,
    body: &Value,
) -> Result<ScopeDescriptor, ScopeError> {
    let next = parse_scope_descriptor(scope_id, body)?;
    if let Some(old) = prev {
        if next.epoch < old.epoch {
            return Err(ScopeError::EpochRegression {
                scope_id: scope_id.to_string(),
                current_epoch: old.epoch,
                attempted_epoch: next.epoch,
            });
        }
    }
    Ok(next)
}

fn check_scope_owner_match(
    caller: &str,
    scope_id: &str,
    nid: &str,
    desc: Option<&ScopeDescriptor>,
    ancestor_owner: Option<&str>,
    is_store_owner: bool,
) -> Result<(), ScopeError> {
    if is_store_principal(caller) {
        return Ok(());
    }
    if !is_human_principal(caller) {
        return Err(ScopeError::OwnerRequired(format!(
            "caller '{caller}' cannot modify owner-protected policy node '{nid}' in scope '{scope_id}'"
        )));
    }
    if let Some(d) = desc {
        if caller == d.owner {
            return Ok(());
        }
        return Err(ScopeError::OwnerRequired(format!(
            "caller '{caller}' is not the owner of scope '{scope_id}' (cannot modify '{nid}')"
        )));
    }
    if let Some(anc) = ancestor_owner {
        if caller == anc {
            return Ok(());
        }
        return Err(ScopeError::OwnerRequired(format!(
            "caller '{caller}' is not the owner of ancestor scope for '{scope_id}' (cannot modify '{nid}')"
        )));
    }
    if is_store_owner {
        return Ok(());
    }
    Err(ScopeError::OwnerRequired(format!(
        "caller '{caller}' cannot modify owner-protected policy node '{nid}' in scope '{scope_id}'"
    )))
}

fn check_human_scope_owner_sync(
    backend: &dyn StoreBackend,
    caller: &str,
    provenance: Option<CommitProvenance>,
    scope_id: &str,
    nid: &str,
    staged_descs: &BTreeMap<String, ScopeDescriptor>,
) -> Result<Option<ScopeDescriptor>, ScopeError> {
    if !is_human_principal(caller) || provenance == Some(CommitProvenance::UntrustedData) {
        return Err(ScopeError::OwnerRequired(format!(
            "caller '{caller}' cannot modify owner-protected policy node '{nid}' in scope '{scope_id}'"
        )));
    }
    let caller_node = read_active_backend_node(backend, caller).map_err(ScopeError::Backend)?;
    if caller_node.as_ref().is_some_and(node_is_revoked) {
        return Err(ScopeError::OwnerRequired(format!(
            "revoked caller '{caller}' cannot modify policy node '{nid}'"
        )));
    }
    let member_auth = resolve_store_members_caller_auth_with_revocation(backend, caller)
        .map_err(ScopeError::Backend)?;
    let store_owner = match member_auth {
        Some(a) => {
            if a.provenance == Some(CommitProvenance::UntrustedData) {
                return Err(ScopeError::OwnerRequired(format!(
                    "caller '{caller}' is not an active member and cannot modify '{nid}'"
                )));
            }
            a.privilege == CommitPrivilege::Owner
        }
        None => {
            if is_multi_user_backend(backend).map_err(|e| ScopeError::Backend(e.to_string()))? {
                if caller.trim().eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
                    return Err(ScopeError::OwnerRequired(format!(
                        "caller '{caller}' cannot modify owner-protected policy node '{nid}' in scope '{scope_id}'"
                    )));
                }
                let active_owner = caller_node.as_ref().is_some_and(node_is_active_owner);
                if !active_owner
                    && caller_node
                        .as_ref()
                        .is_some_and(|n| node_has_tag_ci(n, "role:guest"))
                {
                    return Err(ScopeError::OwnerRequired(format!(
                        "caller '{caller}' is not an active member and cannot modify '{nid}'"
                    )));
                }
                active_owner
            } else {
                true
            }
        }
    };
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let desc = match staged_descs.get(scope_id) {
        Some(d) => Some(d.clone()),
        None => read_scope_descriptor_with(read, scope_id)?.map(|(d, _)| d),
    };
    let (ancestor_owner, is_store_owner) = if desc.is_some() {
        (None, false)
    } else {
        let mut anc = None;
        for parent in parent_scope_prefixes(scope_id) {
            if let Some(d) = staged_descs.get(parent) {
                anc = Some(d.owner.clone());
                break;
            }
            if let Some((d, _)) = read_scope_descriptor_with(read, parent)? {
                anc = Some(d.owner);
                break;
            }
        }
        (anc, store_owner)
    };
    check_scope_owner_match(
        caller,
        scope_id,
        nid,
        desc.as_ref(),
        ancestor_owner.as_deref(),
        is_store_owner,
    )?;
    Ok(desc)
}

async fn read_active_node_opt_state(
    state: &Option<StateFn>,
    id: &str,
) -> Result<Option<Node>, CommitError> {
    let key = format!("node:{id}");
    let node: Option<Node> = impromptu_core::state_get_typed(state, &key)
        .await
        .map_err(CommitError::Backend)?;
    Ok(node.filter(|n| !n.deleted))
}

async fn read_scope_descriptor_async(
    state: &Option<StateFn>,
    scope_id: &str,
    staged_descs: &BTreeMap<String, ScopeDescriptor>,
) -> Result<Option<ScopeDescriptor>, CommitError> {
    if let Some(d) = staged_descs.get(scope_id) {
        return Ok(Some(d.clone()));
    }
    let nid = scope_descriptor_node_id(scope_id)?;
    match read_active_node_opt_state(state, &nid).await? {
        Some(n) => Ok(Some(parse_scope_descriptor(scope_id, &n.body)?)),
        None => Ok(None),
    }
}

/// Returns `true` when `rbac` defines an explicit `policy:scope:` prefix rule and `subj` is a
/// canonical human principal owning the existing `ScopeDescriptor` (or nearest existing ancestor
/// descriptor) for `nid`. Used so generic seeded `"policy:"` / `"policy"` write gates do not wedge
/// non-owner `store_members` who own a specific Scope, while keeping top-level creation, other
/// scopes, agents, and all non-`policy:scope:*` policy nodes gated strictly.
pub(super) async fn is_delegated_scope_policy_write_async(
    rbac: &PolicyRbacDoc,
    subj: ScopeSubject<'_>,
    nid: &str,
    sf: &StateFn,
) -> Result<bool, CommitError> {
    if !subj.is_human
        || !is_human_principal(subj.principal)
        || !rbac.node_id_prefix_rules.contains_key(POLICY_SCOPE_PREFIX)
    {
        return Ok(false);
    }
    let Some(Ok(parsed)) = parse_scope_policy_node_id(nid) else {
        return Ok(false);
    };
    let scope_id = parsed.scope_id();
    let desc_id = scope_descriptor_node_id(scope_id)?;
    if let Some(node) = read_node_state(sf, &desc_id).await?.filter(|n| !n.deleted) {
        let desc = parse_scope_descriptor(scope_id, &node.body)?;
        return Ok(desc.owner == subj.principal);
    }
    for parent in parent_scope_prefixes(scope_id) {
        let pid = scope_descriptor_node_id(parent)?;
        if let Some(node) = read_node_state(sf, &pid).await?.filter(|n| !n.deleted) {
            let desc = parse_scope_descriptor(parent, &node.body)?;
            return Ok(desc.owner == subj.principal);
        }
    }
    Ok(false)
}

/// Caller authorization snapshot for [`validate_scope_policy_ops_async`].
pub(super) struct ScopePolicyCaller<'a> {
    pub caller: &'a str,
    pub is_store: bool,
    pub is_human: bool,
    pub is_privileged: bool,
    pub provenance: Option<CommitProvenance>,
    pub has_scope_token: bool,
}

fn op_touches_candidate_policy_node(op: &CommitOp) -> bool {
    let id = match op {
        CommitOp::PutNode { id: Some(id), .. } => id.trim(),
        CommitOp::PatchNode { id, .. }
        | CommitOp::DeleteNode { id, .. }
        | CommitOp::AddTags { id, .. }
        | CommitOp::RemoveTags { id, .. } => id.trim(),
        _ => return false,
    };
    is_policy_node_id(id) && !is_declarative_policy_node_id(id)
}

async fn check_human_not_revoked_async(
    caller: &str,
    state: &Option<StateFn>,
    checked: &mut bool,
) -> Result<(), CommitError> {
    if *checked {
        return Ok(());
    }
    let node = read_active_node_opt_state(state, caller).await?;
    if node.as_ref().is_some_and(node_is_revoked) {
        return Err(ScopeError::OwnerRequired(format!(
            "revoked caller '{caller}' cannot modify owner-protected scope policy nodes"
        ))
        .into());
    }
    *checked = true;
    Ok(())
}

/// Enforces owner-only writes, monotonic `epoch`, non-deletable descriptors, and scope-envelope
/// consistency on `policy:scope:*` and scoped non-declarative `policy:*` nodes inside
/// `ProtectedWrites`.
///
/// Performs zero reads when `ops` contains no non-declarative `policy:*` node mutation, and leaves
/// unscoped non-declarative `policy:*` nodes untouched when no `policy:scope:default` descriptor
/// exists (preserving existing `ProtectedWrites` behavior).
pub(super) async fn validate_scope_policy_ops_async(
    who: &ScopePolicyCaller<'_>,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    if !ops.iter().any(op_touches_candidate_policy_node) {
        return Ok(());
    }
    let mut staged_descs: BTreeMap<String, ScopeDescriptor> = BTreeMap::new();
    let mut staged_nodes: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut initial_policy_scopes: BTreeMap<String, String> = BTreeMap::new();
    let mut revocation_checked = false;

    for op in ops {
        if !op_touches_candidate_policy_node(op) {
            continue;
        }
        let nid = match op {
            CommitOp::PutNode { id: Some(id), .. } => id.trim(),
            CommitOp::PatchNode { id, .. }
            | CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => id.trim(),
            _ => continue,
        };
        let parsed_scope_node = match parse_scope_policy_node_id(nid) {
            Some(Ok(r)) => Some(r),
            Some(Err(e)) => return Err(e.into()),
            None => None,
        };
        let cur = if let Some(s) = staged_nodes.get(nid) {
            s.clone()
        } else if has_create_if_absent_node_pre(preconditions, nid)
            && matches!(op, CommitOp::PutNode { .. } | CommitOp::PatchNode { .. })
        {
            None
        } else {
            read_active_node_opt_state(state, nid).await?
        };

        let (scope_id, explicit_scoped) = if let Some(r) = parsed_scope_node {
            (r.scope_id().to_string(), true)
        } else {
            let cur_tag = cur
                .as_ref()
                .map(|n| extract_scope_tag(&n.tags))
                .transpose()?
                .flatten();
            let cur_body = cur
                .as_ref()
                .map(|n| extract_body_scope_field(&n.body))
                .transpose()?
                .flatten();
            let mut cur_scope: Option<String> = None;
            merge_scope_signal(&mut cur_scope, cur_tag.clone(), "tag")?;
            merge_scope_signal(&mut cur_scope, cur_body.clone(), "body.scope_id")?;
            let existing_scope = cur_scope
                .clone()
                .or_else(|| initial_policy_scopes.get(nid).cloned());
            let cur_body_scoped = cur_body.as_deref().is_some_and(|s| s != DEFAULT_SCOPE_ID);
            let has_null_scope = |v: &Value| {
                v.as_object()
                    .is_some_and(|m| matches!(m.get(SCOPE_ID_FIELD), Some(Value::Null)))
            };
            let (op_scope, op_has_tag) = match op {
                CommitOp::PutNode { tags, body, .. } => {
                    let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                    let t = extract_scope_tag(&norm)?;
                    if (cur_body_scoped || existing_scope.is_some()) && has_null_scope(body) {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot clear scope_id on policy node '{nid}'"
                        ))
                        .into());
                    }
                    let b = extract_body_scope_field(body)?;
                    let mut merged: Option<String> = None;
                    merge_scope_signal(&mut merged, t.clone(), "tag")?;
                    merge_scope_signal(&mut merged, b.clone(), "body.scope_id")?;
                    if cur_body_scoped && b.is_none() {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot clear scope_id on policy node '{nid}'"
                        ))
                        .into());
                    }
                    if cur.is_none() && merged.is_none() {
                        if let Some(ref ex) = existing_scope {
                            return Err(ScopeError::ScopeEscape(format!(
                                "cannot clear scope_id '{ex}' when re-creating policy node '{nid}'"
                            ))
                            .into());
                        }
                    }
                    (merged, t.is_some())
                }
                CommitOp::PatchNode { patch, .. } => {
                    if (cur_body_scoped || existing_scope.is_some()) && has_null_scope(patch) {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot clear scope_id on policy node '{nid}'"
                        ))
                        .into());
                    }
                    let b = extract_body_scope_field(patch)?;
                    if cur.is_none()
                        && has_create_if_absent_node_pre(preconditions, nid)
                        && b.is_none()
                    {
                        if let Some(ref ex) = existing_scope {
                            return Err(ScopeError::ScopeEscape(format!(
                                "cannot clear scope_id '{ex}' when re-creating policy node '{nid}'"
                            ))
                            .into());
                        }
                    }
                    (b, false)
                }
                CommitOp::AddTags { tags, .. } => {
                    let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                    let t = extract_scope_tag(&norm)?;
                    let has_t = t.is_some();
                    (t, has_t)
                }
                _ => (None, false),
            };
            if let (Some(ref ex), Some(ref os)) = (&existing_scope, &op_scope) {
                if os != ex {
                    return Err(ScopeError::ScopeEscape(format!(
                        "cannot move policy node '{nid}' from scope '{ex}' to '{os}'"
                    ))
                    .into());
                }
            }
            if cur.is_some()
                && cur_scope.is_none()
                && op_scope.as_deref().is_some_and(|s| s != DEFAULT_SCOPE_ID)
                && read_scope_descriptor_async(state, DEFAULT_SCOPE_ID, &staged_descs)
                    .await?
                    .is_some()
            {
                if let Some(ref os) = op_scope {
                    return Err(ScopeError::ScopeEscape(format!(
                        "cannot move policy node '{nid}' from scope '{DEFAULT_SCOPE_ID}' to '{os}'"
                    ))
                    .into());
                }
            }
            let resolved = existing_scope
                .or(op_scope)
                .unwrap_or_else(|| DEFAULT_SCOPE_ID.to_string());
            let explicit = cur_tag.is_some()
                || op_has_tag
                || resolved != DEFAULT_SCOPE_ID
                || initial_policy_scopes.contains_key(nid)
                || who.has_scope_token;
            if explicit {
                initial_policy_scopes
                    .entry(nid.to_string())
                    .or_insert_with(|| resolved.clone());
            }
            (resolved, explicit)
        };

        let desc = read_scope_descriptor_async(state, &scope_id, &staged_descs).await?;
        if !explicit_scoped && desc.is_none() {
            continue;
        }

        if !who.is_store {
            if !who.is_human || who.provenance == Some(CommitProvenance::UntrustedData) {
                return Err(ScopeError::OwnerRequired(format!(
                    "caller '{}' cannot modify owner-protected policy node '{nid}' in scope '{scope_id}'",
                    who.caller
                ))
                .into());
            }
            check_human_not_revoked_async(who.caller, state, &mut revocation_checked).await?;
            let mut ancestor_owner = None;
            if desc.is_none() {
                for parent in parent_scope_prefixes(&scope_id) {
                    if let Some(pd) =
                        read_scope_descriptor_async(state, parent, &staged_descs).await?
                    {
                        ancestor_owner = Some(pd.owner);
                        break;
                    }
                }
            }
            check_scope_owner_match(
                who.caller,
                &scope_id,
                nid,
                desc.as_ref(),
                ancestor_owner.as_deref(),
                who.is_privileged,
            )?;
        }

        match op {
            CommitOp::PutNode { tags, body, .. } => {
                let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                if parsed_scope_node.is_some() {
                    resolve_node_scope_strict(Some(nid), &norm, body)?;
                }
                if matches!(parsed_scope_node, Some(ScopePolicyNodeRef::Descriptor { .. })) {
                    let next_desc = check_descriptor_transition(&scope_id, desc.as_ref(), body)?;
                    staged_descs.insert(scope_id.clone(), next_desc);
                }
                let final_tags = if norm.is_empty() {
                    cur.as_ref().map_or_else(Vec::new, |c| c.tags.clone())
                } else {
                    norm
                };
                staged_nodes.insert(
                    nid.to_string(),
                    Some(Node {
                        id: nid.to_string(),
                        tags: final_tags,
                        owner: cur
                            .as_ref()
                            .map_or_else(|| who.caller.to_string(), |c| c.owner.clone()),
                        body: body.clone(),
                        version: cur.as_ref().map_or(1, |c| c.version + 1),
                        updated_at: 0,
                        deleted: false,
                    }),
                );
            }
            CommitOp::PatchNode { patch, .. } => {
                if cur.is_none() && !has_create_if_absent_node_pre(preconditions, nid) {
                    continue;
                }
                let mut merged = cur.as_ref().map_or_else(|| json!({}), |c| c.body.clone());
                apply_json_merge_patch(&mut merged, patch).map_err(CommitError::Validation)?;
                let cur_tags = cur.as_ref().map_or_else(Vec::new, |c| c.tags.clone());
                if parsed_scope_node.is_some() {
                    resolve_node_scope_strict(Some(nid), &cur_tags, &merged)?;
                }
                if matches!(parsed_scope_node, Some(ScopePolicyNodeRef::Descriptor { .. })) {
                    let next_desc = check_descriptor_transition(&scope_id, desc.as_ref(), &merged)?;
                    staged_descs.insert(scope_id.clone(), next_desc);
                }
                staged_nodes.insert(
                    nid.to_string(),
                    Some(Node {
                        id: nid.to_string(),
                        tags: cur_tags,
                        owner: cur
                            .as_ref()
                            .map_or_else(|| who.caller.to_string(), |c| c.owner.clone()),
                        body: merged,
                        version: cur.as_ref().map_or(1, |c| c.version + 1),
                        updated_at: 0,
                        deleted: false,
                    }),
                );
            }
            CommitOp::DeleteNode { .. } => {
                if matches!(parsed_scope_node, Some(ScopePolicyNodeRef::Descriptor { .. })) {
                    return Err(ScopeError::OwnerRequired(format!(
                        "scope descriptor node '{nid}' cannot be deleted (epoch is monotonic)"
                    ))
                    .into());
                }
                staged_nodes.insert(nid.to_string(), None);
            }
            CommitOp::AddTags { tags, .. } => {
                let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                if let Some(t_scope) = extract_scope_tag(&norm)? {
                    if t_scope != scope_id {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot move policy node '{nid}' from scope '{scope_id}' to '{t_scope}'"
                        ))
                        .into());
                    }
                }
                if let Some(mut c) = cur {
                    let mut set: BTreeSet<String> = c.tags.into_iter().collect();
                    set.extend(norm);
                    c.tags = set.into_iter().collect();
                    staged_nodes.insert(nid.to_string(), Some(c));
                }
            }
            CommitOp::RemoveTags { tags, .. } => {
                let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                if norm.iter().any(|t| t.starts_with(SCOPE_ID_TAG_PREFIX)) {
                    return Err(ScopeError::ScopeEscape(format!(
                        "cannot remove scope_id envelope tag from policy node '{nid}'"
                    ))
                    .into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Scoped commit stamping & enforcement
// ---------------------------------------------------------------------------

fn pick_write_scope(
    token: &ScopeToken,
    explicit: Option<&str>,
    existing: Option<&str>,
) -> Result<String, ScopeError> {
    if let Some(ex) = existing {
        if !token.can_write(ex) {
            return if token.can_read(ex) {
                Err(ScopeError::WriteDenied {
                    scope_id: ex.to_string(),
                })
            } else {
                Err(ScopeError::Unavailable)
            };
        }
        if let Some(req) = explicit {
            if req != ex {
                return Err(ScopeError::ScopeEscape(format!(
                    "cannot move node from scope '{ex}' to '{req}'"
                )));
            }
        }
        return Ok(ex.to_string());
    }
    if let Some(req) = explicit {
        if !token.can_write(req) {
            return Err(ScopeError::WriteDenied {
                scope_id: req.to_string(),
            });
        }
        return Ok(req.to_string());
    }
    match token.write_scopes().len() {
        0 => Err(ScopeError::WriteDenied {
            scope_id: DEFAULT_SCOPE_ID.to_string(),
        }),
        1 => token
            .write_scopes()
            .iter()
            .next()
            .cloned()
            .ok_or(ScopeError::AmbiguousWriteScope),
        _ => Err(ScopeError::AmbiguousWriteScope),
    }
}

struct ScopedCommitState<'a> {
    backend: &'a dyn StoreBackend,
    token: &'a ScopeToken,
    caller: &'a str,
    provenance: Option<CommitProvenance>,
    staged_nodes: BTreeMap<String, Option<Node>>,
    initial_scopes: BTreeMap<String, String>,
    staged_descs: BTreeMap<String, ScopeDescriptor>,
    staged_table_rows: BTreeMap<(String, String), Option<String>>,
    initial_table_scopes: BTreeMap<(String, String), String>,
    pinned_nodes: BTreeSet<String>,
    pinned_table_rows: BTreeSet<(String, String)>,
    extra_pre: Vec<Precondition>,
}

impl<'a> ScopedCommitState<'a> {
    fn pin_node_version(&mut self, id: &str, version: u64) {
        if self.pinned_nodes.insert(id.to_string()) {
            self.extra_pre.push(Precondition::NodeVersion {
                id: id.to_string(),
                expected: version,
            });
        }
    }

    fn pin_table_version(
        &mut self,
        key: &(String, String),
        table: &str,
        pk: &SqlVal,
        version: u64,
    ) {
        if self.pinned_table_rows.insert(key.clone()) {
            self.extra_pre.push(Precondition::TableVersion {
                table: table.to_string(),
                pk: pk.clone(),
                expected: version,
            });
        }
    }

    fn load_node(&mut self, nid: &str) -> Result<(Option<Node>, Option<String>), CommitError> {
        if let Some(staged) = self.staged_nodes.get(nid) {
            return Ok((staged.clone(), self.initial_scopes.get(nid).cloned()));
        }
        let live = read_active_backend_node(self.backend, nid).map_err(CommitError::Backend)?;
        let ver = live.as_ref().map_or(0, |n| n.version);
        self.pin_node_version(nid, ver);
        let prev_scope = if let Some(ref n) = live {
            let s = resolve_node_scope_strict(Some(&n.id), &n.tags, &n.body)
                .map_err(|_| ScopeError::Unavailable)?
                .unwrap_or_else(|| DEFAULT_SCOPE_ID.to_string());
            self.initial_scopes.insert(nid.to_string(), s.clone());
            Some(s)
        } else if let Some(tags) = self.backend.deleted_node_tags(nid) {
            let s = resolve_deleted_node_scope(nid, &tags).map_err(|_| ScopeError::Unavailable)?;
            self.initial_scopes.insert(nid.to_string(), s.clone());
            Some(s)
        } else {
            None
        };
        Ok((live, prev_scope))
    }

    fn check_policy_write(
        &mut self,
        nid: &str,
        scope_id: &str,
        next_body: Option<&Value>,
        is_delete: bool,
    ) -> Result<(), CommitError> {
        if !is_policy_node_id(nid) {
            return Ok(());
        }
        let parsed = match parse_scope_policy_node_id(nid) {
            Some(Ok(r)) => Some(r),
            Some(Err(e)) => return Err(e.into()),
            None => None,
        };
        let prev_desc = check_human_scope_owner_sync(
            self.backend,
            self.caller,
            self.provenance,
            scope_id,
            nid,
            &self.staged_descs,
        )?;
        if matches!(parsed, Some(ScopePolicyNodeRef::Descriptor { .. })) {
            if is_delete {
                return Err(ScopeError::OwnerRequired(format!(
                    "scope descriptor node '{nid}' cannot be deleted (epoch is monotonic)"
                ))
                .into());
            }
            if let Some(body) = next_body {
                let next_desc = check_descriptor_transition(scope_id, prev_desc.as_ref(), body)?;
                self.staged_descs.insert(scope_id.to_string(), next_desc);
            }
        }
        Ok(())
    }

    fn check_preconditions(&mut self, preconditions: &[Precondition]) -> Result<(), CommitError> {
        let read: &StoreReadFn<'_> = &|r| self.backend.read(r);
        let del = |id: &str| self.backend.deleted_node_tags(id);
        let mut memo = HashMap::new();
        for pre in preconditions {
            match pre {
                Precondition::NodeVersion { id, expected } => {
                    let clean = id.trim();
                    let res = lookup_node_scope_with(clean, read, Some(&del), &mut memo)
                        .map_err(CommitError::Backend)?;
                    match res {
                        ResolvedNodeScope::Absent => {
                            if *expected > 0 {
                                return Err(ScopeError::Unavailable.into());
                            }
                        }
                        ResolvedNodeScope::Invalid => return Err(ScopeError::Unavailable.into()),
                        ResolvedNodeScope::Explicit(s) => {
                            if !self.token.can_read(&s) && !self.token.can_write(&s) {
                                return Err(ScopeError::Unavailable.into());
                            }
                        }
                        ResolvedNodeScope::ImplicitDefault => {
                            if !self.token.can_read(DEFAULT_SCOPE_ID)
                                && !self.token.can_write(DEFAULT_SCOPE_ID)
                            {
                                return Err(ScopeError::Unavailable.into());
                            }
                        }
                    }
                }
                Precondition::EdgeExists { src, dst, .. } => {
                    let dst_str = dst.as_str();
                    if !can_read_edge_with(self.token, src, &dst_str, read, Some(&del), &mut memo)
                        .map_err(CommitError::Backend)?
                    {
                        return Err(ScopeError::Unavailable.into());
                    }
                }
                Precondition::TableVersion {
                    table,
                    pk,
                    expected,
                } => {
                    match self.backend.read(StoreRead::TableGet {
                        table: table.clone(),
                        pk: pk.clone(),
                    }) {
                        Ok(StoreReadResult::TableRow(Some(row))) => {
                            if !can_read_table_row_for_scope(self.token, &row) {
                                return Err(ScopeError::Unavailable.into());
                            }
                        }
                        Ok(StoreReadResult::TableRow(None)) => {
                            if *expected > 0 {
                                return Err(ScopeError::Unavailable.into());
                            }
                        }
                        Err(e) if super::engine::is_missing_table_str(&e) => {}
                        Err(e) => return Err(CommitError::Backend(e)),
                        Ok(_) => return Err(ScopeError::Unavailable.into()),
                    }
                }
            }
        }
        Ok(())
    }

    fn check_table_op(
        &mut self,
        table: &str,
        pk: &SqlVal,
        cols: Option<&BTreeMap<String, SqlVal>>,
        is_patch: bool,
    ) -> Result<(), CommitError> {
        let req_scope = match cols.and_then(|m| m.get(SCOPE_ID_FIELD)) {
            Some(SqlVal::Null) if is_patch => {
                return Err(ScopeError::ScopeEscape(format!(
                    "cannot clear scope_id on table '{table}' row"
                ))
                .into());
            }
            Some(val) => Some(resolve_table_scope_val(Some(val))?.to_string()),
            None => None,
        };
        let pk_key = serde_json::to_string(pk)
            .map_err(|e| CommitError::Validation(format!("encode table pk: {e}")))?;
        let key = (table.to_string(), pk_key);
        let (is_live, existing_scope) = if let Some(staged) = self.staged_table_rows.get(&key) {
            (staged.is_some(), self.initial_table_scopes.get(&key).cloned())
        } else {
            match self.backend.read(StoreRead::TableGet {
                table: table.to_string(),
                pk: pk.clone(),
            }) {
                Ok(StoreReadResult::TableRow(Some(row))) => {
                    if let Some(ver) = row.version {
                        self.pin_table_version(&key, table, pk, ver);
                    }
                    let s = resolve_table_scope_val(row.columns.get(SCOPE_ID_FIELD))
                        .map_err(|_| ScopeError::Unavailable)?
                        .to_string();
                    self.initial_table_scopes.insert(key.clone(), s.clone());
                    (true, Some(s))
                }
                Ok(StoreReadResult::TableRow(None)) => {
                    self.pin_table_version(&key, table, pk, 0);
                    (false, None)
                }
                Err(e) if super::engine::is_missing_table_str(&e) => (false, None),
                Err(e) => return Err(CommitError::Backend(e)),
                Ok(_) => return Err(ScopeError::Unavailable.into()),
            }
        };
        let is_put = !is_patch && cols.is_some();
        if !is_put && !is_live {
            return Err(ScopeError::Unavailable.into());
        }
        if is_put && req_scope.is_none() {
            if let Some(ref ex) = existing_scope {
                if ex != DEFAULT_SCOPE_ID {
                    return if self.token.can_write(ex) {
                        Err(ScopeError::ScopeEscape(format!(
                            "cannot omit scope_id when replacing scoped row in table '{table}'"
                        ))
                        .into())
                    } else if self.token.can_read(ex) {
                        Err(ScopeError::WriteDenied {
                            scope_id: ex.clone(),
                        }
                        .into())
                    } else {
                        Err(ScopeError::Unavailable.into())
                    };
                }
            }
        }
        let explicit = req_scope
            .as_deref()
            .or_else(|| (is_put && existing_scope.is_none()).then_some(DEFAULT_SCOPE_ID));
        let target_scope = pick_write_scope(self.token, explicit, existing_scope.as_deref())?;
        if cols.is_some() {
            self.initial_table_scopes
                .entry(key.clone())
                .or_insert_with(|| target_scope.clone());
            self.staged_table_rows.insert(key, Some(target_scope));
        } else {
            self.staged_table_rows.insert(key, None);
        }
        Ok(())
    }

    fn check_edge_op(
        &mut self,
        src: &str,
        dst: &Handle,
        allow_deleted: bool,
    ) -> Result<(), CommitError> {
        let s = src.trim();
        let (src_live, src_prev) = self.load_node(s)?;
        let src_scope = if src_live.is_some() || allow_deleted {
            src_prev.ok_or(ScopeError::Unavailable)?
        } else {
            return Err(ScopeError::Unavailable.into());
        };
        pick_write_scope(self.token, None, Some(&src_scope))?;
        match dst {
            Handle::Role(_) => Ok(()),
            Handle::Node(nid) => {
                let (dst_live, dst_prev) = self.load_node(nid.trim())?;
                let dst_scope = if dst_live.is_some() || allow_deleted {
                    dst_prev.ok_or(ScopeError::Unavailable)?
                } else {
                    return Err(ScopeError::Unavailable.into());
                };
                if self.token.can_read(&dst_scope)
                    || (dst_scope == src_scope && self.token.can_write(&dst_scope))
                {
                    Ok(())
                } else {
                    Err(ScopeError::Unavailable.into())
                }
            }
            Handle::Human(_) | Handle::Agent(_) => {
                let dst_id = dst.as_str();
                let (dst_live, _) = self.load_node(&dst_id)?;
                let explicit = if let Some(ref n) = dst_live {
                    resolve_node_scope_strict(Some(&n.id), &n.tags, &n.body)
                        .map_err(|_| ScopeError::Unavailable)?
                } else if let Some(tags) = self.backend.deleted_node_tags(&dst_id) {
                    extract_scope_tag(&tags).map_err(|_| ScopeError::Unavailable)?
                } else {
                    None
                };
                if let Some(ds) = explicit {
                    if !(self.token.can_read(&ds)
                        || (ds == src_scope && self.token.can_write(&ds)))
                    {
                        return Err(ScopeError::Unavailable.into());
                    }
                }
                Ok(())
            }
        }
    }
}

/// Returns `true` when `op` mutates a global control-plane node or the `store_members` table.
pub(crate) fn op_mutates_global_control_plane(op: &CommitOp) -> bool {
    match op {
        CommitOp::PutNode { id: Some(id), .. }
        | CommitOp::PatchNode { id, .. }
        | CommitOp::DeleteNode { id, .. }
        | CommitOp::AddTags { id, .. }
        | CommitOp::RemoveTags { id, .. } => is_global_control_plane_node_id(id),
        CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } => is_store_members_table_name(table),
        CommitOp::PutNode { id: None, .. }
        | CommitOp::PutEdge { .. }
        | CommitOp::DeleteEdge { .. }
        | CommitOp::EmitEvent { .. } => false,
    }
}

/// Verifies `token` actor/expiry/epochs, checks caller preconditions and anti-escape rules,
/// enforces owner-only writes on `policy:*` nodes, and returns server-stamped `CommitOp`s plus
/// `NodeVersion` CAS preconditions pinning every inspected scope descriptor and node.
pub(crate) fn prepare_scoped_commit(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    caller: &str,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    provenance: Option<CommitProvenance>,
) -> Result<(Vec<CommitOp>, Vec<Precondition>), CommitError> {
    let caller = caller.trim();
    if caller != token.actor() {
        return Err(ScopeError::ActorMismatch {
            token_actor: token.actor().to_string(),
            caller: caller.to_string(),
        }
        .into());
    }
    let epoch_pre = verify_scope_token_live(backend, token)?;
    if ops.iter().any(op_mutates_global_control_plane) {
        return Err(ScopeError::Unavailable.into());
    }
    let mut pinned_nodes = BTreeSet::new();
    for p in &epoch_pre {
        if let Precondition::NodeVersion { id, .. } = p {
            pinned_nodes.insert(id.clone());
        }
    }
    let mut st = ScopedCommitState {
        backend,
        token,
        caller,
        provenance,
        staged_nodes: BTreeMap::new(),
        initial_scopes: BTreeMap::new(),
        staged_descs: BTreeMap::new(),
        staged_table_rows: BTreeMap::new(),
        initial_table_scopes: BTreeMap::new(),
        pinned_nodes,
        pinned_table_rows: BTreeSet::new(),
        extra_pre: epoch_pre,
    };
    st.check_preconditions(preconditions)?;

    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            CommitOp::PutNode {
                id,
                tags,
                owner,
                body,
            } => {
                let clean_id = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                let explicit = resolve_node_scope_strict(clean_id, &norm_tags, body)?;
                let (cur, prev_scope) = match clean_id {
                    Some(nid) => st.load_node(nid)?,
                    None => (None, None),
                };
                let target_scope =
                    pick_write_scope(token, explicit.as_deref(), prev_scope.as_deref())?;
                if let (Some(nid), Some(ref c)) = (clean_id, &cur) {
                    if body
                        .get(SCOPE_ID_FIELD)
                        .and_then(Value::as_str)
                        .is_some_and(is_namespaced_domain_scope_ref)
                        && extract_node_body_scope_field(&c.body, is_policy_node_id(nid))?.is_some()
                    {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot replace canonical scope_id on node '{nid}' with a namespaced identifier"
                        ))
                        .into());
                    }
                }
                if let Some(nid) = clean_id {
                    st.check_policy_write(nid, &target_scope, Some(body), false)?;
                }
                let stag = scope_id_tag(&target_scope)?;
                let (stamped_tags, effective_tags) = match (norm_tags.is_empty(), cur.as_ref()) {
                    (true, Some(c)) if c.tags.iter().any(|t| t == &stag) => {
                        (Vec::new(), c.tags.clone())
                    }
                    (true, Some(c)) => {
                        let mut merged = c.tags.clone();
                        merged.push(stag);
                        merged.sort();
                        merged.dedup();
                        (merged.clone(), merged)
                    }
                    _ => {
                        let mut merged = norm_tags;
                        if !merged.contains(&stag) {
                            merged.push(stag);
                            merged.sort();
                        }
                        (merged.clone(), merged)
                    }
                };
                if let Some(nid) = clean_id {
                    st.initial_scopes
                        .entry(nid.to_string())
                        .or_insert_with(|| target_scope.clone());
                    st.staged_nodes.insert(
                        nid.to_string(),
                        Some(Node {
                            id: nid.to_string(),
                            tags: effective_tags,
                            owner: cur
                                .as_ref()
                                .map_or_else(|| caller.to_string(), |c| c.owner.clone()),
                            body: body.clone(),
                            version: cur.as_ref().map_or(1, |c| c.version + 1),
                            updated_at: 0,
                            deleted: false,
                        }),
                    );
                }
                out.push(CommitOp::PutNode {
                    id: id.clone(),
                    tags: stamped_tags,
                    owner: owner.clone(),
                    body: body.clone(),
                });
            }
            CommitOp::PatchNode { id, patch, actor } => {
                let nid = id.trim();
                let (cur, prev_scope) = st.load_node(nid)?;
                if let Some(ref c) = cur {
                    let cur_scope = prev_scope.as_deref().ok_or(ScopeError::Unavailable)?;
                    pick_write_scope(token, None, Some(cur_scope))?;
                    if patch
                        .as_object()
                        .is_some_and(|m| matches!(m.get(SCOPE_ID_FIELD), Some(Value::Null)))
                    {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot clear scope_id on node '{nid}' via merge patch"
                        ))
                        .into());
                    }
                    if patch
                        .get(SCOPE_ID_FIELD)
                        .and_then(Value::as_str)
                        .is_some_and(is_namespaced_domain_scope_ref)
                        && extract_node_body_scope_field(&c.body, is_policy_node_id(nid))?.is_some()
                    {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot replace canonical scope_id on node '{nid}' with a namespaced identifier"
                        ))
                        .into());
                    }
                    let patch_scope = resolve_node_scope_strict(Some(nid), &[], patch)?;
                    let target_scope =
                        pick_write_scope(token, patch_scope.as_deref(), Some(cur_scope))?;
                    let mut merged = c.body.clone();
                    apply_json_merge_patch(&mut merged, patch).map_err(CommitError::Validation)?;
                    st.check_policy_write(nid, &target_scope, Some(&merged), false)?;
                    let stag = scope_id_tag(&target_scope)?;
                    let mut next_tags = c.tags.clone();
                    if next_tags.iter().any(|t| t == &stag) {
                        out.push(op.clone());
                    } else {
                        next_tags.push(stag);
                        next_tags.sort();
                        next_tags.dedup();
                        out.push(CommitOp::PutNode {
                            id: Some(nid.to_string()),
                            tags: next_tags.clone(),
                            owner: OMITTED_ACTOR.to_string(),
                            body: merged.clone(),
                        });
                    }
                    st.staged_nodes.insert(
                        nid.to_string(),
                        Some(Node {
                            id: nid.to_string(),
                            tags: next_tags,
                            owner: c.owner.clone(),
                            body: merged,
                            version: c.version + 1,
                            updated_at: c.updated_at,
                            deleted: false,
                        }),
                    );
                } else {
                    if !has_create_if_absent_node_pre(preconditions, nid) {
                        return Err(ScopeError::Unavailable.into());
                    }
                    if patch
                        .as_object()
                        .is_some_and(|m| matches!(m.get(SCOPE_ID_FIELD), Some(Value::Null)))
                    {
                        return Err(ScopeError::ScopeEscape(format!(
                            "cannot clear scope_id on node '{nid}' via merge patch"
                        ))
                        .into());
                    }
                    let patch_scope = resolve_node_scope_strict(Some(nid), &[], patch)?;
                    let target_scope =
                        pick_write_scope(token, patch_scope.as_deref(), prev_scope.as_deref())?;
                    let mut merged = json!({});
                    apply_json_merge_patch(&mut merged, patch).map_err(CommitError::Validation)?;
                    st.check_policy_write(nid, &target_scope, Some(&merged), false)?;
                    let stag = scope_id_tag(&target_scope)?;
                    let tags = vec![stag];
                    st.initial_scopes
                        .entry(nid.to_string())
                        .or_insert_with(|| target_scope.clone());
                    st.staged_nodes.insert(
                        nid.to_string(),
                        Some(Node {
                            id: nid.to_string(),
                            tags: tags.clone(),
                            owner: caller.to_string(),
                            body: merged.clone(),
                            version: 1,
                            updated_at: 0,
                            deleted: false,
                        }),
                    );
                    out.push(CommitOp::PutNode {
                        id: Some(nid.to_string()),
                        tags,
                        owner: actor.clone(),
                        body: merged,
                    });
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                let (cur, prev_scope) = st.load_node(nid)?;
                if cur.is_none() {
                    return Err(ScopeError::Unavailable.into());
                }
                let cur_scope = prev_scope.ok_or(ScopeError::Unavailable)?;
                pick_write_scope(token, None, Some(&cur_scope))?;
                st.check_policy_write(nid, &cur_scope, None, true)?;
                st.initial_scopes.entry(nid.to_string()).or_insert(cur_scope);
                st.staged_nodes.insert(nid.to_string(), None);
                out.push(op.clone());
            }
            CommitOp::AddTags { id, tags, .. } => {
                let nid = id.trim();
                let (cur, prev_scope) = st.load_node(nid)?;
                let mut node = cur.ok_or(ScopeError::Unavailable)?;
                let cur_scope = prev_scope.ok_or(ScopeError::Unavailable)?;
                pick_write_scope(token, None, Some(&cur_scope))?;
                let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                let req_scope = extract_scope_tag(&norm_tags)?;
                pick_write_scope(token, req_scope.as_deref(), Some(&cur_scope))?;
                st.check_policy_write(nid, &cur_scope, None, false)?;
                let mut set: BTreeSet<String> = node.tags.into_iter().collect();
                set.extend(norm_tags);
                node.tags = set.into_iter().collect();
                node.version += 1;
                st.staged_nodes.insert(nid.to_string(), Some(node));
                out.push(op.clone());
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let nid = id.trim();
                let (cur, prev_scope) = st.load_node(nid)?;
                let mut node = cur.ok_or(ScopeError::Unavailable)?;
                let cur_scope = prev_scope.ok_or(ScopeError::Unavailable)?;
                pick_write_scope(token, None, Some(&cur_scope))?;
                let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                if norm_tags.iter().any(|t| t.starts_with(SCOPE_ID_TAG_PREFIX)) {
                    return Err(ScopeError::ScopeEscape(format!(
                        "cannot remove scope_id envelope tag from node '{nid}'"
                    ))
                    .into());
                }
                st.check_policy_write(nid, &cur_scope, None, false)?;
                node.tags.retain(|t| !norm_tags.contains(t));
                node.version += 1;
                st.staged_nodes.insert(nid.to_string(), Some(node));
                out.push(op.clone());
            }
            CommitOp::PutEdge { src, dst, .. } => {
                st.check_edge_op(src, dst, false)?;
                out.push(op.clone());
            }
            CommitOp::DeleteEdge { src, dst, .. } => {
                st.check_edge_op(src, dst, true)?;
                out.push(op.clone());
            }
            CommitOp::EmitEvent {
                kind,
                actor,
                target,
                payload,
            } => {
                let mut pl = payload.clone();
                if !pl.is_object() {
                    return Err(CommitError::Validation(
                        "scoped EmitEvent payload must be a JSON object".into(),
                    ));
                }
                let mut explicit: Option<String> = None;
                merge_scope_signal(&mut explicit, extract_body_scope_field(&pl)?, "payload.scope_id")?;
                merge_scope_signal(
                    &mut explicit,
                    extract_scope_tag_from_json(pl.get("tags"))?,
                    "payload.tags",
                )?;
                let bare_tgt = bare_node_id(target);
                if let Some(body) = pl.get("body") {
                    let strict_body = is_policy_node_id(bare_tgt)
                        || pl
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| is_policy_node_id(bare_node_id(id)));
                    merge_scope_signal(
                        &mut explicit,
                        extract_node_body_scope_field(body, strict_body)?,
                        "payload.body.scope_id",
                    )?;
                }
                if let Some(parsed) = parse_scope_policy_node_id(bare_tgt) {
                    merge_scope_signal(
                        &mut explicit,
                        Some(parsed?.scope_id().to_string()),
                        "event target",
                    )?;
                }
                let target_scope = pick_write_scope(token, explicit.as_deref(), None)?;
                if !bare_tgt.is_empty() && validate_id("node id", bare_tgt).is_ok() {
                    let (tgt_live, tgt_prev) = st.load_node(bare_tgt)?;
                    let skip_unscoped_actor = is_actor_principal(bare_tgt)
                        && tgt_live.as_ref().is_none_or(|n| {
                            resolve_node_scope_strict(Some(&n.id), &n.tags, &n.body)
                                .is_ok_and(|s| s.is_none())
                        })
                        && (tgt_live.is_some()
                            || backend.deleted_node_tags(bare_tgt).is_none_or(|ts| {
                                extract_scope_tag(&ts).is_ok_and(|s| s.is_none())
                            }));
                    if !skip_unscoped_actor {
                        if let Some(ts) = tgt_prev {
                            if ts != target_scope {
                                return if token.can_read(&ts) {
                                    Err(ScopeError::WriteDenied { scope_id: ts }.into())
                                } else {
                                    Err(ScopeError::Unavailable.into())
                                };
                            }
                        }
                    }
                }
                if let Some(obj) = pl.as_object_mut() {
                    obj.insert(SCOPE_ID_FIELD.to_string(), Value::String(target_scope));
                }
                out.push(CommitOp::EmitEvent {
                    kind: kind.clone(),
                    actor: actor.clone(),
                    target: target.clone(),
                    payload: pl,
                });
            }
            CommitOp::TablePut {
                table, pk, values, ..
            } => {
                st.check_table_op(table, pk, Some(values), false)?;
                out.push(op.clone());
            }
            CommitOp::TablePatch {
                table, pk, fields, ..
            } => {
                st.check_table_op(table, pk, Some(fields), true)?;
                out.push(op.clone());
            }
            CommitOp::TableDelete { table, pk, .. } => {
                st.check_table_op(table, pk, None, false)?;
                out.push(op.clone());
            }
        }
    }
    Ok((out, st.extra_pre))
}

// ---------------------------------------------------------------------------
// Scoped read/query filtering & live-revoked subscription relay
// ---------------------------------------------------------------------------

const TABLE_QUERY_DEFAULT_LIMIT: usize = 500;
const TABLE_QUERY_MAX_LIMIT: usize = 5000;
const SCOPED_SUB_MAX_SLEEP_MS: i64 = 86_400_000;

fn push_scope_id_in_filter(query: &mut TableQuery, token: &ScopeToken) {
    query.filters.push(Filter::is_in(
        SCOPE_ID_FIELD,
        token.read_scopes().iter().cloned().map(SqlVal::Text),
    ));
}

/// Rewrites `query` for a table whose `scope_id` column type is known from its schema/spec,
/// pushing down `FilterOp::In(read_scopes)` before applying the clamped backend limit.
/// Returns `None` when no row can possibly be visible to `token`.
fn prepare_scoped_table_query(
    token: &ScopeToken,
    query: &mut TableQuery,
    scope_col_ty: Option<ColType>,
) -> Option<usize> {
    if token.read_scopes().is_empty() {
        return None;
    }
    let want = query
        .limit
        .unwrap_or(TABLE_QUERY_DEFAULT_LIMIT)
        .clamp(1, TABLE_QUERY_MAX_LIMIT);
    match scope_col_ty {
        Some(ColType::Text) => {
            if token.can_read(DEFAULT_SCOPE_ID) {
                // Colon-namespaced domain `scope_id` values map to `DEFAULT_SCOPE_ID` and
                // would be excluded by `FilterOp::In(read_scopes)`; fetch up to the backend
                // cap and let `filter_scoped_table_result` retain visible rows.
                query.limit = Some(TABLE_QUERY_MAX_LIMIT);
            } else {
                push_scope_id_in_filter(query, token);
                query.limit = Some(want);
            }
            Some(want)
        }
        Some(_) => None,
        None => {
            if !token.can_read(DEFAULT_SCOPE_ID) {
                return None;
            }
            query.limit = Some(want);
            Some(want)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeCol {
    Text,
    Absent,
    NonText,
}

fn is_auth_probe_err(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("permission denied")
        || low.contains("e_permission_denied")
        || low.contains("e_unauthorized")
}

fn is_non_text_scope_col_err(err: &str) -> bool {
    [
        ColType::Int,
        ColType::Real,
        ColType::Bool,
        ColType::Blob,
        ColType::Json,
    ]
    .into_iter()
    .any(|ty| {
        SqlVal::Text(String::new())
            .coerce_for_col(ty, false, SCOPE_ID_FIELD)
            .err()
            .is_some_and(|expected| err == expected)
    })
}

fn probe_stored_scope_col(
    backend: &dyn StoreBackend,
    table: &str,
) -> Result<Option<ScopeCol>, String> {
    // Empty `In` runs first so SQL backends short-circuit to zero rows, while `Eq("")`
    // forces `TableQuery::validate_against` to type-check `scope_id` against `ColType::Text`.
    let query = TableQuery::new()
        .filter(Filter::is_in(SCOPE_ID_FIELD, Vec::<SqlVal>::new()))
        .filter(Filter::eq(SCOPE_ID_FIELD, SqlVal::Text(String::new())))
        .limit(1);
    match backend.read(StoreRead::TableQuery {
        table: table.to_string(),
        query,
    }) {
        Ok(StoreReadResult::TableRows(rows)) if rows.is_empty() => Ok(Some(ScopeCol::Text)),
        Ok(StoreReadResult::TableRows(rows)) => Err(format!(
            "unexpected non-empty TableQuery probe result ({} rows)",
            rows.len()
        )),
        Ok(_) => Err("unexpected TableQuery probe result variant".into()),
        Err(err) => {
            if is_auth_probe_err(&err) {
                return Err(err);
            }
            if super::engine::is_missing_table_str(&err) {
                return Ok(None);
            }
            let unknown_col =
                format!("filter references unknown column '{SCOPE_ID_FIELD}' on '{table}'");
            if err == unknown_col {
                return Ok(Some(ScopeCol::Absent));
            }
            if is_non_text_scope_col_err(&err) {
                return Ok(Some(ScopeCol::NonText));
            }
            Err(err)
        }
    }
}

fn empty_table_read_result(is_query: bool) -> StoreReadResult {
    if is_query {
        StoreReadResult::TableRows(Vec::new())
    } else {
        StoreReadResult::TableRow(None)
    }
}

fn strip_scope_id_col(res: &mut StoreReadResult) {
    match res {
        StoreReadResult::TableRow(Some(row)) => {
            row.columns.remove(SCOPE_ID_FIELD);
        }
        StoreReadResult::TableRows(rows) => {
            for row in rows {
                row.columns.remove(SCOPE_ID_FIELD);
            }
        }
        _ => {}
    }
}

/// Executes a non-DDL `try_read_table_spec` under `token`, validating the caller's spec and
/// request up front and probing the stored `scope_id` column so callers cannot bypass scope
/// isolation by omitting or retyping `scope_id`.
pub(crate) fn execute_scoped_try_read_table_spec(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    spec: &TableSpec,
    mut req: StoreRead,
) -> Result<Option<StoreReadResult>, String> {
    verify_scope_token_live(backend, token).map_err(|e| e.to_string())?;
    spec.validate()?;
    let is_query = match &req {
        StoreRead::TableGet { table, pk } => {
            if table != &spec.name {
                return Err(format!(
                    "table mismatch: expected '{}', got '{table}'",
                    spec.name
                ));
            }
            spec.validate_pk(pk.clone())?;
            false
        }
        StoreRead::TableQuery { table, query } => {
            if table != &spec.name {
                return Err(format!(
                    "table mismatch: expected '{}', got '{table}'",
                    spec.name
                ));
            }
            query.validate_against(spec)?;
            true
        }
        _ => return Err("try_read_table only supports TableGet and TableQuery".into()),
    };

    if token.read_scopes().is_empty() {
        return Ok(Some(empty_table_read_result(is_query)));
    }
    let spec_omits_scope = match spec.find_col(SCOPE_ID_FIELD).map(|c| c.ty) {
        None if token.can_read(DEFAULT_SCOPE_ID) => true,
        Some(ColType::Text) => false,
        None | Some(_) => return Ok(Some(empty_table_read_result(is_query))),
    };

    let Some(stored_scope_col) = probe_stored_scope_col(backend, &spec.name)? else {
        return Ok(None);
    };
    let (read_spec, scope_col_ty, strip_scope) = match (stored_scope_col, spec_omits_scope) {
        (ScopeCol::Text, true) => {
            let mut augmented = spec.clone();
            augmented
                .columns
                .push(ColSpec::nullable(SCOPE_ID_FIELD, ColType::Text));
            (Cow::Owned(augmented), Some(ColType::Text), true)
        }
        (ScopeCol::Text, false) => (Cow::Borrowed(spec), Some(ColType::Text), false),
        (ScopeCol::Absent, true) => (Cow::Borrowed(spec), None, false),
        (ScopeCol::Absent, false) | (ScopeCol::NonText, _) => {
            return Ok(Some(empty_table_read_result(is_query)));
        }
    };

    let limit = match &mut req {
        StoreRead::TableQuery { query, .. } => {
            let Some(want) = prepare_scoped_table_query(token, query, scope_col_ty) else {
                return Ok(Some(StoreReadResult::TableRows(Vec::new())));
            };
            Some(want)
        }
        _ => None,
    };
    match backend.try_read_table_spec(read_spec.as_ref(), req)? {
        None => Ok(None),
        Some(res @ (StoreReadResult::TableRow(_) | StoreReadResult::TableRows(_))) => {
            let mut filtered = filter_scoped_table_result(token, res, limit);
            if strip_scope {
                strip_scope_id_col(&mut filtered);
            }
            Ok(Some(filtered))
        }
        Some(_) => Err("unexpected try_read_table result variant".into()),
    }
}

fn execute_scoped_table_query(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    table: String,
    mut query: TableQuery,
) -> Result<StoreReadResult, String> {
    if token.read_scopes().is_empty() {
        return Ok(StoreReadResult::TableRows(Vec::new()));
    }
    let want = query
        .limit
        .unwrap_or(TABLE_QUERY_DEFAULT_LIMIT)
        .clamp(1, TABLE_QUERY_MAX_LIMIT);
    let mut probe = query.clone();
    probe.limit = Some(TABLE_QUERY_MAX_LIMIT);
    let res = backend.read(StoreRead::TableQuery {
        table: table.clone(),
        query: probe,
    })?;
    let StoreReadResult::TableRows(raw) = res else {
        return Ok(filter_scoped_table_result(token, res, Some(want)));
    };
    let hit_cap = raw.len() == TABLE_QUERY_MAX_LIMIT;
    let has_scope_col = raw
        .first()
        .is_some_and(|r| r.columns.contains_key(SCOPE_ID_FIELD));
    if hit_cap && has_scope_col {
        let mut visible: Vec<RowData> = raw
            .iter()
            .filter(|r| can_read_table_row_for_scope(token, r))
            .take(want)
            .cloned()
            .collect();
        if visible.len() >= want {
            visible.truncate(want);
            return Ok(StoreReadResult::TableRows(visible));
        }
        let sample = raw
            .iter()
            .find_map(|r| r.columns.get(SCOPE_ID_FIELD).filter(|v| !v.is_null()));
        let is_text_col = match sample {
            Some(SqlVal::Text(_)) => true,
            Some(_) => return Ok(StoreReadResult::TableRows(Vec::new())),
            None => {
                let mut nn = query.clone();
                nn.filters.push(Filter::is_not_null(SCOPE_ID_FIELD));
                nn.limit = Some(1);
                match backend.read(StoreRead::TableQuery {
                    table: table.clone(),
                    query: nn,
                })? {
                    StoreReadResult::TableRows(rows) => rows.first().is_some_and(|r| {
                        matches!(r.columns.get(SCOPE_ID_FIELD), Some(SqlVal::Text(_)))
                    }),
                    _ => false,
                }
            }
        };
        if !is_text_col {
            return Ok(StoreReadResult::TableRows(Vec::new()));
        }
        push_scope_id_in_filter(&mut query, token);
        query.limit = Some(want);
        let filtered = backend.read(StoreRead::TableQuery { table, query })?;
        if token.can_read(DEFAULT_SCOPE_ID) && !visible.is_empty() {
            if let StoreReadResult::TableRows(rows) = filtered {
                for row in rows {
                    if visible.len() >= want {
                        break;
                    }
                    if can_read_table_row_for_scope(token, &row) && !visible.contains(&row) {
                        visible.push(row);
                    }
                }
                return Ok(StoreReadResult::TableRows(visible));
            }
        }
        return Ok(filter_scoped_table_result(token, filtered, Some(want)));
    }
    Ok(filter_scoped_table_result(
        token,
        StoreReadResult::TableRows(raw),
        Some(want),
    ))
}

fn filter_scoped_table_result(
    token: &ScopeToken,
    res: StoreReadResult,
    limit: Option<usize>,
) -> StoreReadResult {
    match res {
        StoreReadResult::TableRow(row) => {
            StoreReadResult::TableRow(row.filter(|r| can_read_table_row_for_scope(token, r)))
        }
        StoreReadResult::TableRows(mut rows) => {
            rows.retain(|r| can_read_table_row_for_scope(token, r));
            if let Some(lim) = limit {
                rows.truncate(lim);
            }
            StoreReadResult::TableRows(rows)
        }
        other => other,
    }
}

pub(crate) fn execute_scoped_active_nodes_page(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    after_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Node>, String> {
    verify_scope_token_live(backend, token).map_err(|e| e.to_string())?;
    let cap = limit.clamp(1, 5000);
    let mut cursor = after_id.map(str::to_string);
    let mut out = Vec::new();
    loop {
        let page = backend.active_nodes_page(cursor.as_deref(), SCOPED_NODE_PAGE_SIZE)?;
        if page.is_empty() {
            break;
        }
        let done = page.len() < SCOPED_NODE_PAGE_SIZE;
        cursor = page.last().map(|n| n.id.clone());
        for node in page {
            if !node.deleted && can_read_node_for_scope(token, &node) {
                out.push(node);
                if out.len() >= cap {
                    return Ok(out);
                }
            }
        }
        if done {
            break;
        }
    }
    Ok(out)
}

fn read_scoped_events_since(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    since_seq: u64,
    limit: Option<usize>,
    memo: &mut HashMap<String, ResolvedNodeScope>,
) -> Result<Vec<StoreEvent>, String> {
    let want = limit.unwrap_or(500).clamp(1, 5000);
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let del = |id: &str| backend.deleted_node_tags(id);
    let mut cur = since_seq;
    let mut out = Vec::new();
    loop {
        let batch = (want - out.len()).clamp(SCOPED_EVENT_BATCH_SIZE, 5000);
        let raw = match backend.read(StoreRead::EventsSince {
            since_seq: cur,
            limit: Some(batch),
        })? {
            StoreReadResult::Events(evs) => evs,
            other => return Err(format!("unexpected EventsSince result: {other:?}")),
        };
        let Some(last_seq) = raw.last().map(|e| e.seq) else {
            break;
        };
        let done = raw.len() < batch || last_seq <= cur;
        for ev in raw {
            if can_read_event_with(token, &ev, read, Some(&del), memo)? {
                out.push(ev);
                if out.len() >= want {
                    return Ok(out);
                }
            }
        }
        if done {
            break;
        }
        cur = last_seq;
    }
    Ok(out)
}

fn read_scoped_events_query(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    query: &EventQuery,
    memo: &mut HashMap<String, ResolvedNodeScope>,
) -> Result<Vec<StoreEvent>, String> {
    query.validate()?;
    if query.is_empty_range() {
        return Ok(Vec::new());
    }
    let want = query.clamped_limit();
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let del = |id: &str| backend.deleted_node_tags(id);
    let mut cur_since = query.since_seq;
    let mut cur_max = query.max_seq;
    let mut out = Vec::new();
    loop {
        let batch = (want - out.len()).clamp(SCOPED_EVENT_BATCH_SIZE, 5000);
        let mut raw_q = query.clone();
        raw_q.since_seq = cur_since;
        raw_q.max_seq = cur_max;
        // Fetch unprojected payloads so scope checks see inline `body.scope_id` before projection.
        raw_q.omit_payload_body = false;
        raw_q.limit = Some(batch);
        let raw = match backend.read(StoreRead::EventsQuery { query: raw_q })? {
            StoreReadResult::Events(evs) => evs,
            other => return Err(format!("unexpected EventsQuery result: {other:?}")),
        };
        let Some(last_seq) = raw.last().map(|e| e.seq) else {
            break;
        };
        let full = raw.len() >= batch;
        for mut ev in raw {
            if can_read_event_with(token, &ev, read, Some(&del), memo)? {
                query.project(&mut ev);
                out.push(ev);
                if out.len() >= want {
                    return Ok(out);
                }
            }
        }
        if !full {
            break;
        }
        if query.descending {
            let Some(next_max) = last_seq.checked_sub(1) else {
                break;
            };
            if next_max <= cur_since || cur_max.is_some_and(|prev| next_max >= prev) {
                break;
            }
            cur_max = Some(next_max);
        } else {
            if last_seq <= cur_since || cur_max.is_some_and(|hi| last_seq >= hi) {
                break;
            }
            cur_since = last_seq;
        }
    }
    Ok(out)
}

fn execute_scoped_read_inner(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    req: StoreRead,
    memo: &mut HashMap<String, ResolvedNodeScope>,
) -> Result<StoreReadResult, String> {
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let del = |id: &str| backend.deleted_node_tags(id);
    match req {
        StoreRead::Node { id } => match backend.read(StoreRead::Node { id })? {
            StoreReadResult::Node(n) => {
                Ok(StoreReadResult::Node(n.filter(|nd| can_read_node_for_scope(token, nd))))
            }
            other => Err(format!("unexpected Node result: {other:?}")),
        },
        StoreRead::Nodes {
            owner,
            tags,
            any_tags,
            exclude_tags,
            order_by,
            limit,
        } => {
            let want = limit.unwrap_or(100).clamp(1, SCOPED_NODE_PAGE_SIZE);
            let raw = match backend.read(StoreRead::Nodes {
                owner: owner.clone(),
                tags: tags.clone(),
                any_tags: any_tags.clone(),
                exclude_tags: exclude_tags.clone(),
                order_by,
                limit: Some(SCOPED_NODE_PAGE_SIZE),
            })? {
                StoreReadResult::Nodes(ns) => ns,
                other => return Err(format!("unexpected Nodes result: {other:?}")),
            };
            if raw.len() < SCOPED_NODE_PAGE_SIZE {
                let mut visible: Vec<Node> = raw
                    .into_iter()
                    .filter(|n| can_read_node_for_scope(token, n))
                    .collect();
                visible.truncate(want);
                return Ok(StoreReadResult::Nodes(visible));
            }
            let owner_f = opt_trimmed_str(owner.as_deref());
            let req_tags = normalize_filter_tags(&tags)?;
            let any_f = normalize_filter_tags(&any_tags)?;
            let excl_f = normalize_filter_tags(&exclude_tags)?;
            let mut cursor: Option<String> = None;
            let mut visible = Vec::new();
            loop {
                let page = backend.active_nodes_page(cursor.as_deref(), SCOPED_NODE_PAGE_SIZE)?;
                if page.is_empty() {
                    break;
                }
                let done = page.len() < SCOPED_NODE_PAGE_SIZE;
                cursor = page.last().map(|n| n.id.clone());
                for n in page {
                    if !n.deleted
                        && owner_f.is_none_or(|o| n.owner == o)
                        && tags_match_query(&n.tags, &req_tags, &any_f, &excl_f)
                        && can_read_node_for_scope(token, &n)
                    {
                        visible.push(n);
                    }
                }
                if done {
                    break;
                }
            }
            let ord = order_by.unwrap_or_default();
            visible.sort_by(|a, b| ord.cmp_nodes(a, b));
            visible.truncate(want);
            Ok(StoreReadResult::Nodes(visible))
        }
        StoreRead::TagCounts { prefix } => {
            let pfx = opt_trimmed_str(prefix.as_deref()).map(str::to_ascii_lowercase);
            let mut counts: BTreeMap<String, (usize, i64)> = BTreeMap::new();
            let mut cursor: Option<String> = None;
            loop {
                let page = backend.active_nodes_page(cursor.as_deref(), SCOPED_NODE_PAGE_SIZE)?;
                if page.is_empty() {
                    break;
                }
                let done = page.len() < SCOPED_NODE_PAGE_SIZE;
                cursor = page.last().map(|n| n.id.clone());
                for n in page {
                    if n.deleted || !can_read_node_for_scope(token, &n) {
                        continue;
                    }
                    if pfx
                        .as_deref()
                        .is_some_and(|p| !n.tags.iter().any(|t| t.starts_with(p)))
                    {
                        continue;
                    }
                    let entries = match backend.read(StoreRead::NodeTagEntries {
                        id: Some(n.id),
                        tag: None,
                        before_ts: None,
                        before_id: None,
                        limit: Some(5000),
                    })? {
                        StoreReadResult::NodeTagEntries(es) => es,
                        other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
                    };
                    for e in entries {
                        if pfx.as_deref().is_some_and(|p| !e.tag.starts_with(p)) {
                            continue;
                        }
                        let slot = counts.entry(e.tag).or_insert((0, e.created_at));
                        slot.0 += 1;
                        if e.created_at < slot.1 {
                            slot.1 = e.created_at;
                        }
                    }
                }
                if done {
                    break;
                }
            }
            let mut out: Vec<TagCount> = counts
                .into_iter()
                .map(|(tag, (count, created_at))| TagCount {
                    tag,
                    count,
                    created_at,
                })
                .collect();
            out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.tag.cmp(&b.tag)));
            Ok(StoreReadResult::TagCounts(out))
        }
        StoreRead::NodeTagEntries {
            id,
            tag,
            before_ts,
            before_id,
            limit,
        } => {
            let want = limit.unwrap_or(200).clamp(1, 5000);
            if let Some(nid) = opt_trimmed_str(id.as_deref()) {
                let res = lookup_node_scope_with(nid, read, Some(&del), memo)?;
                if !res.effective_or_default().is_some_and(|s| token.can_read(s)) {
                    return Ok(StoreReadResult::NodeTagEntries(Vec::new()));
                }
                return backend.read(StoreRead::NodeTagEntries {
                    id,
                    tag,
                    before_ts,
                    before_id,
                    limit: Some(want),
                });
            }
            let mut cur_ts = before_ts;
            let mut cur_id = before_id;
            let mut out: Vec<NodeTagEntry> = Vec::new();
            loop {
                let min_batch = if tag.is_some() {
                    SCOPED_TAG_ENTRY_BATCH_SIZE
                } else {
                    5000
                };
                let batch = (want - out.len()).clamp(min_batch, 5000);
                let raw = match backend.read(StoreRead::NodeTagEntries {
                    id: None,
                    tag: tag.clone(),
                    before_ts: cur_ts,
                    before_id: cur_id.clone(),
                    limit: Some(batch),
                })? {
                    StoreReadResult::NodeTagEntries(es) => es,
                    other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
                };
                let Some(last) = raw.last().map(|e| (e.created_at, e.node_id.clone())) else {
                    break;
                };
                let done = raw.len() < batch
                    || (cur_ts == Some(last.0) && cur_id.as_deref() == Some(last.1.as_str()));
                for e in raw {
                    let res = lookup_node_scope_with(&e.node_id, read, Some(&del), memo)?;
                    if res.effective_or_default().is_some_and(|s| token.can_read(s)) {
                        out.push(e);
                        if out.len() >= want {
                            return Ok(StoreReadResult::NodeTagEntries(out));
                        }
                    }
                }
                if done {
                    break;
                }
                cur_ts = Some(last.0);
                cur_id = Some(last.1);
            }
            Ok(StoreReadResult::NodeTagEntries(out))
        }
        StoreRead::Edges { src, dst, kind } => {
            let raw = match backend.read(StoreRead::Edges { src, dst, kind })? {
                StoreReadResult::Edges(es) => es,
                other => return Err(format!("unexpected Edges result: {other:?}")),
            };
            let mut out = Vec::new();
            for e in raw {
                if can_read_edge_with(token, &e.src, &e.dst, read, Some(&del), memo)? {
                    out.push(e);
                }
            }
            Ok(StoreReadResult::Edges(out))
        }
        StoreRead::EventsSince { since_seq, limit } => Ok(StoreReadResult::Events(
            read_scoped_events_since(backend, token, since_seq, limit, memo)?,
        )),
        StoreRead::EventsQuery { query } => Ok(StoreReadResult::Events(
            read_scoped_events_query(backend, token, &query, memo)?,
        )),
        StoreRead::HeadSeq | StoreRead::AfterCursor | StoreRead::SyncMeta => backend.read(req),
        StoreRead::Snapshot { reads } => {
            validate_snapshot_reads(&reads)?;
            let meta = match backend.read(StoreRead::SyncMeta)? {
                StoreReadResult::SyncMeta(m) => m,
                other => return Err(format!("unexpected SyncMeta result: {other:?}")),
            };
            let mut results = Vec::with_capacity(reads.len());
            for sub in reads {
                results.push(execute_scoped_read_inner(backend, token, sub, memo)?);
            }
            Ok(StoreReadResult::Snapshot(StoreSnapshot {
                store_uid: meta.store_uid,
                schema_version: meta.schema_version,
                seq: meta.head_seq,
                events_floor_seq: meta.events_floor_seq,
                results,
            }))
        }
        StoreRead::TableGet { table, pk } => {
            let res = backend.read(StoreRead::TableGet { table, pk })?;
            Ok(filter_scoped_table_result(token, res, None))
        }
        StoreRead::TableQuery { table, query } => {
            execute_scoped_table_query(backend, token, table, query)
        }
    }
}

/// Executes a [`StoreRead`] under `token`, failing closed on expired or epoch-revoked tokens and
/// hiding all out-of-scope nodes, edges, events, tags, and table rows without existence oracles.
pub(crate) fn execute_scoped_read(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    req: StoreRead,
) -> Result<StoreReadResult, String> {
    verify_scope_token_live(backend, token).map_err(|e| e.to_string())?;
    let mut memo = HashMap::new();
    execute_scoped_read_inner(backend, token, req, &mut memo)
}

pub(crate) fn closed_subscription() -> StoreSubscription {
    let (_tx, rx) = tokio::sync::mpsc::channel(1);
    StoreSubscription::from_receiver(rx)
}

fn collect_scoped_notification(
    backend: &dyn StoreBackend,
    token: &ScopeToken,
    cursor: &mut u64,
    target_head: u64,
    handles: Option<&[Handle]>,
    filter: Option<&WatchFilter>,
) -> Result<Option<StoreNotification>, ()> {
    if verify_scope_token_live(backend, token).is_err() {
        return Err(());
    }
    if target_head <= *cursor {
        return Ok(None);
    }
    let read: &StoreReadFn<'_> = &|r| backend.read(r);
    let del = |id: &str| backend.deleted_node_tags(id);
    let isolated = backend.isolated_edge_kinds();
    let mut memo = HashMap::new();
    let mut touched = BTreeSet::new();
    let mut any_wild = false;
    let mut last_visible_seq: Option<u64> = None;

    while *cursor < target_head {
        let mut events = match backend.read(StoreRead::EventsSince {
            since_seq: *cursor,
            limit: Some(SCOPED_EVENT_BATCH_SIZE),
        }) {
            Ok(StoreReadResult::Events(evs)) => evs,
            _ => return Err(()),
        };
        events.retain(|e| e.seq <= target_head);
        let Some(last_seq) = events.last().map(|e| e.seq) else {
            *cursor = target_head;
            break;
        };
        if last_seq <= *cursor {
            *cursor = target_head;
            break;
        }
        for ev in &events {
            let visible = can_read_event_with(token, ev, read, Some(&del), &mut memo)
                .map_err(|_| ())?;
            if !visible {
                continue;
            }
            if let Some(f) = filter {
                if !f.matches_event_with_context(ev, &[], &isolated) {
                    continue;
                }
            }
            last_visible_seq = Some(ev.seq);
            collect_event_handles_isolated(ev, &isolated, &mut touched, &mut any_wild);
        }
        *cursor = last_seq;
    }

    // Re-check epoch/expiry right before releasing any notification to close mid-scan races.
    if verify_scope_token_live(backend, token).is_err() {
        return Err(());
    }
    let Some(vis_seq) = last_visible_seq else {
        return Ok(None);
    };
    let (all, matched_handles) = match handles {
        None => (true, touched.into_iter().collect()),
        Some(hs) if any_wild => (false, hs.to_vec()),
        Some(hs) => (
            false,
            hs.iter().filter(|h| touched.contains(h)).cloned().collect(),
        ),
    };
    if all || !matched_handles.is_empty() {
        Ok(Some(StoreNotification {
            head_seq: vis_seq,
            matched_handles,
        }))
    } else {
        Ok(None)
    }
}

/// Opens a scope-filtered [`StoreSubscription`] that drops all out-of-scope notifications and
/// closes the channel immediately when any bound scope's `epoch` advances or when `token` expires
/// (via a wall-clock sleep arm bounded by `expires_at_ms - now_ms`, plus re-checking `now_ms` on
/// every wake so custom non-wall-clock [`ClockFn`]s never release post-expiry events).
pub(crate) fn spawn_scoped_subscription(
    backend: &Arc<dyn StoreBackend>,
    token: &ScopeToken,
    handles: Option<&[Handle]>,
    filter: Option<WatchFilter>,
    runtime: Option<&tokio::runtime::Handle>,
) -> Result<StoreSubscription, String> {
    verify_scope_token_live(backend.as_ref(), token).map_err(|e| e.to_string())?;
    let rt = match runtime {
        Some(h) => h.clone(),
        None => tokio::runtime::Handle::try_current().map_err(|_| {
            "scoped subscribe requires a hooked Store or an active Tokio runtime".to_string()
        })?,
    };
    let mut cursor = match backend.read(StoreRead::HeadSeq)? {
        StoreReadResult::HeadSeq(seq) => seq,
        other => return Err(format!("unexpected HeadSeq result: {other:?}")),
    };
    let mut raw_sub = backend.subscribe_all();
    // Re-verify after subscribing so an epoch bump racing subscription creation fails closed.
    verify_scope_token_live(backend.as_ref(), token).map_err(|e| e.to_string())?;

    let (tx, rx) = tokio::sync::mpsc::channel(SCOPED_SUB_CHANNEL_CAP);
    let weak_backend: Weak<dyn StoreBackend> = Arc::downgrade(backend);
    let token = token.clone();
    let handles = handles.map(|hs| {
        let mut dedup = Vec::new();
        crate::backend::extend_unique(&mut dedup, hs.iter().cloned());
        dedup
    });
    rt.spawn(async move {
        loop {
            let sleep_dur = {
                let Some(be) = weak_backend.upgrade() else {
                    break;
                };
                let rem_ms = token.expires_at_ms().saturating_sub(be.now_ms());
                if rem_ms <= 0 {
                    break;
                }
                Duration::from_millis(rem_ms.min(SCOPED_SUB_MAX_SLEEP_MS) as u64)
            };
            let notif = tokio::select! {
                _ = tx.closed() => break,
                _ = tokio::time::sleep(sleep_dur) => continue,
                n = raw_sub.recv() => n,
            };
            let Some(notif) = notif else {
                break;
            };
            let Some(be) = weak_backend.upgrade() else {
                break;
            };
            match collect_scoped_notification(
                be.as_ref(),
                &token,
                &mut cursor,
                notif.head_seq,
                handles.as_deref(),
                filter.as_ref(),
            ) {
                Ok(Some(filtered)) => {
                    let _ = tx.try_send(filtered);
                }
                Ok(None) => {}
                Err(()) => break,
            }
        }
    });
    Ok(StoreSubscription::from_receiver(rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Caller, MemoryBackend, Store};

    #[test]
    fn check_human_scope_owner_sync_empty_roster_multi_user_direct() {
        let store = Store::from_backend(Arc::new(MemoryBackend::new()));
        store.set_multi_user(true).unwrap();
        for (id, tags) in [
            ("human:owner", vec!["role:owner".to_string()]),
            ("human:OWNER", vec!["role:owner".to_string()]),
            ("human:gary", vec!["role:guest".to_string()]),
            ("human:dual", vec!["role:owner".to_string(), "role:guest".to_string()]),
        ] {
            store
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags,
                        owner: OMITTED_ACTOR.into(),
                        body: json!({}),
                    }],
                )
                .unwrap();
        }
        let be = store.backend().as_ref();
        for caller in ["human:owner", "human:OWNER", "HUMAN:OWNER", "human:gary"] {
            let mut staged = BTreeMap::new();
            assert!(
                matches!(
                    check_human_scope_owner_sync(
                        be,
                        caller,
                        None,
                        "proj-x",
                        "policy:scope:proj-x:pkg",
                        &staged,
                    ),
                    Err(ScopeError::OwnerRequired(_))
                ),
                "desc=None caller={caller}"
            );
            staged.insert(
                "proj-x".into(),
                ScopeDescriptor {
                    scope_id: "proj-x".into(),
                    epoch: 1,
                    owner: caller.into(),
                },
            );
            assert!(
                matches!(
                    check_human_scope_owner_sync(
                        be,
                        caller,
                        None,
                        "proj-x",
                        "policy:scope:proj-x:pkg",
                        &staged,
                    ),
                    Err(ScopeError::OwnerRequired(_))
                ),
                "desc=Some caller={caller}"
            );
        }
        // Active role:owner wins over a co-present role:guest tag (matching rpc.rs / engine.rs).
        assert!(check_human_scope_owner_sync(
            be,
            "human:dual",
            None,
            "proj-x",
            "policy:scope:proj-x:pkg",
            &BTreeMap::new(),
        )
        .is_ok());
    }
}

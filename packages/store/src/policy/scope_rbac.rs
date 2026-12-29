//! Upward-cap hierarchical scope RBAC (`effective_scope_role`), `{ human, agent }` party
//! thresholds, and uniform no-existence-oracle read/precondition helpers (`INV-MP-11`, `INV-MP-12`).

use super::engine::{
    bare_node_id, extract_node_scopes, find_rbac_table_rule, owned_agent_controller,
    read_edges_state, read_node_state, read_table_row_state, resolve_read_subject,
};
use super::model::{is_policy_node_id, PolicyRbacDoc, PolicyRole, ScopeAclRule};
use super::{effective_controller_state, node_visibility_markers};
use crate::backend::{
    is_human_principal, validate_id, CommitError, CommitOp, Node, Precondition, SqlVal,
    StoreBackend, StoreRead, StoreReadResult,
};
use crate::pipeline::{ReadAuthContext, StoreReadFn};
use crate::plugin_bridge::{row_to_json, RowFormat};
use impromptu_core::StateFn;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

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
    let ScopeSubject {
        principal,
        is_human,
        role,
        ..
    } = subj;
    for (kind, rule) in &rbac.node_kind_rules {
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
        if markers.iter().any(|m| m == "owner_only") && role != PolicyRole::Owner {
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
                && (clean == principal || node.owner.trim() == principal);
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

/// Checks whether a targeted `StoreRead` (`Node`, `Edges`, `TableGet`, `TableQuery`, `Snapshot`)
/// targets an unauthorized scope/node/table before revealing `Node(None)` or empty `Edges([])`.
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
        if markers.iter().any(|m| m == "owner_only") && role != PolicyRole::Owner {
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
    if markers.iter().any(|m| m == "owner_only") && role != PolicyRole::Owner {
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
    is_write: bool,
) -> Result<(), CommitError> {
    let owner_for_check = prev.map(|p| p.owner.as_str()).unwrap_or(subj.principal);
    if !check_node_party_and_sender_assignee(
        rbac,
        subj,
        nid,
        tags,
        body,
        Some(owner_for_check),
        is_write,
    ) {
        return Err(CommitError::PermissionDenied(format!(
            "permission denied: caller '{}' denied party/assignee access on node '{}'",
            subj.principal,
            nid.unwrap_or("<anonymous>")
        )));
    }
    if let Some(p) = prev {
        if !check_node_party_and_sender_assignee(
            rbac,
            subj,
            nid,
            &p.tags,
            &p.body,
            Some(&p.owner),
            is_write,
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



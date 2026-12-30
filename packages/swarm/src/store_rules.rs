//! Pure `core::state` HMAC-SHA256 / token framing, `ProtectedWritesRules` predicates + `StateFn`
//! validator, and fail-closed principal read-visibility fallbacks (`0` `impromptu_store` deps).

use crate::commit_policy::{
    is_effective_multi_user_state, meta_forces_multi_user, node_is_revoked,
    parse_provenance_field, resolve_caller_auth_state,
};
use crate::edges::swarm_protected_writes_rules;
use impromptu_core::state::{
    entry_from_scope_acl_rule, evaluate_scope_chain, host_protected_writes_rules,
    is_actor_principal, is_agent_principal, is_authorized_self_target_caller,
    is_declarative_policy_node_id, is_effective_multi_user_backend, is_human_principal,
    is_store_principal, node_has_visibility_marker, normalize_tag, owned_agent_namespace_owner,
    parse_actor_state_node_id, parse_scope_acl_entry, resolve_store_members_caller_auth,
    sha256_hex_bytes, store_members_is_populated, validate_edge_kind, CommitError, CommitOp,
    CommitPrivilege, CommitProvenance, EventsPageQuery, EventsPageResult, Node, NodeTagEntry,
    PolicyProtectedWritesDoc, PolicyRbacDoc, PolicyRole, Precondition, ProtectedWritesRules,
    ReadAuthContext, ReadAuthorizerHandle, ScopeOpKind, ScopeSubject, SqlVal, StoreBackend,
    StoreBackendExt, StoreEvent, StoreFileAction, StoreRead, StoreReadResult, DEFAULT_AUTH_SCOPE,
    DEFAULT_HUMAN_PRINCIPAL, EDGE_KIND_OWNED_BY, MAX_SCOPE_INHERITANCE_HOPS, OMITTED_ACTOR,
    PERMISSION_DENIED_PREFIX, POLICY_PROTECTED_WRITES, POLICY_RBAC, STORE_META_NODE_ID,
};
use impromptu_core::StateFn;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const HMAC_BLOCK_LEN: usize = 64;
const STORE_NODE_ID_PREFIX: &str = "store:";
const SYSTEM_MAINTENANCE_NODE_ID: &str = "system:maintenance";
const LEASE_STORE_PREFIX: &str = "lease:store:";
const STATE_NODE_ID_PREFIX: &str = "state:";
const STATE_STORE_PREFIX: &str = "state:store:";
const SCOPE_TAG_PREFIX: &str = "scope:";

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let hex = sha256_hex_bytes(data);
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = (hex.as_bytes()[2 * i] as char).to_digit(16).unwrap_or(0) as u8;
        let lo = (hex.as_bytes()[2 * i + 1] as char).to_digit(16).unwrap_or(0) as u8;
        *slot = (hi << 4) | lo;
    }
    out
}

/// Computes RFC 2104 HMAC-SHA256 over concatenated `parts` using `core::state::sha256_hex_bytes`.
pub(crate) fn hmac_sha256(secret: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_LEN];
    if secret.len() > HMAC_BLOCK_LEN {
        key_block[..32].copy_from_slice(&sha256_bytes(secret));
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; HMAC_BLOCK_LEN];
    let mut opad = [0x5cu8; HMAC_BLOCK_LEN];
    for i in 0..HMAC_BLOCK_LEN {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let total_inner = HMAC_BLOCK_LEN + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut inner_buf = Vec::with_capacity(total_inner);
    inner_buf.extend_from_slice(&ipad);
    for p in parts {
        inner_buf.extend_from_slice(p);
    }
    let inner_hash = sha256_bytes(&inner_buf);
    let mut outer_buf = [0u8; HMAC_BLOCK_LEN + 32];
    outer_buf[..HMAC_BLOCK_LEN].copy_from_slice(&opad);
    outer_buf[HMAC_BLOCK_LEN..].copy_from_slice(&inner_hash);
    sha256_bytes(&outer_buf)
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Reads 32 cryptographically random bytes from `/dev/urandom`.
pub(crate) fn generate_swarm_store_secret() -> Result<[u8; 32], String> {
    use std::io::Read;
    let mut buf = [0u8; 32];
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom for store secret: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("failed to read 32 random bytes for store secret: {e}"))?;
    Ok(buf)
}

/// Mints a per-principal OOP Store capability token:
/// `"<principal>.<hex_hmac_sha256(secret, scope || 0x00 || principal)>"`.
///
/// Unconditionally rejects `"store"` and non-canonical principals (bit-for-bit identical to
/// `impromptu_store::mint_store_auth_token`, verified in unit tests).
pub(crate) fn mint_swarm_auth_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    principal: &str,
) -> Result<String, String> {
    let p = principal.trim();
    if is_store_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}principal 'store' is reserved for in-daemon commits"
        ));
    }
    if !is_actor_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}cannot mint store token for non-canonical principal '{p}'"
        ));
    }
    let sc = scope.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_AUTH_SCOPE);
    let mac = hmac_sha256(secret, &[sc.as_bytes(), &[0u8], p.as_bytes()]);
    Ok(format!("{p}.{}", hex_encode(&mac)))
}

// ── Pure `ProtectedWritesRules` predicates & commit validator ───────────────────────────────────

pub(crate) fn merged_swarm_protected_writes_rules() -> ProtectedWritesRules {
    let mut rules = host_protected_writes_rules();
    rules.extend(swarm_protected_writes_rules());
    rules
}

/// Resolves the active [`ProtectedWritesRules`] on `backend`, merging host defaults with any live
/// `policy:protected_writes` document and failing closed on malformed policy bodies.
pub(crate) fn effective_backend_protected_writes_rules(
    backend: &dyn StoreBackend,
) -> Result<ProtectedWritesRules, String> {
    let mut base = host_protected_writes_rules();
    for p in crate::store_rules::backend_mutable_tag_prefixes(backend) {
        if !base.mutable_tag_prefixes.contains(&p) {
            base.mutable_tag_prefixes.push(p);
        }
    }
    if let Some(node) = backend.node_get(POLICY_PROTECTED_WRITES)?.filter(|n| !n.deleted) {
        let doc: PolicyProtectedWritesDoc = serde_json::from_value(node.body)
            .map_err(|e| format!("invalid '{POLICY_PROTECTED_WRITES}' policy document: {e}"))?;
        if doc.replace_defaults {
            base = doc.into_rules();
        } else {
            base.extend(doc.into_rules());
        }
    }
    Ok(base)
}

pub(crate) fn rules_is_protected_node_id(rules: &ProtectedWritesRules, id: &str) -> bool {
    let clean = id.trim();
    !clean.is_empty()
        && (clean.starts_with(STORE_NODE_ID_PREFIX)
            || clean == SYSTEM_MAINTENANCE_NODE_ID
            || is_declarative_policy_node_id(clean)
            || rules.protected_node_id_prefixes.iter().any(|p| clean.starts_with(p.as_str())))
}

pub(crate) fn rules_is_protected_node_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty() && rules.protected_node_tags.contains(&clean)
}

pub(crate) fn rules_is_protected_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty()
        && (rules.protected_node_tags.contains(&clean)
            || rules.protected_tag_prefixes.iter().any(|p| clean.starts_with(p.as_str())))
}

pub(crate) fn rules_is_protected_node(
    rules: &ProtectedWritesRules,
    id: Option<&str>,
    tags: &[String],
) -> bool {
    id.is_some_and(|i| rules_is_protected_node_id(rules, i))
        || tags.iter().any(|t| rules_is_protected_node_tag(rules, t))
}

pub(crate) fn rules_is_mutable_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty()
        && !rules_is_protected_tag(rules, &clean)
        && rules.mutable_tag_prefixes.iter().any(|p| clean.starts_with(p.as_str()))
}

fn rules_is_store_mutable_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty()
        && !rules_is_protected_tag(rules, &clean)
        && rules.store_mutable_tag_prefixes.iter().any(|p| clean.starts_with(p.as_str()))
}

fn rules_is_human_only_table(rules: &ProtectedWritesRules, table: &str) -> bool {
    let clean = table.trim().to_ascii_lowercase();
    !clean.is_empty() && rules.human_only_tables.contains(&clean)
}

fn rules_is_self_pk_table(rules: &ProtectedWritesRules, table: &str) -> bool {
    let clean = table.trim().to_ascii_lowercase();
    !clean.is_empty() && rules.self_pk_tables.contains(&clean)
}

fn rules_is_actor_subject_edge(rules: &ProtectedWritesRules, kind: &str) -> bool {
    let clean = kind.trim().to_ascii_lowercase();
    !clean.is_empty() && rules.caller_subject_edge_kinds.contains(&clean)
}

fn deny(msg: String) -> CommitError {
    if msg.starts_with(PERMISSION_DENIED_PREFIX) {
        CommitError::PermissionDenied(msg)
    } else {
        CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}{msg}"))
    }
}

fn check_op_actor(caller: &str, op_actor: &str, is_store: bool) -> Result<(), CommitError> {
    let a = op_actor.trim();
    if is_store || a == OMITTED_ACTOR || a == caller {
        Ok(())
    } else {
        Err(deny(format!("commit op actor '{a}' does not match caller '{caller}'")))
    }
}

fn is_structural_event_kind(kind: &str) -> bool {
    let k = kind.trim();
    k.starts_with("node.") || k.starts_with("edge.") || k.starts_with("table.")
}

async fn state_get_node(id: &str, state: &Option<StateFn>) -> Result<Option<Node>, CommitError> {
    let Some(sf) = state.as_ref() else {
        return Ok(None);
    };
    let Some(val) = sf(format!("node:{id}")).await.map_err(CommitError::Backend)? else {
        return Ok(None);
    };
    let node: Node = serde_json::from_value(val)
        .map_err(|e| CommitError::Backend(format!("decode node '{id}': {e}")))?;
    Ok((!node.deleted).then_some(node))
}

async fn state_get_tag_entries(
    id: &str,
    state: &Option<StateFn>,
) -> Result<Vec<NodeTagEntry>, CommitError> {
    let Some(sf) = state.as_ref() else {
        return Ok(Vec::new());
    };
    let Some(val) = sf(format!("tag_entries:{id}")).await.map_err(CommitError::Backend)? else {
        return Ok(Vec::new());
    };
    serde_json::from_value(val)
        .map_err(|e| CommitError::Backend(format!("decode tag_entries '{id}': {e}")))
}

fn check_namespace_write(caller: &str, id: &str) -> Result<(), CommitError> {
    let clean = id.trim();
    let is_store = is_store_principal(caller);
    if clean.starts_with(STORE_NODE_ID_PREFIX) && clean != STORE_META_NODE_ID {
        if is_store {
            return Ok(());
        }
        return Err(deny(format!("caller '{caller}' cannot modify reserved store node '{clean}'")));
    }
    if clean.starts_with(LEASE_STORE_PREFIX) && !is_store {
        return Err(deny(format!("reserved store lease '{clean}' requires 'store' caller")));
    }
    if !clean.starts_with(STATE_NODE_ID_PREFIX) || is_store {
        return Ok(());
    }
    if clean.starts_with(STATE_STORE_PREFIX) {
        return Err(deny(format!("reserved store state '{clean}' requires 'store' caller")));
    }
    if let Some((actor, key)) = parse_actor_state_node_id(clean) {
        if !key.is_empty() && caller.trim() == actor {
            return Ok(());
        }
    }
    Err(deny(format!("caller '{caller}' cannot modify foreign state node '{clean}'")))
}

fn clamp_privilege_for_provenance(
    priv_tier: CommitPrivilege,
    prov: Option<CommitProvenance>,
) -> CommitPrivilege {
    if prov == Some(CommitProvenance::UntrustedData)
        || (priv_tier == CommitPrivilege::Owner && prov == Some(CommitProvenance::Request))
    {
        CommitPrivilege::None
    } else {
        priv_tier
    }
}

/// Pure `StateFn` commit validator enforcing `rules` (used by [`crate::Swarm::register`]).
pub(crate) async fn validate_swarm_protected_writes_async(
    rules: &ProtectedWritesRules,
    caller: &str,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    meta: &Value,
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let c = caller.trim();
    if !is_human_principal(c) {
        let has_struct_ev = !is_store_principal(c)
            && ops.iter().any(
                |op| matches!(op, CommitOp::EmitEvent { kind, .. } if is_structural_event_kind(kind)),
            );
        let mu = has_struct_ev
            && (meta_forces_multi_user(meta) || is_effective_multi_user_state(state).await?);
        return validate_rules_inner(rules, c, preconditions, ops, state, (mu, CommitPrivilege::None)).await;
    }
    match validate_rules_inner(rules, c, preconditions, ops, state, (true, CommitPrivilege::None)).await {
        Err(CommitError::PermissionDenied(msg)) => {
            let meta_forces_mu = meta_forces_multi_user(meta);
            let meta_malformed = !meta.is_null()
                && !meta.as_object().is_some_and(|map| {
                    matches!(map.get("multi_user"), None | Some(Value::Bool(_)))
                });
            let (state_mu, state_p) = match state.as_ref() {
                Some(sf) => resolve_caller_auth_state(sf, c).await?,
                None => (false, CommitPrivilege::Owner),
            };
            let (prov, cp) = if meta_malformed {
                (Some(CommitProvenance::UntrustedData), Some(CommitPrivilege::None))
            } else {
                let cp = meta.get("caller_privilege").map(|raw| {
                    raw.as_str()
                        .and_then(CommitPrivilege::parse)
                        .unwrap_or(CommitPrivilege::None)
                });
                (parse_provenance_field(meta), cp)
            };
            let (mu, p) = if state_mu {
                let mut p = clamp_privilege_for_provenance(state_p, prov);
                if let Some(cap) = cp {
                    p = p.min(cap);
                }
                (true, p)
            } else if meta_forces_mu {
                let base = if state.is_none() || c.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
                    CommitPrivilege::None
                } else {
                    cp.unwrap_or(CommitPrivilege::None)
                };
                let mut p = clamp_privilege_for_provenance(base, prov);
                if p != CommitPrivilege::None
                    && state_get_node(c, state).await?.as_ref().is_some_and(node_is_revoked)
                {
                    p = CommitPrivilege::None;
                }
                (true, p)
            } else {
                (false, state_p)
            };
            if mu && p == CommitPrivilege::None {
                return Err(CommitError::PermissionDenied(msg));
            }
            validate_rules_inner(rules, c, preconditions, ops, state, (mu, p)).await
        }
        other => other,
    }
}

async fn validate_rules_inner(
    rules: &ProtectedWritesRules,
    caller: &str,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    state: &Option<StateFn>,
    (multi_user, priv_tier): (bool, CommitPrivilege),
) -> Result<(), CommitError> {
    if !is_store_principal(caller) && !is_actor_principal(caller) {
        return Err(deny(format!(
            "caller '{caller}' must be canonical 'human:<id>', 'agent:<id>', or 'store'"
        )));
    }
    let is_store = is_store_principal(caller);
    let is_human = is_human_principal(caller);
    let is_privileged = is_store
        || (is_human && (!multi_user || priv_tier == CommitPrivilege::Owner));
    let mut staged_nodes: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();

    for op in ops {
        match op {
            CommitOp::PutNode { id, owner, tags, .. } => {
                let norm_tags: Vec<String> = tags
                    .iter()
                    .map(|t| normalize_tag(t).map_err(CommitError::Validation))
                    .collect::<Result<_, _>>()?;
                if let Some(raw_id) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let nid = raw_id;
                    check_namespace_write(caller, nid)?;
                    if !is_privileged && rules_is_protected_node_id(rules, nid) {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify protected node '{nid}'"
                        )));
                    }
                    let create_only_cas = preconditions.iter().any(|p| {
                        matches!(p, Precondition::NodeVersion { id: pid, expected: 0 } if pid.trim() == nid)
                    });
                    let cur_entry = if create_only_cas {
                        None
                    } else {
                        match staged_nodes.get(nid) {
                            Some(e) => Some(e.clone()),
                            None => state_get_node(nid, state).await?.map(|n| (n.owner, n.tags)),
                        }
                    };
                    let (staged_owner, final_tags) = if let Some((ref prev_owner, ref prev)) = cur_entry {
                        let eff_owner = if owner.trim() == OMITTED_ACTOR {
                            prev_owner.as_str()
                        } else {
                            owner.trim()
                        };
                        if !is_privileged && eff_owner != prev_owner {
                            return Err(deny(format!(
                                "caller '{caller}' cannot take over owner of node '{nid}' ('{prev_owner}' -> '{eff_owner}')"
                            )));
                        }
                        if !is_privileged && rules_is_protected_node(rules, Some(nid), prev) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify protected node '{nid}'"
                            )));
                        }
                        let next_tags = if norm_tags.is_empty() {
                            prev.clone()
                        } else {
                            let removed: Vec<&String> =
                                prev.iter().filter(|t| !norm_tags.contains(t)).collect();
                            if !is_privileged {
                                for tag in &removed {
                                    if rules_is_protected_tag(rules, tag) {
                                        return Err(deny(format!(
                                            "caller '{caller}' cannot remove protected tag '{tag}' on '{nid}'"
                                        )));
                                    }
                                }
                                for tag in norm_tags.iter().filter(|t| !prev.contains(t)) {
                                    if rules_is_protected_tag(rules, tag) {
                                        return Err(deny(format!(
                                            "caller '{caller}' cannot apply protected tag '{tag}' on '{nid}'"
                                        )));
                                    }
                                }
                            }
                            if !is_human && !removed.is_empty() {
                                let entries = state_get_tag_entries(nid, state).await?;
                                for tag in &removed {
                                    if rules_is_mutable_tag(rules, tag)
                                        || (is_store && rules_is_store_mutable_tag(rules, tag))
                                    {
                                        continue;
                                    }
                                    if entries.iter().any(|e| {
                                        e.tag == **tag
                                            && (is_human_principal(&e.source)
                                                || (!is_store && is_store_principal(&e.source)))
                                    }) {
                                        return Err(deny(format!(
                                            "caller '{caller}' cannot remove protected-source tag '{tag}' on '{nid}'"
                                        )));
                                    }
                                }
                            }
                            norm_tags
                        };
                        (eff_owner.to_string(), next_tags)
                    } else {
                        let eff_owner = if owner.trim() == OMITTED_ACTOR { caller } else { owner.trim() };
                        if !is_store && eff_owner != caller {
                            return Err(deny(format!(
                                "caller '{caller}' cannot insert node owned by '{eff_owner}'"
                            )));
                        }
                        if !is_privileged {
                            for tag in &norm_tags {
                                if rules_is_protected_tag(rules, tag) {
                                    return Err(deny(format!(
                                        "caller '{caller}' cannot apply protected tag '{tag}'"
                                    )));
                                }
                            }
                        }
                        (eff_owner.to_string(), norm_tags)
                    };
                    staged_nodes.insert(nid.to_string(), (staged_owner, final_tags));
                } else {
                    let eff_owner = if owner.trim() == OMITTED_ACTOR { caller } else { owner.trim() };
                    if !is_store && eff_owner != caller {
                        return Err(deny(format!(
                            "caller '{caller}' cannot insert node owned by '{eff_owner}'"
                        )));
                    }
                    if !is_privileged {
                    for tag in &norm_tags {
                        if rules_is_protected_tag(rules, tag) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot apply protected tag '{tag}'"
                            )));
                        }
                        }
                    }
                }
            }
            CommitOp::PatchNode { id, actor, .. } => {
                check_op_actor(caller, actor, is_store)?;
                let nid = id.trim();
                check_namespace_write(caller, nid)?;
                if !is_privileged {
                    if rules_is_protected_node_id(rules, nid) {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify protected node '{nid}'"
                        )));
                    }
                    let tags = match staged_nodes.get(nid) {
                        Some((_, t)) => Some(t.clone()),
                        None => state_get_node(nid, state).await?.map(|n| n.tags),
                    };
                    if let Some(ref t) = tags {
                        if rules_is_protected_node(rules, Some(nid), t) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify protected node '{nid}'"
                            )));
                        }
                    }
                }
            }
            CommitOp::AddTags { id, actor, tags } => {
                check_op_actor(caller, actor, is_store)?;
                let nid = id.trim();
                check_namespace_write(caller, nid)?;
                let norm_tags: Vec<String> = tags
                    .iter()
                    .map(|t| normalize_tag(t).map_err(CommitError::Validation))
                    .collect::<Result<_, _>>()?;
                if !is_privileged {
                    if rules_is_protected_node_id(rules, nid) {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify protected node '{nid}'"
                        )));
                    }
                    let cur = match staged_nodes.get(nid) {
                        Some((_, t)) => Some(t.clone()),
                        None => state_get_node(nid, state).await?.map(|n| n.tags),
                    };
                    if let Some(ref t) = cur {
                        if rules_is_protected_node(rules, Some(nid), t) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify protected node '{nid}'"
                            )));
                        }
                    }
                    for tag in &norm_tags {
                        if rules_is_protected_tag(rules, tag) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot apply protected tag '{tag}' on '{nid}'"
                            )));
                        }
                    }
                }
                if let Some((_, cur)) = staged_nodes.get_mut(nid) {
                    for t in norm_tags {
                        if !cur.contains(&t) {
                            cur.push(t);
                        }
                    }
                }
            }
            CommitOp::RemoveTags { id, actor, tags } => {
                check_op_actor(caller, actor, is_store)?;
                let nid = id.trim();
                check_namespace_write(caller, nid)?;
                let norm_tags: Vec<String> = tags
                    .iter()
                    .map(|t| normalize_tag(t).map_err(CommitError::Validation))
                    .collect::<Result<_, _>>()?;
                if !is_privileged {
                    if rules_is_protected_node_id(rules, nid) {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify protected node '{nid}'"
                        )));
                    }
                    let cur = match staged_nodes.get(nid) {
                        Some((_, t)) => Some(t.clone()),
                        None => state_get_node(nid, state).await?.map(|n| n.tags),
                    };
                    if let Some(ref t) = cur {
                        if rules_is_protected_node(rules, Some(nid), t) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify protected node '{nid}'"
                            )));
                        }
                    }
                    for tag in &norm_tags {
                        if rules_is_protected_tag(rules, tag) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot remove protected tag '{tag}' on '{nid}'"
                            )));
                        }
                    }
                }
                if !is_human {
                    let entries = state_get_tag_entries(nid, state).await?;
                    for tag in &norm_tags {
                        if rules_is_mutable_tag(rules, tag)
                            || (is_store && rules_is_store_mutable_tag(rules, tag))
                        {
                            continue;
                        }
                        if entries.iter().any(|e| {
                            e.tag == *tag
                                && (is_human_principal(&e.source)
                                    || (!is_store && is_store_principal(&e.source)))
                        }) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot remove protected-source tag '{tag}' on '{nid}'"
                            )));
                        }
                    }
                }
                if let Some((_, cur)) = staged_nodes.get_mut(nid) {
                    cur.retain(|t| !norm_tags.contains(t));
                }
            }
            CommitOp::DeleteNode { id, actor } => {
                check_op_actor(caller, actor, is_store)?;
                let nid = id.trim();
                check_namespace_write(caller, nid)?;
                if !is_privileged {
                    if rules_is_protected_node_id(rules, nid) {
                        return Err(deny(format!(
                            "caller '{caller}' cannot delete protected node '{nid}'"
                        )));
                    }
                    let cur = match staged_nodes.get(nid) {
                        Some((_, t)) => Some(t.clone()),
                        None => state_get_node(nid, state).await?.map(|n| n.tags),
                    };
                    if let Some(ref t) = cur {
                        if rules_is_protected_node(rules, Some(nid), t) {
                            return Err(deny(format!(
                                "caller '{caller}' cannot delete protected node '{nid}'"
                            )));
                        }
                    }
                }
                staged_nodes.remove(nid);
            }
            CommitOp::PutEdge { actor, src, kind, .. } => {
                check_op_actor(caller, actor, is_store)?;
                let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                let src_trimmed = src.trim();
                if k != EDGE_KIND_OWNED_BY
                    && !is_store
                    && (is_actor_principal(src_trimmed) || rules_is_actor_subject_edge(rules, &k))
                    && src_trimmed != caller
                {
                    return Err(deny(format!(
                        "actor-subject edge '{k}' requires src == caller '{caller}', got '{src_trimmed}'"
                    )));
                }
            }
            CommitOp::DeleteEdge { actor, src, kind, .. } => {
                check_op_actor(caller, actor, is_store)?;
                let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                let src_trimmed = src.trim();
                if k == EDGE_KIND_OWNED_BY {
                    return Err(deny(format!(
                        "edge '{EDGE_KIND_OWNED_BY}' on '{src_trimmed}' is immutable and cannot be deleted"
                    )));
                }
                if !is_store
                    && (is_actor_principal(src_trimmed) || rules_is_actor_subject_edge(rules, &k))
                    && src_trimmed != caller
                {
                    return Err(deny(format!(
                        "actor-subject edge '{k}' requires src == caller '{caller}', got '{src_trimmed}'"
                    )));
                }
            }
            CommitOp::EmitEvent { kind, actor, target, .. } => {
                check_op_actor(caller, actor, is_store)?;
                if multi_user && !is_store && is_structural_event_kind(kind) {
                    return Err(deny(format!(
                        "caller '{caller}' cannot emit raw '{kind}' event on multi-user store"
                    )));
                }
                let t = target.trim();
                for pfx in &rules.self_target_event_prefixes {
                    if let Some(suffix) = t.strip_prefix(pfx.as_str()) {
                        if !(is_privileged
                            || (!is_human && is_authorized_self_target_caller(caller, suffix)))
                        {
                            return Err(deny(format!(
                                "caller '{caller}' cannot emit restricted control event to '{t}'"
                            )));
                        }
                    }
                }
            }
            CommitOp::TablePut { table, pk, actor, silent, .. }
            | CommitOp::TablePatch { table, pk, actor, silent, .. }
            | CommitOp::TableDelete { table, pk, actor, silent, .. } => {
                check_op_actor(caller, actor, is_store)?;
                if *silent && table.trim().eq_ignore_ascii_case("store_members") {
                    return Err(deny(
                        "silent writes to 'store_members' are forbidden (table events are required for membership and ACL invalidation)".into(),
                    ));
                }
                if rules_is_human_only_table(rules, table) && !is_privileged {
                    let req = if multi_user { "owner" } else { "human" };
                    return Err(deny(format!(
                        "table '{table}' requires {req} or store caller, got '{caller}'"
                    )));
                }
                let enforce_self_pk = if multi_user { !is_store } else { !is_privileged };
                if rules_is_self_pk_table(rules, table) && enforce_self_pk {
                    let pk_str = match pk {
                        SqlVal::Text(s) => s.trim(),
                        _ => "",
                    };
                    if pk_str != caller {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify row '{pk_str}' in self-pk table '{table}'"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

// ── Fail-closed pure `core::state` principal read-visibility fallback ───────────────────────────

/// Error fragment emitted by `Store::file_action` / `HookedStoreBackend::file_action` before path
/// validation on scope-bound handles (pinned by `packages/store` and unit tests below).
const SCOPE_BOUND_FILE_ACTION_ERR: &str = "file_action is unavailable on a scope-bound Store";

/// Zero-I/O check for whether `backend` is an in-process scope-bound `Store` handle.
///
/// Unscoped `StoreBackend` implementations reject `""` in `validate_store_relative_path` (or
/// return unsupported) before touching disk, locks, or the network, whereas a scope-bound `Store`
/// rejects `file_action` up front. This avoids adding `core/` trait methods or an
/// `impromptu_store` sibling dependency.
pub(crate) fn is_scope_bound_backend(backend: &dyn StoreBackend) -> bool {
    matches!(
        backend.file_action("", StoreFileAction::Exists),
        Err(ref err) if err.contains(SCOPE_BOUND_FILE_ACTION_ERR)
    )
}

/// Fails closed when a scope-bound `Store` is supplied as the RBAC metadata backend, before any
/// `store:meta`, `store_members`, `policy:rbac`, or `ReadAuthorizer` read can be blinded or poison
/// a shared `DeclarativePolicyEngine` cache.
pub(crate) fn reject_scope_bound_metadata_backend(
    metadata_backend: &dyn StoreBackend,
) -> Result<(), String> {
    if is_scope_bound_backend(metadata_backend) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}pure RBAC visibility requires an unscoped metadata \
             StoreBackend (or a host-injected SwarmStoreHost); a scope-bound Store can hide \
             default-scoped store:meta, store_members, and policy:rbac"
        ));
    }
    Ok(())
}

/// Validates `(backend, metadata_backend)` for pure RBAC filtering of a possibly scope-bound
/// `backend`. Returns `true` when `backend` is scope-bound so callers re-check token liveness
/// after filtering.
pub(crate) fn validate_scoped_metadata_pair(
    backend: &dyn StoreBackend,
    metadata_backend: &dyn StoreBackend,
    caller: &str,
) -> Result<bool, String> {
    reject_scope_bound_metadata_backend(metadata_backend)?;
    let backend_scoped = is_scope_bound_backend(backend);
    if backend_scoped {
        if let Some(bound) = backend.explicit_caller() {
            let bound_actor = bound.principal.trim();
            let want = caller.trim();
            if bound_actor != want {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}scope token actor '{bound_actor}' does not match caller '{want}'"
                ));
            }
        }
    }
    if !std::ptr::addr_eq(backend, metadata_backend) {
        // `backend.sync_meta()` also runs live ScopeToken verification on scope-bound handles.
        let src_uid = backend.sync_meta()?.store_uid;
        let meta_uid = metadata_backend.sync_meta()?.store_uid;
        if src_uid != meta_uid {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}metadata backend store_uid does not match scoped store"
            ));
        }
    }
    Ok(backend_scoped)
}

fn load_active_rbac_doc(backend: &dyn StoreBackend) -> Result<Option<PolicyRbacDoc>, String> {
    let Some(node) = backend.node_get(POLICY_RBAC)?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    let doc: PolicyRbacDoc = serde_json::from_value(node.body)
        .map_err(|e| format!("invalid '{POLICY_RBAC}' policy document: {e}"))?;
    Ok(doc.enabled.then_some(doc))
}

fn principal_node_is_revoked(backend: &dyn StoreBackend, principal: &str) -> Result<bool, String> {
    Ok(backend.node_get(principal)?.as_ref().is_some_and(node_is_revoked))
}

fn caller_is_active_owner(
    backend: &dyn StoreBackend,
    caller: &str,
    multi_user: bool,
) -> Result<(bool, bool, Option<PolicyRole>), String> {
    if is_store_principal(caller) {
        return Ok((true, true, Some(PolicyRole::Owner)));
    }
    let is_human = is_human_principal(caller);
    if !multi_user {
        let role = if is_human { PolicyRole::Owner } else { PolicyRole::Agent };
        return Ok((true, is_human, Some(role)));
    }
    let members_pop = store_members_is_populated(backend)?;
    if is_human {
        if !members_pop || caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Ok((false, false, None));
        }
        let Some(auth) = resolve_store_members_caller_auth(backend, caller)? else {
            return Ok((false, false, None));
        };
        // `resolve_store_members_caller_auth` maps revoked, suspended, absent, and guest rows to
        // `Some((None, UntrustedData))` rather than `None`; fail closed on `UntrustedData`.
        let role = match auth.provenance.unwrap_or(CommitProvenance::UntrustedData) {
            CommitProvenance::UntrustedData => return Ok((false, false, None)),
            CommitProvenance::Directive if auth.privilege == CommitPrivilege::Owner => {
                PolicyRole::Owner
            }
            _ if auth.privilege >= CommitPrivilege::Admin => PolicyRole::Admin,
            _ => PolicyRole::Member,
        };
        if principal_node_is_revoked(backend, caller)? {
            return Ok((false, false, None));
        }
        return Ok((true, role == PolicyRole::Owner, Some(role)));
    }
    if let Some(ctrl) = owned_agent_namespace_owner(caller) {
        if !members_pop || ctrl.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Ok((false, false, None));
        }
        let active = resolve_store_members_caller_auth(backend, &ctrl)?.is_some_and(|a| {
            a.provenance.unwrap_or(CommitProvenance::UntrustedData)
                != CommitProvenance::UntrustedData
        });
        if !active
            || principal_node_is_revoked(backend, &ctrl)?
            || principal_node_is_revoked(backend, caller)?
        {
            return Ok((false, false, None));
        }
        return Ok((true, false, Some(PolicyRole::Agent)));
    }
    if !is_agent_principal(caller) || principal_node_is_revoked(backend, caller)? {
        return Ok((false, false, None));
    }
    Ok((true, false, Some(PolicyRole::Agent)))
}

fn node_has_any_visibility(node: &Node) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        let low = raw.trim().to_ascii_lowercase();
        let bare = low.strip_prefix("visibility:").unwrap_or(&low).trim();
        if !bare.is_empty() {
            out.insert(if bare == "owner-only" { "owner_only".to_string() } else { bare.to_string() });
        }
    };
    for t in &node.tags {
        let low = t.trim().to_ascii_lowercase();
        if let Some(rest) = low.strip_prefix("visibility:") {
            push(rest);
        }
    }
    match node.body.get("visibility") {
        Some(Value::String(s)) => push(s),
        Some(Value::Array(arr)) => {
            for s in arr.iter().filter_map(Value::as_str) {
                push(s);
            }
        }
        _ => {}
    }
    if let Some(arr) = node.body.get("tags").and_then(Value::as_array) {
        for t in arr.iter().filter_map(Value::as_str) {
            let low = t.trim().to_ascii_lowercase();
            if let Some(rest) = low.strip_prefix("visibility:") {
                push(rest);
            }
        }
    }
    out.into_iter().collect()
}

fn check_scope_read_pure(
    backend: &dyn StoreBackend,
    node: &Node,
    caller: &str,
    caller_role: PolicyRole,
    is_owner: bool,
    rbac: Option<&PolicyRbacDoc>,
) -> Result<bool, String> {
    let has_scope_tag = node.tags.iter().any(|t| t.starts_with(SCOPE_TAG_PREFIX));
    let has_inline_acl = node.body.get("acl").is_some();
    let has_rbac_scopes = rbac.is_some_and(|r| !r.scope_acl_rules.is_empty());
    if !has_scope_tag && !has_inline_acl && !has_rbac_scopes {
        return Ok(true);
    }
    if is_owner {
        return Ok(true);
    }
    let scope_rules: BTreeMap<String, _> = rbac
        .map(|r| {
            r.scope_acl_rules
                .iter()
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), entry_from_scope_acl_rule(v)))
                .collect()
        })
        .unwrap_or_default();
    let ctrl = owned_agent_namespace_owner(caller);
    let subject = ScopeSubject {
        principal: caller,
        controller: ctrl.as_deref(),
        is_human: is_human_principal(caller),
        role: caller_role,
    };
    let min_manage = rbac.map_or(PolicyRole::Admin, |r| r.acl_manage_min_role);
    let manage_party = rbac.and_then(|r| r.scope_acl_manage_party.as_ref());
    let direct_scopes: Vec<String> = node
        .tags
        .iter()
        .filter_map(|t| t.strip_prefix(SCOPE_TAG_PREFIX).map(str::to_string))
        .collect();
    let inline_acl = node.body.get("acl").map(parse_scope_acl_entry);
    if direct_scopes.is_empty() {
        let Some(inl) = inline_acl else {
            return Ok(true);
        };
        let eval = evaluate_scope_chain(
            subject,
            ScopeOpKind::Read,
            min_manage,
            manage_party,
            &[Some(inl)],
        );
        return Ok(eval.allowed);
    }
    let parent_field = rbac
        .and_then(|r| r.scope_parent_body_field.as_deref())
        .unwrap_or("parent_scope");
    for root in &direct_scopes {
        let mut chain = Vec::new();
        if let Some(ref inl) = inline_acl {
            chain.push(Some(inl.clone()));
        }
        let mut cur = Some(root.trim().to_ascii_lowercase());
        let mut visited = BTreeSet::new();
        for _ in 0..=MAX_SCOPE_INHERITANCE_HOPS {
            let Some(key) = cur.take() else { break };
            if key.is_empty() || !visited.insert(key.clone()) {
                break;
            }
            let scope_id = format!("{SCOPE_TAG_PREFIX}{key}");
            let snode = backend.node_get(&scope_id)?.filter(|n| !n.deleted);
            let mut acl = scope_rules.get(&key).cloned();
            if let Some(sn) = snode {
                if let Some(a) = sn.body.get("acl") {
                    acl = Some(parse_scope_acl_entry(a));
                }
                if let Some(p) = sn.body.get(parent_field).and_then(Value::as_str) {
                    let clean = p.trim().strip_prefix(SCOPE_TAG_PREFIX).unwrap_or(p.trim());
                    let low = clean.to_ascii_lowercase();
                    if !low.is_empty() && !visited.contains(&low) {
                        cur = Some(low);
                    }
                }
            }
            chain.push(acl);
        }
        let eval = evaluate_scope_chain(
            subject,
            ScopeOpKind::Read,
            min_manage,
            manage_party,
            &chain,
        );
        if !eval.allowed {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_rbac_node_read_pure(
    node: &Node,
    caller_role: PolicyRole,
    rbac: &PolicyRbacDoc,
) -> bool {
    // Fail closed if any custom declarative node read restriction applies that is not satisfied by
    // caller_role / owner.
    for (prefix, rule) in &rbac.node_id_prefix_rules {
        if node.id.starts_with(prefix.as_str()) {
            if rule.read_party.is_some() || rule.sender_and_assignee_only {
                return false;
            }
            if let Some(min_r) = rule.min_read_role {
                if caller_role < min_r {
                    return false;
                }
            }
        }
    }
    for (kind, rule) in &rbac.node_kind_rules {
        let low = kind.trim().to_ascii_lowercase();
        let matched = node.tags.iter().any(|nt| {
            nt == &low || nt == &format!("kind:{low}") || (low.ends_with(':') && nt.starts_with(&low))
        });
        if matched {
            if rule.read_party.is_some() || rule.sender_and_assignee_only {
                return false;
            }
            if let Some(min_r) = rule.min_read_role {
                if caller_role < min_r {
                    return false;
                }
            }
        }
    }
    true
}

/// Fail-closed principal node-visibility evaluator over pure `core::state` (`StoreBackend` +
/// `ReadAuthorizerHandle` + `PolicyRbacDoc` + `store_members` + `visibility:*` + `scope:*`).
///
/// `backend` MUST be an unscoped metadata backend so `default`-scoped `store_members`,
/// `policy:rbac`, and `scope:*` ACL nodes stay visible and `authorizer` cannot poison a shared
/// `DeclarativePolicyEngine` cache.
pub(crate) fn pure_is_node_visible_for_principal(
    backend: &dyn StoreBackend,
    caller: &str,
    multi_user: bool,
    node: &Node,
    authorizer: Option<&ReadAuthorizerHandle>,
) -> Result<bool, String> {
    reject_scope_bound_metadata_backend(backend)?;
    if node.deleted {
        return Ok(false);
    }
    let c = caller.trim();
    if c.is_empty() {
        return Ok(false);
    }
    let is_store = is_store_principal(c);
    let is_human = is_human_principal(c);
    let (active_member, is_owner, role_opt) = caller_is_active_owner(backend, c, multi_user)?;
    if !active_member {
        return Ok(false);
    }
    let Some(caller_role) = role_opt else {
        return Ok(false);
    };
    let id = node.id.trim();
    if id.starts_with(STATE_STORE_PREFIX) && !is_store {
        return Ok(false);
    }
    if let Some((state_owner, _)) = parse_actor_state_node_id(id) {
        if !is_store && !is_owner && state_owner != c {
            if let Some(ctrl) = owned_agent_namespace_owner(&state_owner) {
                if ctrl != c {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
        }
    }
    if (id.starts_with(STORE_NODE_ID_PREFIX) || is_declarative_policy_node_id(id))
        && !is_store
        && !is_owner
    {
        return Ok(false);
    }
    let markers = node_has_any_visibility(node);
    for m in &markers {
        match m.as_str() {
            "public" | "shared" | "board" | "team" | "internal" => {}
            "private" | "self" => {
                let owner_match = node.owner.trim() == c
                    || (is_human
                        && owned_agent_namespace_owner(node.owner.trim()).as_deref() == Some(c));
                if !is_store && !owner_match {
                    return Ok(false);
                }
            }
            "owner_only" => {
                if !is_store && !is_owner {
                    return Ok(false);
                }
            }
            "human_only" | "members" => {
                if !is_store && !is_human {
                    return Ok(false);
                }
            }
            // Unknown visibility marker: fail closed unless store or owner!
            _ => {
                if !is_store && !is_owner && node.owner.trim() != c {
                    return Ok(false);
                }
            }
        }
    }
    if (node_has_visibility_marker(node, "owner_only")
        || node_has_visibility_marker(node, "owner-only"))
        && !is_store
        && !is_owner
    {
        return Ok(false);
    }
    let rbac = load_active_rbac_doc(backend)?;
    if let Some(ref doc) = rbac {
        if !check_rbac_node_read_pure(node, caller_role, doc) {
            return Ok(false);
        }
    }
    if !check_scope_read_pure(backend, node, c, caller_role, is_owner, rbac.as_ref())? {
        return Ok(false);
    }
    if let Some(authz) = authorizer {
        let auth_ctx = ReadAuthContext { principal: c.to_string(), is_human, multi_user };
        let read_fn = |req: StoreRead| -> Result<StoreReadResult, String> { backend.read(req) };
        if !authz.can_read_node(&auth_ctx, node, Some(&read_fn))? {
            return Ok(false);
        }
    }
    Ok(true)
}

struct EventCallerVis<'a> {
    caller: &'a str,
    multi_user: bool,
    rbac: Option<&'a PolicyRbacDoc>,
    caller_role: PolicyRole,
    is_owner: bool,
    authorizer: Option<&'a ReadAuthorizerHandle>,
}

fn event_is_visible_pure(
    backend: &dyn StoreBackend,
    vis: &EventCallerVis<'_>,
    ev: &StoreEvent,
) -> Result<bool, String> {
    let EventCallerVis { caller, multi_user, rbac, caller_role, is_owner, authorizer } = *vis;
    if ev.kind.starts_with("table.") {
        return Ok(is_owner);
    }
    if let Some(doc) = rbac {
        for (prefix, rule) in &doc.event_rules {
            let matches = if let Some(p) = prefix.strip_suffix('*') {
                ev.kind.starts_with(p)
            } else {
                ev.kind == *prefix
            };
            if matches && caller_role < rule.min_role && !is_owner {
                return Ok(false);
            }
        }
    }
    let mut node_ids: Vec<&str> = Vec::new();
    for key in ["id", "node_id", "src"] {
        if let Some(id) = ev.payload.get(key).and_then(Value::as_str).map(str::trim) {
            if !id.is_empty() && !is_actor_principal(id) && !id.starts_with("role:") {
                node_ids.push(id);
            }
        }
    }
    let t = ev.target.trim();
    if let Some((owner, _)) = parse_actor_state_node_id(t) {
        if !is_owner && owner != caller {
            return Ok(false);
        }
    }
    for nid in node_ids {
        if let Some((owner, _)) = parse_actor_state_node_id(nid) {
            if !is_owner && owner != caller {
                return Ok(false);
            }
        }
        if (nid.starts_with(STORE_NODE_ID_PREFIX) || is_declarative_policy_node_id(nid))
            && !is_owner
        {
            return Ok(false);
        }
        if let Some(node) = backend.node_get(nid)? {
            if !node.deleted
                && !pure_is_node_visible_for_principal(backend, caller, multi_user, &node, authorizer)?
            {
                return Ok(false);
            }
        }
    }
    // Check inline visibility markers on deleted/ephemeral events fail-closed.
    if let Some(vis) = ev.payload.get("visibility").and_then(Value::as_str) {
        let low = vis.trim().to_ascii_lowercase();
        let bare = low.strip_prefix("visibility:").unwrap_or(&low);
        match bare {
            "private" | "self" if ev.actor.trim() != caller => return Ok(false),
            "owner_only" | "owner-only" if !is_owner => return Ok(false),
            "human_only" | "members" if !is_human_principal(caller) => return Ok(false),
            _ => {}
        }
    }
    if let Some(authz) = authorizer {
        let auth_ctx = ReadAuthContext {
            principal: caller.to_string(),
            is_human: is_human_principal(caller),
            multi_user,
        };
        let read_fn = |req: StoreRead| -> Result<StoreReadResult, String> { backend.read(req) };
        if !authz.can_read_event(&auth_ctx, ev, &read_fn)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn cursor_can_advance(cursor: u64, cur_q: &EventsPageQuery) -> bool {
    cursor > cur_q.since_seq && cur_q.max_seq.is_none_or(|hi| cursor < hi)
}

/// Fail-closed principal events-page reader over pure `core::state`. Scans forward (or backward
/// when `query.descending`) across withheld pages while `has_more` holds so hidden/private events
/// never truncate visible ones.
///
/// Event batches are fetched from `backend` (which may be bound to a `ScopeToken` omitting
/// `"default"`), while `store:meta`, `store_members`, `policy:rbac`, `scope:*` ACL, and
/// `authorizer` reads are evaluated strictly against the unscoped `metadata_backend` so RBAC is
/// never blinded and a shared `DeclarativePolicyEngine` cache is never poisoned.
pub(crate) fn pure_query_visible_events_page(
    backend: &dyn StoreBackend,
    metadata_backend: &dyn StoreBackend,
    caller: &str,
    authorizer: Option<&ReadAuthorizerHandle>,
    query: &EventsPageQuery,
) -> Result<EventsPageResult, String> {
    let c = caller.trim();
    let backend_scoped = validate_scoped_metadata_pair(backend, metadata_backend, c)?;
    query.validate()?;
    if query.is_empty_range() {
        return Ok(EventsPageResult::default());
    }
    let multi_user = is_effective_multi_user_backend(metadata_backend)?;
    let (active, is_owner, role_opt) = caller_is_active_owner(metadata_backend, c, multi_user)?;
    if !active {
        if backend_scoped {
            let _ = backend.read(StoreRead::HeadSeq)?;
        }
        return Ok(EventsPageResult::default());
    }
    let caller_role = role_opt.unwrap_or(PolicyRole::Agent);
    let rbac = load_active_rbac_doc(metadata_backend)?;
    let vis = EventCallerVis {
        caller: c,
        multi_user,
        rbac: rbac.as_ref(),
        caller_role,
        is_owner,
        authorizer,
    };
    let cap = query.clamped_limit();
    let mut visible = Vec::new();
    let mut cur_q = query.clone();
    cur_q.omit_payload_body = false;
    let page = loop {
        let raw = backend.events_page(&cur_q)?;
        let mut hit_cap = None;
        for mut ev in raw.events {
            if event_is_visible_pure(metadata_backend, &vis, &ev)? {
                query.project(&mut ev);
                visible.push(ev);
                if visible.len() >= cap {
                    let last_seq = visible.last().map(|e| e.seq);
                    let cursor = if query.descending {
                        last_seq.and_then(|s| s.checked_sub(1))
                    } else {
                        last_seq
                    };
                    let can_advance = cursor.is_some_and(|s| cursor_can_advance(s, &cur_q));
                    let mid_batch_stop = raw.next_seq.is_some_and(|n| Some(n) != cursor);
                    hit_cap = Some((cursor, (raw.has_more || mid_batch_stop) && can_advance));
                    break;
                }
            }
        }
        if let Some((next_seq, has_more)) = hit_cap {
            break EventsPageResult { events: visible, next_seq, has_more };
        }
        let Some(next) = raw.next_seq else {
            break EventsPageResult { events: visible, next_seq: None, has_more: false };
        };
        let can_advance = cursor_can_advance(next, &cur_q);
        if !raw.has_more || !can_advance || !visible.is_empty() {
            break EventsPageResult {
                events: visible,
                next_seq: Some(next),
                has_more: raw.has_more && can_advance,
            };
        }
        if query.descending {
            cur_q.max_seq = Some(next);
        } else {
            cur_q.since_seq = next;
        }
    };
    if backend_scoped {
        // Re-verify ScopeToken liveness after filtering against `metadata_backend` so a concurrent
        // epoch bump or expiry cannot return a post-revocation page.
        let _ = backend.read(StoreRead::HeadSeq)?;
    }
    Ok(page)
}

/// Returns mutable tag prefixes for `backend` (host default + Swarm mutable prefixes).
pub(crate) fn backend_mutable_tag_prefixes(backend: &dyn StoreBackend) -> Vec<String> {
    backend.mutable_tag_prefixes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_and_token_framing_match_impromptu_store_bit_for_bit() {
        for secret in [
            &[][..],
            b"short-key",
            &[0x42u8; 32],
            &[0xa5u8; 64],
            &[0x9cu8; 137],
        ] {
            for parts in [
                &[][..],
                &[b"hello".as_slice()][..],
                &[b"default".as_slice(), &[0u8], b"agent:worker1".as_slice()][..],
                &[b"a".as_slice(), b"bc".as_slice(), b"def".as_slice()][..],
            ] {
                assert_eq!(
                    hmac_sha256(secret, parts),
                    impromptu_store::hmac_sha256(secret, parts),
                    "HMAC-SHA256 drifted for secret len={}",
                    secret.len()
                );
            }
        }
        let key = [0x77u8; 32];
        for scope in [None, Some(""), Some("  "), Some("default"), Some("team-prod")] {
            for principal in ["agent:worker1", "agent:alice/helper", "human:alice"] {
                let ours = mint_swarm_auth_token(&key, scope, principal).unwrap();
                let theirs = impromptu_store::mint_store_auth_token(&key, scope, principal).unwrap();
                assert_eq!(ours, theirs);
                let verified =
                    impromptu_store::verify_store_auth_token(&key, scope, &ours).unwrap();
                assert_eq!(verified, principal);
            }
        }
        assert!(mint_swarm_auth_token(&key, None, "store").is_err());
        assert!(mint_swarm_auth_token(&key, None, "human").is_err());
        assert!(mint_swarm_auth_token(&key, None, "bare").is_err());
    }

    #[test]
    fn pure_query_visible_events_page_scoped_store_preserves_rbac_and_policy_cache() {
        use crate::store_host::{NodeVisibilityReq, SwarmStoreHost};
        use impromptu_core::state::{
            Caller, ColSpec, ColType, NodePutReq, TableSpec, STORE_MEMBERS_TABLE, STORE_PRINCIPAL,
        };
        use impromptu_store::{in_memory_store, ProtectedWrites, Store};
        use serde_json::json;
        use std::sync::Arc;

        struct BareHost;
        impl SwarmStoreHost for BareHost {}

        const ALICE: &str = "human:alice";
        const BOB: &str = "human:bob";
        const ALICE_WORKER: &str = "agent:alice--w1";
        const BOB_WORKER: &str = "agent:bob--w1";
        const SECRET: [u8; 32] = [0x5au8; 32];

        let put_req = |id: &str, tags: &[&str], body: Value| NodePutReq {
            id: Some(id.to_string()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            body,
            expected_version: None,
        };

        let store = in_memory_store();
        store.install_hook_plugin(&ProtectedWrites::default()).unwrap();
        store.set_multi_user(true).unwrap();

        let members_spec = TableSpec {
            name: STORE_MEMBERS_TABLE.into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        };
        store.backend().ensure_table_spec(&members_spec).unwrap();
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::TablePut {
                        actor: STORE_PRINCIPAL.into(),
                        table: STORE_MEMBERS_TABLE.into(),
                        pk: SqlVal::Text(ALICE.into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text(ALICE.into())),
                            ("role".into(), SqlVal::Text("owner".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                        ]),
                        silent: false,
                    },
                    CommitOp::TablePut {
                        actor: STORE_PRINCIPAL.into(),
                        table: STORE_MEMBERS_TABLE.into(),
                        pk: SqlVal::Text(BOB.into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text(BOB.into())),
                            ("role".into(), SqlVal::Text("member".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                        ]),
                        silent: false,
                    },
                ],
            )
            .unwrap();

        // Seed `policy:rbac` with an owner-only `secret:` rule so cache poisoning is caught
        // directly by `DeclarativePolicyEngine` (independent of `ProtectedWrites`).
        store
            .node_put(
                &Caller::store(),
                put_req(
                    POLICY_RBAC,
                    &["policy"],
                    json!({
                        "enabled": true,
                        "members_table": STORE_MEMBERS_TABLE,
                        "node_id_prefix_rules": {
                            "policy:": { "min_write_role": "owner" },
                            "policy:scope:": { "min_write_role": "member" },
                            "secret:": { "min_read_role": "owner", "min_write_role": "owner" }
                        }
                    }),
                ),
            )
            .unwrap();

        let alice = Caller::raw(ALICE);
        let bob = Caller::raw(BOB);
        let decl_auth = store
            .declarative_policy_read_authorizer()
            .expect("declarative policy read authorizer");
        let auth_handle = ReadAuthorizerHandle::new(Arc::clone(&decl_auth));

        // Sanity: seeded `policy:rbac` rejects a Member write to `secret:`.
        let pre_err = store
            .node_put(&bob, put_req("secret:pre", &["note"], json!({"v": 1})))
            .expect_err("seeded policy:rbac must deny member write to secret:");
        assert!(pre_err.contains("permission denied"), "{pre_err}");

        store.create_scope(&alice, "proj-a", ALICE).unwrap();
        store.create_scope(&alice, "proj-b", ALICE).unwrap();
        let a_pub = store
            .node_put(
                &alice,
                put_req("a-pub", &["note", "scope_id:proj-a"], json!({"msg": "hi"})),
            )
            .unwrap();
        store
            .node_put(
                &alice,
                put_req(
                    "a-owner-only",
                    &["note", "scope_id:proj-a", "visibility:owner_only"],
                    json!({"msg": "top-secret"}),
                ),
            )
            .unwrap();
        store
            .node_put(
                &alice,
                put_req(
                    "secret:a-rbac",
                    &["note", "scope_id:proj-a"],
                    json!({"msg": "rbac-secret"}),
                ),
            )
            .unwrap();
        store
            .node_put(
                &alice,
                put_req("b-doc", &["note", "scope_id:proj-b"], json!({"msg": "other"})),
            )
            .unwrap();

        let bind_proj_a = |actor: &str| -> Store {
            let scopes = BTreeSet::from(["proj-a".to_string()]);
            let tok = store
                .mint_scope_token(&SECRET, actor, scopes.clone(), scopes, store.now_ms() + 60_000)
                .unwrap();
            store
                .clone()
                .with_signed_scope_token(&SECRET, tok.as_str())
                .unwrap()
        };
        let alice_a = bind_proj_a(ALICE);
        let aw1_a = bind_proj_a(ALICE_WORKER);
        let bob_a = bind_proj_a(BOB);
        let bw1_a = bind_proj_a(BOB_WORKER);
        let raw = store.backend().as_ref();
        let bob_hooked = bob_a.as_hooked_backend();
        let aw1_hooked = aw1_a.as_hooked_backend();

        assert!(is_scope_bound_backend(&bob_a));
        assert!(is_scope_bound_backend(bob_hooked.as_ref()));
        assert!(!is_scope_bound_backend(&store));
        assert!(!is_scope_bound_backend(raw));

        // 1. Passing a scope-bound handle as metadata_backend (or via default SwarmStoreHost)
        //    must fail closed BEFORE touching/poisoning the shared DeclarativePolicyEngine cache.
        decl_auth.invalidate_all();
        for err in [
            pure_query_visible_events_page(
                &bob_a,
                &bob_a,
                BOB,
                Some(&auth_handle),
                &EventsPageQuery::default(),
            )
            .unwrap_err(),
            pure_query_visible_events_page(
                bob_hooked.as_ref(),
                bob_hooked.as_ref(),
                BOB,
                Some(&auth_handle),
                &EventsPageQuery::default(),
            )
            .unwrap_err(),
            BareHost
                .query_visible_events_page(
                    bob_hooked.as_ref(),
                    BOB,
                    &EventsPageQuery::default(),
                    Some(&auth_handle),
                )
                .unwrap_err(),
            BareHost
                .is_node_visible_for_principal(NodeVisibilityReq {
                    store: bob_hooked.as_ref(),
                    alias: "default",
                    caller: BOB,
                    multi_user: false,
                    is_human: true,
                    node: &a_pub,
                    fallback_authorizer: Some(&auth_handle),
                })
                .unwrap_err(),
        ] {
            assert!(err.contains("permission denied"), "{err}");
        }
        assert!(
            decl_auth.enforces_rbac(None).is_err(),
            "rejected scope-bound metadata probe must leave invalidated cache untouched"
        );

        // 2. Actor mismatch and cross-store metadata_backend mismatch fail closed.
        let actor_err = pure_query_visible_events_page(
            &bob_a,
            raw,
            ALICE,
            Some(&auth_handle),
            &EventsPageQuery::default(),
        )
        .unwrap_err();
        assert!(actor_err.contains("permission denied"), "{actor_err}");
        let other_store = in_memory_store();
        let uid_err = pure_query_visible_events_page(
            &bob_a,
            other_store.backend().as_ref(),
            BOB,
            Some(&auth_handle),
            &EventsPageQuery::default(),
        )
        .unwrap_err();
        assert!(uid_err.contains("permission denied"), "{uid_err}");

        // 3. Cold/invalidated cache with raw metadata_backend preserves RBAC, hides proj-b and
        //    owner_only/secret: nodes, and loads (never empties) the shared policy cache.
        decl_auth.invalidate_all();
        let aw1_page = pure_query_visible_events_page(
            aw1_hooked.as_ref(),
            raw,
            ALICE_WORKER,
            Some(&auth_handle),
            &EventsPageQuery::default(),
        )
        .expect("aw1 scoped events page");
        assert!(aw1_page.events.iter().any(|e| e.target.contains("a-pub")));
        assert!(aw1_page.events.iter().all(|e| {
            !e.target.contains("b-doc")
                && !e.target.contains("a-owner-only")
                && !e.target.contains("secret:a-rbac")
        }));
        assert_eq!(decl_auth.enforces_rbac(None), Ok(true));
        let post_err = store
            .node_put(&bob, put_req("secret:post", &["note"], json!({"v": 2})))
            .expect_err("shared policy cache must not be poisoned after scoped events page");
        assert!(post_err.contains("permission denied"), "{post_err}");

        // 4. Non-owner human member (both with and without authorizer) is NOT downgraded to
        //    single-user owner; `omit_payload_body` strips payload body after filtering.
        for auth in [Some(&auth_handle), None] {
            decl_auth.invalidate_all();
            let bob_page = pure_query_visible_events_page(
                &bob_a,
                raw,
                BOB,
                auth,
                &EventsPageQuery {
                    omit_payload_body: true,
                    ..Default::default()
                },
            )
            .expect("bob scoped events page");
            assert!(bob_page.events.iter().any(|e| e.target.contains("a-pub")));
            assert!(bob_page.events.iter().all(|e| {
                !e.target.contains("b-doc")
                    && !e.target.contains("a-owner-only")
                    && !e.target.contains("secret:a-rbac")
                    && e.payload.get("body").is_none()
            }));
        }

        // Descending paging with limit=1 skips withheld `secret:a-rbac` and `a-owner-only` to
        // reach `a-pub` without stalling.
        let desc_page = pure_query_visible_events_page(
            &bob_a,
            raw,
            BOB,
            Some(&auth_handle),
            &EventsPageQuery {
                descending: true,
                limit: Some(1),
                ..Default::default()
            },
        )
        .expect("bob descending page");
        assert_eq!(desc_page.events.len(), 1);
        assert!(desc_page.events[0].target.contains("a-pub"));

        // Owner sees all proj-a events including owner_only and secret:, but never proj-b.
        let alice_page = pure_query_visible_events_page(
            &alice_a,
            raw,
            ALICE,
            Some(&auth_handle),
            &EventsPageQuery::default(),
        )
        .expect("alice scoped events page");
        for want in ["a-pub", "a-owner-only", "secret:a-rbac"] {
            assert!(
                alice_page.events.iter().any(|e| e.target.contains(want)),
                "owner missing {want}"
            );
        }
        assert!(alice_page.events.iter().all(|e| !e.target.contains("b-doc")));

        // 5. Revoking human:bob in `store_members` blocks both bob and agent:bob--w1 (with and
        //    without an authorizer).
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePatch {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text(BOB.into()),
                    fields: BTreeMap::from([("status".into(), SqlVal::Text("revoked".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        for (scoped, who) in [(&bob_a, BOB), (&bw1_a, BOB_WORKER)] {
            for auth in [Some(&auth_handle), None] {
                decl_auth.invalidate_all();
                let revoked_page = pure_query_visible_events_page(
                    scoped,
                    raw,
                    who,
                    auth,
                    &EventsPageQuery::default(),
                )
                .expect("revoked caller events page");
                assert!(
                    revoked_page.events.is_empty(),
                    "revoked {who} (auth={}) must see 0 events, got {:?}",
                    auth.is_some(),
                    revoked_page.events
                );
            }
        }

        // 6. Bumping proj-a's epoch invalidates the scoped handle.
        store.bump_scope_epoch(&alice, "proj-a").unwrap();
        assert!(pure_query_visible_events_page(
            &alice_a,
            raw,
            ALICE,
            Some(&auth_handle),
            &EventsPageQuery::default(),
        )
        .is_err());
    }

    #[test]
    fn reserved_store_system_and_state_predicates_and_visibility() {
        use impromptu_core::state::{
            Caller, ColSpec, ColType, NodePutReq, TableSpec, STORE_MEMBERS_TABLE, STORE_PRINCIPAL,
        };
        use impromptu_store::in_memory_store;
        use serde_json::json;

        let rules = swarm_protected_writes_rules();
        for protected in [
            "store:meta",
            "store:owner_pin",
            " store:owner_pin ",
            "store:meta2",
            "store:",
            "system:maintenance",
            " system:maintenance\t",
        ] {
            assert!(
                rules_is_protected_node_id(&rules, protected),
                "expected {protected:?} to be protected"
            );
        }
        for unprotected in ["system:host_seal_key", "system:custom", "note:1", ""] {
            assert!(
                !rules_is_protected_node_id(&rules, unprotected),
                "expected {unprotected:?} not to be protected by rules_is_protected_node_id"
            );
        }

        let store = in_memory_store();
        store.set_multi_user(true).unwrap();
        store
            .backend()
            .ensure_table_spec(&TableSpec {
                name: STORE_MEMBERS_TABLE.into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
        let mk_member = |principal: &str, role: &str| CommitOp::TablePut {
            actor: STORE_PRINCIPAL.into(),
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text(principal.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(principal.into())),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text("active".into())),
            ]),
            silent: false,
        };
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    mk_member("human:alice", "owner"),
                    mk_member("human:bob", "member"),
                    mk_member("human:carol", "admin"),
                ],
            )
            .unwrap();
        for id in ["store:owner_pin", "store:meta2", "pub-note"] {
            store
                .node_put(
                    &Caller::store(),
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec!["note".into()],
                        body: json!({ "v": 1 }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        // Delete `store:meta2` so `event_is_visible_pure` also exercises the ID guard directly
        // without relying on a live `node_get` fallback.
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::DeleteNode {
                    id: "store:meta2".into(),
                    actor: STORE_PRINCIPAL.into(),
                }],
            )
            .unwrap();

        let raw = store.backend().as_ref();
        let pin = raw.node_get("store:owner_pin").unwrap().expect("store:owner_pin");
        for who in ["human:bob", "human:carol", "agent:alice--w1", "agent:lead"] {
            assert!(
                !pure_is_node_visible_for_principal(raw, who, true, &pin, None).unwrap(),
                "store:owner_pin must be hidden from {who}"
            );
            let page =
                pure_query_visible_events_page(raw, raw, who, None, &EventsPageQuery::default())
                    .unwrap();
            assert!(page.events.iter().any(|e| e.target == "pub-note"), "{who} sees pub-note");
            assert!(
                page.events
                    .iter()
                    .all(|e| !e.target.starts_with("store:")),
                "store:* events must be hidden from {who}: {:?}",
                page.events
            );
        }
        for who in ["human:alice", STORE_PRINCIPAL] {
            assert!(
                pure_is_node_visible_for_principal(raw, who, true, &pin, None).unwrap(),
                "store:owner_pin must stay visible to {who}"
            );
            let page =
                pure_query_visible_events_page(raw, raw, who, None, &EventsPageQuery::default())
                    .unwrap();
            assert!(
                page.events.iter().any(|e| e.target == "store:owner_pin"),
                "{who} must see store:owner_pin event"
            );
            assert!(
                page.events.iter().any(|e| e.target == "store:meta2"),
                "{who} must see deleted store:meta2 event"
            );
        }
        // SingleUser also hides `store:owner_pin` from agents while allowing human and store.
        let su = in_memory_store();
        let su_raw = su.backend().as_ref();
        assert!(!pure_is_node_visible_for_principal(su_raw, "agent:lead", false, &pin, None).unwrap());
        assert!(pure_is_node_visible_for_principal(su_raw, "human:owner", false, &pin, None).unwrap());
        assert!(pure_is_node_visible_for_principal(su_raw, STORE_PRINCIPAL, false, &pin, None).unwrap());
    }
}


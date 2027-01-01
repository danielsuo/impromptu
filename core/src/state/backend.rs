//! Pure 6-primitive [`StoreBackend`] / [`StoreClient`] traits, CAS/idempotency/merge-patch
//! helpers, and backend-agnostic cursor-pagination fallbacks (zero I/O, zero `async-trait`).

use super::orm::{is_builtin_store_table, validate_sql_ident, SqlVal, TableSchema, TableSpec};
pub use super::wire::*;
use crate::RefFut;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

const MAX_MERGE_PATCH_DEPTH: usize = 32;
const MAX_STORE_REL_PATH_LEN: usize = 512;
const MAX_STORE_SIBLING_NAME_LEN: usize = 128;
const MAX_STORE_REL_PATH_COMPONENTS: usize = 16;

pub type CommitAuthResolveFn =
    Arc<dyn Fn(&dyn StoreBackend, &str) -> Result<Option<CommitCallerAuth>, String> + Send + Sync>;

#[derive(Clone)]
pub struct CommitAuthResolver(pub CommitAuthResolveFn);

impl CommitAuthResolver {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(&dyn StoreBackend, &str) -> Result<Option<CommitCallerAuth>, String>
            + Send
            + Sync
            + 'static,
    {
        Self(Arc::new(f))
    }

    pub fn resolve(
        &self,
        backend: &dyn StoreBackend,
        principal: &str,
    ) -> Result<Option<CommitCallerAuth>, String> {
        (self.0)(backend, principal)
    }
}

pub fn validate_client_op_id(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > MAX_CLIENT_OP_ID_LEN {
        return Err(format!(
            "invalid client_op_id: length must be 1..={MAX_CLIENT_OP_ID_LEN} bytes (got {})",
            raw.len()
        ));
    }
    if matches!(raw, "." | "..") {
        return Err("invalid client_op_id: '.' and '..' are reserved path segments".into());
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(
            "invalid client_op_id: only ASCII [A-Za-z0-9._:-] characters are allowed".into(),
        );
    }
    Ok(raw.to_string())
}

pub fn validate_boot_id(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_CLIENT_OP_ID_LEN || t != raw {
        return Err(format!(
            "invalid boot_id: length must be 1..={MAX_CLIENT_OP_ID_LEN} non-whitespace ASCII bytes"
        ));
    }
    if !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("invalid boot_id: must contain only printable non-whitespace ASCII".into());
    }
    Ok(raw.to_string())
}

pub fn validate_request_hash(raw: &str) -> Result<String, String> {
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid request_hash: expected 64-character hex SHA-256".into());
    }
    Ok(raw.to_ascii_lowercase())
}

pub fn is_valid_store_uid(raw: &str) -> bool {
    raw.len() == 32 && raw.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn write_canonical_json(val: &Value, hasher: &mut Sha256) {
    match val {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            hasher.update(b"{");
            for (idx, k) in keys.into_iter().enumerate() {
                if idx > 0 {
                    hasher.update(b",");
                }
                if let Ok(enc_k) = serde_json::to_string(k) {
                    hasher.update(enc_k.as_bytes());
                }
                hasher.update(b":");
                write_canonical_json(&map[k], hasher);
            }
            hasher.update(b"}");
        }
        Value::Array(items) => {
            hasher.update(b"[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    hasher.update(b",");
                }
                write_canonical_json(item, hasher);
            }
            hasher.update(b"]");
        }
        other => {
            if let Ok(enc) = serde_json::to_string(other) {
                hasher.update(enc.as_bytes());
            }
        }
    }
}

pub fn sha256_hex_json(val: &Value) -> String {
    let mut hasher = Sha256::new();
    write_canonical_json(val, &mut hasher);
    hex_encode(&hasher.finalize())
}

pub fn compute_commit_request_hash(
    preconditions: &[Precondition],
    ops: &[CommitOp],
    extra_hash: Option<&str>,
) -> String {
    let canonical = match extra_hash {
        Some(extra) => json!({ "preconditions": preconditions, "ops": ops, "extra": extra }),
        None => json!({ "preconditions": preconditions, "ops": ops }),
    };
    sha256_hex_json(&canonical)
}

pub fn encode_bounded_commit_outcome(res: &CommitResult) -> String {
    let mut clean = res.clone();
    clean.deduped = false;
    clean.outcome_truncated = false;
    if let Ok(full) = serde_json::to_string(&clean) {
        if full.len() <= OP_DEDUPE_MAX_OUTCOME_BYTES {
            return full;
        }
    }
    let compact = CommitResult {
        nodes: clean
            .nodes
            .into_iter()
            .map(|mut n| {
                n.body = json!({});
                n
            })
            .collect(),
        edges: clean.edges,
        table_rows: Vec::new(),
        deleted_rows: clean.deleted_rows,
        events: clean
            .events
            .into_iter()
            .map(|mut e| {
                e.payload = json!({});
                e
            })
            .collect(),
        head_seq: clean.head_seq,
        client_op_id: clean.client_op_id,
        deduped: false,
        outcome_truncated: true,
    };
    if let Ok(s) = serde_json::to_string(&compact) {
        if s.len() <= OP_DEDUPE_MAX_OUTCOME_BYTES {
            return s;
        }
    }
    json!({
        "nodes": [],
        "edges": [],
        "table_rows": [],
        "deleted_rows": [],
        "events": [],
        "head_seq": res.head_seq,
        "client_op_id": res.client_op_id,
        "outcome_truncated": true,
    })
    .to_string()
}

pub fn decode_commit_outcome(raw: &str, seq: u64, client_op_id: &str) -> CommitResult {
    let mut res: CommitResult = serde_json::from_str(raw).unwrap_or_else(|_| CommitResult {
        head_seq: seq,
        client_op_id: Some(client_op_id.to_string()),
        ..Default::default()
    });
    if res.head_seq == 0 && seq > 0 {
        res.head_seq = seq;
    }
    res.client_op_id = Some(client_op_id.to_string());
    res.deduped = true;
    res
}

pub fn encode_bounded_op_outcome(val: &Value) -> String {
    if let Ok(s) = serde_json::to_string(val) {
        if s.len() <= OP_DEDUPE_MAX_OUTCOME_BYTES {
            return s;
        }
    }
    json!({ "truncated": true }).to_string()
}

pub fn op_lease_expires_at(server_now_ms: i64) -> i64 {
    server_now_ms.saturating_add(OP_DEDUPE_LEASE_TTL_MS)
}

pub fn resolve_op_status(
    stored: OpStatusKind,
    lease_expires_at_ms: Option<i64>,
    server_now_ms: i64,
) -> OpStatusKind {
    if stored == OpStatusKind::Pending {
        match lease_expires_at_ms {
            Some(exp) if exp > 0 && server_now_ms < exp => OpStatusKind::Pending,
            _ => OpStatusKind::Unknown,
        }
    } else {
        stored
    }
}

pub fn validate_lease_fence_args(lease_key: &str, fencing_token: u64) -> Result<&str, CommitError> {
    let key = validate_id("lease_key", lease_key).map_err(CommitError::Validation)?;
    if key.strip_prefix("lease:").is_none_or(str::is_empty) {
        return Err(CommitError::Validation(format!(
            "lease_key '{key}' must start with 'lease:' and include a non-empty key"
        )));
    }
    if fencing_token == 0 {
        return Err(CommitError::Validation("fencing_token must be >= 1".into()));
    }
    Ok(key)
}

pub fn verify_lease_fence(
    lease_key: &str,
    fencing_token: u64,
    active_node: Option<(&[String], &Value)>,
    server_now_ms: i64,
) -> Result<(), CommitError> {
    let key = validate_lease_fence_args(lease_key, fencing_token)?;
    let Some((tags, body)) = active_node else {
        return Err(CommitError::PreconditionFailed(format!(
            "lease '{key}' is missing or deleted"
        )));
    };
    if !tags.iter().any(|t| t == LEASE_NODE_TAG) {
        return Err(CommitError::PreconditionFailed(format!(
            "node '{key}' is missing required '{LEASE_NODE_TAG}' tag"
        )));
    }
    if tags.iter().any(|t| t == LEASE_COMPLETED_TAG) {
        return Err(CommitError::PreconditionFailed(format!(
            "lease '{key}' is already completed"
        )));
    }
    let Some(obj) = body.as_object() else {
        return Err(CommitError::PreconditionFailed(format!(
            "lease '{key}' body must be a JSON object"
        )));
    };
    let actual_token = obj.get("fencing_token").and_then(Value::as_u64).ok_or_else(|| {
        CommitError::PreconditionFailed(format!("lease '{key}' has invalid fencing_token"))
    })?;
    if actual_token != fencing_token {
        return Err(CommitError::PreconditionFailed(format!(
            "lease '{key}' fencing_token mismatch: expected {fencing_token}, actual {actual_token}"
        )));
    }
    let holder_principal = obj
        .get("holder_principal")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CommitError::PreconditionFailed(format!("lease '{key}' has empty holder_principal"))
        })?;
    if key.starts_with(STORE_LEASE_PREFIX) && holder_principal != STORE_PRINCIPAL {
        return Err(CommitError::PreconditionFailed(format!(
            "lease '{key}' holder_principal '{holder_principal}' is not '{STORE_PRINCIPAL}'"
        )));
    }
    let has_boot = obj
        .get("holder_boot_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_boot {
        return Err(CommitError::PreconditionFailed(format!(
            "lease '{key}' is released (empty holder_boot_id)"
        )));
    }
    let expires_at_ms = obj.get("expires_at_ms").and_then(Value::as_i64).ok_or_else(|| {
        CommitError::PreconditionFailed(format!("lease '{key}' has invalid expires_at_ms"))
    })?;
    if expires_at_ms <= 0 || server_now_ms >= expires_at_ms {
        return Err(CommitError::PreconditionFailed(format!(
            "lease '{key}' expired (expires_at_ms={expires_at_ms}, now_ms={server_now_ms})"
        )));
    }
    Ok(())
}

fn validate_merge_patch_depth(val: &Value, depth: usize) -> Result<(), String> {
    if depth > MAX_MERGE_PATCH_DEPTH {
        return Err(format!(
            "patch_node exceeds maximum nesting depth of {MAX_MERGE_PATCH_DEPTH}"
        ));
    }
    if let Value::Object(map) = val {
        for v in map.values() {
            validate_merge_patch_depth(v, depth + 1)?;
        }
    }
    Ok(())
}

fn merge_patch_inner(
    target: &mut serde_json::Map<String, Value>,
    patch: &serde_json::Map<String, Value>,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_MERGE_PATCH_DEPTH {
        return Err(format!(
            "patch_node exceeds maximum nesting depth of {MAX_MERGE_PATCH_DEPTH}"
        ));
    }
    for (k, v) in patch {
        if v.is_null() {
            target.remove(k);
        } else if let Value::Object(sub_patch) = v {
            match target.get_mut(k) {
                Some(Value::Object(sub_target)) => {
                    merge_patch_inner(sub_target, sub_patch, depth + 1)?;
                }
                _ => {
                    let mut fresh = serde_json::Map::new();
                    merge_patch_inner(&mut fresh, sub_patch, depth + 1)?;
                    target.insert(k.clone(), Value::Object(fresh));
                }
            }
        } else {
            target.insert(k.clone(), v.clone());
        }
    }
    Ok(())
}

pub fn apply_json_merge_patch(target: &mut Value, patch: &Value) -> Result<(), String> {
    let Some(patch_map) = patch.as_object() else {
        return Err("patch_node requires a JSON object patch".into());
    };
    let Some(target_map) = target.as_object_mut() else {
        return Err("patch_node target body must be a JSON object".into());
    };
    merge_patch_inner(target_map, patch_map, 0)
}

pub fn has_create_if_absent_node_pre(pre: &[Precondition], id: &str) -> bool {
    let target = id.trim();
    pre.iter().any(
        |p| matches!(p, Precondition::NodeVersion { id: pid, expected: 0 } if pid.trim() == target),
    )
}

pub fn validate_snapshot_reads(reads: &[StoreRead]) -> Result<(), String> {
    if reads.len() > MAX_SNAPSHOT_READS {
        return Err(format!(
            "snapshot read count {} exceeds maximum {MAX_SNAPSHOT_READS}",
            reads.len()
        ));
    }
    if reads.iter().any(|r| matches!(r, StoreRead::Snapshot { .. })) {
        return Err("nested StoreRead::Snapshot is not allowed".into());
    }
    Ok(())
}

fn serialized_json_fits(val: &Value, max_bytes: usize) -> bool {
    serde_json::to_vec(val).is_ok_and(|bytes| bytes.len() <= max_bytes)
}

pub fn node_put_event_payload(
    id: &str,
    tags: &[String],
    owner: &str,
    version: u64,
    body: &Value,
) -> Value {
    let mut obj = serde_json::Map::from_iter([
        ("id".into(), json!(id)),
        ("tags".into(), json!(tags)),
        ("owner".into(), json!(owner)),
        ("version".into(), json!(version)),
    ]);
    if let Some(v) = opt_trimmed_str(body["title"].as_str()) {
        obj.insert("title".into(), json!(v));
    }
    if let Some(v) = tags
        .iter()
        .find_map(|t| t.strip_prefix("status:").filter(|s| !s.is_empty()))
        .or_else(|| opt_trimmed_str(body["status"].as_str()))
    {
        obj.insert("status".into(), json!(v));
    }
    if serialized_json_fits(body, MAX_NODE_PUT_INLINE_BODY_BYTES) {
        obj.insert("body".into(), body.clone());
    } else {
        obj.insert("body_omitted".into(), json!(true));
    }
    Value::Object(obj)
}

pub fn node_tags_delta_payload(
    id: &str,
    delta: &[String],
    tags: &[String],
    version: u64,
) -> Value {
    json!({ "id": id, "delta": delta, "tags": tags, "version": version })
}

pub fn id_event_payload(id: &str, version: Option<u64>) -> Value {
    match version {
        Some(v) => json!({ "id": id, "version": v }),
        None => json!({ "id": id }),
    }
}

pub fn node_deleted_payload(
    id: &str,
    version: Option<u64>,
    tags: &[String],
    owner: &str,
    body: &Value,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(id));
    if let Some(v) = version {
        obj.insert("version".into(), json!(v));
    }
    obj.insert("tags".into(), json!(tags));
    obj.insert("owner".into(), json!(owner));
    obj.insert("visibility".into(), json!(node_visibility_markers(tags, body)));
    if let Some(ch) = tags
        .iter()
        .find_map(|t| {
            t.trim()
                .strip_prefix("channel:")
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| opt_trimmed_str(body.get("channel").and_then(Value::as_str)))
    {
        obj.insert("channel".into(), json!(ch));
    }
    Value::Object(obj)
}

pub fn edge_event_payload(src: &str, dst: &str, kind: &str) -> Value {
    if kind.is_empty() {
        json!({ "src": src, "dst": dst })
    } else {
        json!({ "src": src, "dst": dst, "kind": kind })
    }
}

pub fn table_event_payload(
    table: &str,
    pk: &SqlVal,
    version: Option<u64>,
    fields: Option<&[&str]>,
) -> Value {
    let mut obj = serde_json::Map::from_iter([
        ("table".into(), json!(table)),
        ("pk".into(), json!(pk.display_key())),
    ]);
    if let Some(v) = version {
        obj.insert("version".into(), json!(v));
    }
    if let Some(fs) = fields {
        obj.insert("fields".into(), json!(fs));
    }
    Value::Object(obj)
}

pub fn table_event_target(table: &str, pk: &SqlVal) -> String {
    format!("{table}:{}", pk.display_key())
}

fn validate_table_pk_val(table: &str, pk: &SqlVal) -> Result<(), CommitError> {
    match pk {
        SqlVal::Text(s) => {
            validate_non_empty("table pk", s).map(|_| ()).map_err(CommitError::Validation)
        }
        SqlVal::Int(_) => Ok(()),
        other => Err(CommitError::Validation(format!(
            "table '{table}' primary key must be Text or Int, got {other:?}"
        ))),
    }
}

pub fn validate_commit_inputs(pre: &[Precondition], ops: &[CommitOp]) -> Result<(), CommitError> {
    let vid = |f, r: &str| validate_id(f, r).map(|_| ()).map_err(CommitError::Validation);
    let vne = |f, r: &str| validate_non_empty(f, r).map(|_| ()).map_err(CommitError::Validation);
    let vsql = |f, r: &str| validate_sql_ident(f, r).map(|_| ()).map_err(CommitError::Validation);
    let vo = |f, o: &Option<String>| o.as_deref().map_or(Ok(()), |s| vid(f, s));
    let vtags = |ts: &[String]| normalize_tags(ts).map(|_| ()).map_err(CommitError::Validation);
    for p in pre {
        match p {
            Precondition::NodeVersion { id, .. } => vid("id", id)?,
            Precondition::EdgeExists { src: id, kind, .. } => {
                vid("id", id)?;
                validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            }
            Precondition::TableVersion { table, pk, .. } => {
                vsql("table", table)?;
                validate_table_pk_val(table, pk)?;
            }
        }
    }
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, owner, .. } => {
                vo("node id", id)?;
                vtags(tags)?;
                if owner != OMITTED_ACTOR {
                    vid("owner", owner)?;
                }
            }
            CommitOp::PatchNode { id, patch, actor } => {
                vid("id", id)?;
                if !patch.is_object() {
                    return Err(CommitError::Validation(format!(
                        "patch_node on '{id}' requires a JSON object patch"
                    )));
                }
                validate_merge_patch_depth(patch, 0).map_err(CommitError::Validation)?;
                if actor != OMITTED_ACTOR {
                    vid("actor", actor)?;
                }
            }
            CommitOp::DeleteNode { id, actor } => {
                vid("id", id)?;
                vid("actor", actor)?;
            }
            CommitOp::AddTags { id, tags, actor } | CommitOp::RemoveTags { id, tags, actor } => {
                vid("id", id)?;
                if tags.is_empty() {
                    return Err(CommitError::Validation(
                        "tag mutation requires at least one tag".into(),
                    ));
                }
                vtags(tags)?;
                vid("actor", actor)?;
            }
            CommitOp::PutEdge { actor, src: id, kind, .. } => {
                vid("id", id)?;
                vid("actor", actor)?;
                validate_put_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            }
            CommitOp::DeleteEdge { actor, src: id, kind, .. } => {
                vid("id", id)?;
                vid("actor", actor)?;
                validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            }
            CommitOp::EmitEvent { kind, actor, target, .. } => {
                vne("event kind", kind)?;
                vid("actor", actor)?;
                vne("target", target)?;
            }
            CommitOp::TablePut { table, pk, values, actor, .. } => {
                vsql("table", table)?;
                validate_table_pk_val(table, pk)?;
                vid("actor", actor)?;
                for col in values.keys() {
                    vsql("column", col)?;
                }
            }
            CommitOp::TablePatch { table, pk, fields, actor, .. } => {
                vsql("table", table)?;
                validate_table_pk_val(table, pk)?;
                vid("actor", actor)?;
                if fields.is_empty() {
                    return Err(CommitError::Validation(format!(
                        "table_patch on '{table}' requires at least one field"
                    )));
                }
                for col in fields.keys() {
                    vsql("column", col)?;
                }
            }
            CommitOp::TableDelete { table, pk, actor, .. } => {
                vsql("table", table)?;
                validate_table_pk_val(table, pk)?;
                vid("actor", actor)?;
            }
        }
    }
    Ok(())
}

/// Validates a canonical commit caller/actor principal unconditionally for all `N`,
/// rejecting empty, [`OMITTED_ACTOR`], and bare `"human"` (case-insensitively)
/// while allowing explicit canonical `human:<id>` (including `human:owner`),
/// `agent:<id>`, and `store` (ADR 0001 §4.1).
pub fn validate_caller_principal(field: &str, raw: &str) -> Result<String, CommitError> {
    let t = raw.trim();
    if t.is_empty() || t == OMITTED_ACTOR {
        return Err(CommitError::PermissionDenied(format!(
            "permission denied: {field} is required"
        )));
    }
    if t.eq_ignore_ascii_case("human") {
        return Err(CommitError::PermissionDenied(format!(
            "permission denied: bare 'human' {field} is forbidden"
        )));
    }
    canonical_caller_principal(t).map_err(CommitError::Validation)
}

// Phase 1b deletion: legacy multi-user principal validator that additionally
// forbids `DEFAULT_HUMAN_PRINCIPAL`; replace with `validate_caller_principal`.
pub fn validate_multi_user_principal(field: &str, raw: &str) -> Result<String, CommitError> {
    let t = raw.trim();
    if t.is_empty() || t == OMITTED_ACTOR {
        return Err(CommitError::PermissionDenied(format!(
            "permission denied: {field} is required on multi-user store"
        )));
    }
    if t.eq_ignore_ascii_case("human") {
        return Err(CommitError::PermissionDenied(format!(
            "permission denied: bare 'human' {field} is forbidden on multi-user store"
        )));
    }
    if t.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Err(CommitError::PermissionDenied(format!(
            "permission denied: default '{DEFAULT_HUMAN_PRINCIPAL}' {field} is forbidden on multi-user store"
        )));
    }
    canonical_caller_principal(t).map_err(CommitError::Validation)
}

pub fn validate_multi_user_commit(caller: Option<&str>, ops: &[CommitOp]) -> Result<(), CommitError> {
    let has_valid_caller = match caller {
        Some(c) => {
            validate_multi_user_principal("caller", c)?;
            true
        }
        None => false,
    };
    for op in ops {
        match op {
            CommitOp::PutNode { id, owner, .. } => {
                if id.is_some() && owner == OMITTED_ACTOR && has_valid_caller {
                    continue;
                }
                validate_multi_user_principal("owner", owner)?;
            }
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => {
                validate_multi_user_principal("actor", actor)?;
            }
        }
    }
    Ok(())
}

pub fn effective_fallback_caller(caller: &str) -> &str {
    let t = caller.trim();
    if t.is_empty() || t == OMITTED_ACTOR {
        DEFAULT_HUMAN_PRINCIPAL
    } else {
        caller
    }
}

pub fn stamp_ops_for_caller(caller: &str, ops: &[CommitOp]) -> Vec<CommitOp> {
    let c = caller.trim();
    let is_same_bare_agent = |s: &str| {
        let t = s.trim();
        !t.is_empty()
            && t != "human"
            && t != STORE_PRINCIPAL
            && c.strip_prefix("agent:") == Some(t)
    };
    let f = |s: &str| {
        if s == OMITTED_ACTOR || is_same_bare_agent(s) {
            c.to_string()
        } else {
            s.to_string()
        }
    };
    ops.iter()
        .map(|op| match op {
            CommitOp::PutNode { id, tags, owner, body } => CommitOp::PutNode {
                id: id.clone(),
                tags: tags.clone(),
                owner: if (owner == OMITTED_ACTOR && id.is_none()) || is_same_bare_agent(owner) {
                    c.to_string()
                } else {
                    owner.clone()
                },
                body: body.clone(),
            },
            CommitOp::PatchNode { id, patch, actor } => CommitOp::PatchNode {
                id: id.clone(),
                patch: patch.clone(),
                actor: f(actor),
            },
            CommitOp::DeleteNode { id, actor } => {
                CommitOp::DeleteNode { id: id.clone(), actor: f(actor) }
            }
            CommitOp::AddTags { id, tags, actor } => {
                CommitOp::AddTags { id: id.clone(), tags: tags.clone(), actor: f(actor) }
            }
            CommitOp::RemoveTags { id, tags, actor } => {
                CommitOp::RemoveTags { id: id.clone(), tags: tags.clone(), actor: f(actor) }
            }
            CommitOp::PutEdge { actor, src, dst, kind } => CommitOp::PutEdge {
                actor: f(actor),
                src: src.clone(),
                dst: dst.clone(),
                kind: kind.clone(),
            },
            CommitOp::DeleteEdge { actor, src, dst, kind } => CommitOp::DeleteEdge {
                actor: f(actor),
                src: src.clone(),
                dst: dst.clone(),
                kind: kind.clone(),
            },
            CommitOp::EmitEvent { kind, actor, target, payload } => CommitOp::EmitEvent {
                kind: kind.clone(),
                actor: f(actor),
                target: target.clone(),
                payload: payload.clone(),
            },
            CommitOp::TablePut { table, pk, values, actor, silent } => CommitOp::TablePut {
                table: table.clone(),
                pk: pk.clone(),
                values: values.clone(),
                actor: f(actor),
                silent: *silent,
            },
            CommitOp::TablePatch { table, pk, fields, actor, silent } => CommitOp::TablePatch {
                table: table.clone(),
                pk: pk.clone(),
                fields: fields.clone(),
                actor: f(actor),
                silent: *silent,
            },
            CommitOp::TableDelete { table, pk, actor, silent } => CommitOp::TableDelete {
                table: table.clone(),
                pk: pk.clone(),
                actor: f(actor),
                silent: *silent,
            },
        })
        .collect()
}

pub fn resolve_put_node_owner<'a>(
    raw_owner: &'a str,
    caller: &'a str,
    existing_owner: Option<&'a str>,
) -> &'a str {
    if raw_owner == OMITTED_ACTOR {
        existing_owner.unwrap_or(caller)
    } else {
        raw_owner
    }
}

fn dec<T: DeserializeOwned>(raw: &str, l: &str) -> Result<T, String> {
    serde_json::from_str(raw).map_err(|e| format!("invalid {l}: {e}"))
}

pub fn build_node(
    (id, tags_json, owner, body, v, updated_at, deleted): (
        String,
        String,
        String,
        String,
        i64,
        i64,
        bool,
    ),
) -> Result<Node, String> {
    let raw_tags: Vec<String> = if tags_json.trim().is_empty() {
        Vec::new()
    } else {
        dec(&tags_json, "node tags")?
    };
    let tags = normalize_tags(raw_tags)?;
    Ok(Node {
        id,
        tags,
        owner,
        body: dec(&body, "node body")?,
        version: v.max(0) as u64,
        updated_at,
        deleted,
    })
}

pub fn build_event(
    (seq, kind, actor, target, p, created_at): (i64, String, String, String, String, i64),
) -> Result<StoreEvent, String> {
    build_event_with_op_id((seq, kind, actor, target, p, created_at, None))
}

pub fn build_event_with_op_id(
    (seq, kind, actor, target, p, created_at, client_op_id): (
        i64,
        String,
        String,
        String,
        String,
        i64,
        Option<String>,
    ),
) -> Result<StoreEvent, String> {
    Ok(StoreEvent {
        seq: seq.max(0) as u64,
        kind,
        actor,
        target,
        payload: dec(&p, "event payload")?,
        created_at,
        client_op_id: client_op_id.filter(|s| !s.is_empty()),
    })
}

/// Core 6-primitive Store backend contract (`Node`, `Edge`, `StoreEvent`, `TableSpec`, `Lease`, `Blob`).
pub trait StoreBackend: Send + Sync {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String>;
    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        let _ = spec;
        Err("ensure_table_spec not supported by backend".into())
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError>;
    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        if let Some(ref raw_id) = meta.client_op_id {
            validate_client_op_id(raw_id).map_err(CommitError::Validation)?;
            return Err(CommitError::Backend(
                "client_op_id deduplication is not supported by this backend".into(),
            ));
        }
        self.commit_as_caller(caller, preconditions, ops, &meta.delegated_tags)
    }
    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        let _ = (caller, delegated_tags);
        self.commit(preconditions, ops)
    }
    fn lookup_commit_dedupe(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        Ok(None)
    }
    fn reserve_op(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _boot_id: &str,
        _request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        Err(CommitError::Backend("op reservation is not supported by this backend".into()))
    }
    fn renew_op(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        Err(CommitError::Backend("op renewal is not supported by this backend".into()))
    }
    fn complete_op(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _boot_id: &str,
        _completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        Err(CommitError::Backend("op completion is not supported by this backend".into()))
    }
    fn fail_op_unknown(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        Err(CommitError::Backend("op status update is not supported by this backend".into()))
    }
    fn op_status(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        Err("op status lookup is not supported by this backend".into())
    }
    fn prune_events_through(&self, _through_seq: u64) -> Result<u64, String> {
        Err("prune_events_through is not supported by this backend".into())
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String>;
    fn active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, String> {
        default_active_nodes_page(self, after_id, limit)
    }
    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        default_query_tagged_page(self, req)
    }
    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        default_query_incoming_tree(self, req)
    }
    fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        default_query_events_page(self, req)
    }
    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.try_read_table_spec(&TableSpec::from(schema), req)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        let _ = spec;
        match self.read(req) {
            Ok(res) => Ok(Some(res)),
            Err(e) if e.contains("is not registered") => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        let _ = validate_table_revs_request(tables)?;
        Ok(None)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription;
    fn subscribe_all(&self) -> StoreSubscription;
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription {
        let _ = filter;
        match handles {
            Some(hs) => self.subscribe(hs),
            None => self.subscribe_all(),
        }
    }
    fn deleted_node_tags(&self, _id: &str) -> Option<Vec<String>> {
        None
    }
    fn isolate_edge_kind(&self, _kind: &str) {}
    fn isolated_edge_kinds(&self) -> Vec<String> {
        Vec::new()
    }
    fn path(&self) -> Option<&Path> {
        None
    }
    fn now_ms(&self) -> i64 {
        epoch_now_ms()
    }
    fn after_cursor(&self) -> Result<u64, String> {
        match self.read(StoreRead::AfterCursor)? {
            StoreReadResult::AfterCursor(seq) => Ok(seq),
            other => Err(format!("unexpected AfterCursor result: {other:?}")),
        }
    }
    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        let _ = seq;
        Ok(0)
    }
    fn advance_after_cursor_fenced(
        &self,
        _seq: u64,
        _lease_key: &str,
        _fencing_token: u64,
    ) -> Result<u64, CommitError> {
        Err(CommitError::Backend(
            "advance_after_cursor_fenced is not supported by this backend".into(),
        ))
    }
    fn is_distributed(&self) -> bool {
        false
    }
    fn is_remote_rpc(&self) -> bool {
        false
    }
    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        let _ = (known_tables, req);
        Err("store/simulate_scratch is not supported by this backend".into())
    }
    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        let _ = (known_tables, req);
        Err("store/simulate_scratch (empty) is not supported by this backend".into())
    }
    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        let _ = (path, action);
        Err("store/file_action is not supported by this backend".into())
    }
    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        let _ = filename;
        Ok(None)
    }
    fn drop_table(&self, table: &str) -> Result<bool, String> {
        let _ = validate_droppable_table(table)?;
        Ok(false)
    }
    fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        let _ = req;
        Err("store/export is not supported by this backend".into())
    }
    fn cancel_reconnect(&self) {}
    fn mutable_tag_prefixes(&self) -> Vec<String> {
        super::host_protected_writes_rules().mutable_tag_prefixes
    }
    fn explicit_caller(&self) -> Option<Caller> {
        None
    }
}

/// Pure scratch-commit simulation callback registered by a host store engine so standalone
/// [`StoreBackend`] packages can serve `simulate_scratch{,_empty}` without depending on a
/// sibling store package.
pub type ScratchSimulatorFn = fn(
    source: Option<&dyn StoreBackend>,
    known_tables: &[TableSpec],
    req: &ScratchCommitRequest,
) -> Result<ScratchCommitResponse, String>;

static SCRATCH_SIMULATOR: std::sync::OnceLock<ScratchSimulatorFn> = std::sync::OnceLock::new();

/// Registers the process-wide pure scratch-commit simulator (idempotent; first registration wins).
pub fn register_scratch_simulator(sim: ScratchSimulatorFn) {
    let _ = SCRATCH_SIMULATOR.set(sim);
}

/// Returns `true` if a [`ScratchSimulatorFn`] has been registered in this process.
pub fn has_registered_scratch_simulator() -> bool {
    SCRATCH_SIMULATOR.get().is_some()
}

/// Runs `req` via the registered [`ScratchSimulatorFn`], returning a clean unsupported error
/// when no scratch simulator is registered in this process.
pub fn simulate_scratch_with_registered(
    source: Option<&dyn StoreBackend>,
    known_tables: &[TableSpec],
    req: &ScratchCommitRequest,
) -> Result<ScratchCommitResponse, String> {
    match SCRATCH_SIMULATOR.get() {
        Some(sim) => sim(source, known_tables, req),
        None => Err(match source {
            Some(_) => "store/simulate_scratch is not supported by this backend".into(),
            None => "store/simulate_scratch (empty) is not supported by this backend".into(),
        }),
    }
}

/// Async pure-`core` client contract over `Store` using [`crate::RefFut`] (zero `async-trait`).
pub trait StoreClient: Send + Sync {
    fn read<'a>(&'a self, req: StoreRead) -> RefFut<'a, Result<StoreReadResult, String>>;
    fn commit<'a>(
        &'a self,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
    ) -> RefFut<'a, Result<CommitResult, CommitError>>;
    fn commit_with_meta<'a>(
        &'a self,
        caller: &'a str,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        meta: &'a CommitMeta,
    ) -> RefFut<'a, Result<CommitResult, CommitError>>;
    fn ensure_table_spec<'a>(&'a self, spec: &'a TableSpec) -> RefFut<'a, Result<(), String>>;
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription;
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription;

    fn node_get<'a>(&'a self, id: &'a str) -> RefFut<'a, Result<Option<Node>, String>> {
        let id = id.to_string();
        Box::pin(async move {
            match self.read(StoreRead::Node { id }).await? {
                StoreReadResult::Node(n) => Ok(n),
                other => Err(format!("unexpected Node result: {other:?}")),
            }
        })
    }

    fn nodes_query<'a>(&'a self, query: NodeQuery) -> RefFut<'a, Result<Vec<Node>, String>> {
        Box::pin(async move {
            let req = StoreRead::Nodes {
                owner: query.owner,
                tags: query.tags,
                any_tags: query.any_tags,
                exclude_tags: query.exclude_tags,
                order_by: None,
                limit: query.limit,
            };
            match self.read(req).await? {
                StoreReadResult::Nodes(ns) => Ok(ns),
                other => Err(format!("unexpected Nodes result: {other:?}")),
            }
        })
    }

    fn edges_list<'a>(
        &'a self,
        src: Option<String>,
        dst: Option<String>,
        kind: Option<String>,
    ) -> RefFut<'a, Result<Vec<Edge>, String>> {
        Box::pin(async move {
            match self.read(StoreRead::Edges { src, dst, kind }).await? {
                StoreReadResult::Edges(es) => Ok(es),
                other => Err(format!("unexpected Edges result: {other:?}")),
            }
        })
    }

    fn now_ms(&self) -> i64 {
        epoch_now_ms()
    }
}

/// Adapter exposing any [`StoreBackend`] through [`StoreClient`].
#[derive(Clone)]
pub struct StoreBackendClient(pub Arc<dyn StoreBackend>);

impl StoreBackendClient {
    pub fn new(backend: Arc<dyn StoreBackend>) -> Self {
        Self(backend)
    }

    pub fn backend(&self) -> &Arc<dyn StoreBackend> {
        &self.0
    }
}

impl StoreClient for StoreBackendClient {
    fn read<'a>(&'a self, req: StoreRead) -> RefFut<'a, Result<StoreReadResult, String>> {
        Box::pin(async move { self.0.read(req) })
    }

    fn commit<'a>(
        &'a self,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
    ) -> RefFut<'a, Result<CommitResult, CommitError>> {
        Box::pin(async move { self.0.commit(preconditions, ops) })
    }

    fn commit_with_meta<'a>(
        &'a self,
        caller: &'a str,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        meta: &'a CommitMeta,
    ) -> RefFut<'a, Result<CommitResult, CommitError>> {
        Box::pin(async move { self.0.commit_with_meta(caller, preconditions, ops, meta) })
    }

    fn ensure_table_spec<'a>(&'a self, spec: &'a TableSpec) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move { self.0.ensure_table_spec(spec) })
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.0.subscribe(handles)
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription {
        self.0.subscribe_filtered(handles, filter)
    }

    fn now_ms(&self) -> i64 {
        self.0.now_ms()
    }
}

impl WatchFilter {
    pub fn matches_event_with_backend(
        &self,
        backend: &dyn StoreBackend,
        ev: &StoreEvent,
        isolated_edge_kinds: &[String],
    ) -> bool {
        if !self.matches_prefixes_isolated(ev, isolated_edge_kinds) {
            return false;
        }
        if !self.has_tag_rules() {
            return true;
        }
        if ev.kind == StoreEventKind::NodeDeleted.as_str() && ev.payload.get("tags").is_none() {
            let id = ev
                .payload
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(ev.target.as_str());
            let clean = id.strip_prefix("node:").unwrap_or(id);
            let extra = backend.deleted_node_tags(clean).unwrap_or_default();
            return self.matches_event_with_context(ev, &extra, isolated_edge_kinds);
        }
        self.matches_event_with_context(ev, &[], isolated_edge_kinds)
    }
}

pub fn validate_noncore_table(raw: &str) -> Result<String, String> {
    let clean = validate_sql_ident("table", raw)?.to_string();
    if is_builtin_store_table(&clean) {
        return Err(format!("table '{clean}' is a reserved built-in store table"));
    }
    Ok(clean)
}

pub fn validate_table_revs_request(tables: &[String]) -> Result<Vec<String>, String> {
    if tables.len() > MAX_SNAPSHOT_READS {
        return Err(format!(
            "table_revs table count {} exceeds maximum {MAX_SNAPSHOT_READS}",
            tables.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for raw in tables {
        seen.insert(validate_noncore_table(raw)?);
    }
    Ok(seen.into_iter().collect())
}

pub fn table_rev_meta_key(table: &str) -> String {
    format!("{STORE_META_TABLE_REV_PREFIX}{table}")
}

pub fn parse_table_rev_meta(table: &str, raw: Option<&str>) -> Result<u64, String> {
    match raw {
        None => Ok(0),
        Some(s) => s.trim().parse::<u64>().map_err(|e| {
            format!("corrupt store_meta.{STORE_META_TABLE_REV_PREFIX}{table} '{s}': {e}")
        }),
    }
}

pub fn mutated_tables_from_result(res: &CommitResult) -> BTreeSet<&str> {
    let mut out = BTreeSet::new();
    for row in &res.table_rows {
        out.insert(row.table.as_str());
    }
    for del in &res.deleted_rows {
        out.insert(del.table.as_str());
    }
    out
}

pub fn validate_droppable_table(raw: &str) -> Result<String, String> {
    let clean = validate_sql_ident("table", raw)?.to_string();
    if is_builtin_store_table(&clean) {
        return Err(format!("cannot drop built-in store table '{clean}'"));
    }
    Ok(clean)
}

pub fn validate_sibling_filename(
    raw: &str,
    primary_basename: Option<&str>,
) -> Result<String, String> {
    if raw.is_empty()
        || raw.len() > MAX_STORE_SIBLING_NAME_LEN
        || raw != raw.trim()
        || raw.starts_with('.')
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.bytes().any(|b| b == 0 || b.is_ascii_control())
    {
        return Err(format!("invalid sibling store filename '{raw}'"));
    }
    let low = raw.to_ascii_lowercase();
    if low.ends_with("-wal") || low.ends_with("-shm") || low.ends_with("-journal") {
        return Err(format!("invalid sibling store sidecar filename '{raw}'"));
    }
    if let Some(base) = primary_basename.map(str::trim).filter(|b| !b.is_empty()) {
        if raw == base {
            return Err(format!("sibling store filename must differ from primary '{base}'"));
        }
    }
    let mut comps = Path::new(raw).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(raw.to_string()),
        _ => Err(format!("invalid sibling store filename '{raw}'")),
    }
}

pub fn validate_store_relative_path(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw.len() > MAX_STORE_REL_PATH_LEN
        || raw != raw.trim()
        || raw.bytes().any(|b| b == 0 || b.is_ascii_control() || b == b'\\')
    {
        return Err(format!("invalid store relative path '{raw}'"));
    }
    if raw.starts_with('/') || raw.ends_with('/') || Path::new(raw).is_absolute() {
        return Err(format!("store relative path must not be absolute or trailing '/': '{raw}'"));
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('.')
            || seg != seg.trim()
            || seg.contains(':')
        {
            return Err(format!("invalid component '{seg}' in store relative path '{raw}'"));
        }
        parts.push(seg);
    }
    if parts.len() < 2 || parts.len() > MAX_STORE_REL_PATH_COMPONENTS {
        return Err(format!(
            "store relative path '{raw}' must target a subdirectory file (2..={MAX_STORE_REL_PATH_COMPONENTS} segments)"
        ));
    }
    for comp in Path::new(raw).components() {
        if !matches!(comp, std::path::Component::Normal(_)) {
            return Err(format!("non-normal component in store relative path '{raw}'"));
        }
    }
    Ok(parts.join("/"))
}

pub fn advance_events_page_cursor(
    req: &mut EventsPageQuery,
    next_seq: Option<u64>,
    remaining: usize,
) -> Result<(), String> {
    let Some(next) = next_seq else {
        return Err("store/events_page returned has_more=true without next_seq".into());
    };
    if req.descending {
        if next <= req.since_seq || req.max_seq.is_some_and(|prev| next >= prev) {
            return Err(format!(
                "store/events_page returned non-advancing descending next_seq={next} \
                 (since_seq={}, max_seq={:?})",
                req.since_seq, req.max_seq
            ));
        }
        req.max_seq = Some(next);
    } else {
        if next <= req.since_seq || req.max_seq.is_some_and(|hi| next >= hi) {
            return Err(format!(
                "store/events_page returned non-advancing ascending next_seq={next} \
                 (since_seq={}, max_seq={:?})",
                req.since_seq, req.max_seq
            ));
        }
        req.since_seq = next;
    }
    req.limit = Some(remaining.max(1));
    Ok(())
}

pub fn validate_page_cursor(
    before_ts: Option<i64>,
    before_id: Option<&str>,
) -> Result<(Option<i64>, Option<String>), String> {
    let bid = opt_trimmed(before_id);
    if before_ts.is_none() && bid.is_some() {
        return Err("before_id requires before_ts".into());
    }
    Ok((before_ts, bid))
}

pub fn is_before_page_cursor(
    ts: i64,
    id: &str,
    before_ts: Option<i64>,
    before_id: Option<&str>,
) -> bool {
    match before_ts {
        None => true,
        Some(bts) => ts < bts || (ts == bts && before_id.is_some_and(|bid| id < bid)),
    }
}

fn batch_backend_reads<B: StoreBackend + ?Sized>(
    backend: &B,
    reads: Vec<StoreRead>,
) -> Result<Vec<StoreReadResult>, String> {
    if reads.is_empty() {
        return Ok(Vec::new());
    }
    if reads.len() == 1 {
        return Ok(vec![backend.read(reads.into_iter().next().expect("len 1"))?]);
    }
    let mut out = Vec::with_capacity(reads.len());
    for chunk in reads.chunks(MAX_SNAPSHOT_READS) {
        match backend.read(StoreRead::Snapshot { reads: chunk.to_vec() })? {
            StoreReadResult::Snapshot(snap) => out.extend(snap.results),
            other => return Err(format!("unexpected Snapshot result: {other:?}")),
        }
    }
    Ok(out)
}

fn batch_fetch_nodes<B: StoreBackend + ?Sized>(
    backend: &B,
    ids: &[String],
    cache: &mut BTreeMap<String, Option<Node>>,
) -> Result<(), String> {
    let mut missing = Vec::new();
    let mut seen = BTreeSet::new();
    for id in ids {
        if !cache.contains_key(id) && seen.insert(id.as_str()) {
            missing.push(id.clone());
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let reads = missing.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
    let results = batch_backend_reads(backend, reads)?;
    for (id, res) in missing.into_iter().zip(results) {
        let node = match res {
            StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
            other => return Err(format!("unexpected Node result: {other:?}")),
        };
        cache.insert(id, node);
    }
    Ok(())
}

fn batch_fetch_tag_entries<B: StoreBackend + ?Sized>(
    backend: &B,
    ids: &[String],
) -> Result<BTreeMap<String, Vec<NodeTagEntry>>, String> {
    let reads = ids
        .iter()
        .map(|id| StoreRead::NodeTagEntries {
            id: Some(id.clone()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: None,
        })
        .collect();
    let results = batch_backend_reads(backend, reads)?;
    let mut out = BTreeMap::new();
    for (id, res) in ids.iter().zip(results) {
        match res {
            StoreReadResult::NodeTagEntries(entries) => {
                out.insert(id.clone(), entries);
            }
            other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
        }
    }
    Ok(out)
}

fn collect_incoming_tree_default<B: StoreBackend + ?Sized>(
    backend: &B,
    root_id: &str,
    kinds: &[String],
    excl: &TagExclusion,
    max_nodes: usize,
) -> Result<Vec<(Edge, Node)>, String> {
    if kinds.is_empty() {
        return Ok(Vec::new());
    }
    let mut visited = BTreeSet::new();
    visited.insert(root_id.to_string());
    let mut frontier = vec![root_id.to_string()];
    let mut out = Vec::new();
    let mut node_cache = BTreeMap::new();
    while !frontier.is_empty() && out.len() < max_nodes {
        let reads = frontier
            .iter()
            .map(|id| StoreRead::Edges { src: None, dst: Some(format!("node:{id}")), kind: None })
            .collect();
        let results = batch_backend_reads(backend, reads)?;
        let mut cand_edges = Vec::new();
        for res in results {
            let StoreReadResult::Edges(edges) = res else {
                return Err(format!("unexpected Edges result: {res:?}"));
            };
            for e in edges {
                let Some(dst_id) = e.dst.strip_prefix("node:") else { continue };
                if dst_id.is_empty() || dst_id == e.src || !kinds.iter().any(|k| k == e.kind.trim()) {
                    continue;
                }
                if visited.insert(e.src.clone()) {
                    cand_edges.push(e);
                }
            }
        }
        if cand_edges.is_empty() {
            break;
        }
        let ids: Vec<String> = cand_edges.iter().map(|e| e.src.clone()).collect();
        batch_fetch_nodes(backend, &ids, &mut node_cache)?;
        let mut next_frontier = Vec::new();
        for e in cand_edges {
            if out.len() >= max_nodes {
                break;
            }
            let Some(Some(node)) = node_cache.get(&e.src) else { continue };
            if excl.excludes_node(node) {
                continue;
            }
            next_frontier.push(node.id.clone());
            out.push((e, node.clone()));
        }
        frontier = next_frontier;
    }
    Ok(out)
}

pub fn default_active_nodes_page<B: StoreBackend + ?Sized>(
    backend: &B,
    after_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Node>, String> {
    let cap = limit.clamp(1, 5000);
    let StoreReadResult::Nodes(mut first) = backend.read(StoreRead::Nodes {
        owner: None,
        tags: Vec::new(),
        any_tags: Vec::new(),
        exclude_tags: Vec::new(),
        order_by: None,
        limit: Some(500),
    })?
    else {
        return Err("unexpected StoreReadResult for Nodes".into());
    };
    if first.len() < 500 {
        first.retain(|n| !n.deleted && after_id.is_none_or(|c| n.id.as_str() > c));
        first.sort_by(|a, b| a.id.cmp(&b.id));
        first.truncate(cap);
        return Ok(first);
    }
    let mut ids: BTreeSet<String> = first
        .iter()
        .filter(|n| !n.deleted && after_id.is_none_or(|c| n.id.as_str() > c))
        .map(|n| n.id.clone())
        .collect();
    let mut preloaded: BTreeMap<String, Node> =
        first.into_iter().map(|n| (n.id.clone(), n)).collect();
    if let StoreReadResult::TagCounts(counts) =
        backend.read(StoreRead::TagCounts { prefix: None })?
    {
        for tc in counts {
            let mut before_ts = None;
            let mut before_id = None;
            loop {
                let StoreReadResult::NodeTagEntries(entries) =
                    backend.read(StoreRead::NodeTagEntries {
                        id: None,
                        tag: Some(tc.tag.clone()),
                        before_ts,
                        before_id: before_id.clone(),
                        limit: Some(5000),
                    })?
                else {
                    break;
                };
                let done = entries.len() < 5000;
                if let Some(last) = entries.last() {
                    before_ts = Some(last.created_at);
                    before_id = Some(last.node_id.clone());
                }
                for e in entries {
                    if after_id.is_none_or(|c| e.node_id.as_str() > c) {
                        ids.insert(e.node_id);
                    }
                }
                if done {
                    break;
                }
            }
        }
    }
    let mut since = 0u64;
    loop {
        let StoreReadResult::Events(evs) =
            backend.read(StoreRead::EventsSince { since_seq: since, limit: Some(1000) })?
        else {
            break;
        };
        let done = evs.len() < 1000;
        if let Some(last) = evs.last() {
            since = last.seq;
        }
        for ev in evs {
            if ev.kind == "node.put" && after_id.is_none_or(|c| ev.target.as_str() > c) {
                ids.insert(ev.target);
            }
        }
        if done {
            break;
        }
    }
    let mut out = Vec::with_capacity(ids.len().min(cap));
    for id in ids {
        if out.len() >= cap {
            break;
        }
        let node = match preloaded.remove(&id) {
            Some(n) => Some(n),
            None => match backend.read(StoreRead::Node { id })? {
                StoreReadResult::Node(n) => n,
                _ => None,
            },
        };
        if let Some(n) = node.filter(|n| !n.deleted) {
            out.push(n);
        }
    }
    Ok(out)
}

pub fn default_query_tagged_page<B: StoreBackend + ?Sized>(
    backend: &B,
    req: &TaggedPageQuery,
) -> Result<TaggedPageResult, String> {
    let (mut cur_ts, mut cur_id) = validate_page_cursor(req.before_ts, req.before_id.as_deref())?;
    let tag = normalize_tag(&req.tag)?;
    let mut req_tags = normalize_filter_tags(&req.require_tags)?;
    req_tags.retain(|t| t != &tag);
    let excl = req.exclusion.normalized()?;
    if excl.exclude_tags.iter().any(|t| t == &tag || req_tags.contains(t)) {
        return Ok(TaggedPageResult { exhausted: true, ..Default::default() });
    }
    let excl_kinds = normalize_edge_kinds(&req.exclude_out_edge_kinds)?;
    let excl_tagged: Vec<OutEdgeTargetFilter> = req
        .exclude_out_edge_to_tagged
        .iter()
        .map(OutEdgeTargetFilter::normalized)
        .collect::<Result<_, _>>()?;
    let lim = req.limit.unwrap_or(100).clamp(1, 500);
    let want = lim + 1;
    let batch_lim = (want * 2).clamp(64, 500);
    let need_edges = req.include_out_edges || !excl_kinds.is_empty() || !excl_tagged.is_empty();
    let mut node_cache: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut picked: Vec<(i64, Node, Vec<Edge>)> = Vec::with_capacity(want);
    let mut stream_exhausted = false;

    while picked.len() < want && !stream_exhausted {
        let entries = match backend.read(StoreRead::NodeTagEntries {
            id: None,
            tag: Some(tag.clone()),
            before_ts: cur_ts,
            before_id: cur_id.clone(),
            limit: Some(batch_lim),
        })? {
            StoreReadResult::NodeTagEntries(rows) => rows,
            other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
        };
        if entries.len() < batch_lim {
            stream_exhausted = true;
        }
        let Some(last) = entries.last() else { break };
        cur_ts = Some(last.created_at);
        cur_id = Some(last.node_id.clone());

        let ids: Vec<String> = entries.iter().map(|e| e.node_id.clone()).collect();
        batch_fetch_nodes(backend, &ids, &mut node_cache)?;
        let mut survivors: Vec<(i64, Node)> = Vec::new();
        for entry in entries {
            let Some(Some(node)) = node_cache.get(&entry.node_id) else { continue };
            if !req_tags.iter().all(|t| node.has_tag(t)) || excl.excludes_node(node) {
                continue;
            }
            survivors.push((entry.created_at, node.clone()));
        }
        if survivors.is_empty() {
            continue;
        }
        let mut edges_by_src: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
        if need_edges {
            let reads = survivors
                .iter()
                .map(|(_, n)| StoreRead::Edges { src: Some(n.id.clone()), dst: None, kind: None })
                .collect();
            let results = batch_backend_reads(backend, reads)?;
            let mut target_ids = Vec::new();
            for ((_, n), res) in survivors.iter().zip(results) {
                let StoreReadResult::Edges(edges) = res else {
                    return Err(format!("unexpected Edges result: {res:?}"));
                };
                for e in &edges {
                    let Some(tid) = e.dst.strip_prefix("node:") else { continue };
                    if tid.is_empty() || tid == n.id {
                        continue;
                    }
                    let k = e.kind.trim();
                    if excl_kinds.iter().any(|ek| ek == k)
                        || excl_tagged.iter().any(|f| f.kinds.iter().any(|fk| fk == k))
                    {
                        target_ids.push(tid.to_string());
                    }
                }
                edges_by_src.insert(n.id.clone(), edges);
            }
            batch_fetch_nodes(backend, &target_ids, &mut node_cache)?;
        }
        for (ts, node) in survivors {
            let out_edges = edges_by_src.remove(&node.id).unwrap_or_default();
            let blocked = out_edges.iter().any(|e| {
                let Some(tid) = e.dst.strip_prefix("node:") else { return false };
                if tid.is_empty() || tid == node.id {
                    return false;
                }
                let k = e.kind.trim();
                let Some(Some(target)) = node_cache.get(tid) else { return false };
                excl_kinds.iter().any(|ek| ek == k)
                    || excl_tagged.iter().any(|f| {
                        f.kinds.iter().any(|fk| fk == k)
                            && f.target_any_tags.iter().any(|t| target.has_tag(t))
                            && !f.target_exclude_tags.iter().any(|t| target.has_tag(t))
                    })
            });
            if blocked {
                continue;
            }
            picked.push((ts, node, if req.include_out_edges { out_edges } else { Vec::new() }));
            if picked.len() >= want {
                break;
            }
        }
    }

    let exhausted = picked.len() <= lim && stream_exhausted;
    if picked.len() > lim {
        picked.truncate(lim);
    }
    let next_before_ts = picked.last().map(|(ts, _, _)| *ts);
    let next_before_id = picked.last().map(|(_, n, _)| n.id.clone());
    let picked_ids: Vec<String> = picked.iter().map(|(_, n, _)| n.id.clone()).collect();
    let mut tags_by_id = if req.include_tag_entries && !picked_ids.is_empty() {
        batch_fetch_tag_entries(backend, &picked_ids)?
    } else {
        BTreeMap::new()
    };
    let summary_spec = match &req.incoming_summary {
        Some(s) => Some((
            normalize_edge_kinds(&s.edge_kinds)?,
            s.exclusion.normalized()?,
            s.max_owners.min(16),
            s.max_descendants.unwrap_or(2000).clamp(1, 10_000),
        )),
        None => None,
    };
    let roots_with_incoming: BTreeSet<String> = if let Some((ref kinds, _, _, _)) = summary_spec {
        if kinds.is_empty() || picked_ids.is_empty() {
            BTreeSet::new()
        } else {
            let reads = picked_ids
                .iter()
                .map(|id| StoreRead::Edges { src: None, dst: Some(format!("node:{id}")), kind: None })
                .collect();
            let results = batch_backend_reads(backend, reads)?;
            let mut active = BTreeSet::new();
            for (id, res) in picked_ids.iter().zip(results) {
                if let StoreReadResult::Edges(edges) = res {
                    if edges.iter().any(|e| e.src != *id && kinds.iter().any(|k| k == e.kind.trim())) {
                        active.insert(id.clone());
                    }
                }
            }
            active
        }
    } else {
        BTreeSet::new()
    };
    let mut items = Vec::with_capacity(picked.len());
    for (created_at, node, out_edges) in picked {
        let tag_entries = tags_by_id.remove(&node.id).unwrap_or_default();
        let incoming_summary = if let Some((ref kinds, ref s_excl, max_owners, max_desc)) =
            summary_spec
        {
            if !roots_with_incoming.contains(&node.id) {
                None
            } else {
                let mut desc =
                    collect_incoming_tree_default(backend, &node.id, kinds, s_excl, max_desc)?;
                if desc.is_empty() {
                    None
                } else {
                    desc.sort_by(|(ea, na), (eb, nb)| {
                        ea.created_at.cmp(&eb.created_at).then_with(|| na.id.cmp(&nb.id))
                    });
                    let mut owners = Vec::new();
                    for (_, dn) in &desc {
                        if owners.len() >= max_owners {
                            break;
                        }
                        if !dn.owner.is_empty() && !owners.contains(&dn.owner) {
                            owners.push(dn.owner.clone());
                        }
                    }
                    let last = desc.last().map(|(e, n)| (e.created_at, n.id.clone()));
                    Some(IncomingSummary {
                        count: desc.len(),
                        last_created_at: last.as_ref().map(|(ts, _)| *ts),
                        last_id: last.map(|(_, id)| id),
                        owners,
                    })
                }
            }
        } else {
            None
        };
        items.push(TaggedPageItem { created_at, node, out_edges, tag_entries, incoming_summary });
    }
    Ok(TaggedPageResult { items, exhausted, next_before_ts, next_before_id })
}

pub fn default_query_incoming_tree<B: StoreBackend + ?Sized>(
    backend: &B,
    req: &IncomingTreeQuery,
) -> Result<IncomingTreeResult, String> {
    let root_id = validate_id("root id", &req.root_id)?.to_string();
    let kinds = normalize_edge_kinds(&req.edge_kinds)?;
    let excl = req.exclusion.normalized()?;
    let (before_ts, before_id) = validate_page_cursor(req.before_ts, req.before_id.as_deref())?;
    let lim = req.limit.unwrap_or(100).clamp(1, 500);
    let max_nodes = req.max_nodes.unwrap_or(2000).clamp(1, 10_000);
    let mut all = collect_incoming_tree_default(backend, &root_id, &kinds, &excl, max_nodes)?;
    all.retain(|(e, n)| is_before_page_cursor(e.created_at, &n.id, before_ts, before_id.as_deref()));
    all.sort_by(|(ea, na), (eb, nb)| {
        ea.created_at.cmp(&eb.created_at).then_with(|| na.id.cmp(&nb.id))
    });
    let has_more = all.len() > lim;
    let start = all.len().saturating_sub(lim);
    let items: Vec<IncomingTreeItem> =
        all.drain(start..).map(|(edge, node)| IncomingTreeItem { edge, node }).collect();
    let (next_before_ts, next_before_id) = if has_more {
        match items.first() {
            Some(first) => (Some(first.edge.created_at), Some(first.node.id.clone())),
            None => (None, None),
        }
    } else {
        (None, None)
    };
    let tag_entries = if req.include_tag_entries {
        let mut ids = Vec::with_capacity(items.len() + 1);
        ids.push(root_id);
        ids.extend(items.iter().map(|it| it.node.id.clone()));
        let map = batch_fetch_tag_entries(backend, &ids)?;
        map.into_values().flatten().collect()
    } else {
        Vec::new()
    };
    Ok(IncomingTreeResult { items, has_more, next_before_ts, next_before_id, tag_entries })
}

pub fn default_query_events_page<B: StoreBackend + ?Sized>(
    backend: &B,
    req: &EventsPageQuery,
) -> Result<EventsPageResult, String> {
    req.validate()?;
    if req.is_empty_range() {
        return Ok(EventsPageResult::default());
    }
    let cap = req.clamped_limit();
    let read_req = if req.is_plain_events_since() {
        StoreRead::EventsSince { since_seq: req.since_seq, limit: Some(cap) }
    } else {
        StoreRead::EventsQuery { query: req.to_event_query_with_limit(cap) }
    };
    let events = match backend.read(read_req)? {
        StoreReadResult::Events(evs) => evs,
        other => return Err(format!("unexpected Events result: {other:?}")),
    };
    events_page_result_from_raw(req, events, cap)
}

pub fn events_page_result_from_raw(
    req: &EventsPageQuery,
    events: Vec<StoreEvent>,
    cap: usize,
) -> Result<EventsPageResult, String> {
    let full = events.len() >= cap;
    let (next_seq, can_advance) = match events.last().map(|e| e.seq) {
        None => (None, false),
        Some(seq) if req.descending => {
            let next_max = seq.checked_sub(1);
            let adv = next_max.is_some_and(|m| {
                m > req.since_seq && req.max_seq.is_none_or(|prev| m < prev)
            });
            (next_max, adv)
        }
        Some(seq) => {
            let adv = seq > req.since_seq && req.max_seq.is_none_or(|hi| seq < hi);
            (Some(seq), adv)
        }
    };
    Ok(EventsPageResult { events, next_seq, has_more: full && can_advance })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_put_inline_budget_and_merge_patch_enforced() {
        let tags = vec!["task".to_string(), "status:in_progress".to_string()];
        let small = json!({"title": "  Ship W2.4a  ", "n": 1});
        let p_small = node_put_event_payload("n1", &tags, "human:owner", 3, &small);
        assert_eq!(p_small["title"], "Ship W2.4a");
        assert_eq!(p_small["status"], "in_progress");
        assert_eq!(p_small["body"], small);
        assert!(p_small.get("body_omitted").is_none());

        let overhead = serde_json::to_vec(&json!({"d": ""})).unwrap().len();
        let exact = json!({"d": "x".repeat(MAX_NODE_PUT_INLINE_BODY_BYTES - overhead)});
        assert!(node_put_event_payload("n2", &tags, "human:owner", 4, &exact).get("body").is_some());
        let over = json!({"d": "x".repeat(MAX_NODE_PUT_INLINE_BODY_BYTES - overhead + 1)});
        let p_over = node_put_event_payload("n3", &tags, "human:owner", 5, &over);
        assert!(p_over.get("body").is_none());
        assert_eq!(p_over["body_omitted"], json!(true));

        let mut target = json!({"a": 1, "b": {"x": 10, "y": 20}});
        apply_json_merge_patch(&mut target, &json!({"a": null, "b": {"y": 30}})).unwrap();
        assert_eq!(target, json!({"b": {"x": 10, "y": 30}}));
    }

    #[test]
    fn multi_user_and_path_and_bounded_edge_validation() {
        assert!(StoreRead::Edges { src: None, dst: None, kind: None }
            .validate_bounded_edges()
            .is_err());
        assert!(StoreRead::Edges { src: Some("node:".into()), dst: None, kind: None }
            .validate_bounded_edges()
            .is_err());
        assert!(StoreRead::Edges { src: Some("n1".into()), dst: None, kind: None }
            .validate_bounded_edges()
            .is_ok());

        assert!(validate_store_relative_path("blobs/abc").is_ok());
        assert!(validate_store_relative_path("../etc/passwd").is_err());
        assert!(validate_store_relative_path("/abs/path").is_err());
        assert!(validate_store_relative_path("a:b/c").is_err());

        let update = [CommitOp::PutNode {
            id: Some("n1".into()),
            tags: vec![],
            owner: OMITTED_ACTOR.into(),
            body: json!({}),
        }];
        assert!(validate_multi_user_commit(Some("human:alice"), &update).is_ok());
        assert!(validate_multi_user_commit(None, &update).is_err());
        let create = [CommitOp::PutNode {
            id: None,
            tags: vec![],
            owner: OMITTED_ACTOR.into(),
            body: json!({}),
        }];
        assert!(validate_multi_user_commit(Some("human:alice"), &create).is_err());
    }

    #[tokio::test]
    async fn backend_client_lease_fence_and_cursor_and_outcome() {
        struct StubBackend(std::sync::Mutex<Option<Node>>);
        impl StoreBackend for StubBackend {
            fn ensure_table(&self, _schema: &TableSchema) -> Result<(), String> { Ok(()) }
            fn commit(&self, _p: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
                if let Some(CommitOp::PutNode { id, tags, owner, body }) = ops.first() {
                    let n = Node {
                        id: id.clone().unwrap_or_else(|| "n0".into()),
                        tags: tags.clone(),
                        owner: owner.clone(),
                        body: body.clone(),
                        version: 2,
                        updated_at: 100,
                        deleted: false,
                    };
                    *self.0.lock().unwrap() = Some(n.clone());
                    return Ok(CommitResult { nodes: vec![n], head_seq: 1, ..Default::default() });
                }
                Ok(CommitResult::default())
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                match req {
                    StoreRead::Node { id } => Ok(StoreReadResult::Node(self.0.lock().unwrap().clone().filter(|n| n.id == id))),
                    StoreRead::HeadSeq => Ok(StoreReadResult::HeadSeq(5)),
                    _ => Err("unused".into()),
                }
            }
            fn subscribe(&self, _handles: &[Handle]) -> StoreSubscription {
                let (_tx, rx) = tokio::sync::mpsc::channel(1);
                StoreSubscription::from_receiver(rx)
            }
            fn subscribe_all(&self) -> StoreSubscription { self.subscribe(&[]) }
        }

        let lease = Lease {
            holder_principal: "agent:w1".into(),
            holder_boot_id: "b1".into(),
            fencing_token: 4,
            acquired_at_ms: 100,
            expires_at_ms: 60_100,
            ttl_ms: 60_000,
            completed_at_ms: None,
        };
        let lease_body = serde_json::to_value(&lease).unwrap();
        let lease_tags = vec!["lease".to_string()];
        let backend = Arc::new(StubBackend(std::sync::Mutex::new(Some(Node {
            id: "lease:ns:k1".into(),
            tags: lease_tags.clone(),
            owner: "agent:w1".into(),
            body: lease_body.clone(),
            version: 1,
            updated_at: 100,
            deleted: false,
        }))));
        let client = StoreBackendClient::new(backend);
        assert_eq!(
            client.backend().mutable_tag_prefixes(),
            crate::state::host_protected_writes_rules().mutable_tag_prefixes
        );
        assert_eq!(client.backend().explicit_caller(), None);
        assert_eq!(client.read(StoreRead::HeadSeq).await.unwrap(), StoreReadResult::HeadSeq(5));
        assert!(client.node_get("lease:ns:k1").await.unwrap().is_some());
        assert!(verify_lease_fence("lease:ns:k1", 4, Some((&lease_tags, &lease_body)), 200).is_ok());
        assert!(verify_lease_fence("lease:ns:k1", 3, Some((&lease_tags, &lease_body)), 200).is_err());
        assert!(verify_lease_fence("lease:ns:k1", 4, Some((&lease_tags, &lease_body)), 60_100).is_err());
        assert!(verify_lease_fence("lease:ns:missing", 1, None, 200).is_err());

        let mut q = EventsPageQuery { since_seq: 0, descending: false, ..Default::default() };
        assert!(advance_events_page_cursor(&mut q, Some(42), 10).is_ok());
        assert_eq!(q.since_seq, 42);
        assert!(advance_events_page_cursor(&mut q, Some(42), 10).is_err());

        let encoded = encode_bounded_commit_outcome(&CommitResult { head_seq: 9, ..Default::default() });
        let decoded = decode_commit_outcome(&encoded, 9, "op-1");
        assert_eq!(decoded.head_seq, 9);
        assert_eq!(decoded.client_op_id.as_deref(), Some("op-1"));
        assert!(decoded.deduped);
        let fallback = decode_commit_outcome("not-json", 11, "op-2");
        assert_eq!(fallback.head_seq, 11);
        assert!(fallback.deduped);
    }
}

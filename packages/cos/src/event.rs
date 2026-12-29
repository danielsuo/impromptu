//! Unified [`CosTriggerEnvelope`] (`schema:cos.event@1`) normalized from a
//! [`StoreEvent`] with fail-closed, downward-only provenance and IFC clamping.

use crate::manifest::{PredicateScalar, TriggerDef};
use crate::{
    CosError, CosErrorCode, CLIENT_OP_ID_PREFIX, MAX_ENVELOPE_PAYLOAD_BYTES, MAX_EVENT_HOPS_CAP,
    MAX_KEY_BYTES, TAG_PREFIX_COS_SCOPE,
};
use impromptu_core::pkg::{has_proto_key, is_proto_segment, sha256_hex_bytes};
use impromptu_core::state::{
    is_human_principal, CommitMeta, CommitProvenance, Node, StoreEvent, WakeOrigin, WakeProvenance,
};
use impromptu_core::types::{IfcLabel, TrustClass};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const CLIENT_OP_ID_HEX_LEN: usize = 48;

/// Delivery urgency tier for a normalized [`CosTriggerEnvelope`].
///
/// Only [`TriggerTier::Urgent`] may bypass the routine coalescing window; it
/// never bypasses a paused Scope, `min_cooldown_ms`, or `AttentionCap` for
/// untrusted/tainted payloads.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TriggerTier {
    Silent,
    #[default]
    Digest,
    Urgent,
}

impl TriggerTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::Digest => "digest",
            Self::Urgent => "urgent",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "silent" => Some(Self::Silent),
            "digest" => Some(Self::Digest),
            "urgent" => Some(Self::Urgent),
            _ => None,
        }
    }
}

/// Causal lineage preventing self-loops and cross-loop ping-pong storms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CausationMeta {
    pub root_event_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_loop_run_id: Option<String>,
    pub hop_count: u8,
    pub visited_loops: Vec<String>,
}

impl CausationMeta {
    pub fn from_root(root_event_seq: u64) -> Self {
        Self {
            root_event_seq,
            origin_loop_run_id: None,
            hop_count: 0,
            visited_loops: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), CosError> {
        if self.hop_count > MAX_EVENT_HOPS_CAP {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "causation.hop_count",
                format!(
                    "hop_count {} exceeds hard cap {MAX_EVENT_HOPS_CAP}",
                    self.hop_count
                ),
            ));
        }
        if self.visited_loops.len() > MAX_EVENT_HOPS_CAP as usize {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "causation.visited_loops",
                format!(
                    "visited_loops length {} exceeds hard cap {MAX_EVENT_HOPS_CAP}",
                    self.visited_loops.len()
                ),
            ));
        }
        if let Some(ref run_id) = self.origin_loop_run_id {
            validate_key(run_id, "causation.origin_loop_run_id")?;
        }
        for (idx, loop_id) in self.visited_loops.iter().enumerate() {
            validate_key(loop_id, &format!("causation.visited_loops[{idx}]"))?;
        }
        Ok(())
    }
}

/// Normalized CoS trigger envelope over [`StoreEvent`] (`schema:cos.event@1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosTriggerEnvelope {
    /// Source `StoreEvent.seq` (monotonic replay cursor).
    pub store_seq: u64,
    /// Original `StoreEvent.kind` (e.g. `"github.issue.synced"`, `"cron.tick"`).
    pub event_kind: String,
    /// Matched catalog trigger ID (`"<pkg>.<trigger_id>"`).
    pub trigger_id: String,
    /// Canonical target Scope (must resolve to exactly one Scope).
    pub scope_id: String,
    /// Optional subject key for `per_subject_key` loops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_key: Option<String>,
    /// Deterministic idempotency key; hashed into a 52-byte `client_op_id`.
    pub dedupe_key: String,
    /// Server-verified, downward-clamped provenance (never upgraded by payload).
    pub provenance: CommitProvenance,
    /// Server-verified actor from `StoreEvent.actor`.
    pub actor: String,
    /// Optional server-verified initiating principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiating_principal: Option<String>,
    /// Product IFC label (`trust_class`, `compartments`, `audience`).
    pub ifc_label: IfcLabel,
    /// Causal lineage preventing self-loops and cross-loop cycles.
    pub causation: CausationMeta,
    /// Delivery urgency tier.
    pub tier: TriggerTier,
    /// Optional Store handle/node reference holding the full body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_ref: Option<String>,
    /// Bounded (`<= 16 KiB`), prototype-key-free JSON object summary.
    pub payload: Value,
    /// Event timestamp in UTC epoch milliseconds.
    pub occurred_at_ms: i64,
}

impl CosTriggerEnvelope {
    /// Returns the deterministic 52-byte `client_op_id` (`cos:<sha256[..48]>`).
    pub fn client_op_id(&self) -> String {
        derive_client_op_id(&self.scope_id, &self.trigger_id, &self.dedupe_key)
    }

    /// Returns the deterministic `cos_dedupe` primary key.
    pub fn dedupe_pk(&self) -> String {
        derive_dedupe_pk(&self.scope_id, &self.trigger_id, &self.dedupe_key)
    }

    /// Builds [`CommitMeta`] preserving `client_op_id`, `provenance`, and
    /// `initiating_principal` without laundering taint.
    pub fn to_commit_meta(&self) -> CommitMeta {
        CommitMeta {
            client_op_id: Some(self.client_op_id()),
            provenance: Some(self.provenance),
            initiating_principal: self.initiating_principal.clone(),
            ..CommitMeta::default()
        }
    }

    /// Validates all structural, size, provenance/IFC consistency, and
    /// prototype-key invariants on this envelope.
    pub fn validate(&self) -> Result<(), CosError> {
        validate_key(&self.event_kind, "event_kind")?;
        validate_key(&self.trigger_id, "trigger_id")?;
        validate_key(&self.scope_id, "scope_id")?;
        validate_key(&self.dedupe_key, "dedupe_key")?;
        validate_key(&self.actor, "actor")?;
        if let Some(ref sk) = self.subject_key {
            validate_key(sk, "subject_key")?;
        }
        if let Some(ref ip) = self.initiating_principal {
            validate_key(ip, "initiating_principal")?;
        }
        if let Some(ref pr) = self.payload_ref {
            validate_key(pr, "payload_ref")?;
        }
        if self.provenance == CommitProvenance::UntrustedData
            && !self.ifc_label.trust_class.is_tainted()
        {
            return Err(CosError::at(
                CosErrorCode::IfcViolation,
                "ifc_label.trust_class",
                "untrusted_data provenance requires untrusted_external trust_class",
            ));
        }
        self.ifc_label
            .validate(IfcLabel::MAX_MOVE_COMPARTMENTS, false)
            .map_err(|msg| CosError::at(CosErrorCode::IfcViolation, "ifc_label", msg))?;
        self.causation.validate()?;
        validate_payload_object(&self.payload)?;
        Ok(())
    }
}

/// Server-supplied context used to normalize a raw [`StoreEvent`] into a
/// [`CosTriggerEnvelope`].
///
/// Missing `server_provenance` / `wake_origin` fails closed to
/// [`CommitProvenance::UntrustedData`]; missing `server_ifc_label` fails closed
/// to [`TrustClass::UntrustedExternal`].
#[derive(Debug, Clone)]
pub struct NormalizeContext<'a> {
    pub trigger_id: &'a str,
    pub trigger_def: Option<&'a TriggerDef>,
    /// Canonical `scope_id` resolved strictly from a backed node or binding.
    pub resolved_scope_id: Option<&'a str>,
    pub server_provenance: Option<CommitProvenance>,
    pub wake_origin: Option<&'a WakeOrigin>,
    pub initiating_principal: Option<&'a str>,
    pub server_ifc_label: Option<&'a IfcLabel>,
    pub server_causation: Option<&'a CausationMeta>,
    pub dedupe_key_override: Option<&'a str>,
    pub subject_key_override: Option<&'a str>,
    pub payload_ref: Option<&'a str>,
    pub base_tier: TriggerTier,
}

impl<'a> NormalizeContext<'a> {
    pub fn new(trigger_id: &'a str, resolved_scope_id: Option<&'a str>) -> Self {
        Self {
            trigger_id,
            trigger_def: None,
            resolved_scope_id,
            server_provenance: None,
            wake_origin: None,
            initiating_principal: None,
            server_ifc_label: None,
            server_causation: None,
            dedupe_key_override: None,
            subject_key_override: None,
            payload_ref: None,
            base_tier: TriggerTier::Digest,
        }
    }
}

/// Computes a collision-free SHA-256 hex digest over length-prefixed byte parts.
pub(crate) fn hash_parts(domain: &str, parts: &[Option<&str>]) -> String {
    let mut buf = Vec::new();
    let dbytes = domain.as_bytes();
    buf.extend_from_slice(&(dbytes.len() as u64).to_be_bytes());
    buf.extend_from_slice(dbytes);
    for part in parts {
        match part {
            None => buf.push(0),
            Some(s) => {
                buf.push(1);
                let b = s.as_bytes();
                buf.extend_from_slice(&(b.len() as u64).to_be_bytes());
                buf.extend_from_slice(b);
            }
        }
    }
    sha256_hex_bytes(&buf)
}

/// Returns the lowercase SHA-256 hex digest of `dedupe_key`.
pub fn derive_dedupe_hash(dedupe_key: &str) -> String {
    sha256_hex_bytes(dedupe_key.as_bytes())
}

/// Returns the collision-free `cos_dedupe` primary key for
/// `(scope_id, trigger_id, dedupe_key)`.
pub fn derive_dedupe_pk(scope_id: &str, trigger_id: &str, dedupe_key: &str) -> String {
    hash_parts(
        "cos_dedupe:v1",
        &[Some(scope_id), Some(trigger_id), Some(dedupe_key)],
    )
}

/// Derives the deterministic 52-byte `client_op_id`
/// (`"cos:" + sha256_hex(scope_id, trigger_id, dedupe_key)[..48]`).
pub fn derive_client_op_id(scope_id: &str, trigger_id: &str, dedupe_key: &str) -> String {
    let digest = derive_dedupe_pk(scope_id, trigger_id, dedupe_key);
    format!("{CLIENT_OP_ID_PREFIX}{}", &digest[..CLIENT_OP_ID_HEX_LEN])
}

/// Returns the collision-free `cos_coalesce` primary key for
/// `(scope_id, loop_id, subject_key)`.
pub fn derive_coalesce_pk(scope_id: &str, loop_id: &str, subject_key: Option<&str>) -> String {
    hash_parts(
        "cos_coalesce:v1",
        &[Some(scope_id), Some(loop_id), subject_key],
    )
}

/// Returns the collision-free `cos_watermarks` primary key for
/// `(scope_id, stream_key)`.
pub fn derive_watermark_pk(scope_id: &str, stream_key: &str) -> String {
    hash_parts("cos_watermarks:v1", &[Some(scope_id), Some(stream_key)])
}

/// Returns the collision-free `cos_reactions` primary key for
/// `(scope_id, fingerprint)`.
pub fn derive_reaction_pk(scope_id: &str, fingerprint: &str) -> String {
    hash_parts("cos_reactions:v1", &[Some(scope_id), Some(fingerprint)])
}

/// Resolves a single canonical `scope_id` from a backed Store node's
/// `cos:scope:<id>` tag or `body.scope_id`. Returns `None` if absent, invalid,
/// or ambiguous (multiple distinct scopes or tag/body disagreement).
pub fn resolve_scope_from_node(node: &Node) -> Option<String> {
    let mut tag_scope: Option<String> = None;
    for tag in &node.tags {
        if let Some(rest) = tag.strip_prefix(TAG_PREFIX_COS_SCOPE) {
            let trimmed = rest.trim();
            if validate_key(trimmed, "scope_id").is_err() {
                return None;
            }
            if let Some(ref prev) = tag_scope {
                if prev != trimmed {
                    return None;
                }
            } else {
                tag_scope = Some(trimmed.to_string());
            }
        }
    }
    let body_scope = match node.body.get("scope_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if validate_key(trimmed, "scope_id").is_err() {
                return None;
            }
            Some(trimmed.to_string())
        }
        Some(_) => return None,
    };
    match (tag_scope, body_scope) {
        (Some(t), Some(b)) if t == b => Some(t),
        (Some(_), Some(_)) => None,
        (Some(t), None) => Some(t),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(crate) fn validate_key(raw: &str, field: &str) -> Result<(), CosError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            "value must be non-empty without leading or trailing whitespace",
        ));
    }
    if raw.len() > MAX_KEY_BYTES {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            field,
            format!("value length {} exceeds maximum {MAX_KEY_BYTES} bytes", raw.len()),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            field,
            "value must not contain control characters",
        ));
    }
    Ok(())
}

fn validate_payload_object(payload: &Value) -> Result<(), CosError> {
    if !payload.is_object() {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            "payload",
            "envelope payload must be a JSON object",
        ));
    }
    if has_proto_key(payload, 0) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "payload",
            "envelope payload contains a forbidden prototype-pollution key",
        ));
    }
    let encoded = serde_json::to_vec(payload)
        .map_err(|err| CosError::at(CosErrorCode::ParseError, "payload", err.to_string()))?;
    if encoded.len() > MAX_ENVELOPE_PAYLOAD_BYTES {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            "payload",
            format!(
                "envelope payload ({} bytes) exceeds maximum {MAX_ENVELOPE_PAYLOAD_BYTES} bytes",
                encoded.len()
            ),
        ));
    }
    Ok(())
}

/// Looks up a JSON field by `/json/pointer` or dotted path, rejecting any
/// prototype-pollution segment.
pub(crate) fn lookup_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return None;
    }
    if let Some(stripped) = path.strip_prefix('/') {
        for seg in stripped.split('/') {
            let unescaped = seg.replace("~1", "/").replace("~0", "~");
            if is_proto_segment(&unescaped) {
                return None;
            }
        }
        return root.pointer(path);
    }
    let mut cur = root;
    for seg in path.split('.') {
        if seg.is_empty() || is_proto_segment(seg) {
            return None;
        }
        cur = cur.get(seg)?;
    }
    Some(cur)
}

/// Resolves a trigger-declared field path against `event.payload`.
///
/// Sidecar `cos.toml` files may spell fields as `payload.<key>` (relative to
/// the outer `StoreEvent`). When `payload` contains no nested `"payload"`
/// object, a missing `payload.<key>` falls back to `<key>` directly on the flat
/// payload object (still rejecting prototype-pollution segments). When a nested
/// `"payload"` object is present, it is authoritative and never falls back to
/// outer sibling keys.
pub(crate) fn lookup_payload_path<'a>(payload: &'a Value, path: &str) -> Option<&'a Value> {
    if let Some(found) = lookup_json_path(payload, path) {
        return Some(found);
    }
    if payload.get("payload").is_some_and(Value::is_object) {
        return None;
    }
    let stripped = path.strip_prefix("payload.")?;
    lookup_json_path(payload, stripped)
}

fn scalar_to_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn predicate_matches(actual: &Value, expected: &PredicateScalar) -> bool {
    match expected {
        PredicateScalar::Bool(b) => actual.as_bool() == Some(*b),
        PredicateScalar::Integer(i) => actual.as_i64() == Some(*i),
        PredicateScalar::String(s) => actual.as_str() == Some(s.as_str()),
    }
}

fn parse_declared_provenance_key(val: &Value, key: &str) -> Option<CommitProvenance> {
    match val.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData))
        }
        Some(_) => Some(CommitProvenance::UntrustedData),
    }
}

fn parse_declared_provenance(val: &Value) -> Option<CommitProvenance> {
    match (
        parse_declared_provenance_key(val, "provenance"),
        parse_declared_provenance_key(val, "trigger_provenance"),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn payload_provenance_ceiling(payload: &Value) -> Option<CommitProvenance> {
    let mut ceil = parse_declared_provenance(payload);
    if let Some(items) = payload.get("items").and_then(Value::as_array) {
        for item in items {
            if let Some(item_prov) = parse_declared_provenance(item) {
                ceil = Some(ceil.map_or(item_prov, |cur| cur.min(item_prov)));
            }
        }
    }
    ceil
}

fn parse_declared_trust_class(val: &Value) -> Option<TrustClass> {
    match val.get("trust_class") {
        None | Some(Value::Null) => None,
        Some(raw) => Some(
            serde_json::from_value::<TrustClass>(raw.clone())
                .unwrap_or(TrustClass::UntrustedExternal),
        ),
    }
}

fn scope_compartment(scope_id: &str) -> String {
    let candidate = format!("scope:{scope_id}");
    if IfcLabel::is_valid_compartment(&candidate) {
        candidate
    } else {
        let digest = sha256_hex_bytes(scope_id.as_bytes());
        format!("scope:{}", &digest[..16])
    }
}

fn resolve_ifc_label(
    scope_id: &str,
    ctx: &NormalizeContext<'_>,
    provenance: CommitProvenance,
    payload: &Value,
) -> Result<IfcLabel, CosError> {
    let mut label = match ctx.server_ifc_label {
        Some(srv) => {
            srv.validate(IfcLabel::MAX_MOVE_COMPARTMENTS, false)
                .map_err(|msg| CosError::at(CosErrorCode::IfcViolation, "server_ifc_label", msg))?;
            srv.clone()
        }
        None => IfcLabel::new(
            TrustClass::UntrustedExternal,
            BTreeSet::from([scope_compartment(scope_id)]),
            BTreeSet::from(["*".to_string()]),
        ),
    };
    if let Some(def) = ctx.trigger_def {
        label.trust_class = label.trust_class.join(def.default_trust_class);
    }
    if provenance == CommitProvenance::UntrustedData {
        label.trust_class = label.trust_class.join(TrustClass::UntrustedExternal);
    }
    if let Some(claimed_tc) = parse_declared_trust_class(payload) {
        label.trust_class = label.trust_class.join(claimed_tc);
    }
    if let Some(raw_ifc) = payload.get("ifc_label").filter(|v| !v.is_null()) {
        let claimed: IfcLabel = serde_json::from_value(raw_ifc.clone()).map_err(|err| {
            CosError::at(
                CosErrorCode::IfcViolation,
                "payload.ifc_label",
                format!("malformed payload ifc_label: {err}"),
            )
        })?;
        // `try_join` is monotonic: it can only worsen `trust_class`, union
        // `compartments`, and intersect (narrow) `audience`.
        label = label
            .try_join(&claimed, IfcLabel::MAX_MOVE_COMPARTMENTS, false)
            .map_err(|msg| CosError::at(CosErrorCode::IfcViolation, "ifc_label", msg))?;
    }
    Ok(label)
}

fn resolve_causation(
    event_seq: u64,
    server: Option<&CausationMeta>,
    payload: &Value,
) -> Result<CausationMeta, CosError> {
    let payload_causation = match payload.get("causation").filter(|v| !v.is_null()) {
        None => None,
        Some(raw) => {
            let parsed: CausationMeta = serde_json::from_value(raw.clone()).map_err(|err| {
                CosError::at(
                    CosErrorCode::InvalidField,
                    "payload.causation",
                    format!("malformed causation metadata: {err}"),
                )
            })?;
            parsed.validate()?;
            Some(parsed)
        }
    };
    let merged = match (server, payload_causation) {
        (Some(srv), None) => srv.clone(),
        (None, Some(p)) => p,
        (None, None) => CausationMeta::from_root(event_seq),
        (Some(srv), Some(p)) => {
            // Never let payload shrink hop_count or erase visited_loops.
            let mut visited = srv.visited_loops.clone();
            for loop_id in p.visited_loops {
                if !visited.contains(&loop_id) {
                    visited.push(loop_id);
                }
            }
            CausationMeta {
                root_event_seq: srv.root_event_seq,
                origin_loop_run_id: srv.origin_loop_run_id.clone().or(p.origin_loop_run_id),
                hop_count: srv.hop_count.max(p.hop_count),
                visited_loops: visited,
            }
        }
    };
    merged.validate()?;
    Ok(merged)
}

struct TemplateVars<'a> {
    scope_id: &'a str,
    trigger_id: &'a str,
    event: &'a StoreEvent,
    subject_key: Option<&'a str>,
    payload: &'a Value,
}

fn render_dedupe_template(template: &str, vars: &TemplateVars<'_>) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let close = after_open.find('}')?;
        let key = after_open[..close].trim();
        if key.is_empty() {
            return None;
        }
        let replacement = match key {
            "scope" | "scope_id" => Some(vars.scope_id.to_string()),
            "trigger_id" => Some(vars.trigger_id.to_string()),
            "event_kind" | "kind" => Some(vars.event.kind.clone()),
            "seq" | "store_seq" => Some(vars.event.seq.to_string()),
            "actor" => Some(vars.event.actor.clone()),
            "target" => Some(vars.event.target.clone()),
            "subject_key" => vars.subject_key.map(str::to_string),
            other => lookup_payload_path(vars.payload, other).and_then(scalar_to_string),
        }?;
        out.push_str(&replacement);
        rest = &after_open[close + 1..];
    }
    if rest.contains('}') {
        return None;
    }
    out.push_str(rest);
    Some(out)
}

/// Normalizes a raw [`StoreEvent`] into a validated [`CosTriggerEnvelope`].
///
/// Fails closed when `scope_id` is absent or conflicts with `payload.scope_id`,
/// when `payload` exceeds 16 KiB or carries prototype-pollution keys, or when
/// `ifc_label` / `causation` is malformed or out of bounds. Caller-claimed
/// `provenance` and `trust_class` can only be clamped downward, never upgraded.
pub fn normalize_store_event(
    event: &StoreEvent,
    ctx: &NormalizeContext<'_>,
) -> Result<CosTriggerEnvelope, CosError> {
    validate_key(ctx.trigger_id, "trigger_id")?;
    validate_key(&event.kind, "event_kind")?;
    validate_key(&event.actor, "actor")?;

    let scope_id = ctx
        .resolved_scope_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CosError::at(
                CosErrorCode::InvalidField,
                "scope_id",
                "trigger event lacks a server-resolved scope_id",
            )
        })?;
    validate_key(scope_id, "scope_id")?;

    let payload = match &event.payload {
        Value::Object(_) => event.payload.clone(),
        Value::Null => Value::Object(Map::new()),
        other => {
            let mut map = Map::new();
            map.insert("value".to_string(), other.clone());
            Value::Object(map)
        }
    };
    validate_payload_object(&payload)?;

    if let Some(raw_scope) = payload.get("scope_id").filter(|v| !v.is_null()) {
        let claimed = raw_scope.as_str().map(str::trim).ok_or_else(|| {
            CosError::at(
                CosErrorCode::InvalidField,
                "payload.scope_id",
                "payload.scope_id must be a string when present",
            )
        })?;
        if claimed != scope_id {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                "payload.scope_id",
                format!(
                    "payload.scope_id '{claimed}' disagrees with resolved scope_id '{scope_id}'"
                ),
            ));
        }
    }

    let initiating_principal = ctx
        .initiating_principal
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ctx.wake_origin
                .map(|o| o.initiating_principal.trim())
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);
    if let Some(ref ip) = initiating_principal {
        validate_key(ip, "initiating_principal")?;
    }

    // Downward-only provenance clamp; absent server provenance fails closed.
    let wake_prov = ctx.wake_origin.map(|wo| match wo.provenance {
        WakeProvenance::Directive => CommitProvenance::Directive,
        WakeProvenance::Request => CommitProvenance::Request,
        WakeProvenance::UntrustedData => CommitProvenance::UntrustedData,
    });
    let mut provenance = match (ctx.server_provenance, wake_prov) {
        (Some(srv), Some(wo)) => srv.min(wo),
        (Some(srv), None) => srv,
        (None, Some(wo)) => wo,
        (None, None) => CommitProvenance::UntrustedData,
    };
    if let Some(def) = ctx.trigger_def {
        provenance = provenance.min(def.default_provenance);
    }
    if let Some(ceil) = payload_provenance_ceiling(&payload) {
        provenance = provenance.min(ceil);
    }
    if provenance == CommitProvenance::Directive {
        let verified_human = is_human_principal(&event.actor)
            || initiating_principal
                .as_deref()
                .is_some_and(is_human_principal);
        if !verified_human {
            provenance = CommitProvenance::Request;
        }
    }

    let ifc_label = resolve_ifc_label(scope_id, ctx, provenance, &payload)?;
    let causation = resolve_causation(event.seq, ctx.server_causation, &payload)?;

    let subject_key = match ctx.subject_key_override {
        Some(sk) => {
            let trimmed = sk.trim();
            validate_key(trimmed, "subject_key")?;
            Some(trimmed.to_string())
        }
        None => ctx
            .trigger_def
            .and_then(|d| d.subject_key_field.as_deref())
            .and_then(|field| lookup_payload_path(&payload, field))
            .and_then(scalar_to_string),
    };
    if let Some(ref sk) = subject_key {
        validate_key(sk, "subject_key")?;
    }

    let payload_dedupe = payload
        .get("dedupe_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let dedupe_key = if let Some(ov) = ctx.dedupe_key_override {
        ov.trim().to_string()
    } else if let Some(def) = ctx.trigger_def {
        let vars = TemplateVars {
            scope_id,
            trigger_id: ctx.trigger_id,
            event,
            subject_key: subject_key.as_deref(),
            payload: &payload,
        };
        render_dedupe_template(&def.dedupe_key_template, &vars)
            .or(payload_dedupe)
            .ok_or_else(|| {
                CosError::at(
                    CosErrorCode::InvalidField,
                    "dedupe_key",
                    format!(
                        "could not resolve dedupe_key_template '{}' from event payload",
                        def.dedupe_key_template
                    ),
                )
            })?
    } else {
        payload_dedupe.unwrap_or_else(|| format!("ev:{scope_id}:{}:{}", ctx.trigger_id, event.seq))
    };
    validate_key(&dedupe_key, "dedupe_key")?;

    let mut tier = ctx.base_tier;
    if let Some(def) = ctx.trigger_def {
        if !def.urgent_when_json.is_empty()
            && def.urgent_when_json.iter().all(|(path, expected)| {
                lookup_payload_path(&payload, path)
                    .is_some_and(|actual| predicate_matches(actual, expected))
            })
        {
            tier = TriggerTier::Urgent;
        }
    }

    let payload_ref = ctx
        .payload_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let t = event.target.trim();
            t.starts_with("node:").then_some(t)
        })
        .map(str::to_string);
    if let Some(ref pr) = payload_ref {
        validate_key(pr, "payload_ref")?;
    }

    Ok(CosTriggerEnvelope {
        store_seq: event.seq,
        event_kind: event.kind.clone(),
        trigger_id: ctx.trigger_id.to_string(),
        scope_id: scope_id.to_string(),
        subject_key,
        dedupe_key,
        provenance,
        actor: event.actor.clone(),
        initiating_principal,
        ifc_label,
        causation,
        tier,
        payload_ref,
        payload,
        occurred_at_ms: event.created_at,
    })
}

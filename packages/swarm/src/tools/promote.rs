//! Explicit cross-store artifact promotion (`store_promote` and `store_save_to_personal`)
//! plus reusable preview/execute helpers for peer and UI bridges (`specs/multi-user.md`).
//!
//! Copies strictly one allowlisted artifact (draft, message summary, task, knowledge item,
//! or `ViewClass`) and explicitly selected referenced `blobs/<sha256>` objects with an
//! immutable `body.promoted_from = "imp-store://<src_uid>/node/<id>@v<ver>"` URI, never
//! creating cross-store edges or copying private ancestors, transcripts, or memory.

use crate::conversation::MESSAGE_TAG;
use crate::edges::workflow::{parse_channel_name, MAIN_CHANNEL, TAG_TASK};
use crate::edges::{NON_POST_NODE_TAGS, NOTE_TAG, STATUS_TODO};
use crate::waiting::{is_attention_tag, is_waiting_tag};
use impromptu_core::redact::{redact_json, redact_secrets, REDACTED};
use impromptu_core::tool::{
    classify_turn_store_trust, ContextToolExt, DoorClass, FuncToolExt, TurnStoreTrust,
};
use impromptu_core::{Context, Func, Input, Output};
use impromptu_core::state::{
    cas_conflict, is_human_principal, is_valid_store_uid, normalize_tag, normalize_tags,
    opt_trimmed, sha256_hex_json, validate_client_op_id, validate_id, validate_request_hash,
    validate_store_relative_path, Caller, CommitError, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, Node, Precondition, StoreFileAction, StoreFileResult,
    DEFAULT_HUMAN_PRINCIPAL, EXPORT_BLOBS_PREFIX, MAX_STORE_FILE_ACTION_BYTES, POLICY_ID_PREFIX,
    TOPIC_TAG_PREFIX,
};
use crate::store_host::{
    ctx_swarm_store_host, NodeVisibilityReq, SwarmStoreHost,
};
use crate::store_rules::{
    hmac_sha256, merged_swarm_protected_writes_rules, pure_is_node_visible_for_principal,
    rules_is_protected_node_id, rules_is_protected_tag,
};
use impromptu_core::state::{
    is_known_node_kind_tag, node_has_visibility_marker, normalize_store_arg,
    parse_trusted_store_entry, parse_trusted_stores_map, redact_json_uri_passwords_in_place,
    redact_uri_passwords_in_text, resolve_alias_caller, resolve_store_members_caller_auth,
    store_members_is_populated, trusted_store_is_read_only, turn_store_scope_from_trusted,
    ProtectedWritesRules, ReadAuthorizerHandle, StoreAccessKind, StoreBackend,
    StoreBackendExt, StoreProfile, TurnStoreResolver, REDACTED_URI_PASSWORD,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::collections::{BTreeMap, BTreeSet};

const ARTIFACT_NODE_KIND: &str = "artifact";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KnowledgeKind {
    Doc,
    Report,
    Plot,
    Dataset,
    Snapshot,
    Decision,
    Runbook,
    Note,
    Artifact,
}

impl KnowledgeKind {
    fn parse(raw: &str) -> Result<Self, ()> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "doc" => Ok(Self::Doc),
            "report" => Ok(Self::Report),
            "plot" => Ok(Self::Plot),
            "dataset" => Ok(Self::Dataset),
            "snapshot" => Ok(Self::Snapshot),
            "decision" => Ok(Self::Decision),
            "runbook" => Ok(Self::Runbook),
            "note" => Ok(Self::Note),
            "artifact" => Ok(Self::Artifact),
            _ => Err(()),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Report => "report",
            Self::Plot => "plot",
            Self::Dataset => "dataset",
            Self::Snapshot => "snapshot",
            Self::Decision => "decision",
            Self::Runbook => "runbook",
            Self::Note => "note",
            Self::Artifact => "artifact",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KnowledgeFormat {
    Markdown,
    PlotJson,
    Html,
    Json,
    Text,
}

impl KnowledgeFormat {
    fn parse(raw: &str) -> Result<Self, ()> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "plot-json" | "plot_json" | "plot" => Ok(Self::PlotJson),
            "html" => Ok(Self::Html),
            "json" => Ok(Self::Json),
            "text" | "plain" => Ok(Self::Text),
            _ => Err(()),
        }
    }

    const fn default_for(kind: KnowledgeKind) -> Self {
        match kind {
            KnowledgeKind::Plot => Self::PlotJson,
            KnowledgeKind::Dataset | KnowledgeKind::Snapshot => Self::Json,
            _ => Self::Markdown,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::PlotJson => "plot-json",
            Self::Html => "html",
            Self::Json => "json",
            Self::Text => "text",
        }
    }
}

/// Audit event emitted in the `personal` Store when an artifact is published to a shared Store.
pub const EVENT_STORE_SHARED_OUT: &str = "store.shared_out";
/// Audit event emitted in the destination Store when an artifact is promoted in.
pub const EVENT_STORE_PROMOTED_IN: &str = "store.promoted_in";
/// Provenance tag stamped on every artifact captured from a shared Store into `personal`.
pub const TAG_ORIGIN_EXTERNAL_STORE: &str = "origin:external_store";
/// Tool name for one-way cross-store promotion (`personal -> shared` and `shared -> personal`).
pub const TOOL_STORE_PROMOTE: &str = "store_promote";
/// Tool name for two-way `shared -> personal` capture.
pub const TOOL_STORE_SAVE_TO_PERSONAL: &str = "store_save_to_personal";

const TAG_DRAFT: &str = "draft";
const TAG_VIEW_CLASS: &str = "view_class";
const TAG_BLOB_REF: &str = "blob_ref";
const BLOB_NODE_PREFIX: &str = "blob:";
const VIS_BOARD: &str = "board";
const VIS_PRIVATE: &str = "private";
const VIS_OWNER_ONLY: &str = "owner_only";
const RING_3A: &str = "ring3a";
const RING_3B: &str = "ring3b";
const MAX_PROMOTE_BLOBS: usize = 32;
const MAX_PROMOTE_TOTAL_BLOB_BYTES: usize = 4 * MAX_STORE_FILE_ACTION_BYTES;
const MAX_TOPIC_TAGS: usize = 32;
const BLOB_DIGEST_DOMAIN: &[u8] = b"impromptu.store_promote.blob.v1";
const PROTO_SEGMENTS: &[&str] = &["__proto__", "prototype", "constructor"];
const REVOKED_TAGS: &[&str] = &["disabled", "status:suspended", "role:revoked", "rbac:denied"];
const EXTRA_PROTECTED_ID_PREFIXES: &[&str] = &[
    POLICY_ID_PREFIX, BLOB_NODE_PREFIX, "state:", "lease:", "rbac:", "elev:", "channel_acl:",
    "service:", "system:", "human:", "agent:", "channel:",
];
const FORBIDDEN_SOURCE_TAGS: &[&str] = &[
    "kind:policy", "kind:rbac_policy", "kind:plugin_policy", "kind:human", "kind:agent",
    "kind:elevation", "kind:channel_acl", "kind:service_descriptor", "service_descriptor",
];
const RESERVED_BARE_TAGS: &[&str] = &[
    "message", "note", "task", "goal", "branch", "review", "task_proposal", "artifact",
    "artifact_version", "view_class", "view_revision", "view_instance", "view_record",
    "view_annotation", "view_rollup", "view_saved_filter", "view_deletion_journal", "inbox",
    "channel", "service_descriptor", "cron_trigger", "feedback", "parked", "circuit-open",
    "draft", "memory", "transcript", "policy", "offline", "stalled", "kb_candidate",
    "kb-candidate", "kb_index", "idea", "decision", "reply", "ui_construction", "onboarding_state",
];
const VALID_VIEW_SURFACES: &[&str] = &["inline", "split", "pane", "grid", "page", "glance"];
const VALID_VIEW_RINGS: &[&str] = &["ring1a", "ring1b", "ring2", "ring3a", "ring3b"];
const VALID_VIEW_PARADIGMS: &[&str] =
    &["imp.view@1", "imp.doc@1", "imp.frame@1", "imp.markdown@1"];
const SHARED_READ_KEYS: &[&str] = &["kind", "tags", "table", "edge_kind", "endpoint", "description"];
const OWNED_DATA_KEYS: &[&str] =
    &["record_collections", "annotations_enabled", "saved_filters_enabled", "rollups_enabled"];

const ERR_SECRET_BLOCKED: &str = "secret detected in promoted artifact payload; promotion blocked fail-closed. Re-run with redact=true and preview_only=true to inspect and re-confirm the redacted preview_digest, or remove the secret first.";
const ERR_CONFIRM_REQUIRED: &str = "confirmation required: personal -> shared store_promote requires preview_only=true first, then explicit owner confirmation with confirm=true and the exact preview_digest (on cross-store-tainted turns, enable require_one_way_confirmation=true so the host wires one-way confirmation; a ToolGrant cannot bypass it)";

/// Direction of an explicit cross-store promotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromoteDirection {
    PersonalToTeam,
    TeamToPersonal,
}

impl PromoteDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PersonalToTeam => "personal_to_team",
            Self::TeamToPersonal => "team_to_personal",
        }
    }
}

/// Supported artifact categories for explicit cross-store promotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromoteArtifactKind {
    Draft,
    MessageSummary,
    Task,
    Knowledge,
    ViewClass,
}

impl PromoteArtifactKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::MessageSummary => "message_summary",
            Self::Task => "task",
            Self::Knowledge => "knowledge",
            Self::ViewClass => "view_class",
        }
    }

    pub const fn node_kind(self) -> &'static str {
        match self {
            Self::Draft => NOTE_TAG,
            Self::MessageSummary => MESSAGE_TAG,
            Self::Task => TAG_TASK,
            Self::Knowledge => ARTIFACT_NODE_KIND,
            Self::ViewClass => TAG_VIEW_CLASS,
        }
    }

    const fn id_prefix(self) -> &'static str {
        match self {
            Self::Draft => "note",
            Self::MessageSummary => "msg",
            Self::Task => "task",
            Self::Knowledge => "kn",
            Self::ViewClass => "vc",
        }
    }
}

/// Arguments for [`execute_store_promote`], [`preview_store_promote`], and `store_promote`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorePromoteReq {
    #[schemars(length(min = 1))]
    pub from_store: String,
    #[schemars(length(min = 1))]
    pub to_store: String,
    #[schemars(length(min = 1))]
    pub node_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub include_blobs: Vec<String>,
    #[serde(default)]
    pub redact: bool,
    #[serde(default)]
    pub preview_only: bool,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default)]
    pub client_op_id: Option<String>,
}

/// Arguments for the two-way `store_save_to_personal` tool (strictly `shared -> personal`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreSaveToPersonalReq {
    #[schemars(length(min = 1))]
    pub from_store: String,
    #[schemars(length(min = 1))]
    pub to_store: String,
    #[schemars(length(min = 1))]
    pub node_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub include_blobs: Vec<String>,
    #[serde(default)]
    pub preview_only: bool,
    #[serde(default)]
    pub preview_digest: Option<String>,
    #[serde(default)]
    pub client_op_id: Option<String>,
}

impl From<StoreSaveToPersonalReq> for StorePromoteReq {
    fn from(r: StoreSaveToPersonalReq) -> Self {
        Self {
            from_store: r.from_store,
            to_store: r.to_store,
            node_id: r.node_id,
            expected_version: r.expected_version,
            channel: r.channel,
            visibility: r.visibility,
            include_blobs: r.include_blobs,
            preview_only: r.preview_only,
            preview_digest: r.preview_digest,
            client_op_id: r.client_op_id,
            ..Self::default()
        }
    }
}

/// Host-resolved endpoints, callers, provenance, and optional policy hooks for promotion.
#[derive(Clone)]
pub struct StorePromoteContext {
    pub direction: PromoteDirection,
    pub src_alias: String,
    pub src_store: Arc<dyn StoreBackend>,
    pub src_caller: Caller,
    pub src_read_only: bool,
    pub expected_src_uid: Option<String>,
    pub dst_alias: String,
    pub dst_store: Arc<dyn StoreBackend>,
    pub dst_caller: Caller,
    pub dst_read_only: bool,
    pub expected_dst_uid: Option<String>,
    pub initiating_principal: String,
    pub provenance: CommitProvenance,
    /// Optional source-Store read authorizer used when `src_store`'s hook context does not
    /// carry a [`ReadAuthorizerHandle`]. In-process hooked Stores without an installed handle
    /// or seeded `policy:rbac` must supply one configured for `src_store`; keep it dedicated
    /// rather than concurrently shared with external readers across Stores.
    pub src_read_authorizer: Option<ReadAuthorizerHandle>,
    pub store_host: Option<Arc<dyn SwarmStoreHost>>,
    pub src_commit_meta: Option<CommitMeta>,
    pub dst_commit_meta: Option<CommitMeta>,
}

/// Metadata for one blob referenced by a candidate artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PromoteBlobPreview {
    pub blob_id: String,
    pub path: String,
    pub included: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<String>,
}

/// Sanitized preview returned before (and alongside) a cross-store promotion commit.
///
/// On `team_to_personal`, `body_preview` and free-form blob names/MIME/topic tags are omitted
/// (`body_omitted = true`) so tool JSON never echoes raw shared-Store content without tainting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StorePromotePreview {
    pub direction: PromoteDirection,
    pub artifact_kind: PromoteArtifactKind,
    pub node_kind: String,
    pub src_store: String,
    pub src_store_uid: String,
    pub src_node_id: String,
    pub src_version: u64,
    pub dst_store: String,
    pub dst_store_uid: String,
    pub promoted_from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub visibility: String,
    pub fields: Vec<String>,
    pub tags: Vec<String>,
    pub referenced_blobs: Vec<PromoteBlobPreview>,
    pub included_blobs: Vec<String>,
    pub redacted: bool,
    pub body_omitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_preview: Option<Value>,
    pub preview_digest: String,
}

/// Receipt returned by [`execute_store_promote`], `store_promote`, and `store_save_to_personal`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StorePromoteResult {
    pub committed: bool,
    pub preview: StorePromotePreview,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    pub dst_deduped: bool,
    pub src_audit_deduped: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copied_blobs: Vec<String>,
}

#[derive(Default)]
struct BlobRefHint {
    name: Option<String>,
    mime: Option<String>,
    size_bytes: Option<u64>,
}

struct PreparedBlob {
    blob_id: String,
    rel_path: String,
    data: Vec<u8>,
    content_digest: String,
    pointer_body: Option<Value>,
}

struct SanitizedArtifact {
    kind: PromoteArtifactKind,
    channel: Option<String>,
    body_template: Map<String, Value>,
    structural_tags: Vec<String>,
    topic_tags: Vec<String>,
    view_slug: Option<String>,
    bind_body_id: bool,
}

struct PreparedPromote {
    preview: StorePromotePreview,
    body_template: Map<String, Value>,
    dst_tags: Vec<String>,
    view_slug: Option<String>,
    bind_body_id: bool,
    blobs: Vec<PreparedBlob>,
}

struct ValidatedHeader {
    src_alias: String,
    dst_alias: String,
    src_uid: String,
    dst_uid: String,
    client_op_id: Option<String>,
}

struct ResolvedEndpoint {
    alias: String,
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    read_only: bool,
    expected_uid: Option<String>,
    is_personal: bool,
}

fn is_uri_scheme_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
}

/// Collapses credentialed `scheme://userinfo@host` authorities (including multi-`@` suffixes
/// left after `redact_secrets`, `>16`-char or `_` schemes, and pre-redacted `<redacted>`
/// passwords) to `scheme://[REDACTED]@host`, leaving passwordless and already-scrubbed
/// authorities unchanged. Advances past each authority so nested `://` in queries is scanned.
fn collapse_credentialed_uri_userinfo(raw: &str) -> String {
    if !raw.contains("://") || !raw.contains('@') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep = cursor + rel;
        let auth_start = sep + 3;
        let mut s_start = sep;
        while s_start > cursor {
            let b = bytes[s_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_') {
                s_start -= 1;
            } else {
                break;
            }
        }
        out.push_str(&raw[cursor..auth_start]);
        if !is_uri_scheme_bytes(&bytes[s_start..sep]) {
            cursor = auth_start;
            continue;
        }
        let mut end = auth_start;
        let mut bracket_depth = 0usize;
        while end < bytes.len() {
            if bytes[end..].starts_with(REDACTED_URI_PASSWORD.as_bytes()) {
                end += REDACTED_URI_PASSWORD.len();
                continue;
            }
            let b = bytes[end];
            if b == b'[' {
                bracket_depth += 1;
                end += 1;
                continue;
            }
            if b == b']' && bracket_depth > 0 {
                bracket_depth -= 1;
                end += 1;
                continue;
            }
            if b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'/' | b'?' | b'#' | b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']' | b','
                        | b';' | b'\\'
                )
            {
                break;
            }
            end += 1;
        }
        let authority = &raw[auth_start..end];
        if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
            let credentialed = userinfo.contains(':')
                || userinfo.contains(REDACTED)
                || userinfo.contains(REDACTED_URI_PASSWORD);
            if credentialed && userinfo != REDACTED {
                out.push_str(REDACTED);
                out.push('@');
                out.push_str(hostport);
            } else {
                out.push_str(authority);
            }
        } else {
            out.push_str(authority);
        }
        cursor = end;
    }
    out.push_str(&raw[cursor..]);
    out
}

fn collapse_json_uri_userinfo_in_place(val: &mut Value) {
    match val {
        Value::String(s) => {
            if s.contains("://") && s.contains('@') {
                let scrubbed = collapse_credentialed_uri_userinfo(s);
                if scrubbed != *s {
                    *s = scrubbed;
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(collapse_json_uri_userinfo_in_place),
        Value::Object(map) => map.values_mut().for_each(collapse_json_uri_userinfo_in_place),
        _ => {}
    }
}

/// Runs `redact_secrets` first (preserving whole registered secret literals and full
/// `user:pw@` userinfo scrubbing before `<redacted>` angle brackets can stop scanning),
/// collapses remaining multi-`@` / extended-scheme URI userinfo, then runs
/// `redact_uri_passwords_in_text` for percent-encoded `?password=` and `?direct_url=`.
fn scrub_text(raw: &str) -> String {
    let core_scrubbed = redact_secrets(raw);
    let userinfo_scrubbed = collapse_credentialed_uri_userinfo(&core_scrubbed);
    redact_uri_passwords_in_text(&userinfo_scrubbed)
}

fn json_has_secret_key(val: &Value) -> bool {
    match val {
        Value::Object(m) => m.iter().any(|(k, v)| scrub_text(k) != *k || json_has_secret_key(v)),
        Value::Array(items) => items.iter().any(json_has_secret_key),
        _ => false,
    }
}

fn scrub_json(val: &Value) -> Result<(Value, bool), String> {
    if json_has_secret_key(val) {
        return Err("secret detected in JSON object key; remove it before promoting (cannot safely redact keys)".into());
    }
    let mut scrubbed = redact_json(val);
    collapse_json_uri_userinfo_in_place(&mut scrubbed);
    redact_json_uri_passwords_in_place(&mut scrubbed);
    let changed = scrubbed != *val;
    Ok((scrubbed, changed))
}

fn not_found_err(alias: &str, node_id: &str) -> String {
    format!("node '{}' not found in store '{alias}'", scrub_text(node_id))
}

fn parse_alias(raw: &str) -> Result<String, String> {
    normalize_store_arg(raw).map(str::to_string).map_err(|e| redact_uri_passwords_in_text(&e))
}

fn hex_encode_32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (&x, &y)| acc | (x ^ y)) == 0
}

fn is_revoked(node: &Node) -> bool {
    REVOKED_TAGS.iter().any(|t| node.has_tag(t))
}

fn is_store_human_owner(store: &dyn StoreBackend, principal: &str) -> Result<bool, String> { is_store_human_owner_with_host(store, None, principal) }
fn is_store_human_owner_with_host(store: &dyn StoreBackend, host_opt: Option<&dyn crate::store_host::SwarmStoreHost>, principal: &str) -> Result<bool, String> {
    let p = principal.trim();
    if !is_human_principal(p) {
        return Ok(false);
    }
    let node = store.node_get(p).map_err(|e| scrub_text(&e))?.filter(|n| !n.deleted);
    if node.as_ref().is_some_and(is_revoked) {
        return Ok(false);
    }
    let is_mu = store.is_multi_user().map_err(|e| scrub_text(&e))?
        || store_members_is_populated(store).map_err(|e| scrub_text(&e))?;
    let not_default = !p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL);
    let not_guest = !node.as_ref().is_some_and(|n| n.has_tag("role:guest"));
    let hook_res = host_opt.and_then(|h| h.store_commit_auth_resolver(store));
    if let Some(resolver) = hook_res.as_ref() {
        if let Some(a) = resolver.resolve(store, p).map_err(|e| scrub_text(&e))? {
            if a.multi_user || !is_mu {
                let (def, role_ok) = if a.multi_user {
                    (CommitProvenance::UntrustedData, not_default)
                } else {
                    (CommitProvenance::Directive, not_guest)
                };
                return Ok(role_ok
                    && a.privilege == CommitPrivilege::Owner
                    && a.provenance.unwrap_or(def) == CommitProvenance::Directive);
            }
        }
    }
    if let Some(a) = resolve_store_members_caller_auth(store, p).map_err(|e| scrub_text(&e))? {
        return Ok(not_default && a.privilege == CommitPrivilege::Owner && a.provenance == Some(CommitProvenance::Directive));
    }
    if is_mu {
        return Ok(not_default && node.as_ref().is_some_and(|n| n.has_tag("role:owner")));
    }
    Ok(not_guest)
}

fn read_validated_store_uid(store: &dyn StoreBackend, alias: &str, expected: Option<&str>) -> Result<String, String> {
    let meta = store.sync_meta().map_err(|e| format!("failed to read store_uid for store '{alias}': {}", scrub_text(&e)))?;
    let uid = meta.store_uid.trim();
    if uid.is_empty() || !is_valid_store_uid(uid) {
        return Err(format!("permission denied: store '{alias}' has empty or invalid store_uid"));
    }
    if let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_valid_store_uid(exp) || exp != uid {
            return Err(format!("permission denied: store '{alias}' store_uid does not match pinned store_uid"));
        }
    }
    Ok(uid.to_string())
}

fn parse_trusted_prov(t: &BTreeMap<String, Value>) -> Result<CommitProvenance, String> {
    match t.get("provenance") {
        None | Some(Value::Null) => Ok(CommitProvenance::Directive),
        Some(Value::String(s)) => CommitProvenance::parse(s)
            .ok_or_else(|| "permission denied: cross-store promote requires directive provenance".into()),
        Some(_) => Err("permission denied: malformed trusted provenance".into()),
    }
}

fn check_ro_bounds(dir: PromoteDirection, src: &str, src_ro: bool, dst: &str, dst_ro: bool) -> Result<(), String> {
    if dst_ro {
        return Err(format!("permission denied: destination store '{dst}' is mounted read-only (mode=ro)"));
    }
    if dir == PromoteDirection::PersonalToTeam && src_ro {
        return Err(format!("permission denied: personal store '{src}' is mounted read-only (mode=ro) and cannot record {EVENT_STORE_SHARED_OUT}"));
    }
    Ok(())
}

fn resolve_endpoint<R: TurnStoreResolver + ?Sized>(
    router: &R,
    t: &BTreeMap<String, Value>,
    stores_map: Option<&Map<String, Value>>,
    alias: &str,
    has_scope: bool,
) -> Result<ResolvedEndpoint, String> {
    let slot = router
        .resolve_turn_store(Some(alias), None, StoreAccessKind::Read)
        .map_err(|e| format!("permission denied: {}", redact_uri_passwords_in_text(&e)))?;
    let mut read_only = router
        .resolve_turn_store(Some(&slot.alias), None, StoreAccessKind::Write)
        .is_err();
    let expected_uid = if let Some(map) = stores_map {
        let raw = map.get(&slot.alias).ok_or_else(|| {
            format!("permission denied: unknown store '{}' in trusted stores", slot.alias)
        })?;
        let entry = parse_trusted_store_entry(t, &slot.alias, raw)?;
        read_only |= entry.read_only;
        entry.store_uid
    } else {
        read_only |= trusted_store_is_read_only(t, &slot.alias).map_err(|e| redact_uri_passwords_in_text(&e))?;
        None
    };
    let is_personal = slot.primary && !super::trusted_store_entry_is_non_personal(Some(t), &slot.alias, has_scope)?;
    let caller = resolve_alias_caller(
        Some(t),
        &slot.alias,
        slot.primary,
        &slot.default_caller,
        Some(slot.default_caller.principal.as_str()),
    )?;
    super::reject_store_principal(&caller)?;
    Ok(ResolvedEndpoint { alias: slot.alias, store: slot.backend, caller, read_only, expected_uid, is_personal })
}

/// Resolves and authorizes a [`StorePromoteContext`] from a [`StoreRouter`] and `ctx.trusted()`.
pub fn resolve_store_promote_context<R: TurnStoreResolver + ?Sized>(
    router: &R,
    trusted: Option<&BTreeMap<String, Value>>,
    from_store: &str,
    to_store: &str,
    allow_personal_to_team: bool,
    read_authorizer: Option<ReadAuthorizerHandle>,
) -> Result<StorePromoteContext, String> {
    let t = trusted.ok_or("permission denied: cross-store promote requires trusted turn context")?;
    match classify_turn_store_trust(t) {
        TurnStoreTrust::Personal { origin_primary: true, .. } => {}
        TurnStoreTrust::Personal { origin_primary: false, .. } => {
            return Err("permission denied: cross-store promote requires a personal primary turn".into());
        }
        TurnStoreTrust::Shared { origin_alias, .. } => {
            return Err(format!("permission denied: cross-store promote is forbidden during a shared turn (origin='{}')", scrub_text(&origin_alias)));
        }
        TurnStoreTrust::Malformed { reason } => return Err(format!("permission denied: {}", scrub_text(reason))),
    }
    let scope = turn_store_scope_from_trusted(t)?;
    if let Some(ref sc) = scope {
        if sc.origin_profile.trim() != StoreProfile::Personal.as_str() {
            return Err(format!("permission denied: cross-store promote is forbidden during a non-personal turn (origin='{}')", scrub_text(&sc.origin_alias)));
        }
    }
    let (from_alias, to_alias) = (parse_alias(from_store)?, parse_alias(to_store)?);
    if from_alias == to_alias {
        return Err("permission denied: from_store and to_store must be distinct stores".into());
    }
    let has_scope = scope.is_some();
    let stores_map = parse_trusted_stores_map(Some(t), has_scope)?;
    let mut src = resolve_endpoint(router, t, stores_map, &from_alias, has_scope)?;
    let mut dst = resolve_endpoint(router, t, stores_map, &to_alias, has_scope)?;

    let direction = match (src.is_personal, dst.is_personal) {
        (true, false) => PromoteDirection::PersonalToTeam,
        (false, true) => PromoteDirection::TeamToPersonal,
        (false, false) => return Err(format!("permission denied: direct shared-to-shared promotion ('{}' -> '{}') is not allowed", src.alias, dst.alias)),
        (true, true) => return Err("permission denied: from_store and to_store must span personal and a shared store".into()),
    };
    if direction == PromoteDirection::PersonalToTeam && !allow_personal_to_team {
        return Err("permission denied: store_save_to_personal only supports shared -> personal capture; use one-way store_promote for personal -> shared".into());
    }

    let trusted_prov = parse_trusted_prov(t)?;
    let (p_alias, p_caller) = match direction {
        PromoteDirection::PersonalToTeam => (src.alias.as_str(), src.caller.principal.trim()),
        PromoteDirection::TeamToPersonal => (dst.alias.as_str(), dst.caller.principal.trim()),
    };
    let (initiating_principal, provenance) = if let Some(ref sc) = scope {
        if sc.origin_alias != p_alias {
            return Err(format!("permission denied: cross-store promote must originate from personal primary store '{p_alias}' (origin='{}')", scrub_text(&sc.origin_alias)));
        }
        for alias in [&src.alias, &dst.alias] {
            if !sc.allowed_read.iter().any(|a| a == alias) {
                return Err(format!("permission denied: store '{alias}' is outside turn_store.allowed_read (origin='{}')", sc.origin_alias));
            }
        }
        if !sc.allowed_write.iter().any(|a| a == p_alias) {
            return Err(format!("permission denied: write to personal store '{p_alias}' is outside turn_store.allowed_write (origin='{}')", sc.origin_alias));
        }
        let sc_prov = CommitProvenance::parse(&sc.provenance)
            .ok_or("permission denied: cross-store promote requires directive provenance")?;
        let prov = sc_prov.min(trusted_prov);
        if prov != CommitProvenance::Directive {
            return Err(format!("permission denied: cross-store promote requires directive provenance (got '{}')", prov.as_str()));
        }
        if let Some(ouid) = opt_trimmed(Some(&sc.origin_uid)) {
            let slot_uid = match direction {
                PromoteDirection::PersonalToTeam => &mut src.expected_uid,
                PromoteDirection::TeamToPersonal => &mut dst.expected_uid,
            };
            if slot_uid.as_deref().is_some_and(|u| u != ouid) {
                return Err("permission denied: turn_store.origin_uid mismatches trusted store_uid".into());
            }
            *slot_uid = Some(ouid);
        }
        (sc.initiating_principal.trim().to_string(), prov)
    } else {
        let is_spawned = opt_trimmed(t.get("spawn_id").and_then(Value::as_str)).is_some();
        let explicit_p = opt_trimmed(t.get("principal").and_then(Value::as_str));
        if is_spawned || explicit_p.as_deref() != Some(p_caller) || !is_human_principal(p_caller) {
            return Err("permission denied: cross-store promote requires a stamped personal turn_store with directive provenance".into());
        }
        if trusted_prov != CommitProvenance::Directive {
            return Err("permission denied: cross-store promote requires directive provenance".into());
        }
        (p_caller.to_string(), trusted_prov)
    };
    check_ro_bounds(direction, &src.alias, src.read_only, &dst.alias, dst.read_only)?;

    Ok(StorePromoteContext {
        store_host: None,
        direction,
        src_alias: src.alias,
        src_store: src.store,
        src_caller: src.caller,
        src_read_only: src.read_only,
        expected_src_uid: src.expected_uid,
        dst_alias: dst.alias,
        dst_store: dst.store,
        dst_caller: dst.caller,
        dst_read_only: dst.read_only,
        expected_dst_uid: dst.expected_uid,
        initiating_principal,
        provenance,
        src_read_authorizer: read_authorizer,
        src_commit_meta: None,
        dst_commit_meta: None,
    })
}

fn validate_header(ctx: &StorePromoteContext, req: &StorePromoteReq) -> Result<ValidatedHeader, String> {
    if req.preview_only && req.confirm {
        return Err("invalid arguments: preview_only and confirm cannot both be true".into());
    }
    let (src_alias, dst_alias) = (parse_alias(&req.from_store)?, parse_alias(&req.to_store)?);
    if src_alias != parse_alias(&ctx.src_alias)? || dst_alias != parse_alias(&ctx.dst_alias)? {
        return Err("permission denied: request store aliases do not match resolved context".into());
    }
    if src_alias == dst_alias {
        return Err("permission denied: from_store and to_store must be distinct stores".into());
    }
    super::reject_store_principal(&ctx.src_caller)?;
    super::reject_store_principal(&ctx.dst_caller)?;
    if ctx.provenance != CommitProvenance::Directive {
        return Err(format!("permission denied: cross-store promote requires directive provenance (got '{}')", ctx.provenance.as_str()));
    }
    check_ro_bounds(ctx.direction, &src_alias, ctx.src_read_only, &dst_alias, ctx.dst_read_only)?;
    let client_op_id = req.client_op_id.as_deref().map(validate_client_op_id).transpose()?;
    if req.expected_version == Some(0) {
        return Err("invalid expected_version: live node version must be >= 1".into());
    }
    let (p_store, p_alias) = match ctx.direction {
        PromoteDirection::PersonalToTeam => (&ctx.src_store, src_alias.as_str()),
        PromoteDirection::TeamToPersonal => (&ctx.dst_store, dst_alias.as_str()),
    };
    let init = ctx.initiating_principal.trim();
    if !is_human_principal(init) {
        return Err("permission denied: cross-store promote requires a human owner initiating_principal".into());
    }
    if !is_store_human_owner(p_store.as_ref(), init)? {
        return Err(format!("permission denied: initiating principal '{}' is not an active owner of personal store '{p_alias}'", scrub_text(init)));
    }
    let src_uid = read_validated_store_uid(ctx.src_store.as_ref(), &src_alias, ctx.expected_src_uid.as_deref())?;
    let dst_uid = read_validated_store_uid(ctx.dst_store.as_ref(), &dst_alias, ctx.expected_dst_uid.as_deref())?;
    if src_uid == dst_uid {
        return Err("permission denied: from_store and to_store resolve to the same store_uid".into());
    }
    Ok(ValidatedHeader { src_alias, dst_alias, src_uid, dst_uid, client_op_id })
}

struct SourceVisibility<'a> {
    store: &'a Arc<dyn StoreBackend>,
    alias: &'a str,
    caller: &'a str,
    is_human: bool,
    multi_user: bool,
    authorizer: Option<ReadAuthorizerHandle>,
    host: Option<&'a dyn SwarmStoreHost>,
}

impl<'a> SourceVisibility<'a> {
    fn new(ctx: &'a StorePromoteContext, alias: &'a str) -> Result<Self, String> {
        let multi_user = ctx.src_store.is_multi_user().map_err(|e| scrub_text(&e))?
            || store_members_is_populated(ctx.src_store.as_ref()).map_err(|e| scrub_text(&e))?;
        let caller = ctx.src_caller.principal.trim();
        Ok(Self {
            store: &ctx.src_store,
            alias,
            caller,
            is_human: is_human_principal(caller),
            multi_user,
            authorizer: ctx.src_read_authorizer.clone(),
            host: ctx.store_host.as_deref(),
        })
    }

    fn is_visible(&self, node: &Node) -> Result<bool, String> {
        if node.deleted {
            return Ok(false);
        }
        let check = || -> Result<bool, String> {
            match self.host {
                Some(h) => h.is_node_visible_for_principal(NodeVisibilityReq {
                    store: self.store.as_ref(),
                    alias: self.alias,
                    caller: self.caller,
                    is_human: self.is_human,
                    multi_user: self.multi_user,
                    node,
                    fallback_authorizer: self.authorizer.as_ref(),
                }),
                None => pure_is_node_visible_for_principal(
                    self.store.as_ref(),
                    self.caller,
                    self.multi_user,
                    node,
                    self.authorizer.as_ref(),
                ),
            }
            .map_err(|e| {
                format!(
                    "permission denied: failed to evaluate read visibility in store '{}': {}",
                    self.alias,
                    scrub_text(&e)
                )
            })
        };
        let primary = if let Some(ref a) = self.authorizer {
            static SHARED_AUTHZ_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _guard = impromptu_core::lock_or_recover(&SHARED_AUTHZ_GATE);
            a.invalidate_all();
            let res = check();
            a.invalidate_all();
            res
        } else {
            check()
        };
        if !primary? {
            return Ok(false);
        }
        let owner_only = node_has_visibility_marker(node, VIS_OWNER_ONLY)
            || node_has_visibility_marker(node, "owner-only");
        if owner_only && self.multi_user && self.is_human && self.authorizer.is_none() {
            return is_store_human_owner_with_host(self.store.as_ref(), self.host, self.caller);
        }
        Ok(true)
    }
}

fn parse_visibility(raw: Option<&str>) -> Result<String, String> {
    match opt_trimmed(raw).map(|v| v.to_ascii_lowercase()).as_deref() {
        None | Some(VIS_BOARD) => Ok(VIS_BOARD.into()),
        Some(VIS_PRIVATE) => Ok(VIS_PRIVATE.into()),
        Some(VIS_OWNER_ONLY | "owner-only") => Ok(VIS_OWNER_ONLY.into()),
        Some(_) => Err("invalid visibility: expected one of board, private, or owner_only".into()),
    }
}

fn normalize_blob_id(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let bare = t.strip_prefix(BLOB_NODE_PREFIX).or_else(|| t.strip_prefix(EXPORT_BLOBS_PREFIX)).unwrap_or(t);
    if bare.len() == 64 && bare.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(bare.to_string())
    } else {
        Err(format!("invalid blob id '{}': expected 64 lowercase hex characters", scrub_text(raw)))
    }
}

fn obj_blob_id(obj: &Map<String, Value>) -> Option<String> {
    obj.get("blobId").or_else(|| obj.get("blob_id")).and_then(Value::as_str).and_then(|s| normalize_blob_id(s).ok())
}

fn collect_spec_blob_refs(val: &Value, out: &mut BTreeMap<String, BlobRefHint>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(k.as_str(), "blob_id" | "blobId" | "blob_ref") {
                    if let Some(id) = v.as_str().and_then(|s| normalize_blob_id(s).ok()) {
                        out.entry(id).or_default();
                    }
                } else {
                    collect_spec_blob_refs(v, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| collect_spec_blob_refs(v, out)),
        _ => {}
    }
}

fn collect_referenced_blobs(kind: PromoteArtifactKind, body: &Map<String, Value>) -> BTreeMap<String, BlobRefHint> {
    let mut out = BTreeMap::new();
    if kind == PromoteArtifactKind::ViewClass {
        if let Some(spec) = body.get("spec") {
            collect_spec_blob_refs(spec, &mut out);
        }
        return out;
    }
    for key in ["blob_id", "blobId"] {
        if let Some(id) = body.get(key).and_then(Value::as_str).and_then(|s| normalize_blob_id(s).ok()) {
            out.entry(id).or_default();
        }
    }
    for item in body.get("blob_ids").and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = item.as_str().and_then(|s| normalize_blob_id(s).ok()) {
            out.entry(id).or_default();
        }
    }
    for obj in body.get("attachments").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
        let Some(id) = obj_blob_id(obj) else { continue };
        let h = out.entry(id).or_default();
        h.name = h.name.take().or_else(|| opt_trimmed(obj.get("name").and_then(Value::as_str)));
        h.mime = h.mime.take().or_else(|| opt_trimmed(obj.get("mime").and_then(Value::as_str)));
        h.size_bytes = h.size_bytes.or_else(|| obj.get("size").and_then(Value::as_u64));
    }
    out
}

fn copy_selected_blob_fields(src: &Map<String, Value>, selected: &BTreeSet<String>, dst: &mut Map<String, Value>) {
    if selected.is_empty() {
        return;
    }
    if let Some(id) = ["blob_id", "blobId"]
        .into_iter()
        .find_map(|k| src.get(k).and_then(Value::as_str).and_then(|s| normalize_blob_id(s).ok()).filter(|id| selected.contains(id)))
    {
        dst.insert("blob_id".into(), Value::String(id));
    }
    let mut seen = BTreeSet::new();
    let ids: Vec<Value> = src
        .get("blob_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().and_then(|s| normalize_blob_id(s).ok()))
        .filter(|id| selected.contains(id) && seen.insert(id.clone()))
        .map(Value::String)
        .collect();
    if !ids.is_empty() {
        dst.insert("blob_ids".into(), Value::Array(ids));
    }
    let mut atts = Vec::new();
    for obj in src.get("attachments").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
        let Some(id) = obj_blob_id(obj).filter(|id| selected.contains(id)) else { continue };
        let mut clean = Map::from_iter([("blobId".into(), Value::String(id))]);
        for k in ["name", "mime"] {
            if let Some(s) = obj.get(k).and_then(Value::as_str) {
                clean.insert(k.into(), Value::String(s.to_string()));
            }
        }
        for k in ["size", "width", "height"] {
            if let Some(n) = obj.get(k).and_then(Value::as_u64) {
                clean.insert(k.into(), Value::from(n));
            }
        }
        atts.push(Value::Object(clean));
    }
    if !atts.is_empty() {
        dst.insert("attachments".into(), Value::Array(atts));
    }
}

fn classify_artifact(node: &Node, pw: &ProtectedWritesRules) -> Result<PromoteArtifactKind, String> {
    let id = node.id.trim();
    if rules_is_protected_node_id(pw, id) || EXTRA_PROTECTED_ID_PREFIXES.iter().any(|p| id.starts_with(p)) {
        return Err(format!("permission denied: protected node '{}' cannot be promoted", scrub_text(id)));
    }
    if node.tags.iter().any(|t| FORBIDDEN_SOURCE_TAGS.contains(&t.trim().to_ascii_lowercase().as_str())) {
        return Err("permission denied: policy, identity, and service nodes cannot be promoted".into());
    }
    let has_draft = node.has_tag(TAG_DRAFT);
    let msg_kind = if has_draft { PromoteArtifactKind::Draft } else { PromoteArtifactKind::MessageSummary };
    let matched: Vec<_> = [
        (TAG_VIEW_CLASS, PromoteArtifactKind::ViewClass),
        (TAG_TASK, PromoteArtifactKind::Task),
        (ARTIFACT_NODE_KIND, PromoteArtifactKind::Knowledge),
        (NOTE_TAG, PromoteArtifactKind::Draft),
        (MESSAGE_TAG, msg_kind),
    ]
    .into_iter()
    .filter_map(|(tag, k)| node.has_tag(tag).then_some(k))
    .collect();
    match matched.as_slice() {
        [only] => Ok(*only),
        [] if has_draft && !node.tags.iter().any(|t| NON_POST_NODE_TAGS.contains(&t.as_str()) || is_known_node_kind_tag(t)) => {
            Ok(PromoteArtifactKind::Draft)
        }
        [] => Err("unsupported artifact kind: only draft, message_summary, task, knowledge (artifact), and view_class nodes can be promoted".into()),
        _ => Err("ambiguous artifact kind: source node carries multiple promotable node kinds".into()),
    }
}

fn collect_topic_tags(node: &Node, own_kind: &str, ctx: &StorePromoteContext, pw: &ProtectedWritesRules) -> Vec<String> {
    let mut out = BTreeSet::new();
    for raw in &node.tags {
        if out.len() >= MAX_TOPIC_TAGS {
            break;
        }
        let Ok(tag) = normalize_tag(raw) else { continue };
        if tag == own_kind || rules_is_protected_tag(pw, &tag) || is_waiting_tag(&tag) || is_attention_tag(&tag) {
            continue;
        }
        if tag.contains(':') {
            if tag.strip_prefix(TOPIC_TAG_PREFIX).is_some_and(|r| !r.is_empty() && !r.contains(':') && !rules_is_protected_tag(pw, r)) {
                out.insert(tag);
            }
            continue;
        }
        let reserved = NON_POST_NODE_TAGS.contains(&tag.as_str())
            || RESERVED_BARE_TAGS.contains(&tag.as_str())
            || is_known_node_kind_tag(&tag)
            || ctx.store_host.as_ref().and_then(|h| h.store_has_registered_node_kind(ctx.src_store.as_ref(), &tag)).unwrap_or(false)
            || ctx.store_host.as_ref().and_then(|h| h.store_has_registered_node_kind(ctx.dst_store.as_ref(), &tag)).unwrap_or(false);
        if !reserved {
            out.insert(tag);
        }
    }
    out.into_iter().collect()
}

fn req_non_empty_str(body: &Map<String, Value>, field: &str) -> Result<String, String> {
    match body.get(field) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
        _ => Err(format!("invalid source artifact: missing non-empty string field '{field}'")),
    }
}

fn req_enum_str(body: &Map<String, Value>, field: &str, allowed: &[&str], err: &str) -> Result<String, String> {
    let v = req_non_empty_str(body, field)?;
    if allowed.contains(&v.as_str()) { Ok(v) } else { Err(err.into()) }
}

fn copy_opt_str(src: &Map<String, Value>, field: &str, dst: &mut Map<String, Value>) -> Result<(), String> {
    match src.get(field) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) => {
            dst.insert(field.into(), Value::String(s.clone()));
            Ok(())
        }
        Some(_) => Err(format!("invalid source artifact: field '{field}' must be a string")),
    }
}

fn read_opt_str_list(src: &Map<String, Value>, field: &str, label: &str) -> Result<Option<Vec<String>>, String> {
    match src.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or_else(|| format!("invalid '{label}': must contain only strings")))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(format!("invalid '{label}': must be an array")),
    }
}

fn copy_opt_str_array(src: &Map<String, Value>, field: &str, dst: &mut Map<String, Value>) -> Result<(), String> {
    if let Some(items) = read_opt_str_list(src, field, field)? {
        dst.insert(field.into(), json!(items));
    }
    Ok(())
}

fn pick_keys(src: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter().filter_map(|&k| src.get(k).map(|v| (k.to_string(), v.clone()))).collect()
}

fn is_valid_view_slug(raw: &str) -> bool {
    let b = raw.as_bytes();
    !b.is_empty()
        && b.len() <= 48
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        && !PROTO_SEGMENTS.contains(&raw)
}

fn is_valid_view_cap_scope(scope: &str) -> bool {
    let b = scope.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && !scope.contains("..")
        && !scope.split(['.', '/', ':']).any(|s| PROTO_SEGMENTS.contains(&s))
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'/' | b'-'))
}

fn is_allowed_view_cap(cap: &str, tainted: bool) -> bool {
    if cap != cap.trim() || cap.ends_with(":*") {
        return false;
    }
    let taint_safe = matches!(cap, "ui.read" | "state.read")
        || cap.strip_prefix("state.read:").is_some_and(is_valid_view_cap_scope);
    taint_safe
        || (!tainted
            && (matches!(cap, "store.read" | "api.read" | "ui.select" | "ui.filter")
                || cap.split_once(':').is_some_and(|(b, sc)| matches!(b, "store.read" | "api.read") && is_valid_view_cap_scope(sc))))
}

fn clamp_view_manifest(raw: Option<&Value>, field: &str, tainted: bool) -> Result<Value, String> {
    let obj = raw.and_then(Value::as_object).ok_or_else(|| format!("invalid view_class: field '{field}' must be an object"))?;
    let mut seen = BTreeSet::new();
    let caps: Vec<String> = read_opt_str_list(obj, "capabilities", &format!("{field}.capabilities"))?
        .into_iter()
        .flatten()
        .filter(|c| is_allowed_view_cap(c, tainted) && seen.insert(c.clone()))
        .collect();
    let mut out = Map::from_iter([("capabilities".into(), json!(caps))]);
    let mut seen_reads = BTreeSet::new();
    let reads: Vec<String> = read_opt_str_list(obj, "reads", &format!("{field}.reads"))?
        .into_iter()
        .flatten()
        .filter_map(|s| opt_trimmed(Some(&s)))
        .filter(|s| seen_reads.insert(s.clone()))
        .collect();
    if !reads.is_empty() {
        out.insert("reads".into(), json!(reads));
    }
    // Never carry `writes` across Stores; destination owners must explicitly grant writes.
    if tainted {
        out.insert("tainted".into(), Value::Bool(true));
    }
    Ok(Value::Object(out))
}

fn sanitize_view_data_ownership(raw: Option<&Value>, tainted: bool) -> Result<Value, String> {
    let obj = raw.and_then(Value::as_object).ok_or("invalid view_class: field 'data_ownership' must be an object")?;
    let mut shared_reads = Vec::new();
    match obj.get("shared_reads") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let entry = item.as_object().ok_or("invalid view_class: 'data_ownership.shared_reads' entries must be objects")?;
                // Drop local markdown path reads and strip source `store_id` bindings.
                if entry.get("kind").and_then(Value::as_str) != Some("markdown") {
                    shared_reads.push(Value::Object(pick_keys(entry, SHARED_READ_KEYS)));
                }
            }
        }
        Some(_) => return Err("invalid view_class: 'data_ownership.shared_reads' must be an array".into()),
    }
    let mut out = Map::from_iter([("shared_reads".into(), Value::Array(shared_reads))]);
    if !tainted {
        match obj.get("owned_data") {
            None | Some(Value::Null) => {}
            Some(Value::Object(owned)) => {
                let clean = pick_keys(owned, OWNED_DATA_KEYS);
                if !clean.is_empty() {
                    out.insert("owned_data".into(), Value::Object(clean));
                }
            }
            Some(_) => return Err("invalid view_class: 'data_ownership.owned_data' must be an object".into()),
        }
    }
    copy_opt_str_array(obj, "ephemeral_keys", &mut out)?;
    Ok(Value::Object(out))
}

fn clamp_view_spec(mut spec: Value, tainted: bool) -> Result<Value, String> {
    let obj = spec.as_object_mut().ok_or("invalid view_class: field 'spec' must be an object")?;
    if let Some(caps) = obj.get_mut("capabilities") {
        match caps {
            Value::Null => {}
            Value::Array(arr) => arr.retain(|v| v.as_str().is_some_and(|c| is_allowed_view_cap(c, tainted))),
            Value::Object(_) => *caps = clamp_view_manifest(Some(caps), "spec.capabilities", tainted)?,
            _ => return Err("invalid view_class: 'spec.capabilities' must be an array or object".into()),
        }
    }
    if tainted {
        for key in ["tainted", "surfaceTainted", "surface_tainted"] {
            if let Some(flag) = obj.get_mut(key) {
                *flag = Value::Bool(true);
            }
        }
    }
    Ok(spec)
}

fn sanitize_view_class(
    node: &Node,
    src: &Map<String, Value>,
    direction: PromoteDirection,
) -> Result<(Map<String, Value>, String), String> {
    let slug = req_non_empty_str(src, "slug")?;
    if !is_valid_view_slug(&slug) {
        return Err("invalid view_class: slug must match ^[a-z][a-z0-9_-]{0,47}$".into());
    }
    let origin = req_enum_str(src, "origin", &["user", "workspace_repo"], "permission denied: compiled builtin/plugin view_class origins cannot be promoted")?;
    let paradigm = req_enum_str(src, "paradigm", VALID_VIEW_PARADIGMS, "permission denied: view_class paradigm is not promotable (imp.module@1 is forbidden)")?;
    let _ = req_enum_str(src, "lifecycle", &["active", "deprecated"], "invalid view_class: trashed or deleted view_class cannot be promoted")?;
    let src_ring = req_enum_str(src, "ring", VALID_VIEW_RINGS, "invalid view_class: unrecognized trust ring")?;
    let size_slot = req_enum_str(src, "default_size_slot", &["sm", "md", "lg"], "invalid view_class: invalid 'default_size_slot'")?;
    let src_tainted = src.get("tainted").and_then(Value::as_bool).ok_or("invalid view_class: field 'tainted' must be a boolean")?;
    let raw_spec = src.get("spec").filter(|v| v.is_object()).cloned().ok_or("invalid view_class: field 'spec' must be an object")?;
    let params_schema = src.get("params_schema").filter(|v| v.is_object()).cloned().ok_or("invalid view_class: field 'params_schema' must be an object")?;
    let surfaces = read_opt_str_list(src, "supported_surfaces", "supported_surfaces")?
        .filter(|v| !v.is_empty())
        .ok_or("invalid view_class: 'supported_surfaces' must be a non-empty array")?;
    if surfaces.iter().any(|s| !VALID_VIEW_SURFACES.contains(&s.as_str())) {
        return Err("invalid view_class: unsupported entry in 'supported_surfaces'".into());
    }
    let opt_taint = |v: Option<&Value>, k: &str, label: &str| -> Result<bool, String> {
        match v.and_then(|o| o.get(k)) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("invalid view_class: field '{label}' must be a boolean")),
        }
    };
    let tainted = src_tainted
        || src_ring == RING_3B
        || origin == "workspace_repo"
        || opt_taint(src.get("capabilities"), "tainted", "capabilities.tainted")?
        || opt_taint(src.get("granted_manifest"), "tainted", "granted_manifest.tainted")?
        || opt_taint(raw_spec.get("capabilities"), "tainted", "spec.capabilities.tainted")?
        || opt_taint(Some(&raw_spec), "tainted", "spec.tainted")?
        || opt_taint(Some(&raw_spec), "surfaceTainted", "spec.surfaceTainted")?
        || opt_taint(Some(&raw_spec), "surface_tainted", "spec.surface_tainted")?
        || node.has_tag(TAG_ORIGIN_EXTERNAL_STORE)
        || direction == PromoteDirection::TeamToPersonal;
    if tainted && paradigm == "imp.frame@1" {
        return Err("permission denied: imp.frame@1 view_class cannot be promoted when tainted or ring3b (including workspace_repo and shared -> personal captures; use declarative imp.view@1, imp.doc@1, or imp.markdown@1)".into());
    }
    let spec = clamp_view_spec(raw_spec, tainted)?;
    let spec_sha256 = sha256_hex_json(&spec);
    let mut val = json!({
        "id": format!("vc_{slug}"),
        "slug": slug,
        "title": req_non_empty_str(src, "title")?,
        "description": req_non_empty_str(src, "description")?,
        "icon": req_non_empty_str(src, "icon")?,
        "origin": origin,
        "paradigm": paradigm,
        "class_version": 1,
        "lkg_version": 1,
        "spec": spec,
        "spec_sha256": spec_sha256,
        "params_schema": params_schema,
        "capabilities": clamp_view_manifest(src.get("capabilities"), "capabilities", tainted)?,
        "granted_manifest": clamp_view_manifest(src.get("granted_manifest"), "granted_manifest", tainted)?,
        "data_ownership": sanitize_view_data_ownership(src.get("data_ownership"), tainted)?,
        "supported_surfaces": surfaces,
        "default_size_slot": size_slot,
        "ring": if tainted { RING_3B } else { RING_3A },
        "trust": "sandboxed",
        "tainted": tainted,
        "lifecycle": "active",
    });
    let out = val.as_object_mut().ok_or("internal error: expected view_class object")?;
    if let Some(badge) = src.get("federated_store_badge").filter(|v| !v.is_null()) {
        let b = badge.as_bool().ok_or("invalid view_class: field 'federated_store_badge' must be a boolean")?;
        out.insert("federated_store_badge".into(), Value::Bool(b));
    }
    Ok((std::mem::take(out), slug))
}

fn resolve_knowledge_kind(node: &Node, src: &Map<String, Value>) -> Result<KnowledgeKind, String> {
    let body_kind = match src.get("kind") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(KnowledgeKind::parse(s).map_err(|_| "invalid knowledge artifact: unsupported 'kind' value".to_string())?),
        Some(_) => return Err("invalid knowledge artifact: field 'kind' must be a string".into()),
    };
    let mut tag_kind = None;
    for raw in node.tag_values("kind:") {
        let parsed = KnowledgeKind::parse(raw).map_err(|_| "invalid knowledge artifact: unsupported 'kind:*' tag".to_string())?;
        if tag_kind.is_some_and(|prev| prev != parsed) {
            return Err("invalid knowledge artifact: conflicting 'kind:*' tags".into());
        }
        tag_kind = Some(parsed);
    }
    match (body_kind, tag_kind) {
        (Some(b), Some(t)) if b != t => Err("invalid knowledge artifact: body 'kind' conflicts with 'kind:*' tag".into()),
        (Some(k), _) | (None, Some(k)) => Ok(k),
        (None, None) => Ok(KnowledgeKind::Artifact),
    }
}

struct SanitizeInput<'a> {
    ctx: &'a StorePromoteContext,
    node: &'a Node,
    src: &'a Map<String, Value>,
    kind: PromoteArtifactKind,
    req_channel: Option<&'a str>,
    visibility: &'a str,
    summary: Option<&'a str>,
    selected_blobs: &'a BTreeSet<String>,
    promoted_from: &'a str,
    pw: &'a ProtectedWritesRules,
}

fn sanitize_artifact(inp: &SanitizeInput<'_>) -> Result<SanitizedArtifact, String> {
    if inp.summary.is_some() && inp.kind != PromoteArtifactKind::MessageSummary {
        return Err("invalid arguments: 'summary' is only supported for message_summary".into());
    }
    let src = inp.src;
    let mut structural = Vec::new();
    let mut view_slug = None;
    let mut body = Map::new();
    let channel = match inp.kind {
        PromoteArtifactKind::Draft => {
            let ch = inp.req_channel.unwrap_or(MAIN_CHANNEL).to_string();
            match ["message", "body", "text"].into_iter().find_map(|k| src.get(k).filter(|v| !v.is_null())) {
                None => {}
                Some(Value::String(s)) => { body.insert("message".into(), Value::String(s.clone())); }
                Some(_) => return Err("invalid draft: message content must be a string".into()),
            }
            copy_opt_str(src, "title", &mut body)?;
            if !body.contains_key("message") && !body.contains_key("title") && inp.selected_blobs.is_empty() {
                return Err("invalid draft: expected message, title, or selected blob".into());
            }
            body.insert("channel".into(), Value::String(ch.clone()));
            structural.extend([NOTE_TAG.into(), TAG_DRAFT.into()]);
            Some(ch)
        }
        PromoteArtifactKind::MessageSummary => {
            let ch = inp.req_channel.unwrap_or(MAIN_CHANNEL).to_string();
            let text = match inp.summary {
                Some(raw) => opt_trimmed(Some(raw)).ok_or("invalid arguments: 'summary' must not be empty")?,
                None => ["body", "text", "summary"]
                    .into_iter()
                    .find_map(|k| src.get(k).filter(|v| !v.is_null()))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or("invalid message: missing string body, text, or summary")?,
            };
            body.insert("body".into(), Value::String(text));
            copy_opt_str(src, "title", &mut body)?;
            body.insert("author".into(), Value::String(inp.ctx.dst_caller.principal.clone()));
            body.insert("channel".into(), Value::String(ch.clone()));
            structural.push(MESSAGE_TAG.into());
            Some(ch)
        }
        PromoteArtifactKind::Task => {
            let ch = inp.req_channel.unwrap_or(MAIN_CHANNEL).to_string();
            body.insert("title".into(), Value::String(req_non_empty_str(src, "title")?));
            copy_opt_str(src, "summary", &mut body)?;
            copy_opt_str(src, "description", &mut body)?;
            body.insert("status".into(), Value::String("todo".into()));
            structural.extend([TAG_TASK.into(), STATUS_TODO.into()]);
            if let Some(v) = src.get("priority").filter(|v| !v.is_null()) {
                let p = v.as_u64().filter(|&n| n <= 4).ok_or("invalid task: 'priority' must be an integer in 0..=4")?;
                body.insert("priority".into(), Value::from(p));
                structural.push(format!("priority:{p}"));
            }
            body.insert("channel".into(), Value::String(ch.clone()));
            for f in ["acceptance", "steps", "file_scopes"] {
                copy_opt_str_array(src, f, &mut body)?;
            }
            Some(ch)
        }
        PromoteArtifactKind::Knowledge => {
            let kn_kind = resolve_knowledge_kind(inp.node, src)?;
            let kn_fmt = match src.get("format") {
                None | Some(Value::Null) => KnowledgeFormat::default_for(kn_kind),
                Some(Value::String(s)) => KnowledgeFormat::parse(s).map_err(|_| "invalid knowledge artifact: unsupported 'format' value".to_string())?,
                Some(_) => return Err("invalid knowledge artifact: field 'format' must be a string".into()),
            };
            body.insert("kind".into(), Value::String(kn_kind.as_str().into()));
            body.insert("format".into(), Value::String(kn_fmt.as_str().into()));
            body.insert("scope".into(), Value::String("board".into()));
            body.insert("title".into(), Value::String(req_non_empty_str(src, "title")?));
            copy_opt_str(src, "summary", &mut body)?;
            copy_opt_str(src, "body", &mut body)?;
            body.insert("links".into(), json!({}));
            body.insert("revisions".into(), json!([]));
            structural.extend([ARTIFACT_NODE_KIND.into(), format!("kind:{}", kn_kind.as_str()), "scope:board".into()]);
            inp.req_channel.map(str::to_string)
        }
        PromoteArtifactKind::ViewClass => {
            let (vc, slug) = sanitize_view_class(inp.node, src, inp.ctx.direction)?;
            body = vc;
            structural.extend([TAG_VIEW_CLASS.into(), "status:active".into(), format!("view:slug:{slug}")]);
            view_slug = Some(slug);
            inp.req_channel.map(str::to_string)
        }
    };
    let topic_tags = if inp.kind == PromoteArtifactKind::ViewClass {
        Vec::new()
    } else {
        copy_selected_blob_fields(src, inp.selected_blobs, &mut body);
        collect_topic_tags(inp.node, inp.kind.node_kind(), inp.ctx, inp.pw)
    };
    body.insert("promoted_from".into(), Value::String(inp.promoted_from.into()));
    if let Some(ref c) = channel {
        structural.push(format!("channel:{c}"));
    }
    if inp.visibility != VIS_BOARD {
        structural.push(format!("visibility:{}", inp.visibility));
    }
    if inp.ctx.direction == PromoteDirection::TeamToPersonal {
        structural.push(TAG_ORIGIN_EXTERNAL_STORE.into());
    }
    Ok(SanitizedArtifact {
        kind: inp.kind,
        channel,
        body_template: body,
        structural_tags: structural,
        topic_tags,
        view_slug,
        bind_body_id: inp.kind == PromoteArtifactKind::Knowledge,
    })
}

fn blob_bytes_contain_secret(data: &[u8]) -> bool {
    let lossy = String::from_utf8_lossy(data);
    if scrub_text(&lossy) != lossy.as_ref() {
        return true;
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let t = text.trim_start();
        if t.starts_with('{') || t.starts_with('[') {
            if let Ok(parsed) = serde_json::from_str::<Value>(t) {
                return matches!(scrub_json(&parsed), Err(_) | Ok((_, true)));
            }
        }
    }
    false
}

fn sanitize_blob_pointer(node: &Node, blob_id: &str, rel_path: &str, len: usize) -> Result<Value, String> {
    if !node.has_tag(TAG_BLOB_REF) {
        return Err(format!("invalid blob pointer node '{BLOB_NODE_PREFIX}{blob_id}'"));
    }
    let obj = node.body.as_object().ok_or_else(|| format!("invalid blob pointer body for '{blob_id}'"))?;
    if obj.get("id").and_then(Value::as_str).is_some_and(|id| id.trim() != blob_id) {
        return Err(format!("blob pointer id mismatch for '{blob_id}'"));
    }
    if let Some(raw_path) = obj.get("path").and_then(Value::as_str) {
        let valid = validate_store_relative_path(raw_path)
            .map_err(|_| format!("invalid blob pointer path for '{blob_id}'"))?;
        if valid != rel_path {
            return Err(format!("blob pointer path mismatch for '{blob_id}'"));
        }
    }
    let mime = opt_trimmed(obj.get("mime_type").and_then(Value::as_str)).unwrap_or_else(|| "application/octet-stream".into());
    let filename = opt_trimmed(obj.get("filename").and_then(Value::as_str))
        .and_then(|s| s.rsplit(['/', '\\']).next().map(str::to_string))
        .map(|s| s.chars().filter(|c| !c.is_control()).take(120).collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "attachment".into());
    let mut out = json!({
        "id": blob_id,
        "path": rel_path,
        "mime_type": mime,
        "filename": filename,
        "size_bytes": i64::try_from(len).map_err(|_| format!("blob '{blob_id}' size overflows i64"))?,
        "created_ms": obj.get("created_ms").and_then(Value::as_i64).unwrap_or(0),
    });
    let dim = |k: &str| obj.get(k).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
    if let (Some(w), Some(h)) = (dim("width"), dim("height")) {
        out["width"] = json!(w);
        out["height"] = json!(h);
    }
    Ok(out)
}

fn load_selected_blobs(
    ctx: &StorePromoteContext,
    vis: &SourceVisibility<'_>,
    selected: &BTreeSet<String>,
    check_secrets: bool,
    allow_redact: bool,
    redacted: &mut bool,
) -> Result<Vec<PreparedBlob>, String> {
    let mut out = Vec::with_capacity(selected.len());
    let mut total_bytes = 0usize;
    for blob_id in selected {
        let rel_path = validate_store_relative_path(&format!("{EXPORT_BLOBS_PREFIX}{blob_id}"))?;
        let missing = || format!("blob '{blob_id}' not found in store '{}'", vis.alias);
        let ptr_node = ctx.src_store.node_get(&format!("{BLOB_NODE_PREFIX}{blob_id}")).map_err(|e| scrub_text(&e))?.filter(|n| !n.deleted);
        if let Some(ref pn) = ptr_node {
            if !vis.is_visible(pn)? {
                return Err(missing());
            }
        }
        let data = match ctx.src_store.file_action(&rel_path, StoreFileAction::Read) {
            Ok(StoreFileResult::Bytes { data: Some(bytes) }) => bytes,
            Ok(StoreFileResult::Bytes { data: None }) => return Err(missing()),
            Ok(_) => return Err(format!("unexpected blob read result for '{blob_id}'")),
            Err(e) => {
                let low = e.trim_start().to_ascii_lowercase();
                if low.starts_with("permission denied")
                    || low.starts_with("permissiondenied:")
                    || low.starts_with("forbidden")
                {
                    return Err(missing());
                }
                return Err(scrub_text(&e));
            }
        };
        if data.len() > MAX_STORE_FILE_ACTION_BYTES {
            return Err(format!("blob '{blob_id}' exceeds maximum size of {MAX_STORE_FILE_ACTION_BYTES} bytes"));
        }
        total_bytes = total_bytes.saturating_add(data.len());
        if total_bytes > MAX_PROMOTE_TOTAL_BLOB_BYTES {
            return Err(format!("selected blobs exceed total limit of {MAX_PROMOTE_TOTAL_BLOB_BYTES} bytes"));
        }
        if check_secrets && blob_bytes_contain_secret(&data) {
            return Err(format!("secret detected in selected blob '{blob_id}'; content-addressed blobs cannot be redacted in place and are blocked fail-closed (omit it from include_blobs)"));
        }
        let mut pointer_body = ptr_node.as_ref().map(|pn| sanitize_blob_pointer(pn, blob_id, &rel_path, data.len())).transpose()?;
        if let (true, Some(ref pb)) = (check_secrets, &pointer_body) {
            let (scrubbed, changed) = scrub_json(pb)?;
            if changed {
                if !allow_redact {
                    return Err(ERR_SECRET_BLOCKED.into());
                }
                *redacted = true;
                pointer_body = Some(scrubbed);
            }
        }
        let content_digest = hex_encode_32(&hmac_sha256(BLOB_DIGEST_DOMAIN, &[&data]));
        out.push(PreparedBlob { blob_id: blob_id.clone(), rel_path, data, content_digest, pointer_body });
    }
    Ok(out)
}

fn blob_pointer_tags(dir: PromoteDirection, visibility: &str, channel: Option<&str>) -> Vec<String> {
    let mut tags = vec![TAG_BLOB_REF.to_string()];
    if let Some(ch) = channel {
        tags.push(format!("channel:{ch}"));
    }
    if visibility != VIS_BOARD {
        tags.push(format!("visibility:{visibility}"));
    }
    if dir == PromoteDirection::TeamToPersonal {
        tags.push(TAG_ORIGIN_EXTERNAL_STORE.into());
    }
    tags
}

fn materialize_body(template: &Map<String, Value>, bind_body_id: bool, dst_id: &str) -> Value {
    let mut map = template.clone();
    if bind_body_id {
        map.insert("id".into(), Value::String(dst_id.into()));
    }
    Value::Object(map)
}

fn validate_dst_schema(ctx: &StorePromoteContext, id: &str, tags: &[String], body: &Value, label: &str) -> Result<(), String> {
    let Some(reg) = ctx.store_host.as_ref().and_then(|h| h.store_graph_schema_registry(ctx.dst_store.as_ref())) else {
        return Ok(());
    };
    reg.validate_node(Some(id), None, tags, body).map_err(|e| {
        if ctx.direction == PromoteDirection::TeamToPersonal {
            format!("promoted {label} failed destination graph schema validation")
        } else {
            format!("destination schema validation failed: {}", scrub_text(&e))
        }
    })
}

fn scrub_artifact(art: &mut SanitizedArtifact, allow_redact: bool) -> Result<bool, String> {
    let mut redacted = false;
    let (scrubbed_val, changed) = scrub_json(&Value::Object(art.body_template.clone()))?;
    if changed {
        if !allow_redact {
            return Err(ERR_SECRET_BLOCKED.into());
        }
        redacted = true;
        let mut map = scrubbed_val.as_object().cloned().ok_or("internal error: redacted body is not a JSON object")?;
        if art.kind == PromoteArtifactKind::ViewClass {
            let slug_ok = art.view_slug.as_deref().is_some_and(|s| {
                is_valid_view_slug(s)
                    && map.get("slug").and_then(Value::as_str) == Some(s)
                    && map.get("id").and_then(Value::as_str) == Some(format!("vc_{s}").as_str())
            });
            if !slug_ok {
                return Err("secret detected in view_class slug or id; rename the slug before promoting".into());
            }
            let tainted = map.get("tainted").and_then(Value::as_bool) == Some(true);
            for k in ["capabilities", "granted_manifest"] {
                let clamped = clamp_view_manifest(map.get(k), k, tainted)?;
                map.insert(k.into(), clamped);
            }
            if let Some(raw_spec) = map.get("spec").cloned() {
                let spec = clamp_view_spec(raw_spec, tainted)?;
                map.insert("spec_sha256".into(), Value::String(sha256_hex_json(&spec)));
                map.insert("spec".into(), spec);
            }
        }
        art.body_template = map;
    }
    let mut kept = Vec::with_capacity(art.topic_tags.len());
    for tag in std::mem::take(&mut art.topic_tags) {
        if scrub_text(&tag) != tag {
            if !allow_redact {
                return Err(ERR_SECRET_BLOCKED.into());
            }
            redacted = true;
        } else {
            kept.push(tag);
        }
    }
    art.topic_tags = kept;
    Ok(redacted)
}

fn prepare_promote(ctx: &StorePromoteContext, req: &StorePromoteReq, hdr: &ValidatedHeader) -> Result<PreparedPromote, String> {
    let node_id = validate_id("node_id", &req.node_id).map_err(|e| scrub_text(&e))?.to_string();
    if node_id.contains(['/', '\\', '?', '#', '@']) {
        return Err("invalid node_id: cannot contain '/', '\\', '?', '#', or '@'".into());
    }
    let visibility = parse_visibility(req.visibility.as_deref())?;
    let req_channel = opt_trimmed(req.channel.as_deref())
        .map(|ch| parse_channel_name(&ch).map_err(|e| scrub_text(&super::format_workflow_error(e))))
        .transpose()?;

    let vis = SourceVisibility::new(ctx, &hdr.src_alias)?;
    let node = ctx.src_store.node_get(&node_id).map_err(|e| scrub_text(&e))?.ok_or_else(|| not_found_err(&hdr.src_alias, &node_id))?;
    if !vis.is_visible(&node)? {
        return Err(not_found_err(&hdr.src_alias, &node_id));
    }
    if node.version == 0 {
        return Err("invalid source artifact: persisted node version must be >= 1".into());
    }
    if let Some(exp) = req.expected_version.filter(|&e| e != node.version) {
        return Err(format!("PreconditionFailed: {}", cas_conflict("node", &scrub_text(&node_id), exp, node.version)));
    }

    let pw = merged_swarm_protected_writes_rules();
    let kind = classify_artifact(&node, &pw)?;
    let src_obj = node.body.as_object().ok_or("invalid source artifact: node body must be a JSON object")?;
    let referenced = collect_referenced_blobs(kind, src_obj);
    let mut selected = BTreeSet::new();
    for raw in &req.include_blobs {
        let id = normalize_blob_id(raw)?;
        if !referenced.contains_key(&id) {
            return Err(format!("permission denied: blob '{id}' is not referenced by source node '{}'", scrub_text(&node_id)));
        }
        selected.insert(id);
    }
    if selected.len() > MAX_PROMOTE_BLOBS {
        return Err(format!("invalid include_blobs: at most {MAX_PROMOTE_BLOBS} blobs may be promoted at once"));
    }

    let promoted_from = format!("imp-store://{}/node/{node_id}@v{}", hdr.src_uid, node.version);
    let check_secrets = ctx.direction == PromoteDirection::PersonalToTeam || req.redact;
    if check_secrets {
        if scrub_text(&promoted_from) != promoted_from {
            return Err("secret detected in source node_id; cannot promote without exposing it in immutable promoted_from".into());
        }
        if req_channel.as_deref().is_some_and(|c| scrub_text(c) != c) {
            return Err("secret detected in destination channel name; promotion blocked fail-closed".into());
        }
        if hdr.client_op_id.as_deref().is_some_and(|id| scrub_text(id) != id) {
            return Err("secret detected in client_op_id; promotion blocked fail-closed".into());
        }
    }

    let mut art = sanitize_artifact(&SanitizeInput {
        ctx,
        node: &node,
        src: src_obj,
        kind,
        req_channel: req_channel.as_deref(),
        visibility: &visibility,
        summary: req.summary.as_deref(),
        selected_blobs: &selected,
        promoted_from: &promoted_from,
        pw: &pw,
    })?;
    let mut redacted = if check_secrets { scrub_artifact(&mut art, req.redact)? } else { false };
    let structural_tags = normalize_tags(&art.structural_tags).map_err(|e| scrub_text(&e))?;
    let dst_tags = normalize_tags(structural_tags.iter().chain(art.topic_tags.iter())).map_err(|e| scrub_text(&e))?;
    let blobs = load_selected_blobs(ctx, &vis, &selected, check_secrets, req.redact, &mut redacted)?;

    let check_id = art.view_slug.as_deref().map_or_else(|| format!("{}-prom-preview", art.kind.id_prefix()), |s| format!("vc_{s}"));
    validate_dst_schema(ctx, &check_id, &dst_tags, &materialize_body(&art.body_template, art.bind_body_id, &check_id), art.kind.node_kind())?;
    let ptr_tags = blob_pointer_tags(ctx.direction, &visibility, art.channel.as_deref());
    for blob in &blobs {
        if let Some(ref pb) = blob.pointer_body {
            validate_dst_schema(ctx, &format!("{BLOB_NODE_PREFIX}{}", blob.blob_id), &ptr_tags, pb, TAG_BLOB_REF)?;
        }
    }

    let mut field_set: BTreeSet<String> = art.body_template.keys().cloned().collect();
    if art.bind_body_id {
        field_set.insert("id".into());
    }
    let included_blobs: Vec<String> = blobs.iter().map(|b| b.blob_id.clone()).collect();
    let blob_digests: Vec<Value> = blobs
        .iter()
        .map(|b| json!({ "blob_id": b.blob_id, "size_bytes": b.data.len(), "content_digest": b.content_digest, "pointer": b.pointer_body }))
        .collect();
    let preview_digest = sha256_hex_json(&json!({
        "v": 1,
        "direction": ctx.direction.as_str(),
        "artifact_kind": art.kind.as_str(),
        "node_kind": art.kind.node_kind(),
        "src_store_uid": hdr.src_uid,
        "dst_store_uid": hdr.dst_uid,
        "promoted_from": promoted_from,
        "channel": art.channel,
        "visibility": visibility,
        "tags": dst_tags,
        "body": art.body_template,
        "blobs": blob_digests,
        "redacted": redacted,
    }));

    let omit_body = ctx.direction == PromoteDirection::TeamToPersonal;
    let by_id: BTreeMap<&str, &PreparedBlob> = blobs.iter().map(|b| (b.blob_id.as_str(), b)).collect();
    let referenced_blobs = referenced
        .into_iter()
        .map(|(blob_id, hint)| {
            let prep = by_id.get(blob_id.as_str()).copied();
            PromoteBlobPreview {
                path: format!("{EXPORT_BLOBS_PREFIX}{blob_id}"),
                included: prep.is_some(),
                name: (!omit_body).then_some(hint.name).flatten().map(|s| scrub_text(&s)),
                mime: (!omit_body).then_some(hint.mime).flatten().map(|s| scrub_text(&s)),
                size_bytes: prep.map(|p| u64::try_from(p.data.len()).unwrap_or(u64::MAX)).or(hint.size_bytes),
                content_digest: prep.map(|p| p.content_digest.clone()),
                blob_id,
            }
        })
        .collect();

    let preview = StorePromotePreview {
        direction: ctx.direction,
        artifact_kind: art.kind,
        node_kind: art.kind.node_kind().to_string(),
        src_store: hdr.src_alias.clone(),
        src_store_uid: hdr.src_uid.clone(),
        src_node_id: node_id,
        src_version: node.version,
        dst_store: hdr.dst_alias.clone(),
        dst_store_uid: hdr.dst_uid.clone(),
        promoted_from,
        channel: art.channel,
        visibility,
        fields: field_set.into_iter().collect(),
        tags: if omit_body { structural_tags } else { dst_tags.clone() },
        referenced_blobs,
        included_blobs,
        redacted,
        body_omitted: omit_body,
        body_preview: (!omit_body).then(|| Value::Object(art.body_template.clone())),
        preview_digest,
    };
    Ok(PreparedPromote { preview, body_template: art.body_template, dst_tags, view_slug: art.view_slug, bind_body_id: art.bind_body_id, blobs })
}

fn build_dst_commit_meta(ctx: &StorePromoteContext, client_op_id: Option<String>) -> CommitMeta {
    let mut meta = ctx.dst_commit_meta.clone().unwrap_or_default();
    if ctx.dst_commit_meta.is_none() && ctx.direction == PromoteDirection::PersonalToTeam && !is_human_principal(&ctx.dst_caller.principal) {
        meta.provenance = Some(CommitProvenance::Request);
    }
    meta.client_op_id = client_op_id;
    meta.request_hash = None;
    meta
}

fn format_dst_commit_err(dir: PromoteDirection, label: &str, err: CommitError) -> String {
    if dir == PromoteDirection::TeamToPersonal {
        match err {
            CommitError::Validation(_) => return format!("destination commit rejected promoted {label}: validation failed"),
            CommitError::Vetoed { func, .. } => return format!("destination commit vetoed promoted {label} by '{func}'"),
            _ => {}
        }
    }
    scrub_text(&super::format_workflow_error(err))
}

fn build_audit_payload(p: &StorePromotePreview, dst_node_id: &str, op_id: &str, include_dst_alias: bool) -> Value {
    let mut val = json!({
        "promoted_from": p.promoted_from,
        "src_store_uid": p.src_store_uid,
        "src_node_id": p.src_node_id,
        "src_version": p.src_version,
        "dst_store_uid": p.dst_store_uid,
        "dst_node_id": dst_node_id,
        "direction": p.direction.as_str(),
        "artifact_kind": p.artifact_kind.as_str(),
        "preview_digest": p.preview_digest,
        "redacted": p.redacted,
        "included_blobs": p.included_blobs,
        "client_op_id": op_id,
        "visibility": p.visibility,
    });
    if include_dst_alias {
        val["dst_store"] = json!(p.dst_store);
    }
    if let Some(ref ch) = p.channel {
        val["channel"] = json!(ch);
    }
    val
}

fn ensure_blob_pointer(ctx: &StorePromoteContext, blob: &PreparedBlob, body: &Value, tags: &[String]) -> Result<(), String> {
    let pid = format!("{BLOB_NODE_PREFIX}{}", blob.blob_id);
    let existing = ctx.dst_store.node_get(&pid).map_err(|e| scrub_text(&e))?;
    if let Some(cur) = existing.as_ref().filter(|n| !n.deleted) {
        return sanitize_blob_pointer(cur, &blob.blob_id, &blob.rel_path, blob.data.len()).map(|_| ());
    }
    let op = CommitOp::PutNode {
        id: Some(pid.clone()),
        tags: tags.to_vec(),
        owner: ctx.dst_caller.principal.clone(),
        body: body.clone(),
    };
    let pre = [Precondition::NodeVersion { id: pid.clone(), expected: existing.as_ref().map_or(0, |n| n.version) }];
    match ctx.dst_store.commit_with_meta(&ctx.dst_caller.principal, &pre, &[op], &build_dst_commit_meta(ctx, None)) {
        Ok(_) => Ok(()),
        Err(CommitError::PreconditionFailed(_)) => {
            let cur = ctx.dst_store.node_get(&pid).map_err(|e| scrub_text(&e))?.filter(|n| !n.deleted)
                .ok_or_else(|| format!("CAS conflict creating blob pointer '{pid}'"))?;
            sanitize_blob_pointer(&cur, &blob.blob_id, &blob.rel_path, blob.data.len()).map(|_| ())
        }
        Err(e) => Err(format_dst_commit_err(ctx.direction, TAG_BLOB_REF, e)),
    }
}

fn copy_prepared_blobs(ctx: &StorePromoteContext, plan: &PreparedPromote, dst_node_id: &str, dst_alias: &str, op_id: &str) -> Result<Vec<String>, String> {
    let partial = |detail: String| {
        format!("partial failure: promoted node '{dst_node_id}' committed to '{dst_alias}', but {detail}; retry with client_op_id '{op_id}'")
    };
    let ptr_tags = blob_pointer_tags(ctx.direction, &plan.preview.visibility, plan.preview.channel.as_deref());
    let mut copied = Vec::with_capacity(plan.blobs.len());
    for blob in &plan.blobs {
        let expected_len = u64::try_from(blob.data.len()).unwrap_or(u64::MAX);
        let action = StoreFileAction::Write { data: blob.data.clone(), overwrite: false };
        let res = ctx.dst_store.file_action(&blob.rel_path, action)
            .map_err(|e| partial(format!("copying blob '{}' failed: {}", blob.blob_id, scrub_text(&e))))?;
        match res {
            StoreFileResult::Written { wrote: false, size_bytes } if size_bytes != expected_len => {
                return Err(partial(format!("destination blob '{}' already exists with conflicting size", blob.blob_id)));
            }
            StoreFileResult::Written { .. } => {}
            _ => return Err(partial(format!("unexpected blob write result for '{}'", blob.blob_id))),
        }
        if let Some(ref pb) = blob.pointer_body {
            ensure_blob_pointer(ctx, blob, pb, &ptr_tags)
                .map_err(|e| partial(format!("recording blob pointer '{}' failed: {e}", blob.blob_id)))?;
        }
        copied.push(blob.blob_id.clone());
    }
    Ok(copied)
}

/// Computes a validated, secret-checked [`StorePromotePreview`] with zero Store writes.
pub fn preview_store_promote(ctx: &StorePromoteContext, req: &StorePromoteReq) -> Result<StorePromotePreview, String> {
    let hdr = validate_header(ctx, req)?;
    Ok(prepare_promote(ctx, req, &hdr)?.preview)
}

/// Previews (when `req.preview_only`) or executes an idempotent cross-store promotion.
pub fn execute_store_promote(ctx: &StorePromoteContext, req: &StorePromoteReq) -> Result<StorePromoteResult, String> {
    let hdr = validate_header(ctx, req)?;
    let is_publish = ctx.direction == PromoteDirection::PersonalToTeam;
    if !req.preview_only && is_publish && (!req.confirm || opt_trimmed(req.preview_digest.as_deref()).is_none()) {
        return Err(ERR_CONFIRM_REQUIRED.into());
    }
    let plan = prepare_promote(ctx, req, &hdr)?;
    if req.preview_only {
        return Ok(StorePromoteResult {
            committed: false,
            preview: plan.preview,
            dst_node_id: None,
            client_op_id: hdr.client_op_id,
            dst_deduped: false,
            src_audit_deduped: false,
            copied_blobs: Vec::new(),
        });
    }
    if let Some(raw_digest) = req.preview_digest.as_deref() {
        let parsed = validate_request_hash(raw_digest.trim()).map_err(|_| {
            "PreconditionFailed: invalid preview_digest (expected 64-character hex SHA-256); re-run with preview_only=true".to_string()
        })?;
        if !ct_eq_bytes(parsed.as_bytes(), plan.preview.preview_digest.as_bytes()) {
            return Err("PreconditionFailed: stale preview_digest does not match current sanitized artifact; re-run with preview_only=true and re-confirm".into());
        }
    } else if is_publish {
        return Err(ERR_CONFIRM_REQUIRED.into());
    }

    let op_id = hdr.client_op_id.unwrap_or_else(|| format!("promote-{}", &plan.preview.preview_digest[..32]));
    let dst_node_id = match plan.view_slug.as_deref() {
        Some(slug) => format!("vc_{slug}"),
        None => {
            let h = sha256_hex_json(&json!(["impromptu.store_promote.node.v1", plan.preview.src_store_uid, plan.preview.dst_store_uid, plan.preview.promoted_from, op_id]));
            format!("{}-prom-{}", plan.preview.artifact_kind.id_prefix(), &h[..24])
        }
    };

    // Commit destination node + store.promoted_in before copying blobs or emitting
    // store.shared_out so destination RBAC/schema denials leave zero blob or audit writes,
    // and retries with the same client_op_id dedupe deterministically.
    let dst_pre = [Precondition::NodeVersion { id: dst_node_id.clone(), expected: 0 }];
    let dst_ops = [
        CommitOp::PutNode {
            id: Some(dst_node_id.clone()),
            tags: plan.dst_tags.clone(),
            owner: ctx.dst_caller.principal.clone(),
            body: materialize_body(&plan.body_template, plan.bind_body_id, &dst_node_id),
        },
        CommitOp::EmitEvent {
            kind: EVENT_STORE_PROMOTED_IN.into(),
            actor: ctx.dst_caller.principal.clone(),
            target: format!("node:{dst_node_id}"),
            payload: build_audit_payload(&plan.preview, &dst_node_id, &op_id, false),
        },
    ];
    let dst_res = ctx
        .dst_store
        .commit_with_meta(&ctx.dst_caller.principal, &dst_pre, &dst_ops, &build_dst_commit_meta(ctx, Some(op_id.clone())))
        .map_err(|e| format_dst_commit_err(ctx.direction, plan.preview.artifact_kind.node_kind(), e))?;

    let copied_blobs = copy_prepared_blobs(ctx, &plan, &dst_node_id, &hdr.dst_alias, &op_id)?;
    let src_audit_deduped = if is_publish {
        let mut src_meta = ctx.src_commit_meta.clone().unwrap_or_default();
        src_meta.client_op_id = Some(op_id.clone());
        src_meta.request_hash = None;
        let src_ops = [CommitOp::EmitEvent {
            kind: EVENT_STORE_SHARED_OUT.into(),
            actor: ctx.src_caller.principal.clone(),
            target: format!("node:{}", plan.preview.src_node_id),
            payload: build_audit_payload(&plan.preview, &dst_node_id, &op_id, true),
        }];
        ctx.src_store
            .commit_with_meta(&ctx.src_caller.principal, &[], &src_ops, &src_meta)
            .map_err(|e| format!(
                "partial failure: promoted node '{dst_node_id}' committed to '{}', but recording {EVENT_STORE_SHARED_OUT} in '{}' failed: {}; retry with the same client_op_id '{op_id}' to converge",
                hdr.dst_alias, hdr.src_alias, scrub_text(&super::format_workflow_error(e))
            ))?
            .deduped
    } else {
        false
    };

    Ok(StorePromoteResult {
        committed: true,
        preview: plan.preview,
        dst_node_id: Some(dst_node_id),
        client_op_id: Some(op_id),
        dst_deduped: dst_res.deduped,
        src_audit_deduped,
        copied_blobs,
    })
}

async fn run_promote_tool(
    reg: Arc<dyn TurnStoreResolver>,
    tool_name: &'static str,
    door: DoorClass,
    allow_publish: bool,
    req: StorePromoteReq,
    inp: Input,
) -> Result<Output, String> {
    let trusted = inp.ctx().map(|c| c.trusted().clone());
    let raw_args = inp.payload().clone();
    let sq_guard = inp.ctx().and_then(|c| c.extensions.get::<crate::role_fork::SideQuestionGuard>()).map(|g| (*g).clone());
    let authz = inp.ctx().and_then(|c| c.extensions.get::<ReadAuthorizerHandle>()).map(|h| (*h).clone());
    let mut pctx = resolve_store_promote_context(reg.as_ref(), trusted.as_deref(), &req.from_store, &req.to_store, allow_publish, authz)?;
    pctx.store_host = inp.ctx().and_then(ctx_swarm_store_host);
    let p_principal = match pctx.direction {
        PromoteDirection::PersonalToTeam => pctx.src_caller.principal.as_str(),
        PromoteDirection::TeamToPersonal => pctx.dst_caller.principal.as_str(),
    };
    if let Some(pin) = crate::role_fork::SideQuestionGuard::active_pin_for_trusted(sq_guard.as_ref(), trusted.as_deref(), p_principal) {
        crate::role_fork::check_side_question_tool_call_for_store(&pin.store_alias, &pin.branch_id, Some(&pctx.dst_alias), tool_name, door, &raw_args)?;
    }
    let out = tokio::task::spawn_blocking(move || execute_store_promote(&pctx, &req))
        .await
        .map_err(|e| format!("{tool_name}: {e}"))??;
    serde_json::to_string(&out).map(Output::text).map_err(|e| e.to_string())
}

pub(super) fn register_promote_tools(ctx: &mut Context, tools: &Arc<dyn TurnStoreResolver>) {
    let reg_p = Arc::clone(tools);
    let mut promote_fn = Func::tool_typed::<StorePromoteReq, _, _>(
        "store_promote",
        super::swarm_domain_tool_description("store_promote"),
        move |req, inp| run_promote_tool(reg_p.clone(), TOOL_STORE_PROMOTE, DoorClass::OneWay, true, req, inp),
    );
    if let Some(meta) = promote_fn.meta.as_object_mut() {
        meta.insert("plugin".into(), json!("actor_bridge"));
    }
    impromptu_core::agent::model::register_turn_tool(ctx, promote_fn);

    let reg_s = Arc::clone(tools);
    let mut save_fn = Func::tool_typed::<StoreSaveToPersonalReq, _, _>(
        "store_save_to_personal",
        super::swarm_domain_tool_description("store_save_to_personal"),
        move |req, inp| run_promote_tool(reg_s.clone(), TOOL_STORE_SAVE_TO_PERSONAL, DoorClass::TwoWay, false, req.into(), inp),
    );
    if let Some(meta) = save_fn.meta.as_object_mut() {
        meta.insert("plugin".into(), json!("actor_bridge"));
    }
    impromptu_core::agent::model::register_turn_tool(ctx, save_fn);
}

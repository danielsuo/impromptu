//! Pure 6-primitive Store wire types (`Node`, `Edge`, `StoreEvent`, `TableSpec`, `Lease`, `BlobRef`),
//! CAS commit DTOs, read/pagination queries, pubsub `WatchFilter`, scratch & export wire DTOs.

use super::orm::{
    prepare_typed_node, validate_non_empty_edge_kind, validated_typed_edge_kind, DeletedRowRef,
    RowData, SqlVal, StoreRecord, TableQuery, TableRowResult, TypedEdge, TypedNode,
};
pub use super::wire_ext::*;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

pub const DEFAULT_STORE_POLL_MS: u64 = 200;
pub const DEFAULT_HUMAN_ID: &str = "owner";
pub const DEFAULT_HUMAN_PRINCIPAL: &str = "human:owner";
pub const DEFAULT_AGENT_PRINCIPAL: &str = "agent:default";
pub const STORE_PRINCIPAL: &str = "store";
pub const MAX_TAG_LEN: usize = 128;
pub const MAX_CLIENT_OP_ID_LEN: usize = 128;
pub const OP_DEDUPE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
pub const OP_DEDUPE_LEASE_TTL_MS: i64 = 60_000;
pub const OP_DEDUPE_MAX_ROWS: usize = 50_000;
pub const OP_DEDUPE_PRUNE_BATCH: usize = 256;
pub const OP_DEDUPE_MAX_OUTCOME_BYTES: usize = 64 * 1024;
pub const STORE_LEASE_PREFIX: &str = "lease:store:";
pub const LEASE_NODE_TAG: &str = "lease";
pub const LEASE_NODE_KIND: &str = LEASE_NODE_TAG;
pub const LEASE_ID_PREFIX: &str = "lease:";
pub const LEASE_COMPLETED_TAG: &str = "status:completed";
pub const LEASE_RESERVED_NAMESPACE: &str = STORE_PRINCIPAL;
pub const MIN_LEASE_TTL_MS: i64 = 5_000;
pub const MAX_LEASE_TTL_MS: i64 = 300_000;
pub const DEFAULT_LEASE_TTL_MS: i64 = 60_000;
pub const AFTER_LOOP_LEASE_KEY: &str = "lease:store:after_loop";
pub const MAX_SNAPSHOT_READS: usize = 64;
pub const STORE_META_TABLE_REV_PREFIX: &str = "table_rev:";
pub const MAX_NODE_PUT_INLINE_BODY_BYTES: usize = 16 * 1024;
pub const MAX_EVENT_QUERY_CLAUSES: usize = 16;
pub const MAX_EVENT_QUERY_KINDS: usize = 64;
pub const MAX_EVENT_QUERY_TARGETS: usize = 4_096;
pub const MAX_WAKE_TOKEN_TTL_MS: i64 = 15 * 60 * 1_000;
pub const MAX_WATCH_FILTER_ENTRIES: usize = 64;
pub const MAX_WATCH_FILTER_ENTRY_LEN: usize = 128;
pub const MAX_SIBLING_STORES: usize = 16;
pub const MAX_STORE_FILE_ACTION_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_SCRATCH_MAX_ROWS: usize = 5_000;
pub const DEFAULT_EXPORT_LIMIT: usize = 500;
pub const MAX_EXPORT_LIMIT: usize = 5_000;
pub const MAX_EXPORT_PAGE_BYTES: usize = 8 * 1024 * 1024;
pub const EXPORT_BLOBS_PREFIX: &str = "blobs/";
pub const STORE_META_TABLE_SPEC_PREFIX: &str = "__table_spec__:";
pub const OMITTED_ACTOR: &str = "\0";

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}

pub fn epoch_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub fn opt_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn opt_trimmed_str(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

pub fn validate_non_empty<'a>(lbl: &str, s: &'a str) -> Result<&'a str, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err(format!("{lbl} must not be empty"));
    }
    if t.chars().any(char::is_control) {
        return Err(format!("{lbl} must not contain control characters"));
    }
    Ok(t)
}

pub fn validate_id<'a>(lbl: &str, id: &'a str) -> Result<&'a str, String> {
    let t = validate_non_empty(lbl, id)?;
    if t.len() > 256 {
        return Err(format!("{lbl} exceeds 256 bytes"));
    }
    if t.contains("://") {
        return Err(format!("{lbl} must not be a URL"));
    }
    (!t.chars().any(char::is_whitespace))
        .then_some(t)
        .ok_or_else(|| format!("{lbl} must not contain whitespace"))
}

pub fn normalize_tag(raw: &str) -> Result<String, String> {
    let trimmed = validate_non_empty("tag", raw)?;
    let mut out = String::with_capacity(trimmed.len());
    let mut last_dash = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !last_dash {
                out.push('-');
                last_dash = true;
            }
            continue;
        }
        let lc = ch.to_ascii_lowercase();
        if !(lc.is_ascii_alphanumeric() || matches!(lc, ':' | '.' | '_' | '/' | '-')) {
            return Err(format!("invalid character '{ch}' in tag '{trimmed}'"));
        }
        last_dash = lc == '-';
        out.push(lc);
    }
    let clean = out.trim_matches('-').to_string();
    if clean.is_empty() || clean.len() > MAX_TAG_LEN {
        return Err(format!("tag '{trimmed}' must be 1..={MAX_TAG_LEN} bytes"));
    }
    if clean.contains(":::") || clean.contains("://") {
        return Err(format!("tag '{clean}' cannot contain ':::' or '://'"));
    }
    if clean.starts_with(':') || clean.ends_with(':') {
        return Err(format!("tag '{clean}' cannot start or end with ':'"));
    }
    Ok(clean)
}

pub fn normalize_tags<I, S>(tags: I) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut set = BTreeSet::new();
    for raw in tags {
        set.insert(normalize_tag(raw.as_ref())?);
    }
    Ok(set.into_iter().collect())
}

pub fn normalize_filter_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut set = BTreeSet::new();
    for raw in tags {
        let t = raw.trim();
        if !t.is_empty() {
            set.insert(normalize_tag(t)?);
        }
    }
    Ok(set.into_iter().collect())
}

pub fn normalize_fingerprint(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(160));
    let mut prev_space = true;
    for ch in raw.chars() {
        if out.len() >= 160 {
            break;
        }
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

pub fn encode_scope_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub fn decode_scope_segment(encoded: &str) -> Option<String> {
    if encoded.is_empty() {
        return None;
    }
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            let hi = hex_nibble(*bytes.get(i + 1)?)?;
            let lo = hex_nibble(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            out.push(b);
            i += 1;
        } else {
            return None;
        }
    }
    String::from_utf8(out).ok().filter(|s| !s.is_empty())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[(b >> 4) as usize]));
        out.push(char::from(HEX[(b & 0x0f) as usize]));
    }
    out
}

pub fn tags_match_query(
    node_tags: &[String],
    all: &[String],
    any: &[String],
    exclude: &[String],
) -> bool {
    let has = |t: &String| node_tags.binary_search(t).is_ok() || node_tags.contains(t);
    all.iter().all(has)
        && (any.is_empty() || any.iter().any(has))
        && !exclude.iter().any(has)
}

static NODE_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn next_node_id(now_ms: i64) -> String {
    format!("node-{now_ms}-{}", NODE_ID_COUNTER.fetch_add(1, Ordering::Relaxed))
}

macro_rules! event_kinds {
    ($($v:ident => $s:literal),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum StoreEventKind { $($v),* }
        impl StoreEventKind {
            pub const fn as_str(self) -> &'static str { match self { $(Self::$v => $s),* } }
            pub fn parse(r: &str) -> Option<Self> {
                match r.trim().to_ascii_lowercase().as_str() { $($s => Some(Self::$v),)* _ => None }
            }
        }
        impl fmt::Display for StoreEventKind {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
        }
    };
}

event_kinds!(
    NodePut => "node.put",
    NodeDeleted => "node.deleted",
    NodeTagsAdded => "node.tags_added",
    NodeTagsRemoved => "node.tags_removed",
    EdgePut => "edge.put",
    EdgeDeleted => "edge.deleted",
    TablePut => "table.put",
    TablePatch => "table.patch",
    TableDeleted => "table.deleted",
);

pub fn is_human_principal(principal: &str) -> bool {
    principal.trim().strip_prefix("human:").is_some_and(|id| !id.contains(':') && validate_id("human id", id).is_ok())
}

pub fn is_agent_principal(principal: &str) -> bool {
    principal.trim().strip_prefix("agent:").is_some_and(|id| !id.contains(':') && validate_id("agent id", id).is_ok())
}

pub fn is_store_principal(principal: &str) -> bool { principal.trim() == STORE_PRINCIPAL }

pub fn is_actor_principal(principal: &str) -> bool { is_human_principal(principal) || is_agent_principal(principal) }

pub fn canonical_human_principal(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t == "human" {
        return Err("bare 'human' principal is invalid; expected 'human:<id>'".into());
    }
    let id = t.strip_prefix("human:").unwrap_or(t);
    let clean = validate_id("human id", id)?;
    if clean.contains(':') {
        return Err(format!("human id '{clean}' must not contain ':'"));
    }
    Ok(format!("human:{clean}"))
}

pub fn canonical_agent_principal(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let id = t.strip_prefix("agent:").unwrap_or(t);
    let clean = validate_id("agent id", id)?;
    if clean.contains(':') {
        return Err(format!("agent id '{clean}' must not contain ':'"));
    }
    Ok(format!("agent:{clean}"))
}

pub fn validate_canonical_principal(raw: &str) -> Result<String, String> {
    let t = validate_id("principal", raw)?;
    if t == STORE_PRINCIPAL || is_human_principal(t) || is_agent_principal(t) {
        Ok(t.to_string())
    } else {
        Err(format!(
            "invalid principal '{t}': expected 'human:<id>', 'agent:<id>', or 'store'"
        ))
    }
}

pub fn canonical_caller_principal(raw: &str) -> Result<String, String> {
    let t = validate_id("principal", raw)?;
    if t == STORE_PRINCIPAL {
        return Ok(STORE_PRINCIPAL.to_string());
    }
    if t == "human" {
        return Err("bare 'human' principal is invalid; expected 'human:<id>'".into());
    }
    if t.starts_with("human:") {
        return canonical_human_principal(t);
    }
    if t.starts_with("agent:") {
        return canonical_agent_principal(t);
    }
    if t.contains(':') {
        return Err(format!(
            "invalid principal '{t}': expected 'human:<id>', 'agent:<id>', or 'store'"
        ));
    }
    Ok(format!("agent:{t}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Caller {
    pub principal: String,
}

impl Default for Caller {
    fn default() -> Self { Self { principal: DEFAULT_AGENT_PRINCIPAL.into() } }
}

impl Caller {
    pub fn new(p: impl Into<String>) -> Self {
        let raw = p.into();
        let trimmed = raw.trim();
        let principal = if trimmed.is_empty()
            || trimmed == "human"
            || trimmed.contains(':')
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            raw
        } else {
            format!("agent:{trimmed}")
        };
        Self { principal }
    }

    pub fn from_external(raw: &str) -> Result<Self, String> {
        let t = raw.trim();
        if t == STORE_PRINCIPAL {
            return Err("permission denied: reserved principal 'store' is forbidden for external callers".into());
        }
        if t.starts_with("human:") { return Self::human(t); }
        if t.starts_with("agent:") { return Self::agent(t); }
        if t.is_empty() || t == "human" || t.contains(':') {
            return Err(format!("invalid principal '{t}': expected 'human:<id>', 'agent:<id>', or bare agent '<id>'"));
        }
        Self::agent(t)
    }

    pub fn raw(p: impl Into<String>) -> Self { Self { principal: p.into() } }
    pub fn human(id: &str) -> Result<Self, String> { Ok(Self { principal: canonical_human_principal(id)? }) }
    pub fn human_owner() -> Self { Self { principal: DEFAULT_HUMAN_PRINCIPAL.into() } }
    pub fn agent(id: &str) -> Result<Self, String> { Ok(Self { principal: canonical_agent_principal(id)? }) }
    pub fn store() -> Self { Self { principal: STORE_PRINCIPAL.into() } }
    pub fn is_human(&self) -> bool { is_human_principal(&self.principal) }
    pub fn is_agent(&self) -> bool { is_agent_principal(&self.principal) }
    pub fn is_store(&self) -> bool { is_store_principal(&self.principal) }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Node {
    pub id: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub owner: String,
    pub body: Value,
    pub version: u64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
}

impl Node {
    pub fn has_tag(&self, tag: &str) -> bool {
        let want = tag.trim().to_ascii_lowercase();
        !want.is_empty()
            && (self.tags.binary_search(&want).is_ok() || self.tags.iter().any(|t| t == &want))
    }

    pub fn tag_value(&self, prefix: &str) -> Option<&str> {
        let p = prefix.trim().to_ascii_lowercase();
        if p.is_empty() {
            return None;
        }
        let colon = if p.ends_with(':') { p } else { format!("{p}:") };
        self.tags.iter().find_map(|t| t.strip_prefix(&colon).filter(|v| !v.is_empty()))
    }

    pub fn tag_values(&self, prefix: &str) -> Vec<&str> {
        let p = prefix.trim().to_ascii_lowercase();
        if p.is_empty() {
            return Vec::new();
        }
        let colon = if p.ends_with(':') { p } else { format!("{p}:") };
        self.tags
            .iter()
            .filter_map(|t| t.strip_prefix(&colon).filter(|v| !v.is_empty()))
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodePutReq {
    pub id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub body: Value,
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeOrderBy {
    #[default]
    UpdatedAtDesc,
    UpdatedAtAsc,
    IdAsc,
    IdDesc,
}

impl NodeOrderBy {
    #[must_use]
    pub fn cmp_nodes(self, a: &Node, b: &Node) -> std::cmp::Ordering {
        match self {
            Self::UpdatedAtDesc => b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)),
            Self::UpdatedAtAsc => a.updated_at.cmp(&b.updated_at).then_with(|| a.id.cmp(&b.id)),
            Self::IdAsc => a.id.cmp(&b.id),
            Self::IdDesc => b.id.cmp(&a.id),
        }
    }

    #[must_use]
    pub const fn sql_order_clause_aliased(self) -> &'static str {
        match self {
            Self::UpdatedAtDesc => "n.updated_at DESC, n.id ASC",
            Self::UpdatedAtAsc => "n.updated_at ASC, n.id ASC",
            Self::IdAsc => "n.id ASC",
            Self::IdDesc => "n.id DESC",
        }
    }

    #[must_use]
    pub const fn sql_order_clause(self) -> &'static str {
        match self {
            Self::UpdatedAtDesc => "updated_at DESC, id ASC",
            Self::UpdatedAtAsc => "updated_at ASC, id ASC",
            Self::IdAsc => "id ASC",
            Self::IdDesc => "id DESC",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NodeQuery {
    pub owner: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub any_tags: Vec<String>,
    #[serde(default)]
    pub exclude_tags: Vec<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeTagEntry {
    pub tag: String,
    pub node_id: String,
    pub source: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TagCount {
    pub tag: String,
    pub count: usize,
    pub created_at: i64,
}

pub fn validate_edge_kind(kind: Option<&str>) -> Result<String, String> {
    let Some(raw) = kind else {
        return Ok(String::new());
    };
    if raw.is_empty() {
        return Ok(String::new());
    }
    if raw.len() > 64 {
        return Err(format!("edge kind '{raw}' exceeds 64 bytes"));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-'))
    {
        return Err(format!("edge kind '{raw}' must match [a-z][a-z0-9_.:-]*"));
    }
    Ok(raw.to_owned())
}

pub fn validate_put_edge_kind(kind: Option<&str>) -> Result<String, String> {
    let Some(raw) = kind else {
        return Ok(String::new());
    };
    validate_non_empty_edge_kind(raw).map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Edge {
    pub src: String,
    pub dst: String,
    #[serde(default)]
    pub kind: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoreEvent {
    pub seq: u64,
    pub kind: String,
    pub actor: String,
    pub target: String,
    pub payload: Value,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
}

/// Fenced server-clock `lease:<namespace>:<key>` record (`NodeKind = "lease"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub holder_principal: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    pub acquired_at_ms: i64,
    pub expires_at_ms: i64,
    pub ttl_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
}

pub type LeaseGraphNode = Lease;

pub fn clamp_lease_ttl_ms(raw: Option<i64>) -> i64 {
    raw.unwrap_or(DEFAULT_LEASE_TTL_MS)
        .clamp(MIN_LEASE_TTL_MS, MAX_LEASE_TTL_MS)
}

pub fn is_lease_node_id(id: &str) -> bool {
    id.trim().starts_with(LEASE_ID_PREFIX)
}

pub fn parse_lease_node_id(id: &str) -> Result<(&str, &str), String> {
    let clean = validate_id("lease id", id)?;
    let rest = clean
        .strip_prefix(LEASE_ID_PREFIX)
        .ok_or_else(|| format!("lease id '{clean}' must match 'lease:<namespace>:<key>'"))?;
    let (ns, key) = rest
        .split_once(':')
        .ok_or_else(|| format!("lease id '{clean}' must match 'lease:<namespace>:<key>'"))?;
    if ns.is_empty()
        || !ns
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(format!("lease namespace '{ns}' must match [a-z0-9_-]+"));
    }
    if key.is_empty() || key.chars().any(char::is_control) {
        return Err(format!("lease key in '{clean}' must be non-empty"));
    }
    Ok((ns, key))
}

/// Content-addressed blob storage locator (`StoreInline`, `ExternalObject`, `LocalOnly`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "storage", rename_all = "snake_case")]
pub enum BlobLocator {
    StoreInline { partition: String, sha256: String },
    ExternalObject { service_id: String, object_key: String, sha256: String },
    LocalOnly { host_id: String, sha256: String },
}

/// Typed content-addressed blob reference (`Blob` Store primitive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlobRef {
    pub locator: BlobLocator,
    pub size_bytes: u64,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Handle {
    Human(String),
    Agent(String),
    Role(String),
    Node(String),
}

impl Serialize for Handle {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.serialize_str(&self.as_str()) }
}
impl<'de> Deserialize<'de> for Handle {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
impl JsonSchema for Handle {
    fn schema_name() -> std::borrow::Cow<'static, str> { std::borrow::Cow::Borrowed("Handle") }
    fn json_schema(gen: &mut schemars::SchemaGenerator) -> schemars::Schema { <String as JsonSchema>::json_schema(gen) }
}

impl Handle {
    pub fn human_owner() -> Self { Self::Human(DEFAULT_HUMAN_ID.to_string()) }
    pub fn parse(raw: &str) -> Result<Self, String> {
        let t = validate_id("handle", raw)?;
        let (k, r) = t.split_once(':').ok_or_else(|| format!("invalid handle '{t}'"))?;
        let v = validate_id("handle value", r)?.to_string();
        match k {
            "human" if !v.contains(':') => Ok(Self::Human(v)),
            "agent" if !v.contains(':') => Ok(Self::Agent(v)),
            "role" => Ok(Self::Role(v)),
            "node" => Ok(Self::Node(v)),
            _ => Err(format!("invalid handle '{t}'")),
        }
    }
    pub fn as_str(&self) -> String { self.to_string() }
    pub const fn is_actor(&self) -> bool { !matches!(self, Self::Node(_)) }
    pub const fn is_human(&self) -> bool { matches!(self, Self::Human(_)) }
    pub const fn is_agent(&self) -> bool { matches!(self, Self::Agent(_)) }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Human(i) => write!(f, "human:{i}"),
            Self::Agent(i) => write!(f, "agent:{i}"),
            Self::Role(r) => write!(f, "role:{r}"),
            Self::Node(i) => write!(f, "node:{i}"),
        }
    }
}
impl FromStr for Handle {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> { Self::parse(s) }
}
fn om() -> String { OMITTED_ACTOR.into() }
fn ej() -> Value { json!({}) }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum Precondition {
    NodeVersion {
        id: String,
        expected: u64,
    },
    EdgeExists {
        src: String,
        dst: Handle,
        #[serde(default)]
        kind: Option<String>,
        exists: bool,
    },
    TableVersion {
        table: String,
        pk: SqlVal,
        expected: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum CommitOp {
    PutNode { #[serde(default)] id: Option<String>, #[serde(default)] tags: Vec<String>, #[serde(default = "om")] owner: String, body: Value },
    PatchNode { id: String, patch: Value, #[serde(default = "om")] actor: String },
    DeleteNode { id: String, #[serde(default = "om")] actor: String },
    AddTags { id: String, tags: Vec<String>, #[serde(default = "om")] actor: String },
    RemoveTags { id: String, tags: Vec<String>, #[serde(default = "om")] actor: String },
    PutEdge { #[serde(default = "om")] actor: String, src: String, dst: Handle, #[serde(default)] kind: Option<String> },
    DeleteEdge { #[serde(default = "om")] actor: String, src: String, dst: Handle, #[serde(default)] kind: Option<String> },
    EmitEvent { kind: String, #[serde(default = "om")] actor: String, target: String, #[serde(default = "ej")] payload: Value },
    TablePut { table: String, pk: SqlVal, values: BTreeMap<String, SqlVal>, #[serde(default = "om")] actor: String, #[serde(default)] silent: bool },
    TablePatch { table: String, pk: SqlVal, fields: BTreeMap<String, SqlVal>, #[serde(default = "om")] actor: String, #[serde(default)] silent: bool },
    TableDelete { table: String, pk: SqlVal, #[serde(default = "om")] actor: String, #[serde(default)] silent: bool },
}

impl CommitOp {
    pub fn put_typed_node<T: TypedNode>(
        id: Option<String>,
        owner: &str,
        value: &T,
    ) -> Result<Self, String> {
        if let Some(ref raw_id) = id {
            validate_id("node id", raw_id)?;
        }
        let (raw_tags, body) = prepare_typed_node(value, &[])?;
        let tags = normalize_tags(&raw_tags)?;
        T::schema().validate(&tags, &body)?;
        Ok(Self::PutNode { id, tags, owner: owner.into(), body })
    }

    pub fn put_typed_edge<E: TypedEdge>(
        actor: &str,
        src: impl Into<String>,
        dst: Handle,
    ) -> Result<Self, String> {
        let kind = validated_typed_edge_kind::<E>()?;
        let src = src.into();
        validate_id("edge src", &src)?;
        Ok(Self::PutEdge {
            actor: actor.into(),
            src,
            dst,
            kind: Some(kind.into_inner()),
        })
    }

    pub fn table_put<R: StoreRecord>(
        actor: &str,
        record: &R,
        silent: bool,
    ) -> Result<Self, String> {
        Ok(Self::TablePut {
            table: R::SCHEMA.name.into(),
            pk: record.primary_key_val(),
            values: record.to_columns()?,
            actor: actor.into(),
            silent,
        })
    }

    pub fn table_patch<R: StoreRecord>(
        actor: &str,
        pk: impl Into<SqlVal>,
        fields: BTreeMap<String, SqlVal>,
        silent: bool,
    ) -> Self {
        Self::TablePatch {
            table: R::SCHEMA.name.into(),
            pk: pk.into(),
            fields,
            actor: actor.into(),
            silent,
        }
    }

    pub fn table_delete<R: StoreRecord>(
        actor: &str,
        pk: impl Into<SqlVal>,
        silent: bool,
    ) -> Self {
        Self::TableDelete {
            table: R::SCHEMA.name.into(),
            pk: pk.into(),
            actor: actor.into(),
            silent,
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CommitProvenance {
    UntrustedData,
    Request,
    Directive,
}

impl CommitProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UntrustedData => "untrusted_data",
            Self::Request => "request",
            Self::Directive => "directive",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "untrusted_data" => Some(Self::UntrustedData),
            "request" => Some(Self::Request),
            "directive" => Some(Self::Directive),
            _ => None,
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CommitPrivilege {
    #[default]
    None,
    Admin,
    Owner,
}

impl CommitPrivilege {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "admin" => Some(Self::Admin),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitCallerAuth {
    pub multi_user: bool,
    pub privilege: CommitPrivilege,
    pub provenance: Option<CommitProvenance>,
    pub initiating_principal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeTokenClaims {
    pub agent_principal: String,
    pub initiating_principal: String,
    pub provenance: CommitProvenance,
    pub event_seq: u64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CommitMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_hash: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delegated_tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initiating_principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<CommitProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_privilege: Option<CommitPrivilege>,
    #[serde(skip)]
    pub wake_verified: bool,
}

impl CommitMeta {
    pub fn with_client_op_id(id: impl Into<String>) -> Self {
        Self { client_op_id: Some(id.into()), ..Default::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpDedupeLimits {
    pub ttl_ms: i64,
    pub max_rows: usize,
}

impl Default for OpDedupeLimits {
    fn default() -> Self {
        Self { ttl_ms: OP_DEDUPE_TTL_MS, max_rows: OP_DEDUPE_MAX_ROWS }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreSyncMeta {
    pub store_uid: String,
    pub schema_version: u64,
    pub head_seq: u64,
    pub events_floor_seq: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoreSnapshot {
    pub store_uid: String,
    pub schema_version: u64,
    pub seq: u64,
    pub events_floor_seq: u64,
    pub results: Vec<StoreReadResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpStatusKind {
    Pending,
    Committed,
    Rejected,
    Unknown,
}

impl OpStatusKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Committed => "committed",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse_stored(raw: &str) -> Result<Self, String> {
        match raw {
            "pending" => Ok(Self::Pending),
            "committed" => Ok(Self::Committed),
            "rejected" => Ok(Self::Rejected),
            "unknown" => Ok(Self::Unknown),
            other => Err(format!("invalid op_dedupe status '{other}'")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OpStatusRecord {
    pub client_op_id: String,
    pub status: OpStatusKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum OpReserveResult {
    Reserved,
    Existing { record: OpStatusRecord },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum OpCompletion {
    Committed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(default)]
        outcome: Value,
    },
    Rejected {
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Value>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct CommitResult {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    #[serde(default)]
    pub table_rows: Vec<TableRowResult>,
    #[serde(default)]
    pub deleted_rows: Vec<DeletedRowRef>,
    pub events: Vec<StoreEvent>,
    pub head_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deduped: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub outcome_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CommitError {
    PreconditionFailed(String),
    IdempotencyConflict(String),
    PermissionDenied(String),
    Vetoed { func: String, reason: String },
    DepthExceeded { depth: u32, max: u32 },
    Validation(String),
    Backend(String),
}

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreconditionFailed(m)
            | Self::IdempotencyConflict(m)
            | Self::PermissionDenied(m)
            | Self::Validation(m)
            | Self::Backend(m) => f.write_str(m),
            Self::Vetoed { func, reason } => write!(f, "commit vetoed by '{func}': {reason}"),
            Self::DepthExceeded { depth, max } => {
                write!(f, "store commit depth {depth} exceeds max_event_depth {max}")
            }
        }
    }
}

impl std::error::Error for CommitError {}

impl From<CommitError> for String {
    fn from(e: CommitError) -> Self {
        e.to_string()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventFilter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_created_at: Option<i64>,
}

impl EventFilter {
    pub fn matches(&self, ev: &StoreEvent) -> bool {
        if !self.kinds.is_empty() && !self.kinds.iter().any(|k| k == &ev.kind) {
            return false;
        }
        if !self.targets.is_empty() && !self.targets.iter().any(|t| t == &ev.target) {
            return false;
        }
        if let Some(ref pk) = self.payload_kind {
            if ev.payload.get("kind").and_then(Value::as_str) != Some(pk.as_str()) {
                return false;
            }
        }
        if let Some(min_ts) = self.min_created_at {
            if ev.created_at < min_ts {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventQuery {
    #[serde(default)]
    pub since_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_of: Vec<EventFilter>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omit_payload_body: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub descending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl EventQuery {
    pub fn validate(&self) -> Result<(), String> {
        if self.any_of.len() > MAX_EVENT_QUERY_CLAUSES {
            return Err(format!(
                "EventQuery.any_of exceeds maximum of {MAX_EVENT_QUERY_CLAUSES} clauses (got {})",
                self.any_of.len()
            ));
        }
        let mut total_targets = 0usize;
        for (idx, clause) in self.any_of.iter().enumerate() {
            if clause.kinds.len() > MAX_EVENT_QUERY_KINDS {
                return Err(format!(
                    "EventQuery.any_of[{idx}].kinds exceeds maximum of {MAX_EVENT_QUERY_KINDS} (got {})",
                    clause.kinds.len()
                ));
            }
            total_targets = total_targets.saturating_add(clause.targets.len());
            if total_targets > MAX_EVENT_QUERY_TARGETS {
                return Err(format!(
                    "EventQuery total targets exceeds maximum of {MAX_EVENT_QUERY_TARGETS}"
                ));
            }
        }
        Ok(())
    }

    pub fn clamped_limit(&self) -> usize {
        self.limit.unwrap_or(500).clamp(1, 5000)
    }

    pub fn is_empty_range(&self) -> bool {
        self.max_seq.is_some_and(|hi| hi <= self.since_seq)
            || self
                .min_created_at
                .zip(self.max_created_at)
                .is_some_and(|(lo, hi)| lo > hi)
    }

    pub fn matches(&self, ev: &StoreEvent) -> bool {
        if ev.seq <= self.since_seq || self.max_seq.is_some_and(|hi| ev.seq > hi) {
            return false;
        }
        if !self.any_of.is_empty() && !self.any_of.iter().any(|c| c.matches(ev)) {
            return false;
        }
        if self.min_created_at.is_some_and(|lo| ev.created_at < lo)
            || self.max_created_at.is_some_and(|hi| ev.created_at > hi)
        {
            return false;
        }
        true
    }

    pub fn project(&self, ev: &mut StoreEvent) {
        if self.omit_payload_body {
            if let Some(obj) = ev.payload.as_object_mut() {
                obj.remove("body");
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EventsPageQuery {
    pub since_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_created_at: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub any_of: Vec<EventFilter>,
    #[serde(skip_serializing_if = "is_false")]
    pub omit_payload_body: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub descending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl From<EventQuery> for EventsPageQuery {
    fn from(q: EventQuery) -> Self {
        Self {
            since_seq: q.since_seq,
            max_seq: q.max_seq,
            min_created_at: q.min_created_at,
            max_created_at: q.max_created_at,
            any_of: q.any_of,
            omit_payload_body: q.omit_payload_body,
            descending: q.descending,
            limit: q.limit,
        }
    }
}

impl EventsPageQuery {
    pub fn to_event_query_with_limit(&self, limit: usize) -> EventQuery {
        EventQuery {
            since_seq: self.since_seq,
            max_seq: self.max_seq,
            min_created_at: self.min_created_at,
            max_created_at: self.max_created_at,
            any_of: self.any_of.clone(),
            omit_payload_body: self.omit_payload_body,
            descending: self.descending,
            limit: Some(limit),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.to_event_query_with_limit(self.clamped_limit()).validate()
    }

    pub fn clamped_limit(&self) -> usize {
        self.limit.unwrap_or(500).clamp(1, 5000)
    }

    pub fn is_empty_range(&self) -> bool {
        self.max_seq.is_some_and(|hi| hi <= self.since_seq)
            || self
                .min_created_at
                .zip(self.max_created_at)
                .is_some_and(|(lo, hi)| lo > hi)
    }

    pub fn is_plain_events_since(&self) -> bool {
        self.max_seq.is_none()
            && self.min_created_at.is_none()
            && self.max_created_at.is_none()
            && self.any_of.is_empty()
            && !self.omit_payload_body
            && !self.descending
    }

    pub fn project(&self, ev: &mut StoreEvent) {
        if self.omit_payload_body {
            if let Some(obj) = ev.payload.as_object_mut() {
                obj.remove("body");
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EventsPageResult {
    pub events: Vec<StoreEvent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_seq: Option<u64>,
    #[serde(skip_serializing_if = "is_false")]
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum StoreRead {
    Node {
        id: String,
    },
    Nodes {
        #[serde(default)]
        owner: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        any_tags: Vec<String>,
        #[serde(default)]
        exclude_tags: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        order_by: Option<NodeOrderBy>,
        #[serde(default)]
        limit: Option<usize>,
    },
    TagCounts {
        #[serde(default)]
        prefix: Option<String>,
    },
    NodeTagEntries {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_id: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
    },
    Edges {
        src: Option<String>,
        dst: Option<String>,
        #[serde(default)]
        kind: Option<String>,
    },
    EventsSince {
        since_seq: u64,
        limit: Option<usize>,
    },
    EventsQuery {
        query: EventQuery,
    },
    HeadSeq,
    AfterCursor,
    SyncMeta,
    Snapshot {
        reads: Vec<StoreRead>,
    },
    TableGet {
        table: String,
        pk: SqlVal,
    },
    TableQuery {
        table: String,
        query: TableQuery,
    },
}

fn has_bounded_edge_endpoint(v: Option<&str>) -> bool {
    let Some(s) = v.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    !["node:", "human:", "agent:", "role:"]
        .iter()
        .any(|p| s.strip_prefix(p).is_some_and(|rest| rest.trim().is_empty()))
}

impl StoreRead {
    pub fn validate_bounded_edges(&self) -> Result<(), &'static str> {
        match self {
            Self::Edges { src, dst, .. }
                if !has_bounded_edge_endpoint(src.as_deref())
                    && !has_bounded_edge_endpoint(dst.as_deref()) =>
            {
                Err("unbounded Edges read rejected: specify a non-empty `src` or `dst`")
            }
            Self::Snapshot { reads } => reads.iter().try_for_each(Self::validate_bounded_edges),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum StoreReadResult {
    Node(Option<Node>),
    Nodes(Vec<Node>),
    TagCounts(Vec<TagCount>),
    NodeTagEntries(Vec<NodeTagEntry>),
    Edges(Vec<Edge>),
    Events(Vec<StoreEvent>),
    HeadSeq(u64),
    AfterCursor(u64),
    SyncMeta(StoreSyncMeta),
    Snapshot(StoreSnapshot),
    TableRow(Option<RowData>),
    TableRows(Vec<RowData>),
}

pub fn cas_conflict(kind: &str, id: &str, expected: u64, got: u64) -> String {
    format!("CAS conflict on {kind} '{id}': expected version {expected}, got {got}")
}

pub fn parse_self_read_marker_pk(pk: &str) -> Option<&str> {
    let rest = pk.strip_prefix("rm:")?;
    let (len_s, after_len) = rest.split_once(':')?;
    let p_len: usize = len_s.parse().ok()?;
    if p_len == 0 || !after_len.is_char_boundary(p_len) {
        return None;
    }
    let (principal, after_p) = after_len.split_at(p_len);
    let scope_key = after_p.strip_prefix(':')?;
    if scope_key.is_empty() || len_s != p_len.to_string() {
        return None;
    }
    Some(principal)
}

pub fn self_pk_op_matches_caller(table: &str, pk_str: &str, caller: &str, op: &CommitOp) -> bool {
    if pk_str.is_empty() || caller.is_empty() {
        return false;
    }
    let fields = match op {
        CommitOp::TablePut { values, .. } => Some(values),
        CommitOp::TablePatch { fields, .. } => Some(fields),
        _ => None,
    };
    let field_eq = |key: &str, want: &str| {
        fields
            .and_then(|m| m.get(key))
            .is_none_or(|v| matches!(v, SqlVal::Text(s) if s.trim() == want))
    };
    if table.trim().eq_ignore_ascii_case("ui_read_markers") {
        return parse_self_read_marker_pk(pk_str) == Some(caller)
            && field_eq("principal", caller)
            && field_eq("id", pk_str);
    }
    pk_str == caller
        && field_eq("id", caller)
        && field_eq("principal", caller)
        && field_eq("actor_id", caller)
}

pub fn node_visibility_markers(tags: &[String], body: &Value) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        let low = raw.trim().to_ascii_lowercase();
        let bare = low.strip_prefix("visibility:").unwrap_or(&low).trim();
        if bare.is_empty() {
            return;
        }
        if bare == "owner-only" {
            out.insert("owner_only".to_string());
        } else {
            out.insert(bare.to_string());
        }
    };
    let push_tag = |raw: &str, push: &mut dyn FnMut(&str)| {
        let low = raw.trim().to_ascii_lowercase();
        if let Some(rest) = low.strip_prefix("visibility:") {
            push(rest);
        }
    };
    for t in tags {
        push_tag(t, &mut push);
    }
    match body.get("visibility") {
        Some(Value::String(s)) => push(s),
        Some(Value::Array(arr)) => {
            for s in arr.iter().filter_map(Value::as_str) {
                push(s);
            }
        }
        _ => {}
    }
    if let Some(arr) = body.get("tags").and_then(Value::as_array) {
        for t in arr.iter().filter_map(Value::as_str) {
            push_tag(t, &mut push);
        }
    }
    out.into_iter().collect()
}

pub fn extend_unique<T: PartialEq>(out: &mut Vec<T>, items: impl IntoIterator<Item = T>) {
    for x in items {
        if !out.contains(&x) {
            out.push(x);
        }
    }
}

pub fn normalize_edge_kinds(raw: &[String]) -> Result<Vec<String>, String> {
    let mut set = BTreeSet::new();
    for k in raw {
        set.insert(validate_edge_kind(Some(k))?);
    }
    Ok(set.into_iter().collect())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TagExclusion {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unless_tag: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conditional_exclude_tags: Vec<String>,
}

impl TagExclusion {
    pub fn normalized(&self) -> Result<Self, String> {
        let exclude_tags = normalize_filter_tags(&self.exclude_tags)?;
        let conditional_exclude_tags = normalize_filter_tags(&self.conditional_exclude_tags)?;
        let unless_tag = match opt_trimmed(self.unless_tag.as_deref()) {
            Some(t) => Some(normalize_tag(&t)?),
            None => None,
        };
        Ok(Self { exclude_tags, unless_tag, conditional_exclude_tags })
    }

    pub fn excludes_node(&self, node: &Node) -> bool {
        if node.deleted {
            return true;
        }
        if self.exclude_tags.iter().any(|t| node.has_tag(t)) {
            return true;
        }
        if !self.conditional_exclude_tags.is_empty()
            && !self.unless_tag.as_deref().is_some_and(|u| node.has_tag(u))
            && self.conditional_exclude_tags.iter().any(|t| node.has_tag(t))
        {
            return true;
        }
        false
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct OutEdgeTargetFilter {
    pub kinds: Vec<String>,
    pub target_any_tags: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub target_exclude_tags: Vec<String>,
}

impl OutEdgeTargetFilter {
    pub fn normalized(&self) -> Result<Self, String> {
        Ok(Self {
            kinds: normalize_edge_kinds(&self.kinds)?,
            target_any_tags: normalize_filter_tags(&self.target_any_tags)?,
            target_exclude_tags: normalize_filter_tags(&self.target_exclude_tags)?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IncomingSummarySpec {
    pub edge_kinds: Vec<String>,
    pub exclusion: TagExclusion,
    pub max_owners: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_descendants: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IncomingSummary {
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TaggedPageQuery {
    pub tag: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub require_tags: Vec<String>,
    pub exclusion: TagExclusion,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_out_edge_kinds: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_out_edge_to_tagged: Vec<OutEdgeTargetFilter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "is_false")]
    pub include_out_edges: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub include_tag_entries: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incoming_summary: Option<IncomingSummarySpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaggedPageItem {
    pub created_at: i64,
    pub node: Node,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_edges: Vec<Edge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tag_entries: Vec<NodeTagEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming_summary: Option<IncomingSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TaggedPageResult {
    pub items: Vec<TaggedPageItem>,
    pub exhausted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IncomingTreeQuery {
    pub root_id: String,
    pub edge_kinds: Vec<String>,
    pub exclusion: TagExclusion,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<usize>,
    #[serde(skip_serializing_if = "is_false")]
    pub include_tag_entries: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IncomingTreeItem {
    pub edge: Edge,
    pub node: Node,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IncomingTreeResult {
    pub items: Vec<IncomingTreeItem>,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tag_entries: Vec<NodeTagEntry>,
}

// ---------------------------------------------------------------------------
// Pubsub filter & subscription handle (pure wire + tokio::sync::mpsc)
// ---------------------------------------------------------------------------

#[derive(
    Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(default)]
pub struct WatchFilter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tags: Vec<String>,
}

fn normalize_filter_list(field: &str, items: &[String], is_tag: bool) -> Result<Vec<String>, String> {
    if items.len() > MAX_WATCH_FILTER_ENTRIES {
        return Err(format!(
            "watch filter '{field}' has {} entries (max {MAX_WATCH_FILTER_ENTRIES})",
            items.len()
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for raw in items {
        if raw.chars().any(char::is_control) {
            return Err(format!("watch filter '{field}' entry contains control character"));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("watch filter '{field}' entry must not be empty"));
        }
        if trimmed.len() > MAX_WATCH_FILTER_ENTRY_LEN {
            return Err(format!(
                "watch filter '{field}' entry exceeds {MAX_WATCH_FILTER_ENTRY_LEN} bytes"
            ));
        }
        if is_tag && trimmed.chars().any(|c| c.is_whitespace() || c == ',') {
            return Err(format!(
                "watch filter '{field}' tag '{trimmed}' contains whitespace or ','"
            ));
        }
        out.push(if is_tag { trimmed.to_ascii_lowercase() } else { trimmed.to_string() });
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn tag_matches_pattern(raw_tag: &str, pat: &str) -> bool {
    let tag = raw_tag.trim();
    let pat = pat.trim();
    if tag.is_empty() || pat.is_empty() {
        return false;
    }
    if pat.ends_with(':') {
        tag.len() >= pat.len() && tag.as_bytes()[..pat.len()].eq_ignore_ascii_case(pat.as_bytes())
    } else {
        tag.eq_ignore_ascii_case(pat)
    }
}

fn visit_event_prefix_subjects<'a>(
    ev: &'a StoreEvent,
    isolated_edge_kinds: &[String],
    mut f: impl FnMut(&'a str) -> bool,
) -> bool {
    let check = |s: &'a str, f: &mut dyn FnMut(&'a str) -> bool| -> bool {
        let t = s.trim();
        if t.is_empty() {
            return false;
        }
        if f(t) {
            return true;
        }
        t.strip_prefix("node:").filter(|b| !b.is_empty()).is_some_and(f)
    };
    let p = &ev.payload;
    match StoreEventKind::parse(&ev.kind) {
        Some(StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted) => {
            let isolated = p["kind"]
                .as_str()
                .is_some_and(|k| isolated_edge_kinds.iter().any(|ik| ik == k));
            if let Some(src) = p["src"].as_str() {
                if check(src, &mut f) {
                    return true;
                }
            }
            if !isolated {
                if let Some(dst) = p["dst"].as_str() {
                    if check(dst, &mut f) {
                        return true;
                    }
                }
            }
            false
        }
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeDeleted
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            check(&ev.target, &mut f)
                || p["id"].as_str().is_some_and(|id| check(id, &mut f))
        }
        Some(
            StoreEventKind::TablePut | StoreEventKind::TablePatch | StoreEventKind::TableDeleted,
        ) => {
            check(&ev.target, &mut f)
                || p["table"].as_str().is_some_and(|tb| check(tb, &mut f))
        }
        _ => {
            check(&ev.target, &mut f)
                || p["id"].as_str().is_some_and(|id| check(id, &mut f))
                || p["node_id"].as_str().is_some_and(|id| check(id, &mut f))
        }
    }
}

fn visit_event_tags<'a>(
    ev: &'a StoreEvent,
    extra_tags: &'a [String],
    mut f: impl FnMut(&'a str) -> bool,
) -> bool {
    let p = &ev.payload;
    for key in ["tags", "delta"] {
        if let Some(arr) = p.get(key).and_then(|v| v.as_array()) {
            for tag in arr.iter().filter_map(|v| v.as_str()) {
                if f(tag) {
                    return true;
                }
            }
        }
    }
    extra_tags.iter().any(|t| f(t.as_str()))
}

impl WatchFilter {
    pub fn with_include_prefixes(mut self, prefixes: impl IntoIterator<Item = impl Into<String>>) -> Self { self.include_prefixes = prefixes.into_iter().map(Into::into).collect(); self }
    pub fn with_exclude_prefixes(mut self, prefixes: impl IntoIterator<Item = impl Into<String>>) -> Self { self.exclude_prefixes = prefixes.into_iter().map(Into::into).collect(); self }
    pub fn with_include_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self { self.include_tags = tags.into_iter().map(Into::into).collect(); self }
    pub fn with_exclude_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self { self.exclude_tags = tags.into_iter().map(Into::into).collect(); self }
    pub fn is_empty(&self) -> bool { self.include_prefixes.is_empty() && self.exclude_prefixes.is_empty() && self.include_tags.is_empty() && self.exclude_tags.is_empty() }
    pub fn has_tag_rules(&self) -> bool { !self.include_tags.is_empty() || !self.exclude_tags.is_empty() }
    pub fn normalized(&self) -> Result<Self, String> {
        Ok(Self {
            include_prefixes: normalize_filter_list("include_prefixes", &self.include_prefixes, false)?,
            exclude_prefixes: normalize_filter_list("exclude_prefixes", &self.exclude_prefixes, false)?,
            include_tags: normalize_filter_list("include_tags", &self.include_tags, true)?,
            exclude_tags: normalize_filter_list("exclude_tags", &self.exclude_tags, true)?,
        })
    }
    pub fn matches_prefixes_isolated(
        &self,
        ev: &StoreEvent,
        isolated_edge_kinds: &[String],
    ) -> bool {
        if !self.exclude_prefixes.is_empty()
            && visit_event_prefix_subjects(ev, isolated_edge_kinds, |cand| {
                self.exclude_prefixes.iter().any(|p| {
                    let p = p.trim();
                    !p.is_empty() && cand.starts_with(p)
                })
            })
        {
            return false;
        }
        if !self.include_prefixes.is_empty()
            && !visit_event_prefix_subjects(ev, isolated_edge_kinds, |cand| {
                self.include_prefixes.iter().any(|p| {
                    let p = p.trim();
                    !p.is_empty() && cand.starts_with(p)
                })
            })
        {
            return false;
        }
        true
    }
    pub fn matches_event(&self, ev: &StoreEvent) -> bool {
        self.matches_event_with_context(ev, &[], &[])
    }
    pub fn matches_event_with_context(
        &self,
        ev: &StoreEvent,
        extra_tags: &[String],
        isolated_edge_kinds: &[String],
    ) -> bool {
        if !self.matches_prefixes_isolated(ev, isolated_edge_kinds) {
            return false;
        }
        if !self.exclude_tags.is_empty()
            && visit_event_tags(ev, extra_tags, |tag| {
                self.exclude_tags.iter().any(|pat| tag_matches_pattern(tag, pat))
            })
        {
            return false;
        }
        if !self.include_tags.is_empty()
            && !visit_event_tags(ev, extra_tags, |tag| {
                self.include_tags.iter().any(|pat| tag_matches_pattern(tag, pat))
            })
        {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreNotification {
    pub head_seq: u64,
    pub matched_handles: Vec<Handle>,
}

pub struct StoreSubscription {
    rx: mpsc::Receiver<StoreNotification>,
}

impl StoreSubscription {
    pub fn from_receiver(rx: mpsc::Receiver<StoreNotification>) -> Self { Self { rx } }
    pub async fn recv(&mut self) -> Option<StoreNotification> { self.rx.recv().await }
    pub fn try_recv(&mut self) -> Option<StoreNotification> { self.rx.try_recv().ok() }
}

// ---------------------------------------------------------------------------
// File action DTOs (pure-Rust RFC 4648 base64 for zero Cargo deps)
// ---------------------------------------------------------------------------

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(B64_ALPHABET[(triple >> 18) & 0x3f]));
        out.push(char::from(B64_ALPHABET[(triple >> 12) & 0x3f]));
        out.push(if chunk.len() > 1 { char::from(B64_ALPHABET[(triple >> 6) & 0x3f]) } else { '=' });
        out.push(if chunk.len() > 2 { char::from(B64_ALPHABET[triple & 0x3f]) } else { '=' });
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn b64_decode(raw: &str) -> Result<Vec<u8>, String> {
    let b = raw.as_bytes();
    if !b.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((b.len() / 4) * 3);
    for (idx, chunk) in b.as_chunks::<4>().0.iter().enumerate() {
        let pad = usize::from(chunk[2] == b'=') + usize::from(chunk[3] == b'=');
        if pad > 0 && idx + 1 != b.len() / 4 {
            return Err("invalid base64 padding".into());
        }
        if chunk[2] == b'=' && chunk[3] != b'=' {
            return Err("invalid base64 padding".into());
        }
        let v0 = b64_val(chunk[0]).ok_or_else(|| "invalid base64 char".to_string())? as u32;
        let v1 = b64_val(chunk[1]).ok_or_else(|| "invalid base64 char".to_string())? as u32;
        let v2 = if chunk[2] == b'=' { 0 } else { b64_val(chunk[2]).ok_or_else(|| "invalid base64 char".to_string())? as u32 };
        let v3 = if chunk[3] == b'=' { 0 } else { b64_val(chunk[3]).ok_or_else(|| "invalid base64 char".to_string())? as u32 };
        if (chunk[2] == b'=' && v1 & 0xf != 0) || (chunk[3] == b'=' && v2 & 3 != 0) {
            return Err("non-canonical base64 padding bits".into());
        }
        let triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push(((triple >> 16) & 0xff) as u8);
        if chunk[2] != b'=' {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if chunk[3] != b'=' {
            out.push((triple & 0xff) as u8);
        }
    }
    Ok(out)
}

mod serde_b64 {
    use super::*;
    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&b64_encode(bytes))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        b64_decode(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

mod serde_opt_b64 {
    use super::*;
    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => s.serialize_some(&b64_encode(b)),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|s| b64_decode(&s).map_err(serde::de::Error::custom))
            .transpose()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StoreFileAction {
    Write {
        #[serde(with = "serde_b64")]
        #[schemars(with = "String")]
        data: Vec<u8>,
        #[serde(default)]
        overwrite: bool,
    },
    Read,
    Delete,
    Exists,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum StoreFileResult {
    Written { wrote: bool, size_bytes: u64 },
    Bytes {
        #[serde(with = "serde_opt_b64")]
        #[schemars(with = "Option<String>")]
        data: Option<Vec<u8>>,
    },
    Deleted { deleted: bool },
    Exists { exists: bool },
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_op_and_lease_blob_wire_roundtrip() {
        let op: CommitOp = serde_json::from_str(r#"{"DeleteNode":{"id":"n1"}}"#).unwrap();
        assert_eq!(
            op,
            CommitOp::DeleteNode { id: "n1".into(), actor: OMITTED_ACTOR.into() }
        );
        let lease = Lease {
            holder_principal: "agent:w1".into(),
            holder_boot_id: "b1".into(),
            fencing_token: 3,
            acquired_at_ms: 100,
            expires_at_ms: 60_100,
            ttl_ms: 60_000,
            completed_at_ms: None,
        };
        let raw_lease = serde_json::to_string(&lease).unwrap();
        assert_eq!(serde_json::from_str::<LeaseGraphNode>(&raw_lease).unwrap(), lease);

        let blob = BlobRef {
            locator: BlobLocator::StoreInline {
                partition: "pub".into(),
                sha256: "a".repeat(64),
            },
            size_bytes: 12,
            mime_type: "text/plain".into(),
        };
        let raw_blob = serde_json::to_value(&blob).unwrap();
        assert_eq!(raw_blob["locator"]["storage"], "store_inline");
        assert_eq!(serde_json::from_value::<BlobRef>(raw_blob).unwrap(), blob);
    }

    #[test]
    fn file_action_base64_and_scope_segment_roundtrip() {
        for sample in [&b""[..], b"a", b"ab", b"abc", b"hello\x00world\xff"] {
            let act = StoreFileAction::Write { data: sample.to_vec(), overwrite: true };
            let raw = serde_json::to_string(&act).unwrap();
            assert_eq!(serde_json::from_str::<StoreFileAction>(&raw).unwrap(), act);
        }
        assert!(b64_decode("YR==").is_err() && b64_decode("YWJ=").is_err());
        let seg = "a/b:c%d@e";
        let enc = encode_scope_segment(seg);
        assert_eq!(decode_scope_segment(&enc).as_deref(), Some(seg));
        assert!(decode_scope_segment("bad%ZZ").is_none());
        assert_eq!(
            parse_self_read_marker_pk("rm:7:human:a:general"),
            Some("human:a")
        );
        assert!(parse_self_read_marker_pk("rm:07:human:a:general").is_none());
    }

    #[test]
    fn put_typed_node_enforces_full_compiled_node_schema() {
        use crate::state::orm::{NodeKind, NodeSchema};

        #[derive(Serialize, Deserialize)]
        struct StrictNote {
            title: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            extra: Option<String>,
            #[serde(skip)]
            status_tag: Option<String>,
        }

        impl TypedNode for StrictNote {
            const KIND: &'static str = "strict_note";

            fn schema() -> NodeSchema {
                NodeSchema::new(NodeKind::new(Self::KIND).unwrap())
                    .with_required_fields(["title"])
                    .with_json_schema(json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "minLength": 3 }
                        }
                    }))
                    .with_deny_unknown_fields(true)
                    .with_allowed_status_tags(["open", "closed"])
                    .with_require_status_tag(true)
            }

            fn extra_tags(&self) -> Vec<String> {
                self.status_tag.iter().cloned().collect()
            }
        }

        let ok = StrictNote {
            title: "valid".into(),
            extra: None,
            status_tag: Some("status:open".into()),
        };
        assert!(CommitOp::put_typed_node(Some("n1".into()), "human:alice", &ok).is_ok());

        let unknown = StrictNote {
            title: "valid".into(),
            extra: Some("nope".into()),
            status_tag: Some("status:open".into()),
        };
        assert!(CommitOp::put_typed_node(Some("n2".into()), "human:alice", &unknown)
            .unwrap_err()
            .contains("unknown field 'extra'"));

        let missing_status = StrictNote { title: "valid".into(), extra: None, status_tag: None };
        assert!(CommitOp::put_typed_node(Some("n3".into()), "human:alice", &missing_status)
            .unwrap_err()
            .contains("requires a status:* tag"));

        let bad_status = StrictNote {
            title: "valid".into(),
            extra: None,
            status_tag: Some("status:bogus".into()),
        };
        assert!(CommitOp::put_typed_node(Some("n4".into()), "human:alice", &bad_status)
            .unwrap_err()
            .contains("disallowed status tag"));

        let short_title = StrictNote {
            title: "ab".into(),
            extra: None,
            status_tag: Some("status:open".into()),
        };
        assert!(CommitOp::put_typed_node(Some("n5".into()), "human:alice", &short_title)
            .unwrap_err()
            .contains("violates json_schema"));
    }
}

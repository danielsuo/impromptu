//! Views M3 domain & wire types: inter-view `FrameSelectionRef`, staged capability-widening diff &
//! approval, view-owned overlay nodes (`view_annotation`, `view_saved_filter`, `view_rollup`), and
//! Store-first `owns_trigger` cron ingestion budgets & attachment auto-sleep (`specs/views.md` M3).

use super::{
    ConfirmSpec, ViewCapabilityManifest, ViewClassRecord, ViewInstanceRecord, ViewParadigm,
    ViewRecordLifecycle,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------
// Principal-scoped cross-view selection (`follows_selection`, `specs/views.md` 4.3.2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrameSelectionRef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInstanceSelectReq {
    #[serde(default)]
    pub store: Option<String>,
    pub instance_id: String,
    #[serde(default)]
    pub selection: Vec<FrameSelectionRef>,
    #[serde(default)]
    pub clear: Option<bool>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewInstanceSelectResp {
    pub record: ViewInstanceRecord,
    pub principal: String,
    pub selection: Vec<FrameSelectionRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub follower_instance_ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// Staged capability-widening diff & human `<imp-confirm-gate>` approval (6.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StagedWideningDiff {
    pub staged_version: u32,
    pub base_version: u32,
    pub prev_paradigm: ViewParadigm,
    pub staged_paradigm: ViewParadigm,
    pub before_capabilities: ViewCapabilityManifest,
    pub after_capabilities: ViewCapabilityManifest,
    pub widened_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub created_by: String,
    pub created_at_ms: i64,
    pub confirm: ConfirmSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassApproveStagedReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    pub staged_version: u32,
    /// When `true`, discards `staged_version` while keeping `lkg_version` active.
    #[serde(default)]
    pub reject: Option<bool>,
    #[serde(default)]
    pub offline: Option<bool>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewClassApproveStagedResp {
    pub record: ViewClassRecord,
    pub approved: bool,
    pub rejected: bool,
    pub applied_version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widened_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lkg_pinned_instance_ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// View-owned Store overlays: `view_annotation`, `view_saved_filter`, `view_rollup` (4.2.2 Path D)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewAnnotationBody {
    pub id: String,
    pub class_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starred: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    pub lifecycle: ViewRecordLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewAnnotationItem {
    pub node_version: u64,
    pub owner: String,
    pub annotation: ViewAnnotationBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewAnnotationListReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub starred_only: Option<bool>,
    #[serde(default)]
    pub include_orphaned: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewAnnotationListResp {
    pub annotations: Vec<ViewAnnotationItem>,
    pub total_class_annotations: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewAnnotationSaveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub annotation_id: Option<String>,
    pub target_id: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub starred: Option<bool>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewAnnotationSaveResp {
    pub item: ViewAnnotationItem,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewAnnotationDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    pub annotation_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewAnnotationDeleteResp {
    pub annotation_id: String,
    pub deleted: bool,
}

// ---------------------------------------------------------------------------
// Case 1 read-only `view_overlay` (`presents`, `specs/canonical-view-state.md` §2)
// ---------------------------------------------------------------------------

/// Maximum serialized `view_overlay` body size (16 KiB) so SSE payloads stay inline.
pub const MAX_VIEW_OVERLAY_BYTES: usize = 16 * 1024;
/// Maximum character length of `view_overlay.display.title_override`.
pub const MAX_OVERLAY_TITLE_CHARS: usize = 160;
/// Maximum character length of `view_overlay.display.summary`.
pub const MAX_OVERLAY_SUMMARY_CHARS: usize = 1_000;
/// Maximum number of `view_overlay.display.bullets` entries.
pub const MAX_OVERLAY_BULLETS: usize = 8;
/// Maximum character length of each `view_overlay.display.bullets` entry.
pub const MAX_OVERLAY_BULLET_CHARS: usize = 240;
/// Maximum character length of `view_overlay.display.group_key`.
pub const MAX_OVERLAY_GROUP_KEY_CHARS: usize = 64;
/// Maximum character length of each `view_overlay.display.visual` string field.
pub const MAX_OVERLAY_VISUAL_CHARS: usize = 64;

/// Computes the deterministic `view_overlay` node ID:
/// `view_overlay:<view_id>:<sha256_16(ref)>` or
/// `view_overlay:<view_id>:<instance_id>:<sha256_16(ref)>`.
pub fn view_overlay_node_id(view_id: &str, instance_id: Option<&str>, target_ref: &str) -> String {
    let digest = Sha256::digest(target_ref.as_bytes());
    let short_hex = hex::encode(&digest[..8]);
    match instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(iid) => format!(
            "{}{}:{}:{}",
            super::NODE_ID_PREFIX_VIEW_OVERLAY,
            view_id.trim(),
            iid,
            short_hex
        ),
        None => format!(
            "{}{}:{}",
            super::NODE_ID_PREFIX_VIEW_OVERLAY,
            view_id.trim(),
            short_hex
        ),
    }
}

/// Visual-only presentation hints inside [`ViewOverlayDisplay`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlayVisual {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

/// Display-only, revision-pinned presentation copy inside [`ViewOverlayBody`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlayDisplay {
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
    pub visual: Option<ViewOverlayVisual>,
}

/// Canonical body for a read-only `view_overlay` node linked via `presents`
/// (`specs/canonical-view-state.md` §2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlayBody {
    pub id: String,
    #[serde(rename = "ref")]
    pub target_ref: String,
    pub source_rev: u64,
    pub view_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub display: ViewOverlayDisplay,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_by: Option<String>,
    pub lifecycle: ViewRecordLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewOverlayItem {
    pub node_version: u64,
    pub owner: String,
    pub overlay: ViewOverlayBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlayListReq {
    #[serde(default)]
    pub store: Option<String>,
    pub view_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default, rename = "ref")]
    pub target_ref: Option<String>,
    #[serde(default)]
    pub include_orphaned: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewOverlayListResp {
    pub overlays: Vec<ViewOverlayItem>,
    pub total_view_overlays: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlaySaveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub view_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(rename = "ref")]
    pub target_ref: String,
    pub source_rev: u64,
    pub display: ViewOverlayDisplay,
    #[serde(default)]
    pub generated_by: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewOverlaySaveResp {
    pub item: ViewOverlayItem,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewOverlayDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub view_id: String,
    pub overlay_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewOverlayDeleteResp {
    pub overlay_id: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewSavedFilterBody {
    pub id: String,
    pub class_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub name: String,
    pub filters: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param_values: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    pub lifecycle: ViewRecordLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewSavedFilterItem {
    pub node_version: u64,
    pub owner: String,
    pub saved_filter: ViewSavedFilterBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewSavedFilterListReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub include_orphaned: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewSavedFilterListResp {
    pub saved_filters: Vec<ViewSavedFilterItem>,
    pub total_class_saved_filters: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewSavedFilterSaveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub filter_id: Option<String>,
    pub name: String,
    pub filters: Map<String, Value>,
    #[serde(default)]
    pub param_values: Option<Map<String, Value>>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewSavedFilterSaveResp {
    pub item: ViewSavedFilterItem,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewSavedFilterDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    pub filter_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewSavedFilterDeleteResp {
    pub filter_id: String,
    pub deleted: bool,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRollupBody {
    pub id: String,
    pub class_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub name: String,
    pub source_query: RollupSourceQuery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grain: Option<String>,
    pub rows: Vec<Map<String, Value>>,
    pub source_row_count: usize,
    pub as_of_seq: u64,
    pub as_of_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub lifecycle: ViewRecordLifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_expires_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRollupItem {
    pub node_version: u64,
    pub owner: String,
    pub rollup: ViewRollupBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRollupListReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub include_orphaned: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRollupListResp {
    pub rollups: Vec<ViewRollupItem>,
    pub total_class_rollups: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRollupSaveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub rollup_id: Option<String>,
    pub name: String,
    pub source_query: RollupSourceQuery,
    #[serde(default)]
    pub grain: Option<String>,
    /// Optional precomputed rows (when omitted, materialized directly from `source_query` in Store
    /// with zero LLM tokens).
    #[serde(default)]
    pub rows: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    pub source_uri: Option<String>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRollupSaveResp {
    pub item: ViewRollupItem,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewRollupDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    pub rollup_id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewRollupDeleteResp {
    pub rollup_id: String,
    pub deleted: bool,
}

// ---------------------------------------------------------------------------
// Store-first managed ingestion triggers (`owns_trigger`, `specs/views.md` 4.2.2 Path F & 4.3.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewTriggerScope {
    Class,
    Instance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewTriggerSleepReason {
    IdleNoAttachments,
    SoftClosed,
    ClassTrashed,
    ManualPause,
}

impl ViewTriggerSleepReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdleNoAttachments => "idle_no_attachments",
            Self::SoftClosed => "soft_closed",
            Self::ClassTrashed => "class_trashed",
            Self::ManualPause => "manual_pause",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewTriggerBudget {
    pub min_interval_ms: u64,
    pub max_runs_per_day: u32,
    pub max_tokens_per_run: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewTriggerAttachment {
    pub client_id: String,
    pub principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewTriggerItem {
    pub trigger_id: String,
    pub owner_node_id: String,
    pub scope: ViewTriggerScope,
    pub class_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub name: String,
    pub tenant_id: String,
    pub status: String,
    pub sleeping: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep_reason: Option<ViewTriggerSleepReason>,
    pub keep_alive_detached: bool,
    pub active_attachments: usize,
    pub budget: ViewTriggerBudget,
    pub every_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_ms: Option<i64>,
    pub node_version: u64,
    pub owner: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ViewTriggerListReq {
    pub store: Option<String>,
    pub class_id: Option<String>,
    pub instance_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewTriggerListResp {
    pub triggers: Vec<ViewTriggerItem>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewTriggerSaveReq {
    #[serde(default)]
    pub store: Option<String>,
    pub class_id: String,
    /// When set, links `view_instance --owns_trigger--> cron_trigger`; otherwise links `view_class`.
    #[serde(default)]
    pub instance_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub every_secs: Option<u64>,
    #[serde(default)]
    pub cron: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub cmd: Option<String>,
    pub budget: ViewTriggerBudget,
    /// When `false` (default), trigger auto-sleeps (`status = "paused"`) whenever no live instance
    /// has an active open/subscribed attachment (`specs/views.md` 4.3.3).
    #[serde(default)]
    pub keep_alive_detached: Option<bool>,
    #[serde(default)]
    pub paused: Option<bool>,
    #[serde(default)]
    pub source_uri: Option<String>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub as_of_ms: Option<i64>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewTriggerSaveResp {
    pub item: ViewTriggerItem,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewTriggerPresenceReq {
    #[serde(default)]
    pub store: Option<String>,
    pub instance_id: String,
    pub client_id: String,
    /// `true` when the instance is open/subscribed; `false` on close/unsubscribe.
    pub subscribed: bool,
    #[serde(default)]
    pub lease_ttl_ms: Option<i64>,
    #[serde(default)]
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewTriggerPresenceResp {
    pub instance_id: String,
    pub class_id: String,
    pub woke_trigger_ids: Vec<String>,
    pub slept_trigger_ids: Vec<String>,
    pub triggers: Vec<ViewTriggerItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewTriggerDeleteReq {
    #[serde(default)]
    pub store: Option<String>,
    pub trigger_id: String,
    #[serde(default)]
    pub class_id: Option<String>,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ViewTriggerDeleteResp {
    pub trigger_id: String,
    pub deleted: bool,
}

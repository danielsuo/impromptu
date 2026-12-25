//! Composable, zero-token Chief of Staff Brief HTTP API (`specs/brief.md`):
//! - `GET  /api/brief[?summary=1&store_id=<id>]`
//! - `POST /api/brief/actions`
//!
//! Aggregates enabled-plugin `decide`, delta-only `know`, and collapsed `in_motion`
//! projections strictly from durable Store/telemetry state (zero LLM calls on read).
//! Existing canonical domain endpoints remain sole owners of domain mutations; this
//! module owns only per-`(store, principal)` watermark, snooze, and revision-fenced
//! dismiss overlays persisted under `state:<caller>:swarm.brief.<hash>`.

mod sources;

use crate::api_ops::{
    bounded_op_outcome, extract_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx,
};
use crate::api_tasks::load_tasks_config_from_server;
use crate::auth::{is_http_untrusted, resolve_http_caller, AuthContext};
use crate::device_auth::DeviceScope;
use crate::flywheel_index::EncodedPayload;
use crate::multistore::{
    extract_and_strip_store_id, extract_store_id_param, resolve_target_store, MountedStore,
};
use crate::plugins::{
    disabled_plugin_names_or_warn_with_stamp, read_plugins_table_stamp, DisabledPluginsStamp,
};
use crate::rev_table::resolve_viewer_principal;
use crate::server::{
    blocking, build_private_weak_etag_response, compute_viewer_etag_scope, parse_req_json,
    weak_content_etag, ApiErr, AppState,
};
use crate::services::{
    db_file_stamp, hash_plugin_registry_paths, telemetry_db_stamp, DbFileStamp,
};
use crate::tasks_cache::{encode_json_payload, TasksConfigStamp};
use crate::ServerConfig;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router};
use impromptu_core::lock_or_recover;
use impromptu_services::{PrincipalRole, Rbac, TenancyMode};
use impromptu_store::backend::{StoreSyncMeta, DEFAULT_HUMAN_PRINCIPAL};
use impromptu_store::{
    epoch_now_ms, format_state_node_id, human_caller, is_actor_principal, is_human_principal,
    sha256_hex_json, Caller, CommitError, CommitOp, Precondition, Store,
};
use impromptu_swarm::{WaitTarget, WaitTargetKind, WaitTargetView, STATE_BRIEF_PREFIX};
use impromptu_tasks::query::record_future_expiry;
use impromptu_turn::DoorClass;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const BRIEF_SCHEMA_VERSION: u32 = 1;
pub(crate) const BRIEF_ACTIONS_PATH: &str = "/api/brief/actions";
pub(crate) const DEFAULT_WINDOW_MS: i64 = 24 * 3_600_000;
const MAX_ACTION_BODY_BYTES: usize = 64 * 1024;
const MAX_SNOOZE_HORIZON_MS: i64 = 365 * 24 * 3_600_000;
const MAX_SNOOZED_ITEMS: usize = 512;
const MAX_DISMISSED_ITEMS: usize = 1_024;
const MAX_ITEM_ID_LEN: usize = 256;
const MAX_REVISION_LEN: usize = 128;
const MAX_DECIDE_ITEMS: usize = 100;
const MAX_CAS_RETRIES: usize = 3;
const BRIEF_CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_BRIEF_CACHE_ENTRIES: usize = 128;

/// Registers `GET /api/brief` and `POST /api/brief/actions`.
pub(crate) fn brief_routes() -> Router<AppState> {
    use axum::routing::{get, post};
    Router::new()
        .route("/api/brief", get(handle_get_brief))
        .route(
            BRIEF_ACTIONS_PATH,
            post(handle_post_brief_actions).layer(DefaultBodyLimit::max(MAX_ACTION_BODY_BYTES)),
        )
}

// ---------------------------------------------------------------------------
// Wire contract types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DecideKind {
    Approval,
    Decision,
    Blocked,
    Review,
    Triage,
}

impl DecideKind {
    /// Cost-of-waiting tie-break rank within the same priority tier.
    pub(crate) const fn rank(self) -> u8 {
        match self {
            Self::Approval => 0,
            Self::Decision => 1,
            Self::Blocked => 2,
            Self::Review => 3,
            Self::Triage => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct BriefPlugins {
    pub(crate) swarm: bool,
    pub(crate) tasks: bool,
    pub(crate) flywheel: bool,
    pub(crate) models: bool,
    pub(crate) diff: bool,
    pub(crate) views: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefConfirm {
    pub(crate) title: String,
    pub(crate) message: String,
    pub(crate) confirm_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct BriefAction {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) door: DoorClass,
    pub(crate) method: &'static str,
    pub(crate) path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) body: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) primary: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) requires_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) confirm: Option<BriefConfirm>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefReplyTarget {
    pub(crate) method: &'static str,
    pub(crate) path: String,
    pub(crate) field: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_view: Option<&'static str>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct BriefLinks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) inbox_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) message_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) change_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) binding_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) suite_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) class_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct DecideItem {
    pub(crate) id: String,
    pub(crate) revision: String,
    pub(crate) kind: DecideKind,
    pub(crate) source: &'static str,
    pub(crate) priority: u8,
    pub(crate) blocks_count: usize,
    pub(crate) since_ms: i64,
    pub(crate) age_ms: i64,
    pub(crate) title: String,
    pub(crate) summary: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_option: Option<String>,
    pub(crate) route: String,
    pub(crate) links: BriefLinks,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reply_target: Option<BriefReplyTarget>,
    pub(crate) actions: Vec<BriefAction>,
    pub(crate) detail: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WatermarkView {
    pub(crate) first_visit: bool,
    pub(crate) caught_up_at_ms: Option<i64>,
    pub(crate) caught_up_seq: Option<u64>,
    pub(crate) since_ms: i64,
    pub(crate) since_seq: Option<u64>,
    pub(crate) can_undo: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prior_caught_up_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prior_caught_up_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ShippedEntry {
    pub(crate) id: String,
    pub(crate) kind: &'static str,
    pub(crate) title: String,
    pub(crate) at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) change_ref: Option<String>,
    pub(crate) route: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ShippedGroup {
    pub(crate) id: String,
    pub(crate) kind: &'static str,
    pub(crate) title: String,
    pub(crate) count: usize,
    pub(crate) latest_at_ms: i64,
    pub(crate) route: String,
    pub(crate) items: Vec<ShippedEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct HeadsUpItem {
    pub(crate) id: String,
    pub(crate) revision: String,
    pub(crate) kind: &'static str,
    pub(crate) source: &'static str,
    pub(crate) severity: &'static str,
    pub(crate) title: String,
    pub(crate) summary: String,
    pub(crate) at_ms: i64,
    pub(crate) route: String,
    pub(crate) actions: Vec<BriefAction>,
    pub(crate) detail: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct StagedDraftItem {
    pub(crate) id: String,
    pub(crate) revision: String,
    pub(crate) change_ref: String,
    pub(crate) change_key: String,
    pub(crate) publish_state: String,
    pub(crate) is_reply: bool,
    pub(crate) summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) author: Option<String>,
    pub(crate) updated_at_ms: i64,
    pub(crate) route: String,
    pub(crate) actions: Vec<BriefAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefNarrative {
    pub(crate) id: String,
    pub(crate) version: u64,
    pub(crate) summary: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) highlights: Vec<String>,
    pub(crate) author: String,
    pub(crate) as_of_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) as_of_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) since_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) since_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct BriefKnow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) narrative: Option<BriefNarrative>,
    pub(crate) shipped_count: usize,
    pub(crate) shipped: Vec<ShippedGroup>,
    pub(crate) heads_up: Vec<HeadsUpItem>,
    pub(crate) staged: Vec<StagedDraftItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct InMotionCounts {
    pub(crate) active: Option<usize>,
    pub(crate) running: Option<usize>,
    pub(crate) in_review: Option<usize>,
    pub(crate) queued: Option<usize>,
    pub(crate) approved: Option<usize>,
    pub(crate) blocked: Option<usize>,
    pub(crate) agents_working: Option<usize>,
    pub(crate) agents_online: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefGoalRollup {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) status: String,
    pub(crate) priority: u8,
    pub(crate) done: usize,
    pub(crate) active: usize,
    pub(crate) total: usize,
    pub(crate) route: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefHealthSummary {
    pub(crate) status: &'static str,
    pub(crate) total: usize,
    pub(crate) passing: usize,
    pub(crate) warning: usize,
    pub(crate) failing: usize,
    pub(crate) pending: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefQuotaSummary {
    pub(crate) bucket_key: String,
    pub(crate) label: String,
    pub(crate) used_pct: Option<u8>,
    pub(crate) remaining_pct: Option<u8>,
    pub(crate) window: String,
    pub(crate) health: &'static str,
    pub(crate) tight_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefViewLink {
    pub(crate) view: &'static str,
    pub(crate) label: &'static str,
    pub(crate) href: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefInMotion {
    pub(crate) counts: InMotionCounts,
    pub(crate) goals: Vec<BriefGoalRollup>,
    pub(crate) health: Option<BriefHealthSummary>,
    pub(crate) quota: Option<BriefQuotaSummary>,
    pub(crate) links: Vec<BriefViewLink>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct BriefResponse {
    pub(crate) ok: bool,
    pub(crate) schema_version: u32,
    pub(crate) store_id: String,
    pub(crate) viewer_principal: String,
    pub(crate) now_ms: i64,
    pub(crate) head_seq: u64,
    pub(crate) state_version: u64,
    pub(crate) watermark: WatermarkView,
    pub(crate) plugins: BriefPlugins,
    pub(crate) decide_count: usize,
    pub(crate) decide_truncated: bool,
    pub(crate) snoozed_count: usize,
    pub(crate) dismissed_count: usize,
    pub(crate) next_expiry_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) decide: Option<Vec<DecideItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) know: Option<BriefKnow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) in_motion: Option<BriefInMotion>,
}

// ---------------------------------------------------------------------------
// Per-(store, principal) durable overlay state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PriorWatermark {
    pub(crate) caught_up_at_ms: Option<i64>,
    pub(crate) caught_up_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SnoozeEntry {
    pub(crate) until_ms: i64,
    pub(crate) snoozed_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DismissEntry {
    pub(crate) revision: String,
    pub(crate) dismissed_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BriefState {
    #[serde(default = "default_schema_version")]
    pub(crate) schema_version: u32,
    #[serde(default)]
    pub(crate) store_id: String,
    #[serde(default)]
    pub(crate) viewer_principal: String,
    #[serde(default)]
    pub(crate) caught_up_at_ms: Option<i64>,
    #[serde(default)]
    pub(crate) caught_up_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prior_watermark: Option<PriorWatermark>,
    #[serde(default)]
    pub(crate) snoozed: BTreeMap<String, SnoozeEntry>,
    #[serde(default)]
    pub(crate) dismissed: BTreeMap<String, DismissEntry>,
    #[serde(default)]
    pub(crate) updated_at_ms: i64,
}

fn default_schema_version() -> u32 {
    BRIEF_SCHEMA_VERSION
}

impl BriefState {
    pub(crate) fn empty(store_id: &str, viewer_principal: &str) -> Self {
        Self {
            schema_version: BRIEF_SCHEMA_VERSION,
            store_id: store_id.to_string(),
            viewer_principal: viewer_principal.to_string(),
            caught_up_at_ms: None,
            caught_up_seq: None,
            prior_watermark: None,
            snoozed: BTreeMap::new(),
            dismissed: BTreeMap::new(),
            updated_at_ms: 0,
        }
    }

    pub(crate) fn watermark_view(&self, now_ms: i64) -> WatermarkView {
        let first_visit = self.caught_up_at_ms.is_none();
        let since_ms = self
            .caught_up_at_ms
            .unwrap_or_else(|| now_ms.saturating_sub(DEFAULT_WINDOW_MS));
        WatermarkView {
            first_visit,
            caught_up_at_ms: self.caught_up_at_ms,
            caught_up_seq: self.caught_up_seq,
            since_ms,
            since_seq: self.caught_up_seq,
            can_undo: self.prior_watermark.is_some(),
            prior_caught_up_at_ms: self.prior_watermark.and_then(|p| p.caught_up_at_ms),
            prior_caught_up_seq: self.prior_watermark.and_then(|p| p.caught_up_seq),
        }
    }

    pub(crate) fn next_snooze_expiry_ms(&self, now_ms: i64) -> Option<i64> {
        self.snoozed
            .values()
            .map(|e| e.until_ms)
            .filter(|&ts| ts > now_ms)
            .min()
    }

    fn prune_expired_snoozes(&mut self, now_ms: i64) {
        self.snoozed.retain(|_, e| e.until_ms > now_ms);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayVerdict {
    Visible,
    Snoozed(i64),
    Dismissed,
}

pub(crate) fn evaluate_overlay(
    state: &BriefState,
    item_id: &str,
    revision: &str,
    now_ms: i64,
) -> OverlayVerdict {
    if let Some(sn) = state.snoozed.get(item_id) {
        if now_ms < sn.until_ms {
            return OverlayVerdict::Snoozed(sn.until_ms);
        }
    }
    if let Some(dm) = state.dismissed.get(item_id) {
        if dm.revision == revision {
            return OverlayVerdict::Dismissed;
        }
    }
    OverlayVerdict::Visible
}

pub(crate) fn compute_revision(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-brief-rev-v1\0");
    for p in parts {
        h.update((p.len() as u32).to_le_bytes());
        h.update(p.as_bytes());
    }
    format!("r1:{}", hex::encode(&h.finalize()[..8]))
}

pub(crate) fn brief_state_key_hash(store_id: &str, viewer_principal: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-brief-state-v1\0");
    for part in [store_id.trim(), viewer_principal.trim()] {
        h.update((part.len() as u32).to_le_bytes());
        h.update(part.as_bytes());
    }
    hex::encode(&h.finalize()[..12])
}

pub(crate) fn brief_state_node_id(
    caller_principal: &str,
    store_id: &str,
    viewer_principal: &str,
) -> Result<String, String> {
    let key = format!("{STATE_BRIEF_PREFIX}{}", brief_state_key_hash(store_id, viewer_principal));
    format_state_node_id(caller_principal, &key)
}

fn load_brief_state(
    store: &Store,
    caller_principal: &str,
    store_id: &str,
    viewer_principal: &str,
) -> Result<(BriefState, u64), ApiErr> {
    if !is_actor_principal(caller_principal) {
        return Ok((BriefState::empty(store_id, viewer_principal), 0));
    }
    let node_id = brief_state_node_id(caller_principal, store_id, viewer_principal)
        .map_err(ApiErr::bad)?;
    let Some(node) = store
        .node_get(&node_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .filter(|n| !n.deleted)
    else {
        return Ok((BriefState::empty(store_id, viewer_principal), 0));
    };
    let mut parsed: BriefState = serde_json::from_value(node.body).map_err(|e| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("corrupt brief state node '{node_id}': {e}"),
        )
    })?;
    if parsed.schema_version != BRIEF_SCHEMA_VERSION {
        return Err(ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "unsupported brief state schema_version {} on '{node_id}'",
                parsed.schema_version
            ),
        ));
    }
    parsed.store_id = store_id.to_string();
    parsed.viewer_principal = viewer_principal.to_string();
    Ok((parsed, node.version))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BriefActionKind {
    MarkCaughtUp,
    UndoCaughtUp,
    Snooze,
    Unsnooze,
    Dismiss,
    Undismiss,
}

impl BriefActionKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::MarkCaughtUp => "mark_caught_up",
            Self::UndoCaughtUp => "undo_caught_up",
            Self::Snooze => "snooze",
            Self::Unsnooze => "unsnooze",
            Self::Dismiss => "dismiss",
            Self::Undismiss => "undismiss",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BriefActionReq {
    pub(crate) action: BriefActionKind,
    #[serde(default)]
    pub(crate) item_id: Option<String>,
    #[serde(default)]
    pub(crate) revision: Option<String>,
    #[serde(default)]
    pub(crate) until_ms: Option<i64>,
    #[serde(default)]
    pub(crate) at_ms: Option<i64>,
    #[serde(default)]
    pub(crate) at_seq: Option<u64>,
    #[serde(default)]
    pub(crate) expected_version: Option<u64>,
}

fn validate_token(field: &str, raw: Option<&str>, max_len: usize) -> Result<String, ApiErr> {
    let s = raw
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| ApiErr::bad(format!("missing required '{field}'")))?;
    if s.len() > max_len || s.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(ApiErr::bad(format!(
            "invalid '{field}': must be 1..={max_len} non-whitespace printable bytes"
        )));
    }
    Ok(s.to_string())
}

fn evict_oldest<V>(map: &mut BTreeMap<String, V>, cap: usize, ts_of: impl Fn(&V) -> i64) {
    while map.len() > cap {
        let Some(oldest) = map
            .iter()
            .min_by(|(ka, va), (kb, vb)| ts_of(va).cmp(&ts_of(vb)).then_with(|| ka.cmp(kb)))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
}

/// Pure, deterministic state transition for `POST /api/brief/actions`.
/// Returns `(changed, optional_undo_payload)`.
pub(crate) fn apply_brief_action(
    state: &mut BriefState,
    req: &BriefActionReq,
    now_ms: i64,
    head_seq: u64,
) -> Result<(bool, Option<Value>), ApiErr> {
    state.prune_expired_snoozes(now_ms);
    let outcome = match req.action {
        BriefActionKind::MarkCaughtUp => {
            let at_ms = match req.at_ms {
                None => now_ms,
                Some(ts) if ts > 0 && ts <= now_ms => ts,
                Some(_) => return Err(ApiErr::bad("at_ms must be positive and <= server now_ms")),
            };
            let at_seq = match req.at_seq {
                None => head_seq,
                Some(seq) if seq <= head_seq => seq,
                Some(_) => return Err(ApiErr::bad("at_seq must be <= current head_seq")),
            };
            let changed =
                state.caught_up_at_ms != Some(at_ms) || state.caught_up_seq != Some(at_seq);
            if changed {
                state.prior_watermark = Some(PriorWatermark {
                    caught_up_at_ms: state.caught_up_at_ms,
                    caught_up_seq: state.caught_up_seq,
                });
                state.caught_up_at_ms = Some(at_ms);
                state.caught_up_seq = Some(at_seq);
            }
            let undo = state
                .prior_watermark
                .is_some()
                .then(|| json!({ "action": "undo_caught_up" }));
            (changed, undo)
        }
        BriefActionKind::UndoCaughtUp => {
            let prior = state.prior_watermark.take().ok_or_else(|| {
                ApiErr(StatusCode::CONFLICT, "no prior caught-up watermark to restore".into())
            })?;
            state.caught_up_at_ms = prior.caught_up_at_ms;
            state.caught_up_seq = prior.caught_up_seq;
            (true, None)
        }
        BriefActionKind::Snooze => {
            let item_id = validate_token("item_id", req.item_id.as_deref(), MAX_ITEM_ID_LEN)?;
            let revision = req
                .revision
                .as_deref()
                .map(|r| validate_token("revision", Some(r), MAX_REVISION_LEN))
                .transpose()?;
            let until_ms = req
                .until_ms
                .ok_or_else(|| ApiErr::bad("snooze requires 'until_ms'"))?;
            if until_ms <= now_ms {
                return Err(ApiErr::bad("snooze 'until_ms' must be strictly in the future"));
            }
            if until_ms > now_ms.saturating_add(MAX_SNOOZE_HORIZON_MS) {
                return Err(ApiErr::bad("snooze 'until_ms' exceeds maximum 365-day horizon"));
            }
            let prev = state.snoozed.insert(
                item_id.clone(),
                SnoozeEntry { until_ms, snoozed_at_ms: now_ms, revision },
            );
            evict_oldest(&mut state.snoozed, MAX_SNOOZED_ITEMS, |e| e.snoozed_at_ms);
            let changed = prev.as_ref().is_none_or(|p| p.until_ms != until_ms);
            (changed, Some(json!({ "action": "unsnooze", "item_id": item_id })))
        }
        BriefActionKind::Unsnooze => {
            let item_id = validate_token("item_id", req.item_id.as_deref(), MAX_ITEM_ID_LEN)?;
            let removed = state.snoozed.remove(&item_id).is_some();
            (removed, None)
        }
        BriefActionKind::Dismiss => {
            let item_id = validate_token("item_id", req.item_id.as_deref(), MAX_ITEM_ID_LEN)?;
            let revision = validate_token("revision", req.revision.as_deref(), MAX_REVISION_LEN)?;
            let prev = state.dismissed.insert(
                item_id.clone(),
                DismissEntry { revision: revision.clone(), dismissed_at_ms: now_ms },
            );
            evict_oldest(&mut state.dismissed, MAX_DISMISSED_ITEMS, |e| e.dismissed_at_ms);
            let changed = prev.as_ref().is_none_or(|p| p.revision != revision);
            (
                changed,
                Some(json!({ "action": "undismiss", "item_id": item_id, "revision": revision })),
            )
        }
        BriefActionKind::Undismiss => {
            let item_id = validate_token("item_id", req.item_id.as_deref(), MAX_ITEM_ID_LEN)?;
            let want_rev = req
                .revision
                .as_deref()
                .map(|r| validate_token("revision", Some(r), MAX_REVISION_LEN))
                .transpose()?;
            if let (Some(want), Some(cur)) = (&want_rev, state.dismissed.get(&item_id)) {
                if cur.revision != *want {
                    return Err(ApiErr(
                        StatusCode::CONFLICT,
                        format!(
                            "dismiss revision conflict for '{item_id}': expected '{want}', current '{}'",
                            cur.revision
                        ),
                    ));
                }
            }
            let removed = state.dismissed.remove(&item_id).is_some();
            (removed, None)
        }
    };
    state.updated_at_ms = now_ms;
    Ok(outcome)
}

pub(crate) fn rank_decide_items(items: &mut [DecideItem]) {
    items.sort_by(|a, b| {
        (a.priority, a.kind.rank(), Reverse(a.blocks_count), a.since_ms, a.id.as_str()).cmp(&(
            b.priority,
            b.kind.rank(),
            Reverse(b.blocks_count),
            b.since_ms,
            b.id.as_str(),
        ))
    });
}

pub(crate) fn append_overlay_actions(
    actions: &mut Vec<BriefAction>,
    item_id: &str,
    revision: &str,
    include_snooze: bool,
) {
    if include_snooze {
        actions.push(BriefAction {
            id: "snooze".into(),
            label: "Snooze".into(),
            door: DoorClass::TwoWay,
            method: "POST",
            path: BRIEF_ACTIONS_PATH.into(),
            body: Some(json!({ "action": "snooze", "item_id": item_id, "revision": revision })),
            primary: false,
            requires_input: true,
            confirm: None,
        });
    }
    actions.push(BriefAction {
        id: "dismiss".into(),
        label: "Dismiss".into(),
        door: DoorClass::TwoWay,
        method: "POST",
        path: BRIEF_ACTIONS_PATH.into(),
        body: Some(json!({ "action": "dismiss", "item_id": item_id, "revision": revision })),
        primary: false,
        requires_input: false,
        confirm: None,
    });
}

// ---------------------------------------------------------------------------
// Auth, DeviceScope, taint, and strict viewer identity
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct BriefViewer {
    pub(crate) caller: Caller,
    pub(crate) principal: String,
    pub(crate) is_human: bool,
    handles: BTreeSet<String>,
}

impl BriefViewer {
    pub(crate) fn from_caller(
        cfg: &ServerConfig,
        headers: &HeaderMap,
        auth_ctx: Option<&AuthContext>,
        caller: Caller,
        multi_user: bool,
    ) -> Self {
        let is_human = caller.is_human();
        let principal = if multi_user || !is_human {
            caller.principal.clone()
        } else {
            resolve_viewer_principal(cfg, headers, auth_ctx)
        };
        let mut handles = BTreeSet::new();
        if is_human {
            if let Some(id) = caller.principal.strip_prefix("human:") {
                let lc = id.trim().to_ascii_lowercase();
                if !lc.is_empty() {
                    handles.insert(lc);
                }
            }
            if !multi_user && caller.principal == DEFAULT_HUMAN_PRINCIPAL {
                handles.insert("owner".into());
                handles.insert("human".into());
                if let Some(id) = principal.strip_prefix("human:") {
                    let lc = id.trim().to_ascii_lowercase();
                    if !lc.is_empty() {
                        handles.insert(lc);
                    }
                }
                let user = crate::resolve_request_human_user(cfg, headers);
                if let Some(clean) = crate::sanitize_human_user(&user) {
                    let lc = clean.to_ascii_lowercase();
                    if !crate::is_generic_human_handle(&lc) {
                        handles.insert(lc);
                    }
                }
            }
        }
        Self { caller, principal, is_human, handles }
    }

    pub(crate) fn matches_human_id(&self, raw: &str) -> bool {
        if !self.is_human {
            return false;
        }
        let lc = raw.trim().trim_start_matches('@').to_ascii_lowercase();
        let bare = lc.strip_prefix("human:").unwrap_or(&lc);
        !bare.is_empty() && !bare.contains(':') && self.handles.contains(bare)
    }

    pub(crate) fn matches_principal(&self, raw: &str) -> bool {
        let lc = raw.trim().trim_start_matches('@').to_ascii_lowercase();
        if lc == "role:human" {
            return self.is_human;
        }
        if let Some(id) = lc.strip_prefix("human:") {
            self.matches_human_id(id)
        } else {
            !lc.contains(':') && self.matches_human_id(&lc)
        }
    }

    pub(crate) fn matches_wait_kind(&self, kind: WaitTargetKind, id: &str) -> bool {
        match kind {
            WaitTargetKind::Human => self.matches_human_id(id),
            WaitTargetKind::Role => self.is_human && id.eq_ignore_ascii_case("human"),
            WaitTargetKind::Agent | WaitTargetKind::External => false,
        }
    }

    pub(crate) fn matches_wait(&self, w: &WaitTargetView) -> bool {
        self.matches_wait_kind(w.kind, &w.id)
    }

    pub(crate) fn matches_wait_target(&self, wt: &WaitTarget) -> bool {
        self.matches_wait_kind(wt.kind(), wt.id())
    }
}

fn forbidden(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::FORBIDDEN, msg.into())
}

fn resolve_brief_viewer(
    cfg: &ServerConfig,
    headers: &HeaderMap,
    auth_ctx: Option<&AuthContext>,
    write: bool,
) -> Result<BriefViewer, ApiErr> {
    if is_http_untrusted(headers) {
        return Err(forbidden("permission denied: untrusted provenance cannot access /api/brief"));
    }
    let raw_hdr = headers
        .get("x-impromptu-principal")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    let explicit_hdr = !raw_hdr.is_empty();
    let header_caller = resolve_http_caller(headers)?;
    let rbac = Rbac::from_config_path(cfg.config_path.as_deref())
        .map_err(|e| forbidden(format!("permission denied: rbac load: {e}")))?;
    let multi_user = matches!(rbac.config.tenancy, Some(TenancyMode::MultiUser { .. }));
    let caller = if let Some(AuthContext::Device(dev)) = auth_ctx {
        let dev_p = dev.principal.trim();
        let is_owner = dev.has_scope(DeviceScope::Owner);
        if write && (!is_owner || !is_human_principal(dev_p)) {
            return Err(forbidden(format!(
                "permission denied: principal '{}' lacks owner human scope for brief actions",
                dev.principal
            )));
        }
        if !is_owner && !dev.has_scope(DeviceScope::ReadOnly) {
            return Err(forbidden(format!(
                "permission denied: principal '{}' lacks read scope for /api/brief",
                dev.principal
            )));
        }
        let dev_caller = if dev_p == "human" {
            human_caller()
        } else {
            Caller::from_external(dev_p).map_err(forbidden)?
        };
        if explicit_hdr {
            if write
                && (!header_caller.is_human()
                    || (header_caller.principal != "human"
                        && header_caller.principal != dev_caller.principal))
            {
                return Err(forbidden(format!(
                    "permission denied: header principal '{}' does not match device principal '{dev_p}'",
                    header_caller.principal
                )));
            }
            if (header_caller.is_human() || multi_user)
                && header_caller.principal != dev_caller.principal
            {
                return Err(forbidden(format!(
                    "permission denied: device principal '{dev_p}' cannot act as caller '{}'",
                    header_caller.principal
                )));
            }
        }
        if explicit_hdr && !write && !multi_user && !header_caller.is_human() {
            header_caller
        } else {
            dev_caller
        }
    } else {
        header_caller
    };
    if write && !caller.is_human() {
        return Err(forbidden(format!(
            "permission denied: principal '{}' is not human; only direct human principals may call /api/brief/actions",
            caller.principal
        )));
    }
    let p = caller.principal.trim();
    let unnamed = !matches!(auth_ctx, Some(AuthContext::Device(_)))
        && (!explicit_hdr || raw_hdr.eq_ignore_ascii_case("human"));
    match &rbac.config.tenancy {
        Some(tenancy @ TenancyMode::MultiUser { .. }) => {
            if unnamed || p == "human" {
                let target = if write { "brief actions" } else { "/api/brief" };
                return Err(forbidden(format!(
                    "permission denied: multi_user {target} requires an explicit principal"
                )));
            }
            if write {
                let role = tenancy.role_for(p);
                if !matches!(
                    role,
                    PrincipalRole::Owner | PrincipalRole::Admin | PrincipalRole::Member
                ) {
                    return Err(forbidden(format!(
                        "permission denied: principal '{p}' (role '{}') cannot mutate brief state",
                        role.as_str()
                    )));
                }
            }
        }
        Some(TenancyMode::SingleUser { owner }) if write && rbac.config.enabled => {
            if !unnamed && p != "human" && p != owner.trim() {
                return Err(forbidden(format!(
                    "permission denied: principal '{p}' is not the configured owner"
                )));
            }
        }
        Some(TenancyMode::SingleUser { .. }) | None => {}
    }
    Ok(BriefViewer::from_caller(cfg, headers, auth_ctx, caller, multi_user))
}

fn extract_brief_store_id(
    q: &HashMap<String, String>,
    body: Option<&mut Value>,
) -> Result<Option<String>, ApiErr> {
    let q_store = q.get("store").map(String::as_str).map(str::trim).filter(|s| !s.is_empty());
    let b_store = body
        .as_ref()
        .and_then(|v| v.get("store"))
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_str()
                .map(|s| s.trim().to_string())
                .ok_or_else(|| ApiErr::bad("store must be a string"))
        })
        .transpose()?
        .filter(|s| !s.is_empty());
    let sid = match body {
        Some(v) => {
            if let Some(obj) = v.as_object_mut() {
                obj.remove("store");
            }
            extract_and_strip_store_id(q, v)?
        }
        None => extract_store_id_param(q, None)?,
    };
    let mut chosen = sid;
    for alt in [q_store, b_store.as_deref()].into_iter().flatten() {
        if let Some(ref cur) = chosen {
            if cur != alt {
                return Err(ApiErr::bad(format!(
                    "conflicting store_id ('{cur}') and store ('{alt}') parameters"
                )));
            }
        } else {
            chosen = Some(alt.to_string());
        }
    }
    Ok(chosen)
}

fn parse_summary_flag(q: &HashMap<String, String>) -> Result<bool, ApiErr> {
    match q.get("summary").map(|s| s.trim()) {
        None | Some("" | "0" | "false" | "FALSE") => Ok(false),
        Some("1" | "true" | "TRUE") => Ok(true),
        Some(other) => Err(ApiErr::bad(format!("invalid summary parameter '{other}'"))),
    }
}

// ---------------------------------------------------------------------------
// Stamp-validated cache keyed strictly by (store_path, store_id, viewer)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BriefCacheKey {
    store_path: PathBuf,
    store_id: String,
    viewer_principal: String,
    viewer_scope: String,
    summary_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BriefCacheStamp {
    db_stamp: DbFileStamp,
    telemetry_stamp: DbFileStamp,
    cfg_stamp: TasksConfigStamp,
    store_uid: String,
    schema_version: u64,
    head_seq: u64,
    plugins_stamp: DisabledPluginsStamp,
}

#[derive(Clone)]
struct CachedBrief {
    computed_at: Instant,
    next_expiry_ms: Option<i64>,
    stamp: BriefCacheStamp,
    etag: String,
    payload: EncodedPayload,
}

fn brief_cache() -> &'static Mutex<HashMap<BriefCacheKey, CachedBrief>> {
    static CACHE: OnceLock<Mutex<HashMap<BriefCacheKey, CachedBrief>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn manifests_match(ps: &DisabledPluginsStamp) -> bool {
    ps.manifest_paths.is_empty()
        || hash_plugin_registry_paths(&ps.manifest_paths) == ps.manifest_stamp
}

fn lookup_brief_cache(
    key: &BriefCacheKey,
    store: &Store,
    cur_db: DbFileStamp,
    cur_tel: DbFileStamp,
    cur_cfg: &TasksConfigStamp,
    now_ms: i64,
) -> Option<(String, EncodedPayload)> {
    let cand = {
        let g = lock_or_recover(brief_cache());
        g.get(key).cloned()?
    };
    if cand.computed_at.elapsed() >= BRIEF_CACHE_TTL {
        return None;
    }
    if cand.next_expiry_ms.is_some_and(|exp| now_ms >= exp) {
        return None;
    }
    if cand.stamp.cfg_stamp != *cur_cfg || cand.stamp.telemetry_stamp != cur_tel {
        return None;
    }
    if !manifests_match(&cand.stamp.plugins_stamp) {
        return None;
    }
    if cand.stamp.db_stamp.is_some() && cur_db == cand.stamp.db_stamp {
        return Some((cand.etag, cand.payload));
    }
    if cand.stamp.db_stamp.is_none() && cur_db.is_none() {
        let meta = store.sync_meta().ok()?;
        let (present, rows_hash) = read_plugins_table_stamp(store).ok()?;
        if meta.store_uid == cand.stamp.store_uid
            && meta.schema_version == cand.stamp.schema_version
            && meta.head_seq == cand.stamp.head_seq
            && present == cand.stamp.plugins_stamp.table_present
            && rows_hash == cand.stamp.plugins_stamp.rows_hash
        {
            return Some((cand.etag, cand.payload));
        }
    }
    None
}

fn store_brief_cache(key: BriefCacheKey, entry: CachedBrief) {
    let mut g = lock_or_recover(brief_cache());
    g.retain(|_, v| v.computed_at.elapsed() < BRIEF_CACHE_TTL);
    if g.len() >= MAX_BRIEF_CACHE_ENTRIES {
        if let Some(oldest) = g.iter().min_by_key(|(_, v)| v.computed_at).map(|(k, _)| k.clone()) {
            g.remove(&oldest);
        }
    }
    g.insert(key, entry);
}

fn invalidate_brief_viewer_cache(store_path: &Path, store_id: &str, viewer_principal: &str) {
    let mut g = lock_or_recover(brief_cache());
    g.retain(|k, _| {
        !(k.store_path == store_path
            && k.store_id == store_id
            && k.viewer_principal == viewer_principal)
    });
}

fn build_brief_etag(
    key: &BriefCacheKey,
    meta: &StoreSyncMeta,
    resp: &BriefResponse,
) -> Result<String, ApiErr> {
    // Strip volatile clock/sequence fields so weak ETag 304s survive the 30 s TTL and
    // unrelated heartbeats when the projected Brief content itself is unchanged.
    let mut stable = resp.clone();
    stable.now_ms = 0;
    stable.head_seq = 0;
    if stable.watermark.first_visit {
        stable.watermark.since_ms = 0;
    }
    if let Some(ref mut items) = stable.decide {
        for it in items {
            it.age_ms = 0;
        }
    }
    let stable_bytes = serde_json::to_vec(&stable)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let sp = key.store_path.to_string_lossy();
    let sv = meta.schema_version.to_string();
    let mode = if key.summary_only { "summary" } else { "full" };
    Ok(weak_content_etag(
        "brief",
        &key.viewer_scope,
        &[sp.as_ref(), &key.store_id, &meta.store_uid, &sv, &key.viewer_principal, mode],
        &stable_bytes,
    ))
}

fn compute_brief_sync(
    cfg: &ServerConfig,
    target: &MountedStore,
    viewer: &BriefViewer,
    key: BriefCacheKey,
) -> Result<(String, EncodedPayload), ApiErr> {
    let now_ms = epoch_now_ms();
    let pre_cfg = TasksConfigStamp::capture(cfg);
    let pre_db = db_file_stamp(&target.store_path);
    let pre_tel = telemetry_db_stamp(&target.store_path);
    if let Some(hit) =
        lookup_brief_cache(&key, &target.store, pre_db, pre_tel, &pre_cfg, now_ms)
    {
        return Ok(hit);
    }
    let meta = target
        .store
        .sync_meta()
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let (disabled, plugins_stamp) =
        disabled_plugin_names_or_warn_with_stamp(&target.store, cfg.config_path.as_deref());
    let tasks_cfg = load_tasks_config_from_server(cfg)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let plugins = BriefPlugins {
        swarm: !disabled.contains("swarm"),
        tasks: !disabled.contains("tasks") && tasks_cfg.enabled,
        flywheel: !disabled.contains("flywheel"),
        models: !disabled.contains("models"),
        diff: !disabled.contains("diff"),
        views: !disabled.contains("views"),
    };
    let (state, state_version) = load_brief_state(
        &target.store,
        &viewer.caller.principal,
        &target.store_id,
        &viewer.principal,
    )?;
    let (resp, cacheable) = sources::project_brief(sources::BriefProjectInput {
        cfg,
        store: &target.store,
        store_id: &target.store_id,
        viewer,
        plugins,
        state: &state,
        state_version,
        head_seq: meta.head_seq,
        now_ms,
        summary_only: key.summary_only,
    })?;
    let payload = encode_json_payload(&resp)?;
    let etag = build_brief_etag(&key, &meta, &resp)?;
    if cacheable {
        if let Some(ps) = plugins_stamp {
            let post_db = db_file_stamp(&target.store_path);
            let post_tel = telemetry_db_stamp(&target.store_path);
            let mem_ok = pre_db.is_some()
                || target.store.sync_meta().ok().is_some_and(|m| {
                    m.store_uid == meta.store_uid
                        && m.schema_version == meta.schema_version
                        && m.head_seq == meta.head_seq
                });
            if post_db == pre_db && post_tel == pre_tel && mem_ok {
                store_brief_cache(
                    key,
                    CachedBrief {
                        computed_at: Instant::now(),
                        next_expiry_ms: resp.next_expiry_ms,
                        stamp: BriefCacheStamp {
                            db_stamp: pre_db,
                            telemetry_stamp: pre_tel,
                            cfg_stamp: pre_cfg,
                            store_uid: meta.store_uid,
                            schema_version: meta.schema_version,
                            head_seq: meta.head_seq,
                            plugins_stamp: ps,
                        },
                        etag: etag.clone(),
                        payload: payload.clone(),
                    },
                );
            }
        }
    }
    Ok((etag, payload))
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

async fn handle_get_brief(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let auth_ref = auth.as_ref().map(|e| &e.0);
    let viewer = resolve_brief_viewer(&s.cfg, &headers, auth_ref, false)?;
    let summary_only = parse_summary_flag(&q)?;
    let sid = extract_brief_store_id(&q, None)?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let viewer_scope = compute_viewer_etag_scope(&s.cfg, &headers, auth_ref);
    let key = BriefCacheKey {
        store_path: target.store_path.clone(),
        store_id: target.store_id.clone(),
        viewer_principal: viewer.principal.clone(),
        viewer_scope,
        summary_only,
    };
    let cfg = s.cfg.clone();
    let (etag, payload) = blocking(move || compute_brief_sync(&cfg, &target, &viewer, key)).await?;
    Ok(build_private_weak_etag_response(&method, &headers, etag, payload.raw, payload.gzip))
}

fn commit_brief_action_sync(
    store: &Store,
    store_id: &str,
    viewer: &BriefViewer,
    req: &BriefActionReq,
) -> Result<OpExecOk<()>, ApiErr> {
    let node_id = brief_state_node_id(&viewer.caller.principal, store_id, &viewer.principal)
        .map_err(ApiErr::bad)?;
    let attempts = if req.expected_version.is_some() { 1 } else { MAX_CAS_RETRIES };
    for attempt in 0..attempts {
        let (mut state, cur_ver) =
            load_brief_state(store, &viewer.caller.principal, store_id, &viewer.principal)?;
        if let Some(exp) = req.expected_version {
            if exp != cur_ver {
                return Err(ApiErr(
                    StatusCode::CONFLICT,
                    format!("brief state version conflict: expected {exp}, current {cur_ver}"),
                ));
            }
        }
        let now_ms = epoch_now_ms();
        let head_seq = store
            .head_seq()
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let (changed, undo) = apply_brief_action(&mut state, req, now_ms, head_seq)?;
        let body_val = serde_json::to_value(&state)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let pre = Precondition::NodeVersion { id: node_id.clone(), expected: cur_ver };
        let op = CommitOp::PutNode {
            id: Some(node_id.clone()),
            tags: vec!["state".into()],
            owner: viewer.caller.principal.clone(),
            body: body_val,
        };
        match store.commit_as(&viewer.caller, &[pre], &[op]) {
            Ok(res) => {
                let new_ver = res
                    .nodes
                    .iter()
                    .find(|n| n.id == node_id)
                    .map_or(cur_ver + 1, |n| n.version);
                let mut next_exp = None;
                record_future_expiry(&mut next_exp, state.next_snooze_expiry_ms(now_ms), now_ms);
                let wm = state.watermark_view(now_ms);
                let mut out = json!({
                    "ok": true,
                    "store_id": store_id,
                    "viewer_principal": viewer.principal,
                    "action": req.action.as_str(),
                    "changed": changed,
                    "state_version": new_ver,
                    "watermark": wm,
                    "snoozed_count": state.snoozed.len(),
                    "dismissed_count": state.dismissed.len(),
                    "next_expiry_ms": next_exp,
                });
                if let (Some(u), Some(obj)) = (undo, out.as_object_mut()) {
                    obj.insert("undo".into(), u);
                }
                let stored_outcome = bounded_op_outcome(&out, || {
                    json!({
                        "ok": true,
                        "store_id": store_id,
                        "action": req.action.as_str(),
                        "changed": changed,
                        "state_version": new_ver,
                        "watermark": wm,
                    })
                });
                return Ok(OpExecOk {
                    status: StatusCode::OK,
                    body: out,
                    stored_outcome,
                    seq: Some(res.head_seq),
                    extra: (),
                });
            }
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < attempts => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(ApiErr(StatusCode::CONFLICT, "brief state changed concurrently; retry".into()))
}

async fn handle_post_brief_actions(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    raw_body: Bytes,
) -> Result<Response, ApiErr> {
    let auth_ref = auth.as_ref().map(|e| &e.0);
    let viewer = resolve_brief_viewer(&s.cfg, &headers, auth_ref, true)?;
    let mut val = parse_req_json(&raw_body, "brief action")?;
    let sid = extract_brief_store_id(&q, Some(&mut val))?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let client_op_id = extract_client_op_id(&headers, &mut val, &[])?;
    let req_hash = client_op_id.as_ref().map(|_| {
        sha256_hex_json(&json!({
            "endpoint": BRIEF_ACTIONS_PATH,
            "store_id": target.store_id,
            "viewer_principal": viewer.principal,
            "req": val,
        }))
    });
    let req: BriefActionReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid brief action request: {e}")))?;
    let boot_id = s.boot_id.clone();
    let presence = Arc::clone(&s.presence);
    let store_path = target.store_path.clone();
    let store_id = target.store_id.clone();
    let viewer_p = viewer.principal.clone();
    let (status, body) = blocking(move || {
        let ctx = ReservedOpCtx {
            store: &target.store,
            store_id: &target.store_id,
            caller: &viewer.caller,
            boot_id: &boot_id,
            presence: &presence,
            client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
        };
        Ok(run_reserved_op_sync(&ctx, || {
            commit_brief_action_sync(&target.store, &target.store_id, &viewer, &req)
        })?
        .into_pair())
    })
    .await?;
    if status.is_success() {
        invalidate_brief_viewer_cache(&store_path, &store_id, &viewer_p);
    }
    Ok((
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Json(body),
    )
        .into_response())
}

#[cfg(test)]
#[path = "brief_rpc_test.rs"]
mod tests;

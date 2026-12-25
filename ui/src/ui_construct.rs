//! Agent-callable `ui_construct` tool + Store persistence + `ui.construct` SSE event contract.
//!
//! Lets agents open and choreograph a live constructing UI pane in real time across the four
//! Impromptu construction stages (`shell` → `skeleton` → `controls` → `live`, or `error` on a
//! blocker). Each call persists a durable `kind = "ui_construction"` Store node (surviving page
//! reload) and emits a `kind = "ui.construct"` Store event that `ui/src/sse.rs` pushes with
//! zero debounce over `/api/events` as `event: ui_construct`.

use crate::surface_verify::{door_class_to_ts, verify_view_spec_json, VerifiedViewSpec};
use crate::view_compiler::{
    compile_view_spec_with_options, sanitize_doc_id, sanitize_node_id, transition_document_patches,
    validate_ui_document, MountMode, UiDocument, UiNode, UiPatch, UiRoot, ViewCompileOptions,
    UI_DOCUMENT_SCHEMA_VERSION,
};
use impromptu_core::plugin::is_valid_plugin_ident;
use impromptu_core::stack::canonical_root_check;
use impromptu_core::{Context, Func, Output};
use impromptu_store::{Caller, NodePutReq, RowData, SqlVal, Store, StoreReadResult};
use impromptu_turn::{ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Store event kind emitted on every `ui_construct` transition and forwarded via SSE `ui_construct`.
pub const UI_CONSTRUCT_EVENT_KIND: &str = "ui.construct";
/// Durable Store node kind holding the latest construction snapshot for reload hydration.
pub const UI_CONSTRUCT_NODE_KIND: &str = "ui_construction";
/// Registered agent tool name.
pub const UI_CONSTRUCT_TOOL_NAME: &str = "ui_construct";

const MAX_SESSION_ID_LEN: usize = 96;
const MAX_TITLE_LEN: usize = 160;
const MAX_STATUS_LEN: usize = 400;
const MAX_REGIONS: usize = 12;
const MAX_CONTROLS: usize = 12;

/// Typed construction lifecycle stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiConstructStage {
    Shell,
    Skeleton,
    Controls,
    Live,
    Error,
}

impl UiConstructStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Skeleton => "skeleton",
            Self::Controls => "controls",
            Self::Live => "live",
            Self::Error => "error",
        }
    }
}

/// Where the constructing pane should open in the workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiConstructTarget {
    #[default]
    Split,
    Tab,
}

/// Structural skeleton region archetype previewed during `stage = "skeleton"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiConstructRegionKind {
    Kpi,
    List,
    Table,
    Board,
    Chart,
    Detail,
}

/// Single structural region preview card for `stage = "skeleton"`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UiConstructRegion {
    pub id: String,
    pub kind: UiConstructRegionKind,
    #[serde(default)]
    pub label: Option<String>,
}

/// Single preview toolbar control affixed during `stage = "controls"`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UiConstructControl {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub door: DoorClass,
}

/// Strongly typed arguments for the `ui_construct` tool and `POST /api/ui/construct`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UiConstructArgs {
    /// Stable session ID returned by `stage = "shell"`; omit on initial `shell` to auto-generate.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Lifecycle stage: `shell`, `skeleton`, `controls`, `live`, or `error`.
    pub stage: UiConstructStage,
    /// Pane/view title (inherited from existing session if omitted on later stages).
    #[serde(default)]
    pub title: Option<String>,
    /// Short live status line shown in the blueprint header (or blocker reason on `error`).
    #[serde(default)]
    pub status_text: Option<String>,
    /// Structural region placeholders to animate during `skeleton`.
    #[serde(default)]
    pub regions: Option<Vec<UiConstructRegion>>,
    /// Toolbar controls to affix with door-class rings during `controls`.
    #[serde(default)]
    pub controls: Option<Vec<UiConstructControl>>,
    /// Verified Tier-2 declarative `ViewSpec` JSON object (required for `stage = "live"`).
    #[serde(default)]
    pub view_spec: Option<Value>,
    /// Optional originating omni/channel message ID.
    #[serde(default)]
    pub source_message_id: Option<String>,
    /// Pane placement preference (`split` default, or `tab`).
    #[serde(default)]
    pub target: Option<UiConstructTarget>,
}

fn validate_session_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SESSION_ID_LEN {
        return Err(format!(
            "session_id must be 1..={MAX_SESSION_ID_LEN} characters"
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(
            "session_id may only contain ASCII letters, digits, '-', '_', or '.'".into(),
        );
    }
    Ok(trimmed.to_string())
}

fn sanitize_inline_text(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        if is_bidi_control(ch) {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
        if out.chars().count() >= max_len {
            break;
        }
    }
    out.trim().chars().take(max_len).collect()
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
    )
}

fn sanitize_opt_text(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.and_then(|s| {
        let cleaned = sanitize_inline_text(&s, max_len);
        (!cleaned.is_empty()).then_some(cleaned)
    })
}

fn row_data_to_json(row: RowData) -> Value {
    let mut fields = Map::new();
    for (col, val) in row.columns {
        let jv = match val {
            SqlVal::Null => Value::Null,
            SqlVal::Text(s) => Value::String(s),
            SqlVal::Int(i) => json!(i),
            SqlVal::Real(f) if f.is_finite() => json!(f),
            SqlVal::Real(_) => Value::Null,
            SqlVal::Bool(b) => Value::Bool(b),
            SqlVal::Json(v) => v,
            SqlVal::Blob(_) => Value::Null,
        };
        fields.insert(col, jv);
    }
    let mut obj = fields.clone();
    obj.insert("fields".to_string(), Value::Object(fields));
    if let Some(v) = row.version {
        obj.insert("version".to_string(), json!(v));
    }
    if let Some(ts) = row.updated_at {
        obj.insert("updated_at".to_string(), json!(ts));
    }
    Value::Object(obj)
}

pub(crate) fn snapshot_store_sources(store: &Store, verified: &VerifiedViewSpec) -> BTreeMap<String, Vec<Value>> {
    let mut out = BTreeMap::new();
    for (name, src) in &verified.spec.sources {
        let Some(ref read) = src.read else {
            continue;
        };
        let Ok(res) = store.read(read.clone()) else {
            continue;
        };
        let rows: Vec<Value> = match res {
            StoreReadResult::Node(opt) => {
                opt.into_iter().filter_map(|n| serde_json::to_value(n).ok()).collect()
            }
            StoreReadResult::Nodes(ns) => {
                ns.into_iter().filter_map(|n| serde_json::to_value(n).ok()).collect()
            }
            StoreReadResult::TagCounts(ts) => {
                ts.into_iter().filter_map(|t| serde_json::to_value(t).ok()).collect()
            }
            StoreReadResult::NodeTagEntries(es) => {
                es.into_iter().filter_map(|e| serde_json::to_value(e).ok()).collect()
            }
            StoreReadResult::Edges(es) => {
                es.into_iter().filter_map(|e| serde_json::to_value(e).ok()).collect()
            }
            StoreReadResult::Events(evs) => {
                evs.into_iter().filter_map(|e| serde_json::to_value(e).ok()).collect()
            }
            StoreReadResult::TableRow(opt) => opt.into_iter().map(row_data_to_json).collect(),
            StoreReadResult::TableRows(rs) => rs.into_iter().map(row_data_to_json).collect(),
            StoreReadResult::HeadSeq(_)
            | StoreReadResult::AfterCursor(_)
            | StoreReadResult::SyncMeta(_)
            | StoreReadResult::Snapshot(_) => continue,
        };
        out.insert(name.clone(), rows);
    }
    out
}

fn alloc_stage_id(used: &mut BTreeSet<String>, raw: &str, fallback: &str) -> String {
    let base = sanitize_node_id(raw, fallback);
    if used.insert(base.clone()) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let suffix = format!("-{n}");
        let keep = crate::view_compiler::MAX_NODE_ID_LEN.saturating_sub(suffix.len());
        let cand = format!("{}{suffix}", &base[..base.len().min(keep)]);
        if used.insert(cand.clone()) {
            return cand;
        }
        n += 1;
    }
}

fn build_region_skeleton_nodes(
    regions: &[UiConstructRegion],
    used: &mut BTreeSet<String>,
) -> Vec<UiNode> {
    if regions.is_empty() {
        let sid = alloc_stage_id(used, "stage-skeleton", "stage-skeleton");
        let mut sk = UiNode::new(sid, "imp-skeleton");
        sk.skeleton = Some(true);
        sk.props.insert("variant".to_string(), json!("rect"));
        sk.props.insert("lines".to_string(), json!(3));
        return vec![sk];
    }
    regions
        .iter()
        .enumerate()
        .map(|(idx, region)| {
            let sec_id = alloc_stage_id(
                used,
                &format!("stage-region-{}", region.id),
                &format!("stage-region-{idx}"),
            );
            let sk_id = alloc_stage_id(
                used,
                &format!("stage-skel-{}", region.id),
                &format!("stage-skel-{idx}"),
            );
            let (variant, lines, default_label) = match region.kind {
                UiConstructRegionKind::Kpi => ("rect", 1, "Metric"),
                UiConstructRegionKind::List => ("text", 3, "List"),
                UiConstructRegionKind::Table => ("text", 4, "Table"),
                UiConstructRegionKind::Board => ("rect", 3, "Board"),
                UiConstructRegionKind::Chart => ("rect", 2, "Chart"),
                UiConstructRegionKind::Detail => ("text", 3, "Detail"),
            };
            let mut sk = UiNode::new(sk_id, "imp-skeleton");
            sk.skeleton = Some(true);
            sk.props.insert("variant".to_string(), json!(variant));
            sk.props.insert("lines".to_string(), json!(lines));

            let label = region
                .label
                .as_deref()
                .map(|s| sanitize_inline_text(s, MAX_TITLE_LEN))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_label.to_string());
            let mut sec = UiNode::new(sec_id, "imp-section");
            sec.skeleton = Some(true);
            sec.props.insert("title".to_string(), json!(label));
            sec.props.insert("open".to_string(), json!(true));
            sec.children = Some(vec![sk]);
            sec
        })
        .collect()
}

fn build_controls_toolbar_node(
    controls: &[UiConstructControl],
    used: &mut BTreeSet<String>,
) -> Option<UiNode> {
    if controls.is_empty() {
        return None;
    }
    let tid = alloc_stage_id(used, "stage-controls", "stage-controls");
    let buttons: Vec<UiNode> = controls
        .iter()
        .enumerate()
        .map(|(idx, ctrl)| {
            let bid = alloc_stage_id(
                used,
                &format!("stage-ctrl-{}", ctrl.id),
                &format!("stage-ctrl-{idx}"),
            );
            let label = {
                let cleaned = sanitize_inline_text(&ctrl.label, MAX_TITLE_LEN);
                if cleaned.is_empty() { format!("Action {}", idx + 1) } else { cleaned }
            };
            let mut btn = UiNode::new(bid, "imp-button");
            btn.props.insert("label".to_string(), json!(label));
            btn.props.insert("aria-label".to_string(), json!(label));
            btn.props.insert("door".to_string(), json!(door_class_to_ts(ctrl.door)));
            btn.props.insert(
                "variant".to_string(),
                json!(match ctrl.door {
                    DoorClass::OneWay => "danger",
                    DoorClass::TwoWay => "secondary",
                    DoorClass::Read => "ghost",
                }),
            );
            btn.props.insert("disabled".to_string(), json!(true));
            btn
        })
        .collect();
    let mut toolbar = UiNode::new(tid, "imp-toolbar");
    toolbar.props.insert("gap".to_string(), json!("xs"));
    toolbar.props.insert("label".to_string(), json!("Controls"));
    toolbar.children = Some(buttons);
    Some(toolbar)
}

struct StageCompileInput<'a> {
    store: &'a Store,
    session_id: &'a str,
    stage: UiConstructStage,
    title: &'a str,
    status_text: &'a str,
    regions: &'a [UiConstructRegion],
    controls: &'a [UiConstructControl],
    live_verified: Option<&'a VerifiedViewSpec>,
    prev_doc: Option<&'a UiDocument>,
}

fn compile_stage_document_and_patches(
    inp: StageCompileInput<'_>,
) -> Result<(UiDocument, Vec<UiPatch>), String> {
    let StageCompileInput {
        store,
        session_id,
        stage,
        title,
        status_text,
        regions,
        controls,
        live_verified,
        prev_doc,
    } = inp;
    let doc_id = sanitize_doc_id(session_id, "ui-build");
    let effective_prev = match stage {
        UiConstructStage::Shell => None,
        _ => prev_doc,
    };

    if stage == UiConstructStage::Live {
        let verified = live_verified
            .ok_or_else(|| "stage='live' requires a verified `view_spec`".to_string())?;
        let opts = ViewCompileOptions {
            source_snapshots: snapshot_store_sources(store, verified),
            rpc_payloads: BTreeMap::new(),
            param_overrides: BTreeMap::new(),
            doc_id_override: Some(doc_id),
            root_id_override: Some("root".to_string()),
        };
        let doc = compile_view_spec_with_options(verified, MountMode::Widget, &opts)
            .map_err(|e| format!("view_spec compilation failed: {e}"))?;
        let patches = transition_document_patches(effective_prev, &doc);
        return Ok((doc, patches));
    }

    let mut used = BTreeSet::from(["root".to_string()]);
    let mut root = UiNode::new("root", "imp-stack");
    root.props.insert("direction".to_string(), json!("column"));
    root.props.insert("gap".to_string(), json!("sm"));

    if stage == UiConstructStage::Error {
        let safe_msg = {
            let s = sanitize_inline_text(status_text, MAX_STATUS_LEN);
            if s.is_empty() { "Unable to build requested view".to_string() } else { s }
        };
        let err_id = alloc_stage_id(&mut used, "stage-error", "stage-error");
        let mut card = UiNode::new(err_id, "imp-state-card");
        card.props.insert("kind".to_string(), json!("error"));
        card.props.insert("title".to_string(), json!(title));
        card.props.insert("description".to_string(), json!(safe_msg));
        root.children = Some(vec![card]);

        let doc = UiDocument {
            schema_version: UI_DOCUMENT_SCHEMA_VERSION,
            id: doc_id,
            title: Some(title.to_string()),
            capabilities: None,
            queries: BTreeMap::new(),
            form: BTreeMap::new(),
            params: BTreeMap::new(),
            commands: Vec::new(),
            root: UiRoot::Node(Box::new(root)),
            nodes: Vec::new(),
        };
        validate_ui_document(&doc, MountMode::Widget)
            .map_err(|e| format!("error stage compilation failed: {e}"))?;
        let mut patches = transition_document_patches(effective_prev, &doc);
        if matches!(patches.last(), Some(UiPatch::DocCommit)) {
            patches.pop();
        }
        patches.push(UiPatch::DocError {
            code: "E_CONSTRUCT_ERROR".to_string(),
            message: safe_msg,
            node_id: None,
        });
        return Ok((doc, patches));
    }

    root.skeleton = Some(true);
    let status_id = alloc_stage_id(&mut used, "stage-status", "stage-status");
    let mut callout = UiNode::new(status_id, "imp-callout");
    callout.skeleton = Some(true);
    callout.props.insert("tone".to_string(), json!("info"));
    callout.props.insert("title".to_string(), json!(title));
    callout.props.insert("text".to_string(), json!(status_text));
    callout.props.insert("stage".to_string(), json!(stage.as_str()));

    let mut children = vec![callout];
    match stage {
        UiConstructStage::Shell => {}
        UiConstructStage::Skeleton => {
            children.extend(build_region_skeleton_nodes(regions, &mut used));
        }
        UiConstructStage::Controls => {
            if let Some(tb) = build_controls_toolbar_node(controls, &mut used) {
                children.push(tb);
            }
            if !regions.is_empty() {
                children.extend(build_region_skeleton_nodes(regions, &mut used));
            }
        }
        UiConstructStage::Live | UiConstructStage::Error => unreachable!(),
    }
    root.children = Some(children);

    let doc = UiDocument {
        schema_version: UI_DOCUMENT_SCHEMA_VERSION,
        id: doc_id,
        title: Some(title.to_string()),
        capabilities: None,
        queries: BTreeMap::new(),
        form: BTreeMap::new(),
        params: BTreeMap::new(),
        commands: Vec::new(),
        root: UiRoot::Node(Box::new(root)),
        nodes: Vec::new(),
    };
    validate_ui_document(&doc, MountMode::Widget)
        .map_err(|e| format!("{} stage compilation failed: {e}", stage.as_str()))?;
    let patches = transition_document_patches(effective_prev, &doc);
    Ok((doc, patches))
}

/// Resolves the user UI asset root (`<config_dir>/ui`) alongside `config_path`.
/// Returns `None` when `config_path` is `None` so hermetic/in-memory tests never touch `$HOME`.
pub fn ui_assets_dir_for_config(config_path: Option<&Path>) -> Option<PathBuf> {
    let parent = config_path?.parent()?;
    if parent.as_os_str().is_empty() {
        Some(PathBuf::from("ui"))
    } else {
        Some(parent.join("ui"))
    }
}

fn sanitize_widget_file_stem(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_valid_plugin_ident(trimmed) {
        return Some(trimmed.to_string());
    }
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let collapsed = cleaned.trim_matches('-');
    if !collapsed.is_empty() && collapsed.len() <= 96 && is_valid_plugin_ident(collapsed) {
        Some(collapsed.to_string())
    } else {
        None
    }
}

static LIVE_SAVE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn persist_live_view_spec_to_disk(
    ui_dir: &Path,
    session_id: &str,
    view_spec: &Value,
    now_ms: i64,
) -> Result<(String, PathBuf), String> {
    let raw_id = view_spec
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(session_id);
    let stem = sanitize_widget_file_stem(raw_id)
        .or_else(|| sanitize_widget_file_stem(session_id))
        .ok_or_else(|| format!("unable to derive safe widget filename from '{raw_id}'"))?;
    std::fs::create_dir_all(ui_dir).map_err(|e| {
        format!("failed to create UI directory '{}': {e}", ui_dir.display())
    })?;
    let canonical_ui_dir = ui_dir.canonicalize().map_err(|e| {
        format!("failed to resolve UI directory '{}': {e}", ui_dir.display())
    })?;
    let widgets_dir = canonical_ui_dir.join("widgets");
    match std::fs::symlink_metadata(&widgets_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "refusing to write into symlinked widgets directory '{}'",
                widgets_dir.display()
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(format!(
                "UI widgets path '{}' is not a directory",
                widgets_dir.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Err(ce) = std::fs::create_dir(&widgets_dir) {
                if ce.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(format!(
                        "failed to create UI widgets directory '{}': {ce}",
                        widgets_dir.display()
                    ));
                }
            }
        }
        Err(e) => {
            return Err(format!(
                "failed to inspect UI widgets directory '{}': {e}",
                widgets_dir.display()
            ));
        }
    }
    let confined_widgets_dir = canonical_root_check(&widgets_dir, &canonical_ui_dir)?;
    let dest = confined_widgets_dir.join(format!("{stem}.view.json"));
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to overwrite symlinked widget file '{}'",
                dest.display()
            ));
        }
    }
    let seq = LIVE_SAVE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = confined_widgets_dir.join(format!(
        ".{stem}.{}.{now_ms}.{seq}.tmp",
        std::process::id()
    ));
    let encoded = serde_json::to_string_pretty(view_spec)
        .map_err(|e| format!("failed to format view_spec JSON: {e}"))?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("failed to create temp file '{}': {e}", tmp.display()))?;
    if let Err(e) = f.write_all(format!("{encoded}\n").as_bytes()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write '{}': {e}", tmp.display()));
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, &dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to persist '{}': {e}", dest.display()));
    }
    let confined = canonical_root_check(&dest, &canonical_ui_dir)?;
    Ok((stem, confined))
}

/// Durable `ViewClass` + `ViewRevision` + placed `ViewInstance` summary attached to a `stage = "live"`
/// `ui_construct` session when `plugins/views` graduates the verified `ViewSpec`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct UiConstructGraduation {
    pub class_id: String,
    pub slug: String,
    pub class_version: u32,
    pub lkg_version: u32,
    pub staged_for_approval: bool,
    pub instance_id: String,
    pub surface: String,
    pub workbench_id: String,
    pub ring: String,
    pub tainted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mirror_path: Option<String>,
}

/// Input forwarded to an optional decoupled `plugins/views` graduator on `stage = "live"`.
#[derive(Debug, Clone)]
pub struct UiConstructGraduateInput {
    pub session_id: String,
    pub slug: String,
    pub title: String,
    pub status_text: String,
    pub target: UiConstructTarget,
    pub view_spec: Value,
    pub tainted: bool,
    pub previous_class_id: Option<String>,
    pub previous_instance_id: Option<String>,
}

/// Derives a canonical `ViewClass` slug (`^[a-z][a-z0-9_-]{0,47}$`) from `view_spec.id` or `session_id`.
pub fn derive_construct_view_slug(view_spec: &Value, session_id: &str) -> String {
    const MAX_LEN: usize = 48;
    fn normalize(raw: &str) -> Option<String> {
        let mut out = String::new();
        let mut prev_sep = false;
        for ch in raw.trim().chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                prev_sep = false;
            } else if matches!(ch, '-' | '_') {
                if !out.is_empty() && !prev_sep {
                    out.push(ch);
                    prev_sep = true;
                }
            } else if !out.is_empty() && !prev_sep {
                out.push('-');
                prev_sep = true;
            }
            if out.len() >= MAX_LEN {
                break;
            }
        }
        let trimmed = out.trim_matches(|c| c == '-' || c == '_');
        if trimmed.is_empty() {
            return None;
        }
        let slug = if trimmed.as_bytes()[0].is_ascii_lowercase() {
            trimmed.to_string()
        } else {
            let keep = MAX_LEN.saturating_sub(2);
            format!("s-{}", &trimmed[..trimmed.len().min(keep)])
        };
        (!impromptu_services::blocks::is_proto_segment(&slug)).then_some(slug)
    }
    let raw_id = view_spec.get("id").and_then(Value::as_str).unwrap_or("");
    normalize(raw_id)
        .or_else(|| normalize(session_id))
        .unwrap_or_else(|| "constructed-view".to_string())
}

/// Clamps a verified `imp.view@1` `ViewSpec` JSON object to strict read-only Ring 3b/tainted form
/// (filtering mutating capabilities and stripping non-`read` actions and their atom references).
pub(crate) fn clamp_view_spec_value_read_only(spec: &Value, mark_tainted: bool) -> Value {
    let Some(obj) = spec.as_object() else {
        return spec.clone();
    };
    let mut out = obj.clone();
    if mark_tainted {
        out.insert("tainted".into(), json!(true));
    }
    if let Some(caps) = out.get("capabilities").and_then(Value::as_array) {
        let clamped: Vec<String> = crate::surface_verify::clamp_capabilities(
            &caps
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>(),
            true,
        )
        .into_iter()
        .filter(|c| !c.trim().ends_with(":*"))
        .collect();
        out.insert("capabilities".into(), json!(clamped));
    }
    let mut kept_actions = BTreeSet::new();
    if let Some(actions) = out.get_mut("actions").and_then(Value::as_object_mut) {
        actions.retain(|name, act| {
            let door = act.get("door").and_then(Value::as_str).unwrap_or("");
            let cap = act.get("capability").and_then(Value::as_str).unwrap_or("").trim();
            let keep = door == "read"
                && !cap.ends_with(":*")
                && crate::surface_verify::is_read_only_capability(cap)
                && !crate::surface_verify::is_denied_surface_capability(cap);
            if keep {
                kept_actions.insert(name.clone());
            }
            keep
        });
    }
    if let Some(atoms) = out.get_mut("atoms").and_then(Value::as_array_mut) {
        clamp_atoms_read_only(atoms, &kept_actions);
        if atoms.is_empty() {
            atoms.push(json!({
                "kind": "text",
                "id": "read-only-notice",
                "variant": "muted",
                "template": "Read-only view: mutating actions were removed."
            }));
        }
    }
    Value::Object(out)
}

pub(crate) fn clamp_atoms_read_only(atoms: &mut Vec<Value>, kept_actions: &BTreeSet<String>) {
    atoms.retain_mut(|atom| {
        let Some(aobj) = atom.as_object_mut() else { return true };
        match aobj.get("kind").and_then(Value::as_str) {
            Some("button" | "confirm_gate") => {
                return aobj
                    .get("action_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| kept_actions.contains(id));
            }
            Some("action_bar") => {
                let Some(items) = aobj.get_mut("items").and_then(Value::as_array_mut) else {
                    return false;
                };
                items.retain(|it| {
                    it.get("action_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| kept_actions.contains(id))
                });
                return !items.is_empty();
            }
            Some("section") => {
                let Some(kids) = aobj.get_mut("atoms").and_then(Value::as_array_mut) else {
                    return false;
                };
                clamp_atoms_read_only(kids, kept_actions);
                return !kids.is_empty();
            }
            Some("tabs") => {
                let Some(tabs) = aobj.get_mut("tabs").and_then(Value::as_array_mut) else {
                    return false;
                };
                tabs.retain_mut(|t| {
                    let Some(kids) = t.get_mut("atoms").and_then(Value::as_array_mut) else {
                        return false;
                    };
                    clamp_atoms_read_only(kids, kept_actions);
                    !kids.is_empty()
                });
                if tabs.is_empty() {
                    return false;
                }
                let first = tabs[0].get("id").and_then(Value::as_str).map(str::to_string);
                let ids: BTreeSet<String> = tabs
                    .iter()
                    .filter_map(|t| t.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect();
                if aobj.get("default_tab").and_then(Value::as_str).is_some_and(|d| !ids.contains(d)) {
                    if let Some(f) = first { aobj.insert("default_tab".into(), json!(f)); }
                }
                return true;
            }
            _ => {}
        }
        if let Some(ra) = aobj.get_mut("row_actions").and_then(Value::as_array_mut) {
            ra.retain(|v| v.as_str().is_some_and(|id| kept_actions.contains(id)));
        }
        if aobj.get("move_action").and_then(Value::as_str).is_some_and(|id| !kept_actions.contains(id)) {
            aobj.remove("move_action");
        }
        true
    });
}

/// Captures the graduation input for a `stage = "live"` snapshot (if applicable) without
/// depending on `impromptu_views`.
pub(crate) fn extract_live_graduation_input(
    store: &Store,
    result: &Value,
) -> Option<UiConstructGraduateInput> {
    let snap = result.get("snapshot")?.as_object()?;
    if snap.get("stage").and_then(Value::as_str) != Some("live") {
        return None;
    }
    let session_id = snap.get("session_id")?.as_str()?.to_string();
    let title = snap
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Constructing View")
        .to_string();
    let status_text = snap
        .get("status_text")
        .and_then(Value::as_str)
        .unwrap_or("Live")
        .to_string();
    let target = snap
        .get("target")
        .and_then(|v| serde_json::from_value::<UiConstructTarget>(v.clone()).ok())
        .unwrap_or_default();
    let view_spec = snap.get("view_spec")?.clone();
    let tainted = crate::surface_verify::detect_surface_tainted(&view_spec)
        || result
            .pointer("/snapshot/ui_document/capabilities/tainted")
            .and_then(Value::as_bool)
            == Some(true);
    let slug = derive_construct_view_slug(&view_spec, &session_id);
    let prev = store
        .node_get(&session_id)
        .ok()
        .flatten()
        .filter(|n| n.has_tag(UI_CONSTRUCT_NODE_KIND));
    let previous_class_id = prev
        .as_ref()
        .and_then(|n| n.body.pointer("/graduated_view/class_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let previous_instance_id = prev
        .as_ref()
        .and_then(|n| n.body.pointer("/graduated_view/instance_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(UiConstructGraduateInput {
        session_id,
        slug,
        title,
        status_text,
        target,
        view_spec,
        tainted,
        previous_class_id,
        previous_instance_id,
    })
}

/// Persists `graduated_view` (and synced mirror metadata) back onto the `ui_construction` node and
/// response object without emitting an extra `ui.construct` SSE stage transition.
pub(crate) fn attach_graduation_to_construct_result(
    store: &Store,
    caller: &Caller,
    ui_dir: Option<&Path>,
    result: &mut Value,
    grad: &UiConstructGraduation,
) -> Result<(), String> {
    let grad_val = serde_json::to_value(grad)
        .map_err(|e| format!("failed to serialize graduated_view: {e}"))?;
    let mirror_abs = match (ui_dir, grad.disk_mirror_path.as_deref()) {
        (Some(dir), Some(rel)) if !grad.tainted => dir.canonicalize().ok().and_then(|root| {
            canonical_root_check(&root.join(rel), &root)
                .ok()
                .filter(|p| p.is_file())
                .map(|p| p.display().to_string())
        }),
        _ => None,
    };
    let session_id = result
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing session_id in ui_construct result".to_string())?
        .to_string();
    if let Some(existing) = store
        .node_get(&session_id)
        .map_err(|e| e.to_string())?
        .filter(|n| n.has_tag(UI_CONSTRUCT_NODE_KIND))
    {
        let mut body = existing.body;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("graduated_view".into(), grad_val.clone());
            obj.insert("view_class_id".into(), json!(grad.class_id));
            obj.insert("view_instance_id".into(), json!(grad.instance_id));
            if grad.tainted {
                obj.remove("saved_path");
                obj.remove("saved_widget_kind");
            } else if let Some(ref abs) = mirror_abs {
                obj.insert("saved_path".into(), json!(abs));
                obj.insert("saved_widget_kind".into(), json!(grad.slug));
            }
        }
        let updated = store.node_put(
            caller,
            NodePutReq {
                id: Some(session_id),
                tags: vec![UI_CONSTRUCT_NODE_KIND.into()],
                body: body.clone(),
                expected_version: Some(existing.version),
            },
        )?;
        if let Some(robj) = result.as_object_mut() {
            robj.insert("version".into(), json!(updated.version));
            robj.insert("snapshot".into(), body);
        }
    }
    if let Some(robj) = result.as_object_mut() {
        robj.insert("graduated_view".into(), grad_val);
        robj.insert("view_class_id".into(), json!(grad.class_id));
        robj.insert("view_instance_id".into(), json!(grad.instance_id));
        if grad.tainted {
            robj.remove("saved_path");
            robj.remove("saved_widget_kind");
        } else if let Some(abs) = mirror_abs {
            robj.insert("saved_path".into(), json!(abs));
            robj.insert("saved_widget_kind".into(), json!(grad.slug));
            robj.remove("save_error");
        }
    }
    Ok(())
}

/// Applies one `ui_construct` stage transition to `store`, persisting the durable snapshot node
/// and emitting the real-time `ui.construct` Store event pushed over `/api/events`.
pub fn apply_ui_construct(
    store: &Store,
    caller: &Caller,
    args: UiConstructArgs,
) -> Result<Value, String> {
    apply_ui_construct_with_ui_dir(store, caller, args, None)
}

/// Applies one `ui_construct` stage transition to `store`, and when `stage == Live` with a
/// resolved `ui_dir`, also atomically saves the verified `ViewSpec` to
/// `<ui_dir>/widgets/<id>.view.json` so it is durable on disk and auto-discovered as a local widget.
pub fn apply_ui_construct_with_ui_dir(
    store: &Store,
    caller: &Caller,
    args: UiConstructArgs,
    ui_dir: Option<&Path>,
) -> Result<Value, String> {
    let now = store.now_ms();
    let session_id = match args.session_id.as_deref() {
        Some(raw) if !raw.trim().is_empty() => validate_session_id(raw)?,
        _ => format!("ui-build-{now}"),
    };

    if let Some(ref regions) = args.regions {
        if regions.len() > MAX_REGIONS {
            return Err(format!("regions may contain at most {MAX_REGIONS} items"));
        }
    }
    if let Some(ref controls) = args.controls {
        if controls.len() > MAX_CONTROLS {
            return Err(format!("controls may contain at most {MAX_CONTROLS} items"));
        }
    }

    // Validate Tier-2 declarative ViewSpec strictly via surface_verify before transitioning to live.
    let (live_verified, validated_view_spec) = match (&args.stage, &args.view_spec) {
        (UiConstructStage::Live, None) => {
            return Err("stage='live' requires a declarative `view_spec` object".into());
        }
        (_, Some(spec_val)) => {
            let raw = serde_json::to_string(spec_val)
                .map_err(|e| format!("failed to serialize view_spec: {e}"))?;
            let verified = verify_view_spec_json(&raw, false).map_err(|diags| {
                let summary = diags
                    .iter()
                    .take(4)
                    .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                format!("view_spec verification failed: {summary}")
            })?;
            let encoded = serde_json::to_value(&verified.spec)
                .map_err(|e| format!("failed to encode verified view_spec: {e}"))?;
            (Some(verified), Some(encoded))
        }
        (_, None) => (None, None),
    };

    // Preserve previous fields on incremental transitions for the same session_id.
    let prev = store
        .node_get(&session_id)
        .ok()
        .flatten()
        .filter(|n| n.has_tag(UI_CONSTRUCT_NODE_KIND))
        .map(|n| n.body);
    let prev_obj = prev.as_ref().and_then(Value::as_object);

    let title = sanitize_opt_text(args.title, MAX_TITLE_LEN)
        .or_else(|| {
            prev_obj
                .and_then(|o| o.get("title"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Constructing View".to_string());

    let default_status = match args.stage {
        UiConstructStage::Shell => "Opening blueprint frame…",
        UiConstructStage::Skeleton => "Staging layout regions…",
        UiConstructStage::Controls => "Affixing interactive controls…",
        UiConstructStage::Live => "Live — bound to Store SSE",
        UiConstructStage::Error => "Unable to build requested view",
    };
    let status_text = sanitize_opt_text(args.status_text, MAX_STATUS_LEN)
        .unwrap_or_else(|| default_status.to_string());

    let target = args
        .target
        .or_else(|| {
            prev_obj
                .and_then(|o| o.get("target"))
                .and_then(|v| serde_json::from_value::<UiConstructTarget>(v.clone()).ok())
        })
        .unwrap_or_default();

    let source_message_id = sanitize_opt_text(args.source_message_id, MAX_SESSION_ID_LEN)
        .or_else(|| {
            prev_obj
                .and_then(|o| o.get("source_message_id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });

    let regions: Vec<UiConstructRegion> = match args.regions {
        Some(r) => r,
        None => prev_obj
            .and_then(|o| o.get("regions"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
    };
    let regions_val = serde_json::to_value(&regions).unwrap_or_else(|_| json!([]));

    let controls: Vec<UiConstructControl> = match args.controls {
        Some(c) => c,
        None => prev_obj
            .and_then(|o| o.get("controls"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
    };
    let controls_val = serde_json::to_value(&controls).unwrap_or_else(|_| json!([]));

    let prev_ui_doc: Option<UiDocument> = prev_obj
        .and_then(|o| o.get("ui_document"))
        .and_then(|v| serde_json::from_value(v.clone()).ok());

    let (ui_document, ui_patches) = compile_stage_document_and_patches(StageCompileInput {
        store,
        session_id: &session_id,
        stage: args.stage,
        title: &title,
        status_text: &status_text,
        regions: &regions,
        controls: &controls,
        live_verified: live_verified.as_ref(),
        prev_doc: prev_ui_doc.as_ref(),
    })?;
    let ui_document_val = serde_json::to_value(&ui_document)
        .map_err(|e| format!("failed to encode ui_document: {e}"))?;
    let ui_patches_val = serde_json::to_value(&ui_patches)
        .map_err(|e| format!("failed to encode ui_patches: {e}"))?;

    let view_spec_val = validated_view_spec.or_else(|| {
        prev_obj
            .and_then(|o| o.get("view_spec"))
            .cloned()
    });

    let mut saved_path = prev_obj
        .and_then(|o| o.get("saved_path"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut saved_widget_kind = prev_obj
        .and_then(|o| o.get("saved_widget_kind"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut save_error: Option<String> = None;

    let live_is_tainted = live_verified.as_ref().is_some_and(|v| v.tainted);
    if args.stage == UiConstructStage::Live {
        if live_is_tainted {
            // Ring 3b / tainted specs stay clamped read-only and never write a Ring 3a widget mirror.
            saved_widget_kind = None;
            saved_path = None;
        } else if let (Some(dir), Some(vs)) = (ui_dir, view_spec_val.as_ref()) {
            match persist_live_view_spec_to_disk(dir, &session_id, vs, now) {
                Ok((kind, path)) => {
                    saved_widget_kind = Some(kind);
                    saved_path = Some(path.display().to_string());
                }
                Err(err) => {
                    eprintln!("[ui_construct] failed persisting live view_spec to disk: {err}");
                    saved_widget_kind = None;
                    saved_path = None;
                    save_error = Some(err);
                }
            }
        }
    }

    let mut body = Map::new();
    body.insert("session_id".into(), json!(session_id));
    body.insert("stage".into(), json!(args.stage.as_str()));
    body.insert("title".into(), json!(title));
    body.insert("status_text".into(), json!(status_text));
    body.insert("target".into(), json!(target));
    body.insert("agent".into(), json!(caller.principal));
    body.insert("regions".into(), regions_val);
    body.insert("controls".into(), controls_val);
    body.insert("ui_document".into(), ui_document_val.clone());
    body.insert("ui_patches".into(), ui_patches_val.clone());
    body.insert("updated_at".into(), json!(now));
    if let Some(src) = source_message_id {
        body.insert("source_message_id".into(), json!(src));
    }
    if let Some(vs) = view_spec_val {
        body.insert("view_spec".into(), vs);
    }
    let prev_grad = prev_obj
        .and_then(|o| o.get("graduated_view"))
        .cloned();
    if let Some(ref sp) = saved_path {
        body.insert("saved_path".into(), json!(sp));
    }
    if let Some(ref wk) = saved_widget_kind {
        body.insert("saved_widget_kind".into(), json!(wk));
    }
    if let Some(gv) = prev_grad {
        if let Some(cid) = gv.get("class_id").and_then(Value::as_str) {
            body.insert("view_class_id".into(), json!(cid));
        }
        if let Some(iid) = gv.get("instance_id").and_then(Value::as_str) {
            body.insert("view_instance_id".into(), json!(iid));
        }
        body.insert("graduated_view".into(), gv);
    }
    let payload = Value::Object(body);

    let node = store.node_put(
        caller,
        NodePutReq {
            id: Some(session_id.clone()),
            tags: vec![UI_CONSTRUCT_NODE_KIND.into()],
            body: payload.clone(),
            expected_version: None,
        },
    )?;
    let event_target = format!("node:{session_id}");
    let event = store.emit_event(
        caller,
        UI_CONSTRUCT_EVENT_KIND,
        &event_target,
        Some(payload.clone()),
    )?;

    let mut resp = Map::new();
    resp.insert("ok".into(), json!(true));
    resp.insert("session_id".into(), json!(node.id));
    resp.insert("stage".into(), json!(args.stage.as_str()));
    resp.insert("version".into(), json!(node.version));
    resp.insert("event_seq".into(), json!(event.seq));
    resp.insert("ui_document".into(), ui_document_val);
    resp.insert("ui_patches".into(), ui_patches_val);
    resp.insert("snapshot".into(), payload);
    if let Some(sp) = saved_path {
        resp.insert("saved_path".into(), json!(sp));
    }
    if let Some(wk) = saved_widget_kind {
        resp.insert("saved_widget_kind".into(), json!(wk));
    }
    if let Some(err) = save_error {
        resp.insert("save_error".into(), json!(err));
    }
    Ok(Value::Object(resp))
}

/// JSON Schema describing the `ui_construct` tool parameters for LLM tool calling.
pub fn ui_construct_tool_spec() -> Value {
    json!({
        "name": UI_CONSTRUCT_TOOL_NAME,
        "description": "Open and animate a live UI construction pane in connected Impromptu browsers via server->UI SSE (`ui_construct`). Call `stage='shell'` FIRST when a user asks to build or show a custom feed, dashboard, board, table, or view; progress through `skeleton` -> `controls` -> `live` (with a verified declarative Tier-2 `view_spec`), or `error` if blocked.",
        "parameters": {
            "type": "object",
            "required": ["stage"],
            "additionalProperties": false,
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Stable session ID returned by the initial `shell` call; reuse on subsequent stages (`skeleton`, `controls`, `live`, `error`) to update the same pane."
                },
                "stage": {
                    "type": "string",
                    "enum": ["shell", "skeleton", "controls", "live", "error"],
                    "description": "Construction stage: `shell` opens the blueprint pane immediately; `skeleton` stages region placeholders; `controls` affixes toolbar actions; `live` mounts the verified Tier-2 `view_spec`; `error` exits shimmer with a clear blocker explanation."
                },
                "title": {
                    "type": "string",
                    "description": "Short pane/view title (e.g. 'Team Chat Mentions' or 'Active Tasks Board')."
                },
                "status_text": {
                    "type": "string",
                    "description": "Live step caption shown in the blueprint header (or blocker message on `stage='error'`)."
                },
                "regions": {
                    "type": "array",
                    "description": "Structural layout regions to animate as shimmer skeletons during `stage='skeleton'`.",
                    "items": {
                        "type": "object",
                        "required": ["id", "kind"],
                        "additionalProperties": false,
                        "properties": {
                            "id": { "type": "string" },
                            "kind": { "type": "string", "enum": ["kpi", "list", "table", "board", "chart", "detail"] },
                            "label": { "type": "string" }
                        }
                    }
                },
                "controls": {
                    "type": "array",
                    "description": "Toolbar buttons/filters to affix during `stage='controls'` with door-class feedback rings.",
                    "items": {
                        "type": "object",
                        "required": ["id", "label"],
                        "additionalProperties": false,
                        "properties": {
                            "id": { "type": "string" },
                            "label": { "type": "string" },
                            "door": { "type": "string", "enum": ["read", "two_way", "one_way"] }
                        }
                    }
                },
                "view_spec": {
                    "type": "object",
                    "description": "Declarative Tier-2 ViewSpec JSON object (required when `stage='live'`; verified server-side via surface_verify before mounting)."
                },
                "source_message_id": {
                    "type": "string",
                    "description": "Optional originating omni/channel message node ID."
                },
                "target": {
                    "type": "string",
                    "enum": ["split", "tab"],
                    "description": "Open in a split pane alongside current work (`split`, default) or a workbench tab (`tab`)."
                }
            }
        }
    })
}

/// HTTP handler for `POST /api/ui/construct` (with `DeviceScope::Owner` / `MultiUser` caller
/// scoping and decoupled `plugins/views` auto-graduation on `stage = "live"`).
pub(crate) async fn handle_post_ui_construct(
    axum::extract::State(s): axum::extract::State<crate::server::AppState>,
    headers: axum::http::HeaderMap,
    auth: Option<axum::Extension<crate::auth::AuthContext>>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    b: axum::body::Bytes,
) -> Result<axum::response::Response, crate::server::ApiErr> {
    use axum::http::StatusCode;
    use crate::server::ApiErr;
    let caller = crate::views_rpc::resolve_ui_construct_caller(
        s.cfg.config_path.as_deref(),
        &headers,
        auth.as_ref().map(|e| &e.0),
    )?;
    let untrusted = crate::auth::is_http_untrusted(&headers);
    let mut val: Value = crate::server::parse_req_json(&b, "ui_construct")?;
    let sid = crate::multistore::extract_and_strip_store_id(&q, &mut val)?;
    let req: UiConstructArgs = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid ui_construct JSON: {e}")))?;
    let is_live = req.stage == UiConstructStage::Live;
    let target = crate::multistore::resolve_target_store(&s, sid.as_deref())?;
    let views_cfg = if is_live {
        crate::views_rpc::load_views_config(&s, &target).await.ok().flatten()
    } else {
        None
    };
    let views_ui_dir = views_cfg.as_ref().and_then(|c| c.ui_dir.clone());
    let cfg = s.cfg.clone();
    let caller_for_apply = caller.clone();
    let store_for_apply = target.store.clone();
    let (mut out, ui_dir) = crate::server::blocking(move || {
        if is_live || untrusted {
            crate::api::require_ui_roster_admin(&cfg, &store_for_apply, untrusted, &caller_for_apply)?;
        }
        let ui_dir = views_ui_dir.or_else(|| ui_assets_dir_for_config(cfg.config_path.as_deref()));
        let out = apply_ui_construct_with_ui_dir(
            &store_for_apply,
            &caller_for_apply,
            req,
            ui_dir.as_deref(),
        )
        .map_err(|e| ApiErr(StatusCode::BAD_REQUEST, e))?;
        Ok::<_, ApiErr>((out, ui_dir))
    })
    .await?;
    if is_live {
        if let Some(vcfg) = views_cfg {
            crate::views_rpc::maybe_graduate_http_ui_construct(
                &s,
                &target,
                &vcfg,
                &caller,
                ui_dir.as_deref(),
                &mut out,
            )
            .await;
        }
        s.read_cache.invalidate_catalog();
    } else {
        s.read_cache.invalidate_state();
    }
    Ok(crate::server::json_ok(StatusCode::OK, out))
}

/// Registers the `ui_construct` tool on an agent `Context`, backed by the shared Store.
pub fn register_ui_construct_tool(ctx: &mut Context, store: Arc<Store>) {
    register_ui_construct_tool_with_ui_dir(ctx, store, None);
}

/// Registers the `ui_construct` tool on an agent `Context`, also saving verified `stage='live'`
/// `ViewSpec` documents under `<ui_dir>/widgets/<id>.view.json` when `ui_dir` is provided.
pub fn register_ui_construct_tool_with_ui_dir(
    ctx: &mut Context,
    store: Arc<Store>,
    ui_dir: Option<PathBuf>,
) {
    let cur_tr = ctx.trusted();
    let default_actor = cur_tr
        .get("agent_id")
        .and_then(Value::as_str)
        .or_else(|| cur_tr.get("actor").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("agent")
        .to_string();
    let cfg_path = cur_tr
        .get("config_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            ui_dir
                .as_deref()
                .and_then(Path::parent)
                .map(|p| p.join("config.toml"))
                .filter(|p| p.is_file())
        });
    ctx.tool(
        Func::tool(ui_construct_tool_spec(), move |input| {
            let store = store.clone();
            let actor = default_actor.clone();
            let ui_dir = ui_dir.clone();
            let cfg_path = cfg_path.clone();
            async move {
                let args: UiConstructArgs = input
                    .parse()
                    .map_err(|e| format!("Invalid arguments for '{UI_CONSTRUCT_TOOL_NAME}': {e}"))?;
                let is_live = args.stage == UiConstructStage::Live;
                let caller = Caller::new(actor);
                let mut out =
                    apply_ui_construct_with_ui_dir(&store, &caller, args, ui_dir.as_deref())?;
                if is_live {
                    crate::views_rpc::maybe_graduate_tool_ui_construct(
                        store,
                        caller,
                        cfg_path,
                        ui_dir,
                        &mut out,
                    )
                    .await;
                }
                Ok(Output::text(out.to_string()))
            }
        })
        .with_door(DoorClass::TwoWay),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_tmp_store() -> Store {
        impromptu_store::in_memory_store()
    }

    #[test]
    fn four_stage_lifecycle_persists_node_and_emits_events() {
        let store = open_tmp_store();
        let caller = Caller::new("lead");

        let s1 = apply_ui_construct(
            &store,
            &caller,
            UiConstructArgs {
                session_id: None,
                stage: UiConstructStage::Shell,
                title: Some("Team Chat Mentions".into()),
                status_text: Some("Opening blueprint frame".into()),
                regions: None,
                controls: None,
                view_spec: None,
                source_message_id: Some("node-msg-1".into()),
                target: Some(UiConstructTarget::Split),
            },
        )
        .unwrap();
        let sid = s1["session_id"].as_str().unwrap().to_string();
        assert_eq!(s1["stage"], "shell");

        let s2 = apply_ui_construct(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some(sid.clone()),
                stage: UiConstructStage::Skeleton,
                title: None,
                status_text: Some("Staging KPI and feed regions".into()),
                regions: Some(vec![
                    UiConstructRegion {
                        id: "r-kpi".into(),
                        kind: UiConstructRegionKind::Kpi,
                        label: Some("Unread".into()),
                    },
                    UiConstructRegion {
                        id: "r-feed".into(),
                        kind: UiConstructRegionKind::List,
                        label: Some("Mentions".into()),
                    },
                ]),
                controls: None,
                view_spec: None,
                source_message_id: None,
                target: None,
            },
        )
        .unwrap();
        assert_eq!(s2["snapshot"]["title"], "Team Chat Mentions");
        assert_eq!(s2["snapshot"]["regions"].as_array().unwrap().len(), 2);

        let s3 = apply_ui_construct(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some(sid.clone()),
                stage: UiConstructStage::Controls,
                title: None,
                status_text: Some("Affixing toolbar controls".into()),
                regions: None,
                controls: Some(vec![
                    UiConstructControl {
                        id: "c-inspect".into(),
                        label: "Inspect".into(),
                        door: DoorClass::Read,
                    },
                    UiConstructControl {
                        id: "c-refresh".into(),
                        label: "Refresh".into(),
                        door: DoorClass::TwoWay,
                    },
                    UiConstructControl {
                        id: "c-clear".into(),
                        label: "Clear All".into(),
                        door: DoorClass::OneWay,
                    },
                ]),
                view_spec: None,
                source_message_id: None,
                target: None,
            },
        )
        .unwrap();
        assert_eq!(s3["snapshot"]["controls"].as_array().unwrap().len(), 3);
        assert_eq!(s3["snapshot"]["controls"][0]["door"], "read");
        assert_eq!(s3["snapshot"]["controls"][1]["door"], "two_way");
        assert_eq!(s3["snapshot"]["controls"][2]["door"], "one_way");
        let default_ctrl: UiConstructControl =
            serde_json::from_value(json!({ "id": "c-def", "label": "Default" })).unwrap();
        assert_eq!(default_ctrl.door, DoorClass::TwoWay);
        for bad_door in ["two-way", "one-way", "invalid"] {
            assert!(
                serde_json::from_value::<UiConstructControl>(
                    json!({ "id": "c-bad", "label": "Bad", "door": bad_door })
                )
                .is_err(),
                "UiConstructControl must reject non-canonical door '{bad_door}'"
            );
        }

        // Live without view_spec must fail loudly.
        let bad_live = apply_ui_construct(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some(sid.clone()),
                stage: UiConstructStage::Live,
                title: None,
                status_text: None,
                regions: None,
                controls: None,
                view_spec: None,
                source_message_id: None,
                target: None,
            },
        );
        assert!(bad_live.is_err());

        // Live with valid Tier-2 ViewSpec succeeds and persists verified spec.
        let s4 = apply_ui_construct(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some(sid.clone()),
                stage: UiConstructStage::Live,
                title: None,
                status_text: Some("Live — bound to Store SSE".into()),
                regions: None,
                controls: None,
                view_spec: Some(json!({
                    "v": 1,
                    "id": "team-mentions-view",
                    "title": "Team Chat Mentions",
                    "layout": "stack",
                    "sources": {
                        "items": {
                            "read": { "Nodes": { "tags": ["message"], "limit": 20 } }
                        }
                    },
                    "capabilities": ["store.read:nodes"],
                    "atoms": [
                        {
                            "kind": "metric_chip",
                            "id": "count",
                            "label": "Mentions",
                            "source": "items",
                            "agg": "count",
                            "unit": "msgs",
                            "explain": "Messages in Store",
                            "tone": "accent",
                            "empty_label": "0 msgs"
                        },
                        {
                            "kind": "list",
                            "id": "feed",
                            "source": "items",
                            "row_key": "$row.id",
                            "primary": "$row.body.text",
                            "secondary": "$row.owner",
                            "badge": "$row.kind",
                            "empty_label": "No mentions yet"
                        }
                    ]
                })),
                source_message_id: None,
                target: None,
            },
        )
        .unwrap();
        assert_eq!(s4["stage"], "live");

        let node = store.node_get(&sid).unwrap().expect("persisted node");
        assert!(node.has_tag(UI_CONSTRUCT_NODE_KIND));
        assert_eq!(node.body["stage"], "live");
        assert!(node.body["view_spec"].is_object());

        let evs = store.events_since(0, Some(20)).unwrap();
        let ui_evs: Vec<_> = evs
            .iter()
            .filter(|e| e.kind == UI_CONSTRUCT_EVENT_KIND)
            .collect();
        assert_eq!(ui_evs.len(), 4);
        assert!(s4.get("saved_path").is_none());
    }

    #[test]
    fn live_stage_persists_verified_view_spec_to_ui_widgets_dir() {
        let store = open_tmp_store();
        let caller = Caller::new("agent:builder");
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        let ui_dir = ui_assets_dir_for_config(Some(&cfg)).unwrap();

        let s1 = apply_ui_construct_with_ui_dir(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some("sess-save-1".into()),
                stage: UiConstructStage::Shell,
                title: Some("Team Mentions".into()),
                status_text: Some("Opening...".into()),
                regions: None,
                controls: None,
                view_spec: None,
                source_message_id: None,
                target: None,
            },
            Some(&ui_dir),
        )
        .unwrap();
        assert!(s1.get("saved_path").is_none());
        assert!(!ui_dir.join("widgets").exists(), "widgets dir should be created lazily on live save");

        let s2 = apply_ui_construct_with_ui_dir(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some("sess-save-1".into()),
                stage: UiConstructStage::Live,
                title: None,
                status_text: Some("Live".into()),
                regions: None,
                controls: None,
                view_spec: Some(json!({
                    "v": 1,
                    "id": "team-mentions-live",
                    "title": "Team Mentions",
                    "layout": "stack",
                    "sources": {
                        "msgs": { "read": { "Nodes": { "tags": ["message"], "limit": 20 } } }
                    },
                    "capabilities": ["store.read:nodes"],
                    "atoms": [
                        {
                            "kind": "list",
                            "id": "feed",
                            "source": "msgs",
                            "row_key": "$row.id",
                            "primary": "$row.body.text",
                            "empty_label": "No mentions"
                        }
                    ]
                })),
                source_message_id: None,
                target: None,
            },
            Some(&ui_dir),
        )
        .unwrap();

        assert_eq!(s2["saved_widget_kind"], "team-mentions-live");
        let saved_path = PathBuf::from(s2["saved_path"].as_str().expect("saved_path"));
        assert!(saved_path.is_file(), "expected saved view file at {}", saved_path.display());
        assert_eq!(saved_path.file_name().unwrap(), "team-mentions-live.view.json");
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&saved_path).unwrap()).unwrap();
        assert_eq!(parsed["id"], "team-mentions-live");
        assert_eq!(parsed["v"], 1);

        let node = store.node_get("sess-save-1").unwrap().expect("persisted node");
        assert_eq!(node.body["saved_path"], s2["saved_path"]);
        assert_eq!(node.body["saved_widget_kind"], "team-mentions-live");
    }

    #[cfg(unix)]
    #[test]
    fn live_stage_rejects_symlinked_widgets_dir_escaping_ui_dir() {
        let store = open_tmp_store();
        let caller = Caller::new("agent:builder");
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let ui_dir = tmp.path().join("ui");
        std::fs::create_dir_all(&ui_dir).unwrap();
        std::os::unix::fs::symlink(outside.path(), ui_dir.join("widgets")).unwrap();

        let res = apply_ui_construct_with_ui_dir(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some("sess-symlink-escape".into()),
                stage: UiConstructStage::Live,
                title: Some("Escape Attempt".into()),
                status_text: Some("Live".into()),
                regions: None,
                controls: None,
                view_spec: Some(json!({
                    "v": 1,
                    "id": "escaped-view",
                    "title": "Escape Attempt",
                    "layout": "stack",
                    "sources": { "msgs": { "read": { "Nodes": { "tags": ["message"], "limit": 10 } } } },
                    "capabilities": ["store.read:nodes"],
                    "atoms": [{
                        "kind": "list",
                        "id": "feed",
                        "source": "msgs",
                        "row_key": "$row.id",
                        "primary": "$row.body.text",
                        "empty_label": "Empty"
                    }]
                })),
                source_message_id: None,
                target: None,
            },
            Some(&ui_dir),
        )
        .unwrap();

        assert!(res["save_error"].as_str().is_some_and(|e| !e.is_empty()), "expected save_error, got {res}");
        assert!(res.get("saved_path").is_none());
        assert!(res.get("saved_widget_kind").is_none());
        let outside_entries: Vec<_> = std::fs::read_dir(outside.path()).unwrap().collect();
        assert!(outside_entries.is_empty(), "must not write outside ui_dir: {outside_entries:?}");
    }

    #[test]
    fn live_stage_failed_save_clears_stale_saved_path_and_widget_kind() {
        let store = open_tmp_store();
        let caller = Caller::new("agent:builder");
        let tmp = tempfile::tempdir().unwrap();
        let ui_dir = tmp.path().join("ui");
        let spec = json!({
            "v": 1,
            "id": "mentions-stale-test",
            "title": "Team Mentions",
            "layout": "stack",
            "sources": { "msgs": { "read": { "Nodes": { "tags": ["message"], "limit": 10 } } } },
            "capabilities": ["store.read:nodes"],
            "atoms": [{
                "kind": "list",
                "id": "feed",
                "source": "msgs",
                "row_key": "$row.id",
                "primary": "$row.body.text",
                "empty_label": "Empty"
            }]
        });

        let ok_res = apply_ui_construct_with_ui_dir(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some("sess-stale-clear".into()),
                stage: UiConstructStage::Live,
                title: Some("Team Mentions".into()),
                status_text: Some("Saved".into()),
                regions: None,
                controls: None,
                view_spec: Some(spec.clone()),
                source_message_id: None,
                target: None,
            },
            Some(&ui_dir),
        )
        .unwrap();
        assert!(ok_res["saved_path"].as_str().is_some());
        assert_eq!(ok_res["saved_widget_kind"], "mentions-stale-test");

        // Replace ui/widgets directory with a regular file so the next live save fails.
        std::fs::remove_dir_all(ui_dir.join("widgets")).unwrap();
        std::fs::write(ui_dir.join("widgets"), "not-a-dir").unwrap();

        let fail_res = apply_ui_construct_with_ui_dir(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some("sess-stale-clear".into()),
                stage: UiConstructStage::Live,
                title: Some("Team Mentions v2".into()),
                status_text: Some("Updated".into()),
                regions: None,
                controls: None,
                view_spec: Some(spec),
                source_message_id: None,
                target: None,
            },
            Some(&ui_dir),
        )
        .unwrap();

        assert!(
            fail_res["save_error"].as_str().is_some_and(|e| !e.is_empty()),
            "expected save_error on failed disk persist, got {fail_res}"
        );
        assert!(fail_res.get("saved_path").is_none(), "stale saved_path leaked: {fail_res}");
        assert!(
            fail_res.get("saved_widget_kind").is_none(),
            "stale saved_widget_kind leaked: {fail_res}"
        );
        let node = store.node_get("sess-stale-clear").unwrap().expect("persisted node");
        assert!(node.body.get("saved_path").is_none(), "stale saved_path in Store node: {}", node.body);
        assert!(
            node.body.get("saved_widget_kind").is_none(),
            "stale saved_widget_kind in Store node: {}",
            node.body
        );
    }

    #[test]
    fn ui_construct_emits_node_scoped_event_without_waking_handle_subscribers() {
        use impromptu_store::{event_matches_handles, Handle};

        let store = open_tmp_store();
        let caller = Caller::new("lead");
        let mut chat_sub = store
            .subscribe(&[Handle::Agent("chat".into()), Handle::Role("chat".into())])
            .unwrap();
        let mut worker_sub = store
            .subscribe(&[Handle::Agent("worker1".into()), Handle::Role("worker".into())])
            .unwrap();
        let mut all_sub = store.subscribe_all().unwrap();

        let res = apply_ui_construct_with_ui_dir(
            &store,
            &caller,
            UiConstructArgs {
                session_id: Some("ui-build-routing-test".into()),
                stage: UiConstructStage::Shell,
                title: Some("Team Chat Mentions".into()),
                status_text: Some("Opening shell".into()),
                regions: None,
                controls: None,
                view_spec: None,
                source_message_id: None,
                target: Some(UiConstructTarget::Tab),
            },
            None,
        )
        .unwrap();

        let ev_seq = res["event_seq"].as_u64().expect("event_seq");
        let evs = store.events_since(0, None).unwrap();
        let ev = evs
            .iter()
            .find(|e| e.seq == ev_seq && e.kind == UI_CONSTRUCT_EVENT_KIND)
            .expect("emitted ui.construct event");
        assert_eq!(ev.target, "node:ui-build-routing-test");
        assert!(!event_matches_handles(ev, &[Handle::Role("chat".into())]));
        assert!(!event_matches_handles(ev, &[Handle::Role("worker".into())]));
        assert!(
            chat_sub.try_recv().is_none(),
            "ui.construct must not wake handle-scoped chat subscribers"
        );
        assert!(
            worker_sub.try_recv().is_none(),
            "ui.construct must not wake handle-scoped worker subscribers"
        );
        assert!(
            all_sub.try_recv().is_some(),
            "subscribe_all() (UI SSE) must still receive ui.construct events"
        );
    }
}

//! Agent-callable `ui_construct` tool + Store persistence + `ui.construct` SSE event contract.
//!
//! Lets agents open and choreograph a live constructing UI pane in real time across the four
//! Impromptu construction stages (`shell` → `skeleton` → `controls` → `live`, or `error` on a
//! blocker). Each call persists a durable `kind = "ui_construction"` Store node (surviving page
//! reload) and emits a `kind = "ui.construct"` Store event that `ui/src/sse.rs` pushes with
//! zero debounce over `/api/events` as `event: ui_construct`.

use impromptu_host::{ContextToolExt, ContextTurnExt, FuncToolExt};
use crate::surface_verify::verify_view_spec_json;
use impromptu_host::config::canonical_root_check;
use impromptu_host::plugin::is_valid_plugin_ident;
use impromptu_core::{Context, Func, Output};
use impromptu_host::DoorClass;
use impromptu_store::{Caller, NodePutReq, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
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

/// Where the constructing pane should open in the workspace.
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

/// Safety door class displayed on toolbar controls during `stage = "controls"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiConstructDoor {
    #[default]
    TwoWay,
    OneWay,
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
    pub door: UiConstructDoor,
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

fn sanitize_opt_text(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.and_then(|s| {
        let t = s.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.chars().take(max_len).collect())
        }
    })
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
    let validated_view_spec = match (&args.stage, &args.view_spec) {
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
            Some(
                serde_json::to_value(&verified.spec)
                    .map_err(|e| format!("failed to encode verified view_spec: {e}"))?,
            )
        }
        (_, None) => None,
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

    let regions_val = match args.regions {
        Some(r) => serde_json::to_value(r).unwrap_or_else(|_| json!([])),
        None => prev_obj
            .and_then(|o| o.get("regions"))
            .cloned()
            .unwrap_or_else(|| json!([])),
    };

    let controls_val = match args.controls {
        Some(c) => serde_json::to_value(c).unwrap_or_else(|_| json!([])),
        None => prev_obj
            .and_then(|o| o.get("controls"))
            .cloned()
            .unwrap_or_else(|| json!([])),
    };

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

    if args.stage == UiConstructStage::Live {
        if let (Some(dir), Some(vs)) = (ui_dir, view_spec_val.as_ref()) {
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
    body.insert("updated_at".into(), json!(now));
    if let Some(src) = source_message_id {
        body.insert("source_message_id".into(), json!(src));
    }
    if let Some(vs) = view_spec_val {
        body.insert("view_spec".into(), vs);
    }
    if let Some(ref sp) = saved_path {
        body.insert("saved_path".into(), json!(sp));
    }
    if let Some(ref wk) = saved_widget_kind {
        body.insert("saved_widget_kind".into(), json!(wk));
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
                            "door": { "type": "string", "enum": ["two_way", "one_way"] }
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
                    "description": "Open in a split pane alongside current work (`split`, default) or a workspace tab (`tab`)."
                }
            }
        }
    })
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
    ctx.tool(
        Func::tool(ui_construct_tool_spec(), move |input| {
            let store = store.clone();
            let actor = default_actor.clone();
            let ui_dir = ui_dir.clone();
            async move {
                let args: UiConstructArgs = input
                    .parse()
                    .map_err(|e| format!("Invalid arguments for '{UI_CONSTRUCT_TOOL_NAME}': {e}"))?;
                let caller = Caller::new(actor);
                let out = apply_ui_construct_with_ui_dir(&store, &caller, args, ui_dir.as_deref())?;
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
                        id: "c-refresh".into(),
                        label: "Refresh".into(),
                        door: UiConstructDoor::TwoWay,
                    },
                    UiConstructControl {
                        id: "c-clear".into(),
                        label: "Clear All".into(),
                        door: UiConstructDoor::OneWay,
                    },
                ]),
                view_spec: None,
                source_message_id: None,
                target: None,
            },
        )
        .unwrap();
        assert_eq!(s3["snapshot"]["controls"].as_array().unwrap().len(), 2);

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

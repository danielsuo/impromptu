//! Thin HTTP + incremental response-cache adapter for `impromptu_feedback`
//! (`POST/GET /api/feedback`, `POST /api/feedback/{id}/status`), persisting human UI
//! feedback directly into Store (and optional `[ui.feedback].channel` for `plugins/flywheel`
//! triage) with strictly explicit opt-in `[ui.feedback].script` outbound hook delivery.

use crate::blobs::store_blob_bytes_as;
use crate::api_ops::{
    bounded_op_outcome, resolve_client_op_id, run_reserved_op_sync, OpExecOk, ReservedOpCtx,
    ReservedOpResult,
};
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{blocking, json_ok, parse_req_json, ApiErr, AppState};
use crate::services::{db_file_stamp, DbFileStamp};
use crate::settings::load_ui_feedback_config;
use crate::upgrade::run_command_with_stdin;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use impromptu_core::config::{opt_trimmed, resolve_path};
use impromptu_feedback::{
    decode_image_data_url, feedback_node_to_item, is_human_feedback, load_all_feedback_nodes,
    normalize_feedback_context, sanitize_attachment_inputs, set_feedback_status_typed,
    submit_feedback_with_attachments, validate_bounded_text, validate_optional_bounded_text,
    validate_scope_tokens, DecodedImage, FeedbackAttachmentInput, FeedbackCounts, FeedbackStatus,
    FeedbackStatusError, FeedbackStatusReq, NewFeedback, DEFAULT_FEEDBACK_LIST_LIMIT,
    FEEDBACK_NODE_KIND, MAX_BODY_CHARS, MAX_FEEDBACK_IMAGES, MAX_FEEDBACK_LIST_LIMIT,
    MAX_TITLE_CHARS,
};
use impromptu_store::{
    epoch_now_ms, human_caller, CommitOp, Node, Precondition, Store, StoreEventKind,
    EVENT_TAGS_APPLIED,
};
use impromptu_swarm::{
    canonical_channel_for_store, is_valid_plugin_channel_name, EVENT_NODES_MERGED,
    EVENT_TAGS_MERGED,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const FEEDBACK_TMP_DIR_PREFIX: &str = "fb-";
const STALE_FEEDBACK_TMP_MAX_AGE: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedbackHookStatus {
    Disabled,
    Pending,
    Sent,
    Failed,
}

impl FeedbackHookStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Failed => "failed",
        }
    }
}

fn non_empty_path(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    if let Some(s) = raw.to_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(PathBuf::from(trimmed));
    }
    Some(PathBuf::from(raw))
}

fn store_parent_dir(path: &Path) -> Option<&Path> {
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return None;
    }
    let s = path.to_string_lossy();
    if (s.starts_with("file:") && s.contains("mode=memory")) || impromptu_store::is_remote_store_target(&s) || impromptu_store::is_memory_target(&s) {
        return None;
    }
    path.parent().filter(|p| !p.as_os_str().is_empty())
}

fn resolve_feedback_temp_root_from(
    swarm_tmp_root: Option<&OsStr>,
    active_store_path: &Path,
    cfg_store_path: &Path,
) -> PathBuf {
    if let Some(root) = non_empty_path(swarm_tmp_root) {
        return root.join("feedback");
    }
    if let Some(dir) =
        store_parent_dir(active_store_path).or_else(|| store_parent_dir(cfg_store_path))
    {
        return dir.join("feedback_tmp");
    }
    std::env::temp_dir()
}

fn prune_stale_feedback_dirs(base_dir: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(base_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(FEEDBACK_TMP_DIR_PREFIX) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).is_ok_and(|age| age > max_age) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn create_feedback_temp_dir_from(
    active_store_path: &Path,
    cfg_store_path: &Path,
) -> Result<tempfile::TempDir, String> {
    let root = resolve_feedback_temp_root_from(
        std::env::var_os("SWARM_TMP_ROOT").as_deref(),
        active_store_path,
        cfg_store_path,
    );
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("create feedback temp root {}: {e}", root.display()))?;
    prune_stale_feedback_dirs(&root, STALE_FEEDBACK_TMP_MAX_AGE);
    tempfile::Builder::new()
        .prefix(FEEDBACK_TMP_DIR_PREFIX)
        .tempdir_in(&root)
        .map_err(|e| format!("create feedback temp dir in {}: {e}", root.display()))
}

#[derive(Debug, Deserialize)]
pub(crate) struct FeedbackImageReq {
    #[serde(default)]
    pub name: Option<String>,
    pub data_url: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FeedbackReq {
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub images: Vec<FeedbackImageReq>,
    #[serde(default)]
    pub context: Value,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub store_id: Option<String>,
    #[serde(default)]
    pub client_op_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FeedbackStatusHttpReq {
    pub status: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub triage_note: Option<String>,
    #[serde(default)]
    pub resolved_by_task: Option<String>,
    #[serde(default)]
    pub store_id: Option<String>,
}

pub(crate) async fn handle_post_feedback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let req: FeedbackReq = parse_req_json(&body, "feedback")?;
    let client_op_id = resolve_client_op_id(&headers, req.client_op_id.as_deref())?;
    if is_http_untrusted(&headers) && client_op_id.is_some() {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot reserve feedback ops".into(),
        ));
    }
    let op_caller = resolve_http_caller(&headers)?;
    let sid_val = req.store_id.as_deref().map(|s| json!({ "store_id": s }));
    let sid = extract_store_id_param(&q, sid_val.as_ref())?;
    let title = validate_bounded_text("feedback title", &req.title, MAX_TITLE_CHARS)
        .map_err(ApiErr::bad)?;
    let body_trimmed =
        validate_optional_bounded_text("feedback body", Some(&req.body), MAX_BODY_CHARS)
            .map_err(ApiErr::bad)?;
    let scopes = validate_scope_tokens(&req.scopes).map_err(ApiErr::bad)?;
    let context_val =
        normalize_feedback_context(Some(req.context), &scopes).map_err(ApiErr::bad)?;
    if req.images.len() > MAX_FEEDBACK_IMAGES {
        return Err(ApiErr::bad(format!(
            "at most {MAX_FEEDBACK_IMAGES} image attachments are allowed"
        )));
    }

    let mut decoded_images: Vec<DecodedImage> = Vec::with_capacity(req.images.len());
    for (idx, img) in req.images.iter().enumerate() {
        decoded_images.push(
            decode_image_data_url(&img.data_url, img.name.as_deref(), idx).map_err(ApiErr::bad)?,
        );
    }

    let target = resolve_target_store(&state, sid.as_deref())?;
    let srv_cfg = state.cfg.clone();
    let cfg_path = state.cfg.config_path.clone();
    let active_store_path = state.active.borrow().store_path.clone();
    let cfg_store_path = state.cfg.store_path.clone();
    let boot_id = state.boot_id.clone();
    let presence = Arc::clone(&state.presence);

    struct HookDispatchInput {
        script_raw: String,
        args: Vec<String>,
        timeout: Duration,
        title: String,
        body_trimmed: String,
        text: String,
        context_val: Value,
        images: Vec<(String, Vec<u8>)>,
        active_store_path: PathBuf,
        cfg_store_path: PathBuf,
    }

    // Persist feedback to Store + finalize `client_op_id` FIRST inside blocking(...) before
    // spawning any optional external [ui.feedback].script hook so retries never duplicate
    // feedback nodes, wakes, or hook invocations.
    let op_res = blocking(move || {
        let req_hash = client_op_id.as_ref().map(|_| {
            use sha2::{Digest, Sha256};
            let img_hashes: Vec<Value> = decoded_images
                .iter()
                .map(|img| {
                    json!({
                        "filename": &img.filename,
                        "mime_type": &img.mime_type,
                        "sha256": hex::encode(Sha256::digest(&img.bytes)),
                    })
                })
                .collect();
            impromptu_store::sha256_hex_json(&json!({
                "op": "feedback.submit",
                "store_id": &target.store_id,
                "title": &title,
                "body": &body_trimmed,
                "scopes": &scopes,
                "context": &context_val,
                "images": img_hashes,
            }))
        });
        let ctx = ReservedOpCtx {
            store: &target.store,
            store_id: &target.store_id,
            caller: &op_caller,
            boot_id: &boot_id,
            presence: &presence,
            client_op: client_op_id.as_deref().zip(req_hash.as_deref()),
        };
        run_reserved_op_sync(&ctx, || {
        let (channel_opt, script_opt, fb_args, fb_timeout, config_err) =
            match load_ui_feedback_config(cfg_path.as_deref()) {
                Ok((_, fb_cfg)) => {
                    let timeout = Duration::from_secs(
                        fb_cfg.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(1, 300),
                    );
                    (
                        fb_cfg.channel,
                        opt_trimmed(fb_cfg.script.as_deref()),
                        fb_cfg.args,
                        timeout,
                        None,
                    )
                }
                Err(e) => {
                    (None, None, Vec::new(), Duration::from_secs(DEFAULT_TIMEOUT_SECS), Some(e))
                }
            };

        let mut att_inputs: Vec<FeedbackAttachmentInput> = Vec::with_capacity(decoded_images.len());
        let mut hook_images: Vec<(String, Vec<u8>)> = Vec::with_capacity(decoded_images.len());
        for img in decoded_images {
            let (blob, _) = store_blob_bytes_as(
                &target.store,
                &op_caller,
                Some(&img.mime_type),
                Some(&img.filename),
                &img.bytes,
            )?;
            if script_opt.is_some() && config_err.is_none() {
                hook_images.push((img.filename, img.bytes));
            }
            att_inputs.push(FeedbackAttachmentInput {
                blob_id: blob.id,
                filename: Some(blob.filename),
                mime_type: Some(blob.mime_type),
                size_bytes: Some(blob.size_bytes as usize),
            });
        }

        let (hook_configured, hook_status, initial_hook_json, pending_script) =
            if let Some(err_msg) = config_err {
                let full_err = format!("load [ui.feedback]: {err_msg}");
                eprintln!("[ui/feedback] config error: {full_err}");
                (
                    true,
                    FeedbackHookStatus::Failed,
                    json!({
                        "configured": true,
                        "executed": false,
                        "status": FeedbackHookStatus::Failed.as_str(),
                        "error": full_err,
                        "output": Value::Null,
                    }),
                    None,
                )
            } else if let Some(script_raw) = script_opt {
                (
                    true,
                    FeedbackHookStatus::Pending,
                    json!({
                        "configured": true,
                        "executed": false,
                        "status": FeedbackHookStatus::Pending.as_str(),
                        "output": Value::Null,
                    }),
                    Some(script_raw),
                )
            } else {
                (
                    false,
                    FeedbackHookStatus::Disabled,
                    json!({
                        "configured": false,
                        "executed": false,
                        "status": FeedbackHookStatus::Disabled.as_str(),
                        "output": Value::Null,
                    }),
                    None,
                )
            };

        let caller = human_caller();
        let eff_channel = match channel_opt.as_deref() {
            Some(raw_ch) => {
                if is_valid_plugin_channel_name(raw_ch)
                    && target
                        .store
                        .node_get(&format!("channel:{raw_ch}"))
                        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                        .is_none()
                {
                    if let Err(err) = crate::plugins::sync_plugin_channels_to_store(
                        &target.store,
                        cfg_path.as_deref(),
                        &srv_cfg.plugin_roots,
                        &srv_cfg.builtin_plugin_roots,
                    ) {
                        eprintln!("[ui/feedback] sync_plugin_channels_to_store: {err}");
                    }
                }
                let resolved = canonical_channel_for_store(&target.store, Some(raw_ch))
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                Some(resolved)
            }
            None => None,
        };
        let author = eff_channel.as_ref().map(|_| {
            crate::api_reactions::primary_reaction_actor(
                &srv_cfg,
                &headers,
                &caller,
                &caller.principal,
            )
        });
        let attachments =
            sanitize_attachment_inputs(&target.store_id, &att_inputs).map_err(ApiErr::bad)?;
        let item = submit_feedback_with_attachments(
            &target.store,
            &caller,
            &target.store_id,
            NewFeedback {
                title: &title,
                body: &body_trimmed,
                context: context_val,
                attachments,
                scopes: &scopes,
                hook: Some(initial_hook_json),
                channel: eff_channel.as_deref(),
                author: author.as_deref(),
            },
        )
        .map_err(ApiErr::bad)?;

        let node = target
            .store
            .node_get(&item.id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| {
                ApiErr(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "feedback node missing after commit".to_string(),
                )
            })?;

        let hook_dispatch = pending_script.map(|script_raw| HookDispatchInput {
            script_raw,
            args: fb_args,
            timeout: fb_timeout,
            title: item.title.clone(),
            body_trimmed: item.body.clone(),
            text: item.text.clone(),
            context_val: item.context.clone(),
            images: hook_images,
            active_store_path,
            cfg_store_path,
        });
        let attachment_items =
            serde_json::to_value(&item.attachments).unwrap_or_else(|_| json!([]));
        let item_val = serde_json::to_value(&item).map_err(|e| {
            ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("serialize feedback item: {e}"))
        })?;
        let attachment_count = attachment_items.as_array().map_or(0, Vec::len);
        let hook_queued = hook_dispatch.is_some();
        let node_id = node.id.clone();
        let hook_status_str = hook_status.as_str();
        let resp_body = json!({
            "ok": true,
            "id": &node_id,
            "store_id": &target.store_id,
            "node": node,
            "item": item_val,
            "attachments": attachment_count,
            "attachment_items": &attachment_items,
            "persisted": true,
            "hook_configured": hook_configured,
            "hook_queued": hook_queued,
            "hook_executed": false,
            "hook_status": hook_status_str,
        });
        let stored_outcome = bounded_op_outcome(&resp_body, || {
            json!({
                "ok": true,
                "id": &node_id,
                "store_id": &target.store_id,
                "attachments": attachment_count,
                "attachment_items": &attachment_items,
                "persisted": true,
                "hook_configured": hook_configured,
                "hook_queued": hook_queued,
                "hook_executed": false,
                "hook_status": hook_status_str,
                "truncated": true,
            })
        });
        Ok(OpExecOk {
            status: StatusCode::OK,
            body: resp_body,
            stored_outcome,
            seq: target.store.head_seq().ok(),
            extra: hook_dispatch.map(|d| (target.store.clone(), node_id, d)),
        })
        })
    })
    .await?;

    let (resp_status, resp_body, pending_hook) = match op_res {
        ReservedOpResult::Executed { status, body, extra } => (status, body, extra),
        ReservedOpResult::Replayed { status, body } => return Ok(json_ok(status, body)),
    };
    if let Some((hook_store, node_id, dispatch)) = pending_hook {
        tokio::spawn(async move {
            let staged = blocking(move || {
                let script_path = resolve_path(&dispatch.script_raw)
                    .ok_or_else(|| "invalid [ui.feedback].script path".to_string())?;
                let mut argv = vec![script_path.to_string_lossy().to_string()];
                argv.extend(dispatch.args);

                let tmp = create_feedback_temp_dir_from(
                    &dispatch.active_store_path,
                    &dispatch.cfg_store_path,
                )?;
                let mut attachment_paths: Vec<String> = Vec::with_capacity(dispatch.images.len());
                for (idx, (filename, bytes)) in dispatch.images.iter().enumerate() {
                    let mut path = tmp.path().join(filename);
                    if path.exists() {
                        path = tmp.path().join(format!("{:02}-{filename}", idx + 1));
                    }
                    std::fs::write(&path, bytes)
                        .map_err(|e| format!("write feedback attachment: {e}"))?;
                    attachment_paths.push(path.to_string_lossy().to_string());
                }

                let stdin_payload = json!({
                    "title": dispatch.title,
                    "body": dispatch.body_trimmed,
                    "text": dispatch.text,
                    "attachment_paths": attachment_paths,
                    "context": dispatch.context_val,
                });
                let stdin_bytes = serde_json::to_vec(&stdin_payload)
                    .map_err(|e| format!("serialize feedback payload: {e}"))?;
                Ok::<_, ApiErr>((argv, dispatch.timeout, tmp, stdin_bytes))
            })
            .await;

            let next_hook = match staged {
                Err(ApiErr(_, err_msg)) => {
                    eprintln!("[ui/feedback] hook staging error (node={node_id}): {err_msg}");
                    json!({
                        "configured": true,
                        "executed": false,
                        "status": FeedbackHookStatus::Failed.as_str(),
                        "error": err_msg,
                        "output": Value::Null,
                        "finished_ms": epoch_now_ms(),
                    })
                }
                Ok((argv, timeout, tmp, stdin_bytes)) => {
                    let run_res =
                        run_command_with_stdin(&argv, Some(&stdin_bytes), timeout, None).await;
                    drop(tmp);

                    let finished_ms = epoch_now_ms();
                    match run_res {
                        Ok((0, stdout, _)) => {
                            let output = serde_json::from_str::<Value>(stdout.trim())
                                .unwrap_or_else(|_| json!(stdout.trim()));
                            json!({
                                "configured": true,
                                "executed": true,
                                "status": FeedbackHookStatus::Sent.as_str(),
                                "output": output,
                                "finished_ms": finished_ms,
                            })
                        }
                        Ok((code, stdout, stderr)) => {
                            let detail = if !stderr.trim().is_empty() {
                                stderr.trim()
                            } else if !stdout.trim().is_empty() {
                                stdout.trim()
                            } else {
                                "no error output"
                            };
                            let err_msg = format!("feedback script failed (exit {code}): {detail}");
                            eprintln!("[ui/feedback] hook failed (node={node_id}): {err_msg}");
                            json!({
                                "configured": true,
                                "executed": true,
                                "status": FeedbackHookStatus::Failed.as_str(),
                                "error": err_msg,
                                "output": Value::Null,
                                "finished_ms": finished_ms,
                            })
                        }
                        Err(err) => {
                            let err_msg = format!("feedback script error: {err}");
                            eprintln!("[ui/feedback] hook error (node={node_id}): {err_msg}");
                            json!({
                                "configured": true,
                                "executed": true,
                                "status": FeedbackHookStatus::Failed.as_str(),
                                "error": err_msg,
                                "output": Value::Null,
                                "finished_ms": finished_ms,
                            })
                        }
                    }
                }
            };

            let update_id = node_id.clone();
            if let Err(ApiErr(_, err)) = blocking(move || {
                let mut last_err = String::new();
                for _ in 0..5 {
                    let existing = match hook_store.node_get(&update_id) {
                        Ok(Some(n)) => n,
                        Ok(None) => return Ok::<_, ApiErr>(()),
                        Err(e) => {
                            return Err(ApiErr(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                format!("node_get failed: {e}"),
                            ));
                        }
                    };
                    if existing.deleted || !existing.has_tag(FEEDBACK_NODE_KIND) {
                        return Ok(());
                    }
                    let mut next_body = existing.body.clone();
                    if let Some(obj) = next_body.as_object_mut() {
                        obj.insert("hook".into(), next_hook.clone());
                    }
                    let pre = [Precondition::NodeVersion {
                        id: update_id.clone(),
                        expected: existing.version,
                    }];
                    match hook_store.commit_as(
                        &human_caller(),
                        &pre,
                        &[CommitOp::PutNode {
                            id: Some(update_id.clone()),
                            tags: existing.tags.clone(),
                            owner: existing.owner.clone(),
                            body: next_body,
                        }],
                    ) {
                        Ok(_) => return Ok(()),
                        Err(e) => {
                            last_err = e.to_string();
                        }
                    }
                }
                Err(ApiErr(StatusCode::CONFLICT, format!("CAS retries exhausted: {last_err}")))
            })
            .await
            {
                eprintln!("[ui/feedback] failed updating hook status (node={node_id}): {err}");
            }
        });
    }

    Ok(json_ok(resp_status, resp_body))
}

const MAX_FEEDBACK_CACHE_STORES: usize = 32;
const MAX_FEEDBACK_RESPONSE_ENTRIES: usize = 16;
const MAX_EVENT_SYNC_PAGES: usize = 4;
const EVENT_SYNC_PAGE_SIZE: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FeedbackOrderKey {
    created_ms_rev: Reverse<i64>,
    id_rev: Reverse<String>,
}

struct CachedFeedbackItem {
    id: String,
    status: FeedbackStatus,
    is_human: bool,
    created_ms: i64,
    search_hay: String,
    item: Value,
}

impl CachedFeedbackItem {
    fn from_node(store_id: &str, node: &Node) -> Self {
        let projected = feedback_node_to_item(store_id, node);
        let pane_widget = projected
            .context
            .get("pane")
            .and_then(|p| p.get("widget"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let pane_title = projected
            .context
            .get("pane")
            .and_then(|p| p.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let search_hay = format!(
            "{} {} {} {} {} {}",
            projected.id,
            projected.title,
            projected.body,
            projected.triage_note.as_deref().unwrap_or(""),
            pane_widget,
            pane_title
        )
        .to_ascii_lowercase();
        let item = serde_json::to_value(&projected).unwrap_or(Value::Null);
        Self {
            id: projected.id,
            status: projected.status,
            is_human: is_human_feedback(node),
            created_ms: projected.created_ms,
            search_hay,
            item,
        }
    }

    fn order_key(&self) -> FeedbackOrderKey {
        FeedbackOrderKey {
            created_ms_rev: Reverse(self.created_ms),
            id_rev: Reverse(self.id.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FeedbackResponseKey {
    status: Option<FeedbackStatus>,
    q: Option<String>,
    limit: usize,
}

struct FeedbackStoreEntry {
    head_seq: u64,
    db_stamp: DbFileStamp,
    by_id: HashMap<String, FeedbackOrderKey>,
    entries: BTreeMap<FeedbackOrderKey, CachedFeedbackItem>,
    counts: FeedbackCounts,
    response_cache: HashMap<FeedbackResponseKey, (Instant, Bytes)>,
}

impl FeedbackStoreEntry {
    fn from_nodes(head_seq: u64, db_stamp: DbFileStamp, store_id: &str, nodes: &[Node]) -> Self {
        let mut entry = Self {
            head_seq,
            db_stamp,
            by_id: HashMap::with_capacity(nodes.len()),
            entries: BTreeMap::new(),
            counts: FeedbackCounts::default(),
            response_cache: HashMap::new(),
        };
        for node in nodes {
            if !node.deleted && node.has_tag(FEEDBACK_NODE_KIND) {
                entry.upsert(store_id, node);
            }
        }
        entry
    }

    fn upsert(&mut self, store_id: &str, node: &Node) {
        let cached = CachedFeedbackItem::from_node(store_id, node);
        let next_key = cached.order_key();
        if let Some(old_key) = self.by_id.remove(&cached.id) {
            if let Some(old_item) = self.entries.remove(&old_key) {
                self.counts.unrecord(old_item.status, old_item.is_human);
            }
        }
        self.counts.record(cached.status, cached.is_human);
        self.by_id.insert(cached.id.clone(), next_key.clone());
        self.entries.insert(next_key, cached);
    }

    fn remove(&mut self, id: &str) -> bool {
        let Some(old_key) = self.by_id.remove(id) else {
            return false;
        };
        if let Some(old_item) = self.entries.remove(&old_key) {
            self.counts.unrecord(old_item.status, old_item.is_human);
        }
        true
    }

    fn render_response_bytes(
        &mut self,
        store_id: &str,
        status_filter: Option<FeedbackStatus>,
        query_text: Option<&str>,
        limit: usize,
    ) -> Result<Bytes, ApiErr> {
        let key =
            FeedbackResponseKey { status: status_filter, q: query_text.map(str::to_string), limit };
        if let Some((used_at, cached)) = self.response_cache.get_mut(&key) {
            *used_at = Instant::now();
            return Ok(cached.clone());
        }

        let mut items: Vec<Value> = Vec::with_capacity(limit.min(self.entries.len()));
        for entry in self.entries.values() {
            if let Some(wanted) = status_filter {
                if entry.status != wanted {
                    continue;
                }
            }
            if let Some(needle) = query_text {
                if !entry.search_hay.contains(needle) {
                    continue;
                }
            }
            items.push(entry.item.clone());
            if items.len() >= limit {
                break;
            }
        }

        let payload = json!({
            "ok": true,
            "store_id": store_id,
            "items": items,
            "counts": self.counts,
        });
        let raw = serde_json::to_vec(&payload).map_err(|e| {
            ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("serialize feedback: {e}"))
        })?;
        let bytes = Bytes::from(raw);
        if self.response_cache.len() >= MAX_FEEDBACK_RESPONSE_ENTRIES
            && !self.response_cache.contains_key(&key)
        {
            if let Some(oldest) =
                self.response_cache.iter().min_by_key(|(_, (ts, _))| *ts).map(|(k, _)| k.clone())
            {
                self.response_cache.remove(&oldest);
            }
        }
        self.response_cache.insert(key, (Instant::now(), bytes.clone()));
        Ok(bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FeedbackStoreCacheKey {
    boot_id: String,
    store_id: String,
    store_path: PathBuf,
}

struct FeedbackSlotEntry {
    slot: Arc<Mutex<Option<FeedbackStoreEntry>>>,
    last_used: Instant,
}

fn feedback_cache_registry() -> &'static Mutex<HashMap<FeedbackStoreCacheKey, FeedbackSlotEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<FeedbackStoreCacheKey, FeedbackSlotEntry>>> =
        OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn feedback_cache_slot(key: FeedbackStoreCacheKey) -> Arc<Mutex<Option<FeedbackStoreEntry>>> {
    let mut guard = feedback_cache_registry().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(existing) = guard.get_mut(&key) {
        existing.last_used = now;
        return Arc::clone(&existing.slot);
    }
    if guard.len() >= MAX_FEEDBACK_CACHE_STORES {
        if let Some(oldest) =
            guard.iter().min_by_key(|(_, entry)| entry.last_used).map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
    }
    let slot = Arc::new(Mutex::new(None));
    guard.insert(key, FeedbackSlotEntry { slot: Arc::clone(&slot), last_used: now });
    slot
}

fn json_bytes_ok(bytes: Bytes) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")],
        bytes,
    )
        .into_response()
}

fn payload_str_array_has_tag(payload: &Value, field: &str, tag: &str) -> bool {
    payload
        .get(field)
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(tag)))
}

fn sync_feedback_entry_incremental(
    entry: &mut FeedbackStoreEntry,
    store_id: &str,
    store: &Store,
    cur_seq: u64,
    cur_stamp: DbFileStamp,
) -> Result<bool, ApiErr> {
    if cur_seq < entry.head_seq {
        return Ok(false);
    }
    if cur_seq == entry.head_seq {
        return Ok(cur_stamp == entry.db_stamp);
    }

    let mut since = entry.head_seq;
    let mut dirty_ids: HashSet<String> = HashSet::new();
    let mut removed_ids: HashSet<String> = HashSet::new();
    for _ in 0..MAX_EVENT_SYNC_PAGES {
        let events = store
            .events_since(since, Some(EVENT_SYNC_PAGE_SIZE))
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        if events.is_empty() || events.first().is_some_and(|e| e.seq > since + 1) {
            return Ok(false);
        }
        let last_seq = events.last().map(|e| e.seq).unwrap_or(since);
        for ev in &events {
            match StoreEventKind::parse(ev.kind.as_str()) {
                Some(StoreEventKind::NodePut) => {
                    let touches = ev.payload.get("tags").is_none()
                        || payload_str_array_has_tag(&ev.payload, "tags", FEEDBACK_NODE_KIND)
                        || entry.by_id.contains_key(&ev.target)
                        || dirty_ids.contains(&ev.target);
                    if touches {
                        removed_ids.remove(&ev.target);
                        dirty_ids.insert(ev.target.clone());
                    }
                }
                Some(StoreEventKind::NodeDeleted) => {
                    if entry.by_id.contains_key(&ev.target) || dirty_ids.contains(&ev.target) {
                        dirty_ids.remove(&ev.target);
                        removed_ids.insert(ev.target.clone());
                    }
                }
                Some(StoreEventKind::NodeTagsAdded | StoreEventKind::NodeTagsRemoved) => {
                    let touches = entry.by_id.contains_key(&ev.target)
                        || dirty_ids.contains(&ev.target)
                        || payload_str_array_has_tag(&ev.payload, "tags", FEEDBACK_NODE_KIND)
                        || payload_str_array_has_tag(&ev.payload, "delta", FEEDBACK_NODE_KIND);
                    if touches {
                        removed_ids.remove(&ev.target);
                        dirty_ids.insert(ev.target.clone());
                    }
                }
                Some(_) => {}
                None => match ev.kind.as_str() {
                    EVENT_TAGS_APPLIED => {
                        let touches = entry.by_id.contains_key(&ev.target)
                            || dirty_ids.contains(&ev.target)
                            || payload_str_array_has_tag(&ev.payload, "tags", FEEDBACK_NODE_KIND)
                            || payload_str_array_has_tag(&ev.payload, "delta", FEEDBACK_NODE_KIND);
                        if touches {
                            removed_ids.remove(&ev.target);
                            dirty_ids.insert(ev.target.clone());
                        }
                    }
                    EVENT_TAGS_MERGED | EVENT_NODES_MERGED => {
                        return Ok(false);
                    }
                    _ => {}
                },
            }
        }
        since = last_seq;
        if last_seq >= cur_seq || events.len() < EVENT_SYNC_PAGE_SIZE {
            break;
        }
    }
    if since < cur_seq {
        return Ok(false);
    }

    let mut mutated = false;
    for id in removed_ids {
        mutated |= entry.remove(&id);
    }
    for id in dirty_ids {
        match store.node_get(&id).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))? {
            Some(n) if !n.deleted && n.has_tag(FEEDBACK_NODE_KIND) => {
                entry.upsert(store_id, &n);
                mutated = true;
            }
            _ => {
                mutated |= entry.remove(&id);
            }
        }
    }
    if mutated {
        entry.response_cache.clear();
    }
    entry.head_seq = since.max(cur_seq);
    entry.db_stamp = cur_stamp;
    Ok(true)
}

fn build_fresh_feedback_entry(
    store_id: &str,
    store_path: &Path,
    store: &Store,
) -> Result<FeedbackStoreEntry, ApiErr> {
    for _ in 0..2 {
        let seq_before =
            store.head_seq().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let stamp_before = db_file_stamp(store_path);
        let nodes = load_all_feedback_nodes(store)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let mut entry = FeedbackStoreEntry::from_nodes(seq_before, stamp_before, store_id, &nodes);
        let seq_after =
            store.head_seq().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let stamp_after = db_file_stamp(store_path);
        if (seq_after == seq_before && stamp_after == stamp_before)
            || sync_feedback_entry_incremental(&mut entry, store_id, store, seq_after, stamp_after)?
        {
            return Ok(entry);
        }
    }
    let seq = store.head_seq().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let stamp = db_file_stamp(store_path);
    let nodes =
        load_all_feedback_nodes(store).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(FeedbackStoreEntry::from_nodes(seq, stamp, store_id, &nodes))
}

fn get_feedback_response_bytes(
    boot_id: &str,
    store_id: &str,
    store_path: &Path,
    store: &Store,
    status_filter: Option<FeedbackStatus>,
    query_text: Option<&str>,
    limit: usize,
) -> Result<Bytes, ApiErr> {
    let key = FeedbackStoreCacheKey {
        boot_id: boot_id.to_string(),
        store_id: store_id.to_string(),
        store_path: store_path.to_path_buf(),
    };
    let slot = feedback_cache_slot(key);
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let cur_seq = store.head_seq().map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let cur_stamp = db_file_stamp(store_path);

    let needs_rebuild = match guard.as_mut() {
        Some(entry) => {
            !sync_feedback_entry_incremental(entry, store_id, store, cur_seq, cur_stamp)?
        }
        None => true,
    };
    if needs_rebuild {
        *guard = Some(build_fresh_feedback_entry(store_id, store_path, store)?);
    }
    guard.as_mut().expect("feedback cache entry initialized").render_response_bytes(
        store_id,
        status_filter,
        query_text,
        limit,
    )
}

pub(crate) async fn handle_get_feedback(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    let status_filter = match q.get("status").map(|s| s.trim()) {
        None | Some("") | Some("all") => None,
        Some(raw) => Some(FeedbackStatus::parse(raw).map_err(ApiErr::bad)?),
    };
    let query_text = q.get("q").map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let limit = q
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, MAX_FEEDBACK_LIST_LIMIT))
        .unwrap_or(DEFAULT_FEEDBACK_LIST_LIMIT);

    let target = resolve_target_store(&state, sid.as_deref())?;
    let boot_id = state.boot_id.clone();
    let bytes = blocking(move || {
        get_feedback_response_bytes(
            &boot_id,
            &target.store_id,
            &target.store_path,
            &target.store,
            status_filter,
            query_text.as_deref(),
            limit,
        )
    })
    .await?;
    Ok(json_bytes_ok(bytes))
}

pub(crate) async fn handle_post_feedback_status(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let id = raw_id.trim().to_string();
    if id.is_empty() {
        return Err(ApiErr::bad("feedback id is required"));
    }
    let req: FeedbackStatusHttpReq = parse_req_json(&body, "feedback status")?;
    let sid_val = req.store_id.as_deref().map(|s| json!({ "store_id": s }));
    let sid = extract_store_id_param(&q, sid_val.as_ref())?;
    let target = resolve_target_store(&state, sid.as_deref())?;

    let status_req = FeedbackStatusReq {
        status: req.status,
        triage_note: req.triage_note,
        resolved_by_task: req.resolved_by_task,
        expected_version: req.expected_version,
    };

    let (store_id, node, item) = blocking(move || {
        let resp = set_feedback_status_typed(
            &target.store,
            &human_caller(),
            &target.store_id,
            &id,
            &status_req,
        )
        .map_err(|err| match err {
            FeedbackStatusError::BadRequest(msg) => ApiErr(StatusCode::BAD_REQUEST, msg),
            FeedbackStatusError::NotFound(msg) => ApiErr(StatusCode::NOT_FOUND, msg),
            FeedbackStatusError::Conflict(msg) => ApiErr(StatusCode::CONFLICT, msg),
            FeedbackStatusError::Internal(msg) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg),
        })?;
        let node = target
            .store
            .node_get(&resp.feedback.id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let item = serde_json::to_value(&resp.feedback).map_err(|e| {
            ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("serialize feedback item: {e}"))
        })?;
        Ok::<_, ApiErr>((target.store_id, node, item))
    })
    .await?;

    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "store_id": store_id,
            "node": node,
            "item": item,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_feedback_temp_root_precedence_and_edge_cases() {
        let active = Path::new("/data/active/store.db");
        let cfg = Path::new("/data/cfg/store.db");

        // 1. Non-empty SWARM_TMP_ROOT wins -> <root>/feedback.
        assert_eq!(
            resolve_feedback_temp_root_from(Some(OsStr::new(" /var/swarm_tmp ")), active, cfg),
            PathBuf::from("/var/swarm_tmp/feedback")
        );

        // 2. Empty/whitespace SWARM_TMP_ROOT falls back to active store parent -> <store_dir>/feedback_tmp.
        assert_eq!(
            resolve_feedback_temp_root_from(Some(OsStr::new("   ")), active, cfg),
            PathBuf::from("/data/active/feedback_tmp")
        );
        assert_eq!(
            resolve_feedback_temp_root_from(None, Path::new(":memory:"), cfg),
            PathBuf::from("/data/cfg/feedback_tmp")
        );

        // 3. No filesystem store parent falls back to std::env::temp_dir().
        assert_eq!(
            resolve_feedback_temp_root_from(None, Path::new("store.db"), Path::new(":memory:")),
            std::env::temp_dir()
        );
    }

    #[test]
    fn prune_stale_feedback_dirs_only_removes_old_fb_dirs() {
        let base = tempfile::tempdir().unwrap();
        let stale = base.path().join("fb-stale");
        let fresh = base.path().join("fb-fresh");
        let unrelated = base.path().join("other-dir");
        std::fs::create_dir(&stale).unwrap();
        std::fs::create_dir(&fresh).unwrap();
        std::fs::create_dir(&unrelated).unwrap();

        let old_time = SystemTime::now() - Duration::from_secs(7200);
        std::fs::File::open(&stale).unwrap().set_modified(old_time).unwrap();
        std::fs::File::open(&unrelated).unwrap().set_modified(old_time).unwrap();

        prune_stale_feedback_dirs(base.path(), Duration::from_secs(3600));

        assert!(!stale.exists(), "stale fb-* dir should be pruned");
        assert!(fresh.exists(), "fresh fb-* dir must remain");
        assert!(unrelated.exists(), "non fb-* dir must not be touched");
    }

    #[test]
    fn feedback_cache_incremental_sync_and_over_500_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fb_unit_cache.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        let caller = human_caller();

        let mut ops = Vec::with_capacity(520);
        for i in 0..520 {
            let status = if i % 5 == 0 { "resolved" } else { "open" };
            ops.push(CommitOp::PutNode {
                id: Some(format!("fb-{i:04}")),
                tags: vec![FEEDBACK_NODE_KIND.into()],
                owner: caller.principal.clone(),
                body: json!({
                    "title": format!("Feedback {i}"),
                    "body": format!("Detail {i}"),
                    "status": status,
                    "created_ms": 1_700_000_000_000i64 + i as i64,
                }),
            });
        }
        store.commit_as(&caller, &[], &ops).unwrap();

        let boot_id = format!("unit-boot-{}", epoch_now_ms());
        let raw = get_feedback_response_bytes(&boot_id, "default", &db, &store, None, None, 200)
            .unwrap_or_else(|ApiErr(st, msg)| {
                panic!("get_feedback_response_bytes failed ({st}): {msg}")
            });
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["counts"]["total"], json!(520));
        assert_eq!(v["counts"]["resolved"], json!(104));
        assert_eq!(v["counts"]["open"], json!(416));
        assert_eq!(v["items"].as_array().unwrap().len(), 200);
        assert_eq!(v["items"][0]["id"], json!("fb-0519"));

        // Unrelated node commit must not invalidate feedback counts or items.
        store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("task-unrelated".into()),
                    tags: vec!["task".into()],
                    owner: caller.principal.clone(),
                    body: json!({ "title": "Not feedback" }),
                }],
            )
            .unwrap();

        // Update 1 feedback node status & delete 1 feedback node -> incremental sync updates counts.
        store
            .commit_as(
                &caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("fb-0519".into()),
                        tags: vec![FEEDBACK_NODE_KIND.into()],
                        owner: caller.principal.clone(),
                        body: json!({
                            "title": "Feedback 519",
                            "body": "Detail 519",
                            "status": "triaged",
                            "triage_note": "Triaged needle",
                            "created_ms": 1_700_000_000_519i64,
                        }),
                    },
                    CommitOp::DeleteNode { id: "fb-0518".into(), actor: caller.principal.clone() },
                ],
            )
            .unwrap();

        let raw2 = get_feedback_response_bytes(
            &boot_id,
            "default",
            &db,
            &store,
            Some(FeedbackStatus::Triaged),
            Some("triaged needle"),
            50,
        )
        .unwrap_or_else(|ApiErr(st, msg)| {
            panic!("get_feedback_response_bytes failed ({st}): {msg}")
        });
        let v2: Value = serde_json::from_slice(&raw2).unwrap();
        assert_eq!(v2["counts"]["total"], json!(519));
        assert_eq!(v2["counts"]["triaged"], json!(1));
        assert_eq!(v2["counts"]["open"], json!(414));
        assert_eq!(v2["counts"]["resolved"], json!(104));
        assert_eq!(v2["counts"]["human_feedback_resolved"], json!(104));
        assert_eq!(v2["counts"]["auto_audit_cleared"], json!(0));
        assert_eq!(v2["items"].as_array().unwrap().len(), 1);
        assert_eq!(v2["items"][0]["id"], json!("fb-0519"));
    }

    #[test]
    fn feedback_cache_splits_human_resolved_and_auto_audit_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fb_split_counts.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        let caller = human_caller();

        store
            .commit_as(
                &caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("fb-human-1".into()),
                        tags: vec![FEEDBACK_NODE_KIND.into()],
                        owner: caller.principal.clone(),
                        body: json!({
                            "title": "Human bug",
                            "status": "resolved",
                            "created_ms": 1000,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("fb-auto-1".into()),
                        tags: vec![FEEDBACK_NODE_KIND.into()],
                        owner: caller.principal.clone(),
                        body: json!({
                            "title": "[P1][low-contrast] auto",
                            "status": "resolved",
                            "context": { "reporter": "impromptu-demo-audit", "check_id": "low-contrast" },
                            "created_ms": 1001,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("fb-auto-2".into()),
                        tags: vec![FEEDBACK_NODE_KIND.into(), "source:auto-audit".into()],
                        owner: caller.principal.clone(),
                        body: json!({
                            "title": "Auto open",
                            "status": "open",
                            "created_ms": 1002,
                        }),
                    },
                ],
            )
            .unwrap();

        let boot_id = format!("unit-split-{}", epoch_now_ms());
        let read_counts = || -> Value {
            let raw = get_feedback_response_bytes(&boot_id, "default", &db, &store, None, None, 50)
                .unwrap_or_else(|ApiErr(st, msg)| panic!("({st}): {msg}"));
            serde_json::from_slice::<Value>(&raw).unwrap()["counts"].clone()
        };

        let c1 = read_counts();
        assert_eq!(c1["resolved"], json!(2));
        assert_eq!(c1["human_feedback_resolved"], json!(1));
        assert_eq!(c1["auto_audit_cleared"], json!(1));

        // Incrementally resolve fb-auto-2 and archive fb-human-1 -> counts stay exact.
        store
            .commit_as(
                &caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("fb-auto-2".into()),
                        tags: vec![FEEDBACK_NODE_KIND.into(), "source:auto-audit".into()],
                        owner: caller.principal.clone(),
                        body: json!({
                            "title": "Auto open",
                            "status": "resolved",
                            "created_ms": 1002,
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("fb-human-1".into()),
                        tags: vec![FEEDBACK_NODE_KIND.into()],
                        owner: caller.principal.clone(),
                        body: json!({
                            "title": "Human bug",
                            "status": "archived",
                            "created_ms": 1000,
                        }),
                    },
                    CommitOp::DeleteNode {
                        id: "fb-auto-1".into(),
                        actor: caller.principal.clone(),
                    },
                ],
            )
            .unwrap();

        let c2 = read_counts();
        assert_eq!(c2["total"], json!(2));
        assert_eq!(c2["archived"], json!(1));
        assert_eq!(c2["resolved"], json!(1));
        assert_eq!(c2["human_feedback_resolved"], json!(0));
        assert_eq!(c2["auto_audit_cleared"], json!(1));
    }
}

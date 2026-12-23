//! Generic, domain-free discovery and dispatch for plugin-declared omnibox attachment sources.
//!
//! Plugins declare sources in `plugin.toml` under `[[ui.attachment_sources]]` and implement the
//! standard `core::rpc` methods:
//! - `attachments/list`   (`{ source_id, path?, query?, limit? }`)
//! - `attachments/read`   (`{ source_id, item_id, max_bytes? }`)
//! - `attachments/upload` (`{ source_id, filename, mime_type?, data_base64, max_bytes? }`)
//!
//! This module contains zero plugin-specific policy; each plugin enforces its own domain rules and
//! returns a typed outcome, while the host re-checks enablement, non-empty payloads, and the blob
//! size cap before persisting validated bytes via [`crate::api_blobs::store_blob_bytes`].

use crate::api::run_json_for_store;
use crate::api_blobs::{store_blob_bytes, MAX_BLOB_BYTES};
use crate::asset_pack::EmbeddedPluginAssetPack;
use crate::multistore::extract_store_id_param;
use crate::plugins::{
    builtin_manifest_toml, disabled_plugin_names_from_records, load_plugin_config_root,
    load_spec_for_entry, seed_and_list_plugins_with_builtins,
};
use crate::server::{blocking, hdr, json_ok, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use impromptu_core::plugin::{
    collect_disabled_group_names, is_valid_plugin_ident, lookup_builtin_plugin,
    resolve_bare_plugin_exe,
};
use impromptu_services::blobs::is_safe_inline_image;
use impromptu_services::plugin_bridge::PluginRecord;
use impromptu_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const METHOD_ATTACHMENTS_LIST: &str = "attachments/list";
pub(crate) const METHOD_ATTACHMENTS_READ: &str = "attachments/read";
pub(crate) const METHOD_ATTACHMENTS_UPLOAD: &str = "attachments/upload";

const ATTACHMENT_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_SOURCE_ICON: &str = "file";
const DEFAULT_SOURCE_ORDER: i32 = 100;
const MAX_SOURCE_ID_LEN: usize = 64;
const MAX_SOURCE_LABEL_LEN: usize = 80;
const MAX_SOURCE_DESC_LEN: usize = 240;
const MAX_LIST_LIMIT: usize = 200;

fn default_true() -> bool {
    true
}

fn default_order() -> i32 {
    DEFAULT_SOURCE_ORDER
}

/// Public descriptor for an enabled plugin-declared attachment source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachmentSourceDescriptor {
    pub key: String,
    pub plugin: String,
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub browse: bool,
    pub upload: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<String>,
    pub max_bytes: usize,
    pub order: i32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlAttachmentSource {
    id: String,
    label: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default = "default_true")]
    browse: bool,
    #[serde(default)]
    upload: bool,
    #[serde(default)]
    accept: Option<String>,
    #[serde(default)]
    max_bytes: Option<usize>,
    #[serde(default = "default_order")]
    order: i32,
}

#[derive(Debug, Default, Deserialize)]
struct TomlUiSection {
    #[serde(default)]
    attachment_sources: Vec<TomlAttachmentSource>,
}

#[derive(Debug, Default, Deserialize)]
struct TomlManifestAttachmentMeta {
    #[serde(default)]
    ui: TomlUiSection,
}

/// Generic HTTP-mappable error category returned by `attachments/*` plugin RPCs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AttachmentErrorCode {
    InvalidRequest,
    Forbidden,
    NotFound,
    TooLarge,
    UnsupportedMediaType,
    Disabled,
    Unavailable,
}

impl AttachmentErrorCode {
    fn status(self) -> StatusCode {
        match self {
            Self::InvalidRequest => StatusCode::BAD_REQUEST,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound | Self::Disabled => StatusCode::NOT_FOUND,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RpcAttachmentError {
    code: AttachmentErrorCode,
    #[serde(default)]
    reason: Option<String>,
    message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RpcItemKind {
    File,
    Dir,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcAttachmentItem {
    id: String,
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subtitle: Option<String>,
    kind: RpcItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RpcListResponse {
    ok: bool,
    #[serde(default)]
    path: String,
    #[serde(default)]
    parent_path: Option<String>,
    #[serde(default)]
    items: Vec<RpcAttachmentItem>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    error: Option<RpcAttachmentError>,
}

#[derive(Debug, Deserialize)]
struct RpcAttachmentPayload {
    filename: String,
    mime_type: String,
    #[serde(default)]
    size_bytes: Option<usize>,
    data_base64: String,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RpcDataResponse {
    ok: bool,
    #[serde(default)]
    attachment: Option<RpcAttachmentPayload>,
    #[serde(default)]
    error: Option<RpcAttachmentError>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachRequestBody {
    #[serde(alias = "itemId")]
    item_id: String,
    #[serde(default, alias = "storeId")]
    store_id: Option<String>,
}

fn error_response(code: AttachmentErrorCode, reason: Option<&str>, message: &str) -> Response {
    let mut body = json!({
        "ok": false,
        "code": code,
        "error": message,
    });
    if let Some(r) = reason.filter(|r| !r.trim().is_empty()) {
        body["reason"] = Value::String(r.trim().to_string());
    }
    json_ok(code.status(), body)
}

fn rpc_error_response(err: Option<RpcAttachmentError>, fallback: &str) -> Response {
    match err {
        Some(e) => {
            let msg = if e.message.trim().is_empty() {
                fallback
            } else {
                e.message.trim()
            };
            error_response(e.code, e.reason.as_deref(), msg)
        }
        None => error_response(AttachmentErrorCode::Unavailable, Some("rpc_error"), fallback),
    }
}

fn is_valid_source_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SOURCE_ID_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_valid_icon_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 48
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn clean_opt(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub(crate) fn parse_attachment_sources_toml_checked(
    plugin: &str,
    raw_toml: &str,
) -> Result<Vec<AttachmentSourceDescriptor>, String> {
    if !is_valid_plugin_ident(plugin) {
        return Err(format!("invalid plugin identifier '{plugin}'"));
    }
    let parsed: TomlManifestAttachmentMeta = impromptu_core::config::parse_toml_str(raw_toml)?;
    if parsed.ui.attachment_sources.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(parsed.ui.attachment_sources.len());
    let mut seen = BTreeSet::new();
    for entry in parsed.ui.attachment_sources {
        let id = entry.id.trim().to_string();
        if !is_valid_source_ident(&id) {
            return Err(format!("invalid attachment source id '{id}'"));
        }
        if !seen.insert(id.to_ascii_lowercase()) {
            return Err(format!("duplicate attachment source id '{id}'"));
        }
        let label = entry.label.trim().to_string();
        if label.is_empty() || label.chars().count() > MAX_SOURCE_LABEL_LEN {
            return Err(format!(
                "attachment source '{id}' label must be 1..={MAX_SOURCE_LABEL_LEN} chars"
            ));
        }
        let description = clean_opt(entry.description);
        if let Some(ref d) = description {
            if d.chars().count() > MAX_SOURCE_DESC_LEN {
                return Err(format!(
                    "attachment source '{id}' description exceeds {MAX_SOURCE_DESC_LEN} chars"
                ));
            }
        }
        if !entry.browse && !entry.upload {
            return Err(format!(
                "attachment source '{id}' must enable at least one of `browse` or `upload`"
            ));
        }
        let icon = match clean_opt(entry.icon) {
            Some(name) if is_valid_icon_ident(&name) => name,
            Some(bad) => return Err(format!("attachment source '{id}' has invalid icon '{bad}'")),
            None => DEFAULT_SOURCE_ICON.to_string(),
        };
        let group = match clean_opt(entry.group) {
            Some(g) if is_valid_plugin_ident(&g) => Some(g),
            Some(bad) => return Err(format!("attachment source '{id}' has invalid group '{bad}'")),
            None => None,
        };
        let max_bytes = match entry.max_bytes {
            Some(0) => return Err(format!("attachment source '{id}' max_bytes must be >= 1")),
            Some(n) => n.min(MAX_BLOB_BYTES),
            None => MAX_BLOB_BYTES,
        };
        let accept = clean_opt(entry.accept);
        out.push(AttachmentSourceDescriptor {
            key: format!("{plugin}:{id}"),
            plugin: plugin.to_string(),
            id,
            label,
            description,
            icon,
            group,
            browse: entry.browse,
            upload: entry.upload,
            accept,
            max_bytes,
            order: entry.order,
        });
    }
    Ok(out)
}

fn parse_attachment_sources_logged(
    plugin: &str,
    source_label: &str,
    raw_toml: &str,
) -> Vec<AttachmentSourceDescriptor> {
    match parse_attachment_sources_toml_checked(plugin, raw_toml) {
        Ok(list) => list,
        Err(err) => {
            eprintln!(
                "[impromptu-ui] warning: ignoring malformed [[ui.attachment_sources]] in {source_label}: {err}"
            );
            Vec::new()
        }
    }
}

fn read_record_manifest_toml(rec: &PluginRecord) -> Option<(String, String)> {
    let raw_path = rec.path.trim();
    if raw_path.is_empty() {
        if rec.source == "builtin" {
            let toml = builtin_manifest_toml(&rec.name)?;
            return Some((format!("builtin:{}/plugin.toml", rec.name), toml.to_string()));
        }
        return None;
    }
    let p = PathBuf::from(raw_path);
    let (plugin_dir, manifest_path) =
        if p.file_name().and_then(|n| n.to_str()) == Some("plugin.toml") {
            (p.parent()?.to_path_buf(), p)
        } else {
            let mp = p.join("plugin.toml");
            (p, mp)
        };
    let dir_ok = std::fs::symlink_metadata(&plugin_dir)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir());
    let file_ok = std::fs::symlink_metadata(&manifest_path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file());
    if !dir_ok || !file_ok {
        return None;
    }
    let raw = std::fs::read_to_string(&manifest_path).ok()?;
    Some((manifest_path.display().to_string(), raw))
}

/// Returns `true` when a plugin record's manifest declares at least one valid
/// `[[ui.attachment_sources]]` entry.
pub(crate) fn plugin_record_declares_attachment_sources(rec: &PluginRecord) -> bool {
    if !is_valid_plugin_ident(&rec.name) {
        return false;
    }
    let Some((label, raw)) = read_record_manifest_toml(rec) else {
        return false;
    };
    !parse_attachment_sources_logged(&rec.name, &label, &raw).is_empty()
}

/// Returns `true` when a built-in plugin can be launched by the UI `PluginHost` (either registered
/// in-process or backed by a resolvable executable).
pub(crate) fn is_builtin_plugin_launchable(rec: &PluginRecord, cfg_path: Option<&Path>) -> bool {
    if lookup_builtin_plugin(&rec.name).is_some() {
        return true;
    }
    let Ok(spec) = load_spec_for_entry(&rec.name, &rec.path, &rec.source, cfg_path) else {
        return false;
    };
    let Some(exe) = spec.cmd.first().map(String::as_str).filter(|s| !s.is_empty()) else {
        return false;
    };
    let exe_path = Path::new(exe);
    if exe_path.is_absolute() || exe.contains('/') {
        exe_path.is_file()
    } else {
        resolve_bare_plugin_exe(exe).is_some()
    }
}

fn is_group_explicitly_enabled(
    root_obj: Option<&serde_json::Map<String, Value>>,
    group: &str,
) -> bool {
    root_obj
        .and_then(|r| r.get("plugins"))
        .and_then(Value::as_object)
        .and_then(|p| p.get(group))
        .and_then(Value::as_object)
        .and_then(|g| g.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn is_source_group_enabled(
    rec: &PluginRecord,
    source: &AttachmentSourceDescriptor,
    cfg_path: Option<&Path>,
    root_obj: Option<&serde_json::Map<String, Value>>,
    cfg_disabled_groups: &BTreeSet<String>,
) -> bool {
    let gate = source.group.as_deref().unwrap_or(&rec.name);
    if cfg_disabled_groups.contains(gate) {
        return false;
    }
    if let Some(ref group_name) = source.group {
        if let Ok(spec) = load_spec_for_entry(&rec.name, &rec.path, &rec.source, cfg_path) {
            if let Some(decl) = spec.groups.iter().find(|g| g.name == *group_name) {
                if !decl.is_default_enabled() && !is_group_explicitly_enabled(root_obj, group_name) {
                    return false;
                }
            }
        }
    }
    true
}

/// Discovers all currently enabled plugin-declared attachment sources across Store plugin records,
/// `config.toml`, plugin roots, built-in roots, and embedded plugin asset packs.
pub(crate) fn discover_attachment_sources(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    builtin_roots: &[PathBuf],
    embedded_packs: &[EmbeddedPluginAssetPack],
) -> Result<Vec<AttachmentSourceDescriptor>, String> {
    let records =
        seed_and_list_plugins_with_builtins(store, cfg_path, plugin_roots, builtin_roots)?;
    let disabled_plugins = disabled_plugin_names_from_records(&records, cfg_path)?;
    discover_attachment_sources_from_records(&records, &disabled_plugins, cfg_path, embedded_packs)
}

/// Same as [`discover_attachment_sources`], reusing already-seeded plugin records and their
/// computed `disabled_plugins` set so shell and `/api/mvp/plugins` requests avoid re-seeding.
pub(crate) fn discover_attachment_sources_from_records(
    records: &[impromptu_store::VersionedRow<PluginRecord>],
    disabled_plugins: &BTreeSet<String>,
    cfg_path: Option<&Path>,
    embedded_packs: &[EmbeddedPluginAssetPack],
) -> Result<Vec<AttachmentSourceDescriptor>, String> {
    let root_obj = load_plugin_config_root(cfg_path)?;
    let cfg_disabled_groups = collect_disabled_group_names(root_obj.as_ref(), "agent");

    let mut seen_plugins = BTreeSet::new();
    let mut sources = Vec::new();

    for row in records {
        let rec = &row.record;
        let name = rec.name.as_str();
        if !is_valid_plugin_ident(name) || !seen_plugins.insert(name.to_string()) {
            continue;
        }
        if !rec.enabled || rec.removed || disabled_plugins.contains(name) {
            continue;
        }
        let Some((label, raw)) = read_record_manifest_toml(rec) else {
            continue;
        };
        let declared = parse_attachment_sources_logged(name, &label, &raw);
        for src in declared {
            if is_source_group_enabled(
                rec,
                &src,
                cfg_path,
                root_obj.as_ref(),
                &cfg_disabled_groups,
            ) {
                sources.push(src);
            }
        }
    }

    for pack in embedded_packs {
        let name = pack.plugin;
        if !is_valid_plugin_ident(name)
            || seen_plugins.contains(name)
            || disabled_plugins.contains(name)
            || cfg_disabled_groups.contains(name)
        {
            continue;
        }
        let Some((_, bytes)) = pack.assets.iter().find(|(k, _)| *k == "plugin.toml") else {
            continue;
        };
        let Ok(raw) = std::str::from_utf8(bytes) else {
            continue;
        };
        seen_plugins.insert(name.to_string());
        let label = format!("embedded:{name}/plugin.toml");
        for src in parse_attachment_sources_logged(name, &label, raw) {
            let gate = src.group.as_deref().unwrap_or(name);
            if !cfg_disabled_groups.contains(gate) {
                sources.push(src);
            }
        }
    }

    sources.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()))
            .then_with(|| a.plugin.cmp(&b.plugin))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(sources)
}

async fn resolve_enabled_source(
    s: &AppState,
    plugin: &str,
    source_id: &str,
) -> Result<AttachmentSourceDescriptor, Response> {
    if !is_valid_plugin_ident(plugin) || !is_valid_source_ident(source_id) {
        return Err(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("invalid_source"),
            "Invalid attachment source identifier.",
        ));
    }
    let active = s.active.borrow().clone();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    let plugin_owned = plugin.to_string();
    let id_owned = source_id.to_string();

    let found = blocking(move || {
        let list = discover_attachment_sources(
            &active.store,
            cfg_path.as_deref(),
            &plugin_roots,
            &builtin_roots,
            &embedded_packs,
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok::<_, ApiErr>(
            list.into_iter()
                .find(|src| src.plugin == plugin_owned && src.id == id_owned),
        )
    })
    .await
    .map_err(|e| {
        error_response(
            AttachmentErrorCode::Unavailable,
            Some("discovery_failed"),
            &e.1,
        )
    })?;

    found.ok_or_else(|| {
        error_response(
            AttachmentErrorCode::NotFound,
            Some("source_unavailable"),
            &format!("Attachment source '{plugin}:{source_id}' is not enabled or does not exist."),
        )
    })
}

async fn persist_rpc_attachment(
    s: &AppState,
    store_id: Option<&str>,
    source: &AttachmentSourceDescriptor,
    raw_val: Value,
) -> Result<Response, ApiErr> {
    let parsed: RpcDataResponse = match serde_json::from_value(raw_val) {
        Ok(r) => r,
        Err(err) => {
            return Ok(error_response(
                AttachmentErrorCode::Unavailable,
                Some("invalid_plugin_response"),
                &format!("Attachment source '{}' returned an invalid response: {err}", source.key),
            ));
        }
    };
    if !parsed.ok {
        return Ok(rpc_error_response(
            parsed.error,
            &format!("Attachment source '{}' rejected the request.", source.key),
        ));
    }
    let Some(att) = parsed.attachment else {
        return Ok(error_response(
            AttachmentErrorCode::Unavailable,
            Some("invalid_plugin_response"),
            &format!("Attachment source '{}' returned no attachment payload.", source.key),
        ));
    };
    let cap = source.max_bytes.min(MAX_BLOB_BYTES);
    let max_b64_len = cap.div_ceil(3).saturating_mul(4);
    if att.data_base64.len() > max_b64_len {
        return Ok(error_response(
            AttachmentErrorCode::TooLarge,
            Some("too_large"),
            &format!("Attachment exceeds the {cap}-byte limit."),
        ));
    }
    let data = match B64.decode(att.data_base64.as_bytes()) {
        Ok(b) => b,
        Err(_) => {
            return Ok(error_response(
                AttachmentErrorCode::Unavailable,
                Some("invalid_plugin_response"),
                &format!("Attachment source '{}' returned invalid base64 data.", source.key),
            ));
        }
    };
    if data.is_empty() {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("empty_file"),
            "Attachment body must not be empty.",
        ));
    }
    if data.len() > cap || att.size_bytes.is_some_and(|n| n > cap) {
        return Ok(error_response(
            AttachmentErrorCode::TooLarge,
            Some("too_large"),
            &format!("Attachment exceeds the {cap}-byte limit."),
        ));
    }
    let source_key = source.key.clone();
    let filename = att.filename;
    let mime_type = att.mime_type;
    let rel_path = att.path;
    run_json_for_store(s, store_id, move |_, target| {
        let (blob, created) =
            store_blob_bytes(&target.store, Some(&mime_type), Some(&filename), data)?;
        let status = if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        let mut out = json!({
            "ok": true,
            "store_id": target.store_id,
            "id": blob.id,
            "blobId": blob.id,
            "url": format!("/api/blobs/{}", blob.id),
            "filename": blob.filename,
            "mime_type": blob.mime_type,
            "size_bytes": blob.size_bytes,
            "is_image": is_safe_inline_image(&blob.mime_type),
            "source": source_key,
        });
        if let Some(p) = rel_path.filter(|p| !p.is_empty()) {
            out["path"] = Value::String(p);
        }
        Ok((status, out))
    })
    .await
}

/// `GET /api/attachments/sources` — lists all currently enabled plugin attachment sources.
pub(crate) async fn handle_get_attachment_sources(
    State(s): State<AppState>,
) -> Result<Response, ApiErr> {
    let active = s.active.borrow().clone();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    let sources = blocking(move || {
        discover_attachment_sources(
            &active.store,
            cfg_path.as_deref(),
            &plugin_roots,
            &builtin_roots,
            &embedded_packs,
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
    })
    .await?;
    Ok(json_ok(
        StatusCode::OK,
        json!({ "ok": true, "sources": sources }),
    ))
}

/// `GET /api/attachments/sources/{plugin}/{id}/items` — browses or searches a registered source.
pub(crate) async fn handle_get_attachment_source_items(
    State(s): State<AppState>,
    AxumPath((plugin, source_id)): AxumPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let source = match resolve_enabled_source(&s, &plugin, &source_id).await {
        Ok(src) => src,
        Err(resp) => return Ok(resp),
    };
    if !source.browse {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("browse_unsupported"),
            &format!("Attachment source '{}' does not support browsing.", source.key),
        ));
    }
    let limit = match q.get("limit").map(|v| v.trim()).filter(|v| !v.is_empty()) {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n >= 1 => Some(n.min(MAX_LIST_LIMIT)),
            _ => {
                return Ok(error_response(
                    AttachmentErrorCode::InvalidRequest,
                    Some("invalid_limit"),
                    "Query parameter 'limit' must be a positive integer.",
                ));
            }
        },
        None => None,
    };
    let path = q.get("path").cloned();
    let query = q.get("q").or_else(|| q.get("query")).cloned();
    let params = json!({
        "source_id": source.id,
        "path": path,
        "query": query,
        "limit": limit,
    });
    let raw_val = match s
        .plugin_host
        .call_rpc(
            &source.plugin,
            METHOD_ATTACHMENTS_LIST,
            params,
            Some(ATTACHMENT_RPC_TIMEOUT),
        )
        .await
    {
        Ok(v) => v,
        Err(err) => {
            return Ok(error_response(
                AttachmentErrorCode::Unavailable,
                Some("plugin_unavailable"),
                &format!("Attachment source '{}' is unavailable: {err}", source.key),
            ));
        }
    };
    let parsed: RpcListResponse = match serde_json::from_value(raw_val) {
        Ok(r) => r,
        Err(err) => {
            return Ok(error_response(
                AttachmentErrorCode::Unavailable,
                Some("invalid_plugin_response"),
                &format!("Attachment source '{}' returned an invalid listing: {err}", source.key),
            ));
        }
    };
    if !parsed.ok {
        return Ok(rpc_error_response(
            parsed.error,
            &format!("Could not list items from '{}'.", source.key),
        ));
    }
    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "source": source.key,
            "path": parsed.path,
            "parentPath": parsed.parent_path,
            "items": parsed.items,
            "truncated": parsed.truncated,
        }),
    ))
}

/// `POST /api/attachments/sources/{plugin}/{id}/attach` — reads an item via `attachments/read` and
/// stores the validated bytes as a content-addressed Store blob.
pub(crate) async fn handle_post_attachment_source_attach(
    State(s): State<AppState>,
    AxumPath((plugin, source_id)): AxumPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let source = match resolve_enabled_source(&s, &plugin, &source_id).await {
        Ok(src) => src,
        Err(resp) => return Ok(resp),
    };
    if !source.browse {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("browse_unsupported"),
            &format!("Attachment source '{}' does not support attaching items by ID.", source.key),
        ));
    }
    let body: AttachRequestBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(err) => {
            return Ok(error_response(
                AttachmentErrorCode::InvalidRequest,
                Some("invalid_body"),
                &format!("Invalid attach request JSON: {err}"),
            ));
        }
    };
    if body.item_id.trim().is_empty() {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("invalid_item_id"),
            "Field 'item_id' must not be empty.",
        ));
    }
    let body_store = body.store_id.as_deref().map(|v| json!({ "store_id": v }));
    let sid = extract_store_id_param(&q, body_store.as_ref())?;
    let params = json!({
        "source_id": source.id,
        "item_id": body.item_id,
        "max_bytes": source.max_bytes,
    });
    let raw_val = match s
        .plugin_host
        .call_rpc(
            &source.plugin,
            METHOD_ATTACHMENTS_READ,
            params,
            Some(ATTACHMENT_RPC_TIMEOUT),
        )
        .await
    {
        Ok(v) => v,
        Err(err) => {
            return Ok(error_response(
                AttachmentErrorCode::Unavailable,
                Some("plugin_unavailable"),
                &format!("Attachment source '{}' is unavailable: {err}", source.key),
            ));
        }
    };
    persist_rpc_attachment(&s, sid.as_deref(), &source, raw_val).await
}

/// `POST /api/attachments/sources/{plugin}/{id}/upload?filename=...` — validates a local device
/// upload through the plugin's `attachments/upload` RPC and stores it as a Store blob.
pub(crate) async fn handle_post_attachment_source_upload(
    State(s): State<AppState>,
    AxumPath((plugin, source_id)): AxumPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let source = match resolve_enabled_source(&s, &plugin, &source_id).await {
        Ok(src) => src,
        Err(resp) => return Ok(resp),
    };
    if !source.upload {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("upload_unsupported"),
            &format!("Attachment source '{}' does not support file uploads.", source.key),
        ));
    }
    let Some(filename) = q.get("filename").map(|v| v.trim()).filter(|v| !v.is_empty()) else {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("missing_filename"),
            "Query parameter 'filename' is required.",
        ));
    };
    if bytes.is_empty() {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("empty_file"),
            &format!("Cannot attach '{filename}': file is empty."),
        ));
    }
    let cap = source.max_bytes.min(MAX_BLOB_BYTES);
    if bytes.len() > cap {
        let limit_label = if cap % (1024 * 1024) == 0 {
            format!("{} MiB", cap / (1024 * 1024))
        } else {
            format!("{cap} bytes")
        };
        return Ok(error_response(
            AttachmentErrorCode::TooLarge,
            Some("too_large"),
            &format!("Cannot attach '{filename}': file exceeds {limit_label} limit."),
        ));
    }
    let sid = extract_store_id_param(&q, None)?;
    let mime_type = hdr(&hdrs, "content-type").map(str::to_string);
    let params = json!({
        "source_id": source.id,
        "filename": filename,
        "mime_type": mime_type,
        "data_base64": B64.encode(&bytes),
        "max_bytes": cap,
    });
    let raw_val = match s
        .plugin_host
        .call_rpc(
            &source.plugin,
            METHOD_ATTACHMENTS_UPLOAD,
            params,
            Some(ATTACHMENT_RPC_TIMEOUT),
        )
        .await
    {
        Ok(v) => v,
        Err(err) => {
            return Ok(error_response(
                AttachmentErrorCode::Unavailable,
                Some("plugin_unavailable"),
                &format!("Attachment source '{}' is unavailable: {err}", source.key),
            ));
        }
    };
    persist_rpc_attachment(&s, sid.as_deref(), &source, raw_val).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_malformed_attachment_sources() {
        let raw = r#"
name = "notes"
[[ui.attachment_sources]]
id = "snippets"
label = "Snippets"
description = "Attach saved snippets"
icon = "code"
browse = true
upload = false
max_bytes = 999999999
order = 25
"#;
        let parsed = parse_attachment_sources_toml_checked("notes", raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].key, "notes:snippets");
        assert_eq!(parsed[0].icon, "code");
        assert_eq!(parsed[0].max_bytes, MAX_BLOB_BYTES);
        assert_eq!(parsed[0].order, 25);
        assert!(parsed[0].browse && !parsed[0].upload);

        // Unknown field rejected (deny_unknown_fields).
        assert!(parse_attachment_sources_toml_checked(
            "notes",
            "[[ui.attachment_sources]]\nid = \"a\"\nlabel = \"A\"\nlist_method = \"plugin/shutdown\"\n"
        )
        .is_err());

        // Neither browse nor upload rejected.
        assert!(parse_attachment_sources_toml_checked(
            "notes",
            "[[ui.attachment_sources]]\nid = \"a\"\nlabel = \"A\"\nbrowse = false\nupload = false\n"
        )
        .is_err());

        // Duplicate id rejected.
        assert!(parse_attachment_sources_toml_checked(
            "notes",
            "[[ui.attachment_sources]]\nid = \"a\"\nlabel = \"A\"\n[[ui.attachment_sources]]\nid = \"A\"\nlabel = \"B\"\n"
        )
        .is_err());

        // Invalid id & zero max_bytes rejected.
        assert!(parse_attachment_sources_toml_checked(
            "notes",
            "[[ui.attachment_sources]]\nid = \"../bad\"\nlabel = \"Bad\"\n"
        )
        .is_err());
        assert!(parse_attachment_sources_toml_checked(
            "notes",
            "[[ui.attachment_sources]]\nid = \"a\"\nlabel = \"A\"\nmax_bytes = 0\n"
        )
        .is_err());
    }
}

//! Non-HTTP discovery, manifest validation, and `core::rpc` dispatch for plugin-declared omnibox
//! attachment sources.
//!
//! Plugins declare sources in `plugin.toml` under `[[ui.attachment_sources]]` and implement the
//! standard `core::rpc` methods:
//! - `attachments/list`   (`{ source_id, path?, query?, limit? }`)
//! - `attachments/read`   (`{ source_id, item_id, max_bytes? }`)
//! - `attachments/upload` (`{ source_id, filename, mime_type?, data_base64, max_bytes? }`)
//!
//! This module contains zero plugin-specific policy; each plugin enforces its own domain rules and
//! returns a typed outcome, while the host re-checks enablement, non-empty payloads, and the blob
//! size cap before persisting validated bytes via [`crate::blobs::store_blob_bytes_as`].

use crate::asset_pack::EmbeddedPluginAssetPack;
use crate::blobs::MAX_RPC_ATTACHMENT_BYTES;
use crate::plugins::{
    builtin_manifest_toml, disabled_plugin_names_from_records, load_plugin_config_root,
    load_spec_for_entry, seed_and_list_plugins_with_builtins,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use impromptu_core::config::opt_trimmed;
use impromptu_core::plugin::{
    collect_disabled_group_names, is_valid_plugin_ident, lookup_builtin_plugin,
    resolve_bare_plugin_exe,
};
use impromptu_services::plugin_bridge::PluginRecord;
use impromptu_services::plugin_host::PluginHost;
use impromptu_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const METHOD_ATTACHMENTS_LIST: &str = "attachments/list";
pub(crate) const METHOD_ATTACHMENTS_READ: &str = "attachments/read";
pub(crate) const METHOD_ATTACHMENTS_UPLOAD: &str = "attachments/upload";
pub(crate) const MAX_LIST_LIMIT: usize = 200;

const ATTACHMENT_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_SOURCE_ICON: &str = "file";
const DEFAULT_SOURCE_ORDER: i32 = 100;
const MAX_SOURCE_ID_LEN: usize = 64;
const MAX_SOURCE_LABEL_LEN: usize = 80;
const MAX_SOURCE_DESC_LEN: usize = 240;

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

/// Transport-neutral error category returned by `attachments/*` plugin RPCs and host checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AttachmentErrorCode {
    InvalidRequest,
    Forbidden,
    NotFound,
    TooLarge,
    UnsupportedMediaType,
    Disabled,
    Unavailable,
}

/// Structured attachment error shared by `attachments/*` RPC responses and host-side validation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct AttachmentError {
    pub(crate) code: AttachmentErrorCode,
    #[serde(default)]
    pub(crate) reason: Option<String>,
    pub(crate) message: String,
}

impl AttachmentError {
    pub(crate) fn new(
        code: AttachmentErrorCode,
        reason: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self { code, reason: Some(reason.to_string()), message: message.into() }
    }

    fn from_rpc(err: Option<Self>, fallback: String) -> Self {
        match err {
            Some(e) => Self {
                code: e.code,
                reason: e.reason,
                message: opt_trimmed(Some(&e.message)).unwrap_or(fallback),
            },
            None => Self::new(AttachmentErrorCode::Unavailable, "rpc_error", fallback),
        }
    }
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
    error: Option<AttachmentError>,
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
    error: Option<AttachmentError>,
}

/// Host-validated, base64-decoded attachment payload ready for Store blob persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecodedAttachment {
    pub(crate) filename: String,
    pub(crate) mime_type: String,
    pub(crate) data: Vec<u8>,
    pub(crate) path: Option<String>,
}

pub(crate) fn is_valid_source_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SOURCE_ID_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_valid_icon_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 48
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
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
        let description = opt_trimmed(entry.description.as_deref());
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
        let icon = match opt_trimmed(entry.icon.as_deref()) {
            Some(name) if is_valid_icon_ident(&name) => name,
            Some(bad) => return Err(format!("attachment source '{id}' has invalid icon '{bad}'")),
            None => DEFAULT_SOURCE_ICON.to_string(),
        };
        let group = match opt_trimmed(entry.group.as_deref()) {
            Some(g) if is_valid_plugin_ident(&g) => Some(g),
            Some(bad) => return Err(format!("attachment source '{id}' has invalid group '{bad}'")),
            None => None,
        };
        let max_bytes = match entry.max_bytes {
            Some(0) => return Err(format!("attachment source '{id}' max_bytes must be >= 1")),
            Some(n) => n.min(MAX_RPC_ATTACHMENT_BYTES),
            None => MAX_RPC_ATTACHMENT_BYTES,
        };
        let accept = opt_trimmed(entry.accept.as_deref());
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
                if !decl.is_default_enabled() && !is_group_explicitly_enabled(root_obj, group_name)
                {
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

async fn call_source_rpc(
    host: &PluginHost,
    source: &AttachmentSourceDescriptor,
    method: &str,
    params: Value,
) -> Result<Value, AttachmentError> {
    host.call_rpc(&source.plugin, method, params, Some(ATTACHMENT_RPC_TIMEOUT)).await.map_err(
        |err| {
            AttachmentError::new(
                AttachmentErrorCode::Unavailable,
                "plugin_unavailable",
                format!("Attachment source '{}' is unavailable: {err}", source.key),
            )
        },
    )
}

pub(crate) async fn list_source_items(
    host: &PluginHost,
    source: &AttachmentSourceDescriptor,
    path: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
) -> Result<Value, AttachmentError> {
    let params = json!({
        "source_id": source.id,
        "path": path,
        "query": query,
        "limit": limit,
    });
    let raw_val = call_source_rpc(host, source, METHOD_ATTACHMENTS_LIST, params).await?;
    let parsed: RpcListResponse = serde_json::from_value(raw_val).map_err(|err| {
        AttachmentError::new(
            AttachmentErrorCode::Unavailable,
            "invalid_plugin_response",
            format!("Attachment source '{}' returned an invalid listing: {err}", source.key),
        )
    })?;
    if !parsed.ok {
        return Err(AttachmentError::from_rpc(
            parsed.error,
            format!("Could not list items from '{}'.", source.key),
        ));
    }
    Ok(json!({
        "ok": true,
        "source": source.key,
        "path": parsed.path,
        "parentPath": parsed.parent_path,
        "items": parsed.items,
        "truncated": parsed.truncated,
    }))
}

pub(crate) fn decode_rpc_attachment(
    source: &AttachmentSourceDescriptor,
    raw_val: Value,
) -> Result<DecodedAttachment, AttachmentError> {
    let parsed: RpcDataResponse = serde_json::from_value(raw_val).map_err(|err| {
        AttachmentError::new(
            AttachmentErrorCode::Unavailable,
            "invalid_plugin_response",
            format!("Attachment source '{}' returned an invalid response: {err}", source.key),
        )
    })?;
    if !parsed.ok {
        return Err(AttachmentError::from_rpc(
            parsed.error,
            format!("Attachment source '{}' rejected the request.", source.key),
        ));
    }
    let Some(att) = parsed.attachment else {
        return Err(AttachmentError::new(
            AttachmentErrorCode::Unavailable,
            "invalid_plugin_response",
            format!("Attachment source '{}' returned no attachment payload.", source.key),
        ));
    };
    let cap = source.max_bytes.min(MAX_RPC_ATTACHMENT_BYTES);
    let max_b64_len = cap.div_ceil(3).saturating_mul(4);
    if att.data_base64.len() > max_b64_len {
        return Err(AttachmentError::new(
            AttachmentErrorCode::TooLarge,
            "too_large",
            format!("Attachment exceeds the {cap}-byte limit."),
        ));
    }
    let data = B64.decode(att.data_base64.as_bytes()).map_err(|_| {
        AttachmentError::new(
            AttachmentErrorCode::Unavailable,
            "invalid_plugin_response",
            format!("Attachment source '{}' returned invalid base64 data.", source.key),
        )
    })?;
    if data.is_empty() {
        return Err(AttachmentError::new(
            AttachmentErrorCode::InvalidRequest,
            "empty_file",
            "Attachment body must not be empty.",
        ));
    }
    if data.len() > cap || att.size_bytes.is_some_and(|n| n > cap) {
        return Err(AttachmentError::new(
            AttachmentErrorCode::TooLarge,
            "too_large",
            format!("Attachment exceeds the {cap}-byte limit."),
        ));
    }
    Ok(DecodedAttachment {
        filename: att.filename,
        mime_type: att.mime_type,
        data,
        path: att.path,
    })
}

pub(crate) async fn read_source_attachment(
    host: &PluginHost,
    source: &AttachmentSourceDescriptor,
    item_id: String,
) -> Result<DecodedAttachment, AttachmentError> {
    let params = json!({
        "source_id": source.id,
        "item_id": item_id,
        "max_bytes": source.max_bytes,
    });
    let raw_val = call_source_rpc(host, source, METHOD_ATTACHMENTS_READ, params).await?;
    decode_rpc_attachment(source, raw_val)
}

/// Validates a non-empty upload against the source's effective RPC cap and returns that cap.
pub(crate) fn validate_upload_bytes(
    source: &AttachmentSourceDescriptor,
    filename: &str,
    bytes: &[u8],
) -> Result<usize, AttachmentError> {
    if bytes.is_empty() {
        return Err(AttachmentError::new(
            AttachmentErrorCode::InvalidRequest,
            "empty_file",
            format!("Cannot attach '{filename}': file is empty."),
        ));
    }
    let cap = source.max_bytes.min(MAX_RPC_ATTACHMENT_BYTES);
    if bytes.len() > cap {
        let limit_label = if cap.is_multiple_of(1024 * 1024) {
            format!("{} MiB", cap / (1024 * 1024))
        } else {
            format!("{cap} bytes")
        };
        return Err(AttachmentError::new(
            AttachmentErrorCode::TooLarge,
            "too_large",
            format!("Cannot attach '{filename}': file exceeds {limit_label} limit."),
        ));
    }
    Ok(cap)
}

pub(crate) async fn upload_source_attachment(
    host: &PluginHost,
    source: &AttachmentSourceDescriptor,
    filename: &str,
    mime_type: Option<String>,
    bytes: &[u8],
    cap: usize,
) -> Result<DecodedAttachment, AttachmentError> {
    let params = json!({
        "source_id": source.id,
        "filename": filename,
        "mime_type": mime_type,
        "data_base64": B64.encode(bytes),
        "max_bytes": cap,
    });
    let raw_val = call_source_rpc(host, source, METHOD_ATTACHMENTS_UPLOAD, params).await?;
    decode_rpc_attachment(source, raw_val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_source(max_bytes: usize) -> AttachmentSourceDescriptor {
        AttachmentSourceDescriptor {
            key: "notes:snippets".into(),
            plugin: "notes".into(),
            id: "snippets".into(),
            label: "Snippets".into(),
            description: None,
            icon: "code".into(),
            group: None,
            browse: true,
            upload: true,
            accept: None,
            max_bytes,
            order: 10,
        }
    }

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
        assert_eq!(parsed[0].max_bytes, MAX_RPC_ATTACHMENT_BYTES);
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

    #[test]
    fn decodes_rpc_attachment_and_enforces_caps_and_upload_validation() {
        let src = sample_source(4);
        let ok = decode_rpc_attachment(
            &src,
            json!({
                "ok": true,
                "attachment": {
                    "filename": "a.txt",
                    "mime_type": "text/plain",
                    "size_bytes": 4,
                    "data_base64": B64.encode(b"abcd"),
                    "path": "dir/a.txt",
                }
            }),
        )
        .unwrap();
        assert_eq!(ok.data, b"abcd");
        assert_eq!(ok.path.as_deref(), Some("dir/a.txt"));

        // Rejected RPC with blank message falls back; missing error maps to rpc_error.
        let blank = decode_rpc_attachment(
            &src,
            json!({
                "ok": false,
                "error": { "code": "forbidden", "reason": "denied", "message": "  " },
            }),
        )
        .unwrap_err();
        assert_eq!(blank.code, AttachmentErrorCode::Forbidden);
        assert_eq!(blank.reason.as_deref(), Some("denied"));
        assert_eq!(blank.message, "Attachment source 'notes:snippets' rejected the request.");
        let missing_err = decode_rpc_attachment(&src, json!({ "ok": false })).unwrap_err();
        assert_eq!(missing_err.code, AttachmentErrorCode::Unavailable);
        assert_eq!(missing_err.reason.as_deref(), Some("rpc_error"));

        // Missing payload, invalid base64, empty bytes, oversize base64/decoded/declared size.
        assert_eq!(
            decode_rpc_attachment(&src, json!({ "ok": true })).unwrap_err().reason.as_deref(),
            Some("invalid_plugin_response")
        );
        for (b64, declared, want_reason) in [
            ("!!!", None, "invalid_plugin_response"),
            ("", None, "empty_file"),
            ("AAAAAAAAA", None, "too_large"),
            (&B64.encode(b"abcde"), None, "too_large"),
            (&B64.encode(b"ab"), Some(5), "too_large"),
        ] {
            let err = decode_rpc_attachment(
                &src,
                json!({
                    "ok": true,
                    "attachment": {
                        "filename": "a.txt",
                        "mime_type": "text/plain",
                        "size_bytes": declared,
                        "data_base64": b64,
                    }
                }),
            )
            .unwrap_err();
            assert_eq!(err.reason.as_deref(), Some(want_reason), "b64={b64} declared={declared:?}");
        }

        // Unclamped descriptor max_bytes is still bounded by the 2 MiB RPC cap.
        let huge_src = sample_source(usize::MAX);
        assert_eq!(
            validate_upload_bytes(&huge_src, "a.txt", b"x").unwrap(),
            MAX_RPC_ATTACHMENT_BYTES
        );
        let over_rpc = vec![b'x'; MAX_RPC_ATTACHMENT_BYTES + 1];
        assert_eq!(
            validate_upload_bytes(&huge_src, "big.txt", &over_rpc).unwrap_err().message,
            "Cannot attach 'big.txt': file exceeds 2 MiB limit."
        );
        assert_eq!(
            validate_upload_bytes(&src, "tiny.txt", b"abcde").unwrap_err().message,
            "Cannot attach 'tiny.txt': file exceeds 4 bytes limit."
        );
        assert_eq!(
            validate_upload_bytes(&src, "empty.txt", b"").unwrap_err().reason.as_deref(),
            Some("empty_file")
        );
        let over_declared = decode_rpc_attachment(
            &huge_src,
            json!({
                "ok": true,
                "attachment": {
                    "filename": "a.txt",
                    "mime_type": "text/plain",
                    "size_bytes": MAX_RPC_ATTACHMENT_BYTES + 1,
                    "data_base64": B64.encode(b"x"),
                }
            }),
        )
        .unwrap_err();
        assert_eq!(
            over_declared.message,
            format!("Attachment exceeds the {MAX_RPC_ATTACHMENT_BYTES}-byte limit.")
        );
    }
}

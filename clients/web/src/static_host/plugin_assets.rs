use super::{
    build_probe_json, build_version_json, has_bad_percent_escape, if_none_match_weak,
    lookup_embedded, lookup_pair, proxy, serve_bytes_cached, weak_etag, HostState, Lookup,
    StaticFeedbackMeta, StaticUiHostError, JSON_MIME, MAX_DOC_BYTES, MAX_DISK_ETAG_CACHE,
};
use crate::asset_pack::{
    compute_asset_manifest_hash, is_racy_mtime, is_sha16, map_logical_ui_path_to_disk,
    pack_plugin_esm_chunks, parse_strict_prefixed_path, read_confined_file_checked,
    stat_confined_file, strict_asset_mime, AssetManifest, AssetManifestEntry,
    EmbeddedPluginAssetPack, MvpPluginOmniboxManifest, UiCssBundleKind, MAX_UI_ASSET_BYTES,
    UI_CSS_BUNDLE_LOGICAL,
};
use crate::config::host_io::plugin_spec_from_manifest_toml;
use crate::settings::prefix_base_path;
use crate::surface_verify::is_taint_safe_capability;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::pkg::{
    has_proto_key, is_forbidden_sandboxed_capability, is_proto_segment, is_valid_capability_scope,
    is_wildcard_scope, plugin_block_prefix, validate_ui_write_scope, TrustRing, PARADIGM_FRAME_V1,
    PARADIGM_MCP_APP, PARADIGM_MODULE_V1,
};
use impromptu_core::plugin::{is_spec_enabled_in_config, is_valid_plugin_ident, PluginPolicyConfig};
use impromptu_core::redact::redact_secrets;
use impromptu_ui_manifest::arch_pages::{
    contracts_declare_ui_shell, is_valid_page_id, parse_plugin_pages_isolated_with_role,
    validate_aux_spec_ref_path, MvpPageAuxParadigm, MvpPageMode, MvpPluginPageDecl,
    UiPageOwnerRole, SHELL_RESERVED_PAGE_IDS,
};
use impromptu_ui_manifest::blocks::{
    parse_ui_blocks_toml, BlockKindDecl, TrustRing as ManifestTrustRing,
};
use impromptu_ui_manifest::shortcuts::{
    extract_ui_command_doors, find_sacred_platform, is_bare_single_stroke_chord,
    parse_canonical_chord, parse_plugin_shortcuts_isolated, parse_when, plugin_owns_prefix,
    plugin_precedence_key, resolve_plugin_shortcut_sets, validate_owned_command_id,
    validate_shortcut_args, validate_when_namespace, when_entails_own_scope, MvpPluginShortcutDecl,
    PluginShortcutSet, ShortcutDoor, ShortcutPlatform, MAX_SHORTCUTS_PER_PLUGIN,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

/// First-party `[ui.capabilities]` capability gating `Permissions-Policy: microphone=(self)` on
/// top-level shell responses (never permitted on non-`Ring1` packages or `<imp-frame>` documents).
pub const UI_CAPABILITY_MICROPHONE: &str = "microphone";

/// Returns `true` strictly when a first-party (`Ring1a`/`Ring1b`) plugin declares `microphone`.
pub(crate) fn first_party_capabilities_grant_microphone(
    ring: TrustRing,
    capabilities: &[String],
) -> bool {
    ring.is_first_party_plugin() && capabilities.iter().any(|c| c == UI_CAPABILITY_MICROPHONE)
}

#[derive(Debug, Clone)]
pub(super) struct ValidatedPluginEntry {
    pub(super) ring: TrustRing,
    pub(super) tainted: bool,
    pub(super) grants_microphone: bool,
}

#[derive(Debug, Default)]
pub(super) struct ValidatedMvpPlugins {
    pub(super) enabled: BTreeMap<(String, String), ValidatedPluginEntry>,
    pub(super) disabled: BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct EmbeddedRing1PackMeta {
    pub(super) ui_shell: bool,
    pub(super) frame_only: bool,
    pub(super) toml_sha256: Option<String>,
    pub(super) entry_rel: Option<String>,
    pub(super) boot_rel: Option<String>,
    pub(super) layout_rel: Option<String>,
    pub(super) style_rels: Option<Vec<String>>,
    pub(super) omnibox: MvpPluginOmniboxManifest,
    pub(super) capabilities: Vec<String>,
    pub(super) grants_microphone: bool,
    pub(super) blocks: Vec<BlockKindDecl>,
    pub(super) layouts: Vec<MvpPluginLayoutDecl>,
    pub(super) pages: Vec<MvpPluginPageDecl>,
    pub(super) shortcuts: Vec<MvpPluginShortcutDecl>,
    pub(super) attachment_sources: Vec<AttachmentSourceDescriptor>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedPluginEsmPack {
    pub(super) raw_sha16: String,
    pub(super) packed_sha16: String,
    pub(super) chunks: BTreeMap<String, (Bytes, HeaderValue)>,
    pub(super) inlined: BTreeSet<String>,
}

impl CachedPluginEsmPack {
    fn filter_asset_files(
        &self,
        files: Vec<String>,
        meta: Option<&EmbeddedRing1PackMeta>,
    ) -> Vec<String> {
        let mut out: Vec<String> = files
            .into_iter()
            .filter(|f| {
                !self.inlined.contains(f)
                    || self.chunks.contains_key(f)
                    || meta.is_some_and(|m| {
                        m.pages.iter().any(|p| p.frame_entry.as_deref() == Some(f.as_str()))
                    })
            })
            .collect();
        for k in self.chunks.keys() {
            if !out.iter().any(|f| f == k) {
                out.push(k.clone());
            }
        }
        out
    }
}

fn build_plugin_esm_pack(
    name: &str,
    raw_sha16: &str,
    dist_sources: &BTreeMap<String, String>,
) -> Option<Arc<CachedPluginEsmPack>> {
    if dist_sources.len() < 2 {
        return None;
    }
    let refs: BTreeMap<String, &str> = dist_sources
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str()))
        .collect();
    let plan = match pack_plugin_esm_chunks(raw_sha16, &refs) {
        Ok(Some(p)) => p,
        Ok(None) => return None,
        Err(err) => {
            eprintln!("[impromptu-ui] plugin '{name}' esm pack fallback: {err}");
            return None;
        }
    };
    let mut chunks = BTreeMap::new();
    for (rel, ch) in plan.chunks {
        if (ch.bytes.len() as u64) > MAX_UI_ASSET_BYTES {
            return None;
        }
        let etag = weak_etag(&ch.bytes)?;
        chunks.insert(rel, (Bytes::from(ch.bytes), etag));
    }
    Some(Arc::new(CachedPluginEsmPack {
        raw_sha16: raw_sha16.to_string(),
        packed_sha16: plan.packed_sha16,
        chunks,
        inlined: plan.inlined,
    }))
}

fn pack_overlaid_plugin(
    state: &HostState,
    name: &str,
    base_sha: &str,
    sha16: &str,
    all_files: &BTreeSet<String>,
    disk_files: &HashMap<String, OverlayFileRef>,
) -> Option<Arc<CachedPluginEsmPack>> {
    let mut dist_sources = BTreeMap::new();
    for rel in all_files {
        if !(rel.starts_with("ui/dist/") && (rel.ends_with(".js") || rel.ends_with(".mjs"))) {
            continue;
        }
        if let Some(fref) = disk_files.get(rel) {
            let refs: Vec<&str> = fref.segs.iter().map(String::as_str).collect();
            let data = read_confined_file_checked(&fref.base_dir, &refs, MAX_UI_ASSET_BYTES).ok()??;
            if hex::encode(Sha256::digest(&data)) != fref.sha256 {
                return None;
            }
            dist_sources.insert(rel.clone(), String::from_utf8(data).ok()?);
        } else {
            let (b, _) = state.embedded.get(&format!("plugin-assets/{name}/{base_sha}/{rel}"))?;
            dist_sources.insert(rel.clone(), std::str::from_utf8(b).ok()?.to_string());
        }
    }
    build_plugin_esm_pack(name, sha16, &dist_sources)
}

pub(super) fn lookup_embedded_plugin_asset(
    state: &HostState,
    plugin: &str,
    sha16: &str,
    tail: &str,
    cond: Option<&HeaderMap>,
    for_frame: bool,
) -> Lookup {
    let key = (plugin.to_string(), sha16.to_string());
    if let Some(pack) = state.embedded_packed_plugins.get(&key) {
        if !for_frame {
            if let Some((bytes, etag)) = pack.chunks.get(tail) {
                return lookup_pair(bytes, etag, cond);
            }
        }
        let raw_key = format!("plugin-assets/{plugin}/{}/{tail}", pack.raw_sha16);
        return lookup_embedded(state, &raw_key, cond);
    }
    Lookup::Absent
}

#[derive(Debug, Clone, Default)]
pub(super) struct EmbeddedPackState {
    pub(super) metas: BTreeMap<(String, String), EmbeddedRing1PackMeta>,
    /// Keyed by `(plugin, packed_sha16)` for first-party Ring-1a packs with `>= 2` eager modules.
    pub(super) packed_plugins: BTreeMap<(String, String), Arc<CachedPluginEsmPack>>,
    /// Keyed by `(plugin, raw_sha16)` -> `packed_sha16`.
    pub(super) packed_by_raw: BTreeMap<(String, String), String>,
    pub(super) manifest_only_attachment_sources: BTreeMap<String, Vec<AttachmentSourceDescriptor>>,
    pub(super) manifest_only_toml_sha256: BTreeMap<String, String>,
    pub(super) disabled: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub(super) struct EmbeddedPlugins {
    pub(super) ring1: BTreeSet<(String, String)>,
    pub(super) ring1_microphone: BTreeSet<(String, String)>,
    pub(super) sandboxed: BTreeMap<(String, String), ValidatedPluginEntry>,
    pub(super) disabled: BTreeSet<String>,
}

fn clean_pack_rel_path(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.starts_with('/') || raw.ends_with('/') {
        return None;
    }
    parse_strict_prefixed_path(&format!("/{raw}"), "/")
        .map(|v| v.join("/"))
        .filter(|joined| joined == raw)
}

fn compute_pack_tree_sha16(files: &BTreeMap<String, Bytes>) -> String {
    let digests: BTreeMap<String, (String, usize)> = files
        .iter()
        .map(|(rel, bytes)| (rel.clone(), (hex::encode(Sha256::digest(bytes)), bytes.len())))
        .collect();
    compute_pack_digest_sha16(&digests)
}

fn parse_string_vec(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    ctx: &str,
) -> Result<Vec<String>, String> {
    let Some(val) = obj.get(key).filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| format!("{ctx}.{key} must be an array"))?;
    arr.iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("{ctx}.{key} items must be strings"))
        })
        .collect()
}

const MAX_ICON_LEN: usize = 32;
const MAX_SOURCE_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_SOURCE_ICON: &str = "file";
const DEFAULT_SOURCE_ORDER: i32 = 100;
const MAX_SOURCE_ID_LEN: usize = 64;
const MAX_SOURCE_LABEL_LEN: usize = 80;
const MAX_SOURCE_DESC_LEN: usize = 240;

const fn default_true() -> bool {
    true
}

const fn default_source_order() -> i32 {
    DEFAULT_SOURCE_ORDER
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MvpPluginLayoutDecl {
    pub(super) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) args: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) requires_plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) icon: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AttachmentSourceDescriptor {
    pub(super) key: String,
    pub(super) plugin: String,
    pub(super) id: String,
    pub(super) label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) description: Option<String>,
    pub(super) icon: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) group: Option<String>,
    pub(super) browse: bool,
    pub(super) upload: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) accept: Option<String>,
    pub(super) max_bytes: usize,
    pub(super) order: i32,
}

#[derive(Default, Deserialize)]
struct TomlPluginLayout {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Option<serde_json::Value>,
    #[serde(default)]
    requires_plugin: Option<String>,
    #[serde(default)]
    icon: Option<String>,
}

#[derive(Deserialize)]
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
    #[serde(default = "default_source_order")]
    order: i32,
}

fn clean_opt_str(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn is_valid_icon_slug(raw: &str) -> bool {
    let b = raw.as_bytes();
    matches!(b.first(), Some(b'a'..=b'z'))
        && b.len() <= MAX_ICON_LEN
        && b[1..].iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn is_valid_source_ident(raw: &str) -> bool {
    let b = raw.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_SOURCE_ID_LEN
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn is_read_only_aux_capability(cap: &str, deny_wildcard: bool) -> bool {
    if deny_wildcard && (cap.ends_with(":*") || is_wildcard_scope(cap)) {
        return false;
    }
    is_taint_safe_capability(cap)
}

fn emit_manifest_warnings(warnings: Vec<String>) {
    for w in warnings {
        eprintln!("{}", redact_secrets(&w));
    }
}

fn parse_layouts(
    plugin: &str,
    doc: &serde_json::Value,
    ui: Option<&serde_json::Map<String, serde_json::Value>>,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginLayoutDecl> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (section, val) in [
        ("[[layouts]]", doc.get("layouts")),
        ("[[ui.layouts]]", ui.and_then(|u| u.get("layouts"))),
    ] {
        let Some(v) = val.filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(items) = v.as_array() else {
            warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' {section} in plugin.toml ignored: must be an array of tables"
            ));
            continue;
        };
        for (idx, raw_item) in items.iter().enumerate() {
            let item = match serde_json::from_value::<TomlPluginLayout>(raw_item.clone()) {
                Ok(it) => it,
                Err(err) => {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' invalid {section}[{idx}] in plugin.toml ignored: {err}"
                    ));
                    continue;
                }
            };
            let Some(id) = clean_opt_str(item.id).or_else(|| clean_opt_str(item.name)) else {
                warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{plugin}' invalid {section}[{idx}] in plugin.toml ignored: missing non-empty id"
                ));
                continue;
            };
            if !seen.insert(id.to_ascii_lowercase()) {
                warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{plugin}' duplicate {section} id '{id}' in plugin.toml ignored"
                ));
                continue;
            }
            let args = match item.args {
                Some(v) if v.is_object() && !has_proto_key(&v, 0) => Some(v),
                Some(_) => {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' {section} '{id}' args ignored: must be a plain object without prototype keys"
                    ));
                    None
                }
                None => None,
            };
            out.push(MvpPluginLayoutDecl {
                id,
                title: clean_opt_str(item.title),
                description: clean_opt_str(item.description),
                command: clean_opt_str(item.command),
                args,
                requires_plugin: clean_opt_str(item.requires_plugin),
                icon: clean_opt_str(item.icon),
            });
        }
    }
    out
}

fn parse_attachment_sources(
    plugin: &str,
    ui: &serde_json::Map<String, serde_json::Value>,
    warnings: &mut Vec<String>,
) -> Vec<AttachmentSourceDescriptor> {
    let Some(val) = ui.get("attachment_sources").filter(|v| !v.is_null()) else {
        return Vec::new();
    };
    let Some(arr) = val.as_array() else {
        warnings.push(format!(
            "[impromptu-ui] warning: plugin '{plugin}' [[ui.attachment_sources]] in plugin.toml ignored: must be an array of tables"
        ));
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = BTreeSet::new();
    for (idx, item) in arr.iter().enumerate() {
        let mut warn = |reason: &str| {
            warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' invalid [[ui.attachment_sources]][{idx}] in plugin.toml ignored: {reason}"
            ));
        };
        let raw = match serde_json::from_value::<TomlAttachmentSource>(item.clone()) {
            Ok(r) => r,
            Err(err) => {
                warn(&err.to_string());
                continue;
            }
        };
        let id = raw.id.trim().to_string();
        if !is_valid_source_ident(&id) {
            warn("invalid id");
            continue;
        }
        if !seen.insert(id.to_ascii_lowercase()) {
            warn(&format!("duplicate id '{id}'"));
            continue;
        }
        let label = raw.label.trim().to_string();
        if label.is_empty() || label.chars().count() > MAX_SOURCE_LABEL_LEN {
            warn("label must be non-empty and within length limit");
            continue;
        }
        let description = clean_opt_str(raw.description);
        if description.as_ref().is_some_and(|d| d.chars().count() > MAX_SOURCE_DESC_LEN) {
            warn("description exceeds length limit");
            continue;
        }
        if !raw.browse && !raw.upload {
            warn("at least one of browse or upload must be true");
            continue;
        }
        let icon = match clean_opt_str(raw.icon) {
            Some(ic) if is_valid_icon_slug(&ic) => ic,
            Some(_) => {
                warn("invalid icon slug");
                continue;
            }
            None => DEFAULT_SOURCE_ICON.to_string(),
        };
        let group = match clean_opt_str(raw.group) {
            Some(g) if is_valid_plugin_ident(&g) => Some(g),
            Some(_) => {
                warn("invalid group identifier");
                continue;
            }
            None => None,
        };
        let max_bytes = match raw.max_bytes {
            Some(0) => {
                warn("max_bytes must be positive");
                continue;
            }
            Some(n) => n.min(MAX_SOURCE_ATTACHMENT_BYTES),
            None => MAX_SOURCE_ATTACHMENT_BYTES,
        };
        let accept = clean_opt_str(raw.accept);
        out.push(AttachmentSourceDescriptor {
            key: format!("{plugin}:{id}"),
            plugin: plugin.to_string(),
            id,
            label,
            description,
            icon,
            group,
            browse: raw.browse,
            upload: raw.upload,
            accept,
            max_bytes,
            order: raw.order,
        });
    }
    out
}

fn stamp_first_party_page_aux_provenance(
    pages: &mut [MvpPluginPageDecl],
    blocks: &[BlockKindDecl],
) {
    for page in pages.iter_mut() {
        let fallback_block = page.widget.as_deref();
        page.aux_views.retain_mut(|aux| {
            let eff_tainted = aux.tainted;
            if eff_tainted && aux.paradigm == MvpPageAuxParadigm::ImpModuleV1 {
                return false;
            }
            let mut caps = BTreeSet::new();
            caps.insert("ui.read".to_string());
            let blk = aux
                .block
                .as_deref()
                .or(fallback_block)
                .and_then(|kind| blocks.iter().find(|b| b.kind == kind));
            let source_caps = match blk {
                Some(b) => b.capabilities.capabilities.as_slice(),
                None => aux.capabilities.as_slice(),
            };
            for c in source_caps {
                if is_read_only_aux_capability(c, eff_tainted) {
                    caps.insert(c.clone());
                }
            }
            aux.capabilities = caps.into_iter().collect();
            true
        });
    }
}

fn bind_pages_to_files(
    plugin: &str,
    pages: &[MvpPluginPageDecl],
    pbase: &str,
    has_entry: bool,
    files: &[String],
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginPageDecl> {
    let has_file = |rel: &str| files.binary_search_by(|f| f.as_str().cmp(rel)).is_ok();
    let mut out = Vec::with_capacity(pages.len());
    for page in pages {
        let mut bound = page.clone();
        match bound.mode {
            MvpPageMode::Module => {
                if !has_entry {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: mode = \"module\" requires a main-frame JS entry",
                        bound.id
                    ));
                    continue;
                }
            }
            MvpPageMode::Frame => {
                let Some(fe) = bound.frame_entry.take() else {
                    continue;
                };
                if !has_file(&fe) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: frame_entry '{fe}' missing from verified asset tree",
                        bound.id
                    ));
                    continue;
                }
                bound.frame_url = Some(format!("{pbase}/{fe}"));
                if let Some(dfe) = bound.detail_frame_entry.take() {
                    if !has_file(&dfe) {
                        warnings.push(format!(
                            "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: detail_frame_entry '{dfe}' missing from verified asset tree",
                            bound.id
                        ));
                        continue;
                    }
                    bound.detail_frame_url = Some(format!("{pbase}/{dfe}"));
                }
            }
        }
        let page_id = bound.id.clone();
        bound.aux_views.retain_mut(|aux| match aux.paradigm {
            MvpPageAuxParadigm::ImpModuleV1 => {
                if !has_entry {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{page_id}' aux_views '{}' ignored: imp.module@1 requires a main-frame JS entry",
                        aux.id
                    ));
                    return false;
                }
                true
            }
            MvpPageAuxParadigm::ImpViewV1 | MvpPageAuxParadigm::ImpDocV1 => {
                let Some(sr) = aux.spec_ref.as_deref() else {
                    return false;
                };
                let key = if has_file(sr) {
                    Some(sr)
                } else {
                    sr.strip_prefix("assets/").filter(|k| has_file(k))
                };
                let Some(k) = key else {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{page_id}' aux_views '{}' ignored: spec_ref '{sr}' missing from verified asset tree",
                        aux.id
                    ));
                    return false;
                };
                aux.spec_url = Some(format!("{pbase}/{k}"));
                true
            }
        });
        out.push(bound);
    }
    out
}

fn resolve_page_collisions(
    entries: &mut [(String, bool, Vec<MvpPluginPageDecl>)],
    warnings: &mut Vec<String>,
) {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| {
        plugin_precedence_key(&entries[a].0, true, entries[a].1)
            .cmp(&plugin_precedence_key(&entries[b].0, true, entries[b].1))
    });

    let mut claimed_ids: HashMap<String, String> = HashMap::new();
    for &idx in &order {
        let plugin = entries[idx].0.clone();
        entries[idx].2.retain(|pg| {
            if let Some(winner) = claimed_ids.get(&pg.id) {
                warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] id '{}' ignored (owned by '{winner}')",
                    pg.id
                ));
                false
            } else {
                claimed_ids.insert(pg.id.clone(), plugin.clone());
                true
            }
        });
    }
    for &idx in &order {
        let plugin = entries[idx].0.clone();
        for pg in &mut entries[idx].2 {
            let page_id = pg.id.clone();
            pg.aliases.retain(|al| {
                if let Some(winner) = claimed_ids.get(&al.id) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] alias '{}' on page '{page_id}' ignored (owned by '{winner}')",
                        al.id
                    ));
                    false
                } else {
                    claimed_ids.insert(al.id.clone(), plugin.clone());
                    true
                }
            });
        }
    }
    let mut claimed_slashes: HashMap<String, String> = HashMap::new();
    for &idx in &order {
        let plugin = entries[idx].0.clone();
        for pg in &mut entries[idx].2 {
            if let Some(ref sl) = pg.slash {
                if let Some(winner) = claimed_slashes.get(sl) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] slash '{sl}' on page '{}' ignored (owned by '{winner}')",
                        pg.id
                    ));
                    pg.slash = None;
                    pg.slash_arg_param = None;
                } else {
                    claimed_slashes.insert(sl.clone(), plugin.clone());
                }
            }
        }
    }
    for &idx in &order {
        let plugin = entries[idx].0.clone();
        for pg in &mut entries[idx].2 {
            let page_id = pg.id.clone();
            for al in &mut pg.aliases {
                if let Some(ref sl) = al.slash {
                    if let Some(winner) = claimed_slashes.get(sl) {
                        warnings.push(format!(
                            "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] slash '{sl}' on page '{page_id}' alias '{}' ignored (owned by '{winner}')",
                            al.id
                        ));
                        al.slash = None;
                        al.slash_arg_param = None;
                    } else {
                        claimed_slashes.insert(sl.clone(), plugin.clone());
                    }
                }
            }
        }
    }
}

fn parse_ring1_pack_meta<V>(
    name: &str,
    raw_toml: &str,
    files: &BTreeMap<String, V>,
) -> Result<EmbeddedRing1PackMeta, String> {
    let doc: serde_json::Value = parse_toml_str(raw_toml)
        .map_err(|e| format!("plugin '{name}' invalid plugin.toml: {}", redact_secrets(&e)))?;
    let declared_name = doc
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("plugin '{name}' plugin.toml missing string 'name'"))?;
    if declared_name != name {
        return Err(format!(
            "plugin '{name}' plugin.toml declares mismatched name '{declared_name}'"
        ));
    }
    let contracts: BTreeMap<String, u32> = match doc.get("contracts").filter(|v| !v.is_null()) {
        None => BTreeMap::new(),
        Some(val) => serde_json::from_value(val.clone()).map_err(|e| {
            format!("plugin '{name}' invalid [contracts] in plugin.toml: {}", redact_secrets(&e.to_string()))
        })?,
    };
    let ui_shell = contracts_declare_ui_shell(&contracts);
    let mut meta = EmbeddedRing1PackMeta {
        ui_shell,
        toml_sha256: Some(hex::encode(Sha256::digest(raw_toml.as_bytes()))),
        ..Default::default()
    };
    let ui_opt = match doc.get("ui").filter(|v| !v.is_null()) {
        None => None,
        Some(ui_val) => Some(
            ui_val
                .as_object()
                .ok_or_else(|| format!("plugin '{name}' [ui] must be a table"))?,
        ),
    };
    let mut warnings = Vec::new();
    meta.layouts = parse_layouts(name, &doc, ui_opt, &mut warnings);
    if let Some(ui) = ui_opt {
        for (field, slot) in [("entry", &mut meta.entry_rel), ("boot", &mut meta.boot_rel)] {
            if let Some(val) = ui.get(field).filter(|v| !v.is_null()) {
                let raw = val
                    .as_str()
                    .ok_or_else(|| format!("plugin '{name}' [ui].{field} must be a string"))?;
                let rel = clean_pack_rel_path(raw)
                    .filter(|r| (r.ends_with(".js") || r.ends_with(".mjs")) && files.contains_key(r))
                    .ok_or_else(|| {
                        format!("plugin '{name}' [ui].{field} '{raw}' missing or not a confined JS module")
                    })?;
                *slot = Some(rel);
            }
        }
        if let Some(val) = ui.get("layout").filter(|v| !v.is_null()) {
            let raw = val
                .as_str()
                .ok_or_else(|| format!("plugin '{name}' [ui].layout must be a string"))?;
            let rel = clean_pack_rel_path(raw)
                .filter(|r| r.ends_with(".json") && files.contains_key(r))
                .ok_or_else(|| {
                    format!("plugin '{name}' [ui].layout '{raw}' missing or not a confined JSON asset")
                })?;
            meta.layout_rel = Some(rel);
        }
        if ui.get("styles").is_some_and(|v| !v.is_null()) {
            let raw_styles = parse_string_vec(ui, "styles", &format!("plugin '{name}' [ui]"))?;
            let mut styles = Vec::with_capacity(raw_styles.len());
            for raw in raw_styles {
                let rel = clean_pack_rel_path(&raw)
                    .filter(|r| r.ends_with(".css") && files.contains_key(r))
                    .ok_or_else(|| {
                        format!("plugin '{name}' [ui].styles '{raw}' missing or not a confined CSS asset")
                    })?;
                styles.push(rel);
            }
            meta.style_rels = Some(styles);
        }
        if let Some(omni_val) = ui.get("omnibox").filter(|v| !v.is_null()) {
            let omni = omni_val
                .as_object()
                .ok_or_else(|| format!("plugin '{name}' [ui.omnibox] must be a table"))?;
            let ctx = format!("plugin '{name}' [ui.omnibox]");
            meta.omnibox = MvpPluginOmniboxManifest {
                enabled: parse_optional_bool(omni.get("enabled"), &format!("{ctx}.enabled"))?,
                node_tags: parse_string_vec(omni, "node_tags", &ctx)?,
                exclude_tags: parse_string_vec(omni, "exclude_tags", &ctx)?,
                exclude_tag_prefixes: parse_string_vec(omni, "exclude_tag_prefixes", &ctx)?,
            };
        }
        if let Some(caps_val) = ui.get("capabilities").filter(|v| !v.is_null()) {
            let caps_obj = caps_val
                .as_object()
                .ok_or_else(|| format!("plugin '{name}' [ui.capabilities] must be a table"))?;
            let caps = parse_string_vec(
                caps_obj,
                "capabilities",
                &format!("plugin '{name}' [ui.capabilities]"),
            )?;
            for cap in &caps {
                if !is_valid_capability_scope(cap) {
                    return Err(format!(
                        "plugin '{name}' [ui.capabilities] has invalid capability '{cap}'"
                    ));
                }
            }
            meta.grants_microphone =
                first_party_capabilities_grant_microphone(TrustRing::Ring1a, &caps);
            meta.capabilities = caps;
        }
        let mut rep_has_module = false;
        let mut rep_has_frame = false;
        if ui.get("blocks").is_some_and(|v| !v.is_null())
            || ui.get("widgets").is_some_and(|v| !v.is_null())
        {
            let blocks = parse_ui_blocks_toml(name, raw_toml, ManifestTrustRing::Ring1a).map_err(
                |errs| {
                    let detail = errs
                        .into_iter()
                        .map(|e| format!("{}: {}", e.path, e.message))
                        .collect::<Vec<_>>()
                        .join("; ");
                    format!(
                        "plugin '{name}' invalid [[ui.blocks]]: {}",
                        redact_secrets(&detail)
                    )
                },
            )?;
            let mut module_entry_fallback: Option<String> = None;
            for b in &blocks {
                for r in &b.representations {
                    match r.paradigm.as_str() {
                        PARADIGM_MODULE_V1 => {
                            rep_has_module = true;
                            if module_entry_fallback.is_none() {
                                if let Some(rel) = r
                                    .entry
                                    .as_deref()
                                    .and_then(clean_pack_rel_path)
                                    .filter(|rel| {
                                        (rel.ends_with(".js") || rel.ends_with(".mjs"))
                                            && files.contains_key(rel)
                                    })
                                {
                                    module_entry_fallback = Some(rel);
                                }
                            }
                        }
                        PARADIGM_FRAME_V1 => rep_has_frame = true,
                        _ => {}
                    }
                }
            }
            if meta.entry_rel.is_none() {
                meta.entry_rel = module_entry_fallback;
            }
            meta.blocks = blocks;
        }
        if let Some(pages_val) = ui.get("pages").filter(|v| !v.is_null()) {
            match pages_val.as_array() {
                Some(raw_pages) => {
                    let mut pages = parse_plugin_pages_isolated_with_role(
                        name,
                        "plugin.toml",
                        UiPageOwnerRole::from_ui_shell(meta.ui_shell),
                        raw_pages.clone(),
                        &mut warnings,
                    );
                    stamp_first_party_page_aux_provenance(&mut pages, &meta.blocks);
                    meta.pages = pages;
                }
                None => warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{name}' [[ui.pages]] in plugin.toml ignored: must be an array of tables"
                )),
            }
        }
        // Frame-only first-party packs (no `imp.module@1` blocks or `mode = "module"` pages, e.g.
        // `[ui].entry` pointing to a frame script rather than `ui/dist/index.js`) load scripts and
        // stylesheets lazily inside `<imp-frame>`, never into the top-level shell.
        let has_module_page = meta.pages.iter().any(|p| p.mode == MvpPageMode::Module);
        let has_frame_page = meta.pages.iter().any(|p| p.mode == MvpPageMode::Frame);
        if !rep_has_module
            && !has_module_page
            && (rep_has_frame || has_frame_page)
            && meta.entry_rel.as_deref() != Some("ui/dist/index.js")
        {
            meta.frame_only = true;
            meta.entry_rel = None;
            if meta.boot_rel.is_none() {
                meta.style_rels = Some(Vec::new());
            }
        }
        let command_doors = extract_ui_command_doors(ui.get("commands"));
        meta.shortcuts = parse_plugin_shortcuts_isolated(
            name,
            "plugin.toml",
            ui.get("shortcuts").filter(|v| !v.is_null()).cloned(),
            &command_doors,
            &mut warnings,
        );
        meta.attachment_sources = parse_attachment_sources(name, ui, &mut warnings);
    }
    emit_manifest_warnings(warnings);
    Ok(meta)
}

pub(super) fn ingest_embedded_plugin_packs(
    embedded: &mut HashMap<String, (Bytes, HeaderValue)>,
    packs: &[EmbeddedPluginAssetPack],
    enabled_names: &[String],
    disabled_names: &[String],
) -> Result<EmbeddedPackState, StaticUiHostError> {
    let mut state = EmbeddedPackState::default();
    let mut explicit_enabled = BTreeSet::new();
    for name in enabled_names {
        if !is_valid_plugin_ident(name) || is_proto_segment(name) {
            return Err(StaticUiHostError::InvalidConfig(format!(
                "invalid enabled plugin name '{name}'"
            )));
        }
        explicit_enabled.insert(name.clone());
    }
    for name in disabled_names {
        if !is_valid_plugin_ident(name) || is_proto_segment(name) {
            return Err(StaticUiHostError::InvalidConfig(format!(
                "invalid disabled plugin name '{name}'"
            )));
        }
        state.disabled.insert(name.clone());
    }
    let default_policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let mut seen_plugins = BTreeSet::new();
    for pack in packs {
        let name = pack.plugin;
        if !is_valid_plugin_ident(name) || is_proto_segment(name) {
            return Err(StaticUiHostError::InvalidAsset(format!(
                "invalid embedded plugin pack name '{name}'"
            )));
        }
        if !seen_plugins.insert(name) {
            return Err(StaticUiHostError::InvalidAsset(format!(
                "duplicate embedded plugin pack '{name}'"
            )));
        }
        let mut raw_toml: Option<&str> = None;
        let mut files: BTreeMap<String, Bytes> = BTreeMap::new();
        for &(raw_rel, raw_bytes) in pack.assets {
            if raw_rel == "plugin.toml" {
                if raw_toml.is_some() {
                    return Err(StaticUiHostError::InvalidAsset(format!(
                        "plugin '{name}' has duplicate plugin.toml"
                    )));
                }
                let txt = std::str::from_utf8(raw_bytes).map_err(|_| {
                    StaticUiHostError::InvalidAsset(format!(
                        "plugin '{name}' plugin.toml is not valid UTF-8"
                    ))
                })?;
                raw_toml = Some(txt);
                continue;
            }
            let rel = clean_pack_rel_path(raw_rel).ok_or_else(|| {
                StaticUiHostError::InvalidAsset(format!(
                    "plugin '{name}' invalid embedded path '{raw_rel}'"
                ))
            })?;
            if (raw_bytes.len() as u64) > MAX_UI_ASSET_BYTES {
                return Err(StaticUiHostError::InvalidAsset(format!(
                    "plugin '{name}' asset '{rel}' exceeds {MAX_UI_ASSET_BYTES}B"
                )));
            }
            if strict_asset_mime(&rel).is_none() {
                continue;
            }
            if files.insert(rel.clone(), Bytes::from_static(raw_bytes)).is_some() {
                return Err(StaticUiHostError::InvalidAsset(format!(
                    "plugin '{name}' duplicate embedded asset '{rel}'"
                )));
            }
        }
        let enabled = if state.disabled.contains(name) {
            false
        } else if let Some(toml_txt) = raw_toml {
            let spec =
                plugin_spec_from_manifest_toml(name, toml_txt, PathBuf::new(), &default_policy)
                    .map_err(|e| StaticUiHostError::InvalidAsset(redact_secrets(&e)))?;
            explicit_enabled.contains(name) || is_spec_enabled_in_config(&spec, None, None, None)
        } else {
            true
        };
        if !enabled {
            state.disabled.insert(name.to_string());
            continue;
        }
        if files.is_empty() {
            if let Some(toml_txt) = raw_toml {
                let meta = parse_ring1_pack_meta(name, toml_txt, &files)
                    .map_err(StaticUiHostError::InvalidAsset)?;
                if !meta.attachment_sources.is_empty() {
                    if let Some(sha) = meta.toml_sha256 {
                        state.manifest_only_toml_sha256.insert(name.to_string(), sha);
                    }
                    state
                        .manifest_only_attachment_sources
                        .insert(name.to_string(), meta.attachment_sources);
                }
            }
            continue;
        }
        let sha16 = compute_pack_tree_sha16(&files);
        let meta = match raw_toml {
            Some(toml_txt) => parse_ring1_pack_meta(name, toml_txt, &files)
                .map_err(StaticUiHostError::InvalidAsset)?,
            None => EmbeddedRing1PackMeta::default(),
        };
        if !meta.frame_only {
            let mut dist_sources = BTreeMap::new();
            let mut all_utf8 = true;
            for (rel, bytes) in &files {
                if rel.starts_with("ui/dist/") && (rel.ends_with(".js") || rel.ends_with(".mjs")) {
                    match std::str::from_utf8(bytes) {
                        Ok(s) => {
                            dist_sources.insert(rel.clone(), s.to_string());
                        }
                        Err(_) => {
                            all_utf8 = false;
                            break;
                        }
                    }
                }
            }
            if all_utf8 {
                if let Some(packed) = build_plugin_esm_pack(name, &sha16, &dist_sources) {
                    let psha = packed.packed_sha16.clone();
                    state.packed_by_raw.insert((name.to_string(), sha16.clone()), psha.clone());
                    state.packed_plugins.insert((name.to_string(), psha), packed);
                }
            }
        }
        for (rel, bytes) in files {
            let full = format!("plugin-assets/{name}/{sha16}/{rel}");
            let etag = weak_etag(&bytes)
                .ok_or_else(|| StaticUiHostError::InvalidAsset(format!("{full}: bad etag")))?;
            embedded.insert(full, (bytes, etag));
        }
        state.metas.insert((name.to_string(), sha16), meta);
    }
    Ok(state)
}

pub(super) fn collect_embedded_plugins(
    embedded: &HashMap<String, (Bytes, HeaderValue)>,
    base_path: &str,
    pack_state: &EmbeddedPackState,
) -> Result<EmbeddedPlugins, String> {
    let mut keys = BTreeSet::new();
    for k in embedded.keys() {
        if let Some(rest) = k.strip_prefix("plugin-assets/") {
            let mut parts = rest.splitn(3, '/');
            if let (Some(name), Some(sha), Some(_)) = (parts.next(), parts.next(), parts.next()) {
                if is_sha16(sha) && !pack_state.disabled.contains(name) {
                    keys.insert((name.to_string(), sha.to_string()));
                }
            }
        }
    }
    for (name, psha) in pack_state.packed_plugins.keys() {
        if !pack_state.disabled.contains(name) {
            keys.insert((name.clone(), psha.clone()));
        }
    }
    let meta_grants_mic = |k: &(String, String)| {
        pack_state.metas.get(k).is_some_and(|m| m.grants_microphone)
            || pack_state.packed_plugins.get(k).is_some_and(|p| {
                pack_state
                    .metas
                    .get(&(k.0.clone(), p.raw_sha16.clone()))
                    .is_some_and(|m| m.grants_microphone)
            })
    };
    if let Some((emb_mvp, _)) = embedded.get("mvp_plugins.json") {
        let parsed = validate_mvp_plugins_manifest(emb_mvp, &keys, base_path, true)?;
        let mut disabled = parsed.disabled;
        disabled.extend(pack_state.disabled.iter().cloned());
        let mut out = EmbeddedPlugins {
            ring1: BTreeSet::new(),
            ring1_microphone: BTreeSet::new(),
            sandboxed: BTreeMap::new(),
            disabled,
        };
        for (k, p) in parsed.enabled {
            if out.disabled.contains(&k.0) {
                continue;
            }
            if p.ring.is_first_party_plugin() {
                if p.grants_microphone || meta_grants_mic(&k) {
                    out.ring1_microphone.insert(k.clone());
                }
                out.ring1.insert(k);
            } else {
                out.sandboxed.insert(k, p);
            }
        }
        return Ok(out);
    }
    let ring1_microphone = keys.iter().filter(|k| meta_grants_mic(k)).cloned().collect();
    Ok(EmbeddedPlugins {
        ring1: keys,
        ring1_microphone,
        sandboxed: BTreeMap::new(),
        disabled: pack_state.disabled.clone(),
    })
}

fn parse_trust_ring_str(raw: &str) -> Result<TrustRing, String> {
    match raw {
        "ring0" => Ok(TrustRing::Ring0),
        "ring1a" => Ok(TrustRing::Ring1a),
        "ring1b" => Ok(TrustRing::Ring1b),
        "ring2" => Ok(TrustRing::Ring2),
        "ring3a" => Ok(TrustRing::Ring3a),
        "ring3b" => Ok(TrustRing::Ring3b),
        other => Err(format!("unknown trust ring '{other}'")),
    }
}

fn is_executable_plugin_asset(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".wasm")
}

fn validate_sandboxed_scope_list(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    ns_prefix: &str,
    ring: TrustRing,
    tainted: bool,
    is_write: bool,
) -> Result<(), String> {
    let Some(val) = obj.get(key) else {
        return Ok(());
    };
    if val.is_null() {
        return Ok(());
    }
    let arr = val
        .as_array()
        .ok_or_else(|| format!("capabilities.{key} must be an array"))?;
    if is_write && (tainted || ring == TrustRing::Ring3b) && !arr.is_empty() {
        return Err(format!("tainted/{} plugin cannot declare write scopes", ring.as_str()));
    }
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("capabilities.{key} items must be strings"))?;
        if !is_valid_capability_scope(s) || is_wildcard_scope(s) {
            return Err(format!("sandboxed capabilities.{key} rejects wildcard/invalid scope '{s}'"));
        }
        if is_write {
            validate_ui_write_scope(ns_prefix, s, ring).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn parse_optional_bool(val: Option<&serde_json::Value>, field: &str) -> Result<bool, String> {
    match val {
        None | Some(serde_json::Value::Null) => Ok(false),
        Some(serde_json::Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{field} must be a boolean")),
    }
}

fn validate_confined_plugin_url(url: &str, expected_prefix: &str, field: &str) -> Result<(), String> {
    if !url.starts_with(expected_prefix)
        || url.len() <= expected_prefix.len()
        || url.contains("..")
        || url.contains('\\')
        || url.contains("//")
        || url.contains('?')
        || url.contains('#')
        || has_bad_percent_escape(url)
        || url.bytes().any(|b| b <= 0x20 || b >= 0x7f)
    {
        return Err(format!("{field} '{url}' must stay confined under '{expected_prefix}'"));
    }
    Ok(())
}

fn parse_entry_capabilities(
    obj: &serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<Vec<String>, String> {
    let Some(val) = obj.get("capabilities").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = match val {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Object(m) => match m.get("capabilities").filter(|v| !v.is_null()) {
            None => return Ok(Vec::new()),
            Some(v) => v
                .as_array()
                .ok_or_else(|| format!("plugin '{name}'.capabilities.capabilities must be an array"))?,
        },
        _ => return Err(format!("plugin '{name}'.capabilities must be an array or object")),
    };
    let mut caps = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("plugin '{name}'.capabilities items must be strings"))?;
        if !is_valid_capability_scope(s) {
            return Err(format!("plugin '{name}' declares invalid capability '{s}'"));
        }
        caps.push(s.to_string());
    }
    Ok(caps)
}

fn parse_omnibox_enabled(
    val: Option<&serde_json::Value>,
    name: &str,
) -> Result<bool, String> {
    match val {
        None | Some(serde_json::Value::Null) => Ok(false),
        Some(serde_json::Value::Bool(b)) => Ok(*b),
        Some(serde_json::Value::Object(m)) => {
            parse_optional_bool(m.get("enabled"), &format!("plugin '{name}'.omnibox.enabled"))
        }
        Some(_) => Err(format!("plugin '{name}'.omnibox must be a boolean or object")),
    }
}

fn is_disallowed_sandboxed_capability(cap: &str) -> bool {
    !is_valid_capability_scope(cap)
        || is_wildcard_scope(cap)
        || is_forbidden_sandboxed_capability(cap)
        || cap == UI_CAPABILITY_MICROPHONE
}

fn validate_page_urls_and_aux_views(
    pobj: &serde_json::Map<String, serde_json::Value>,
    pfx: &str,
    ctx: &str,
    sandboxed: bool,
) -> Result<(), String> {
    for url_key in ["frameUrl", "detailFrameUrl"] {
        if let Some(val) = pobj.get(url_key).filter(|v| !v.is_null()) {
            let s = val
                .as_str()
                .ok_or_else(|| format!("{ctx} page.{url_key} must be a string"))?;
            validate_confined_plugin_url(s, pfx, &format!("{ctx} page.{url_key}"))?;
        }
    }
    let Some(aux_val) = pobj.get("auxViews").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let aux_arr = aux_val
        .as_array()
        .ok_or_else(|| format!("{ctx} page.auxViews must be an array"))?;
    for aux in aux_arr {
        let aobj = aux
            .as_object()
            .ok_or_else(|| format!("{ctx} page.auxViews entry must be a JSON object"))?;
        let has_spec = aobj.get("specRef").is_some_and(|v| !v.is_null())
            || aobj.get("specUrl").is_some_and(|v| !v.is_null());
        if let Some(p_val) = aobj.get("paradigm").filter(|v| !v.is_null()) {
            let paradigm = p_val
                .as_str()
                .ok_or_else(|| format!("{ctx} page.auxViews.paradigm must be a string"))?;
            if sandboxed
                && paradigm != MvpPageAuxParadigm::ImpViewV1.as_str()
                && paradigm != MvpPageAuxParadigm::ImpDocV1.as_str()
            {
                return Err(format!(
                    "{ctx} page.auxViews cannot declare paradigm '{paradigm}'"
                ));
            }
        } else if sandboxed && !has_spec && aobj.get("block").is_some_and(|v| !v.is_null()) {
            return Err(format!(
                "{ctx} page.auxViews cannot implicitly use paradigm '{PARADIGM_MODULE_V1}'"
            ));
        }
        if let Some(sr_val) = aobj.get("specRef").filter(|v| !v.is_null()) {
            let sr = sr_val
                .as_str()
                .ok_or_else(|| format!("{ctx} page.auxViews.specRef must be a string"))?;
            validate_aux_spec_ref_path(sr, "page.auxViews.specRef")
                .map_err(|e| format!("{ctx} {e}"))?;
        }
        if let Some(su_val) = aobj.get("specUrl").filter(|v| !v.is_null()) {
            let su = su_val
                .as_str()
                .ok_or_else(|| format!("{ctx} page.auxViews.specUrl must be a string"))?;
            validate_confined_plugin_url(su, pfx, &format!("{ctx} page.auxViews.specUrl"))?;
        }
        if sandboxed {
            if let Some(caps_val) = aobj.get("capabilities").filter(|v| !v.is_null()) {
                let caps = caps_val
                    .as_array()
                    .ok_or_else(|| format!("{ctx} page.auxViews.capabilities must be an array"))?;
                for c in caps {
                    let cs = c.as_str().ok_or_else(|| {
                        format!("{ctx} page.auxViews.capabilities items must be strings")
                    })?;
                    if is_disallowed_sandboxed_capability(cs)
                        || !is_read_only_aux_capability(cs, true)
                    {
                        return Err(format!(
                            "{ctx} page.auxViews cannot claim capability '{cs}'"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_sandboxed_when_expr(
    name: &str,
    cmd: &str,
    field: &str,
    raw: &str,
    own_pages: &BTreeSet<String>,
    own_blocks: &BTreeSet<String>,
) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "sandboxed package '{name}' shortcut '{cmd}' must provide non-empty '{field}'"
        ));
    }
    let ast = parse_when(trimmed).map_err(|e| {
        format!("sandboxed package '{name}' shortcut '{cmd}' invalid '{field}': {e}")
    })?;
    validate_when_namespace(name, &ast).map_err(|e| {
        format!("sandboxed package '{name}' shortcut '{cmd}' invalid '{field}': {e}")
    })?;
    if !when_entails_own_scope(trimmed, own_pages, own_blocks) {
        return Err(format!(
            "sandboxed package '{name}' shortcut '{cmd}' must scope '{field}' to an owned view.id or pane.kind"
        ));
    }
    Ok(())
}

fn validate_sandboxed_shortcuts(
    name: &str,
    arr: &[serde_json::Value],
    own_pages: &BTreeSet<String>,
    own_blocks: &BTreeSet<String>,
) -> Result<(), String> {
    if arr.len() > MAX_SHORTCUTS_PER_PLUGIN {
        return Err(format!(
            "sandboxed package '{name}' declares {} shortcuts (max {MAX_SHORTCUTS_PER_PLUGIN})",
            arr.len()
        ));
    }
    for sc in arr {
        let scobj = sc.as_object().ok_or("shortcut entry must be a JSON object")?;
        let cmd = scobj
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("sandboxed package '{name}' shortcut missing command"))?;
        validate_owned_command_id(name, cmd).map_err(|(_, msg)| {
            format!("sandboxed package '{name}' shortcut {msg}")
        })?;
        let raw_chord = scobj
            .get("chord")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("sandboxed package '{name}' shortcut '{cmd}' missing string chord"))?;
        let when = scobj
            .get("when")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("sandboxed package '{name}' shortcut '{cmd}' missing string when"))?;
        validate_sandboxed_when_expr(name, cmd, "when", when, own_pages, own_blocks)?;
        let eff_when = match scobj.get("effectiveWhen").filter(|v| !v.is_null()) {
            None => None,
            Some(val) => {
                let s = val.as_str().ok_or_else(|| {
                    format!(
                        "sandboxed package '{name}' shortcut '{cmd}' effectiveWhen must be a string"
                    )
                })?;
                validate_sandboxed_when_expr(
                    name,
                    cmd,
                    "effectiveWhen",
                    s,
                    own_pages,
                    own_blocks,
                )?;
                Some(s.trim())
            }
        };
        let door = match scobj.get("door").filter(|v| !v.is_null()) {
            None => None,
            Some(val) => {
                let s = val.as_str().ok_or_else(|| {
                    format!("sandboxed package '{name}' shortcut '{cmd}' door must be a string")
                })?;
                Some(ShortcutDoor::parse(s).ok_or_else(|| {
                    format!("sandboxed package '{name}' shortcut '{cmd}' has invalid door '{s}'")
                })?)
            }
        };
        let platform = match scobj.get("platform").filter(|v| !v.is_null()) {
            None => ShortcutPlatform::All,
            Some(val) => serde_json::from_value::<ShortcutPlatform>(val.clone()).map_err(|_| {
                format!("sandboxed package '{name}' shortcut '{cmd}' has invalid platform")
            })?,
        };
        if let Some(args_val) = scobj.get("args").filter(|v| !v.is_null()) {
            validate_shortcut_args(args_val).map_err(|e| {
                format!("sandboxed package '{name}' shortcut '{cmd}' invalid args: {e}")
            })?;
        }
        if !raw_chord.is_empty() {
            let canon = parse_canonical_chord(raw_chord).map_err(|e| {
                format!("sandboxed package '{name}' shortcut '{cmd}' invalid chord: {e}")
            })?;
            let resolved_when = eff_when.unwrap_or_else(|| when.trim());
            for check_when in [when.trim(), resolved_when] {
                if let Some(sp) = find_sacred_platform(&canon, check_when, platform.platforms())
                    .map_err(|e| {
                        format!(
                            "sandboxed package '{name}' shortcut '{cmd}' invalid chord/when: {e}"
                        )
                    })?
                {
                    return Err(format!(
                        "sandboxed package '{name}' shortcut '{cmd}' chord '{canon}' is sacred on {}",
                        sp.as_str()
                    ));
                }
            }
            if is_bare_single_stroke_chord(&canon) && door == Some(ShortcutDoor::OneWay) {
                return Err(format!(
                    "sandboxed package '{name}' shortcut '{cmd}' cannot bind bare chord '{canon}' to one-way command"
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_mvp_plugins_manifest(
    raw: &[u8],
    embedded_ring1: &BTreeSet<(String, String)>,
    base_path: &str,
    allow_embedded_ring1: bool,
) -> Result<ValidatedMvpPlugins, String> {
    let root: serde_json::Value =
        serde_json::from_slice(raw).map_err(|e| format!("invalid mvp_plugins.json: {e}"))?;
    if has_proto_key(&root, 0) {
        return Err("mvp_plugins.json contains forbidden prototype key".into());
    }
    let root_obj = root
        .as_object()
        .ok_or("mvp_plugins.json root must be a JSON object")?;
    let enabled_arr = root_obj
        .get("enabled")
        .and_then(|v| v.as_array())
        .ok_or("mvp_plugins.json missing enabled[] array")?;

    let mut out = ValidatedMvpPlugins {
        enabled: BTreeMap::new(),
        disabled: BTreeSet::new(),
    };
    if let Some(dis) = root_obj.get("disabled") {
        let dis_arr = dis
            .as_array()
            .ok_or("mvp_plugins.json disabled must be an array")?;
        for item in dis_arr {
            let s = item.as_str().ok_or("disabled entries must be strings")?;
            if is_proto_segment(s) {
                return Err("forbidden disabled plugin name".into());
            }
            out.disabled.insert(s.to_string());
        }
    }

    let mut first_party_page_ids: BTreeSet<String> = BTreeSet::new();
    let mut sandboxed_page_owners: BTreeMap<String, String> = BTreeMap::new();
    for entry in enabled_arr {
        let Some(obj) = entry.as_object() else { continue };
        let is_fp = obj.get("trust").and_then(|v| v.as_str()) == Some("first-party")
            || obj
                .get("ring")
                .and_then(|v| v.as_str())
                .and_then(|r| parse_trust_ring_str(r).ok())
                .is_some_and(TrustRing::is_first_party_plugin);
        let Some(pages) = obj.get("pages").and_then(|v| v.as_array()) else { continue };
        if is_fp {
            for p in pages {
                if let Some(id) = p.get("id").and_then(|v| v.as_str()) {
                    first_party_page_ids.insert(id.to_string());
                }
                if let Some(aliases) = p.get("aliases").and_then(|v| v.as_array()) {
                    for al in aliases {
                        if let Some(aid) = al.get("id").and_then(|v| v.as_str()) {
                            first_party_page_ids.insert(aid.to_string());
                        }
                    }
                }
            }
        } else if let Some(owner) = obj.get("name").and_then(|v| v.as_str()) {
            for p in pages {
                if let Some(id) = p.get("id").and_then(|v| v.as_str()) {
                    sandboxed_page_owners
                        .entry(id.to_string())
                        .and_modify(|cur| {
                            if owner < cur.as_str() {
                                *cur = owner.to_string();
                            }
                        })
                        .or_insert_with(|| owner.to_string());
                }
            }
        }
    }

    for entry in enabled_arr {
        let obj = entry
            .as_object()
            .ok_or("enabled entry must be a JSON object")?;
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or("enabled entry missing name")?;
        if !is_valid_plugin_ident(name) || is_proto_segment(name) {
            return Err(format!("invalid plugin name '{name}' in mvp_plugins.json"));
        }
        let sha16 = obj
            .get("sha16")
            .and_then(|v| v.as_str())
            .ok_or("enabled entry missing sha16")?;
        if !is_sha16(sha16) {
            return Err(format!("invalid sha16 '{sha16}' for '{name}' in mvp_plugins.json"));
        }
        let ring_str = obj
            .get("ring")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("plugin '{name}' missing ring"))?;
        let ring = parse_trust_ring_str(ring_str)?;
        let trust = obj
            .get("trust")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("plugin '{name}' missing trust"))?;
        let tainted = parse_optional_bool(obj.get("tainted"), &format!("plugin '{name}'.tainted"))?
            || ring == TrustRing::Ring3b;
        let key = (name.to_string(), sha16.to_string());
        let is_embedded = embedded_ring1.contains(&key);

        let mut grants_microphone = false;
        if ring == TrustRing::Ring0 {
            return Err(format!("plugin '{name}' cannot declare ring0"));
        }
        if ring.is_first_party_plugin() || trust == "first-party" {
            if !ring.is_first_party_plugin() || trust != "first-party" {
                return Err(format!(
                    "plugin '{name}' has mismatched trust '{trust}' and ring '{ring_str}'"
                ));
            }
            if !is_embedded && !allow_embedded_ring1 {
                return Err(format!(
                    "non-embedded package '{name}' cannot claim {ring_str}/first-party"
                ));
            }
            let _ = parse_omnibox_enabled(obj.get("omnibox"), name)?;
            let caps = parse_entry_capabilities(obj, name)?;
            grants_microphone = if allow_embedded_ring1 || obj.contains_key("capabilities") {
                first_party_capabilities_grant_microphone(ring, &caps)
            } else {
                is_embedded
            };
            if !allow_embedded_ring1 {
                let pfx = prefix_base_path(base_path, &format!("/plugin-assets/{name}/{sha16}/"));
                for url_key in ["entryUrl", "bootUrl", "layoutUrl", "styleBundleUrl"] {
                    if let Some(val) = obj.get(url_key).filter(|v| !v.is_null()) {
                        let s = val
                            .as_str()
                            .ok_or_else(|| format!("plugin '{name}'.{url_key} must be a string"))?;
                        validate_confined_plugin_url(s, &pfx, &format!("plugin '{name}'.{url_key}"))?;
                    }
                }
                if let Some(val) = obj.get("styleUrls").filter(|v| !v.is_null()) {
                    let arr = val
                        .as_array()
                        .ok_or_else(|| format!("plugin '{name}'.styleUrls must be an array"))?;
                    for item in arr {
                        let s = item
                            .as_str()
                            .ok_or_else(|| format!("plugin '{name}'.styleUrls items must be strings"))?;
                        validate_confined_plugin_url(s, &pfx, &format!("plugin '{name}'.styleUrls"))?;
                    }
                }
                if let Some(pages) = obj.get("pages").filter(|v| !v.is_null()) {
                    let arr = pages
                        .as_array()
                        .ok_or_else(|| format!("plugin '{name}'.pages must be an array"))?;
                    let ctx = format!("plugin '{name}'");
                    for p in arr {
                        let pobj = p
                            .as_object()
                            .ok_or_else(|| format!("{ctx} page entry must be a JSON object"))?;
                        validate_page_urls_and_aux_views(pobj, &pfx, &ctx, false)?;
                    }
                }
            }
        } else {
            if trust != "sandboxed" {
                return Err(format!(
                    "external package '{name}' must have trust 'sandboxed', got '{trust}'"
                ));
            }
            if parse_omnibox_enabled(obj.get("omnibox"), name)? {
                return Err(format!("sandboxed package '{name}' cannot enable omnibox"));
            }
            for cs in parse_entry_capabilities(obj, name)? {
                if is_disallowed_sandboxed_capability(&cs) {
                    return Err(format!(
                        "sandboxed package '{name}' cannot claim capability '{cs}'"
                    ));
                }
            }
            for forbidden_key in ["entryUrl", "bootUrl", "layoutUrl", "styleBundleUrl"] {
                if obj.get(forbidden_key).is_some_and(|v| !v.is_null()) {
                    return Err(format!(
                        "sandboxed package '{name}' cannot declare '{forbidden_key}'"
                    ));
                }
            }
            if let Some(val) = obj.get("styleUrls").filter(|v| !v.is_null()) {
                let arr = val
                    .as_array()
                    .ok_or_else(|| format!("plugin '{name}'.styleUrls must be an array"))?;
                if !arr.is_empty() {
                    return Err(format!(
                        "sandboxed package '{name}' cannot declare main-frame styleUrls"
                    ));
                }
            }
            if let Some(val) = obj.get("layouts").filter(|v| !v.is_null()) {
                let arr = val
                    .as_array()
                    .ok_or_else(|| format!("plugin '{name}'.layouts must be an array"))?;
                if !arr.is_empty() {
                    return Err(format!(
                        "sandboxed package '{name}' cannot declare main-frame layouts"
                    ));
                }
            }
            let mut own_page_ids: BTreeSet<String> = BTreeSet::new();
            if let Some(pages) = obj.get("pages").filter(|v| !v.is_null()) {
                let arr = pages.as_array().ok_or("pages must be an array")?;
                let pfx = prefix_base_path(base_path, &format!("/plugin-assets/{name}/{sha16}/"));
                let ctx = format!("sandboxed package '{name}'");
                for p in arr {
                    let pobj = p.as_object().ok_or("page entry must be a JSON object")?;
                    let mode = pobj
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| format!("{ctx} page missing string mode"))?;
                    if mode != "frame" {
                        return Err(format!("{ctx} cannot publish mode='{mode}' pages"));
                    }
                    if tainted || ring == TrustRing::Ring3b {
                        return Err(format!(
                            "tainted/ring3b package '{name}' cannot publish mode='frame' pages"
                        ));
                    }
                    if let Some(id_val) = pobj.get("id").filter(|v| !v.is_null()) {
                        let id = id_val
                            .as_str()
                            .ok_or_else(|| format!("{ctx} page.id must be a string"))?;
                        if !is_valid_page_id(id)
                            || is_proto_segment(id)
                            || SHELL_RESERVED_PAGE_IDS.contains(&id)
                            || first_party_page_ids.contains(id)
                        {
                            return Err(format!(
                                "{ctx} cannot claim reserved, invalid, or first-party page id '{id}'"
                            ));
                        }
                        if sandboxed_page_owners.get(id).is_some_and(|owner| owner == name) {
                            own_page_ids.insert(id.to_string());
                        }
                    }
                    validate_page_urls_and_aux_views(pobj, &pfx, &ctx, true)?;
                }
            }
            if let Some(shortcuts) = obj.get("shortcuts").filter(|v| !v.is_null()) {
                let arr = shortcuts.as_array().ok_or("shortcuts must be an array")?;
                if !arr.is_empty() && (tainted || ring == TrustRing::Ring3b) {
                    return Err(format!(
                        "tainted/ring3b package '{name}' cannot publish shortcuts"
                    ));
                }
                let kind_prefix = format!("{}.", plugin_block_prefix(name));
                let mut own_block_kinds: BTreeSet<String> = BTreeSet::new();
                if let Some(bs) = obj.get("blocks").and_then(|v| v.as_array()) {
                    for b in bs {
                        if let Some(kind) = b
                            .get("kind")
                            .and_then(|v| v.as_str())
                            .filter(|k| k.starts_with(&kind_prefix) && k.len() > kind_prefix.len())
                        {
                            own_block_kinds.insert(kind.to_string());
                        }
                    }
                }
                validate_sandboxed_shortcuts(name, arr, &own_page_ids, &own_block_kinds)?;
            }
            if let Some(blocks) = obj.get("blocks").filter(|v| !v.is_null()) {
                let arr = blocks.as_array().ok_or("blocks must be an array")?;
                let ns_prefix = plugin_block_prefix(name);
                let kind_prefix = format!("{ns_prefix}.");
                for b in arr {
                    let bobj = b.as_object().ok_or("block entry must be a JSON object")?;
                    if let Some(kind_val) = bobj.get("kind") {
                        let kind = kind_val
                            .as_str()
                            .ok_or_else(|| format!("plugin '{name}' block kind must be a string"))?;
                        if !kind.starts_with(&kind_prefix) || kind.len() <= kind_prefix.len() {
                            return Err(format!(
                                "sandboxed package '{name}' block kind '{kind}' must start with '{kind_prefix}'"
                            ));
                        }
                    }
                    let mut block_tainted = tainted;
                    if let Some(caps_val) = bobj.get("capabilities").filter(|v| !v.is_null()) {
                        let caps = caps_val
                            .as_object()
                            .ok_or_else(|| format!("plugin '{name}' block capabilities must be an object"))?;
                        block_tainted |= parse_optional_bool(caps.get("tainted"), "capabilities.tainted")?;
                        if let Some(cap_list_val) = caps.get("capabilities").filter(|v| !v.is_null()) {
                            let cap_list = cap_list_val
                                .as_array()
                                .ok_or("capabilities.capabilities must be an array")?;
                            for c in cap_list {
                                let cs = c.as_str().ok_or("capability entry must be string")?;
                                if is_disallowed_sandboxed_capability(cs) {
                                    return Err(format!(
                                        "sandboxed package '{name}' cannot claim capability '{cs}'"
                                    ));
                                }
                            }
                        }
                        validate_sandboxed_scope_list(caps, "reads", &ns_prefix, ring, block_tainted, false)?;
                        validate_sandboxed_scope_list(caps, "writes", &ns_prefix, ring, block_tainted, true)?;
                    }
                    if let Some(reps_val) = bobj.get("representations").filter(|v| !v.is_null()) {
                        let reps = reps_val
                            .as_array()
                            .ok_or_else(|| format!("plugin '{name}' block representations must be an array"))?;
                        for rep in reps {
                            let robj = rep
                                .as_object()
                                .ok_or("block representation must be a JSON object")?;
                            let paradigm = robj
                                .get("paradigm")
                                .and_then(|v| v.as_str())
                                .ok_or("block representation missing string paradigm")?;
                            if paradigm == PARADIGM_MODULE_V1 {
                                return Err(format!(
                                    "sandboxed package '{name}' cannot offer {PARADIGM_MODULE_V1}"
                                ));
                            }
                            if (block_tainted || ring == TrustRing::Ring3b)
                                && matches!(paradigm, PARADIGM_FRAME_V1 | PARADIGM_MCP_APP)
                            {
                                return Err(format!(
                                    "tainted/ring3b package '{name}' cannot offer {paradigm}"
                                ));
                            }
                        }
                    }
                }
            }
        }

        if out
            .enabled
            .insert(key, ValidatedPluginEntry { ring, tainted, grants_microphone })
            .is_some()
        {
            return Err(format!("duplicate plugin entry '{name}@{sha16}' in mvp_plugins.json"));
        }
    }
    Ok(out)
}

struct RenderMvpPluginsCtx<'a> {
    ui_version: &'a str,
    hash: &'a str,
    base_path: &'a str,
    ui_assets: Vec<String>,
    extra_attachment_sources: &'a BTreeMap<String, Vec<AttachmentSourceDescriptor>>,
    disabled_set: &'a BTreeSet<String>,
    rejected_set: &'a BTreeSet<String>,
    feedback: &'a StaticFeedbackMeta,
    user_name: Option<&'a str>,
}

fn render_mvp_plugins_json(
    ctx: RenderMvpPluginsCtx<'_>,
    plugins: impl IntoIterator<Item = (String, String, Vec<String>, Option<EmbeddedRing1PackMeta>)>,
) -> Bytes {
    let RenderMvpPluginsCtx {
        ui_version,
        hash,
        base_path,
        ui_assets,
        extra_attachment_sources,
        disabled_set,
        rejected_set,
        feedback,
        user_name,
    } = ctx;
    let is_inactive = |plugin: &str| disabled_set.contains(plugin) || rejected_set.contains(plugin);
    let is_inactive_command = |cmd: &str| {
        cmd.split_once('.').is_some_and(|(prefix, _)| {
            disabled_set
                .iter()
                .chain(rejected_set.iter())
                .any(|plugin| plugin_owns_prefix(plugin, prefix))
        })
    };
    let default_omnibox = MvpPluginOmniboxManifest::default();
    struct PreparedPlugin {
        name: String,
        sha16: String,
        files: Vec<String>,
        pbase: String,
        meta: Option<EmbeddedRing1PackMeta>,
        entry_url: Option<String>,
        boot_url: Option<String>,
        layout_url: Option<String>,
    }

    let mut prepared: Vec<PreparedPlugin> = Vec::new();
    for (name, sha16, mut files, meta) in plugins {
        if is_inactive(&name) {
            continue;
        }
        files.sort();
        let pbase = prefix_base_path(base_path, &format!("/plugin-assets/{name}/{sha16}"));
        let find =
            |sfx: &str| files.iter().find(|f| f.as_str() == sfx).map(|f| format!("{pbase}/{f}"));
        let entry_url = if meta.as_ref().is_some_and(|m| m.frame_only) {
            None
        } else {
            meta.as_ref()
                .and_then(|m| m.entry_rel.as_deref())
                .and_then(find)
                .or_else(|| find("ui/dist/index.js"))
                .or_else(|| find("ui/entry.js"))
                .or_else(|| find("ui/mod.js"))
        };
        let boot_url = meta
            .as_ref()
            .and_then(|m| m.boot_rel.as_deref())
            .and_then(find)
            .or_else(|| find("ui/dist/boot.js"))
            .or_else(|| find("ui/boot.js"));
        let layout_url = meta
            .as_ref()
            .and_then(|m| m.layout_rel.as_deref())
            .and_then(find)
            .or_else(|| find("ui/layouts/default.layout.json"));
        prepared.push(PreparedPlugin {
            name,
            sha16,
            files,
            pbase,
            meta,
            entry_url,
            boot_url,
            layout_url,
        });
    }

    let mut warnings = Vec::new();
    let mut page_sets: Vec<(String, bool, Vec<MvpPluginPageDecl>)> = prepared
        .iter()
        .map(|p| {
            let ui_shell = p.meta.as_ref().is_some_and(|m| m.ui_shell);
            let pages = p.meta.as_ref().map_or_else(Vec::new, |m| {
                bind_pages_to_files(
                    &p.name,
                    &m.pages,
                    &p.pbase,
                    p.entry_url.is_some(),
                    &p.files,
                    &mut warnings,
                )
            });
            (p.name.clone(), ui_shell, pages)
        })
        .collect();
    resolve_page_collisions(&mut page_sets, &mut warnings);

    let mut shortcut_sets: Vec<PluginShortcutSet> = prepared
        .iter()
        .map(|p| PluginShortcutSet {
            plugin: p.name.clone(),
            first_party: true,
            ui_shell: p.meta.as_ref().is_some_and(|m| m.ui_shell),
            shortcuts: p.meta.as_ref().map_or_else(Vec::new, |m| m.shortcuts.clone()),
        })
        .collect();
    for diag in resolve_plugin_shortcut_sets(&mut shortcut_sets) {
        let loser = diag.plugin.as_deref().unwrap_or("");
        let chord = diag.chord.as_deref().unwrap_or("");
        let cmd = diag.command.as_deref().unwrap_or("");
        let winner = diag.existing_plugin.as_deref().unwrap_or("");
        warnings.push(format!(
            "[impromptu-ui] warning: plugin '{loser}' [[ui.shortcuts]] chord '{chord}' for '{cmd}' ignored (owned by '{winner}'): {}",
            diag.code.as_str()
        ));
    }
    emit_manifest_warnings(warnings);

    let mut att_by_key: BTreeMap<String, AttachmentSourceDescriptor> = BTreeMap::new();
    for p in &prepared {
        if let Some(meta) = p.meta.as_ref() {
            for src in &meta.attachment_sources {
                if !is_inactive(&src.plugin)
                    && src.group.as_deref().is_none_or(|g| !is_inactive(g))
                {
                    att_by_key.entry(src.key.clone()).or_insert_with(|| src.clone());
                }
            }
        }
    }
    for (plugin, sources) in extra_attachment_sources {
        if is_inactive(plugin) {
            continue;
        }
        for src in sources {
            if !is_inactive(&src.plugin) && src.group.as_deref().is_none_or(|g| !is_inactive(g)) {
                att_by_key.entry(src.key.clone()).or_insert_with(|| src.clone());
            }
        }
    }
    let mut attachment_sources: Vec<AttachmentSourceDescriptor> = att_by_key.into_values().collect();
    attachment_sources.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.label.to_ascii_lowercase().cmp(&b.label.to_ascii_lowercase()))
            .then_with(|| a.plugin.cmp(&b.plugin))
            .then_with(|| a.id.cmp(&b.id))
    });

    let enabled: Vec<serde_json::Value> = prepared
        .into_iter()
        .zip(page_sets)
        .zip(shortcut_sets)
        .map(|((p, (_, _, pages)), sc_set)| {
            let shortcuts = sc_set.shortcuts;
            let find = |sfx: &str| {
                p.files
                    .iter()
                    .find(|f| f.as_str() == sfx)
                    .map(|f| format!("{}/{f}", p.pbase))
            };
            let style_urls: Vec<String> = match p.meta.as_ref().and_then(|m| m.style_rels.as_ref())
            {
                Some(styles) => styles.iter().filter_map(|s| find(s)).collect(),
                None => p
                    .files
                    .iter()
                    .filter(|f| f.ends_with(".css"))
                    .map(|f| format!("{}/{f}", p.pbase))
                    .collect(),
            };
            let omnibox = p.meta.as_ref().map_or(&default_omnibox, |m| &m.omnibox);
            let blocks = p
                .meta
                .as_ref()
                .map_or_else(|| serde_json::json!([]), |m| serde_json::json!(m.blocks));
            let mut obj = serde_json::Map::from_iter([
                ("name".into(), serde_json::json!(p.name)),
                ("sha16".into(), serde_json::json!(p.sha16)),
                ("trust".into(), serde_json::json!("first-party")),
                ("ring".into(), serde_json::json!("ring1a")),
                ("styleUrls".into(), serde_json::json!(style_urls)),
                (
                    "assetUrls".into(),
                    serde_json::json!(p
                        .files
                        .iter()
                        .map(|f| format!("{}/{f}", p.pbase))
                        .collect::<Vec<_>>()),
                ),
                ("omnibox".into(), serde_json::json!(omnibox)),
                ("blocks".into(), blocks),
            ]);
            if let Some(u) = p.entry_url {
                obj.insert("entryUrl".into(), serde_json::json!(u));
            }
            if let Some(u) = p.boot_url {
                obj.insert("bootUrl".into(), serde_json::json!(u));
            }
            if let Some(u) = p.layout_url {
                obj.insert("layoutUrl".into(), serde_json::json!(u));
            }
            if let Some(layouts) = p.meta.as_ref().map(|m| m.layouts.as_slice()).filter(|l| !l.is_empty()) {
                let active_layouts: Vec<&MvpPluginLayoutDecl> = layouts
                    .iter()
                    .filter(|l| {
                        l.requires_plugin.as_deref().is_none_or(|req| !is_inactive(req))
                            && l.command.as_deref().is_none_or(|cmd| !is_inactive_command(cmd))
                    })
                    .collect();
                if !active_layouts.is_empty() {
                    obj.insert("layouts".into(), serde_json::json!(active_layouts));
                }
            }
            if !pages.is_empty() {
                obj.insert("pages".into(), serde_json::json!(pages));
            }
            if !shortcuts.is_empty() {
                obj.insert("shortcuts".into(), serde_json::json!(shortcuts));
            }
            if let Some(caps) = p
                .meta
                .as_ref()
                .map(|m| m.capabilities.as_slice())
                .filter(|c| !c.is_empty())
            {
                obj.insert("capabilities".into(), serde_json::json!(caps));
            }
            serde_json::Value::Object(obj)
        })
        .collect();
    let disabled: Vec<&str> = disabled_set.iter().map(String::as_str).collect();
    let mut payload = serde_json::json!({
        "enabled": enabled,
        "disabled": disabled,
        "attachmentSources": attachment_sources,
        "ui_version": ui_version,
        "asset_manifest_hash": hash,
        "shell_url": prefix_base_path(base_path, "/shell.html"),
        "ui_assets": ui_assets,
        "auth_required": false,
        "feedback_destination": feedback.channel.is_some()
    });
    if let Some(obj) = payload.as_object_mut() {
        feedback.insert_into(obj);
        if let Some(un) = user_name {
            obj.insert("user_name".into(), serde_json::json!(un));
        }
    }
    Bytes::from(payload.to_string())
}

pub(super) fn build_mvp_plugins_json(
    ui_version: &str,
    hash: &str,
    base_path: &str,
    embedded: &HashMap<String, (Bytes, HeaderValue)>,
    pack_state: &EmbeddedPackState,
    feedback: &StaticFeedbackMeta,
    user_name: Option<&str>,
) -> Bytes {
    let (mut plugins, mut ui_assets, apfx) = (
        BTreeMap::<(String, String), Vec<String>>::new(),
        BTreeSet::new(),
        format!("assets/{hash}/"),
    );
    for k in embedded.keys() {
        if k.starts_with(&apfx) && strict_asset_mime(k).is_some() {
            ui_assets.insert(prefix_base_path(base_path, &format!("/{k}")));
        }
        if let Some([name, sha, tail]) = k
            .strip_prefix("plugin-assets/")
            .map(|r| r.splitn(3, '/').collect::<Vec<_>>())
            .as_deref()
        {
            if is_sha16(sha) && !pack_state.disabled.contains(*name) {
                plugins
                    .entry(((*name).into(), (*sha).into()))
                    .or_default()
                    .push((*tail).into());
            }
        }
    }
    let items = plugins.into_iter().map(|((name, sha16), files)| {
        let key = (name.clone(), sha16.clone());
        let meta = pack_state.metas.get(&key).cloned();
        if let Some(packed) = pack_state
            .packed_by_raw
            .get(&key)
            .and_then(|psha| pack_state.packed_plugins.get(&(name.clone(), psha.clone())))
        {
            let filtered = packed.filter_asset_files(files, meta.as_ref());
            (name, packed.packed_sha16.clone(), filtered, meta)
        } else {
            (name, sha16, files, meta)
        }
    });
    let no_rejected = BTreeSet::new();
    render_mvp_plugins_json(
        RenderMvpPluginsCtx {
            ui_version,
            hash,
            base_path,
            ui_assets: ui_assets.into_iter().collect(),
            extra_attachment_sources: &pack_state.manifest_only_attachment_sources,
            disabled_set: &pack_state.disabled,
            rejected_set: &no_rejected,
            feedback,
            user_name,
        },
        items,
    )
}

pub(super) async fn shell_allows_microphone(state: &HostState) -> bool {
    if state.embedded_plugins.ring1_microphone.is_empty() {
        return false;
    }
    match read_disk_mvp_plugins(state).await {
        Ok(None) => state
            .embedded_plugins
            .ring1_microphone
            .iter()
            .any(|(name, _)| !state.embedded_plugins.disabled.contains(name)),
        Ok(Some(raw)) => {
            let Ok(parsed) = validate_mvp_plugins_manifest(
                &raw,
                &state.embedded_plugins.ring1,
                &state.base_path,
                false,
            ) else {
                return false;
            };
            state.embedded_plugins.ring1_microphone.iter().any(|key| {
                !state.embedded_plugins.disabled.contains(&key.0)
                    && !parsed.disabled.contains(&key.0)
                    && parsed.enabled.get(key).is_some_and(|e| e.grants_microphone)
            })
        }
        Err(_) => false,
    }
}

async fn resolve_non_disk_mvp_plugins(
    state: &Arc<HostState>,
    ov: Option<&OverlaySnapshot>,
) -> Result<(Bytes, HeaderValue), StatusCode> {
    let (base_bytes, base_etag, is_synthesized) = if let Some(snap) = ov {
        (snap.mvp_plugins_json.0.clone(), snap.mvp_plugins_json.1.clone(), true)
    } else {
        (
            state.mvp_plugins_json.0.clone(),
            state.mvp_plugins_json.1.clone(),
            !state.embedded.contains_key("mvp_plugins.json"),
        )
    };
    if !is_synthesized {
        return Ok((base_bytes, base_etag));
    }
    rewrite_mvp_ui_assets_for_esm(state, ov, base_bytes, base_etag).await
}

async fn resolve_disk_mvp_plugins(
    state: &HostState,
) -> Result<Option<(Bytes, HeaderValue)>, StatusCode> {
    let Some(raw) = read_disk_mvp_plugins(state).await? else {
        return Ok(None);
    };
    validate_mvp_plugins_manifest(&raw, &state.embedded_plugins.ring1, &state.base_path, false)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let b = Bytes::from(raw);
    let etag = weak_etag(&b).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Some((b, etag)))
}

pub(super) async fn resolve_inline_mvp_plugins(
    state: &Arc<HostState>,
    ov: Option<&OverlaySnapshot>,
) -> Option<(Bytes, HeaderValue)> {
    match resolve_disk_mvp_plugins(state).await {
        Ok(Some(disk)) => Some(disk),
        Ok(None) => resolve_non_disk_mvp_plugins(state, ov).await.ok(),
        Err(_) => None,
    }
}

pub(super) async fn handle_mvp_plugins(
    State(s): State<Arc<HostState>>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let (out_bytes, out_etag) = match resolve_disk_mvp_plugins(&s).await? {
        Some(disk) => disk,
        None => {
            let ov = refresh_overlay(&s).await;
            resolve_non_disk_mvp_plugins(&s, ov.as_deref()).await?
        }
    };
    serve_bytes_cached(&method, &headers, out_bytes, JSON_MIME, "no-cache", Some(out_etag))
}

async fn rewrite_mvp_ui_assets_for_esm(
    state: &Arc<HostState>,
    ov: Option<&OverlaySnapshot>,
    base_bytes: Bytes,
    base_etag: HeaderValue,
) -> Result<(Bytes, HeaderValue), StatusCode> {
    let active_hash = ov.map_or(&state.manifest, |o| &o.manifest).asset_manifest_hash.as_str();
    if ov.is_some_and(|o| o.ui_rejected) || !is_sha16(active_hash) {
        return Ok((base_bytes, base_etag));
    }
    let has_extra_css = super::is_ui_css_bundled(state, ov).await.unwrap_or(false);
    let cacheable = state.ui_dir.is_none();
    if cacheable {
        if let Some(hit) = lock_or_recover(&state.mvp_esm_cache)
            .as_ref()
            .filter(|c| {
                c.base_etag == base_etag
                    && c.manifest_hash == active_hash
                    && c.has_extra_css == has_extra_css
            })
            .map(|c| c.payload.clone())
        {
            return Ok(hit);
        }
    }
    let Some(pack) = super::resolve_synthesized_ui_esm_pack(state, ov, has_extra_css).await? else {
        return Ok((base_bytes, base_etag));
    };
    if pack.chunks.is_empty() && !has_extra_css {
        return Ok((base_bytes, base_etag));
    }
    let payload = apply_packed_ui_assets(&base_bytes, &state.base_path, active_hash, has_extra_css, &pack)
        .unwrap_or_else(|| (base_bytes, base_etag.clone()));
    if cacheable {
        *lock_or_recover(&state.mvp_esm_cache) = Some(super::CachedMvpPlugins {
            base_etag,
            manifest_hash: active_hash.to_string(),
            has_extra_css,
            payload: payload.clone(),
        });
    }
    Ok(payload)
}

fn apply_packed_ui_assets(
    raw: &[u8],
    base_path: &str,
    hash: &str,
    has_extra_css: bool,
    pack: &super::CachedUiEsmPack,
) -> Option<(Bytes, HeaderValue)> {
    let mut doc: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let arr = doc.get_mut("ui_assets")?.as_array_mut()?;
    let prefix = prefix_base_path(base_path, &format!("/assets/{hash}/"));
    let mut urls = BTreeSet::new();
    for item in arr.iter().filter_map(serde_json::Value::as_str) {
        if let Some(logical) = item.strip_prefix(&prefix) {
            if pack.replaced_modules.contains(logical) {
                continue;
            }
        }
        urls.insert(item.to_string());
    }
    for chunk_lp in pack.chunks.keys() {
        urls.insert(format!("{prefix}{chunk_lp}"));
    }
    if has_extra_css {
        urls.insert(format!("{prefix}{UI_CSS_BUNDLE_LOGICAL}"));
        urls.insert(format!("{prefix}ui/{}", UiCssBundleKind::Extra.file_name()));
    }
    *arr = urls.into_iter().map(serde_json::Value::String).collect();
    let out = Bytes::from(doc.to_string());
    let etag = weak_etag(&out)?;
    Some((out, etag))
}

pub(super) async fn read_disk_mvp_plugins(state: &HostState) -> Result<Option<Vec<u8>>, StatusCode> {
    let Some(root) = state.ui_dir.as_deref() else {
        return Ok(None);
    };
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || read_confined_file_checked(&root, &["mvp_plugins.json"], super::MAX_DOC_BYTES))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::FORBIDDEN)
}

pub(super) async fn authorize_plugin_asset_segs(
    state: &Arc<HostState>,
    ov: Option<&OverlaySnapshot>,
    segs: &[String],
    for_frame: bool,
) -> Result<(), StatusCode> {
    if segs.len() < 4 || segs[0] != "plugin-assets" {
        return Err(StatusCode::NOT_FOUND);
    }
    let plugin = &segs[1];
    let sha16 = &segs[2];
    if !is_valid_plugin_ident(plugin) || !is_sha16(sha16) {
        return Err(StatusCode::NOT_FOUND);
    }
    let key = (plugin.clone(), sha16.clone());
    let is_embedded_ring1 = state.embedded_plugins.ring1.contains(&key);
    let leaf = segs.last().map(String::as_str).unwrap_or("");
    let allow_entry = |entry: &ValidatedPluginEntry| {
        if (entry.tainted || entry.ring == TrustRing::Ring3b)
            && (for_frame || is_executable_plugin_asset(leaf))
        {
            Err(StatusCode::FORBIDDEN)
        } else {
            Ok(())
        }
    };

    if state.embedded_plugins.disabled.contains(plugin) {
        return Err(StatusCode::FORBIDDEN);
    }

    if let Some(ov) = ov {
        if ov.rejected_plugins.contains(plugin) {
            return Err(StatusCode::FORBIDDEN);
        }
        if let Some(pack) = ov.overlaid_plugins.get(plugin) {
            let matches_packed = pack.packed.as_ref().is_some_and(|p| p.packed_sha16 == *sha16);
            if pack.sha16 != *sha16 && !matches_packed {
                return Err(StatusCode::FORBIDDEN);
            }
            let base_key = (plugin.clone(), pack.base_sha16.clone());
            if state.embedded_plugins.ring1.contains(&base_key) {
                return Ok(());
            }
            if let Some(entry) = state.embedded_plugins.sandboxed.get(&base_key) {
                return allow_entry(entry);
            }
            return Err(StatusCode::FORBIDDEN);
        }
    }

    if let Some(raw) = read_disk_mvp_plugins(state).await? {
        let parsed = validate_mvp_plugins_manifest(
            &raw,
            &state.embedded_plugins.ring1,
            &state.base_path,
            false,
        )
        .map_err(|_| StatusCode::FORBIDDEN)?;
        if parsed.disabled.contains(plugin) {
            return Err(StatusCode::FORBIDDEN);
        }
        if let Some(entry) = parsed.enabled.get(&key) {
            return allow_entry(entry);
        }
        return if is_embedded_ring1 { Ok(()) } else { Err(StatusCode::FORBIDDEN) };
    }

    if is_embedded_ring1 {
        return Ok(());
    }
    if let Some(entry) = state.embedded_plugins.sandboxed.get(&key) {
        return allow_entry(entry);
    }
    Err(StatusCode::FORBIDDEN)
}

const MAX_OVERLAY_TREE_DEPTH: usize = 16;

#[derive(Debug, Clone)]
pub(super) struct ValidatedOverlayConfig {
    root: PathBuf,
    plugin_subdirs: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub(super) struct OverlayFileRef {
    base_dir: PathBuf,
    segs: Vec<String>,
    sha256: String,
    etag: HeaderValue,
}

#[derive(Debug, Clone)]
pub(super) struct OverlaidPluginPack {
    pub(super) sha16: String,
    base_sha16: String,
    all_files: BTreeSet<String>,
    disk_files: HashMap<String, OverlayFileRef>,
    overlaid_meta: Option<EmbeddedRing1PackMeta>,
    packed: Option<Arc<CachedPluginEsmPack>>,
}

pub(super) struct OverlaySnapshot {
    cache_key: ([u8; 32], PathBuf, u64, u64, u128),
    pub(super) manifest: AssetManifest,
    pub(super) probe_json: Bytes,
    pub(super) hello_json: Bytes,
    pub(super) config_json: Bytes,
    pub(super) version_json: Bytes,
    pub(super) mvp_plugins_json: (Bytes, HeaderValue),
    ui_rejected: bool,
    rejected_ui_keys: BTreeSet<String>,
    ui_files: HashMap<String, OverlayFileRef>,
    rejected_root_docs: BTreeSet<String>,
    root_docs: HashMap<String, OverlayFileRef>,
    rewritten_shells: HashMap<String, (Bytes, HeaderValue)>,
    pub(super) rejected_plugins: BTreeSet<String>,
    pub(super) overlaid_plugins: HashMap<String, OverlaidPluginPack>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FileDigestKey {
    path: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: u128,
}

const OVERLAY_STEADY_STATE_TTL: std::time::Duration = std::time::Duration::from_millis(200);

#[derive(Default)]
struct OverlayCache {
    digests: HashMap<FileDigestKey, String>,
    order: VecDeque<FileDigestKey>,
    parsed_manifest: Option<(String, BTreeMap<String, AssetManifestEntry>)>,
    last_steady_root: Option<(PathBuf, u64, u64, u128, std::time::Instant)>,
    snapshot: Option<Arc<OverlaySnapshot>>,
}

impl OverlayCache {
    fn put_digest(&mut self, key: FileDigestKey, sha256: String) {
        if let Some(slot) = self.digests.get_mut(&key) {
            *slot = sha256;
            return;
        }
        while self.digests.len() >= MAX_DISK_ETAG_CACHE {
            let Some(oldest) = self.order.pop_front() else { break };
            self.digests.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.digests.insert(key, sha256);
    }
}

pub(super) struct OverlayState {
    cfg: ValidatedOverlayConfig,
    base_ui_version: String,
    base_manifest_hash: String,
    default_store: Option<String>,
    feedback: StaticFeedbackMeta,
    user_name: Option<String>,
    pack_state: EmbeddedPackState,
    base_ui_assets: BTreeMap<String, AssetManifestEntry>,
    base_packs: BTreeMap<(String, String), BTreeMap<String, (String, usize)>>,
    base_doc_hashes: HashMap<String, String>,
    cache: Mutex<OverlayCache>,
}

fn is_clean_overlay_seg(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('/')
        && !seg.contains('\\')
        && !seg.chars().any(char::is_control)
}

pub(super) fn validate_overlay_config(
    root: PathBuf,
    raw_subdirs: Vec<PathBuf>,
) -> Result<ValidatedOverlayConfig, StaticUiHostError> {
    if root.as_os_str().is_empty() || root.to_string_lossy().contains('\0') {
        return Err(StaticUiHostError::InvalidConfig("ui_assets_root must be non-empty".into()));
    }
    let source = if raw_subdirs.is_empty() { vec![PathBuf::from("packages")] } else { raw_subdirs };
    let mut plugin_subdirs = Vec::with_capacity(source.len());
    let mut seen = BTreeSet::new();
    for sub in source {
        let mut clean = PathBuf::new();
        for comp in sub.components() {
            let Component::Normal(os) = comp else {
                return Err(StaticUiHostError::InvalidConfig(format!(
                    "ui_assets_plugin_subdirs '{}' must be a clean relative path",
                    sub.display()
                )));
            };
            let Some(s) = os.to_str().filter(|s| is_clean_overlay_seg(s)) else {
                return Err(StaticUiHostError::InvalidConfig(format!(
                    "ui_assets_plugin_subdirs '{}' contains invalid segment",
                    sub.display()
                )));
            };
            clean.push(s);
        }
        if clean.as_os_str().is_empty() {
            return Err(StaticUiHostError::InvalidConfig(
                "ui_assets_plugin_subdirs entry must not be empty".into(),
            ));
        }
        if seen.insert(clean.clone()) {
            plugin_subdirs.push(clean);
        }
    }
    Ok(ValidatedOverlayConfig { root, plugin_subdirs })
}

pub(super) struct OverlayBaseMeta<'a> {
    pub(super) ui_version: &'a str,
    pub(super) manifest_hash: &'a str,
    pub(super) default_store: Option<String>,
    pub(super) feedback: StaticFeedbackMeta,
    pub(super) user_name: Option<String>,
}

impl OverlayState {
    pub(super) fn new(
        cfg: ValidatedOverlayConfig,
        meta: OverlayBaseMeta<'_>,
        pack_state: &EmbeddedPackState,
        manifest_assets: &BTreeMap<String, AssetManifestEntry>,
        embedded: &HashMap<String, (Bytes, HeaderValue)>,
    ) -> Self {
        let OverlayBaseMeta {
            ui_version: base_ui_version,
            manifest_hash: base_manifest_hash,
            default_store,
            feedback,
            user_name,
        } = meta;
        // Seed `base_ui_assets` with both `manifest.assets` and every embedded
        // `assets/{base_manifest_hash}/*` file (including frame-excluded assets such as
        // `ui/shell_boot.js`, `ui/shell/*`, `ui/core/host/*`, `ui/core/sw.js`, and ESM chunks)
        // so partial/plugin-only overlays retain the complete `ui_assets` set and still
        // hot-reload or reject symlinks on shell/host entrypoints without `dist/asset_manifest.json`.
        let mut base_ui_assets = manifest_assets.clone();
        let asset_prefix = format!("assets/{base_manifest_hash}/");
        let mut base_packs: BTreeMap<(String, String), BTreeMap<String, (String, usize)>> =
            BTreeMap::new();
        for (k, (bytes, _)) in embedded {
            if let Some(logical) = k.strip_prefix(&asset_prefix) {
                if !logical.is_empty() && !base_ui_assets.contains_key(logical) {
                    if let Some(mime) = strict_asset_mime(logical) {
                        let sha256 = hex::encode(Sha256::digest(bytes));
                        let sha16 = sha256[..16].to_string();
                        base_ui_assets.insert(
                            logical.to_string(),
                            AssetManifestEntry {
                                sha256,
                                sha16,
                                bytes: bytes.len() as u64,
                                gzip_bytes: 0,
                                mime: mime.to_string(),
                            },
                        );
                    }
                }
                continue;
            }
            let Some(rest) = k.strip_prefix("plugin-assets/") else { continue };
            let mut parts = rest.splitn(3, '/');
            let (Some(name), Some(sha), Some(rel)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if !is_sha16(sha) || pack_state.disabled.contains(name) {
                continue;
            }
            base_packs
                .entry((name.to_string(), sha.to_string()))
                .or_default()
                .insert(rel.to_string(), (hex::encode(Sha256::digest(bytes)), bytes.len()));
        }
        let mut base_doc_hashes = HashMap::new();
        for doc in [
            "index.html",
            "shell.html",
            "sw.js",
            "manifest.webmanifest",
            "dist/llms.txt",
            "dist/custom-elements.json",
        ] {
            if let Some((b, _)) = embedded.get(doc) {
                base_doc_hashes.insert(doc.to_string(), hex::encode(Sha256::digest(b)));
            }
        }
        if let Some(bundle) = crate::asset_pack::try_embedded_ui_assets_bundle() {
            base_doc_hashes
                .entry("dist/llms.txt".into())
                .or_insert_with(|| hex::encode(Sha256::digest(bundle.llms_txt.as_bytes())));
            base_doc_hashes
                .entry("dist/custom-elements.json".into())
                .or_insert_with(|| {
                    hex::encode(Sha256::digest(bundle.custom_elements_json.as_bytes()))
                });
        }
        Self {
            cfg,
            base_ui_version: base_ui_version.to_string(),
            base_manifest_hash: base_manifest_hash.to_string(),
            default_store,
            feedback,
            user_name,
            pack_state: pack_state.clone(),
            base_ui_assets,
            base_packs,
            base_doc_hashes,
            cache: Mutex::new(OverlayCache::default()),
        }
    }
}

fn meta_dev_ino_mtime(meta: &std::fs::Metadata) -> (u64, u64, u128) {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), mtime_ns)
    }
    #[cfg(not(unix))]
    {
        (0, 0, mtime_ns)
    }
}

enum ConfinedDir {
    Absent,
    Present(PathBuf),
    Rejected,
}

enum OverlayRoot {
    Absent,
    Present { canon: PathBuf, dev: u64, ino: u64, mtime_ns: u128 },
    Rejected,
}

fn resolve_overlay_root(root: &Path) -> OverlayRoot {
    let meta = match std::fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return OverlayRoot::Absent,
        Err(_) => return OverlayRoot::Rejected,
    };
    if !meta.file_type().is_symlink() && !meta.is_dir() {
        return OverlayRoot::Rejected;
    }
    let canon = match std::fs::canonicalize(root) {
        Ok(c) => c,
        Err(e) if e.kind() == ErrorKind::NotFound => return OverlayRoot::Absent,
        Err(_) => return OverlayRoot::Rejected,
    };
    match std::fs::metadata(&canon) {
        Ok(tm) if tm.is_dir() => {
            let (dev, ino, mtime_ns) = meta_dev_ino_mtime(&tm);
            OverlayRoot::Present { canon, dev, ino, mtime_ns }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => OverlayRoot::Absent,
        _ => OverlayRoot::Rejected,
    }
}

fn resolve_confined_subdir(canon_root: &Path, rel: &Path) -> ConfinedDir {
    let mut cur = canon_root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(os) = comp else { return ConfinedDir::Rejected };
        let Some(seg) = os.to_str().filter(|s| is_clean_overlay_seg(s)) else {
            return ConfinedDir::Rejected;
        };
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return ConfinedDir::Absent,
            _ => return ConfinedDir::Rejected,
        }
    }
    match std::fs::canonicalize(&cur) {
        Ok(c) if c.starts_with(canon_root) => ConfinedDir::Present(c),
        Err(e) if e.kind() == ErrorKind::NotFound => ConfinedDir::Absent,
        _ => ConfinedDir::Rejected,
    }
}

enum FileProbe {
    Absent,
    Present { file: OverlayFileRef, len: u64 },
    Rejected,
}

fn probe_confined_file(
    cache: &mut OverlayCache,
    base_dir: &Path,
    segs: &[String],
    cap: u64,
) -> FileProbe {
    let refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let (canon_path, stamp) = match stat_confined_file(base_dir, &refs, cap) {
        Ok(None) => return FileProbe::Absent,
        Ok(Some(v)) => v,
        Err(_) => return FileProbe::Rejected,
    };
    let Ok(meta) = std::fs::symlink_metadata(&canon_path) else {
        return FileProbe::Rejected;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return FileProbe::Rejected;
    }
    let (dev, ino, mtime_ns) = meta_dev_ino_mtime(&meta);
    let len = meta.len();
    let key = FileDigestKey { path: canon_path, dev, ino, len, mtime_ns };
    let stable = !is_racy_mtime(stamp);
    let sha256 = if stable {
        cache.digests.get(&key).cloned()
    } else {
        None
    };
    let sha256 = match sha256 {
        Some(hit) => hit,
        None => {
            let data = match read_confined_file_checked(base_dir, &refs, cap) {
                Ok(Some(d)) => d,
                Ok(None) => return FileProbe::Absent,
                Err(_) => return FileProbe::Rejected,
            };
            let digest = hex::encode(Sha256::digest(&data));
            if stable {
                if let Ok(post) = std::fs::symlink_metadata(&key.path) {
                    let (pd, pi, pm) = meta_dev_ino_mtime(&post);
                    if !post.file_type().is_symlink()
                        && (pd, pi, post.len(), pm) == (dev, ino, len, mtime_ns)
                    {
                        cache.put_digest(key, digest.clone());
                    }
                }
            }
            digest
        }
    };
    let Ok(etag) = HeaderValue::from_str(&format!("W/\"{sha256}\"")) else {
        return FileProbe::Rejected;
    };
    FileProbe::Present {
        file: OverlayFileRef {
            base_dir: base_dir.to_path_buf(),
            segs: segs.to_vec(),
            sha256,
            etag,
        },
        len,
    }
}

fn should_skip_plugin_overlay_dir(seg: &str) -> bool {
    seg.starts_with('.') || matches!(seg, "node_modules" | "tests" | "__tests__")
}

fn walk_plugin_overlay_subdir(
    cache: &mut OverlayCache,
    pdir: &Path,
    segs: &mut Vec<String>,
    depth: usize,
    out: &mut BTreeMap<String, (OverlayFileRef, usize)>,
) -> Result<(), ()> {
    if depth > MAX_OVERLAY_TREE_DEPTH {
        return Err(());
    }
    let cur = segs.iter().fold(pdir.to_path_buf(), |acc, s| acc.join(s));
    let rd = std::fs::read_dir(&cur).map_err(|_| ())?;
    let mut entries: Vec<String> = Vec::new();
    for ent in rd {
        let ent = ent.map_err(|_| ())?;
        let os = ent.file_name();
        let Some(name) = os.to_str() else { return Err(()) };
        if !is_clean_overlay_seg(name) || is_proto_segment(name) {
            return Err(());
        }
        entries.push(name.to_string());
    }
    entries.sort();
    for name in entries {
        if name.starts_with('.') {
            continue;
        }
        let child = cur.join(&name);
        let meta = match std::fs::symlink_metadata(&child) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(()),
        };
        if meta.file_type().is_symlink() {
            return Err(());
        }
        if meta.is_dir() {
            if should_skip_plugin_overlay_dir(&name) {
                continue;
            }
            segs.push(name);
            let res = walk_plugin_overlay_subdir(cache, pdir, segs, depth + 1, out);
            segs.pop();
            res?;
        } else if meta.is_file() {
            segs.push(name);
            let rel = segs.join("/");
            if strict_asset_mime(&rel).is_some() {
                match probe_confined_file(cache, pdir, segs, MAX_UI_ASSET_BYTES) {
                    FileProbe::Present { file, len } => {
                        out.insert(rel, (file, len as usize));
                    }
                    FileProbe::Absent => {}
                    FileProbe::Rejected => {
                        segs.pop();
                        return Err(());
                    }
                }
            }
            segs.pop();
        } else {
            return Err(());
        }
    }
    Ok(())
}

fn compute_pack_digest_sha16(files: &BTreeMap<String, (String, usize)>) -> String {
    let identical_css_mirrors: BTreeSet<&str> = files
        .iter()
        .filter_map(|(rel, (digest, len))| {
            let rest = rel.strip_prefix("ui/")?;
            (!rest.contains('/')
                && rest.ends_with(".css")
                && files
                    .get(&format!("ui/dist/{rest}"))
                    .is_some_and(|(dd, dl)| dd == digest && dl == len))
            .then_some(rel.as_str())
        })
        .collect();
    let mut hasher = Sha256::new();
    for (rel, (digest, len)) in files {
        if !identical_css_mirrors.contains(rel.as_str()) {
            hasher.update(format!("{rel}\0{digest}\0{len}\n").as_bytes());
        }
    }
    hex::encode(&hasher.finalize()[..8])
}

fn hash_pack_split(
    tag: &str,
    name: &str,
    files: &BTreeMap<String, (String, usize)>,
    non_css_h: &mut Sha256,
    css_h: &mut Sha256,
) {
    let hdr = format!("{tag}:{name}\0");
    non_css_h.update(hdr.as_bytes());
    css_h.update(hdr.as_bytes());
    for (rel, (digest, len)) in files {
        let rec = format!("{rel}\0{digest}\0{len}\n");
        if rel.ends_with(".css") {
            css_h.update(rec.as_bytes());
        } else {
            non_css_h.update(rec.as_bytes());
        }
    }
}

fn build_overlay_mvp_plugins_json(
    base_path: &str,
    ov_state: &OverlayState,
    manifest: &AssetManifest,
    overlaid: &HashMap<String, OverlaidPluginPack>,
    overlaid_manifest_att: &BTreeMap<String, Vec<AttachmentSourceDescriptor>>,
    rejected: &BTreeSet<String>,
) -> (Bytes, HeaderValue) {
    let hash = manifest.asset_manifest_hash.as_str();
    let ui_version = manifest.ui_version.as_str();
    let mut ui_assets: Vec<String> = manifest
        .assets
        .keys()
        .filter(|k| strict_asset_mime(k).is_some())
        .map(|k| prefix_base_path(base_path, &format!("/assets/{hash}/{k}")))
        .collect();
    ui_assets.sort();

    let mut plugins: BTreeMap<(String, String), (Vec<String>, Option<EmbeddedRing1PackMeta>)> =
        BTreeMap::new();
    for ((name, base_sha), base_files) in &ov_state.base_packs {
        if rejected.contains(name) || ov_state.pack_state.disabled.contains(name) {
            continue;
        }
        let base_key = (name.clone(), base_sha.clone());
        let base_meta = ov_state.pack_state.metas.get(&base_key).cloned();
        if let Some(pack) = overlaid.get(name).filter(|p| p.base_sha16 == *base_sha) {
            let meta = pack.overlaid_meta.clone().or(base_meta);
            let files: Vec<String> = pack.all_files.iter().cloned().collect();
            if let Some(ref packed) = pack.packed {
                let filtered = packed.filter_asset_files(files, meta.as_ref());
                plugins.insert((name.clone(), packed.packed_sha16.clone()), (filtered, meta));
            } else {
                plugins.insert((name.clone(), pack.sha16.clone()), (files, meta));
            }
        } else {
            let files: Vec<String> = base_files.keys().cloned().collect();
            if let Some(packed) = ov_state
                .pack_state
                .packed_by_raw
                .get(&base_key)
                .and_then(|psha| {
                    ov_state.pack_state.packed_plugins.get(&(name.clone(), psha.clone()))
                })
            {
                let filtered = packed.filter_asset_files(files, base_meta.as_ref());
                plugins.insert((name.clone(), packed.packed_sha16.clone()), (filtered, base_meta));
            } else {
                plugins.insert((name.clone(), base_sha.clone()), (files, base_meta));
            }
        }
    }
    let mut manifest_att = BTreeMap::new();
    for (plugin, sources) in &ov_state.pack_state.manifest_only_attachment_sources {
        if rejected.contains(plugin) || ov_state.pack_state.disabled.contains(plugin) {
            continue;
        }
        let eff = overlaid_manifest_att.get(plugin).unwrap_or(sources);
        manifest_att.insert(plugin.clone(), eff.clone());
    }
    let items = plugins
        .into_iter()
        .map(|((name, sha16), (files, meta))| (name, sha16, files, meta));
    let raw = render_mvp_plugins_json(
        RenderMvpPluginsCtx {
            ui_version,
            hash,
            base_path,
            ui_assets,
            extra_attachment_sources: &manifest_att,
            disabled_set: &ov_state.pack_state.disabled,
            rejected_set: rejected,
            feedback: &ov_state.feedback,
            user_name: ov_state.user_name.as_deref(),
        },
        items,
    );
    let etag = weak_etag(&raw).unwrap_or_else(|| HeaderValue::from_static("W/\"0\""));
    (raw, etag)
}

fn rewrite_html_meta_content(html: &str, name: &str, old_vals: &[&str], new_val: &str) -> String {
    let mut out = String::with_capacity(html.len() + 16);
    let mut rest = html;
    while let Some(lt) = rest.find("<meta") {
        out.push_str(&rest[..lt]);
        let after = &rest[lt..];
        let is_meta_tag = after
            .as_bytes()
            .get(5)
            .is_some_and(|b| b.is_ascii_whitespace());
        let Some(gt) = (if is_meta_tag { after.find('>') } else { None }) else {
            out.push_str(&after[..5]);
            rest = &after[5..];
            continue;
        };
        let tag = &after[..=gt];
        let matches_name = tag.contains(&format!("name=\"{name}\""))
            || tag.contains(&format!("name='{name}'"));
        if matches_name {
            let mut replaced: Option<String> = None;
            for old in old_vals.iter().copied().filter(|s| !s.is_empty()) {
                for q in ['"', '\''] {
                    let needle = format!("content={q}{old}{q}");
                    if tag.contains(&needle) {
                        let repl = format!("content={q}{}{q}", crate::frame::escape_html(new_val));
                        replaced = Some(tag.replacen(&needle, &repl, 1));
                        break;
                    }
                }
                if replaced.is_some() {
                    break;
                }
            }
            out.push_str(replaced.as_deref().unwrap_or(tag));
        } else {
            out.push_str(tag);
        }
        rest = &after[gt + 1..];
    }
    out.push_str(rest);
    out
}

fn rewrite_overlay_shell_html(
    txt: &str,
    base_hash: &str,
    eff_hash: &str,
    base_ui_version: &str,
    eff_ui_version: &str,
) -> Option<String> {
    let hash_changed = eff_hash != base_hash && base_hash != "none";
    let ver_changed = eff_ui_version != base_ui_version;
    if !hash_changed && !ver_changed {
        return None;
    }
    let mut out = if hash_changed {
        let from = format!("/assets/{base_hash}/");
        let to = format!("/assets/{eff_hash}/");
        let step = if txt.contains(&from) { txt.replace(&from, &to) } else { txt.to_string() };
        rewrite_html_meta_content(&step, "imp-asset-manifest", &[base_hash], eff_hash)
    } else {
        txt.to_string()
    };
    if ver_changed {
        let candidates: &[&str] = if base_hash != "none" && base_hash != base_ui_version {
            &[base_ui_version, base_hash]
        } else {
            &[base_ui_version]
        };
        out = rewrite_html_meta_content(&out, "imp-ui-build-id", candidates, eff_ui_version);
    }
    (out != txt).then_some(out)
}

fn refresh_overlay_sync(state: &HostState, ov: &OverlayState) -> Option<Arc<OverlaySnapshot>> {
    let root_state = resolve_overlay_root(&ov.cfg.root);
    let (canon, dev, ino, mtime_ns) = match root_state {
        OverlayRoot::Absent => {
            let mut cache = lock_or_recover(&ov.cache);
            cache.last_steady_root = None;
            cache.snapshot = None;
            return None;
        }
        OverlayRoot::Rejected => {
            let mut h = Sha256::new();
            h.update(b"imp-static-overlay-v1\0root-rejected\0");
            h.update(ov.base_ui_version.as_bytes());
            let mut ver = hex::encode(&h.finalize()[..8]);
            if ver == ov.base_ui_version {
                ver = hex::encode(&Sha256::digest(ver.as_bytes())[..8]);
            }
            let key = ([0xff; 32], PathBuf::new(), 0, 0, 0);
            let mut cache = lock_or_recover(&ov.cache);
            cache.last_steady_root = None;
            if let Some(prev) = cache.snapshot.as_ref().filter(|s| s.cache_key == key) {
                return Some(Arc::clone(prev));
            }
            let mut mf = state.manifest.clone();
            mf.assets.clear();
            let empty_hash = compute_asset_manifest_hash(&mf.assets);
            mf.asset_manifest_hash = empty_hash.clone();
            mf.ui_version = ver.clone();
            let (hello_json, config_json) = proxy::build_discovery_json(
                &ver,
                &empty_hash,
                &state.base_path,
                &state.stores,
                ov.default_store.as_deref(),
                &ov.feedback,
            );
            let mut rejected_plugins: BTreeSet<String> =
                ov.base_packs.keys().map(|(n, _)| n.clone()).collect();
            rejected_plugins
                .extend(ov.pack_state.manifest_only_attachment_sources.keys().cloned());
            let mvp_plugins_json = build_overlay_mvp_plugins_json(
                &state.base_path,
                ov,
                &mf,
                &HashMap::new(),
                &BTreeMap::new(),
                &rejected_plugins,
            );
            let snap = Arc::new(OverlaySnapshot {
                cache_key: key,
                manifest: mf,
                probe_json: build_probe_json(&state.boot_id, &ver),
                hello_json,
                config_json,
                version_json: build_version_json(&ver, &empty_hash),
                mvp_plugins_json,
                ui_rejected: true,
                rejected_ui_keys: BTreeSet::new(),
                ui_files: HashMap::new(),
                rejected_root_docs: BTreeSet::new(),
                root_docs: HashMap::new(),
                rewritten_shells: HashMap::new(),
                rejected_plugins,
                overlaid_plugins: HashMap::new(),
            });
            cache.snapshot = Some(Arc::clone(&snap));
            return Some(snap);
        }
        OverlayRoot::Present { canon, dev, ino, mtime_ns } => (canon, dev, ino, mtime_ns),
    };

    let mut cache = lock_or_recover(&ov.cache);
    if let (Some((prev_canon, prev_dev, prev_ino, prev_mtime, at)), Some(prev_snap)) =
        (&cache.last_steady_root, &cache.snapshot)
    {
        if *prev_canon == canon
            && *prev_dev == dev
            && *prev_ino == ino
            && *prev_mtime == mtime_ns
            && at.elapsed() < OVERLAY_STEADY_STATE_TTL
        {
            return Some(Arc::clone(prev_snap));
        }
    }
    let mut ver_h = Sha256::new();
    ver_h.update(b"imp-static-overlay-v1\0");
    ver_h.update(ov.base_ui_version.as_bytes());
    ver_h.update(b"\0");
    // Keep CSS entries in a separate 8-hex suffix so CSS-only overlay swaps
    // preserve the `<non_css_8hex><css_8hex>` prefix read by `isCssOnlyBuildChange`.
    let mut css_h = Sha256::new();
    css_h.update(b"imp-static-overlay-css-v1\0");
    css_h.update(ov.base_ui_version.as_bytes());
    css_h.update(b"\0");
    let mut content_h = Sha256::new();
    let mut differs = false;

    let mut ui_rejected = false;
    let mut rejected_ui_keys = BTreeSet::new();
    let mut ui_files = HashMap::new();
    let mut rejected_root_docs = BTreeSet::new();
    let mut root_docs = HashMap::new();
    let mut mf_assets = ov.base_ui_assets.clone();
    let mut manifest_mutated = false;

    match resolve_confined_subdir(&canon, Path::new("clients/web")) {
        ConfinedDir::Absent => {}
        ConfinedDir::Rejected => {
            ui_rejected = true;
            differs = true;
            manifest_mutated = true;
            mf_assets.clear();
            ver_h.update(b"ui:rejected\0");
            content_h.update(b"ui:rejected\0");
        }
        ConfinedDir::Present(ui_dir) => {
            // Merge any valid disk `clients/web/dist/asset_manifest.json` keys so newly-added TS/CSS files
            // staged via `build_frontend.sh` are discoverable alongside embedded keys.
            let mf_segs = vec!["dist".to_string(), "asset_manifest.json".to_string()];
            match probe_confined_file(&mut cache, &ui_dir, &mf_segs, MAX_DOC_BYTES) {
                FileProbe::Rejected => {
                    ui_rejected = true;
                    differs = true;
                    manifest_mutated = true;
                    mf_assets.clear();
                    ver_h.update(b"ui:manifest-rejected\0");
                    content_h.update(b"ui:manifest-rejected\0");
                }
                FileProbe::Present { file, .. } => {
                    let parsed_assets = match cache.parsed_manifest.as_ref() {
                        Some((cached_sha, assets)) if *cached_sha == file.sha256 => {
                            Some(assets.clone())
                        }
                        _ => read_confined_file_checked(
                            &ui_dir,
                            &["dist", "asset_manifest.json"],
                            MAX_DOC_BYTES,
                        )
                        .ok()
                        .flatten()
                        .and_then(|raw| {
                            let raw_sha = hex::encode(Sha256::digest(&raw));
                            let parsed = serde_json::from_slice::<AssetManifest>(&raw).ok()?;
                            let filtered: BTreeMap<String, AssetManifestEntry> = parsed
                                .assets
                                .into_iter()
                                .filter(|(k, _)| {
                                    !map_logical_ui_path_to_disk(k).is_empty()
                                        && strict_asset_mime(k).is_some()
                                })
                                .collect();
                            cache.parsed_manifest = Some((raw_sha, filtered.clone()));
                            Some(filtered)
                        }),
                    };
                    if let Some(assets) = parsed_assets {
                        for (k, entry) in assets {
                            mf_assets.entry(k).or_insert_with(|| {
                                manifest_mutated = true;
                                entry
                            });
                        }
                    }
                }
                FileProbe::Absent => {}
            }

            if !ui_rejected {
                let keys: Vec<String> = mf_assets.keys().cloned().collect();
                for key in keys {
                    let mut chosen: Option<FileProbe> = None;
                    for cand in map_logical_ui_path_to_disk(&key) {
                        match probe_confined_file(&mut cache, &ui_dir, &cand, MAX_UI_ASSET_BYTES) {
                            FileProbe::Absent => continue,
                            other => {
                                chosen = Some(other);
                                break;
                            }
                        }
                    }
                    match chosen {
                        None | Some(FileProbe::Absent) => {
                            if !ov.base_ui_assets.contains_key(&key)
                                && !state.embedded.contains_key(&format!("assets/{key}"))
                            {
                                mf_assets.remove(&key);
                                manifest_mutated = true;
                            }
                        }
                        Some(FileProbe::Rejected) => {
                            mf_assets.remove(&key);
                            rejected_ui_keys.insert(key.clone());
                            manifest_mutated = true;
                            differs = true;
                            content_h.update(format!("u-rej:{key}\n").as_bytes());
                            ver_h.update(format!("u-rej:{key}\n").as_bytes());
                        }
                        Some(FileProbe::Present { file, len }) => {
                            content_h.update(format!("u:{key}:{}:{len}\n", file.sha256).as_bytes());
                            if let Some(entry) = mf_assets.get_mut(&key) {
                                if entry.sha256 != file.sha256 {
                                    entry.sha16 = file.sha256[..16].to_string();
                                    entry.sha256 = file.sha256.clone();
                                    entry.bytes = len;
                                    manifest_mutated = true;
                                    differs = true;
                                }
                            }
                            ui_files.insert(key, file);
                        }
                    }
                }

                // Also probe direct disk-staged CSS bundle overrides (`ui/{dist/,}bundle.css` and
                // `clients/web/{dist/,}components-extra.css`) so pre-bundled overlays stay discoverable,
                // hashed into `ui_version`, and fail closed on symlinks.
                let extra_css_logical = format!("ui/{}", UiCssBundleKind::Extra.file_name());
                let extra_css_file = UiCssBundleKind::Extra.file_name();
                for (logical, candidates) in [
                    (
                        UI_CSS_BUNDLE_LOGICAL,
                        [&["bundle.css"][..], &["dist", "bundle.css"][..]],
                    ),
                    (
                        extra_css_logical.as_str(),
                        [&[extra_css_file][..], &["dist", extra_css_file][..]],
                    ),
                ] {
                    let mut hit: Option<FileProbe> = None;
                    for cand in candidates {
                        let segs: Vec<String> = cand.iter().map(|s| (*s).to_string()).collect();
                        match probe_confined_file(&mut cache, &ui_dir, &segs, MAX_UI_ASSET_BYTES) {
                            FileProbe::Absent => continue,
                            other => {
                                hit = Some(other);
                                break;
                            }
                        }
                    }
                    match hit {
                        None | Some(FileProbe::Absent) => {}
                        Some(FileProbe::Rejected) => {
                            mf_assets.remove(logical);
                            rejected_ui_keys.insert(logical.to_string());
                            manifest_mutated = true;
                            differs = true;
                            content_h.update(format!("u-rej:{logical}\n").as_bytes());
                            ver_h.update(format!("u-rej:{logical}\n").as_bytes());
                        }
                        Some(FileProbe::Present { file, len }) => {
                            content_h
                                .update(format!("u:{logical}:{}:{len}\n", file.sha256).as_bytes());
                            let entry = AssetManifestEntry {
                                sha16: file.sha256[..16].to_string(),
                                sha256: file.sha256.clone(),
                                bytes: len,
                                gzip_bytes: len,
                                mime: "text/css; charset=utf-8".into(),
                            };
                            if mf_assets.get(logical).map(|e| &e.sha256) != Some(&entry.sha256) {
                                mf_assets.insert(logical.to_string(), entry);
                                manifest_mutated = true;
                                differs = true;
                            }
                            ui_files.insert(logical.to_string(), file);
                        }
                    }
                }

                let doc_specs: &[(&str, &[&[&str]], u64)] = &[
                    ("index.html", &[&["index.html"]], MAX_UI_ASSET_BYTES),
                    ("shell.html", &[&["shell.html"]], MAX_UI_ASSET_BYTES),
                    ("sw.js", &[&["sw.js"], &["dist", "sw.js"]], MAX_UI_ASSET_BYTES),
                    (
                        "manifest.webmanifest",
                        &[&["static", "manifest.webmanifest"], &["manifest.webmanifest"]],
                        MAX_UI_ASSET_BYTES,
                    ),
                    ("dist/llms.txt", &[&["dist", "llms.txt"]], MAX_DOC_BYTES),
                    (
                        "dist/custom-elements.json",
                        &[&["dist", "custom-elements.json"]],
                        MAX_DOC_BYTES,
                    ),
                ];
                for &(logical, candidates, cap) in doc_specs {
                    let mut hit: Option<FileProbe> = None;
                    for cand in candidates {
                        let segs: Vec<String> = cand.iter().map(|s| (*s).to_string()).collect();
                        match probe_confined_file(&mut cache, &ui_dir, &segs, cap) {
                            FileProbe::Absent => continue,
                            other => {
                                hit = Some(other);
                                break;
                            }
                        }
                    }
                    match hit {
                        None | Some(FileProbe::Absent) => {}
                        Some(FileProbe::Rejected) => {
                            rejected_root_docs.insert(logical.to_string());
                            differs = true;
                            content_h.update(format!("d-rej:{logical}\n").as_bytes());
                            ver_h.update(format!("d-rej:{logical}\n").as_bytes());
                        }
                        Some(FileProbe::Present { file, len }) => {
                            content_h
                                .update(format!("d:{logical}:{}:{len}\n", file.sha256).as_bytes());
                            if ov.base_doc_hashes.get(logical) != Some(&file.sha256) {
                                differs = true;
                                ver_h.update(
                                    format!("d:{logical}:{}:{len}\n", file.sha256).as_bytes(),
                                );
                            }
                            root_docs.insert(logical.to_string(), file);
                        }
                    }
                }
            }
        }
    }

    let eff_hash = if manifest_mutated {
        let h = compute_asset_manifest_hash(&mf_assets);
        if h != ov.base_manifest_hash {
            differs = true;
        }
        h
    } else {
        ov.base_manifest_hash.clone()
    };
    ver_h.update(b"mf:\0");
    css_h.update(b"mf:\0");
    for (key, entry) in &mf_assets {
        let rec = format!("{key}\0{}\0{}\0{}\n", entry.sha256, entry.bytes, entry.mime);
        if key.ends_with(".css") {
            css_h.update(rec.as_bytes());
        } else {
            ver_h.update(rec.as_bytes());
        }
    }
    content_h.update(eff_hash.as_bytes());

    // Scan `<canon>/agent/{ui,assets}/**` (logical plugin `agents`) and
    // `<canon>/<plugin_subdir>/<plugin>/{ui,assets}/**` in deterministic order.
    let mut rejected_plugins = BTreeSet::new();
    let mut plugin_dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut record_plugin_dir = |parent: &Path, rel: &Path, name: String| {
        if rejected_plugins.contains(&name) || plugin_dirs.contains_key(&name) {
            return;
        }
        match resolve_confined_subdir(parent, rel) {
            ConfinedDir::Absent => {}
            ConfinedDir::Rejected => {
                rejected_plugins.insert(name);
            }
            ConfinedDir::Present(pdir) => {
                let mut has_overlay_content = false;
                let mut bad = false;
                for asub in ["ui", "assets"] {
                    match std::fs::symlink_metadata(pdir.join(asub)) {
                        Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {
                            has_overlay_content = true;
                        }
                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                        _ => {
                            bad = true;
                            break;
                        }
                    }
                }
                let is_known_manifest_plugin = ov.base_packs.keys().any(|(n, _)| n == &name)
                    || (ov.pack_state.manifest_only_attachment_sources.contains_key(&name)
                        && !ov.pack_state.disabled.contains(&name));
                if !bad && is_known_manifest_plugin {
                    match std::fs::symlink_metadata(pdir.join("plugin.toml")) {
                        Ok(m) if !m.file_type().is_symlink() && m.is_file() => {
                            has_overlay_content = true;
                        }
                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                        _ => {
                            bad = true;
                        }
                    }
                }
                if bad {
                    rejected_plugins.insert(name);
                } else if has_overlay_content {
                    plugin_dirs.insert(name, pdir);
                }
            }
        }
    };
    record_plugin_dir(&canon, Path::new("agent"), "agents".to_string());
    let mut reject_all_known = false;
    for sub in &ov.cfg.plugin_subdirs {
        let sub_dir = match resolve_confined_subdir(&canon, sub) {
            ConfinedDir::Absent => continue,
            ConfinedDir::Present(d) => d,
            ConfinedDir::Rejected => {
                differs = true;
                let tag = format!("psub-rej:{}\n", sub.display());
                ver_h.update(tag.as_bytes());
                content_h.update(tag.as_bytes());
                reject_all_known = true;
                continue;
            }
        };
        let Ok(rd) = std::fs::read_dir(&sub_dir) else { continue };
        let mut names = Vec::new();
        for ent in rd.flatten() {
            if let Some(name) = ent.file_name().to_str() {
                if name.starts_with('.') {
                    continue;
                }
                if is_valid_plugin_ident(name) && is_clean_overlay_seg(name) && !is_proto_segment(name)
                {
                    names.push(name.to_string());
                }
            }
        }
        names.sort();
        for name in names {
            let rel = PathBuf::from(&name);
            record_plugin_dir(&sub_dir, &rel, name);
        }
    }
    if reject_all_known {
        for (name, _) in ov.base_packs.keys() {
            rejected_plugins.insert(name.clone());
        }
        rejected_plugins
            .extend(ov.pack_state.manifest_only_attachment_sources.keys().cloned());
    }

    let mut overlaid_manifest_att: BTreeMap<String, Vec<AttachmentSourceDescriptor>> =
        BTreeMap::new();
    let mut overlaid_plugins = HashMap::new();
    let mut all_plugin_names: BTreeSet<String> =
        ov.base_packs.keys().map(|(n, _)| n.clone()).collect();
    all_plugin_names
        .extend(ov.pack_state.manifest_only_attachment_sources.keys().cloned());
    all_plugin_names.extend(plugin_dirs.keys().cloned());
    all_plugin_names.extend(rejected_plugins.iter().cloned());

    for name in all_plugin_names {
        if rejected_plugins.contains(&name) {
            differs = true;
            let tag = format!("p-rej:{name}\n");
            ver_h.update(tag.as_bytes());
            content_h.update(tag.as_bytes());
            continue;
        }
        if let Some(pdir) = plugin_dirs.get(&name) {
            let mut found: BTreeMap<String, (OverlayFileRef, usize)> = BTreeMap::new();
            let mut bad = false;
            for asub in ["ui", "assets"] {
                let sub_path = pdir.join(asub);
                match std::fs::symlink_metadata(&sub_path) {
                    Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {
                        let mut segs = vec![asub.to_string()];
                        if walk_plugin_overlay_subdir(&mut cache, pdir, &mut segs, 1, &mut found)
                            .is_err()
                        {
                            bad = true;
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    _ => {
                        bad = true;
                        break;
                    }
                }
            }
            let primary_base = ov
                .base_packs
                .iter()
                .filter(|((n, _), _)| n == &name)
                .max_by_key(|((n, s), _)| ov.pack_state.metas.contains_key(&(n.clone(), s.clone())));
            let is_manifest_only = primary_base.is_none()
                && ov.pack_state.manifest_only_attachment_sources.contains_key(&name)
                && !ov.pack_state.disabled.contains(&name);
            let base_toml_sha = if let Some(((_, base_sha), _)) = primary_base {
                ov.pack_state
                    .metas
                    .get(&(name.clone(), base_sha.clone()))
                    .and_then(|m| m.toml_sha256.as_deref())
            } else if is_manifest_only {
                ov.pack_state.manifest_only_toml_sha256.get(&name).map(String::as_str)
            } else {
                None
            };
            let mut overlaid_toml_sha: Option<String> = None;
            let mut overlaid_toml_raw: Option<String> = None;
            if !bad && (primary_base.is_some() || is_manifest_only) {
                let toml_segs = vec!["plugin.toml".to_string()];
                match probe_confined_file(&mut cache, pdir, &toml_segs, MAX_DOC_BYTES) {
                    FileProbe::Absent => {}
                    FileProbe::Rejected => {
                        bad = true;
                    }
                    FileProbe::Present { file, len } => {
                        content_h
                            .update(format!("pt:{name}:{}:{len}\n", file.sha256).as_bytes());
                        if base_toml_sha != Some(file.sha256.as_str()) {
                            match read_confined_file_checked(pdir, &["plugin.toml"], MAX_DOC_BYTES) {
                                Ok(Some(bytes))
                                    if hex::encode(Sha256::digest(&bytes)) == file.sha256 =>
                                {
                                    match String::from_utf8(bytes) {
                                        Ok(txt) => {
                                            overlaid_toml_sha = Some(file.sha256);
                                            overlaid_toml_raw = Some(txt);
                                        }
                                        Err(_) => {
                                            bad = true;
                                        }
                                    }
                                }
                                _ => {
                                    bad = true;
                                }
                            }
                        }
                    }
                }
            }
            if bad {
                rejected_plugins.insert(name.clone());
                differs = true;
                let tag = format!("p-rej:{name}\n");
                ver_h.update(tag.as_bytes());
                content_h.update(tag.as_bytes());
                continue;
            }
            if let Some(((_, base_sha), base_files)) = primary_base {
                let mut merged = base_files.clone();
                let mut disk_files = HashMap::new();
                for (rel, (fref, len)) in found {
                    content_h.update(format!("pf:{name}:{rel}:{}:{len}\n", fref.sha256).as_bytes());
                    merged.insert(rel.clone(), (fref.sha256.clone(), len));
                    disk_files.insert(rel, fref);
                }
                let overlaid_meta = match overlaid_toml_raw.as_deref() {
                    Some(raw_toml) => match parse_ring1_pack_meta(&name, raw_toml, &merged) {
                        Ok(m) => Some(m),
                        Err(err) => {
                            eprintln!(
                                "[impromptu-ui] warning: rejecting overlaid plugin '{name}': {}",
                                redact_secrets(&err)
                            );
                            rejected_plugins.insert(name.clone());
                            differs = true;
                            let tag = format!("p-rej:{name}\n");
                            ver_h.update(tag.as_bytes());
                            content_h.update(tag.as_bytes());
                            continue;
                        }
                    },
                    None => None,
                };
                let sha16 = compute_pack_digest_sha16(&merged);
                if sha16 != *base_sha || overlaid_toml_sha.is_some() {
                    differs = true;
                }
                hash_pack_split("p", &name, &merged, &mut ver_h, &mut css_h);
                if let Some(tsha) = overlaid_toml_sha {
                    ver_h.update(format!("pt:{name}:{tsha}\n").as_bytes());
                }
                if !disk_files.is_empty() || overlaid_meta.is_some() {
                    let all_files: BTreeSet<String> = merged.into_keys().collect();
                    let base_key = (name.clone(), base_sha.clone());
                    let is_ring1 = state.embedded_plugins.ring1.contains(&base_key);
                    let frame_only = overlaid_meta
                        .as_ref()
                        .or_else(|| ov.pack_state.metas.get(&base_key))
                        .is_some_and(|m| m.frame_only);
                    let packed = if is_ring1 && !frame_only {
                        if let Some(prev_pack) = cache
                            .snapshot
                            .as_ref()
                            .and_then(|s| s.overlaid_plugins.get(&name))
                            .filter(|p| p.sha16 == sha16 && p.packed.is_some())
                        {
                            prev_pack.packed.clone()
                        } else {
                            pack_overlaid_plugin(state, &name, base_sha, &sha16, &all_files, &disk_files)
                        }
                    } else {
                        None
                    };
                    overlaid_plugins.insert(
                        name,
                        OverlaidPluginPack {
                            sha16,
                            base_sha16: base_sha.clone(),
                            all_files,
                            disk_files,
                            overlaid_meta,
                            packed,
                        },
                    );
                }
            } else if is_manifest_only {
                if let Some(raw_toml) = overlaid_toml_raw.as_deref() {
                    let empty_files: BTreeMap<String, ()> = BTreeMap::new();
                    match parse_ring1_pack_meta(&name, raw_toml, &empty_files) {
                        Ok(m) => {
                            differs = true;
                            if let Some(tsha) = overlaid_toml_sha {
                                ver_h.update(format!("pt:{name}:{tsha}\n").as_bytes());
                            }
                            overlaid_manifest_att.insert(name, m.attachment_sources);
                        }
                        Err(err) => {
                            eprintln!(
                                "[impromptu-ui] warning: rejecting overlaid plugin '{name}': {}",
                                redact_secrets(&err)
                            );
                            rejected_plugins.insert(name.clone());
                            differs = true;
                            let tag = format!("p-rej:{name}\n");
                            ver_h.update(tag.as_bytes());
                            content_h.update(tag.as_bytes());
                        }
                    }
                }
            } else if !found.is_empty() {
                let digest_map: BTreeMap<String, (String, usize)> = found
                    .into_iter()
                    .map(|(rel, (fref, len))| (rel, (fref.sha256, len)))
                    .collect();
                let sha16 = compute_pack_digest_sha16(&digest_map);
                differs = true;
                let tag = format!("p-ext:{name}:{sha16}\n");
                hash_pack_split("p-ext", &name, &digest_map, &mut ver_h, &mut css_h);
                content_h.update(tag.as_bytes());
            }
        } else {
            for ((n, _), base_files) in &ov.base_packs {
                if n == &name {
                    hash_pack_split("p", &name, base_files, &mut ver_h, &mut css_h);
                }
            }
        }
    }

    let content_digest: [u8; 32] = content_h.finalize().into();
    let checked_at = std::time::Instant::now();
    let cache_key = (content_digest, canon.clone(), dev, ino, mtime_ns);
    if let Some(prev) = cache.snapshot.as_ref().filter(|s| s.cache_key == cache_key).map(Arc::clone)
    {
        cache.last_steady_root = Some((canon, dev, ino, mtime_ns, checked_at));
        return Some(prev);
    }

    let eff_ui_version = if differs {
        let prefix = hex::encode(&ver_h.finalize()[..4]);
        let mut suffix = hex::encode(&css_h.finalize()[..4]);
        let mut v = format!("{prefix}{suffix}");
        if v == ov.base_ui_version {
            let mut bump = Sha256::new();
            bump.update(v.as_bytes());
            bump.update([1u8]);
            suffix = hex::encode(&bump.finalize()[..4]);
            v = format!("{prefix}{suffix}");
        }
        v
    } else {
        ov.base_ui_version.clone()
    };

    let manifest = AssetManifest {
        schema_version: state.manifest.schema_version,
        ui_version: eff_ui_version.clone(),
        asset_manifest_hash: eff_hash.clone(),
        theme_bootstrap: state.manifest.theme_bootstrap.clone(),
        assets: mf_assets,
    };
    let mut rewritten_shells = HashMap::new();
    for shell in ["index.html", "shell.html"] {
        if !root_docs.contains_key(shell) {
            if let Some((raw, _)) = state.embedded.get(shell) {
                if let Ok(txt) = std::str::from_utf8(raw) {
                    if let Some(updated_txt) = rewrite_overlay_shell_html(
                        txt,
                        &ov.base_manifest_hash,
                        &eff_hash,
                        &ov.base_ui_version,
                        &eff_ui_version,
                    ) {
                        let updated = Bytes::from(updated_txt);
                        if let Some(etag) = weak_etag(&updated) {
                            rewritten_shells.insert(shell.to_string(), (updated, etag));
                        }
                    }
                }
            }
        }
    }

    let (hello_json, config_json) = proxy::build_discovery_json(
        &eff_ui_version,
        &eff_hash,
        &state.base_path,
        &state.stores,
        ov.default_store.as_deref(),
        &ov.feedback,
    );
    let mvp_plugins_json = build_overlay_mvp_plugins_json(
        &state.base_path,
        ov,
        &manifest,
        &overlaid_plugins,
        &overlaid_manifest_att,
        &rejected_plugins,
    );
    let snap = Arc::new(OverlaySnapshot {
        cache_key,
        manifest,
        probe_json: build_probe_json(&state.boot_id, &eff_ui_version),
        hello_json,
        config_json,
        version_json: build_version_json(&eff_ui_version, &eff_hash),
        mvp_plugins_json,
        ui_rejected,
        rejected_ui_keys,
        ui_files,
        rejected_root_docs,
        root_docs,
        rewritten_shells,
        rejected_plugins,
        overlaid_plugins,
    });
    cache.last_steady_root = Some((
        snap.cache_key.1.clone(),
        dev,
        ino,
        mtime_ns,
        checked_at,
    ));
    cache.snapshot = Some(Arc::clone(&snap));
    Some(snap)
}

pub(super) async fn refresh_overlay(state: &Arc<HostState>) -> Option<Arc<OverlaySnapshot>> {
    state.overlay.as_ref()?;
    let st = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let ov = st.overlay.as_ref()?;
        refresh_overlay_sync(&st, ov)
    })
    .await
    .ok()
    .flatten()
}

async fn read_verified_overlay_file(
    file: OverlayFileRef,
    cap: u64,
    cond: Option<&HeaderMap>,
) -> Result<Lookup, StatusCode> {
    let matches_inm =
        cond.is_some_and(|h| file.etag.to_str().is_ok_and(|s| if_none_match_weak(h, s)));
    let etag = file.etag.clone();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Option<Bytes>, StatusCode> {
        let refs: Vec<&str> = file.segs.iter().map(String::as_str).collect();
        let Some(data) =
            read_confined_file_checked(&file.base_dir, &refs, cap).map_err(|_| StatusCode::NOT_FOUND)?
        else {
            return Ok(None);
        };
        if hex::encode(Sha256::digest(&data)) != file.sha256 {
            return Ok(None);
        }
        Ok(Some(Bytes::from(data)))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    let Some(bytes) = bytes else { return Ok(Lookup::Absent) };
    Ok(if matches_inm { Lookup::NotModified(etag) } else { Lookup::Found(bytes, etag) })
}

pub(super) async fn load_overlay_asset(
    state: &Arc<HostState>,
    ov: &OverlaySnapshot,
    rel: &str,
    segs: &[String],
    cap: u64,
    cond: Option<&HeaderMap>,
    for_frame: bool,
) -> Result<Lookup, StatusCode> {
    if segs.first().map(String::as_str) == Some("plugin-assets") {
        if segs.len() < 4 {
            return Ok(Lookup::Absent);
        }
        let (plugin, sha16) = (&segs[1], &segs[2]);
        if ov.rejected_plugins.contains(plugin) {
            return Ok(Lookup::Absent);
        }
        let tail = segs[3..].join("/");
        if let Some(pack) = ov.overlaid_plugins.get(plugin) {
            let matched_packed = pack.packed.as_ref().filter(|p| p.packed_sha16 == *sha16);
            if pack.sha16 != *sha16 && matched_packed.is_none() {
                return Ok(Lookup::Absent);
            }
            if !for_frame {
                if let Some((bytes, etag)) = matched_packed.and_then(|p| p.chunks.get(&tail)) {
                    return Ok(lookup_pair(bytes, etag, cond));
                }
            }
            if let Some(file) = pack.disk_files.get(&tail) {
                return read_verified_overlay_file(file.clone(), cap, cond).await;
            }
            let base_key = format!("plugin-assets/{plugin}/{}/{tail}", pack.base_sha16);
            return Ok(lookup_embedded(state, &base_key, cond));
        }
        let packed = lookup_embedded_plugin_asset(state, plugin, sha16, &tail, cond, for_frame);
        if !matches!(packed, Lookup::Absent) {
            return Ok(packed);
        }
        return Ok(lookup_embedded(state, rel, cond));
    }

    if ov.ui_rejected {
        return Err(StatusCode::NOT_FOUND);
    }

    if segs.first().map(String::as_str) == Some("assets") && segs.len() >= 2 {
        let (hashed, logical) = if segs.len() >= 3 && is_sha16(&segs[1]) {
            if segs[1] != ov.manifest.asset_manifest_hash {
                return Ok(Lookup::Absent);
            }
            (true, segs[2..].join("/"))
        } else {
            (false, segs[1..].join("/"))
        };
        if ov.rejected_ui_keys.contains(&logical) {
            return Err(StatusCode::NOT_FOUND);
        }
        if let Some(file) = ov.ui_files.get(&logical) {
            return read_verified_overlay_file(file.clone(), cap, cond).await;
        }
        if hashed {
            let base_hash = state
                .overlay
                .as_ref()
                .map_or(state.manifest.asset_manifest_hash.as_str(), |o| o.base_manifest_hash.as_str());
            let base_key = format!("assets/{base_hash}/{logical}");
            let hit = lookup_embedded(state, &base_key, cond);
            if !matches!(hit, Lookup::Absent) {
                return Ok(hit);
            }
            return Ok(lookup_embedded(state, &format!("assets/{logical}"), cond));
        }
        return Ok(lookup_embedded(state, rel, cond));
    }

    if ov.rejected_root_docs.contains(rel) {
        return Err(StatusCode::NOT_FOUND);
    }
    if let Some(file) = ov.root_docs.get(rel) {
        return read_verified_overlay_file(file.clone(), cap, cond).await;
    }
    if let Some((bytes, etag)) = ov.rewritten_shells.get(rel) {
        return Ok(if cond.is_some_and(|h| etag.to_str().is_ok_and(|s| if_none_match_weak(h, s))) {
            Lookup::NotModified(etag.clone())
        } else {
            Lookup::Found(bytes.clone(), etag.clone())
        });
    }
    Ok(lookup_embedded(state, rel, cond))
}

use super::{
    build_probe_json, build_version_json, has_bad_percent_escape, if_none_match_weak,
    lookup_embedded, proxy, serve_bytes_cached, weak_etag, HostState, Lookup, StaticUiHostError,
    JSON_MIME, MAX_DOC_BYTES, MAX_DISK_ETAG_CACHE,
};
use crate::asset_pack::{
    compute_asset_manifest_hash, is_racy_mtime, is_sha16, map_logical_ui_path_to_disk,
    parse_strict_prefixed_path, read_confined_file_checked, stat_confined_file, strict_asset_mime,
    AssetManifest, AssetManifestEntry, EmbeddedPluginAssetPack, MvpPluginOmniboxManifest,
    MAX_UI_ASSET_BYTES,
};
use crate::config::host_io::plugin_spec_from_manifest_toml;
use crate::settings::prefix_base_path;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::pkg::{
    has_proto_key, is_forbidden_sandboxed_capability, is_proto_segment, is_valid_block_kind,
    is_valid_capability_scope, is_wildcard_scope, plugin_block_prefix, validate_ui_write_scope,
    TrustRing, PARADIGM_FRAME_V1, PARADIGM_MCP_APP, PARADIGM_MODULE_V1,
};
use impromptu_core::plugin::{is_spec_enabled_in_config, is_valid_plugin_ident, PluginPolicyConfig};
use impromptu_core::redact::redact_secrets;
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
    pub(super) entry_rel: Option<String>,
    pub(super) boot_rel: Option<String>,
    pub(super) style_rels: Option<Vec<String>>,
    pub(super) omnibox: MvpPluginOmniboxManifest,
    pub(super) capabilities: Vec<String>,
    pub(super) grants_microphone: bool,
    pub(super) blocks: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct EmbeddedPackState {
    pub(super) metas: BTreeMap<(String, String), EmbeddedRing1PackMeta>,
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

fn parse_ring1_pack_meta(
    name: &str,
    raw_toml: &str,
    files: &BTreeMap<String, Bytes>,
) -> Result<EmbeddedRing1PackMeta, String> {
    let doc: serde_json::Value = parse_toml_str(raw_toml)
        .map_err(|e| format!("plugin '{name}' invalid plugin.toml: {}", redact_secrets(&e)))?;
    let mut meta = EmbeddedRing1PackMeta::default();
    if let Some(ui_val) = doc.get("ui").filter(|v| !v.is_null()) {
        let ui = ui_val
            .as_object()
            .ok_or_else(|| format!("plugin '{name}' [ui] must be a table"))?;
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
        if let Some(blocks_val) = ui.get("blocks").filter(|v| !v.is_null()) {
            let arr = blocks_val
                .as_array()
                .ok_or_else(|| format!("plugin '{name}' [[ui.blocks]] must be an array"))?;
            let kind_prefix = format!("{}.", plugin_block_prefix(name));
            let mut seen_kinds = BTreeSet::new();
            let mut module_entry_fallback: Option<String> = None;
            for b in arr {
                let bobj = b
                    .as_object()
                    .ok_or_else(|| format!("plugin '{name}' [[ui.blocks]] entry must be a table"))?;
                let kind = bobj
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .filter(|k| is_valid_block_kind(k) && k.starts_with(&kind_prefix))
                    .ok_or_else(|| format!("plugin '{name}' [[ui.blocks]] has invalid kind"))?;
                if !seen_kinds.insert(kind.to_string()) {
                    continue;
                }
                let mut reps_out = Vec::new();
                if let Some(reps) = bobj.get("representations").and_then(|v| v.as_array()) {
                    for r in reps {
                        let robj = r.as_object().ok_or_else(|| {
                            format!("plugin '{name}' block '{kind}' representation must be a table")
                        })?;
                        let paradigm = robj.get("paradigm").and_then(|v| v.as_str()).ok_or_else(|| {
                            format!("plugin '{name}' block '{kind}' representation missing paradigm")
                        })?;
                        let mut rep_map = serde_json::Map::from_iter([
                            ("paradigm".into(), serde_json::json!(paradigm)),
                        ]);
                        if let Some(entry_raw) = robj.get("entry").and_then(|v| v.as_str()) {
                            if let Some(rel) = clean_pack_rel_path(entry_raw) {
                                if paradigm == PARADIGM_MODULE_V1
                                    && module_entry_fallback.is_none()
                                    && (rel.ends_with(".js") || rel.ends_with(".mjs"))
                                    && files.contains_key(&rel)
                                {
                                    module_entry_fallback = Some(rel.clone());
                                }
                                rep_map.insert("entry".into(), serde_json::json!(rel));
                            }
                        }
                        reps_out.push(serde_json::Value::Object(rep_map));
                    }
                }
                let mut out_block = serde_json::Map::from_iter([
                    ("kind".into(), serde_json::json!(kind)),
                    ("representations".into(), serde_json::json!(reps_out)),
                ]);
                for k in ["title", "description", "icon", "cardinality"] {
                    if let Some(s) = bobj.get(k).and_then(|v| v.as_str()) {
                        out_block.insert(k.into(), serde_json::json!(s));
                    }
                }
                if let Some(caps) = bobj.get("capabilities").filter(|v| v.is_object()) {
                    out_block.insert("capabilities".into(), caps.clone());
                }
                meta.blocks.push(serde_json::Value::Object(out_block));
            }
            if meta.entry_rel.is_none() {
                meta.entry_rel = module_entry_fallback;
            }
        }
    }
    Ok(meta)
}

pub(super) fn ingest_embedded_plugin_packs(
    embedded: &mut HashMap<String, (Bytes, HeaderValue)>,
    packs: &[EmbeddedPluginAssetPack],
    disabled_names: &[String],
) -> Result<EmbeddedPackState, StaticUiHostError> {
    let mut state = EmbeddedPackState::default();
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
            is_spec_enabled_in_config(&spec, None, None, None)
        } else {
            true
        };
        if !enabled {
            state.disabled.insert(name.to_string());
            continue;
        }
        if files.is_empty() {
            continue;
        }
        let sha16 = compute_pack_tree_sha16(&files);
        let meta = match raw_toml {
            Some(toml_txt) => parse_ring1_pack_meta(name, toml_txt, &files)
                .map_err(StaticUiHostError::InvalidAsset)?,
            None => EmbeddedRing1PackMeta::default(),
        };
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
                if p.grants_microphone
                    || pack_state.metas.get(&k).is_some_and(|m| m.grants_microphone)
                {
                    out.ring1_microphone.insert(k.clone());
                }
                out.ring1.insert(k);
            } else {
                out.sandboxed.insert(k, p);
            }
        }
        return Ok(out);
    }
    let ring1_microphone = keys
        .iter()
        .filter(|k| pack_state.metas.get(*k).is_some_and(|m| m.grants_microphone))
        .cloned()
        .collect();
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
            if let Some(pages) = obj.get("pages").filter(|v| !v.is_null()) {
                let arr = pages.as_array().ok_or("pages must be an array")?;
                for p in arr {
                    let pobj = p.as_object().ok_or("page entry must be a JSON object")?;
                    let mode = pobj
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| format!("sandboxed package '{name}' page missing string mode"))?;
                    if mode != "frame" {
                        return Err(format!(
                            "sandboxed package '{name}' cannot publish mode='{mode}' pages"
                        ));
                    }
                    if tainted || ring == TrustRing::Ring3b {
                        return Err(format!(
                            "tainted/ring3b package '{name}' cannot publish mode='frame' pages"
                        ));
                    }
                }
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

fn render_mvp_plugins_json(
    ui_version: &str,
    hash: &str,
    base_path: &str,
    ui_assets: Vec<String>,
    plugins: impl IntoIterator<Item = (String, String, Vec<String>, Option<EmbeddedRing1PackMeta>)>,
    disabled_set: &BTreeSet<String>,
) -> Bytes {
    let default_omnibox = MvpPluginOmniboxManifest::default();
    let enabled: Vec<serde_json::Value> = plugins
        .into_iter()
        .map(|(name, sha16, mut files, meta)| {
            files.sort();
            let pbase = prefix_base_path(base_path, &format!("/plugin-assets/{name}/{sha16}"));
            let find =
                |sfx: &str| files.iter().find(|f| f.as_str() == sfx).map(|f| format!("{pbase}/{f}"));
            let style_urls: Vec<String> = match meta.as_ref().and_then(|m| m.style_rels.as_ref()) {
                Some(styles) => styles.iter().filter_map(|s| find(s)).collect(),
                None => files
                    .iter()
                    .filter(|f| f.ends_with(".css"))
                    .map(|f| format!("{pbase}/{f}"))
                    .collect(),
            };
            let omnibox = meta.as_ref().map_or(&default_omnibox, |m| &m.omnibox);
            let blocks =
                meta.as_ref().map_or_else(|| serde_json::json!([]), |m| serde_json::json!(m.blocks));
            let mut obj = serde_json::Map::from_iter([
                ("name".into(), serde_json::json!(name)),
                ("sha16".into(), serde_json::json!(sha16)),
                ("trust".into(), serde_json::json!("first-party")),
                ("ring".into(), serde_json::json!("ring1a")),
                ("styleUrls".into(), serde_json::json!(style_urls)),
                (
                    "assetUrls".into(),
                    serde_json::json!(files.iter().map(|f| format!("{pbase}/{f}")).collect::<Vec<_>>()),
                ),
                ("omnibox".into(), serde_json::json!(omnibox)),
                ("blocks".into(), blocks),
            ]);
            if let Some(u) = meta
                .as_ref()
                .and_then(|m| m.entry_rel.as_deref())
                .and_then(find)
                .or_else(|| find("ui/dist/index.js"))
                .or_else(|| find("ui/entry.js"))
                .or_else(|| find("ui/mod.js"))
            {
                obj.insert("entryUrl".into(), serde_json::json!(u));
            }
            if let Some(u) = meta
                .as_ref()
                .and_then(|m| m.boot_rel.as_deref())
                .and_then(find)
                .or_else(|| find("ui/dist/boot.js"))
                .or_else(|| find("ui/boot.js"))
            {
                obj.insert("bootUrl".into(), serde_json::json!(u));
            }
            if let Some(caps) =
                meta.as_ref().map(|m| m.capabilities.as_slice()).filter(|c| !c.is_empty())
            {
                obj.insert("capabilities".into(), serde_json::json!(caps));
            }
            serde_json::Value::Object(obj)
        })
        .collect();
    let disabled: Vec<&str> = disabled_set.iter().map(String::as_str).collect();
    Bytes::from(
        serde_json::json!({
            "enabled": enabled,
            "disabled": disabled,
            "attachmentSources": [],
            "ui_version": ui_version,
            "asset_manifest_hash": hash,
            "shell_url": prefix_base_path(base_path, "/shell.html"),
            "ui_assets": ui_assets,
            "auth_required": false,
            "feedback_destination": false
        })
        .to_string(),
    )
}

pub(super) fn build_mvp_plugins_json(
    ui_version: &str,
    hash: &str,
    base_path: &str,
    embedded: &HashMap<String, (Bytes, HeaderValue)>,
    pack_state: &EmbeddedPackState,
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
        let meta = pack_state.metas.get(&(name.clone(), sha16.clone())).cloned();
        (name, sha16, files, meta)
    });
    render_mvp_plugins_json(
        ui_version,
        hash,
        base_path,
        ui_assets.into_iter().collect(),
        items,
        &pack_state.disabled,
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

pub(super) async fn handle_mvp_plugins(
    State(s): State<Arc<HostState>>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    if let Some(raw) = read_disk_mvp_plugins(&s).await? {
        validate_mvp_plugins_manifest(&raw, &s.embedded_plugins.ring1, &s.base_path, false)
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let b = Bytes::from(raw);
        let etag = weak_etag(&b).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        if etag.to_str().is_ok_and(|e| if_none_match_weak(&headers, e)) {
            return serve_bytes_cached(&method, &headers, Bytes::new(), JSON_MIME, "no-cache", Some(etag));
        }
        return serve_bytes_cached(&method, &headers, b, JSON_MIME, "no-cache", Some(etag));
    }
    if let Some(ov) = refresh_overlay(&s).await {
        return serve_bytes_cached(
            &method,
            &headers,
            ov.mvp_plugins_json.0.clone(),
            JSON_MIME,
            "no-cache",
            Some(ov.mvp_plugins_json.1.clone()),
        );
    }
    serve_bytes_cached(
        &method,
        &headers,
        s.mvp_plugins_json.0.clone(),
        JSON_MIME,
        "no-cache",
        Some(s.mvp_plugins_json.1.clone()),
    )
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
            if pack.sha16 != *sha16 {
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

impl OverlayState {
    pub(super) fn new(
        cfg: ValidatedOverlayConfig,
        base_ui_version: &str,
        base_manifest_hash: &str,
        default_store: Option<String>,
        pack_state: &EmbeddedPackState,
        manifest_assets: &BTreeMap<String, AssetManifestEntry>,
        embedded: &HashMap<String, (Bytes, HeaderValue)>,
    ) -> Self {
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

fn build_overlay_mvp_plugins_json(
    state: &HostState,
    ov_state: &OverlayState,
    ui_version: &str,
    hash: &str,
    manifest: &AssetManifest,
    overlaid: &HashMap<String, OverlaidPluginPack>,
    rejected: &BTreeSet<String>,
) -> (Bytes, HeaderValue) {
    let mut ui_assets: Vec<String> = manifest
        .assets
        .keys()
        .filter(|k| strict_asset_mime(k).is_some())
        .map(|k| prefix_base_path(&state.base_path, &format!("/assets/{hash}/{k}")))
        .collect();
    ui_assets.sort();

    let mut plugins: BTreeMap<(String, String), (Vec<String>, Option<EmbeddedRing1PackMeta>)> =
        BTreeMap::new();
    for ((name, base_sha), base_files) in &ov_state.base_packs {
        if rejected.contains(name) || ov_state.pack_state.disabled.contains(name) {
            continue;
        }
        let meta = ov_state.pack_state.metas.get(&(name.clone(), base_sha.clone())).cloned();
        if let Some(pack) = overlaid.get(name).filter(|p| p.base_sha16 == *base_sha) {
            plugins.insert(
                (name.clone(), pack.sha16.clone()),
                (pack.all_files.iter().cloned().collect(), meta),
            );
        } else {
            plugins.insert((name.clone(), base_sha.clone()), (base_files.keys().cloned().collect(), meta));
        }
    }
    let items = plugins
        .into_iter()
        .map(|((name, sha16), (files, meta))| (name, sha16, files, meta));
    let raw = render_mvp_plugins_json(
        ui_version,
        hash,
        &state.base_path,
        ui_assets,
        items,
        &ov_state.pack_state.disabled,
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
            );
            let rejected_plugins: BTreeSet<String> =
                ov.base_packs.keys().map(|(n, _)| n.clone()).collect();
            let mvp_plugins_json = build_overlay_mvp_plugins_json(
                state,
                ov,
                &ver,
                &empty_hash,
                &mf,
                &HashMap::new(),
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
    let mut content_h = Sha256::new();
    let mut differs = false;

    let mut ui_rejected = false;
    let mut rejected_ui_keys = BTreeSet::new();
    let mut ui_files = HashMap::new();
    let mut rejected_root_docs = BTreeSet::new();
    let mut root_docs = HashMap::new();
    let mut mf_assets = ov.base_ui_assets.clone();
    let mut manifest_mutated = false;

    match resolve_confined_subdir(&canon, Path::new("ui")) {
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
            // Merge any valid disk `ui/dist/asset_manifest.json` keys so newly-added TS/CSS files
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
    ver_h.update(b"mf:");
    ver_h.update(eff_hash.as_bytes());
    ver_h.update(b"\n");
    content_h.update(eff_hash.as_bytes());

    // Scan `<canon>/<plugin_subdir>/<plugin>/{ui,assets}/**` in deterministic order.
    let mut rejected_plugins = BTreeSet::new();
    let mut plugin_dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    for sub in &ov.cfg.plugin_subdirs {
        let sub_dir = match resolve_confined_subdir(&canon, sub) {
            ConfinedDir::Absent => continue,
            ConfinedDir::Present(d) => d,
            ConfinedDir::Rejected => {
                differs = true;
                let tag = format!("psub-rej:{}\n", sub.display());
                ver_h.update(tag.as_bytes());
                content_h.update(tag.as_bytes());
                for (name, _) in ov.base_packs.keys() {
                    rejected_plugins.insert(name.clone());
                }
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
            if rejected_plugins.contains(&name) || plugin_dirs.contains_key(&name) {
                continue;
            }
            match resolve_confined_subdir(&sub_dir, Path::new(&name)) {
                ConfinedDir::Absent => {}
                ConfinedDir::Rejected => {
                    rejected_plugins.insert(name);
                }
                ConfinedDir::Present(pdir) => {
                    let mut has_asset_dir = false;
                    let mut bad = false;
                    for asub in ["ui", "assets"] {
                        match std::fs::symlink_metadata(pdir.join(asub)) {
                            Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {
                                has_asset_dir = true;
                            }
                            Err(e) if e.kind() == ErrorKind::NotFound => {}
                            _ => {
                                bad = true;
                                break;
                            }
                        }
                    }
                    if bad {
                        rejected_plugins.insert(name);
                    } else if has_asset_dir {
                        plugin_dirs.insert(name, pdir);
                    }
                }
            }
        }
    }

    let mut overlaid_plugins = HashMap::new();
    let mut all_plugin_names: BTreeSet<String> =
        ov.base_packs.keys().map(|(n, _)| n.clone()).collect();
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
            if bad {
                rejected_plugins.insert(name.clone());
                differs = true;
                let tag = format!("p-rej:{name}\n");
                ver_h.update(tag.as_bytes());
                content_h.update(tag.as_bytes());
                continue;
            }
            let primary_base = ov
                .base_packs
                .iter()
                .filter(|((n, _), _)| n == &name)
                .max_by_key(|((n, s), _)| ov.pack_state.metas.contains_key(&(n.clone(), s.clone())));
            if let Some(((_, base_sha), base_files)) = primary_base {
                let mut merged = base_files.clone();
                let mut disk_files = HashMap::new();
                for (rel, (fref, len)) in found {
                    content_h.update(format!("pf:{name}:{rel}:{}:{len}\n", fref.sha256).as_bytes());
                    merged.insert(rel.clone(), (fref.sha256.clone(), len));
                    disk_files.insert(rel, fref);
                }
                let sha16 = compute_pack_digest_sha16(&merged);
                if sha16 != *base_sha {
                    differs = true;
                }
                ver_h.update(format!("p:{name}:{sha16}\n").as_bytes());
                if !disk_files.is_empty() {
                    overlaid_plugins.insert(
                        name,
                        OverlaidPluginPack {
                            sha16,
                            base_sha16: base_sha.clone(),
                            all_files: merged.into_keys().collect(),
                            disk_files,
                        },
                    );
                }
            } else if !found.is_empty() {
                let digest_map: BTreeMap<String, (String, usize)> = found
                    .into_iter()
                    .map(|(rel, (fref, len))| (rel, (fref.sha256, len)))
                    .collect();
                let sha16 = compute_pack_digest_sha16(&digest_map);
                differs = true;
                let tag = format!("p-ext:{name}:{sha16}\n");
                ver_h.update(tag.as_bytes());
                content_h.update(tag.as_bytes());
            }
        } else {
            for (n, base_sha) in ov.base_packs.keys() {
                if n == &name {
                    ver_h.update(format!("p:{name}:{base_sha}\n").as_bytes());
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
        let mut v = hex::encode(&ver_h.finalize()[..8]);
        if v == ov.base_ui_version {
            let mut bump = Sha256::new();
            bump.update(v.as_bytes());
            bump.update([1u8]);
            v = hex::encode(&bump.finalize()[..8]);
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
    );
    let mvp_plugins_json = build_overlay_mvp_plugins_json(
        state,
        ov,
        &eff_ui_version,
        &eff_hash,
        &manifest,
        &overlaid_plugins,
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
) -> Result<Lookup, StatusCode> {
    if segs.first().map(String::as_str) == Some("plugin-assets") {
        if segs.len() < 4 {
            return Ok(Lookup::Absent);
        }
        let (plugin, sha16) = (&segs[1], &segs[2]);
        if ov.rejected_plugins.contains(plugin) {
            return Ok(Lookup::Absent);
        }
        if let Some(pack) = ov.overlaid_plugins.get(plugin) {
            if pack.sha16 != *sha16 {
                return Ok(Lookup::Absent);
            }
            let tail = segs[3..].join("/");
            if let Some(file) = pack.disk_files.get(&tail) {
                return read_verified_overlay_file(file.clone(), cap, cond).await;
            }
            let base_key = format!("plugin-assets/{plugin}/{}/{tail}", pack.base_sha16);
            return Ok(lookup_embedded(state, &base_key, cond));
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

//! Deterministic `packages.lock.toml`, `packages/.generated/{mvp_plugins,deprecated_schemas}.json`,
//! and comment-preserving `config.toml` `[packages]` mutations (`specs/packages.md` §§4.6, 5.3, 5.4).

use super::verify::read_slot_submanifest_raw;
#[cfg(feature = "pkg-services")]
use super::verify::{
    block_decl_to_spec, check_regular_pkg_file, page_decl_to_spec, parse_ui_blocks_checked,
    parse_ui_pages_checked, to_svc_ring, validate_sandboxed_block_wire_caps,
    ImpUiManifestValidator,
};
use super::PkgPaths;
use crate::builtins::OSS_BUILTIN_PLUGIN_NAMES;
use crate::runtime::write_file_atomic;
use impromptu_core::pkg::{
    has_proto_key, is_lower_sha256_hex, is_proto_segment, parse_package_manifest_str,
    sha256_hex_bytes, validate_package_name, validate_package_namespace, PkgError, PkgErrorCode,
    TrustRing, PACKAGE_MANIFEST_FILE,
};
#[cfg(feature = "pkg-services")]
use impromptu_core::pkg::{
    is_declarative_paradigm, is_valid_block_rel_path, validate_frame_entry_path, validate_ui_specs,
    BrowserTrust, UiBlockSpec, UiManifestValidator, UiPageSpec, PARADIGM_FRAME_V1,
    PARADIGM_MCP_APP, PARADIGM_MODULE_V1,
};
use impromptu_core::plugin::is_valid_plugin_ident;
#[cfg(feature = "pkg-services")]
use impromptu_services::blocks::{filter_blocks_stage_a, is_taint_safe_capability, StageAFilter};
#[cfg(feature = "pkg-services")]
use impromptu_services::contracts::arch_pages::{
    MvpPageAuxParadigm, MvpPageMode, MvpPluginPageDecl,
};
#[cfg(feature = "pkg-store")]
pub use impromptu_store::policy::{
    DeprecatedNamespaceSchemas, DeprecatedSchemasDoc,
    DEPRECATED_SCHEMAS_SCHEMA_VERSION as DEPRECATED_SCHEMAS_VERSION,
};
use serde::{Deserialize, Serialize};
#[cfg(feature = "pkg-services")]
use serde_json::Map;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table};

pub const LOCKFILE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackagesLockFile {
    pub schema_version: u32,
    #[serde(default)]
    pub package: Vec<LockedPackage>,
}

impl Default for PackagesLockFile {
    fn default() -> Self {
        Self { schema_version: LOCKFILE_SCHEMA_VERSION, package: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub namespace: String,
    pub ring: TrustRing,
    pub source: String,
    pub target: String,
    pub package_sha256: String,
    pub installed_at_ms: i64,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub protocol_snapshot_ids: Vec<String>,
    #[serde(default)]
    pub has_policy_overlay: bool,
    #[serde(default)]
    pub resolved_requires: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_source: Option<String>,
}

pub fn read_lockfile(path: &Path) -> Result<PackagesLockFile, PkgError> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PackagesLockFile::default()),
        Err(e) => {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                path.display().to_string(),
                format!("failed to read packages.lock.toml: {e}"),
            ));
        }
    };
    let mut lock: PackagesLockFile = toml::from_str(&raw).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            path.display().to_string(),
            format!("invalid packages.lock.toml: {e}"),
        )
    })?;
    if lock.schema_version != LOCKFILE_SCHEMA_VERSION {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            path.display().to_string(),
            format!(
                "unsupported packages.lock.toml schema_version {} (expected {LOCKFILE_SCHEMA_VERSION})",
                lock.schema_version
            ),
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in &lock.package {
        if entry.ring == TrustRing::Ring0 {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                path.display().to_string(),
                format!("package '{}' cannot declare ring0 in packages.lock.toml", entry.name),
            ));
        }
        let is_ring1a = matches!(entry.ring, TrustRing::Ring1a | TrustRing::Ring1b);
        validate_package_name(&entry.name, is_ring1a, true)?;
        validate_package_namespace(&entry.namespace, is_ring1a, true, &[])?;
        if !seen.insert(entry.name.as_str()) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                path.display().to_string(),
                format!("duplicate package '{}' in packages.lock.toml", entry.name),
            ));
        }
        if !is_lower_sha256_hex(&entry.package_sha256) {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                path.display().to_string(),
                format!("invalid package_sha256 in packages.lock.toml for '{}'", entry.name),
            ));
        }
    }
    lock.package.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(lock)
}

pub fn write_lockfile_atomic(path: &Path, lock: &PackagesLockFile) -> Result<(), PkgError> {
    let mut sorted = lock.clone();
    sorted.schema_version = LOCKFILE_SCHEMA_VERSION;
    sorted.package.sort_by(|a, b| a.name.cmp(&b.name));
    for p in &mut sorted.package {
        p.provides.sort();
        p.provides.dedup();
        // Preserve chronological install/evolution order (oldest -> newest) so
        // `protocol_snapshot_ids.last()` always identifies the active snapshot.
        let mut seen_snapshots = BTreeSet::new();
        p.protocol_snapshot_ids.retain(|id| seen_snapshots.insert(id.clone()));
    }
    let rendered = toml::to_string_pretty(&sorted).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            path.display().to_string(),
            format!("failed to serialize packages.lock.toml: {e}"),
        )
    })?;
    write_file_atomic(path, rendered.as_bytes()).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, path.display().to_string(), e)
    })
}

/// Canonical `packages/.generated/deprecated_schemas.json` document, unified 1:1 with
/// [`impromptu_store::policy::DeprecatedSchemasDoc`].
#[cfg(feature = "pkg-store")]
pub type DeprecatedSchemasFile = DeprecatedSchemasDoc;

#[cfg(feature = "pkg-store")]
pub fn read_deprecated_schemas(path: &Path) -> Result<DeprecatedSchemasDoc, PkgError> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DeprecatedSchemasDoc::default());
        }
        Err(e) => {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                path.display().to_string(),
                format!("failed to read deprecated_schemas.json: {e}"),
            ));
        }
    };
    DeprecatedSchemasDoc::parse_json(&raw)
        .map_err(|e| PkgError::at(e.code, path.display().to_string(), e.message))
}

#[cfg(feature = "pkg-store")]
pub fn write_deprecated_schemas_atomic(
    path: &Path,
    file: &DeprecatedSchemasDoc,
) -> Result<(), PkgError> {
    let mut canonical = file.union_with(&DeprecatedSchemasDoc::default());
    canonical.schema_version = DEPRECATED_SCHEMAS_VERSION;
    let mut rendered = canonical
        .to_json_pretty()
        .map_err(|e| PkgError::at(e.code, path.display().to_string(), e.message))?;
    DeprecatedSchemasDoc::parse_json(&rendered)
        .map_err(|e| PkgError::at(e.code, path.display().to_string(), e.message))?;
    rendered.push('\n');
    write_file_atomic(path, rendered.as_bytes()).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, path.display().to_string(), e)
    })
}

/// Fail-closed empty placeholder used when `pkg-store` is not compiled in:
/// reading an absent `deprecated_schemas.json` succeeds, while any existing file
/// or write attempt fails closed instead of skipping schema validation.
#[cfg(not(feature = "pkg-store"))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct DeprecatedSchemasDoc {
    pub(super) namespaces: BTreeMap<String, ()>,
}

#[cfg(not(feature = "pkg-store"))]
impl DeprecatedSchemasDoc {
    pub(super) fn remove_namespace(&mut self, ns: &str) {
        self.namespaces.remove(ns);
    }
}

#[cfg(not(feature = "pkg-store"))]
pub(super) fn read_deprecated_schemas(path: &Path) -> Result<DeprecatedSchemasDoc, PkgError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DeprecatedSchemasDoc::default()),
        Ok(_) => Err(PkgError::at(
            PkgErrorCode::OverlayDenied,
            path.display().to_string(),
            "deprecated_schemas.json is present, but no provider for contract:store@1 (pkg-store) is compiled in",
        )),
        Err(e) => Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            path.display().to_string(),
            format!("failed to stat deprecated_schemas.json: {e}"),
        )),
    }
}

#[cfg(not(feature = "pkg-store"))]
pub(super) fn write_deprecated_schemas_atomic(
    path: &Path,
    _file: &DeprecatedSchemasDoc,
) -> Result<(), PkgError> {
    Err(PkgError::at(
        PkgErrorCode::OverlayDenied,
        path.display().to_string(),
        "writing deprecated_schemas.json requires contract:store@1 (pkg-store)",
    ))
}

/// Per-package enable & slot enable configuration parsed from `[packages.<name>]` in `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigPackageEntry {
    pub enabled: Option<bool>,
    pub slots: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackagesConfigSection {
    pub providers: BTreeMap<String, String>,
    pub packages: BTreeMap<String, ConfigPackageEntry>,
}

fn read_toml_doc(cfg_path: &Path) -> Result<DocumentMut, PkgError> {
    match fs::read_to_string(cfg_path) {
        Ok(raw) => raw.parse::<DocumentMut>().map_err(|e| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                cfg_path.display().to_string(),
                format!("invalid TOML in config.toml: {e}"),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(e) => Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            cfg_path.display().to_string(),
            format!("failed to read config.toml: {e}"),
        )),
    }
}

fn write_toml_doc_atomic(cfg_path: &Path, doc: &DocumentMut) -> Result<(), PkgError> {
    let mut rendered = doc.to_string();
    if !rendered.is_empty() && !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    let _: DocumentMut = rendered.parse().map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            cfg_path.display().to_string(),
            format!("internal error rendering config TOML: {e}"),
        )
    })?;
    write_file_atomic(cfg_path, rendered.as_bytes()).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, cfg_path.display().to_string(), e)
    })
}

fn ensure_table<'a>(parent: &'a mut Table, key: &str, label: &str) -> Result<&'a mut Table, PkgError> {
    if !parent.contains_key(key) {
        let mut t = Table::new();
        t.set_implicit(false);
        parent.insert(key, Item::Table(t));
    }
    let tbl = parent.get_mut(key).and_then(Item::as_table_mut).ok_or_else(|| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            label,
            format!("expected [{label}] to be a TOML table"),
        )
    })?;
    tbl.set_implicit(false);
    Ok(tbl)
}

pub fn read_packages_config(cfg_path: &Path) -> Result<PackagesConfigSection, PkgError> {
    let doc = read_toml_doc(cfg_path)?;
    let mut section = PackagesConfigSection::default();
    let Some(pkgs_tbl) = doc.get("packages").and_then(Item::as_table) else {
        return Ok(section);
    };
    if let Some(prov_tbl) = pkgs_tbl.get("providers").and_then(Item::as_table) {
        for (k, v) in prov_tbl {
            if let Some(s) = v.as_str() {
                section.providers.insert(k.to_string(), s.trim().to_string());
            }
        }
    }
    for (name, item) in pkgs_tbl {
        if name == "providers" {
            continue;
        }
        let Some(tbl) = item.as_table() else {
            continue;
        };
        let mut entry = ConfigPackageEntry {
            enabled: tbl.get("enabled").and_then(Item::as_bool),
            slots: BTreeMap::new(),
        };
        if let Some(slots_tbl) = tbl.get("slots").and_then(Item::as_table) {
            for (slot_addr, val) in slots_tbl {
                if let Some(b) = val.as_bool() {
                    entry.slots.insert(slot_addr.to_string(), b);
                }
            }
        }
        section.packages.insert(name.to_string(), entry);
    }
    Ok(section)
}

pub fn upsert_package_config(
    cfg_path: &Path,
    name: &str,
    enabled: bool,
    slot_states: &BTreeMap<String, bool>,
) -> Result<(), PkgError> {
    if name == "providers" {
        return Err(PkgError::at(
            PkgErrorCode::ReservedName,
            "name",
            "'providers' is reserved in [packages]",
        ));
    }
    let mut doc = read_toml_doc(cfg_path)?;
    let pkgs_tbl = ensure_table(doc.as_table_mut(), "packages", "packages")?;
    let pkg_tbl = ensure_table(pkgs_tbl, name, &format!("packages.{name}"))?;
    pkg_tbl.insert("enabled", toml_edit::value(enabled));
    if !slot_states.is_empty() {
        let slots_tbl = ensure_table(pkg_tbl, "slots", &format!("packages.{name}.slots"))?;
        let existing_keys: Vec<String> = slots_tbl.iter().map(|(k, _)| k.to_string()).collect();
        for k in existing_keys {
            if !slot_states.contains_key(&k) {
                slots_tbl.remove(&k);
            }
        }
        for (addr, val) in slot_states {
            slots_tbl.insert(addr, toml_edit::value(*val));
        }
    } else {
        pkg_tbl.remove("slots");
    }
    write_toml_doc_atomic(cfg_path, &doc)
}

pub fn set_package_or_slot_enabled(
    cfg_path: &Path,
    pkg_name: &str,
    slot_addr: Option<&str>,
    enabled: bool,
) -> Result<(), PkgError> {
    let mut doc = read_toml_doc(cfg_path)?;
    let pkgs_tbl = ensure_table(doc.as_table_mut(), "packages", "packages")?;
    let pkg_tbl = ensure_table(pkgs_tbl, pkg_name, &format!("packages.{pkg_name}"))?;
    match slot_addr {
        None => {
            pkg_tbl.insert("enabled", toml_edit::value(enabled));
        }
        Some(addr) => {
            if !pkg_tbl.contains_key("enabled") {
                pkg_tbl.insert("enabled", toml_edit::value(true));
            }
            let slots_tbl = ensure_table(pkg_tbl, "slots", &format!("packages.{pkg_name}.slots"))?;
            slots_tbl.insert(addr, toml_edit::value(enabled));
        }
    }
    write_toml_doc_atomic(cfg_path, &doc)
}

/// Writes `[plugins.<name>].enabled` for a compiled-in plugin and, when enabling, drops `name`
/// from `[plugins].disabled`, which would otherwise win.
pub fn set_builtin_plugin_enabled(
    cfg_path: &Path,
    name: &str,
    enabled: bool,
) -> Result<(), PkgError> {
    let mut doc = read_toml_doc(cfg_path)?;
    let plugins = ensure_table(doc.as_table_mut(), "plugins", "plugins")?;
    if enabled {
        if let Some(list) = plugins.get_mut("disabled").and_then(Item::as_array_mut) {
            list.retain(|v| v.as_str() != Some(name));
        }
    }
    ensure_table(plugins, name, &format!("plugins.{name}"))?
        .insert("enabled", toml_edit::value(enabled));
    write_toml_doc_atomic(cfg_path, &doc)
}

pub fn remove_package_config(cfg_path: &Path, name: &str) -> Result<bool, PkgError> {
    if !cfg_path.exists() {
        return Ok(false);
    }
    let mut doc = read_toml_doc(cfg_path)?;
    let mut changed = false;
    if let Some(pkgs_tbl) = doc.get_mut("packages").and_then(Item::as_table_mut) {
        if name != "providers" && pkgs_tbl.remove(name).is_some() {
            changed = true;
        }
    }
    if changed {
        write_toml_doc_atomic(cfg_path, &doc)?;
    }
    Ok(changed)
}

#[cfg(feature = "pkg-services")]
fn bind_sandboxed_wire_pages(
    pkg_dir: &Path,
    pkg_name: &str,
    pbase: &str,
    ring: TrustRing,
    tainted: bool,
    raw_pages: Vec<MvpPluginPageDecl>,
) -> Result<Vec<MvpPluginPageDecl>, PkgError> {
    let declarative_only = tainted || ring == TrustRing::Ring3b;
    let mut out = Vec::with_capacity(raw_pages.len());
    for mut page in raw_pages {
        match page.mode {
            MvpPageMode::Module => {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "ui.pages.mode",
                    format!("sandboxed package '{pkg_name}' cannot publish mode='module' pages"),
                ));
            }
            MvpPageMode::Frame if declarative_only => {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "ui.pages.mode",
                    format!("tainted/ring3b package '{pkg_name}' cannot publish mode='frame' pages"),
                ));
            }
            MvpPageMode::Frame => {
                let raw_fe = page.frame_entry.take().ok_or_else(|| {
                    PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "ui.pages.frame_entry",
                        format!("page '{}' in '{pkg_name}' requires frame_entry", page.id),
                    )
                })?;
                let fe = validate_frame_entry_path(&raw_fe, "ui.pages.frame_entry")?;
                check_regular_pkg_file(pkg_dir, &fe, "ui.pages.frame_entry")?;
                page.frame_url = Some(format!("{pbase}/{fe}"));
                if let Some(raw_dfe) = page.detail_frame_entry.take() {
                    let dfe = validate_frame_entry_path(&raw_dfe, "ui.pages.detail_frame_entry")?;
                    check_regular_pkg_file(pkg_dir, &dfe, "ui.pages.detail_frame_entry")?;
                    page.detail_frame_url = Some(format!("{pbase}/{dfe}"));
                }
            }
        }
        page.aux_views.retain_mut(|aux| match aux.paradigm {
            MvpPageAuxParadigm::ImpModuleV1 => false,
            MvpPageAuxParadigm::ImpViewV1 | MvpPageAuxParadigm::ImpDocV1 => {
                let Some(sr) = aux.spec_ref.as_deref() else {
                    return false;
                };
                if !is_valid_block_rel_path(sr)
                    || check_regular_pkg_file(pkg_dir, sr, "ui.pages.aux_views.spec_ref").is_err()
                {
                    return false;
                }
                if aux.paradigm == MvpPageAuxParadigm::ImpViewV1 {
                    let Ok(raw) = read_slot_submanifest_raw(pkg_dir, sr) else {
                        return false;
                    };
                    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                        return false;
                    };
                    if ImpUiManifestValidator.validate_view_spec(&val).is_err() {
                        return false;
                    }
                    if tainted || val.get("tainted").and_then(Value::as_bool) == Some(true) {
                        aux.tainted = true;
                    }
                }
                aux.spec_url = Some(format!("{pbase}/{sr}"));
                aux.capabilities.retain(|c| !c.ends_with(":*") && is_taint_safe_capability(c));
                true
            }
        });
        out.push(page.for_wire(""));
    }
    Ok(out)
}

#[cfg(not(feature = "pkg-services"))]
fn build_sandboxed_mvp_entry(
    pkg_dir: &Path,
    locked: &LockedPackage,
    _effective_ring: TrustRing,
) -> Result<Option<Value>, PkgError> {
    let manifest_raw = read_slot_submanifest_raw(pkg_dir, PACKAGE_MANIFEST_FILE)?;
    let manifest = parse_package_manifest_str(&manifest_raw)?;
    if manifest.name != locked.name || manifest.namespace != locked.namespace {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            pkg_dir.join(PACKAGE_MANIFEST_FILE).display().to_string(),
            format!(
                "package.toml identity ({}/{}) does not match packages.lock.toml ({}/{})",
                manifest.name, manifest.namespace, locked.name, locked.namespace
            ),
        ));
    }
    if manifest.slots.ui.is_some() {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            "slots.ui",
            format!(
                "package '{}' populates [slots.ui] but no UiManifestValidator hook is compiled in (enable pkg-services)",
                locked.name
            ),
        ));
    }
    Ok(None)
}

#[cfg(feature = "pkg-services")]
fn build_sandboxed_mvp_entry(
    pkg_dir: &Path,
    locked: &LockedPackage,
    effective_ring: TrustRing,
) -> Result<Option<Value>, PkgError> {
    let manifest_raw = read_slot_submanifest_raw(pkg_dir, PACKAGE_MANIFEST_FILE)?;
    let manifest = parse_package_manifest_str(&manifest_raw)?;
    if manifest.name != locked.name || manifest.namespace != locked.namespace {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            pkg_dir.join(PACKAGE_MANIFEST_FILE).display().to_string(),
            format!(
                "package.toml identity ({}/{}) does not match packages.lock.toml ({}/{})",
                manifest.name, manifest.namespace, locked.name, locked.namespace
            ),
        ));
    }
    let Some(ref ui_slot) = manifest.slots.ui else {
        return Ok(None);
    };

    let sha16 = &locked.package_sha256[..16];
    let pbase = format!("/plugin-assets/{}/{sha16}", locked.name);
    let trust: BrowserTrust = effective_ring.browser_trust();
    let tainted = effective_ring.is_tainted_by_default();

    let ui_toml_raw = read_slot_submanifest_raw(pkg_dir, &ui_slot.manifest)?;
    let raw_blocks = parse_ui_blocks_checked(&locked.namespace, effective_ring, &ui_toml_raw)?;
    let raw_pages = parse_ui_pages_checked(&locked.namespace, &ui_toml_raw)?;
    let block_specs: Vec<UiBlockSpec> = raw_blocks.iter().cloned().map(block_decl_to_spec).collect();
    let page_specs: Vec<UiPageSpec> = raw_pages.iter().cloned().map(page_decl_to_spec).collect();
    validate_ui_specs(&locked.namespace, effective_ring, &block_specs, &page_specs)?;
    validate_sandboxed_block_wire_caps(
        &locked.name,
        &locked.namespace,
        effective_ring,
        tainted,
        &block_specs,
    )?;

    let mut stage_a = StageAFilter::for_ring(to_svc_ring(effective_ring));
    stage_a.tainted = tainted;
    let mut blocks = filter_blocks_stage_a(&raw_blocks, &stage_a);
    blocks.retain(|b| !b.representations.is_empty());
    let filtered_specs: Vec<UiBlockSpec> = blocks.iter().cloned().map(block_decl_to_spec).collect();
    validate_sandboxed_block_wire_caps(
        &locked.name,
        &locked.namespace,
        effective_ring,
        tainted,
        &filtered_specs,
    )?;
    for b in &blocks {
        let block_tainted =
            tainted || effective_ring == TrustRing::Ring3b || b.capabilities.tainted == Some(true);
        for rep in &b.representations {
            if rep.paradigm == PARADIGM_MODULE_V1 {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "ui.blocks.representations",
                    format!("sandboxed package '{}' cannot offer {PARADIGM_MODULE_V1}", locked.name),
                ));
            }
            if block_tainted
                && matches!(rep.paradigm.as_str(), PARADIGM_FRAME_V1 | PARADIGM_MCP_APP)
            {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "ui.blocks.representations",
                    format!(
                        "tainted/ring3b package '{}' cannot offer {}",
                        locked.name, rep.paradigm
                    ),
                ));
            }
        }
    }

    let wire_pages =
        bind_sandboxed_wire_pages(pkg_dir, &locked.name, &pbase, effective_ring, tainted, raw_pages)?;
    if blocks.is_empty() && wire_pages.is_empty() {
        return Ok(None);
    }

    // Match `clients/web/src/asset_pack.rs` (G1): never advertise main-frame JS/CSS for sandboxed
    // plugins; only confined declarative JSON `spec_ref` files are precache-safe.
    let mut asset_urls = BTreeSet::new();
    for b in &blocks {
        for rep in &b.representations {
            if !is_declarative_paradigm(&rep.paradigm) {
                continue;
            }
            if let Some(sr) = rep.spec_ref.as_deref() {
                if is_valid_block_rel_path(sr)
                    && Path::new(sr).extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
                    && check_regular_pkg_file(pkg_dir, sr, "ui.blocks.representations.spec_ref")
                        .is_ok()
                {
                    asset_urls.insert(format!("{pbase}/{sr}"));
                }
            }
        }
    }

    let mut obj = Map::with_capacity(10);
    obj.insert("name".into(), json!(locked.name));
    obj.insert("sha16".into(), json!(sha16));
    obj.insert("trust".into(), json!(trust.as_str()));
    obj.insert("ring".into(), json!(effective_ring.as_str()));
    if tainted {
        obj.insert("tainted".into(), json!(true));
    }
    // Omit main-frame entryUrl, bootUrl, layoutUrl, styleBundleUrl, and layouts for sandboxed entries.
    obj.insert("styleUrls".into(), json!([]));
    obj.insert("assetUrls".into(), json!(asset_urls.into_iter().collect::<Vec<_>>()));
    obj.insert("omnibox".into(), json!(false));
    if !wire_pages.is_empty() {
        obj.insert("pages".into(), json!(wire_pages));
    }
    obj.insert("blocks".into(), json!(blocks));
    Ok(Some(Value::Object(obj)))
}

/// Deterministically builds and atomically writes `packages/.generated/mvp_plugins.json`
/// matching `StaticUiHost`'s `validate_mvp_plugins_manifest` and `/api/mvp/plugins` wire schema
/// (`specs/packages.md` §4.6 `FB-1`).
///
/// Rejects `TrustRing::Ring0` and non-embedded `Ring1a`/`Ring1b` entries fail-closed; every
/// emitted external package is stamped strictly `sandboxed` (`ring2` / `ring3a` / `ring3b`).
/// Compiled-in `Ring1a` builtins are never emitted into `enabled[]` (their embedded `sha16` is
/// owned by `StaticUiHost`), and disabled builtins are recorded in `disabled[]`.
pub fn emit_mvp_plugins_json(paths: &PkgPaths) -> Result<Value, PkgError> {
    let lock = read_lockfile(&paths.lockfile_path)?;
    let cfg = read_packages_config(&paths.config_path)?;

    let mut enabled = Vec::new();
    let mut seen_enabled = BTreeSet::new();
    let mut disabled = BTreeSet::new();

    for locked in &lock.package {
        let effective_ring = match locked.ring {
            TrustRing::Ring0 => {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    paths.lockfile_path.display().to_string(),
                    format!("package '{}' cannot declare ring0 in mvp_plugins.json", locked.name),
                ));
            }
            TrustRing::Ring1a | TrustRing::Ring1b => {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    paths.lockfile_path.display().to_string(),
                    format!(
                        "non-embedded package '{}' cannot claim {}/first-party in mvp_plugins.json",
                        locked.name,
                        locked.ring.as_str()
                    ),
                ));
            }
            TrustRing::Ring2 | TrustRing::Ring3a | TrustRing::Ring3b => locked.ring,
        };
        if !is_valid_plugin_ident(&locked.name) || is_proto_segment(&locked.name) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                paths.lockfile_path.display().to_string(),
                format!("invalid plugin name '{}' in mvp_plugins.json", locked.name),
            ));
        }

        let pkg_cfg = cfg.packages.get(&locked.name);
        let pkg_enabled = pkg_cfg.and_then(|c| c.enabled).unwrap_or(true);
        let ui_enabled =
            pkg_enabled && pkg_cfg.and_then(|c| c.slots.get("ui").copied()).unwrap_or(true);
        if !ui_enabled {
            disabled.insert(locked.name.clone());
            continue;
        }

        let pkg_dir = paths.package_dir(&locked.name);
        if let Some(entry) = build_sandboxed_mvp_entry(&pkg_dir, locked, effective_ring)? {
            let key = (locked.name.clone(), locked.package_sha256[..16].to_string());
            if !seen_enabled.insert(key) {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    paths.mvp_plugins_path.display().to_string(),
                    format!(
                        "duplicate plugin entry '{}@{}' in mvp_plugins.json",
                        locked.name,
                        &locked.package_sha256[..16]
                    ),
                ));
            }
            enabled.push(entry);
        }
    }

    for &b in OSS_BUILTIN_PLUGIN_NAMES {
        if is_proto_segment(b) {
            continue;
        }
        let pkg_cfg = cfg.packages.get(b);
        let is_en = pkg_cfg.and_then(|c| c.enabled).unwrap_or(true)
            && pkg_cfg.and_then(|c| c.slots.get("ui").copied()).unwrap_or(true);
        if !is_en {
            disabled.insert(b.to_string());
        }
    }

    let disabled_vec: Vec<String> = disabled.into_iter().collect();
    let digest_input =
        serde_json::to_vec(&json!({ "enabled": &enabled, "disabled": &disabled_vec })).map_err(
            |e| {
                PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    paths.mvp_plugins_path.display().to_string(),
                    format!("failed to hash mvp_plugins.json: {e}"),
                )
            },
        )?;
    let asset_manifest_hash = sha256_hex_bytes(&digest_input)[..16].to_string();
    let ui_version = format!("{}-{asset_manifest_hash}", env!("CARGO_PKG_VERSION"));

    let doc = json!({
        "enabled": enabled,
        "disabled": disabled_vec,
        "attachmentSources": [],
        "ui_version": ui_version,
        "asset_manifest_hash": asset_manifest_hash,
        "shell_url": "/shell.html",
        "ui_assets": [],
        "auth_required": false,
        "feedback_destination": false,
    });
    if has_proto_key(&doc, 0) {
        return Err(PkgError::at(
            PkgErrorCode::SchemaInvalid,
            paths.mvp_plugins_path.display().to_string(),
            "mvp_plugins.json contains forbidden prototype key or exceeds depth",
        ));
    }
    let mut rendered = serde_json::to_string_pretty(&doc).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            paths.mvp_plugins_path.display().to_string(),
            format!("failed to serialize mvp_plugins.json: {e}"),
        )
    })?;
    rendered.push('\n');
    write_file_atomic(&paths.mvp_plugins_path, rendered.as_bytes()).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            paths.mvp_plugins_path.display().to_string(),
            e,
        )
    })?;
    Ok(doc)
}

//! Six-slot package manifest, sub-manifest, sealed-bundle, UI, skill, and overlay
//! validation (`specs/packages.md` §§3.2–3.9, 5.4, 5.5).

use super::archive::{collect_package_files, collect_package_files_strict_no_ignores};
use super::codegen::{check_package_codegen_freshness, render_package_types};
use super::lockfile::{read_deprecated_schemas, read_lockfile};
use super::PkgPaths;
use crate::builtins::OSS_BUILTIN_PLUGIN_NAMES;
use impromptu_core::pkg::{
    compute_package_sha256, is_declarative_paradigm, is_forbidden_sandboxed_capability,
    is_valid_capability_scope, is_wildcard_scope, parse_package_manifest_str, plugin_block_prefix,
    require_ui_manifest_validator, sha256_hex_bytes, validate_archive_rel_path,
    validate_package_manifest, validate_provides_backing, validate_sealed_bundle_v2,
    validate_slot_submanifest, validate_ui_specs, validate_ui_write_scope, BundleFileEntry,
    PackageManifest, PkgError, PkgErrorCode, PolicyAndStoreSeeder, ProvidesBackingContext,
    SealedBundleV2, SkillMeta, SlotKind, TrustRing, UiBlockSpec, UiManifestValidator, UiPageMode,
    UiPageSpec, BUNDLE_MANIFEST_FILE, MAX_PACKAGE_MANIFEST_BYTES, MAX_PROTOCOL_INSTRUCTIONS_BYTES,
    PACKAGE_MANIFEST_FILE, PARADIGM_FRAME_V1, PARADIGM_MCP_APP, PARADIGM_MODULE_V1,
    PARADIGM_VIEW_V1,
};
#[cfg(feature = "pkg-services")]
use impromptu_core::pkg::{
    has_proto_key, UiBlockCapabilities, UiBlockCardinality, UiBlockMethodSpec, UiDisplayMode,
    UiOfflineMode, UiPageLayout, UiPageNav, UiRepresentationOffer, UiSizeSlot,
};
use impromptu_core::plugin::PluginManifest;
#[cfg(feature = "pkg-services")]
use impromptu_services::blocks::{
    parse_ui_blocks_toml, BlockCardinality, BlockKindDecl, DisplayMode, OfflineMode, SizeSlot,
    TrustRing as SvcTrustRing,
};
#[cfg(feature = "pkg-services")]
use impromptu_services::contracts::arch_pages::{
    parse_plugin_pages_checked, MvpPageLayout, MvpPageMode, MvpPageNav, MvpPluginPageDecl,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use impromptu_store::policy::{apply_bundle_overlay_strict, parse_policy_overlay_value};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ValidateOpts {
    pub ring: TrustRing,
    pub strict: bool,
    pub verify_sealed: bool,
    pub replace_builtin: bool,
    pub host_target: Option<String>,
    pub existing_namespaces: Vec<String>,
}

impl Default for ValidateOpts {
    fn default() -> Self {
        Self {
            ring: TrustRing::Ring2,
            strict: false,
            verify_sealed: false,
            replace_builtin: false,
            host_target: Some(super::current_host_target().to_string()),
            existing_namespaces: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidatedPackage {
    pub dir: PathBuf,
    pub manifest: PackageManifest,
    pub ring: TrustRing,
    pub package_sha256: String,
    pub files: Vec<BundleFileEntry>,
    pub protocol_instructions: Option<String>,
    pub protocol_snapshot_id: Option<String>,
    pub policy_overlay: Option<Value>,
    pub ui_blocks: Vec<UiBlockSpec>,
    pub ui_pages: Vec<UiPageSpec>,
    pub view_specs: Vec<(String, Value)>,
    pub skills: Vec<SkillMeta>,
    pub has_sealed_bundle: bool,
}

/// Concrete [`UiManifestValidator`] bridging `impromptu_services::{blocks, arch_pages}`
/// and `core::pkg::validate_ui_specs` (`specs/packages.md` §3.6, `FB-5`).
#[cfg(feature = "pkg-services")]
#[derive(Debug, Default, Clone, Copy)]
pub struct ImpUiManifestValidator;

/// Returns the built-in [`UiManifestValidator`] when `pkg-services` is compiled in, or `None`
/// so callers fail closed on packages populating `[slots.ui]`.
pub(crate) fn default_ui_validator() -> Option<&'static dyn UiManifestValidator> {
    #[cfg(feature = "pkg-services")]
    {
        static VALIDATOR: ImpUiManifestValidator = ImpUiManifestValidator;
        Some(&VALIDATOR)
    }
    #[cfg(not(feature = "pkg-services"))]
    {
        None
    }
}

#[cfg(feature = "pkg-services")]
pub(super) fn to_svc_ring(ring: TrustRing) -> SvcTrustRing {
    match ring {
        TrustRing::Ring0 => SvcTrustRing::Ring0,
        TrustRing::Ring1a => SvcTrustRing::Ring1a,
        TrustRing::Ring1b => SvcTrustRing::Ring1b,
        TrustRing::Ring2 => SvcTrustRing::Ring2,
        TrustRing::Ring3a => SvcTrustRing::Ring3a,
        TrustRing::Ring3b => SvcTrustRing::Ring3b,
    }
}

#[cfg(feature = "pkg-services")]
pub(super) fn parse_ui_blocks_checked(
    namespace: &str,
    ring: TrustRing,
    raw_plugin_toml: &str,
) -> Result<Vec<BlockKindDecl>, PkgError> {
    parse_ui_blocks_toml(namespace, raw_plugin_toml, to_svc_ring(ring)).map_err(|errs| {
        let msg = errs.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; ");
        let code = if errs
            .iter()
            .any(|e| e.code == "unowned_kind_prefix" || e.code == "capability_denied")
        {
            PkgErrorCode::ScopeEscape
        } else {
            PkgErrorCode::SlotViolation
        };
        PkgError::at(code, "ui.blocks", msg)
    })
}

#[cfg(feature = "pkg-services")]
pub(super) fn parse_ui_pages_checked(
    namespace: &str,
    raw_plugin_toml: &str,
) -> Result<Vec<MvpPluginPageDecl>, PkgError> {
    let parsed: toml::Value = toml::from_str(raw_plugin_toml).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, "ui/plugin.toml", format!("invalid TOML: {e}"))
    })?;
    let Some(raw_pages_val) = parsed.get("ui").and_then(|u| u.get("pages")) else {
        return Ok(Vec::new());
    };
    let arr = raw_pages_val.as_array().ok_or_else(|| {
        PkgError::at(PkgErrorCode::ManifestInvalid, "ui.pages", "ui.pages must be an array of tables")
    })?;
    let mut json_pages = Vec::with_capacity(arr.len());
    for item in arr {
        let v = serde_json::to_value(item).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "ui.pages", format!("JSON convert failed: {e}"))
        })?;
        json_pages.push(v);
    }
    parse_plugin_pages_checked(namespace, json_pages)
        .map_err(|e| PkgError::at(PkgErrorCode::SlotViolation, "ui.pages", e))
}

#[cfg(feature = "pkg-services")]
pub(super) fn block_decl_to_spec(b: BlockKindDecl) -> UiBlockSpec {
    UiBlockSpec {
        kind: b.kind,
        title: b.title,
        description: b.description,
        icon: b.icon,
        cardinality: match b.cardinality {
            BlockCardinality::Multi => UiBlockCardinality::Multi,
            BlockCardinality::Singleton => UiBlockCardinality::Singleton,
            BlockCardinality::SingletonPerTarget => UiBlockCardinality::SingletonPerTarget,
        },
        keep_alive_detached: b.keep_alive_detached,
        drags: b.drags,
        accepts: b.accepts,
        capabilities: UiBlockCapabilities {
            capabilities: b.capabilities.capabilities,
            reads: b.capabilities.reads,
            writes: b.capabilities.writes,
            tainted: b.capabilities.tainted,
        },
        params_schema: b.params_schema,
        state_schema: b.state_schema,
        representations: b
            .representations
            .into_iter()
            .map(|r| UiRepresentationOffer {
                paradigm: r.paradigm,
                min_version: r.min_version,
                max_version: r.max_version,
                required_features: r.required_features,
                optional_features: r.optional_features,
                catalog_ids: r.catalog_ids,
                display_modes: r
                    .display_modes
                    .into_iter()
                    .map(|m| match m {
                        DisplayMode::Pane => UiDisplayMode::Pane,
                        DisplayMode::Inline => UiDisplayMode::Inline,
                        DisplayMode::Float => UiDisplayMode::Float,
                        DisplayMode::Drawer => UiDisplayMode::Drawer,
                        DisplayMode::Fullscreen => UiDisplayMode::Fullscreen,
                        DisplayMode::Pip => UiDisplayMode::Pip,
                        DisplayMode::Chrome => UiDisplayMode::Chrome,
                        DisplayMode::Glance => UiDisplayMode::Glance,
                    })
                    .collect(),
                size_slots: r
                    .size_slots
                    .into_iter()
                    .map(|s| match s {
                        SizeSlot::Sm => UiSizeSlot::Sm,
                        SizeSlot::Md => UiSizeSlot::Md,
                        SizeSlot::Lg => UiSizeSlot::Lg,
                    })
                    .collect(),
                offline: match r.offline {
                    OfflineMode::Interactive => UiOfflineMode::Interactive,
                    OfflineMode::Snapshot => UiOfflineMode::Snapshot,
                    OfflineMode::OnlineOnly => UiOfflineMode::OnlineOnly,
                },
                entry: r.entry,
                spec_ref: r.spec_ref,
                resource_uri: r.resource_uri,
            })
            .collect(),
        methods: b
            .methods
            .into_iter()
            .map(|m| UiBlockMethodSpec {
                name: m.name,
                description: m.description,
                door: m.door,
                idempotent: m.idempotent,
                input_schema: m.input_schema,
                output_schema: m.output_schema,
            })
            .collect(),
    }
}

#[cfg(feature = "pkg-services")]
pub(super) fn page_decl_to_spec(p: MvpPluginPageDecl) -> UiPageSpec {
    UiPageSpec {
        id: p.id,
        title: p.title,
        description: Some(p.description),
        icon: p.icon,
        aria_label: Some(p.aria_label),
        nav: match p.nav {
            MvpPageNav::Primary => UiPageNav::Primary,
            MvpPageNav::Actions => UiPageNav::Actions,
            MvpPageNav::None => UiPageNav::None,
        },
        nav_order: Some(p.nav_order),
        nav_widget: p.nav_widget,
        default_priority: Some(p.default_priority),
        mode: match p.mode {
            MvpPageMode::Module => UiPageMode::Module,
            MvpPageMode::Frame => UiPageMode::Frame,
        },
        layout: match p.layout {
            MvpPageLayout::Pane => UiPageLayout::Pane,
            MvpPageLayout::Split => UiPageLayout::Split,
        },
        widget: p.widget,
        detail_widget: p.detail_widget,
        frame_entry: p.frame_entry,
        detail_frame_entry: p.detail_frame_entry,
        detail_title: p.detail_title,
        detail_param: p.detail_param,
        params: p.params,
        param_defaults: p.param_defaults,
        scope_param: p.scope_param,
        filter_params: p.filter_params,
        keep_inactive_filters: p.keep_inactive_filters,
        unwind_params: p.unwind_params,
        slash: p.slash,
        slash_arg_param: p.slash_arg_param,
        omnibox: p.omnibox,
        focus: p.focus,
    }
}

/// Enforces `StaticUiHost` (`clients/web/src/static_host/plugin_assets.rs`) sandboxed block
/// kind-prefix, capability-scope, and taint invariants prior to emitting `mvp_plugins.json`.
pub(super) fn validate_sandboxed_block_wire_caps(
    pkg_name: &str,
    namespace: &str,
    ring: TrustRing,
    pkg_tainted: bool,
    blocks: &[UiBlockSpec],
) -> Result<(), PkgError> {
    if blocks.is_empty() {
        return Ok(());
    }
    let ns_prefix = plugin_block_prefix(pkg_name);
    if ns_prefix != namespace {
        return Err(PkgError::at(
            PkgErrorCode::ScopeEscape,
            "ui.blocks",
            format!(
                "sandboxed package '{pkg_name}' namespace '{namespace}' must match plugin block prefix '{ns_prefix}'"
            ),
        ));
    }
    let kind_prefix = format!("{ns_prefix}.");
    for b in blocks {
        if !b.kind.starts_with(&kind_prefix) || b.kind.len() <= kind_prefix.len() {
            return Err(PkgError::at(
                PkgErrorCode::ScopeEscape,
                "ui.blocks.kind",
                format!(
                    "sandboxed package '{pkg_name}' block kind '{}' must start with '{kind_prefix}'",
                    b.kind
                ),
            ));
        }
        let block_tainted =
            pkg_tainted || ring == TrustRing::Ring3b || b.capabilities.tainted == Some(true);
        for cap in &b.capabilities.capabilities {
            if !is_valid_capability_scope(cap)
                || is_wildcard_scope(cap)
                || is_forbidden_sandboxed_capability(cap)
            {
                return Err(PkgError::at(
                    PkgErrorCode::ScopeEscape,
                    "ui.blocks.capabilities",
                    format!("sandboxed package '{pkg_name}' cannot claim capability '{cap}'"),
                ));
            }
        }
        if let Some(reads) = &b.capabilities.reads {
            for r in reads {
                if !is_valid_capability_scope(r) || is_wildcard_scope(r) {
                    return Err(PkgError::at(
                        PkgErrorCode::ScopeEscape,
                        "ui.blocks.capabilities.reads",
                        format!("sandboxed capabilities.reads rejects wildcard/invalid scope '{r}'"),
                    ));
                }
            }
        }
        if let Some(writes) = &b.capabilities.writes {
            if block_tainted && !writes.is_empty() {
                return Err(PkgError::at(
                    PkgErrorCode::ScopeEscape,
                    "ui.blocks.capabilities.writes",
                    format!("tainted/{} plugin cannot declare write scopes", ring.as_str()),
                ));
            }
            for w in writes {
                if !is_valid_capability_scope(w) || is_wildcard_scope(w) {
                    return Err(PkgError::at(
                        PkgErrorCode::ScopeEscape,
                        "ui.blocks.capabilities.writes",
                        format!("sandboxed capabilities.writes rejects wildcard/invalid scope '{w}'"),
                    ));
                }
                validate_ui_write_scope(&ns_prefix, w, ring)?;
            }
        }
    }
    Ok(())
}

#[cfg(feature = "pkg-services")]
impl UiManifestValidator for ImpUiManifestValidator {
    fn validate_ui_blocks(
        &self,
        namespace: &str,
        ring: TrustRing,
        raw_plugin_toml: &str,
    ) -> Result<Vec<UiBlockSpec>, PkgError> {
        let parsed = parse_ui_blocks_checked(namespace, ring, raw_plugin_toml)?;
        Ok(parsed.into_iter().map(block_decl_to_spec).collect())
    }

    fn validate_ui_pages(
        &self,
        namespace: &str,
        _ring: TrustRing,
        raw_plugin_toml: &str,
    ) -> Result<Vec<UiPageSpec>, PkgError> {
        let checked = parse_ui_pages_checked(namespace, raw_plugin_toml)?;
        Ok(checked.into_iter().map(page_decl_to_spec).collect())
    }

    fn validate_view_spec(&self, spec: &Value) -> Result<(), PkgError> {
        if has_proto_key(spec, 0) {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "view_spec",
                "view spec contains forbidden prototype key or exceeds depth",
            ));
        }
        let obj = spec.as_object().ok_or_else(|| {
            PkgError::at(PkgErrorCode::SchemaInvalid, "view_spec", "view spec must be a JSON object")
        })?;
        // Reject legacy `rpc.endpoint` in package `imp.view@1` specs (FB-5, T-PKG-13).
        if has_legacy_rpc_endpoint(spec) {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "view_spec.rpc.endpoint",
                "package imp.view@1 specs must use sources.<k>.read instead of legacy rpc.endpoint",
            ));
        }
        let v = obj.get("v").and_then(Value::as_u64);
        if v != Some(1) {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "view_spec.v",
                "imp.view@1 spec must declare v = 1",
            ));
        }
        Ok(())
    }
}

#[cfg(feature = "pkg-services")]
fn has_legacy_rpc_endpoint(val: &Value) -> bool {
    match val {
        Value::Object(map) => {
            if let Some(rpc) = map.get("rpc").and_then(Value::as_object) {
                if rpc.contains_key("endpoint") {
                    return true;
                }
            }
            map.values().any(has_legacy_rpc_endpoint)
        }
        Value::Array(arr) => arr.iter().any(has_legacy_rpc_endpoint),
        _ => false,
    }
}

pub fn read_slot_submanifest_raw(pkg_dir: &Path, rel: &str) -> Result<String, PkgError> {
    let clean = validate_archive_rel_path(rel)?;
    let path = pkg_dir.join(&clean);
    let meta = fs::symlink_metadata(&path).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, clean.clone(), format!("missing file: {e}"))
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            clean,
            "slot sub-manifest must be a regular non-symlink file",
        ));
    }
    if meta.len() > MAX_PACKAGE_MANIFEST_BYTES as u64 {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            clean,
            "slot sub-manifest exceeds MAX_PACKAGE_MANIFEST_BYTES",
        ));
    }
    fs::read_to_string(&path).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, clean, format!("failed to read sub-manifest: {e}"))
    })
}

pub(super) fn check_regular_pkg_file(pkg_dir: &Path, rel: &str, field: &str) -> Result<PathBuf, PkgError> {
    let clean = validate_archive_rel_path(rel)?;
    let p = pkg_dir.join(&clean);
    let meta = fs::symlink_metadata(&p).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, field, format!("missing referenced file '{clean}': {e}"))
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            field,
            format!("referenced file '{clean}' must be a regular non-symlink file"),
        ));
    }
    Ok(p)
}

/// Validates a `policy.overlay.json` payload against strict `<ns>` confinement via
/// [`impromptu_store::policy::apply_bundle_overlay_strict`] (`specs/packages.md` §4.5.4, `FB-3`).
pub fn validate_policy_overlay_json(
    namespace: &str,
    overlay: &Value,
    caller_is_owner: bool,
) -> Result<(), PkgError> {
    if !caller_is_owner {
        return Err(PkgError::at(
            PkgErrorCode::OverlayDenied,
            "policy_overlay",
            "policy_overlay requires authenticated Owner credentials",
        ));
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
    {
        let parsed = parse_policy_overlay_value(overlay)?;
        let mut staged = crate::store_seed::build_oss_policy_bundle();
        apply_bundle_overlay_strict(&mut staged, namespace, &parsed)
    }
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm")))]
    {
        let _ = (namespace, overlay);
        Err(PkgError::at(
            PkgErrorCode::OverlayDenied,
            "policy_overlay",
            "policy_overlay validation requires contract:store@1 (enable pkg-store, pkg-services, pkg-swarm)",
        ))
    }
}

/// Validates a package directory end-to-end (manifest, all 6 slots, UI hook, schemas, `[provides]`
/// backing, optional sealed bundle verification, and optional `--strict` `.d.ts` freshness).
pub fn validate_package_dir(
    pkg_dir: &Path,
    opts: &ValidateOpts,
    ui_validator: Option<&dyn UiManifestValidator>,
    _policy_seeder: Option<&dyn PolicyAndStoreSeeder>,
) -> Result<ValidatedPackage, PkgError> {
    let manifest_path = pkg_dir.join(PACKAGE_MANIFEST_FILE);
    let m_meta = fs::symlink_metadata(&manifest_path).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            PACKAGE_MANIFEST_FILE,
            format!("missing {}: {e}", manifest_path.display()),
        )
    })?;
    if m_meta.file_type().is_symlink() || !m_meta.file_type().is_file() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            PACKAGE_MANIFEST_FILE,
            "package.toml must be a regular non-symlink file",
        ));
    }
    if m_meta.len() > MAX_PACKAGE_MANIFEST_BYTES as u64 {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            PACKAGE_MANIFEST_FILE,
            format!("package.toml exceeds {MAX_PACKAGE_MANIFEST_BYTES} bytes"),
        ));
    }
    let raw_pkg_toml = fs::read_to_string(&manifest_path).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, PACKAGE_MANIFEST_FILE, format!("read failed: {e}"))
    })?;
    let pkg = parse_package_manifest_str(&raw_pkg_toml)?;

    if !opts.replace_builtin
        && !opts.ring.is_first_party_plugin()
        && OSS_BUILTIN_PLUGIN_NAMES.contains(&pkg.name.as_str())
    {
        return Err(PkgError::at(
            PkgErrorCode::ReservedName,
            "name",
            format!(
                "package name '{}' shadows a compiled-in Ring1a builtin (pass --replace-builtin to override)",
                pkg.name
            ),
        ));
    }
    let ns_refs: Vec<&str> = opts.existing_namespaces.iter().map(String::as_str).collect();
    validate_package_manifest(&pkg, opts.ring, &ns_refs, opts.replace_builtin)?;

    // Collect regular files strictly (rejecting symlinks, special files, control chars, read_dir errors).
    let collected_raw = collect_package_files(pkg_dir, true)?;
    let mut files = Vec::with_capacity(collected_raw.len());
    for (rel, data, executable) in &collected_raw {
        files.push(BundleFileEntry {
            path: rel.clone(),
            kind: if rel == PACKAGE_MANIFEST_FILE { "manifest" } else { "asset" }.to_string(),
            sha256: sha256_hex_bytes(data),
            bytes: data.len() as u64,
            executable: *executable,
        });
    }
    let package_sha256 = compute_package_sha256(&files)?;

    let mut declared_contracts: BTreeMap<String, u16> = BTreeMap::new();
    let mut record_contracts = |m: &PluginManifest| {
        for (cname, &cver) in &m.contracts {
            declared_contracts.insert(cname.clone(), cver.min(u32::from(u16::MAX)) as u16);
        }
    };

    // [slots.ui]
    let mut ui_blocks = Vec::new();
    let mut ui_pages = Vec::new();
    let mut view_specs = Vec::new();
    if let Some(ui) = &pkg.slots.ui {
        let hook = require_ui_manifest_validator(ui_validator)?;
        let ui_toml_raw = read_slot_submanifest_raw(pkg_dir, &ui.manifest)?;
        let ui_manifest = validate_slot_submanifest(&pkg, SlotKind::Ui, None, None, opts.ring, &ui_toml_raw)?;
        record_contracts(&ui_manifest);

        if let Ok(parsed_toml) = toml::from_str::<toml::Value>(&ui_toml_raw) {
            if let Some(ui_tbl) = parsed_toml.get("ui").and_then(toml::Value::as_table) {
                if let Some(entry) = ui_tbl.get("entry").and_then(toml::Value::as_str) {
                    check_regular_pkg_file(pkg_dir, entry, "ui.entry")?;
                }
                if let Some(styles) = ui_tbl.get("styles").and_then(toml::Value::as_array) {
                    for st in styles {
                        if let Some(st_str) = st.as_str() {
                            check_regular_pkg_file(pkg_dir, st_str, "ui.styles")?;
                        }
                    }
                }
            }
        }

        ui_blocks = hook.validate_ui_blocks(&pkg.namespace, opts.ring, &ui_toml_raw)?;
        ui_pages = hook.validate_ui_pages(&pkg.namespace, opts.ring, &ui_toml_raw)?;
        validate_ui_specs(&pkg.namespace, opts.ring, &ui_blocks, &ui_pages)?;
        if !opts.ring.is_first_party_plugin() {
            validate_sandboxed_block_wire_caps(
                &pkg.name,
                &pkg.namespace,
                opts.ring,
                opts.ring.is_tainted_by_default(),
                &ui_blocks,
            )?;
            for p in &ui_pages {
                if p.mode == UiPageMode::Module {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "ui.pages.mode",
                        format!("sandboxed package '{}' cannot publish mode = \"module\" pages", pkg.name),
                    ));
                }
            }
        }

        // Ring3b clamp: forbid imp.module@1, imp.frame@1, mcp.app@2026-01-26, and mode = "frame".
        if opts.ring == TrustRing::Ring3b {
            for b in &ui_blocks {
                for r in &b.representations {
                    if matches!(
                        r.paradigm.as_str(),
                        PARADIGM_MODULE_V1 | PARADIGM_FRAME_V1 | PARADIGM_MCP_APP
                    ) {
                        return Err(PkgError::at(
                            PkgErrorCode::SlotViolation,
                            "ui.blocks.representations",
                            format!("Ring3b forbids non-declarative paradigm '{}'", r.paradigm),
                        ));
                    }
                }
            }
            for p in &ui_pages {
                if p.mode == UiPageMode::Frame {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "ui.pages.mode",
                        "Ring3b forbids mode = \"frame\" pages",
                    ));
                }
            }
        }

        // Verify Tier-1 fallback when required (`T-PKG-16`).
        if ui.effective_requires_tier1_fallback() && !ui_blocks.is_empty() {
            for b in &ui_blocks {
                let has_tier1 = b
                    .representations
                    .iter()
                    .any(|r| r.paradigm == PARADIGM_VIEW_V1 || is_declarative_paradigm(&r.paradigm));
                if !has_tier1 {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "ui.blocks.representations",
                        format!(
                            "block '{}' requires at least one Tier-1 declarative representation (e.g. imp.view@1)",
                            b.kind
                        ),
                    ));
                }
            }
        }

        // Verify all referenced UI assets & validate imp.view@1 spec_refs.
        for b in &ui_blocks {
            for r in &b.representations {
                if let Some(entry) = &r.entry {
                    check_regular_pkg_file(pkg_dir, entry, "ui.blocks.representations.entry")?;
                }
                if let Some(spec_ref) = &r.spec_ref {
                    let sp_path = check_regular_pkg_file(pkg_dir, spec_ref, "ui.blocks.representations.spec_ref")?;
                    if r.paradigm == PARADIGM_VIEW_V1 {
                        let raw_spec = fs::read_to_string(&sp_path).map_err(|e| {
                            PkgError::at(PkgErrorCode::SchemaInvalid, spec_ref.clone(), format!("read failed: {e}"))
                        })?;
                        let val: Value = serde_json::from_str(&raw_spec).map_err(|e| {
                            PkgError::at(PkgErrorCode::SchemaInvalid, spec_ref.clone(), format!("invalid JSON: {e}"))
                        })?;
                        hook.validate_view_spec(&val)?;
                        view_specs.push((b.kind.clone(), val));
                    }
                }
            }
        }
        for p in &ui_pages {
            if let Some(fe) = &p.frame_entry {
                check_regular_pkg_file(pkg_dir, fe, "ui.pages.frame_entry")?;
            }
            if let Some(dfe) = &p.detail_frame_entry {
                check_regular_pkg_file(pkg_dir, dfe, "ui.pages.detail_frame_entry")?;
            }
        }
    }

    // [slots.protocol]
    let mut protocol_instructions = None;
    let mut protocol_snapshot_id = None;
    let mut policy_overlay = None;
    if let Some(proto) = &pkg.slots.protocol {
        if let Some(instr_rel) = &proto.instructions {
            let p = check_regular_pkg_file(pkg_dir, instr_rel, "slots.protocol.instructions")?;
            let bytes = fs::read(&p).map_err(|e| {
                PkgError::at(PkgErrorCode::SchemaInvalid, instr_rel.clone(), format!("read failed: {e}"))
            })?;
            if bytes.len() > MAX_PROTOCOL_INSTRUCTIONS_BYTES {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    "slots.protocol.instructions",
                    format!(
                        "PROTOCOL.md ({} B) exceeds MAX_PROTOCOL_INSTRUCTIONS_BYTES ({MAX_PROTOCOL_INSTRUCTIONS_BYTES})",
                        bytes.len()
                    ),
                ));
            }
            let text = String::from_utf8(bytes).map_err(|_| {
                PkgError::at(PkgErrorCode::SchemaInvalid, instr_rel.clone(), "PROTOCOL.md must be valid UTF-8")
            })?;
            let digest = sha256_hex_bytes(text.as_bytes());
            protocol_snapshot_id = Some(format!("ac_proto:sha256:{digest}"));
            protocol_instructions = Some(text);
        }
        if let Some(ov_rel) = &proto.policy_overlay {
            if opts.ring == TrustRing::Ring3b {
                return Err(PkgError::at(
                    PkgErrorCode::OverlayDenied,
                    "slots.protocol.policy_overlay",
                    "Ring3b packages cannot declare policy_overlay",
                ));
            }
            let p = check_regular_pkg_file(pkg_dir, ov_rel, "slots.protocol.policy_overlay")?;
            let raw_ov = fs::read_to_string(&p).map_err(|e| {
                PkgError::at(PkgErrorCode::OverlayDenied, ov_rel.clone(), format!("read failed: {e}"))
            })?;
            let val: Value = serde_json::from_str(&raw_ov).map_err(|e| {
                PkgError::at(PkgErrorCode::OverlayDenied, ov_rel.clone(), format!("invalid JSON: {e}"))
            })?;
            // Structural pre-check (owner auth checked at install/apply time).
            validate_policy_overlay_json(&pkg.namespace, &val, true)?;
            policy_overlay = Some(val);
        }
        if let Some(coord_rel) = &proto.coordinator {
            if opts.ring == TrustRing::Ring3b {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.protocol.coordinator",
                    "Ring3b packages cannot declare executable coordinator",
                ));
            }
            let sub_raw = read_slot_submanifest_raw(pkg_dir, coord_rel)?;
            let sub = validate_slot_submanifest(&pkg, SlotKind::Protocol, None, None, opts.ring, &sub_raw)?;
            record_contracts(&sub);
        }
    }

    // [[slots.tool]]
    for t in &pkg.slots.tool {
        if opts.ring == TrustRing::Ring3b {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "slots.tool",
                "Ring3b packages cannot declare executable [[slots.tool]]",
            ));
        }
        let sub_raw = read_slot_submanifest_raw(pkg_dir, &t.manifest)?;
        let sub = validate_slot_submanifest(&pkg, SlotKind::Tool, Some(&t.id), None, opts.ring, &sub_raw)?;
        record_contracts(&sub);
    }

    // [[slots.skill]]
    let mut skills = Vec::new();
    for s in &pkg.slots.skill {
        let sp = check_regular_pkg_file(pkg_dir, &s.path, "slots.skill.path")?;
        let raw_md = fs::read_to_string(&sp).map_err(|e| {
            PkgError::at(PkgErrorCode::ManifestInvalid, s.path.clone(), format!("read failed: {e}"))
        })?;
        let meta = parse_skill_frontmatter(&s.id, &s.path, &raw_md)?;
        meta.validate()?;
        skills.push(meta);
    }

    // [[slots.state]]
    let mut has_state_schemas = false;
    for st in &pkg.slots.state {
        if let Some(m_rel) = &st.manifest {
            if opts.ring == TrustRing::Ring3b {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    "slots.state.manifest",
                    "Ring3b packages cannot declare executable state sub-manifest",
                ));
            }
            let sub_raw = read_slot_submanifest_raw(pkg_dir, m_rel)?;
            let sub = validate_slot_submanifest(&pkg, SlotKind::State, Some(&st.id), None, opts.ring, &sub_raw)?;
            record_contracts(&sub);
        }
        for sc in &st.schemas {
            check_regular_pkg_file(pkg_dir, sc, "slots.state.schemas")?;
            has_state_schemas = true;
        }
    }

    // [[slots.agent]]
    for ag in &pkg.slots.agent {
        if opts.ring == TrustRing::Ring3b {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "slots.agent",
                "Ring3b packages cannot declare executable [[slots.agent]]",
            ));
        }
        let sub_raw = read_slot_submanifest_raw(pkg_dir, &ag.manifest)?;
        let sub = validate_slot_submanifest(
            &pkg,
            SlotKind::Agent,
            Some(&ag.id),
            Some(ag.role),
            opts.ring,
            &sub_raw,
        )?;
        record_contracts(&sub);
    }

    // Validate bounded JSON schemas (both state schemas and tool parameter schemas).
    let _ = render_package_types(pkg_dir, &pkg)?;
    if opts.strict {
        check_package_codegen_freshness(pkg_dir, &pkg)?;
    }

    // Validate [provides] backing against real contracts / protocol / schemas.
    let backing_ctx = ProvidesBackingContext {
        package_name: pkg.name.clone(),
        namespace: pkg.namespace.clone(),
        is_ring1a_builtin: opts.ring == TrustRing::Ring1a,
        declared_contracts,
        has_protocol_slot: pkg.slots.protocol.is_some(),
        effective_protocol_major: pkg.effective_protocol_version()?,
        has_state_schemas_or_overlay: has_state_schemas || policy_overlay.is_some(),
    };
    validate_provides_backing(&pkg.provides, &backing_ctx)?;

    // Verify SealedBundleV2 if present (or mandatory when opts.verify_sealed).
    let bundle_path = pkg_dir.join(BUNDLE_MANIFEST_FILE);
    let has_sealed_bundle = bundle_path.exists();
    if opts.verify_sealed || has_sealed_bundle {
        let _ = verify_sealed_package_dir(
            pkg_dir,
            Some(&pkg),
            None,
            opts.host_target.as_deref(),
        )?;
    }

    Ok(ValidatedPackage {
        dir: pkg_dir.to_path_buf(),
        manifest: pkg,
        ring: opts.ring,
        package_sha256,
        files,
        protocol_instructions,
        protocol_snapshot_id,
        policy_overlay,
        ui_blocks,
        ui_pages,
        view_specs,
        skills,
        has_sealed_bundle,
    })
}

fn parse_skill_frontmatter(slot_id: &str, rel_path: &str, raw: &str) -> Result<SkillMeta, PkgError> {
    let trimmed = raw.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return Ok(SkillMeta {
            name: slot_id.to_string(),
            description: format!("Skill '{slot_id}'"),
            path: rel_path.to_string(),
            tags: Vec::new(),
            argument_hint: None,
        });
    };
    let Some((front, _body)) = rest.split_once("\n---") else {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            rel_path,
            "unterminated YAML frontmatter in SKILL.md",
        ));
    };
    let mut name = slot_id.to_string();
    let mut description = String::new();
    let mut tags = Vec::new();
    let mut argument_hint = None;
    for line in front.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            match key {
                "name" if !val.is_empty() => name = val.to_string(),
                "description" if !val.is_empty() => description = val.to_string(),
                "argument-hint" | "argument_hint" if !val.is_empty() => {
                    argument_hint = Some(val.to_string());
                }
                "tags" => {
                    let inner = val.trim_start_matches('[').trim_end_matches(']');
                    for t in inner.split(',') {
                        let ts = t.trim().trim_matches('"').trim_matches('\'');
                        if !ts.is_empty() {
                            tags.push(ts.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if description.is_empty() {
        description = format!("Skill '{name}'");
    }
    Ok(SkillMeta {
        name,
        description,
        path: rel_path.to_string(),
        tags,
        argument_hint,
    })
}

/// Strictly verifies a sealed bundle directory against `imp-bundle.toml`: 1:1 file bijection
/// (rejecting missing or extra files), exact byte lengths, SHA-256 digests, executable bit parity,
/// `package_sha256`, and optional `--sha256` pin (`specs/packages.md` §5.4, `T-PKG-15`).
pub fn verify_sealed_package_dir(
    pkg_dir: &Path,
    expected_pkg: Option<&PackageManifest>,
    expected_sha256_pin: Option<&str>,
    host_target: Option<&str>,
) -> Result<SealedBundleV2, PkgError> {
    let bundle_path = pkg_dir.join(BUNDLE_MANIFEST_FILE);
    let meta = fs::symlink_metadata(&bundle_path).map_err(|e| {
        PkgError::at(
            PkgErrorCode::DigestMismatch,
            BUNDLE_MANIFEST_FILE,
            format!("missing {BUNDLE_MANIFEST_FILE}: {e}"),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            BUNDLE_MANIFEST_FILE,
            "imp-bundle.toml must be a regular non-symlink file",
        ));
    }
    let raw = fs::read_to_string(&bundle_path).map_err(|e| {
        PkgError::at(PkgErrorCode::DigestMismatch, BUNDLE_MANIFEST_FILE, format!("read failed: {e}"))
    })?;
    let bundle: SealedBundleV2 = toml::from_str(&raw).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            BUNDLE_MANIFEST_FILE,
            format!("invalid imp-bundle.toml: {e}"),
        )
    })?;
    validate_sealed_bundle_v2(&bundle, expected_pkg, host_target)?;

    if let Some(pin) = expected_sha256_pin {
        if bundle.package_sha256 != pin {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                "package_sha256",
                format!(
                    "package_sha256 '{}' does not match expected pin '{pin}'",
                    bundle.package_sha256
                ),
            ));
        }
    }

    // Collect actual disk files strictly (no ignores except imp-bundle.toml).
    let actual_raw = collect_package_files_strict_no_ignores(pkg_dir)?;
    let actual_map: BTreeMap<String, (Vec<u8>, bool)> = actual_raw
        .into_iter()
        .map(|(p, data, exec)| (p, (data, exec)))
        .collect();

    let mut expected_paths = BTreeSet::new();
    for entry in &bundle.files {
        expected_paths.insert(entry.path.clone());
        let Some((data, actual_exec)) = actual_map.get(&entry.path) else {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                entry.path.clone(),
                format!("missing file '{}' listed in imp-bundle.toml", entry.path),
            ));
        };
        if data.len() as u64 != entry.bytes {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                entry.path.clone(),
                format!(
                    "byte length mismatch for '{}' (expected {}, got {})",
                    entry.path,
                    entry.bytes,
                    data.len()
                ),
            ));
        }
        let actual_sha = sha256_hex_bytes(data);
        if actual_sha != entry.sha256 {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                entry.path.clone(),
                format!(
                    "SHA-256 mismatch for '{}' (expected {}, got {actual_sha})",
                    entry.path, entry.sha256
                ),
            ));
        }
        if *actual_exec != entry.executable {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                entry.path.clone(),
                format!(
                    "executable bit mismatch for '{}' (expected {}, got {actual_exec})",
                    entry.path, entry.executable
                ),
            ));
        }
    }

    let extra: Vec<String> = actual_map
        .keys()
        .filter(|p| !expected_paths.contains(*p))
        .cloned()
        .collect();
    if !extra.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::DigestMismatch,
            extra[0].clone(),
            format!("unexpected extra file(s) on disk not in imp-bundle.toml: {}", extra.join(", ")),
        ));
    }
    Ok(bundle)
}

/// Verifies an installed package on disk against `packages.lock.toml` (`imp pkg check --lock` and boot).
pub fn verify_installed_package(paths: &PkgPaths, name: &str) -> Result<String, PkgError> {
    impromptu_core::pkg::validate_package_name(name, false, true)?;
    let lock = read_lockfile(&paths.lockfile_path)?;
    let locked = lock
        .package
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                name,
                format!("package '{name}' is not recorded in packages.lock.toml"),
            )
        })?;
    let pkg_dir = paths.package_dir(name);
    let has_bundle = pkg_dir.join(BUNDLE_MANIFEST_FILE).exists();
    if locked.ring == TrustRing::Ring2 && (locked.source.starts_with("archive:") || has_bundle) {
        let bundle = verify_sealed_package_dir(
            &pkg_dir,
            None,
            Some(&locked.package_sha256),
            Some(super::current_host_target()),
        )?;
        Ok(bundle.package_sha256)
    } else {
        // Unsealed Ring2 dir, Ring3a local, or --link dev mode:
        let collected = if locked.linked_source.is_some() {
            collect_package_files(&pkg_dir, true)?
        } else {
            collect_package_files_strict_no_ignores(&pkg_dir)?
        };
        let entries: Vec<BundleFileEntry> = collected
            .iter()
            .map(|(p, d, e)| BundleFileEntry {
                path: p.clone(),
                kind: "asset".into(),
                sha256: sha256_hex_bytes(d),
                bytes: d.len() as u64,
                executable: *e,
            })
            .collect();
        let actual_sha = compute_package_sha256(&entries)?;
        if locked.linked_source.is_some() {
            return Ok(actual_sha);
        }
        if actual_sha != locked.package_sha256 {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                name,
                format!(
                    "on-disk package_sha256 '{actual_sha}' does not match packages.lock.toml '{}'",
                    locked.package_sha256
                ),
            ));
        }
        Ok(actual_sha)
    }
}

/// Collects all existing namespaces (installed packages + retained deprecated schemas),
/// excluding installed package `skip_pkg` (for upgrades) and exact retained namespace
/// `skip_deprecated_ns` (for re-installing that namespace; `_`-prefix siblings stay blocked).
pub fn collect_known_namespaces(
    paths: &PkgPaths,
    skip_pkg: Option<&str>,
    skip_deprecated_ns: Option<&str>,
) -> Result<Vec<String>, PkgError> {
    let mut set = BTreeSet::new();
    let lock = read_lockfile(&paths.lockfile_path)?;
    for p in &lock.package {
        if skip_pkg != Some(p.name.as_str()) {
            set.insert(p.namespace.clone());
        }
    }
    let dep = read_deprecated_schemas(&paths.deprecated_schemas_path)?;
    for ns in dep.namespaces.keys() {
        if skip_deprecated_ns != Some(ns.as_str()) {
            set.insert(ns.clone());
        }
    }
    Ok(set.into_iter().collect())
}

//! Headless, zero-network, zero-DB, zero-asset UI manifest and `imp.view@1` validator crate
//! (`specs/packages.md` §§2.6, 2.8, `FB-1`), depending strictly on `impromptu_core`.
#![forbid(unsafe_code)]

pub mod arch_pages;
pub mod blocks;
pub mod shortcuts;
pub mod views_model;
pub mod views_validate;

use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::pkg::{
    has_proto_key, validate_ui_specs, PkgError, PkgErrorCode, TrustRing, UiBlockCapabilities,
    UiBlockCardinality, UiBlockMethodSpec, UiBlockSpec, UiDisplayMode, UiManifestValidator,
    UiOfflineMode, UiPageLayout, UiPageMode, UiPageNav, UiPageSpec, UiRepresentationOffer,
    UiSizeSlot,
};
use serde_json::Value;

/// Stateless headless [`UiManifestValidator`] implementation wired by `imp/` into `imp/src/pkg/`
/// and `packages/views` (`specs/packages.md` §§2.6, 2.7).
#[derive(Debug, Clone, Copy, Default)]
pub struct HeadlessUiManifestValidator;

fn to_blocks_ring(ring: TrustRing) -> blocks::TrustRing {
    match ring {
        TrustRing::Ring0 => blocks::TrustRing::Ring0,
        TrustRing::Ring1a => blocks::TrustRing::Ring1a,
        TrustRing::Ring1b => blocks::TrustRing::Ring1b,
        TrustRing::Ring2 => blocks::TrustRing::Ring2,
        TrustRing::Ring3a => blocks::TrustRing::Ring3a,
        TrustRing::Ring3b => blocks::TrustRing::Ring3b,
    }
}

fn map_block_err(err: blocks::BlockManifestError) -> PkgError {
    let code = match err.code {
        "unowned_kind_prefix" => PkgErrorCode::ScopeEscape,
        "capability_denied" if err.path.contains(".reads[") || err.path.contains(".writes[") => {
            PkgErrorCode::ScopeEscape
        }
        "duplicate_kind"
        | "invalid_toml"
        | "invalid_block_schema"
        | "invalid_plugin_name"
        | "invalid_ui_section" => PkgErrorCode::ManifestInvalid,
        "proto_key" | "invalid_schema" => PkgErrorCode::SchemaInvalid,
        _ => PkgErrorCode::SlotViolation,
    };
    PkgError::at(code, err.path, err.message)
}

fn to_ui_block_spec(b: blocks::BlockKindDecl) -> UiBlockSpec {
    UiBlockSpec {
        kind: b.kind,
        title: b.title,
        description: b.description,
        icon: b.icon,
        cardinality: match b.cardinality {
            blocks::BlockCardinality::Multi => UiBlockCardinality::Multi,
            blocks::BlockCardinality::Singleton => UiBlockCardinality::Singleton,
            blocks::BlockCardinality::SingletonPerTarget => UiBlockCardinality::SingletonPerTarget,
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
                        blocks::DisplayMode::Pane => UiDisplayMode::Pane,
                        blocks::DisplayMode::Inline => UiDisplayMode::Inline,
                        blocks::DisplayMode::Float => UiDisplayMode::Float,
                        blocks::DisplayMode::Drawer => UiDisplayMode::Drawer,
                        blocks::DisplayMode::Fullscreen => UiDisplayMode::Fullscreen,
                        blocks::DisplayMode::Pip => UiDisplayMode::Pip,
                        blocks::DisplayMode::Chrome => UiDisplayMode::Chrome,
                        blocks::DisplayMode::Glance => UiDisplayMode::Glance,
                    })
                    .collect(),
                size_slots: r
                    .size_slots
                    .into_iter()
                    .map(|s| match s {
                        blocks::SizeSlot::Sm => UiSizeSlot::Sm,
                        blocks::SizeSlot::Md => UiSizeSlot::Md,
                        blocks::SizeSlot::Lg => UiSizeSlot::Lg,
                    })
                    .collect(),
                offline: match r.offline {
                    blocks::OfflineMode::Interactive => UiOfflineMode::Interactive,
                    blocks::OfflineMode::Snapshot => UiOfflineMode::Snapshot,
                    blocks::OfflineMode::OnlineOnly => UiOfflineMode::OnlineOnly,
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

fn to_ui_page_spec(p: arch_pages::MvpPluginPageDecl) -> UiPageSpec {
    UiPageSpec {
        id: p.id,
        title: p.title,
        description: (!p.description.is_empty()).then_some(p.description),
        icon: p.icon,
        aria_label: (!p.aria_label.is_empty()).then_some(p.aria_label),
        nav: match p.nav {
            arch_pages::MvpPageNav::Primary => UiPageNav::Primary,
            arch_pages::MvpPageNav::Actions => UiPageNav::Actions,
            arch_pages::MvpPageNav::None => UiPageNav::None,
        },
        nav_order: Some(p.nav_order),
        nav_widget: p.nav_widget,
        default_priority: Some(p.default_priority),
        mode: match p.mode {
            arch_pages::MvpPageMode::Module => UiPageMode::Module,
            arch_pages::MvpPageMode::Frame => UiPageMode::Frame,
        },
        layout: match p.layout {
            arch_pages::MvpPageLayout::Pane => UiPageLayout::Pane,
            arch_pages::MvpPageLayout::Split => UiPageLayout::Split,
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

impl UiManifestValidator for HeadlessUiManifestValidator {
    fn validate_ui_blocks(
        &self,
        namespace: &str,
        ring: TrustRing,
        raw_plugin_toml: &str,
    ) -> Result<Vec<UiBlockSpec>, PkgError> {
        let decls = blocks::parse_ui_blocks_toml(namespace, raw_plugin_toml, to_blocks_ring(ring))
            .map_err(|mut errs| {
                errs.drain(..).next().map(map_block_err).unwrap_or_else(|| {
                    PkgError::at(
                        PkgErrorCode::SlotViolation,
                        "ui.blocks",
                        "invalid ui.blocks",
                    )
                })
            })?;
        let specs: Vec<UiBlockSpec> = decls.into_iter().map(to_ui_block_spec).collect();
        validate_ui_specs(namespace, ring, &specs, &[])?;
        Ok(specs)
    }

    fn validate_ui_pages(
        &self,
        namespace: &str,
        ring: TrustRing,
        raw_plugin_toml: &str,
    ) -> Result<Vec<UiPageSpec>, PkgError> {
        let tv: toml::Value = parse_toml_str(raw_plugin_toml).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "ui.pages",
                format!("invalid TOML manifest: {e}"),
            )
        })?;
        let role = arch_pages::UiPageOwnerRole::from_ui_shell(
            ring.is_first_party_plugin() && arch_pages::toml_declares_ui_shell(&tv),
        );
        let jv = serde_json::to_value(tv).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "ui.pages",
                format!("manifest JSON conversion failed: {e}"),
            )
        })?;
        if let Some(ui) = jv.get("ui") {
            if !ui.is_object() {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "ui",
                    "ui section must be a TOML table",
                ));
            }
        }
        let pages = match jv.pointer("/ui/pages") {
            None => Vec::new(),
            Some(Value::Array(arr)) => arr.clone(),
            Some(_) => {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "ui.pages",
                    "ui.pages must be a TOML array of tables",
                ));
            }
        };
        let decls = arch_pages::parse_plugin_pages_checked_with_role(namespace, role, pages)
            .map_err(|e| PkgError::at(PkgErrorCode::SlotViolation, "ui.pages", e))?;
        let specs: Vec<UiPageSpec> = decls.into_iter().map(to_ui_page_spec).collect();
        if role.is_ui_shell() {
            // `parse_plugin_pages_checked_with_role` already validated the shell-owned
            // `settings` page (including strict `slash == "settings"` and reserved params).
            let non_settings: Vec<UiPageSpec> = specs
                .iter()
                .filter(|p| p.id != arch_pages::SETTINGS_PAGE_ID)
                .cloned()
                .collect();
            validate_ui_specs(namespace, ring, &[], &non_settings)?;
        } else {
            validate_ui_specs(namespace, ring, &[], &specs)?;
        }
        Ok(specs)
    }

    fn validate_view_spec(&self, spec: &Value) -> Result<(), PkgError> {
        self.validate_view_spec_with_taint(spec, false)
    }

    fn validate_view_spec_with_taint(&self, spec: &Value, tainted: bool) -> Result<(), PkgError> {
        if has_proto_key(spec, 0) {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "view_spec",
                "ViewSpec contains forbidden prototype-pollution key or exceeds nesting depth",
            ));
        }
        let mut col = views_validate::Collector::default();
        let _ = views_validate::validate_view_spec(spec, "$", tainted, &mut col);
        if let Some(diag) = col.errors.into_iter().next() {
            let code = if diag.code == views_model::ERR_TAINT_BLOCKED {
                PkgErrorCode::SlotViolation
            } else {
                PkgErrorCode::SchemaInvalid
            };
            return Err(PkgError::at(
                code,
                diag.path,
                format!("{}: {}", diag.code, diag.message),
            ));
        }
        Ok(())
    }
}

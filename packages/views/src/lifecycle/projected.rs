//! Validation and `ViewsEngine` lookup helpers for server-projected prebuilt `ViewClass`es
//! (`[[ui.pages]]`, plugin-bundled declarative/block/widget views, and unmirrored
//! `<ui_dir>/widgets/*.view.json` specs).

use super::*;

pub(crate) struct ProjectedPageValidationInput<'a> {
    pub origin: ViewOrigin,
    pub ring: ViewTrustRing,
    pub paradigm: ViewParadigm,
    pub widgets_granted: bool,
    pub tainted: bool,
    pub allow_tainted: bool,
    pub allow_user_origin: bool,
    pub title: &'a str,
    pub frame_entry: Option<&'a str>,
    pub spec: &'a Value,
    pub capabilities: &'a ViewCapabilityManifest,
    pub data_ownership: &'a DataOwnershipSpec,
    pub params_schema: &'a BTreeMap<String, ViewParamDef>,
    pub ui_validator: Option<&'a dyn impromptu_core::pkg::UiManifestValidator>,
}

/// Validates a server-projected prebuilt `ViewClassBody` before returning it from the catalog:
/// enforces capability manifest, data ownership, params schema, frame-spec confinement (or
/// Ring-1-only `imp.module@1` per `OD-5(A)`), taint clamping, and zero ungranted widening.
pub(crate) fn validate_projected_page_class(
    input: ProjectedPageValidationInput<'_>,
) -> Result<(), ViewsError> {
    let allow_tainted = input.paradigm.is_declarative() && input.allow_tainted;
    if (!input.origin.is_compiled_builtin() && !input.allow_user_origin)
        || (input.ring == ViewTrustRing::Ring3b && !allow_tainted)
    {
        return Err(ViewsError::Forbidden(format!(
            "{ERR_CAPABILITY_DENIED}: projected view requires valid origin and ring"
        )));
    }
    let sandboxed = !input.ring.is_first_party();
    let base_tainted = input.tainted || input.ring == ViewTrustRing::Ring3b;
    let mut col = Collector::default();
    let mut tainted = validate_capability_manifest(
        input.capabilities,
        "$.capabilities",
        base_tainted,
        sandboxed,
        &mut col,
    ) || base_tainted;
    match input.paradigm {
        ViewParadigm::ImpFrameV1 => {
            let Some(entry) = input.frame_entry else {
                return Err(ViewsError::Invalid(
                    "missing_field: projected imp.frame@1 requires entry".into(),
                ));
            };
            let frame_spec = json!({ "entry": entry, "title": input.title, "protocol": "imp" });
            let meta = validate_spec_for_paradigm_with_validator(
                &SpecValidationInput {
                    paradigm: ViewParadigm::ImpFrameV1,
                    spec: &frame_spec,
                    path: "$.spec",
                    ring: input.ring,
                    mode: MountMode::Widget,
                    tainted,
                },
                input.ui_validator,
                &mut col,
            );
            tainted |= meta.tainted;
        }
        ViewParadigm::ImpModuleV1 => {
            if sandboxed || tainted {
                let _ = validate_spec_for_paradigm_with_validator(
                    &SpecValidationInput {
                        paradigm: ViewParadigm::ImpModuleV1,
                        spec: input.spec,
                        path: "$.spec",
                        ring: input.ring,
                        mode: MountMode::Layout,
                        tainted,
                    },
                    input.ui_validator,
                    &mut col,
                );
            }
        }
        other => {
            let meta = validate_spec_for_paradigm_with_validator(
                &SpecValidationInput {
                    paradigm: other,
                    spec: input.spec,
                    path: "$.spec",
                    ring: input.ring,
                    mode: MountMode::Widget,
                    tainted,
                },
                input.ui_validator,
                &mut col,
            );
            tainted |= meta.tainted;
        }
    }
    if tainted && !allow_tainted {
        return Err(ViewsError::Forbidden(format!(
            "{ERR_TAINT_BLOCKED}: projected view cannot be tainted"
        )));
    }
    let _ = validate_data_ownership(
        input.data_ownership,
        "$.data_ownership",
        input.origin,
        tainted,
        &mut col,
    );
    validate_params_schema(input.params_schema, "$.params_schema", &mut col);
    if let Some(summary) = col.first_error_summary() {
        return Err(ViewsError::Invalid(summary));
    }
    let empty_profile = SpecActionProfile::default();
    let profile = spec_action_profile(input.spec);
    let prev_profile = if input.paradigm.is_declarative()
        && !tainted
        && (input.ring.is_first_party() || input.widgets_granted || input.allow_user_origin)
    {
        &profile
    } else {
        &empty_profile
    };
    let widened = compute_widened_capabilities(WideningInput {
        declared: input.capabilities,
        granted: input.capabilities,
        prev_paradigm: (input.ring.is_first_party() || input.widgets_granted)
            .then_some(input.paradigm),
        next_paradigm: input.paradigm,
        prev_profile,
        next_profile: &profile,
    });
    if !widened.is_empty() {
        return Err(ViewsError::Forbidden(format!(
            "{ERR_CAPABILITY_DENIED}: projected view widens ungranted capabilities: {}",
            widened.join(", ")
        )));
    }
    Ok(())
}

impl ViewsEngine {
    pub fn with_ui_dir(mut self, ui_dir: Option<std::path::PathBuf>) -> Self {
        self.catalog_ctx.ui_dir = ui_dir;
        self
    }

    pub(crate) fn projected_catalog(&self) -> Arc<ProjectedPageCatalog> {
        load_projected_page_catalog(self.store.as_ref(), &self.catalog_ctx)
    }

    pub(crate) fn projected_catalog_with_ui_dir(
        &self,
        ui_dir: Option<&Path>,
    ) -> Arc<ProjectedPageCatalog> {
        if let Some(dir) = ui_dir {
            if self.catalog_ctx.ui_dir.as_deref() != Some(dir) {
                let mut ctx = self.catalog_ctx.clone();
                ctx.ui_dir = Some(dir.to_path_buf());
                return load_projected_page_catalog(self.store.as_ref(), &ctx);
            }
        }
        self.projected_catalog()
    }

    pub(crate) fn find_unshadowed_projected(
        &self,
        ui_dir: Option<&Path>,
        class_id: &str,
    ) -> Result<Option<ViewClassRecord>, ViewsError> {
        let store_live = self
            .resolve_class_node(class_id)?
            .and_then(|n| ViewClassBody::from_node(&n).ok())
            .is_some_and(|c| c.lifecycle != ViewClassLifecycle::Deleted);
        Ok(self
            .projected_catalog_with_ui_dir(ui_dir)
            .find_class_or_user_slug(class_id)
            .filter(|p| !(p.class.id.starts_with("vc_") && store_live))
            .cloned())
    }

    pub(crate) fn resolve_effective_class(
        &self,
        class_id_or_slug: &str,
    ) -> Result<Option<(ViewClassRecord, bool)>, ViewsError> {
        let key = class_id_or_slug.trim();
        if key.is_empty() {
            return Err(ViewsError::Invalid("class_id must not be empty".into()));
        }
        if let Some(node) = self.resolve_class_node(key)? {
            let rec = class_record_from_node(&node)?;
            if rec.class.lifecycle != ViewClassLifecycle::Deleted {
                return Ok(Some((rec, false)));
            }
        }
        if let Some(rec) = self.projected_catalog().find_class_or_user_slug(key) {
            return Ok(Some((rec.clone(), true)));
        }
        Ok(None)
    }
}

//! View Instance CRUD, `PerTierLayoutDeltas` move/promote, isolated soft-close/restore/delete,
//! and user-owned `view_record` CRUD (`<= 5,000` rows/class, `specs/views.md` §§6.1–6.4.1, `OD-5(A)`).

use super::*;
use crate::validate::is_valid_page_slug;

fn default_page_slug_for_key(raw_key: &str) -> String {
    let max_key = MAX_PAGE_ID_LEN - 2;
    let key: String = raw_key.chars().take(max_key).collect();
    let candidate = format!("v_{key}");
    if is_valid_page_slug(&candidate) {
        return candidate;
    }
    let prefixed: String = format!("view_{raw_key}").chars().take(max_key).collect();
    format!("v_{prefixed}")
}

pub(super) fn ensure_instance_caller_access(
    caller: &Caller,
    node: &Node,
    inst: &ViewInstanceBody,
) -> Result<(), ViewsError> {
    if is_store_principal(&caller.principal) || node.owner == caller.principal {
        return Ok(());
    }
    let scope = inst
        .placement
        .workspace_scope
        .unwrap_or(WorkspaceScope::Personal);
    if scope == WorkspaceScope::Personal {
        if is_privileged_caller(caller) && !is_human_principal(&node.owner) {
            return Ok(());
        }
        return Err(ViewsError::Forbidden(format!(
            "permission denied: caller '{}' cannot mutate personal view_instance '{}' owned by '{}'",
            caller.principal, inst.id, node.owner
        )));
    }
    if !is_privileged_caller(caller) {
        return Err(ViewsError::Forbidden(format!(
            "permission denied: non-human caller '{}' cannot mutate view_instance '{}' owned by '{}'",
            caller.principal, inst.id, node.owner
        )));
    }
    Ok(())
}

impl ViewsEngine {
    // -----------------------------------------------------------------------
    // View Instance CRUD, move (`PerTierLayoutDeltas`) & isolated soft-delete
    // -----------------------------------------------------------------------

    pub fn instance_list(
        &self,
        req: &ViewInstanceListReq,
    ) -> Result<ViewInstanceListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let include_closed = req.include_closed.unwrap_or(false);
        let projected = self.projected_catalog();
        let resolved_filter = req.class_id.as_ref().map(|cid| {
            let trimmed = cid.trim();
            if let Some(hit) = projected.find_class_or_user_slug(trimmed) {
                hit.class.id.clone()
            } else {
                self.resolve_class_node(trimmed)
                    .ok()
                    .flatten()
                    .map(|n| n.id)
                    .unwrap_or_else(|| trimmed.to_string())
            }
        });
        let nodes = if let Some(ref resolved) = resolved_filter {
            if req.include_closed.unwrap_or(false)
                || req.lifecycle == Some(ViewInstanceLifecycle::Closed)
            {
                self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &[])?
                    .into_iter()
                    .filter(|n| {
                        n.body.get("class_id").and_then(Value::as_str) == Some(resolved.as_str())
                    })
                    .collect()
            } else {
                let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{resolved}");
                self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_INSTANCE], &[])?
            }
        } else {
            self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &[])?
        };
        let mut follow_map = self.load_follows_selection_map()?;
        let mut out = Vec::new();
        let mut seen_ids = BTreeSet::new();
        for rec in &projected.instances {
            if let Some(ref cid) = resolved_filter {
                if &rec.instance.class_id != cid {
                    continue;
                }
            }
            if let Some(lc) = req.lifecycle {
                if rec.instance.lifecycle != lc {
                    continue;
                }
            }
            if let Some(ref ws) = req.workspace_id {
                if rec.instance.placement.workspace_id != ws.trim() {
                    continue;
                }
            }
            if let Some(surf) = req.surface {
                if rec.instance.surface != surf {
                    continue;
                }
            }
            seen_ids.insert(rec.instance.id.clone());
            out.push(rec.clone());
        }
        for node in &nodes {
            let follow = follow_map
                .remove(&node.id)
                .and_then(|s| s.into_iter().next());
            let rec = instance_record_from_node_with_follow(node, follow)?;
            if seen_ids.contains(&rec.instance.id) {
                continue;
            }
            if let Some(lc) = req.lifecycle {
                if rec.instance.lifecycle != lc {
                    continue;
                }
            } else if !include_closed
                && matches!(
                    rec.instance.lifecycle,
                    ViewInstanceLifecycle::Closed | ViewInstanceLifecycle::SoftClosed
                )
            {
                continue;
            }
            if let Some(ref ws) = req.workspace_id {
                if rec.instance.placement.workspace_id != ws.trim() {
                    continue;
                }
            }
            if let Some(surf) = req.surface {
                if rec.instance.surface != surf {
                    continue;
                }
            }
            out.push(rec);
        }
        out.sort_by(|a, b| {
            a.instance
                .placement
                .order
                .cmp(&b.instance.placement.order)
                .then_with(|| a.instance.id.cmp(&b.instance.id))
        });
        let truncated = out.len() > limit;
        if truncated {
            out.truncate(limit);
        }
        Ok(ViewInstanceListResp {
            instances: out,
            truncated,
        })
    }

    pub(super) fn load_follows_selection_map(
        &self,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, ViewsError> {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for edge in self
            .store
            .edge_list_kind(None, None, Some(EDGE_KIND_FOLLOWS_SELECTION))
            .map_err(ViewsError::Internal)?
        {
            if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                out.entry(edge.src).or_default().insert(dst);
            }
        }
        Ok(out)
    }

    pub(super) fn load_instance_record(&self, node: &Node) -> Result<ViewInstanceRecord, ViewsError> {
        let follow = self
            .store
            .edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_FOLLOWS_SELECTION))
            .map_err(ViewsError::Internal)?
            .into_iter()
            .find_map(|e| match Handle::parse(&e.dst) {
                Ok(Handle::Node(dst)) => Some(dst),
                _ => None,
            });
        instance_record_from_node_with_follow(node, follow)
    }

    pub(super) fn validate_link_acyclic(
        &self,
        instance_id: &str,
        candidate_bindings: Option<&[ParamLinkBinding]>,
        replace_follows: Option<Option<&str>>,
    ) -> Result<(), ViewsError> {
        if candidate_bindings.is_none_or(|b| b.is_empty())
            && matches!(replace_follows, None | Some(None))
        {
            return Ok(());
        }
        let all_nodes = self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &[])?;
        let mut live_ids = BTreeSet::new();
        let mut graph: BTreeMap<String, Vec<ParamLinkBinding>> = BTreeMap::new();
        for n in all_nodes {
            if let Ok(inst) = ViewInstanceBody::from_node(&n) {
                if !inst.lifecycle.is_live() {
                    continue;
                }
                live_ids.insert(inst.id.clone());
                if n.id == instance_id {
                    if candidate_bindings.is_none() {
                        if let Some(lb) = inst.link_bindings {
                            graph.insert(inst.id, lb);
                        }
                    }
                    continue;
                }
                if let Some(lb) = inst.link_bindings {
                    graph.insert(inst.id, lb);
                }
            }
        }
        live_ids.insert(instance_id.to_string());
        if let Some(cb) = candidate_bindings {
            if !cb.is_empty() {
                graph.insert(instance_id.to_string(), cb.to_vec());
            }
        }
        let mut follows = self.load_follows_selection_map()?;
        follows.retain(|follower, sources| {
            if !live_ids.contains(follower) {
                return false;
            }
            sources.retain(|src| live_ids.contains(src));
            !sources.is_empty()
        });
        if let Some(next_follow) = replace_follows {
            follows.remove(instance_id);
            if let Some(src) = next_follow {
                follows
                    .entry(instance_id.to_string())
                    .or_default()
                    .insert(src.to_string());
            }
        }
        check_view_link_cycles(&graph, &follows).map_err(ViewsError::Invalid)
    }

    fn ensure_page_slug_available(
        &self,
        page_slug: &str,
        exclude_instance_id: Option<&str>,
    ) -> Result<(), ViewsError> {
        let all_nodes = self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE], &[])?;
        for n in all_nodes {
            if exclude_instance_id == Some(n.id.as_str()) {
                continue;
            }
            if let Ok(inst) = ViewInstanceBody::from_node(&n) {
                if inst.lifecycle.is_live()
                    && inst.placement.page_slug.as_deref() == Some(page_slug)
                {
                    return Err(ViewsError::Conflict(format!(
                        "page_slug '{page_slug}' is already claimed by live view_instance '{}'",
                        inst.id
                    )));
                }
            }
        }
        Ok(())
    }

    fn schema_for_instance_version(
        &self,
        cls: &ViewClassBody,
        policy: UpgradePolicy,
        pinned_ver: Option<u32>,
    ) -> Result<BTreeMap<String, ViewParamDef>, ViewsError> {
        match policy {
            UpgradePolicy::FollowLatest => Ok(cls.params_schema.clone()),
            UpgradePolicy::PinVersion => {
                let pv = pinned_ver.ok_or_else(|| {
                    ViewsError::Invalid(
                        "missing_field: pin_version requires pinned_class_version >= 1".into(),
                    )
                })?;
                if pv == cls.lkg_version {
                    return Ok(cls.params_schema.clone());
                }
                let rev = self
                    .load_revisions(&cls.id)?
                    .into_iter()
                    .filter_map(|n| ViewRevisionBody::from_node(&n).ok())
                    .find(|r| r.version == pv && !r.staged)
                    .ok_or_else(|| {
                        ViewsError::NotFound(format!(
                            "view_class '{}' verified revision v{pv} not found",
                            cls.id
                        ))
                    })?;
                Ok(rev.params_schema)
            }
        }
    }

    pub fn instance_create(
        &self,
        caller: &Caller,
        req: &ViewInstanceCreateReq,
    ) -> Result<ViewInstanceRecord, ViewsError> {
        let (cls_rec, is_projected) = self
            .resolve_effective_class(&req.class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{}' not found", req.class_id)))?;
        if is_projected
            && (cls_rec.class.page.is_some()
                || cls_rec.class.paradigm == ViewParadigm::ImpModuleV1
                || cls_rec.class.id == "views.views")
        {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: compiled {} view_class '{}' cannot be embedded or re-instantiated (open '/?view={}' directly)",
                cls_rec.class.origin.as_str(),
                cls_rec.class.id,
                cls_rec.class.slug
            )));
        }
        let cls = cls_rec.class;
        if !matches!(
            cls.lifecycle,
            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
        ) {
            return Err(ViewsError::Conflict(format!(
                "cannot instantiate '{}' view_class '{}'",
                cls.lifecycle.as_str(),
                cls.id
            )));
        }

        let clone_src = match req.clone_from_instance_id.as_deref() {
            Some(cid) => {
                let cn = self
                    .store
                    .node_get(cid)
                    .map_err(ViewsError::Internal)?
                    .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
                    .ok_or_else(|| {
                        ViewsError::NotFound(format!("clone source view_instance '{cid}' not found"))
                    })?;
                let body = ViewInstanceBody::from_node(&cn).map_err(ViewsError::Internal)?;
                ensure_instance_caller_access(caller, &cn, &body)?;
                Some(body)
            }
            None => None,
        };

        let surface = req
            .surface
            .or_else(|| clone_src.as_ref().map(|c| c.surface))
            .unwrap_or_else(|| {
                cls.supported_surfaces
                    .first()
                    .copied()
                    .unwrap_or(ViewSurface::Pane)
            });
        if !cls.supported_surfaces.contains(&surface) {
            return Err(ViewsError::Invalid(format!(
                "unsupported_surface: surface '{}' not in class '{}' supported_surfaces",
                surface.as_str(),
                cls.id
            )));
        }

        let upgrade_policy = req.upgrade_policy.unwrap_or(UpgradePolicy::FollowLatest);
        let pinned_class_version = match upgrade_policy {
            UpgradePolicy::FollowLatest => None,
            UpgradePolicy::PinVersion => {
                Some(req.pinned_class_version.ok_or_else(|| {
                    ViewsError::Invalid(
                        "missing_field: pin_version requires pinned_class_version >= 1".into(),
                    )
                })?)
            }
        };
        let active_schema =
            self.schema_for_instance_version(&cls, upgrade_policy, pinned_class_version)?;

        let raw_params = req
            .param_values
            .clone()
            .or_else(|| clone_src.as_ref().map(|c| c.param_values.clone()))
            .unwrap_or_default();
        let param_values =
            validate_and_resolve_param_values(&active_schema, &raw_params).map_err(ViewsError::Invalid)?;
        let filter_state = req
            .filter_state
            .clone()
            .or_else(|| clone_src.as_ref().map(|c| c.filter_state.clone()))
            .unwrap_or_default();

        let page_slug = if surface == ViewSurface::Page {
            Some(
                req.page_slug
                    .clone()
                    .unwrap_or_else(|| default_page_slug_for_key(&cls.slug)),
            )
        } else {
            req.page_slug.clone()
        };
        let page_nav = if surface == ViewSurface::Page {
            Some(req.page_nav.unwrap_or(PageNavMode::None))
        } else {
            req.page_nav
        };
        let placement = ViewPlacement {
            workspace_id: req.workspace_id.trim().to_string(),
            workspace_scope: req.workspace_scope,
            container_id: req.container_id.clone(),
            page_slug,
            page_nav,
            order: req.order.unwrap_or(0),
            grid: req.grid.clone(),
            split_ratio: req.split_ratio,
            size_slot: req.size_slot.unwrap_or(cls.default_size_slot),
            pinned: req.pinned.unwrap_or(false),
            tier_deltas: req.tier_deltas.clone().filter(|d| !d.is_empty()),
        };
        validate_placement(surface, &placement).map_err(ViewsError::Invalid)?;
        if let Some(ref pslug) = placement.page_slug {
            self.ensure_page_slug_available(pslug, None)?;
        }

        if let Some(ref bid) = req.block_id {
            if !is_valid_ident(bid) || !bid.starts_with("blk_") {
                return Err(ViewsError::Invalid(format!(
                    "invalid_identifier: block_id '{bid}' must start with 'blk_'"
                )));
            }
        }

        let now_ms = now_unix_ms();
        let instance_id = fresh_id("vi_", now_ms);
        if req.link_bindings.is_some() || req.follows_selection_of.is_some() {
            self.validate_link_acyclic(
                &instance_id,
                req.link_bindings.as_deref(),
                req.follows_selection_of.as_deref().map(Some),
            )?;
        }

        if let Some(ref follow_id) = req.follows_selection_of {
            let exists = self
                .store
                .node_get(follow_id)
                .map_err(ViewsError::Internal)?
                .is_some_and(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE));
            if !exists {
                return Err(ViewsError::NotFound(format!(
                    "follows_selection target view_instance '{follow_id}' not found"
                )));
            }
        }

        let inst_body = ViewInstanceBody {
            id: instance_id.clone(),
            class_id: cls.id.clone(),
            block_id: req.block_id.clone(),
            title_override: req
                .title_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            upgrade_policy,
            pinned_class_version,
            migration_notice: None,
            surface,
            placement,
            param_values,
            filter_state,
            link_bindings: req.link_bindings.clone().filter(|v| !v.is_empty()),
            selection: None,
            detached_snapshot: None,
            lifecycle: ViewInstanceLifecycle::Active,
            soft_close_expires_ms: None,
        };

        let mut ops = vec![
            typed_put_op(&caller.principal, instance_id.clone(), &inst_body, &[])?,
            put_edge_op(
                &caller.principal,
                &instance_id,
                &inst_body.placement.workspace_id,
                EDGE_KIND_PLACED_IN,
            ),
        ];
        // Server-projected prebuilt classes are never persisted as Store `view_class` nodes, so
        // only link `instance_of` (target-typed to `view_class`) for Store-backed classes;
        // projected instances remain indexed via `class_id` and `view:class:<id>`.
        if !is_projected {
            ops.push(put_edge_op(
                &caller.principal,
                &instance_id,
                &cls.id,
                EDGE_KIND_INSTANCE_OF,
            ));
        }
        if let Some(ref follow_id) = req.follows_selection_of {
            ops.push(put_edge_op(
                &caller.principal,
                &instance_id,
                follow_id,
                EDGE_KIND_FOLLOWS_SELECTION,
            ));
        }
        if let Some(ref clone_id) = req.clone_from_instance_id {
            ops.push(put_edge_op(
                &caller.principal,
                &instance_id,
                clone_id,
                EDGE_KIND_DERIVED_FROM,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_INSTANCE_CREATED,
            &instance_id,
            json!({
                "instance_id": instance_id,
                "class_id": cls.id,
                "surface": surface.as_str(),
                "workspace_id": inst_body.placement.workspace_id,
                "page_slug": inst_body.placement.page_slug,
            }),
        ));

        let pre = [Precondition::NodeVersion {
            id: instance_id.clone(),
            expected: 0,
        }];
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&instance_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("created instance '{instance_id}' missing")))?;
        instance_record_from_node_with_follow(&saved, req.follows_selection_of.clone())
    }

    pub fn instance_update(
        &self,
        caller: &Caller,
        req: &ViewInstanceUpdateReq,
    ) -> Result<ViewInstanceRecord, ViewsError> {
        if self.projected_catalog().find_instance(&req.instance_id).is_some() {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: built-in/plugin page view_instance '{}' cannot be moved or deleted (disable the owning plugin via config.toml instead)",
                req.instance_id
            )));
        }
        let node = self
            .store
            .node_get(&req.instance_id)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_instance '{}' not found", req.instance_id))
            })?;
        let mut inst = ViewInstanceBody::from_node(&node).map_err(ViewsError::Internal)?;
        ensure_instance_caller_access(caller, &node, &inst)?;
        if inst.lifecycle == ViewInstanceLifecycle::Closed {
            return Err(ViewsError::Conflict(format!(
                "view_instance '{}' is closed",
                inst.id
            )));
        }
        if inst.detached_snapshot.is_some()
            && req.rebind_class_id.is_none()
            && (req.param_values.is_some()
                || req.upgrade_policy.is_some()
                || req.pinned_class_version.is_some()
                || req.apply_migrations.unwrap_or(false))
        {
            return Err(ViewsError::Conflict(format!(
                "view_instance '{}' is a read-only detached snapshot",
                inst.id
            )));
        }

        if req.clear_title_override.unwrap_or(false) {
            inst.title_override = None;
        } else if let Some(ref t) = req.title_override {
            let trimmed = t.trim();
            inst.title_override = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }

        let prev_class_id = inst.class_id.clone();
        let mut rebound_from_class: Option<String> = None;
        let mut rebound_to_projected = false;
        if let Some(ref target_cid) = req.rebind_class_id {
            let (target_rec, target_proj) = self
                .resolve_effective_class(target_cid)?
                .ok_or_else(|| {
                    ViewsError::NotFound(format!("rebind target view_class '{target_cid}' not found"))
                })?;
            if target_proj
                && (target_rec.class.page.is_some()
                    || target_rec.class.paradigm == ViewParadigm::ImpModuleV1
                    || target_rec.class.id == "views.views")
            {
                return Err(ViewsError::Forbidden(format!(
                    "{ERR_VIEW_CLASS_BUILTIN}: cannot rebind instance '{}' to compiled view_class '{}'",
                    inst.id, target_rec.class.id
                )));
            }
            let target_cls = target_rec.class;
            if !matches!(
                target_cls.lifecycle,
                ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
            ) {
                return Err(ViewsError::Conflict(format!(
                    "cannot rebind instance '{}' to '{}' view_class '{}'",
                    inst.id,
                    target_cls.lifecycle.as_str(),
                    target_cls.id
                )));
            }
            if !target_cls.supported_surfaces.contains(&inst.surface) {
                return Err(ViewsError::Invalid(format!(
                    "unsupported_surface: surface '{}' not in rebind target '{}' supported_surfaces",
                    inst.surface.as_str(),
                    target_cls.id
                )));
            }
            let next_policy = req.upgrade_policy.unwrap_or(UpgradePolicy::FollowLatest);
            let next_pinned = match next_policy {
                UpgradePolicy::FollowLatest => None,
                UpgradePolicy::PinVersion => req.pinned_class_version,
            };
            let schema = self.schema_for_instance_version(&target_cls, next_policy, next_pinned)?;
            let base_params = req.param_values.as_ref().unwrap_or(&inst.param_values);
            let candidate = if req.apply_migrations.unwrap_or(false) {
                let target_ver = next_pinned.unwrap_or(target_cls.lkg_version);
                let from_ver = inst.pinned_class_version.unwrap_or(1);
                apply_param_migrations(
                    base_params,
                    target_cls.param_migrations.as_deref().unwrap_or(&[]),
                    from_ver,
                    target_ver,
                )
            } else {
                base_params.clone()
            };
            inst.param_values =
                validate_and_resolve_param_values(&schema, &candidate).map_err(ViewsError::Invalid)?;
            if target_cls.id != prev_class_id {
                rebound_from_class = Some(prev_class_id.clone());
                rebound_to_projected = target_proj;
            }
            inst.class_id = target_cls.id;
            inst.upgrade_policy = next_policy;
            inst.pinned_class_version = next_pinned;
            inst.migration_notice = None;
            inst.detached_snapshot = None;
        } else {
            let next_policy = req.upgrade_policy.unwrap_or(inst.upgrade_policy);
            let next_pinned = match next_policy {
                UpgradePolicy::FollowLatest => None,
                UpgradePolicy::PinVersion => req.pinned_class_version.or(inst.pinned_class_version),
            };

            if inst.detached_snapshot.is_none()
                && (req.param_values.is_some()
                    || req.upgrade_policy.is_some()
                    || req.pinned_class_version.is_some()
                    || req.apply_migrations.unwrap_or(false))
            {
                let (cls_rec, _) = self
                    .resolve_effective_class(&inst.class_id)?
                    .ok_or_else(|| {
                        ViewsError::NotFound(format!("view_class '{}' not found", inst.class_id))
                    })?;
                let cls = cls_rec.class;
                let schema = self.schema_for_instance_version(&cls, next_policy, next_pinned)?;
                let candidate = if req.apply_migrations.unwrap_or(false) {
                    let target_ver = next_pinned.unwrap_or(cls.lkg_version);
                    let from_ver = inst.pinned_class_version.unwrap_or(cls.lkg_version);
                    let mut migrated = apply_param_migrations(
                        &inst.param_values,
                        cls.param_migrations.as_deref().unwrap_or(&[]),
                        from_ver,
                        target_ver,
                    );
                    if let Some(ref overrides) = req.param_values {
                        for (k, v) in overrides {
                            if v.is_null() {
                                migrated.remove(k);
                            } else {
                                migrated.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    migrated
                } else {
                    req.param_values.clone().unwrap_or_else(|| inst.param_values.clone())
                };
                inst.param_values = validate_and_resolve_param_values(&schema, &candidate)
                    .map_err(ViewsError::Invalid)?;
                inst.upgrade_policy = next_policy;
                inst.pinned_class_version = next_pinned;
                if next_policy == UpgradePolicy::FollowLatest
                    || req.upgrade_policy == Some(UpgradePolicy::PinVersion)
                {
                    inst.migration_notice = None;
                }
            }
        }

        if let Some(ref fs) = req.filter_state {
            validate_safe_json_map(fs, "$.filter_state").map_err(ViewsError::Invalid)?;
            inst.filter_state = fs.clone();
        }
        let follow_change: Option<Option<&str>> = if let Some(ref fid) = req.follows_selection_of {
            Some(Some(fid.as_str()))
        } else if req.clear_follows_selection.unwrap_or(false) {
            Some(None)
        } else {
            None
        };
        if req.link_bindings.is_some() || follow_change.is_some() {
            self.validate_link_acyclic(
                &inst.id,
                req.link_bindings.as_deref(),
                follow_change,
            )?;
        }
        if let Some(ref lbs) = req.link_bindings {
            inst.link_bindings = (!lbs.is_empty()).then(|| lbs.clone());
        }

        let mut ops = vec![typed_put_op(&node.owner, inst.id.clone(), &inst, &[])?];
        if let Some(ref old_cid) = rebound_from_class {
            ops.push(del_edge_op(
                &caller.principal,
                &inst.id,
                old_cid,
                EDGE_KIND_INSTANCE_OF,
            ));
            if !rebound_to_projected {
                ops.push(put_edge_op(
                    &caller.principal,
                    &inst.id,
                    &inst.class_id,
                    EDGE_KIND_INSTANCE_OF,
                ));
            }
        }
        if req.clear_follows_selection.unwrap_or(false) || req.follows_selection_of.is_some() {
            for edge in self
                .store
                .edge_list_kind(Some(&inst.id), None, Some(EDGE_KIND_FOLLOWS_SELECTION))
                .map_err(ViewsError::Internal)?
            {
                if let Ok(Handle::Node(dst_id)) = Handle::parse(&edge.dst) {
                    ops.push(del_edge_op(
                        &caller.principal,
                        &inst.id,
                        &dst_id,
                        EDGE_KIND_FOLLOWS_SELECTION,
                    ));
                }
            }
        }
        if let Some(ref follow_id) = req.follows_selection_of {
            if follow_id == &inst.id {
                return Err(ViewsError::Invalid(format!(
                    "{ERR_VIEW_LINK_CYCLE}: view_instance '{}' cannot follow its own selection",
                    inst.id
                )));
            }
            let exists = self
                .store
                .node_get(follow_id)
                .map_err(ViewsError::Internal)?
                .is_some_and(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE));
            if !exists {
                return Err(ViewsError::NotFound(format!(
                    "follows_selection target '{follow_id}' not found"
                )));
            }
            ops.push(put_edge_op(
                &caller.principal,
                &inst.id,
                follow_id,
                EDGE_KIND_FOLLOWS_SELECTION,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_INSTANCE_UPDATED,
            &inst.id,
            json!({ "instance_id": inst.id, "class_id": inst.class_id }),
        ));

        let pre = [Precondition::NodeVersion {
            id: inst.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;

        if let Some(ref old_cid) = rebound_from_class {
            let now_ms = now_unix_ms();
            let _ = self.reconcile_class_triggers(caller, old_cid, now_ms);
            let _ = self.reconcile_class_triggers(caller, &inst.class_id, now_ms);
        }
        let saved = self
            .store
            .node_get(&inst.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("updated instance '{}' missing", inst.id)))?;
        self.load_instance_record(&saved)
    }

    /// Updates caller-scoped `selection[principal]` on a `ViewInstance` without clobbering other
    /// principals' active selections (`specs/views.md` 4.3.2, `blocks.md` `OD-4(B)`).
    pub fn instance_select(
        &self,
        caller: &Caller,
        req: &ViewInstanceSelectReq,
    ) -> Result<ViewInstanceSelectResp, ViewsError> {
        if self.projected_catalog().find_instance(&req.instance_id).is_some() {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: built-in/plugin page view_instance '{}' cannot be modified",
                req.instance_id
            )));
        }
        let node = self
            .store
            .node_get(&req.instance_id)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_instance '{}' not found", req.instance_id))
            })?;
        let mut inst = ViewInstanceBody::from_node(&node).map_err(ViewsError::Internal)?;
        ensure_instance_caller_access(caller, &node, &inst)?;
        if !inst.lifecycle.is_live() {
            return Err(ViewsError::Conflict(format!(
                "view_instance '{}' is '{}' and cannot publish selection",
                inst.id,
                inst.lifecycle.as_str()
            )));
        }
        if req.selection.len() > MAX_SELECTION_REFS {
            return Err(ViewsError::Invalid(format!(
                "limit_out_of_range: selection count ({}) exceeds {MAX_SELECTION_REFS}",
                req.selection.len()
            )));
        }
        let next_refs: Vec<FrameSelectionRef> = if req.clear.unwrap_or(false) {
            Vec::new()
        } else {
            let mut cleaned = Vec::with_capacity(req.selection.len());
            for item in &req.selection {
                let id = item.id.trim();
                if id.is_empty()
                    || id.len() > 128
                    || is_proto_segment(id)
                    || id.chars().any(char::is_control)
                {
                    return Err(ViewsError::Invalid(format!(
                        "invalid_identifier: selection ref id '{}' is invalid",
                        item.id
                    )));
                }
                if let Some(ref field) = item.field {
                    if !is_valid_ident(field) {
                        return Err(ViewsError::Invalid(format!(
                            "invalid_identifier: selection ref field '{field}' is invalid"
                        )));
                    }
                }
                if let Some(ref val) = item.value {
                    let mut tmp = serde_json::Map::new();
                    tmp.insert("v".into(), val.clone());
                    validate_safe_json_map(&tmp, "$.selection.value").map_err(ViewsError::Invalid)?;
                }
                cleaned.push(FrameSelectionRef {
                    id: id.to_string(),
                    kind: item
                        .kind
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control))
                        .map(str::to_string),
                    label: item
                        .label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                        .map(str::to_string),
                    field: item.field.clone(),
                    value: item.value.clone(),
                });
            }
            cleaned
        };

        let principal = caller.principal.clone();
        let mut sel_map = inst.selection.take().unwrap_or_default();
        if next_refs.is_empty() {
            sel_map.remove(&principal);
        } else {
            sel_map.insert(principal.clone(), next_refs.clone());
        }
        inst.selection = (!sel_map.is_empty()).then_some(sel_map);

        let dst_handle = Handle::Node(inst.id.clone()).to_string();
        let follower_instance_ids: Vec<String> = self
            .store
            .edge_list_kind(None, Some(&dst_handle), Some(EDGE_KIND_FOLLOWS_SELECTION))
            .map_err(ViewsError::Internal)?
            .into_iter()
            .map(|e| e.src)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let pre = [Precondition::NodeVersion {
            id: inst.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let ops = vec![
            typed_put_op(&node.owner, inst.id.clone(), &inst, &[])?,
            emit_event_op(
                &caller.principal,
                EVENT_VIEW_SELECTION_UPDATED,
                &inst.id,
                json!({
                    "instance_id": inst.id,
                    "class_id": inst.class_id,
                    "principal": principal,
                    "count": next_refs.len(),
                    "follower_instance_ids": follower_instance_ids,
                }),
            ),
        ];
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&inst.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("instance '{}' missing", inst.id)))?;
        Ok(ViewInstanceSelectResp {
            record: self.load_instance_record(&saved)?,
            principal,
            selection: next_refs,
            follower_instance_ids,
        })
    }

    pub fn instance_move(
        &self,
        caller: &Caller,
        req: &ViewInstanceMoveReq,
    ) -> Result<ViewInstanceMoveResp, ViewsError> {
        if self.projected_catalog().find_instance(&req.instance_id).is_some() {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: built-in/plugin page view_instance '{}' cannot be moved or deleted (disable the owning plugin via config.toml instead)",
                req.instance_id
            )));
        }
        let node = self
            .store
            .node_get(&req.instance_id)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_instance '{}' not found", req.instance_id))
            })?;
        let mut inst = ViewInstanceBody::from_node(&node).map_err(ViewsError::Internal)?;
        ensure_instance_caller_access(caller, &node, &inst)?;
        if inst.lifecycle == ViewInstanceLifecycle::Closed {
            return Err(ViewsError::Conflict(format!(
                "view_instance '{}' is closed",
                inst.id
            )));
        }

        let prev_workspace = inst.placement.workspace_id.clone();
        let prev_page_slug = inst.placement.page_slug.clone();
        let prev_surface = inst.surface;
        let next_surface = req.surface.unwrap_or(inst.surface);

        if next_surface == ViewSurface::Page && inst.detached_snapshot.is_some() {
            return Err(ViewsError::Conflict(format!(
                "view_instance '{}' is a detached snapshot and cannot be promoted to surface 'page'",
                inst.id
            )));
        }
        if inst.detached_snapshot.is_none()
            && (next_surface != prev_surface || next_surface == ViewSurface::Page)
        {
            match self.resolve_effective_class(&inst.class_id)? {
                Some((cls_rec, _)) => {
                    let cls = cls_rec.class;
                    if next_surface == ViewSurface::Page
                        && !matches!(
                            cls.lifecycle,
                            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
                        )
                    {
                        return Err(ViewsError::Conflict(format!(
                            "cannot promote instance '{}' while view_class '{}' is '{}'",
                            inst.id,
                            cls.id,
                            cls.lifecycle.as_str()
                        )));
                    }
                    if !cls.supported_surfaces.contains(&next_surface) {
                        return Err(ViewsError::Invalid(format!(
                            "unsupported_surface: surface '{}' not in class '{}' supported_surfaces",
                            next_surface.as_str(),
                            cls.id
                        )));
                    }
                }
                None if next_surface == ViewSurface::Page => {
                    return Err(ViewsError::NotFound(format!(
                        "view_class '{}' not found for promoted instance '{}'",
                        inst.class_id, inst.id
                    )));
                }
                None => {}
            }
        }

        inst.surface = next_surface;
        if let Some(ref ws) = req.workspace_id {
            inst.placement.workspace_id = ws.trim().to_string();
        }
        if let Some(scope) = req.workspace_scope {
            inst.placement.workspace_scope = Some(scope);
        }
        if req.clear_container_id.unwrap_or(false) {
            inst.placement.container_id = None;
        } else if let Some(ref cid) = req.container_id {
            inst.placement.container_id = Some(cid.clone());
        }
        if let Some(ord) = req.order {
            inst.placement.order = ord;
        }
        if req.clear_grid.unwrap_or(false) {
            inst.placement.grid = None;
        } else if let Some(ref g) = req.grid {
            inst.placement.grid = Some(g.clone());
        }
        if let Some(r) = req.split_ratio {
            inst.placement.split_ratio = Some(r);
        }
        if let Some(slot) = req.size_slot {
            inst.placement.size_slot = slot;
        }
        if let Some(p) = req.pinned {
            inst.placement.pinned = p;
        }

        // Promotion / demotion across `surface == "page"` (`specs/views.md` 6.2.2).
        if next_surface == ViewSurface::Page {
            let pslug = req
                .page_slug
                .clone()
                .or_else(|| inst.placement.page_slug.clone())
                .unwrap_or_else(|| {
                    let base = inst.class_id.strip_prefix("vc_").unwrap_or("view");
                    default_page_slug_for_key(base)
                });
            inst.placement.page_slug = Some(pslug);
            inst.placement.page_nav = Some(
                req.page_nav
                    .or(inst.placement.page_nav)
                    .unwrap_or(PageNavMode::None),
            );
        } else {
            if req.page_slug.is_some() || req.page_nav.is_some() {
                return Err(ViewsError::Invalid(
                    "invalid_page_slug: page_slug and page_nav require surface 'page'".into(),
                ));
            }
            // Demoting off `page` atomically deregisters the dynamic `v_<slug>` route.
            inst.placement.page_slug = None;
            inst.placement.page_nav = None;
        }

        // Merge responsive `PerTierLayoutDeltas` without clobbering untouched tiers (6.2.1).
        if req.tier_deltas.is_some() || req.clear_tier.is_some() {
            let mut merged = inst.placement.tier_deltas.clone().unwrap_or_default();
            if let Some(ref patch) = req.tier_deltas {
                merged.merge_from(patch);
            }
            if let Some(clear) = req.clear_tier {
                match clear {
                    ViewportTier::Wide => merged.wide = None,
                    ViewportTier::Medium => merged.medium = None,
                    ViewportTier::Compact => merged.compact = None,
                    ViewportTier::Mobile => merged.mobile = None,
                }
            }
            inst.placement.tier_deltas = (!merged.is_empty()).then_some(merged);
        }

        validate_placement(inst.surface, &inst.placement).map_err(ViewsError::Invalid)?;
        if let Some(ref pslug) = inst.placement.page_slug {
            self.ensure_page_slug_available(pslug, Some(&inst.id))?;
        }

        let registered_page_slug = match (&prev_page_slug, &inst.placement.page_slug) {
            (prev, Some(next)) if prev.as_ref() != Some(next) => Some(next.clone()),
            _ => None,
        };
        let deregistered_page_slug = match (&prev_page_slug, &inst.placement.page_slug) {
            (Some(prev), next) if next.as_ref() != Some(prev) => Some(prev.clone()),
            _ => None,
        };

        let mut ops = vec![typed_put_op(&node.owner, inst.id.clone(), &inst, &[])?];
        if prev_workspace != inst.placement.workspace_id {
            ops.push(del_edge_op(
                &caller.principal,
                &inst.id,
                &prev_workspace,
                EDGE_KIND_PLACED_IN,
            ));
            ops.push(put_edge_op(
                &caller.principal,
                &inst.id,
                &inst.placement.workspace_id,
                EDGE_KIND_PLACED_IN,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_INSTANCE_MOVED,
            &inst.id,
            json!({
                "instance_id": inst.id,
                "surface": inst.surface.as_str(),
                "workspace_id": inst.placement.workspace_id,
                "registered_page_slug": registered_page_slug,
                "deregistered_page_slug": deregistered_page_slug,
            }),
        ));

        let pre = [Precondition::NodeVersion {
            id: inst.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&inst.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("moved instance '{}' missing", inst.id)))?;
        Ok(ViewInstanceMoveResp {
            record: self.load_instance_record(&saved)?,
            registered_page_slug,
            deregistered_page_slug,
        })
    }

    /// Fail-safe instance removal / soft-close / undo restore (`specs/views.md` §6.4.1).
    /// Strictly isolated: NEVER mutates `view_class`, sibling instances, `shared_reads`, or
    /// class-scoped `owned_data`.
    pub fn instance_delete(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        req: &ViewInstanceDeleteReq,
    ) -> Result<ViewInstanceDeleteResp, ViewsError> {
        if self.projected_catalog().find_instance(&req.instance_id).is_some() {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: built-in/plugin page view_instance '{}' cannot be moved or deleted (disable the owning plugin via config.toml instead)",
                req.instance_id
            )));
        }
        let node = self
            .store
            .node_get(&req.instance_id)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_instance '{}' not found", req.instance_id))
            })?;
        let mut inst = ViewInstanceBody::from_node(&node).map_err(ViewsError::Internal)?;
        ensure_instance_caller_access(caller, &node, &inst)?;
        let trigger_ids = self.load_owned_trigger_ids(&inst.id)?;
        let now_ms = now_unix_ms();
        let privileged = is_privileged_caller(caller);

        let mut ops = Vec::new();
        let mut paused_trigger_ids = Vec::new();
        let mut reaped_trigger_ids = Vec::new();
        let mut deregistered_page_slug = None;
        let mut cleaned_tag_node_ids = Vec::new();
        let mut pruned_link_instance_ids = Vec::new();
        let mut detached_overlay_ids = Vec::new();
        let mut restored_tag_node_ids = Vec::new();
        let mut restored_link_instance_ids = Vec::new();
        let sc_jid = Self::soft_close_journal_id(&inst.id);

        if req.restore.unwrap_or(false) {
            if inst.lifecycle != ViewInstanceLifecycle::SoftClosed {
                return Err(ViewsError::Conflict(format!(
                    "view_instance '{}' is '{}' (only 'soft_closed' instances can be restored)",
                    inst.id,
                    inst.lifecycle.as_str()
                )));
            }
            if let Some(ref pslug) = inst.placement.page_slug {
                if inst.detached_snapshot.is_some() {
                    return Err(ViewsError::Conflict(format!(
                        "cannot restore detached snapshot '{}' as promoted page '{pslug}'",
                        inst.id
                    )));
                }
                let cls_live = self
                    .resolve_effective_class(&inst.class_id)?
                    .is_some_and(|(rec, _)| {
                        matches!(
                            rec.class.lifecycle,
                            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
                        )
                    });
                if !cls_live {
                    return Err(ViewsError::Conflict(format!(
                        "cannot restore promoted page '{pslug}' while view_class '{}' is not active",
                        inst.class_id
                    )));
                }
                self.ensure_page_slug_available(pslug, Some(&inst.id))?;
            }
            inst.lifecycle = ViewInstanceLifecycle::Active;
            inst.soft_close_expires_ms = None;
            let keep_tags = self.unremovable_view_tags(caller, &node);
            ops.push(typed_put_op(&node.owner, inst.id.clone(), &inst, &keep_tags)?);
            if let Some(jn) = self
                .store
                .node_get(&sc_jid)
                .map_err(ViewsError::Internal)?
                .filter(|n| n.has_tag(NODE_KIND_VIEW_DELETION_JOURNAL))
            {
                let parsed_sc = ViewDeletionJournalBody::from_node(&jn).ok();
                if let Some(ref sc_journal) = parsed_sc {
                    let (rt, rl) = self.append_restore_instance_stash_ops(
                        caller,
                        privileged,
                        &inst,
                        sc_journal,
                        &mut ops,
                    )?;
                    restored_tag_node_ids = rt;
                    restored_link_instance_ids = rl;
                }
                if (privileged || jn.owner == caller.principal)
                    && !self.append_delete_or_strip_view_node_ops(caller, &jn, &mut ops)
                {
                    if let Some(mut cleared) = parsed_sc {
                        cleared.stashed_tag_refs.clear();
                        cleared.stashed_link_bindings.clear();
                        cleared.stashed_follow_edges.clear();
                        cleared.stashed_overlay_ids.clear();
                        let jkeep = self.unremovable_view_tags(caller, &jn);
                        ops.push(typed_put_op(&jn.owner, cleared.id.clone(), &cleared, &jkeep)?);
                    }
                }
            }
            for tid in &trigger_ids {
                if let Some(tn) = self.store.node_get(tid).map_err(ViewsError::Internal)? {
                    if privileged || tn.owner == caller.principal {
                        super::triggers::append_trigger_restore_ops(
                            &caller.principal,
                            &tn,
                            now_ms,
                            &mut ops,
                        );
                    }
                }
            }
            ops.push(emit_event_op(
                &caller.principal,
                EVENT_VIEW_INSTANCE_RESTORED,
                &inst.id,
                json!({ "instance_id": inst.id, "class_id": inst.class_id }),
            ));
        } else if req.force_close.unwrap_or(false) {
            deregistered_page_slug = inst.placement.page_slug.take();
            inst.placement.page_nav = None;
            inst.link_bindings = None;
            inst.lifecycle = ViewInstanceLifecycle::Closed;
            inst.soft_close_expires_ms = None;
            let keep_tags = self.unremovable_view_tags(caller, &node);
            ops.push(typed_put_op(&node.owner, inst.id.clone(), &inst, &keep_tags)?);
            if !inst.class_id.is_empty() {
                ops.push(del_edge_op(
                    &caller.principal,
                    &inst.id,
                    &inst.class_id,
                    EDGE_KIND_INSTANCE_OF,
                ));
            }
            let empty_skip = BTreeSet::new();
            let io = self.append_instance_close_cleanup_ops(
                InstanceCloseCtx {
                    caller,
                    privileged,
                    inst: &inst,
                    page_slug: deregistered_page_slug.as_deref(),
                    trigger_ids: &trigger_ids,
                    skip_instance_ids: &empty_skip,
                    skip_overlay_ids: &empty_skip,
                    defer_links_and_tags: false,
                },
                &mut reaped_trigger_ids,
                &mut ops,
            )?;
            cleaned_tag_node_ids = io.cleaned_tag_node_ids;
            pruned_link_instance_ids = io.pruned_link_instance_ids;
            detached_overlay_ids = io.detached_overlay_ids;
            if let Some(jn) = self
                .store
                .node_get(&sc_jid)
                .map_err(ViewsError::Internal)?
                .filter(|n| n.has_tag(NODE_KIND_VIEW_DELETION_JOURNAL))
            {
                if privileged || jn.owner == caller.principal {
                    self.append_delete_or_strip_view_node_ops(caller, &jn, &mut ops);
                }
            }
            ops.push(emit_event_op(
                &caller.principal,
                EVENT_VIEW_INSTANCE_DELETED,
                &inst.id,
                json!({
                    "instance_id": inst.id,
                    "class_id": inst.class_id,
                    "lifecycle": "closed",
                    "deregistered_page_slug": deregistered_page_slug,
                }),
            ));
        } else {
            if inst.lifecycle == ViewInstanceLifecycle::Closed {
                return Err(ViewsError::Conflict(format!(
                    "view_instance '{}' is already closed",
                    inst.id
                )));
            }
            let ttl = req
                .undoable_ttl_ms
                .unwrap_or(cfg.soft_close_ttl_ms);
            if !(1..=MAX_SOFT_CLOSE_TTL_MS).contains(&ttl) {
                return Err(ViewsError::Invalid(format!(
                    "out_of_range: undoable_ttl_ms {ttl} must be in 1..={MAX_SOFT_CLOSE_TTL_MS}"
                )));
            }
            let expires_ms = now_ms.saturating_add(ttl);
            let was_soft_closed = inst.lifecycle == ViewInstanceLifecycle::SoftClosed;
            inst.lifecycle = ViewInstanceLifecycle::SoftClosed;
            inst.soft_close_expires_ms = Some(expires_ms);
            let keep_tags = self.unremovable_view_tags(caller, &node);
            ops.push(typed_put_op(&node.owner, inst.id.clone(), &inst, &keep_tags)?);
            let empty_skip = BTreeSet::new();
            let io = self.append_instance_cross_app_cleanup_ops(
                &InstanceCloseCtx {
                    caller,
                    privileged,
                    inst: &inst,
                    page_slug: inst.placement.page_slug.as_deref(),
                    trigger_ids: &trigger_ids,
                    skip_instance_ids: &empty_skip,
                    skip_overlay_ids: &empty_skip,
                    defer_links_and_tags: false,
                },
                &mut ops,
            )?;
            let mut stashed_tags = io.stashed_tags;
            let mut stashed_links = io.stashed_links;
            let mut stashed_follows = io.stashed_follows;
            let mut stashed_overlay_ids = io.stashed_overlay_ids;
            let has_new_stash = !stashed_tags.is_empty()
                || !stashed_links.is_empty()
                || !stashed_follows.is_empty()
                || !stashed_overlay_ids.is_empty();
            let prior_sc = self
                .store
                .node_get(&sc_jid)
                .map_err(ViewsError::Internal)?
                .filter(|n| n.has_tag(NODE_KIND_VIEW_DELETION_JOURNAL));
            if has_new_stash {
                let mut sc_owner = caller.principal.clone();
                if let Some(ref pn) = prior_sc {
                    if !privileged && pn.owner != caller.principal {
                        sc_owner = pn.owner.clone();
                    }
                    if let Some(pj) = was_soft_closed
                        .then(|| ViewDeletionJournalBody::from_node(pn).ok())
                        .flatten()
                    {
                        for att in pj.stashed_tag_refs {
                            if let Some(cur) =
                                stashed_tags.iter_mut().find(|a| a.node_id == att.node_id)
                            {
                                for t in att.tags {
                                    if !cur.tags.contains(&t) {
                                        cur.tags.push(t);
                                    }
                                }
                                cur.tags.sort();
                            } else {
                                stashed_tags.push(att);
                            }
                        }
                        for sl in pj.stashed_link_bindings {
                            if let Some(cur) = stashed_links
                                .iter_mut()
                                .find(|l| l.instance_id == sl.instance_id)
                            {
                                for b in sl.bindings {
                                    if !cur.bindings.contains(&b) {
                                        cur.bindings.push(b);
                                    }
                                }
                            } else {
                                stashed_links.push(sl);
                            }
                        }
                        for sf in pj.stashed_follow_edges {
                            if !stashed_follows.contains(&sf) {
                                stashed_follows.push(sf);
                            }
                        }
                        for oid in pj.stashed_overlay_ids {
                            if !stashed_overlay_ids.contains(&oid) {
                                stashed_overlay_ids.push(oid);
                            }
                        }
                    }
                }
                let slug = self
                    .resolve_class_node(&inst.class_id)?
                    .and_then(|cn| ViewClassBody::from_node(&cn).ok())
                    .map(|c| c.slug)
                    .unwrap_or_else(|| {
                        inst.class_id
                            .strip_prefix("vc_")
                            .unwrap_or(&inst.class_id)
                            .to_string()
                    });
                let sc_journal = ViewDeletionJournalBody {
                    id: sc_jid.clone(),
                    class_id: inst.class_id.clone(),
                    slug,
                    class_version: inst.pinned_class_version.unwrap_or(1),
                    plan_hash: format!("soft_close:{}", inst.id),
                    instance_policy: InstanceDeletionPolicy::CascadeRemove,
                    data_policy: DataDeletionPolicy::TrashThenPurge,
                    phase: DeletionJournalPhase::Completed,
                    include_other_principals: false,
                    target_instance_ids: vec![inst.id.clone()],
                    target_page_slugs: inst.placement.page_slug.iter().cloned().collect(),
                    target_owned_node_ids: Vec::new(),
                    target_revision_ids: Vec::new(),
                    target_trigger_ids: trigger_ids.clone(),
                    stashed_tag_refs: stashed_tags,
                    stashed_link_bindings: stashed_links,
                    stashed_follow_edges: stashed_follows,
                    stashed_overlay_ids,
                    disk_mirror_path: None,
                    owned_markdown_paths: Vec::new(),
                    trashed_files: Vec::new(),
                    trash_rel_path: None,
                    trash_expires_ms: Some(expires_ms),
                    export_rel_path: None,
                    requested_by: caller.principal.clone(),
                    created_at_ms: now_ms,
                    completed_at_ms: Some(now_ms),
                };
                ops.push(typed_put_op(&sc_owner, sc_jid, &sc_journal, &[])?);
            }
            cleaned_tag_node_ids = io.cleaned_tag_node_ids;
            pruned_link_instance_ids = io.pruned_link_instance_ids;
            detached_overlay_ids = io.detached_overlay_ids;
            for tid in &trigger_ids {
                if let Some(tn) = self.store.node_get(tid).map_err(ViewsError::Internal)? {
                    if privileged || tn.owner == caller.principal {
                        super::triggers::append_trigger_pause_ops(
                            &caller.principal,
                            &tn,
                            &inst.id,
                            ViewTriggerSleepReason::SoftClosed,
                            &mut ops,
                        );
                        paused_trigger_ids.push(tid.clone());
                    }
                }
            }
            ops.push(emit_event_op(
                &caller.principal,
                EVENT_VIEW_INSTANCE_DELETED,
                &inst.id,
                json!({
                    "instance_id": inst.id,
                    "class_id": inst.class_id,
                    "lifecycle": "soft_closed",
                    "soft_close_expires_ms": inst.soft_close_expires_ms,
                }),
            ));
        }

        let pre = [Precondition::NodeVersion {
            id: inst.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;

        // Auto-sleep (or wake) any class-level `owns_trigger` cron jobs whose last live instance
        // just closed/soft-closed (or restored).
        if let Ok((slept, _woke)) = self.reconcile_class_triggers(caller, &inst.class_id, now_ms) {
            for tid in slept {
                if !paused_trigger_ids.contains(&tid) && !reaped_trigger_ids.contains(&tid) {
                    paused_trigger_ids.push(tid);
                }
            }
        }

        let saved = self
            .store
            .node_get(&inst.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("instance '{}' missing", inst.id)))?;
        Ok(ViewInstanceDeleteResp {
            record: self.load_instance_record(&saved)?,
            paused_trigger_ids,
            reaped_trigger_ids,
            deregistered_page_slug,
            cleaned_tag_node_ids,
            pruned_link_instance_ids,
            detached_overlay_ids,
            restored_tag_node_ids,
            restored_link_instance_ids,
        })
    }

    pub(super) fn append_instance_close_cleanup_ops(
        &self,
        ctx: InstanceCloseCtx<'_>,
        reaped_trigger_ids: &mut Vec<String>,
        ops: &mut Vec<CommitOp>,
    ) -> Result<cleanup::InstanceCleanupOutcome, ViewsError> {
        let actor = ctx.caller.principal.as_str();
        ops.push(del_edge_op(
            actor,
            &ctx.inst.id,
            &ctx.inst.placement.workspace_id,
            EDGE_KIND_PLACED_IN,
        ));
        let io = self.append_instance_cross_app_cleanup_ops(&ctx, ops)?;
        for tid in ctx.trigger_ids {
            ops.push(del_edge_op(actor, &ctx.inst.id, tid, EDGE_KIND_OWNS_TRIGGER));
            if let Some(tn) = self.store.node_get(tid).map_err(ViewsError::Internal)? {
                if ctx.privileged || tn.owner == actor {
                    if self.append_delete_or_strip_view_node_ops(ctx.caller, &tn, ops) {
                        reaped_trigger_ids.push(tid.clone());
                    } else {
                        super::triggers::append_trigger_pause_ops(
                            actor,
                            &tn,
                            &ctx.inst.class_id,
                            ViewTriggerSleepReason::SoftClosed,
                            ops,
                        );
                    }
                }
            }
        }
        Ok(io)
    }

    // -----------------------------------------------------------------------
    // User-owned `view_record` CRUD (`<= 5,000` rows per class, `OD-5(A)`)
    // -----------------------------------------------------------------------

    pub fn record_list(&self, req: &ViewRecordListReq) -> Result<ViewRecordListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let resolved_cid = self
            .resolve_class_node(&req.class_id)?
            .map(|n| n.id)
            .unwrap_or_else(|| req.class_id.trim().to_string());
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{resolved_cid}");
        let rows = self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_RECORD], &[])?;
        let include_orphaned = req.include_orphaned.unwrap_or(true);
        let orphan_tag = format!("{TAG_PREFIX_VIEW_ORPHANED}{resolved_cid}");
        let mut active_total = 0usize;
        let mut items = Vec::new();
        for node in &rows {
            let item = record_item_from_node(node)?;
            if item.record.lifecycle != ViewRecordLifecycle::Active {
                continue;
            }
            if !include_orphaned && node.has_tag(&orphan_tag) {
                continue;
            }
            active_total += 1;
            if let Some(ref coll) = req.collection {
                if item.record.collection != coll.trim() {
                    continue;
                }
            }
            items.push(item);
        }
        items.sort_by(|a, b| a.record.id.cmp(&b.record.id));
        let truncated = items.len() > limit;
        if truncated {
            items.truncate(limit);
        }
        Ok(ViewRecordListResp {
            records: items,
            total_class_rows: active_total,
            truncated,
        })
    }

    pub fn record_save(
        &self,
        caller: &Caller,
        req: &ViewRecordSaveReq,
    ) -> Result<ViewRecordSaveResp, ViewsError> {
        let cls_node = self
            .resolve_class_node(&req.class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{}' not found", req.class_id)))?;
        let cls = ViewClassBody::from_node(&cls_node).map_err(ViewsError::Internal)?;
        if cls.tainted || cls.ring == ViewTrustRing::Ring3b {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_TAINT_BLOCKED}: tainted / Ring 3b view_class '{}' is strictly read-only",
                cls.id
            )));
        }
        if !matches!(
            cls.lifecycle,
            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
        ) {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' is '{}' and cannot accept record writes",
                cls.id,
                cls.lifecycle.as_str()
            )));
        }
        let coll = cls
            .data_ownership
            .owned_data
            .as_ref()
            .and_then(|od| od.record_collections.as_ref())
            .and_then(|cs| cs.iter().find(|c| c.name == req.collection))
            .ok_or_else(|| {
                ViewsError::Invalid(format!(
                    "unknown_collection: collection '{}' is not declared in view_class '{}' owned_data.record_collections",
                    req.collection, cls.id
                ))
            })?;
        validate_record_data(coll, &req.data).map_err(ViewsError::Invalid)?;

        let _write_guard = lock_or_recover(&self.record_write_lock);
        let now_ms = now_unix_ms();
        let (rec_id, existing_node) = match req.record_id.as_deref() {
            Some(rid) => {
                if !is_valid_ident(rid) || !rid.starts_with("vrec_") {
                    return Err(ViewsError::Invalid(format!(
                        "invalid_identifier: record_id '{rid}' must match 'vrec_<id>'"
                    )));
                }
                let cur = self.store.node_get(rid).map_err(ViewsError::Internal)?;
                if let Some(ref cn) = cur {
                    if !cn.has_tag(NODE_KIND_VIEW_RECORD) {
                        return Err(ViewsError::Forbidden(format!(
                            "{ERR_SHARED_DATA_PROTECTED}: node '{rid}' is not a view_record"
                        )));
                    }
                    let prev = ViewRecordBody::from_node(cn).map_err(ViewsError::Internal)?;
                    if prev.class_id != cls.id || prev.collection != coll.name {
                        return Err(ViewsError::Invalid(format!(
                            "view_record '{rid}' belongs to '{}/{}', not '{}/{}'",
                            prev.class_id, prev.collection, cls.id, coll.name
                        )));
                    }
                }
                (rid.to_string(), cur)
            }
            None => (fresh_id("vrec_", now_ms), None),
        };

        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{}", cls.id);
        let existing_rows =
            self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_RECORD], &[])?;
        let total_class_rows = existing_rows.len();
        let total_coll_rows = existing_rows
            .iter()
            .filter(|n| n.body.get("collection").and_then(Value::as_str) == Some(&coll.name))
            .count();

        let created = existing_node.is_none();
        if created {
            if total_class_rows >= MAX_OWNED_COLLECTION_ROWS {
                return Err(ViewsError::Invalid(format!(
                    "{ERR_ROW_CAP_EXCEEDED}: view_class '{}' reached the {MAX_OWNED_COLLECTION_ROWS}-row view_record ceiling (escalate to plugin [[tables]])",
                    cls.id
                )));
            }
            let coll_cap = coll.effective_max_rows();
            if total_coll_rows >= coll_cap {
                return Err(ViewsError::Invalid(format!(
                    "{ERR_ROW_CAP_EXCEEDED}: collection '{}' reached max_rows ({coll_cap})",
                    coll.name
                )));
            }
        }

        let created_at_ms = existing_node
            .as_ref()
            .and_then(|n| n.body.get("created_at_ms").and_then(Value::as_i64))
            .unwrap_or(now_ms);
        let body = ViewRecordBody {
            id: rec_id.clone(),
            class_id: cls.id.clone(),
            collection: coll.name.clone(),
            schema_version: coll.schema_version,
            data: req.data.clone(),
            lifecycle: ViewRecordLifecycle::Active,
            trash_expires_ms: None,
            created_at_ms,
            updated_at_ms: now_ms,
        };

        let pre = [Precondition::NodeVersion {
            id: rec_id.clone(),
            expected: req
                .expected_version
                .or_else(|| existing_node.as_ref().map(|n| n.version))
                .unwrap_or(0),
        }];
        let rec_owner = existing_node.as_ref().map(|n| n.owner.as_str()).unwrap_or(&caller.principal);
        let mut ops = vec![typed_put_op(rec_owner, rec_id.clone(), &body, &[])?];
        if created {
            ops.push(put_edge_op(
                &caller.principal,
                &rec_id,
                &cls.id,
                EDGE_KIND_OWNED_BY_CLASS,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_RECORD_SAVED,
            &rec_id,
            json!({
                "record_id": rec_id,
                "class_id": cls.id,
                "collection": coll.name,
                "created": created,
            }),
        ));
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&rec_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("saved view_record '{rec_id}' missing")))?;
        Ok(ViewRecordSaveResp {
            item: record_item_from_node(&saved)?,
            created,
            total_class_rows: if created {
                total_class_rows + 1
            } else {
                total_class_rows
            },
        })
    }

    pub fn record_delete(
        &self,
        caller: &Caller,
        req: &ViewRecordDeleteReq,
    ) -> Result<ViewRecordDeleteResp, ViewsError> {
        let resolved_cid = self
            .resolve_class_node(&req.class_id)?
            .map(|n| {
                let cls = ViewClassBody::from_node(&n).map_err(ViewsError::Internal)?;
                if cls.tainted || cls.ring == ViewTrustRing::Ring3b {
                    return Err(ViewsError::Forbidden(format!(
                        "{ERR_TAINT_BLOCKED}: tainted / Ring 3b view_class '{}' is strictly read-only",
                        cls.id
                    )));
                }
                Ok(cls.id)
            })
            .transpose()?
            .unwrap_or_else(|| req.class_id.trim().to_string());

        let Some(node) = self.store.node_get(&req.record_id).map_err(ViewsError::Internal)? else {
            return Ok(ViewRecordDeleteResp {
                record_id: req.record_id.clone(),
                deleted: false,
            });
        };
        if !node.has_tag(NODE_KIND_VIEW_RECORD) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_SHARED_DATA_PROTECTED}: node '{}' is not a view_record",
                req.record_id
            )));
        }
        let rec = ViewRecordBody::from_node(&node).map_err(ViewsError::Internal)?;
        if rec.class_id != resolved_cid {
            return Err(ViewsError::Invalid(format!(
                "view_record '{}' does not belong to view_class '{resolved_cid}'",
                rec.id
            )));
        }
        let pre = [Precondition::NodeVersion {
            id: node.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let ops = vec![
            del_edge_op(
                &caller.principal,
                &node.id,
                &rec.class_id,
                EDGE_KIND_OWNED_BY_CLASS,
            ),
            CommitOp::DeleteNode {
                id: node.id.clone(),
                actor: caller.principal.clone(),
            },
            emit_event_op(
                &caller.principal,
                EVENT_VIEW_RECORD_DELETED,
                &node.id,
                json!({ "record_id": node.id, "class_id": rec.class_id }),
            ),
        ];
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;
        Ok(ViewRecordDeleteResp {
            record_id: node.id,
            deleted: true,
        })
    }

}

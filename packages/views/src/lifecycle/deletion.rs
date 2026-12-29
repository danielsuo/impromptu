//! 3-phase crash-safe View Class deletion (`view_class_delete_plan` + `view_class_delete`),
//! CAS-first `view_class_restore`, and idempotent `view_deletion_journal` / `.trash/` recovery
//! (`specs/views.md` §§3.1, 6.4.2, 10 `OD-4(A)` & `OD-7(A)`).

use super::*;

impl ViewsEngine {
    // -----------------------------------------------------------------------
    // 3-Phase Crash-Safe Class Deletion, Restore & `.trash/` Journal Recovery
    // -----------------------------------------------------------------------

    fn enumerate_class_impact(
        &self,
        ui_dir: Option<&Path>,
        class_id: &str,
    ) -> Result<EnumeratedImpact, ViewsError> {
        if let Some(projected) = self.find_unshadowed_projected(ui_dir, class_id)? {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: prebuilt {} view_class '{}' cannot be deleted (disable plugin '{}' or remove file directly)",
                projected.class.origin.as_str(),
                projected.class.id,
                projected.class.plugin.as_deref().unwrap_or("widgets")
            )));
        }
        let node = self
            .resolve_class_node(class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{class_id}' not found")))?;
        let cls = ViewClassBody::from_node(&node).map_err(ViewsError::Internal)?;
        if cls.origin.is_compiled_builtin() || cls.ring.is_first_party() {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: compiled builtin/plugin view_class '{}' cannot be deleted (disable via config.toml instead)",
                cls.id
            )));
        }

        let mut live_instance_nodes = Vec::new();
        let mut live_impacts = Vec::new();
        for inode in self.load_class_instances(&cls.id)? {
            let inst = ViewInstanceBody::from_node(&inode).map_err(ViewsError::Internal)?;
            if inst.lifecycle.is_live() && inst.detached_snapshot.is_none() {
                live_impacts.push(LiveInstanceImpact {
                    id: inst.id.clone(),
                    owner: inode.owner.clone(),
                    surface: inst.surface,
                    workbench_id: inst.placement.workbench_id.clone(),
                    workbench_scope: inst
                        .placement
                        .workbench_scope
                        .unwrap_or(WorkbenchScope::Personal),
                    pinned: inst.placement.pinned,
                    lifecycle: inst.lifecycle,
                    page_slug: inst.placement.page_slug.clone(),
                });
                live_instance_nodes.push((inode, inst));
            }
        }

        let owned_nodes = self.load_owned_data_nodes(&cls.id)?;
        let revision_nodes = self.load_revisions(&cls.id)?;
        let mut trigger_set: BTreeSet<String> =
            self.load_owned_trigger_ids(&cls.id)?.into_iter().collect();
        for (_, inst) in &live_instance_nodes {
            for tid in self.load_owned_trigger_ids(&inst.id)? {
                trigger_set.insert(tid);
            }
        }
        let owned_triggers: Vec<String> = trigger_set.into_iter().collect();

        let mut summary = OwnedDataSummary {
            view_revisions: revision_nodes.len(),
            ..Default::default()
        };
        let mut owned_ids = Vec::with_capacity(owned_nodes.len());
        for onode in &owned_nodes {
            owned_ids.push(onode.id.clone());
            summary.estimated_bytes = summary
                .estimated_bytes
                .saturating_add(canonical_json_bytes(&onode.body).len() as u64);
            if onode.has_tag(NODE_KIND_VIEW_RECORD) {
                summary.view_records += 1;
            } else if onode.has_tag(NODE_KIND_VIEW_ANNOTATION) {
                summary.view_annotations += 1;
            } else if onode.has_tag(NODE_KIND_VIEW_SAVED_FILTER) {
                summary.view_saved_filters += 1;
            } else if onode.has_tag(NODE_KIND_VIEW_ROLLUP) {
                summary.view_rollups += 1;
            }
        }

        let shared_md: BTreeSet<String> = cls
            .data_ownership
            .shared_reads
            .iter()
            .filter(|sr| sr.kind == SharedSourceKind::Markdown)
            .filter_map(|sr| sr.path.as_deref().map(|p| p.trim_end_matches('/').to_string()))
            .collect();
        if let Some(mpaths) = cls
            .data_ownership
            .owned_data
            .as_ref()
            .and_then(|od| od.markdown_paths.as_ref())
        {
            for mp in mpaths {
                // Defense-in-depth: never admit any path overlapping `shared_reads`.
                if shared_md.contains(&mp.path)
                    || shared_md.iter().any(|d| mp.path.starts_with(&format!("{d}/")))
                {
                    continue;
                }
                if let Some(dir) = ui_dir {
                    summary.estimated_bytes = summary
                        .estimated_bytes
                        .saturating_add(confined_file_len(dir, &mp.path));
                }
                summary.markdown_paths.push(mp.path.clone());
            }
        }
        summary.markdown_paths.sort();
        summary.markdown_paths.dedup();

        let mirror_rel = cls.disk_mirror_path.clone().or_else(|| {
            ui_dir.and_then(|dir| {
                let rel = mirror_rel_path_for_slug(&cls.slug).ok()?;
                (confined_file_len(dir, &rel) > 0).then_some(rel)
            })
        });
        if let (Some(dir), Some(ref rel)) = (ui_dir, &mirror_rel) {
            summary.estimated_bytes = summary
                .estimated_bytes
                .saturating_add(confined_file_len(dir, rel));
        }
        summary.disk_mirror_path = mirror_rel;

        let cross_app = self.enumerate_cross_app_impact(
            &cls,
            &live_instance_nodes,
            &owned_nodes,
            &owned_triggers,
        )?;
        let registered_surfaces = registered_surfaces_for_class(&cls, &live_impacts);
        let plan_hash = compute_plan_hash(PlanHashInput {
            class_id: &cls.id,
            class_version: cls.class_version,
            node_version: node.version,
            live_instances: &live_impacts,
            owned_node_ids: &owned_ids,
            owned_triggers: &owned_triggers,
            markdown_paths: &summary.markdown_paths,
            disk_mirror_path: summary.disk_mirror_path.as_deref(),
            cross_app_tags: &cross_app.tag_attachments,
            sibling_links: &cross_app.sibling_link_bindings,
            sibling_follows: &cross_app.sibling_follow_edges,
            overlay_instance_ids: &cross_app.overlay_instance_ids,
        });

        Ok(EnumeratedImpact {
            node,
            cls,
            live_instance_nodes,
            live_impacts,
            owned_nodes,
            revision_nodes,
            owned_triggers,
            summary,
            cross_app,
            registered_surfaces,
            plan_hash,
        })
    }

    /// Phase 1 (`DoorClass::Read`): enumerates live instances, owned artifacts, untouched
    /// `shared_reads`, deregistered surfaces, and the CAS `plan_hash` without mutating Store or disk.
    pub fn class_delete_plan(
        &self,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassDeletePlanReq,
    ) -> Result<ClassDeletionPlan, ViewsError> {
        let impact = self.enumerate_class_impact(ui_dir, &req.class_id)?;
        if impact.cls.lifecycle == ViewClassLifecycle::Deleted {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' is already deleted",
                impact.cls.id
            )));
        }
        let instance_policy = req.instance_policy.unwrap_or_default();
        let data_policy = req.data_policy.unwrap_or_default();
        let ttl = resolve_trash_ttl(req.trash_ttl_ms, cfg.trash_ttl_ms)?;
        let now_ms = now_unix_ms();

        let (trash_path, trash_expires_ms) = match data_policy {
            DataDeletionPolicy::TrashThenPurge | DataDeletionPolicy::ExportThenPurge => (
                Some(
                    trash_rel_dir_for_slug(&impact.cls.slug, now_ms)
                        .map_err(ViewsError::Invalid)?,
                ),
                Some(now_ms.saturating_add(ttl)),
            ),
            DataDeletionPolicy::Retain => (
                impact
                    .summary
                    .disk_mirror_path
                    .as_ref()
                    .and_then(|_| trash_rel_dir_for_slug(&impact.cls.slug, now_ms).ok()),
                Some(now_ms.saturating_add(ttl)),
            ),
            DataDeletionPolicy::PurgeNow => (None, None),
        };
        let export_path = (data_policy == DataDeletionPolicy::ExportThenPurge)
            .then(|| export_rel_dir_for_slug(&impact.cls.slug, now_ms))
            .transpose()
            .map_err(ViewsError::Invalid)?;

        let confirm = ConfirmSpec {
            title: format!("Delete view '{}'", impact.cls.title),
            summary: format!(
                "instance_policy={}, data_policy={}",
                instance_policy.as_str(),
                data_policy.as_str()
            ),
            blast_radius: if impact.cross_app.summary.tagged_node_count > 0
                || impact.cross_app.summary.sibling_link_count > 0
            {
                format!(
                    "{} live instance(s), {} view-owned record(s), {} owned markdown file(s), {} cross-app view:* tagged node(s), {} sibling link(s); {} shared source(s) untouched",
                    impact.live_impacts.len(),
                    impact.summary.total_owned_data_nodes(),
                    impact.summary.markdown_paths.len(),
                    impact.cross_app.summary.tagged_node_count,
                    impact.cross_app.summary.sibling_link_count,
                    impact.cls.data_ownership.shared_reads.len(),
                )
            } else {
                format!(
                    "{} live instance(s), {} view-owned record(s), {} owned markdown file(s); {} shared source(s) untouched",
                    impact.live_impacts.len(),
                    impact.summary.total_owned_data_nodes(),
                    impact.summary.markdown_paths.len(),
                    impact.cls.data_ownership.shared_reads.len(),
                )
            },
            confirm_label: if data_policy == DataDeletionPolicy::PurgeNow {
                "Purge permanently".into()
            } else {
                "Delete view".into()
            },
            cancel_label: Some("Cancel".into()),
            tone: Some("danger".into()),
            require_match: (data_policy == DataDeletionPolicy::PurgeNow)
                .then(|| impact.cls.slug.clone()),
        };

        Ok(ClassDeletionPlan {
            class_id: impact.cls.id,
            slug: impact.cls.slug,
            class_version: impact.cls.class_version,
            node_version: impact.node.version,
            origin: impact.cls.origin,
            ring: impact.cls.ring,
            door: DoorClass::OneWay,
            plan_hash: impact.plan_hash,
            instance_policy,
            data_policy,
            live_instances: impact.live_impacts,
            owned_triggers: impact.owned_triggers,
            owned_data_summary: impact.summary,
            cross_app_impact: impact.cross_app.summary,
            shared_reads_untouched: impact.cls.data_ownership.shared_reads,
            registered_surfaces: impact.registered_surfaces,
            trash_path,
            trash_expires_ms,
            export_path,
            confirm,
        })
    }

    /// Phases 2 & 3 (`DoorClass::OneWay`): executes 3-phase crash-safe View Class deletion with
    /// fail-safe defaults (`instance_policy = "block_if_active"`, `data_policy = "retain"`).
    pub fn class_delete(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassDeleteReq,
    ) -> Result<ViewClassDeleteResp, ViewsError> {
        self.class_delete_with_fault(caller, cfg, ui_dir, req, None)
    }

    /// Executes [`Self::class_delete`] with an optional deterministic mid-phase stop point so
    /// integration tests can simulate crashes after journal commit, Store mutation, or `.trash/`
    /// move and verify idempotent replay via [`Self::recover`].
    pub fn class_delete_with_fault(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassDeleteReq,
        stop_after: Option<DeleteStopAfter>,
    ) -> Result<ViewClassDeleteResp, ViewsError> {
        if req.offline.unwrap_or(false) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_OFFLINE_ONE_WAY}: one_way view_class_delete is blocked while offline"
            )));
        }
        if req.tainted.unwrap_or(false) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_TAINT_BLOCKED}: one_way view_class_delete is blocked from tainted contexts"
            )));
        }
        if !is_privileged_caller(caller) {
            return Err(ViewsError::Forbidden(
                "permission denied: one_way view_class_delete requires human confirmation".into(),
            ));
        }

        let impact = self.enumerate_class_impact(ui_dir, &req.class_id)?;
        if matches!(
            impact.cls.lifecycle,
            ViewClassLifecycle::Trashed | ViewClassLifecycle::Deleted
        ) {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' is already '{}'",
                impact.cls.id,
                impact.cls.lifecycle.as_str()
            )));
        }
        if let Some(ev) = req.expected_version {
            if ev != impact.node.version {
                return Err(ViewsError::Conflict(format!(
                    "expected_version {ev} mismatches current node_version {}",
                    impact.node.version
                )));
            }
        }
        if req.plan_hash.trim() != impact.plan_hash {
            return Err(ViewsError::Conflict(format!(
                "{ERR_PLAN_STALE}: plan_hash '{}' is stale (current '{}'); re-run view_class_delete_plan",
                req.plan_hash, impact.plan_hash
            )));
        }

        // Fail-safe defaults (`specs/views.md` §10 `OD-4(A)`).
        let instance_policy = req.instance_policy.unwrap_or(InstanceDeletionPolicy::BlockIfActive);
        let data_policy = req.data_policy.unwrap_or(DataDeletionPolicy::Retain);
        let include_others = req.include_other_principals.unwrap_or(false);

        if instance_policy == InstanceDeletionPolicy::BlockIfActive
            && !impact.live_impacts.is_empty()
        {
            return Err(ViewsError::Conflict(format!(
                "{ERR_VIEW_CLASS_IN_USE}: view_class '{}' has {} live instance(s); choose 'detach_snapshot' or 'cascade_remove'",
                impact.cls.id,
                impact.live_impacts.len()
            )));
        }

        if instance_policy == InstanceDeletionPolicy::CascadeRemove {
            let is_admin = caller_has_admin_role(self.store.as_ref(), caller);
            for inst in &impact.live_impacts {
                if inst.pinned
                    && inst.owner != caller.principal
                    && (!is_admin || !include_others)
                {
                    return Err(ViewsError::Forbidden(format!(
                        "{ERR_CROSS_PRINCIPAL_CASCADE}: cannot cascade-remove pinned instance '{}' owned by '{}' without owner/admin role and include_other_principals=true",
                        inst.id, inst.owner
                    )));
                }
            }
        }

        if data_policy == DataDeletionPolicy::PurgeNow
            && req.confirm_slug.as_deref() != Some(impact.cls.slug.as_str())
        {
            return Err(ViewsError::Invalid(format!(
                "{ERR_CONFIRM_REQUIRED}: data_policy 'purge_now' requires confirm_slug == '{}'",
                impact.cls.slug
            )));
        }
        if data_policy == DataDeletionPolicy::ExportThenPurge && ui_dir.is_none() {
            return Err(ViewsError::Invalid(
                "export_then_purge requires a configured ui_dir".into(),
            ));
        }

        let ttl = resolve_trash_ttl(req.trash_ttl_ms, cfg.trash_ttl_ms)?;
        let now_ms = now_unix_ms();
        let trash_expires_ms = (data_policy != DataDeletionPolicy::PurgeNow)
            .then(|| now_ms.saturating_add(ttl));

        // Assemble confined file list to move/purge (strictly mirror + owned markdown; never shared_reads).
        let mut files_to_handle: Vec<String> = Vec::new();
        if let Some(ref mrel) = impact.summary.disk_mirror_path {
            files_to_handle.push(mrel.clone());
        }
        if matches!(
            data_policy,
            DataDeletionPolicy::TrashThenPurge
                | DataDeletionPolicy::ExportThenPurge
                | DataDeletionPolicy::PurgeNow
        ) {
            files_to_handle.extend(impact.summary.markdown_paths.iter().cloned());
        }
        let mut trashed_files = Vec::with_capacity(files_to_handle.len());
        for (idx, rel) in files_to_handle.iter().enumerate() {
            let tname = trash_entry_name(idx, rel).map_err(ViewsError::Invalid)?;
            trashed_files.push(TrashedFileEntry {
                original_rel_path: rel.clone(),
                trash_file_name: tname,
            });
        }

        let trash_rel_path = if data_policy != DataDeletionPolicy::PurgeNow
            && (!trashed_files.is_empty()
                || matches!(
                    data_policy,
                    DataDeletionPolicy::TrashThenPurge | DataDeletionPolicy::ExportThenPurge
                ))
        {
            Some(
                trash_rel_dir_for_slug(&impact.cls.slug, now_ms).map_err(ViewsError::Invalid)?,
            )
        } else {
            None
        };
        let export_rel_path = (data_policy == DataDeletionPolicy::ExportThenPurge)
            .then(|| export_rel_dir_for_slug(&impact.cls.slug, now_ms))
            .transpose()
            .map_err(ViewsError::Invalid)?;

        // Write portable export bundle before mutating when `export_then_purge` is requested.
        if let (Some(dir), Some(ref exp_rel)) = (ui_dir, &export_rel_path) {
            let export_bundle = json!({
                "schema_version": VIEWS_SCHEMA_VERSION,
                "exported_at_ms": now_ms,
                "class": impact.cls,
                "owned_records": impact.owned_nodes.iter().map(|n| json!({
                    "id": n.id,
                    "tags": n.tags,
                    "owner": n.owner,
                    "body": n.body,
                })).collect::<Vec<_>>(),
            });
            write_export_archive(
                dir,
                exp_rel,
                &export_bundle,
                &impact.summary.markdown_paths,
            )
            .map_err(ViewsError::Internal)?;
        }

        let journal_id = fresh_id("vdel_", now_ms);
        let mut journal = ViewDeletionJournalBody {
            id: journal_id.clone(),
            class_id: impact.cls.id.clone(),
            slug: impact.cls.slug.clone(),
            class_version: impact.cls.class_version,
            plan_hash: impact.plan_hash.clone(),
            instance_policy,
            data_policy,
            phase: DeletionJournalPhase::JournalWritten,
            include_other_principals: include_others,
            target_instance_ids: impact.live_impacts.iter().map(|i| i.id.clone()).collect(),
            target_page_slugs: impact
                .live_impacts
                .iter()
                .filter_map(|i| i.page_slug.clone())
                .collect(),
            target_owned_node_ids: impact.owned_nodes.iter().map(|n| n.id.clone()).collect(),
            target_revision_ids: impact.revision_nodes.iter().map(|n| n.id.clone()).collect(),
            target_trigger_ids: impact.owned_triggers.clone(),
            stashed_tag_refs: if data_policy != DataDeletionPolicy::PurgeNow {
                if instance_policy == InstanceDeletionPolicy::CascadeRemove {
                    impact.cross_app.tag_attachments.clone()
                } else {
                    impact.cross_app.class_tag_attachments.clone()
                }
            } else {
                Vec::new()
            },
            stashed_link_bindings: Vec::new(),
            stashed_follow_edges: Vec::new(),
            stashed_overlay_ids: Vec::new(),
            disk_mirror_path: impact.summary.disk_mirror_path.clone(),
            owned_markdown_paths: impact.summary.markdown_paths.clone(),
            trashed_files,
            trash_rel_path: trash_rel_path.clone(),
            trash_expires_ms,
            export_rel_path: export_rel_path.clone(),
            requested_by: caller.principal.clone(),
            created_at_ms: now_ms,
            completed_at_ms: None,
        };

        // Durable journal checkpoint (Phase 3a).
        if stop_after == Some(DeleteStopAfter::JournalWritten) {
            let pre = [
                Precondition::NodeVersion {
                    id: impact.cls.id.clone(),
                    expected: impact.node.version,
                },
                Precondition::NodeVersion {
                    id: journal_id.clone(),
                    expected: 0,
                },
            ];
            let ops = vec![typed_put_op(
                &caller.principal,
                journal_id.clone(),
                &journal,
                &[],
            )?];
            commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
            return Ok(ViewClassDeleteResp {
                class_id: impact.cls.id,
                slug: impact.cls.slug,
                lifecycle: impact.cls.lifecycle,
                journal_id,
                journal_phase: DeletionJournalPhase::JournalWritten,
                instance_policy,
                data_policy,
                detached_instance_ids: Vec::new(),
                cascaded_instance_ids: Vec::new(),
                orphaned_owned_node_ids: Vec::new(),
                trashed_owned_node_ids: Vec::new(),
                purged_owned_node_ids: Vec::new(),
                reaped_trigger_ids: Vec::new(),
                cleaned_tag_node_ids: Vec::new(),
                pruned_link_instance_ids: Vec::new(),
                deregistered_surfaces: Vec::new(),
                shared_reads_untouched: impact.cls.data_ownership.shared_reads,
                trash_path: trash_rel_path,
                trash_expires_ms,
                export_path: export_rel_path,
            });
        }

        // Atomic Store commit writing `journal(store_applied)` + class + instance + owned-data ops.
        let mut store_outcome = self.apply_journal_store_phase(
            caller,
            &mut journal,
            Some(impact.node.version),
            0,
            Some(&impact.live_instance_nodes),
            now_ms,
        )?;

        if stop_after == Some(DeleteStopAfter::StoreApplied) {
            return Ok(self.build_delete_resp(&impact, &journal, &mut store_outcome));
        }

        // Confined filesystem move to `.trash/` (or staged purge on `purge_now`).
        self.apply_journal_fs_phase(caller, ui_dir, &mut journal)?;

        if stop_after == Some(DeleteStopAfter::FsApplied) {
            return Ok(self.build_delete_resp(&impact, &journal, &mut store_outcome));
        }

        // Finalize journal (`completed`).
        self.finalize_journal(caller, &mut journal, now_unix_ms())?;
        Ok(self.build_delete_resp(&impact, &journal, &mut store_outcome))
    }

    fn build_delete_resp(
        &self,
        impact: &EnumeratedImpact,
        journal: &ViewDeletionJournalBody,
        outcome: &mut StorePhaseOutcome,
    ) -> ViewClassDeleteResp {
        ViewClassDeleteResp {
            class_id: impact.cls.id.clone(),
            slug: impact.cls.slug.clone(),
            lifecycle: outcome.target_lifecycle,
            journal_id: journal.id.clone(),
            journal_phase: journal.phase,
            instance_policy: journal.instance_policy,
            data_policy: journal.data_policy,
            detached_instance_ids: std::mem::take(&mut outcome.detached_ids),
            cascaded_instance_ids: std::mem::take(&mut outcome.cascaded_ids),
            orphaned_owned_node_ids: std::mem::take(&mut outcome.orphaned_ids),
            trashed_owned_node_ids: std::mem::take(&mut outcome.trashed_ids),
            purged_owned_node_ids: std::mem::take(&mut outcome.purged_ids),
            reaped_trigger_ids: std::mem::take(&mut outcome.reaped_trigger_ids),
            cleaned_tag_node_ids: std::mem::take(&mut outcome.cleaned_tag_node_ids),
            pruned_link_instance_ids: std::mem::take(&mut outcome.pruned_link_instance_ids),
            deregistered_surfaces: impact.registered_surfaces.clone(),
            shared_reads_untouched: impact.cls.data_ownership.shared_reads.clone(),
            trash_path: journal.trash_rel_path.clone(),
            trash_expires_ms: journal.trash_expires_ms,
            export_path: journal.export_rel_path.clone(),
        }
    }

    fn apply_journal_store_phase(
        &self,
        caller: &Caller,
        journal: &mut ViewDeletionJournalBody,
        expected_class_version: Option<u64>,
        expected_journal_version: u64,
        preloaded_instances: Option<&[(Node, ViewInstanceBody)]>,
        now_ms: i64,
    ) -> Result<StorePhaseOutcome, ViewsError> {
        let mut outcome = StorePhaseOutcome {
            target_lifecycle: if journal.data_policy == DataDeletionPolicy::PurgeNow {
                ViewClassLifecycle::Deleted
            } else {
                ViewClassLifecycle::Trashed
            },
            ..Default::default()
        };

        let mut pre = vec![Precondition::NodeVersion {
            id: journal.id.clone(),
            expected: expected_journal_version,
        }];
        let mut ops = Vec::new();

        let cls_opt = self
            .store
            .node_get(&journal.class_id)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_CLASS));

        let cls_snapshot = if let Some(ref cnode) = cls_opt {
            if let Some(ev) = expected_class_version {
                pre.push(Precondition::NodeVersion {
                    id: cnode.id.clone(),
                    expected: ev,
                });
            }
            let mut cls = ViewClassBody::from_node(cnode).map_err(ViewsError::Internal)?;
            let snap = cls.clone();
            if cls.lifecycle != outcome.target_lifecycle
                || cls.deletion_journal_id.as_deref() != Some(journal.id.as_str())
            {
                cls.lifecycle = outcome.target_lifecycle;
                cls.trash_expires_ms = journal.trash_expires_ms;
                cls.deletion_journal_id = Some(journal.id.clone());
                if outcome.target_lifecycle == ViewClassLifecycle::Deleted {
                    cls.disk_mirror_path = None;
                }
                let keep_tags = self.unremovable_view_tags(caller, cnode);
                ops.push(typed_put_op(OMITTED_ACTOR, cls.id.clone(), &cls, &keep_tags)?);
            }
            Some(snap)
        } else {
            None
        };

        // Load target instances (either preloaded with CAS preconditions or re-queried on replay).
        let loaded_instances: Vec<(Node, ViewInstanceBody)> = match preloaded_instances {
            Some(list) => list.to_vec(),
            None => {
                let mut v = Vec::new();
                for iid in &journal.target_instance_ids {
                    if let Some(inode) = self.store.node_get(iid).map_err(ViewsError::Internal)? {
                        if inode.has_tag(NODE_KIND_VIEW_INSTANCE) {
                            let inst =
                                ViewInstanceBody::from_node(&inode).map_err(ViewsError::Internal)?;
                            v.push((inode, inst));
                        }
                    }
                }
                v
            }
        };

        let rev_map: BTreeMap<u32, ViewRevisionBody> = self
            .load_revisions(&journal.class_id)?
            .into_iter()
            .filter_map(|n| ViewRevisionBody::from_node(&n).ok())
            .map(|r| (r.version, r))
            .collect();

        let mut cleaned_tag_nodes = BTreeSet::new();
        let mut pruned_link_insts = BTreeSet::new();
        let target_inst_set: BTreeSet<String> =
            journal.target_instance_ids.iter().cloned().collect();
        let purged_overlay_skip: BTreeSet<String> =
            if journal.data_policy == DataDeletionPolicy::PurgeNow {
                journal.target_owned_node_ids.iter().cloned().collect()
            } else {
                BTreeSet::new()
            };
        let mut cascaded_for_links = BTreeSet::new();
        let mut stripped_tags_by_node: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (inode, mut inst) in loaded_instances {
            if !inst.lifecycle.is_live() || inst.detached_snapshot.is_some() {
                continue;
            }
            if preloaded_instances.is_some() {
                pre.push(Precondition::NodeVersion {
                    id: inode.id.clone(),
                    expected: inode.version,
                });
            }
            match journal.instance_policy {
                InstanceDeletionPolicy::BlockIfActive => {
                    return Err(ViewsError::Conflict(format!(
                        "{ERR_VIEW_CLASS_IN_USE}: view_class '{}' has live instance '{}'",
                        journal.class_id, inst.id
                    )));
                }
                InstanceDeletionPolicy::DetachSnapshot => {
                    let src_ver = inst
                        .pinned_class_version
                        .or_else(|| cls_snapshot.as_ref().map(|c| c.lkg_version))
                        .unwrap_or(journal.class_version);
                    let src_spec = rev_map
                        .get(&src_ver)
                        .map(|r| (r.paradigm, &r.spec))
                        .or_else(|| cls_snapshot.as_ref().map(|c| (c.paradigm, &c.spec)))
                        .map(|(p, s)| freeze_read_only_snapshot(p, s))
                        .unwrap_or_else(|| json!({ "read_only_snapshot": true }));
                    if inst.surface == ViewSurface::Page || inst.placement.page_slug.is_some() {
                        inst.surface = ViewSurface::Grid;
                        if let Some(ps) = inst.placement.page_slug.take() {
                            if !journal.target_page_slugs.contains(&ps) {
                                journal.target_page_slugs.push(ps);
                            }
                        }
                        inst.placement.page_nav = None;
                    }
                    inst.detached_snapshot = Some(DetachedSnapshot {
                        captured_at_ms: now_ms,
                        source_class_id: journal.class_id.clone(),
                        source_class_version: src_ver,
                        badge: "View deleted: read-only snapshot".into(),
                        frozen_document: src_spec,
                    });
                    let keep_tags = self.unremovable_view_tags(caller, &inode);
                    ops.push(typed_put_op(OMITTED_ACTOR, inst.id.clone(), &inst, &keep_tags)?);
                    ops.push(del_edge_op(
                        &caller.principal,
                        &inst.id,
                        &journal.class_id,
                        EDGE_KIND_INSTANCE_OF,
                    ));
                    outcome.detached_ids.push(inst.id);
                }
                InstanceDeletionPolicy::CascadeRemove => {
                    let inst_triggers = self.load_owned_trigger_ids(&inst.id)?;
                    let dereg_page = inst.placement.page_slug.take();
                    if let Some(ref ps) = dereg_page {
                        if !journal.target_page_slugs.contains(ps) {
                            journal.target_page_slugs.push(ps.clone());
                        }
                    }
                    inst.placement.page_nav = None;
                    inst.link_bindings = None;
                    inst.lifecycle = ViewInstanceLifecycle::Closed;
                    inst.soft_close_expires_ms = None;
                    let keep_tags = self.unremovable_view_tags(caller, &inode);
                    ops.push(typed_put_op(OMITTED_ACTOR, inst.id.clone(), &inst, &keep_tags)?);
                    ops.push(del_edge_op(
                        &caller.principal,
                        &inst.id,
                        &journal.class_id,
                        EDGE_KIND_INSTANCE_OF,
                    ));
                    let io = self.append_instance_close_cleanup_ops(
                        InstanceCloseCtx {
                            caller,
                            privileged: true,
                            inst: &inst,
                            page_slug: dereg_page.as_deref(),
                            trigger_ids: &inst_triggers,
                            skip_instance_ids: &target_inst_set,
                            skip_overlay_ids: &purged_overlay_skip,
                            defer_links_and_tags: true,
                        },
                        &mut outcome.reaped_trigger_ids,
                        &mut ops,
                    )?;
                    pruned_link_insts.extend(io.pruned_link_instance_ids);
                    // Delete any lingering soft-close stash journal for the cascaded instance.
                    let sc_jid = Self::soft_close_journal_id(&inst.id);
                    if let Some(sc_node) = self
                        .store
                        .node_get(&sc_jid)
                        .map_err(ViewsError::Internal)?
                        .filter(|n| n.has_tag(NODE_KIND_VIEW_DELETION_JOURNAL))
                    {
                        self.append_delete_or_strip_view_node_ops(caller, &sc_node, &mut ops);
                    }
                    cascaded_for_links.insert(inst.id.clone());
                    outcome.cascaded_ids.push(inst.id);
                }
            }
        }

        if !cascaded_for_links.is_empty() {
            for sl in self.append_prune_inbound_link_bindings_ops(
                caller,
                true,
                &cascaded_for_links,
                &target_inst_set,
                &mut ops,
            )? {
                pruned_link_insts.insert(sl.instance_id);
            }
        }

        // Strip cross-app `view:<slug>`, `view:slug:<slug>`, `view:class:<class_id>`, and any
        // deregistered `view:<page_slug>` / cascaded `view:instance:<id>` tags across external
        // Store nodes (preserving node bodies and non-`view:` tags untouched; stashed in
        // `journal.stashed_tag_refs` on reversible policies).
        let mut ext_tags = cleanup::class_owned_view_tags(&journal.class_id, &journal.slug);
        if journal.instance_policy == InstanceDeletionPolicy::CascadeRemove {
            for iid in &journal.target_instance_ids {
                if let Some(itag) = cleanup::instance_owned_view_tag(iid) {
                    ext_tags.push(itag);
                }
            }
        }
        if matches!(
            journal.instance_policy,
            InstanceDeletionPolicy::CascadeRemove | InstanceDeletionPolicy::DetachSnapshot
        ) {
            for ps in &journal.target_page_slugs {
                if let Some(ptag) = cleanup::page_slug_owned_view_tag(ps) {
                    ext_tags.push(ptag);
                }
            }
        }
        let mut skip_triggers: BTreeSet<String> =
            journal.target_trigger_ids.iter().cloned().collect();
        skip_triggers.extend(outcome.reaped_trigger_ids.iter().cloned());
        for att in self.append_strip_external_view_tags_ops(
            caller,
            &ext_tags,
            &skip_triggers,
            &mut ops,
        )? {
            cleaned_tag_nodes.insert(att.node_id.clone());
            if journal.data_policy != DataDeletionPolicy::PurgeNow {
                stripped_tags_by_node
                    .entry(att.node_id)
                    .or_default()
                    .extend(att.tags);
            }
        }
        journal.stashed_tag_refs = if journal.data_policy != DataDeletionPolicy::PurgeNow {
            stripped_tags_by_node
                .into_iter()
                .map(|(node_id, ts)| StashedTagAttachment {
                    node_id,
                    tags: ts.into_iter().collect(),
                })
                .collect()
        } else {
            Vec::new()
        };
        outcome.cleaned_tag_node_ids = cleaned_tag_nodes.into_iter().collect();
        outcome.pruned_link_instance_ids = pruned_link_insts.into_iter().collect();

        // Pause or delete class-level `owns_trigger` cron jobs (instance-scoped triggers on
        // cascaded instances were already reaped above; detached/retained instances' triggers are
        // reaped on `purge_now` and paused on reversible trash/retain).
        let class_trigger_ids: BTreeSet<String> = self
            .load_owned_trigger_ids(&journal.class_id)?
            .into_iter()
            .collect();
        for tid in &journal.target_trigger_ids {
            if outcome.reaped_trigger_ids.contains(tid) {
                continue;
            }
            if let Some(tn) = self.store.node_get(tid).map_err(ViewsError::Internal)? {
                if !tn.has_tag(NODE_KIND_CRON_TRIGGER) {
                    continue;
                }
                if journal.data_policy == DataDeletionPolicy::PurgeNow {
                    if class_trigger_ids.contains(tid) {
                        ops.push(del_edge_op(
                            &caller.principal,
                            &journal.class_id,
                            tid,
                            EDGE_KIND_OWNS_TRIGGER,
                        ));
                    }
                    let dst_handle = Handle::Node(tid.clone()).to_string();
                    for edge in self
                        .store
                        .edge_list_kind(None, Some(&dst_handle), Some(EDGE_KIND_OWNS_TRIGGER))
                        .map_err(ViewsError::Internal)?
                    {
                        if edge.src != journal.class_id {
                            ops.push(del_edge_op(
                                &caller.principal,
                                &edge.src,
                                tid,
                                EDGE_KIND_OWNS_TRIGGER,
                            ));
                        }
                    }
                    if self.append_delete_or_strip_view_node_ops(caller, &tn, &mut ops) {
                        outcome.reaped_trigger_ids.push(tid.clone());
                    } else {
                        super::triggers::append_trigger_pause_ops(
                            &caller.principal,
                            &tn,
                            &journal.class_id,
                            ViewTriggerSleepReason::ClassTrashed,
                            &mut ops,
                        );
                    }
                } else {
                    super::triggers::append_trigger_pause_ops(
                        &caller.principal,
                        &tn,
                        &journal.class_id,
                        ViewTriggerSleepReason::ClassTrashed,
                        &mut ops,
                    );
                }
            }
        }

        // Apply `data_policy` strictly to verified `view_owned` Store nodes (NEVER `shared_reads`).
        let orphan_tag = format!("{TAG_PREFIX_VIEW_ORPHANED}{}", journal.class_id);
        for oid in &journal.target_owned_node_ids {
            let Some(onode) = self.store.node_get(oid).map_err(ViewsError::Internal)? else {
                continue;
            };
            if !is_view_owned_data_node(&onode, &journal.class_id) {
                continue;
            }
            match journal.data_policy {
                DataDeletionPolicy::Retain => {
                    if !onode.has_tag(&orphan_tag) {
                        ops.push(CommitOp::AddTags {
                            id: onode.id.clone(),
                            tags: vec![orphan_tag.clone()],
                            actor: caller.principal.clone(),
                        });
                    }
                    outcome.orphaned_ids.push(onode.id);
                }
                DataDeletionPolicy::TrashThenPurge | DataDeletionPolicy::ExportThenPurge => {
                    if !onode.has_tag("status:trashed") {
                        ops.push(CommitOp::PatchNode {
                            id: onode.id.clone(),
                            patch: json!({
                                "lifecycle": "trashed",
                                "trash_expires_ms": journal.trash_expires_ms,
                            }),
                            actor: caller.principal.clone(),
                        });
                        ops.push(CommitOp::RemoveTags {
                            id: onode.id.clone(),
                            tags: vec!["status:active".into()],
                            actor: caller.principal.clone(),
                        });
                        ops.push(CommitOp::AddTags {
                            id: onode.id.clone(),
                            tags: vec!["status:trashed".into()],
                            actor: caller.principal.clone(),
                        });
                    }
                    outcome.trashed_ids.push(onode.id);
                }
                DataDeletionPolicy::PurgeNow => {
                    ops.push(del_edge_op(
                        &caller.principal,
                        &onode.id,
                        &journal.class_id,
                        EDGE_KIND_OWNED_BY_CLASS,
                    ));
                    for (kind, edge_kind) in [
                        (NODE_KIND_VIEW_ANNOTATION, EDGE_KIND_ANNOTATES),
                        (NODE_KIND_VIEW_OVERLAY, EDGE_KIND_PRESENTS),
                    ] {
                        if onode.has_tag(kind) {
                            for edge in self
                                .store
                                .edge_list_kind(Some(&onode.id), None, Some(edge_kind))
                                .map_err(ViewsError::Internal)?
                            {
                                if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                                    ops.push(del_edge_op(
                                        &caller.principal,
                                        &onode.id,
                                        &dst,
                                        edge_kind,
                                    ));
                                }
                            }
                        }
                    }
                    if self.append_delete_or_strip_view_node_ops(caller, &onode, &mut ops) {
                        outcome.purged_ids.push(onode.id);
                    }
                }
            }
        }

        // Purge immutable `view_revision` nodes on `purge_now` (kept during `trashed` TTL window so
        // `view_class_restore` recovers full LKG history).
        if journal.data_policy == DataDeletionPolicy::PurgeNow {
            for rid in &journal.target_revision_ids {
                if let Some(rnode) = self.store.node_get(rid).map_err(ViewsError::Internal)? {
                    if rnode.has_tag(NODE_KIND_VIEW_REVISION)
                        && rnode.body.get("class_id").and_then(Value::as_str)
                            == Some(journal.class_id.as_str())
                    {
                        ops.push(del_edge_op(
                            &caller.principal,
                            &rnode.id,
                            &journal.class_id,
                            EDGE_KIND_REVISION_OF,
                        ));
                        self.append_delete_or_strip_view_node_ops(caller, &rnode, &mut ops);
                    }
                }
            }
            self.append_deleted_class_edge_cleanup_ops(
                &caller.principal,
                &journal.class_id,
                false,
                &mut ops,
            )?;
        }

        journal.phase = DeletionJournalPhase::StoreApplied;
        ops.push(typed_put_op(
            OMITTED_ACTOR,
            journal.id.clone(),
            journal,
            &[],
        )?);
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_CLASS_DELETED,
            &journal.class_id,
            json!({
                "class_id": journal.class_id,
                "slug": journal.slug,
                "journal_id": journal.id,
                "instance_policy": journal.instance_policy.as_str(),
                "data_policy": journal.data_policy.as_str(),
                "lifecycle": outcome.target_lifecycle.as_str(),
                "trash_expires_ms": journal.trash_expires_ms,
                "cascaded_instance_ids": outcome.cascaded_ids,
                "detached_instance_ids": outcome.detached_ids,
            }),
        ));
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_BLOCK_CATALOG_UPDATED,
            &journal.class_id,
            json!({ "plugin": PLUGIN_NAME, "class_id": journal.class_id, "action": "delete" }),
        ));

        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
        Ok(outcome)
    }

    fn apply_journal_fs_phase(
        &self,
        caller: &Caller,
        ui_dir: Option<&Path>,
        journal: &mut ViewDeletionJournalBody,
    ) -> Result<(), ViewsError> {
        if let Some(dir) = ui_dir {
            if !journal.trashed_files.is_empty() || journal.trash_rel_path.is_some() {
                let manifest = json!({
                    "journal_id": journal.id,
                    "class_id": journal.class_id,
                    "slug": journal.slug,
                    "data_policy": journal.data_policy.as_str(),
                    "created_at_ms": journal.created_at_ms,
                    "trash_expires_ms": journal.trash_expires_ms,
                    "files": journal.trashed_files,
                });
                if journal.data_policy == DataDeletionPolicy::PurgeNow {
                    purge_confined_files(
                        dir,
                        &journal.slug,
                        journal.created_at_ms,
                        &journal.trashed_files,
                        &manifest,
                    )
                    .map_err(ViewsError::Internal)?;
                } else if let Some(ref trash_rel) = journal.trash_rel_path {
                    move_files_to_trash(dir, trash_rel, &journal.trashed_files, &manifest)
                        .map_err(ViewsError::Internal)?;
                }
            }
        }
        let jnode = self
            .store
            .node_get(&journal.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("journal '{}' missing", journal.id)))?;
        journal.phase = DeletionJournalPhase::FsApplied;
        let pre = [Precondition::NodeVersion {
            id: journal.id.clone(),
            expected: jnode.version,
        }];
        let ops = vec![typed_put_op(
            OMITTED_ACTOR,
            journal.id.clone(),
            journal,
            &[],
        )?];
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
        Ok(())
    }

    fn finalize_journal(
        &self,
        caller: &Caller,
        journal: &mut ViewDeletionJournalBody,
        completed_at_ms: i64,
    ) -> Result<(), ViewsError> {
        let jnode = self
            .store
            .node_get(&journal.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("journal '{}' missing", journal.id)))?;
        journal.phase = DeletionJournalPhase::Completed;
        journal.completed_at_ms = Some(completed_at_ms);
        let pre = [Precondition::NodeVersion {
            id: journal.id.clone(),
            expected: jnode.version,
        }];
        let keep_tags = self.unremovable_view_tags(caller, &jnode);
        let ops = vec![typed_put_op(
            OMITTED_ACTOR,
            journal.id.clone(),
            journal,
            &keep_tags,
        )?];
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
        Ok(())
    }

    /// 1-tap restore of a `trashed` `ViewClass` (plus its trashed owned records and `.trash/` files)
    /// before `trash_expires_ms` (`specs/views.md` §6.4.2).
    pub fn class_restore(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewClassRestoreReq,
    ) -> Result<ViewClassRestoreResp, ViewsError> {
        if let Some(proj) = self.find_unshadowed_projected(ui_dir, &req.class_id)? {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: compiled {} view_class '{}' cannot be restored",
                proj.class.origin.as_str(),
                proj.class.id
            )));
        }
        let node = self
            .resolve_class_node(&req.class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{}' not found", req.class_id)))?;
        let mut cls = ViewClassBody::from_node(&node).map_err(ViewsError::Internal)?;
        if cls.lifecycle != ViewClassLifecycle::Trashed {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' is '{}' (only 'trashed' classes can be restored)",
                cls.id,
                cls.lifecycle.as_str()
            )));
        }
        if let Some(ev) = req.expected_version {
            if ev != node.version {
                return Err(ViewsError::Conflict(format!(
                    "expected_version {ev} mismatches current node_version {}",
                    node.version
                )));
            }
        }
        if cls.trash_expires_ms.is_some_and(|exp| exp <= now_unix_ms()) {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' trash retention window has expired",
                cls.id
            )));
        }
        let journal = match cls.deletion_journal_id.as_deref() {
            Some(jid) => self
                .store
                .node_get(jid)
                .map_err(ViewsError::Internal)?
                .and_then(|n| ViewDeletionJournalBody::from_node(&n).ok()),
            None => None,
        };
        if let Some(ref j) = journal {
            if j.phase != DeletionJournalPhase::Completed {
                return Err(ViewsError::Conflict(format!(
                    "view_class '{}' has incomplete deletion journal '{}' ({}); run view_recover before restoring",
                    cls.id,
                    j.id,
                    j.phase.as_str()
                )));
            }
        }

        let planned_restore_files: Vec<String> = journal
            .as_ref()
            .filter(|j| ui_dir.is_some() && j.trash_rel_path.is_some())
            .map(|j| j.trashed_files.iter().map(|f| f.original_rel_path.clone()).collect())
            .unwrap_or_default();

        cls.lifecycle = ViewClassLifecycle::Active;
        cls.trash_expires_ms = None;
        cls.deletion_journal_id = None;
        let mirror_after_commit = ui_dir.is_some() && should_mirror_class(cfg, &cls);
        if mirror_after_commit {
            cls.disk_mirror_path =
                Some(mirror_rel_path_for_slug(&cls.slug).map_err(ViewsError::Invalid)?);
        }

        let mut ops = vec![typed_put_op(OMITTED_ACTOR, cls.id.clone(), &cls, &[])?];
        let mut restored_owned_node_ids = Vec::new();
        let orphan_tag = format!("{TAG_PREFIX_VIEW_ORPHANED}{}", cls.id);
        let caller_is_human = is_human_principal(&caller.principal);
        let caller_is_store = is_store_principal(&caller.principal);
        for onode in self.load_owned_data_nodes(&cls.id)? {
            let has_orphan = onode.has_tag(&orphan_tag);
            if has_orphan && !caller_is_human {
                let entries = node_tag_entries_backend(
                    self.store.as_ref(),
                    Some(&onode.id),
                    Some(&orphan_tag),
                    Some(64),
                )
                .map_err(ViewsError::Internal)?;
                let privileged_orphan = entries.iter().any(|e| {
                    e.tag == orphan_tag
                        && (is_human_principal(&e.source)
                            || (!caller_is_store && is_store_principal(&e.source)))
                });
                if privileged_orphan {
                    return Err(ViewsError::Forbidden(format!(
                        "permission denied: restoring view_class '{}' requires a human caller to clear privileged orphan tag '{orphan_tag}' on node '{}'",
                        cls.id, onode.id
                    )));
                }
            }
            if onode.has_tag("status:trashed") {
                ops.push(CommitOp::PatchNode {
                    id: onode.id.clone(),
                    patch: json!({
                        "lifecycle": "active",
                        "trash_expires_ms": Value::Null,
                    }),
                    actor: caller.principal.clone(),
                });
                let mut remove_tags = vec!["status:trashed".into()];
                if has_orphan {
                    remove_tags.push(orphan_tag.clone());
                }
                ops.push(CommitOp::RemoveTags {
                    id: onode.id.clone(),
                    tags: remove_tags,
                    actor: caller.principal.clone(),
                });
                ops.push(CommitOp::AddTags {
                    id: onode.id.clone(),
                    tags: vec!["status:active".into()],
                    actor: caller.principal.clone(),
                });
                restored_owned_node_ids.push(onode.id);
            } else if has_orphan {
                ops.push(CommitOp::RemoveTags {
                    id: onode.id.clone(),
                    tags: vec![orphan_tag.clone()],
                    actor: caller.principal.clone(),
                });
                restored_owned_node_ids.push(onode.id);
            }
        }
        let mut restored_tag_node_ids = Vec::new();
        if let Some(ref j) = journal {
            if !j.stashed_tag_refs.is_empty() {
                let mut allowed: BTreeSet<String> =
                    cleanup::class_owned_view_tags(&cls.id, &cls.slug)
                        .into_iter()
                        .collect();
                // Restore `view:instance:<id>` tags only for instances that were NOT permanently
                // cascaded to `closed` (if cascaded, restore class tags only, never dead inst tags).
                for iid in &j.target_instance_ids {
                    let live_inst = self
                        .store
                        .node_get(iid)
                        .map_err(ViewsError::Internal)?
                        .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
                        .and_then(|n| ViewInstanceBody::from_node(&n).ok())
                        .filter(|i| i.lifecycle.is_live());
                    if let Some(inst) = live_inst {
                        if let Some(itag) = cleanup::instance_owned_view_tag(iid) {
                            allowed.insert(itag);
                        }
                        if let Some(ptag) = inst
                            .placement
                            .page_slug
                            .as_deref()
                            .and_then(cleanup::page_slug_owned_view_tag)
                        {
                            allowed.insert(ptag);
                        }
                    }
                }
                restored_tag_node_ids = self.append_restore_external_view_tags_ops(
                    caller,
                    &j.stashed_tag_refs,
                    &allowed,
                    &mut ops,
                )?;
            }
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_CLASS_RESTORED,
            &cls.id,
            json!({
                "class_id": cls.id,
                "restored_owned_count": restored_owned_node_ids.len(),
                "restored_tag_node_count": restored_tag_node_ids.len(),
                "restored_files": planned_restore_files,
            }),
        ));
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_BLOCK_CATALOG_UPDATED,
            &cls.id,
            json!({ "plugin": PLUGIN_NAME, "class_id": cls.id, "action": "restore" }),
        ));

        let pre = [Precondition::NodeVersion {
            id: cls.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        // Restore/reconcile class-level `owns_trigger` cron jobs (staying asleep if no live
        // instance has an active attachment unless `keep_alive_detached == true`).
        let _ = self.reconcile_class_triggers(caller, &cls.id, now_unix_ms());

        let mut restored_files = Vec::new();
        if let (Some(dir), Some(ref j)) = (ui_dir, &journal) {
            if let Some(ref trash_rel) = j.trash_rel_path {
                restored_files = restore_files_from_trash(dir, trash_rel, &j.trashed_files)
                    .map_err(ViewsError::Internal)?;
            }
        }
        if let Some(dir) = ui_dir.filter(|_| mirror_after_commit) {
            write_spec_mirror(dir, &cls.slug, &cls.spec, &cls.spec_sha256)
                .map_err(ViewsError::Invalid)?;
        }

        let saved = self
            .store
            .node_get(&cls.id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("restored view_class '{}' missing", cls.id)))?;
        Ok(ViewClassRestoreResp {
            record: class_record_from_node(&saved)?,
            restored_owned_node_ids,
            restored_tag_node_ids,
            restored_files,
        })
    }

    /// Idempotent startup & maintenance reconciliation (`specs/views.md` §§3.1, 6.4.1, 6.4.2):
    /// 1. Replays any incomplete `view_deletion_journal` (`journal_written`, `store_applied`,
    ///    `fs_applied`) forward to `completed`.
    /// 2. Finalizes `soft_closed` `ViewInstance`s whose `soft_close_expires_ms <= now_ms`.
    /// 3. Purges `trashed` `ViewClass`es, their `trashed` `view_owned` nodes (never `retain`ed or
    ///    `shared_reads` nodes), and expired `.trash/<slug>-<ts>/` directories once
    ///    `trash_expires_ms <= now_ms`.
    /// 4. Optionally reconciles missing/drifted `<ui_dir>/widgets/<slug>.view.json` mirrors back
    ///    to the canonical Store `spec_sha256` when `req.reconcile_mirrors == Some(true)`.
    pub fn recover(
        &self,
        caller: &Caller,
        cfg: &ViewsConfig,
        ui_dir: Option<&Path>,
        req: &ViewRecoverReq,
    ) -> Result<ViewRecoverResp, ViewsError> {
        let privileged = is_privileged_caller(caller);
        if req.now_ms.is_some() && !privileged {
            return Err(ViewsError::Forbidden(
                "permission denied: overriding now_ms in view_recover requires a human/store caller"
                    .into(),
            ));
        }
        let now_ms = req.now_ms.unwrap_or_else(now_unix_ms);
        let mut resp = ViewRecoverResp::default();

        // Batch the initial recovery scans into one StoreRead::Snapshot round-trip on the common
        // clean-store path, falling back to full tag pagination only if a bucket hits the cap.
        let RecoveryCandidates {
            mut journals,
            mut soft_closed,
            mut trashed_classes,
        } = self.load_recovery_candidates(privileged)?;

        // 1. Replay incomplete deletion journals idempotently.
        journals.sort_by(|a, b| a.id.cmp(&b.id));
        for jnode in journals {
            if !privileged {
                continue;
            }
            let mut journal =
                ViewDeletionJournalBody::from_node(&jnode).map_err(ViewsError::Internal)?;
            if journal.phase == DeletionJournalPhase::Completed {
                continue;
            }
            if journal.phase == DeletionJournalPhase::JournalWritten {
                let outcome = self.apply_journal_store_phase(
                    caller,
                    &mut journal,
                    None,
                    jnode.version,
                    None,
                    now_ms,
                )?;
                for nid in outcome.cleaned_tag_node_ids {
                    if !resp.cleaned_tag_node_ids.contains(&nid) {
                        resp.cleaned_tag_node_ids.push(nid);
                    }
                }
                for sid in outcome.pruned_link_instance_ids {
                    if !resp.pruned_link_instance_ids.contains(&sid) {
                        resp.pruned_link_instance_ids.push(sid);
                    }
                }
            }
            if journal.phase == DeletionJournalPhase::StoreApplied {
                if ui_dir.is_none() && !journal.trashed_files.is_empty() {
                    // Defer filesystem cleanup until a configured `ui_dir` is available so we
                    // never mark a journal completed while leaving an orphaned mirror on disk.
                    continue;
                }
                self.apply_journal_fs_phase(caller, ui_dir, &mut journal)?;
            }
            if journal.phase == DeletionJournalPhase::FsApplied {
                self.finalize_journal(caller, &mut journal, now_ms)?;
            }
            let ev_ops = vec![emit_event_op(
                &caller.principal,
                EVENT_VIEW_JOURNAL_RECOVERED,
                &journal.class_id,
                json!({
                    "journal_id": journal.id,
                    "class_id": journal.class_id,
                    "data_policy": journal.data_policy.as_str(),
                }),
            )];
            commit_views_checked(self.store.as_ref(), caller, &[], ev_ops).map_err(map_commit_err)?;
            resp.replayed_journal_ids.push(journal.id);
        }

        if !resp.replayed_journal_ids.is_empty() {
            soft_closed = self
                .load_all_nodes_with_tags(&[NODE_KIND_VIEW_INSTANCE, "status:soft_closed"], &[])?;
            if privileged {
                trashed_classes =
                    self.load_all_nodes_with_tags(&[NODE_KIND_VIEW_CLASS, "status:trashed"], &[])?;
            }
        }

        // 2. Expire `soft_closed` instances past `soft_close_expires_ms`.
        for inode in soft_closed {
            if !privileged && inode.owner != caller.principal {
                continue;
            }
            let mut inst = ViewInstanceBody::from_node(&inode).map_err(ViewsError::Internal)?;
            if inst.soft_close_expires_ms.is_some_and(|exp| exp <= now_ms) {
                let triggers = self.load_owned_trigger_ids(&inst.id)?;
                let dereg_page = inst.placement.page_slug.take();
                inst.placement.page_nav = None;
                inst.link_bindings = None;
                inst.lifecycle = ViewInstanceLifecycle::Closed;
                inst.soft_close_expires_ms = None;
                let keep_tags = self.unremovable_view_tags(caller, &inode);
                let mut ops = vec![typed_put_op(OMITTED_ACTOR, inst.id.clone(), &inst, &keep_tags)?];
                if !inst.class_id.is_empty() {
                    ops.push(del_edge_op(
                        &caller.principal,
                        &inst.id,
                        &inst.class_id,
                        EDGE_KIND_INSTANCE_OF,
                    ));
                }
                let mut reaped = Vec::new();
                let empty_skip = BTreeSet::new();
                let io = self.append_instance_close_cleanup_ops(
                    InstanceCloseCtx {
                        caller,
                        privileged,
                        inst: &inst,
                        page_slug: dereg_page.as_deref(),
                        trigger_ids: &triggers,
                        skip_instance_ids: &empty_skip,
                        skip_overlay_ids: &empty_skip,
                        defer_links_and_tags: false,
                    },
                    &mut reaped,
                    &mut ops,
                )?;
                let sc_jid = Self::soft_close_journal_id(&inst.id);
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
                        "deregistered_page_slug": dereg_page,
                    }),
                ));
                let pre = [Precondition::NodeVersion {
                    id: inode.id.clone(),
                    expected: inode.version,
                }];
                commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
                resp.reaped_trigger_ids.extend(reaped);
                for nid in io.cleaned_tag_node_ids {
                    if !resp.cleaned_tag_node_ids.contains(&nid) {
                        resp.cleaned_tag_node_ids.push(nid);
                    }
                }
                for sid in io.pruned_link_instance_ids {
                    if !resp.pruned_link_instance_ids.contains(&sid) {
                        resp.pruned_link_instance_ids.push(sid);
                    }
                }
                for oid in io.detached_overlay_ids {
                    if !resp.detached_overlay_ids.contains(&oid) {
                        resp.detached_overlay_ids.push(oid);
                    }
                }
                resp.expired_instance_ids.push(inode.id);
            }
        }

        // 3. Purge expired `trashed` ViewClasses, trashed owned records, and `.trash/` dirs.
        if privileged {
            for cnode in trashed_classes {
                let mut cls = ViewClassBody::from_node(&cnode).map_err(ViewsError::Internal)?;
                if cls.trash_expires_ms.is_none_or(|exp| exp > now_ms) {
                    continue;
                }
                let journal = cls
                    .deletion_journal_id
                    .as_deref()
                    .and_then(|jid| self.store.node_get(jid).ok().flatten())
                    .and_then(|n| ViewDeletionJournalBody::from_node(&n).ok());

                let mut ops = Vec::new();
                // Delete strictly `status:trashed` view-owned nodes (`retain`ed active orphans stay
                // queryable via `view_data_orphaned:<class_id>` and `view:class:<class_id>`).
                let mut has_retained_owned = false;
                for onode in self.load_owned_data_nodes(&cls.id)? {
                    if onode.has_tag("status:trashed") {
                        ops.push(del_edge_op(
                            &caller.principal,
                            &onode.id,
                            &cls.id,
                            EDGE_KIND_OWNED_BY_CLASS,
                        ));
                        for (kind, edge_kind) in [
                            (NODE_KIND_VIEW_ANNOTATION, EDGE_KIND_ANNOTATES),
                            (NODE_KIND_VIEW_OVERLAY, EDGE_KIND_PRESENTS),
                        ] {
                            if onode.has_tag(kind) {
                                for edge in self
                                    .store
                                    .edge_list_kind(Some(&onode.id), None, Some(edge_kind))
                                    .map_err(ViewsError::Internal)?
                                {
                                    if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                                        ops.push(del_edge_op(
                                            &caller.principal,
                                            &onode.id,
                                            &dst,
                                            edge_kind,
                                        ));
                                    }
                                }
                            }
                        }
                        if self.append_delete_or_strip_view_node_ops(caller, &onode, &mut ops) {
                            resp.purged_owned_node_ids.push(onode.id);
                        }
                    } else {
                        has_retained_owned = true;
                        // Keep `view_data_orphaned:<cid>` and `view:class:<cid>` so retained
                        // orphans remain queryable via `record_list` / overlay list APIs.
                    }
                }
                for rnode in self.load_revisions(&cls.id)? {
                    ops.push(del_edge_op(
                        &caller.principal,
                        &rnode.id,
                        &cls.id,
                        EDGE_KIND_REVISION_OF,
                    ));
                    self.append_delete_or_strip_view_node_ops(caller, &rnode, &mut ops);
                }
                let mut class_reaped_triggers = BTreeSet::new();
                for tid in self.load_owned_trigger_ids(&cls.id)? {
                    class_reaped_triggers.insert(tid);
                }
                if let Some(ref j) = journal {
                    for tid in &j.target_trigger_ids {
                        if self
                            .store
                            .node_get(tid)
                            .map_err(ViewsError::Internal)?
                            .is_some_and(|n| n.has_tag(NODE_KIND_CRON_TRIGGER))
                        {
                            class_reaped_triggers.insert(tid.clone());
                        }
                    }
                }
                for tid in &class_reaped_triggers {
                    let dst_handle = Handle::Node(tid.clone()).to_string();
                    for edge in self
                        .store
                        .edge_list_kind(None, Some(&dst_handle), Some(EDGE_KIND_OWNS_TRIGGER))
                        .map_err(ViewsError::Internal)?
                    {
                        ops.push(del_edge_op(
                            &caller.principal,
                            &edge.src,
                            tid,
                            EDGE_KIND_OWNS_TRIGGER,
                        ));
                    }
                    if let Some(tn) = self.store.node_get(tid).map_err(ViewsError::Internal)? {
                        if self.append_delete_or_strip_view_node_ops(caller, &tn, &mut ops) {
                            resp.reaped_trigger_ids.push(tid.clone());
                        } else {
                            super::triggers::append_trigger_pause_ops(
                                &caller.principal,
                                &tn,
                                &cls.id,
                                ViewTriggerSleepReason::ClassTrashed,
                                &mut ops,
                            );
                        }
                    }
                }
                // Strip any external cross-app `view:<slug>` / `view:slug:<slug>` /
                // `view:class:<id>` / cascaded `view:instance:<id>` tags permanently on TTL expiry,
                // clear `stashed_tag_refs` from the completed audit journal, and unlink edges.
                let mut ext_tags = cleanup::class_owned_view_tags(&cls.id, &cls.slug);
                if let Some(ref j) = journal {
                    if j.instance_policy == InstanceDeletionPolicy::CascadeRemove {
                        for iid in &j.target_instance_ids {
                            if let Some(itag) = cleanup::instance_owned_view_tag(iid) {
                                ext_tags.push(itag);
                            }
                        }
                    }
                    for ps in &j.target_page_slugs {
                        if let Some(ptag) = cleanup::page_slug_owned_view_tag(ps) {
                            ext_tags.push(ptag);
                        }
                    }
                }
                for att in self.append_strip_external_view_tags_ops(
                    caller,
                    &ext_tags,
                    &class_reaped_triggers,
                    &mut ops,
                )? {
                    if !resp.cleaned_tag_node_ids.contains(&att.node_id) {
                        resp.cleaned_tag_node_ids.push(att.node_id);
                    }
                }
                if let Some(ref j) = journal {
                    if !j.stashed_tag_refs.is_empty() {
                        if let Some(jn) = self
                            .store
                            .node_get(&j.id)
                            .map_err(ViewsError::Internal)?
                        {
                            let mut cleared_j = j.clone();
                            cleared_j.stashed_tag_refs.clear();
                            let jkeep = self.unremovable_view_tags(caller, &jn);
                            ops.push(typed_put_op(OMITTED_ACTOR, cleared_j.id.clone(), &cleared_j, &jkeep)?);
                        }
                    }
                }
                self.append_deleted_class_edge_cleanup_ops(
                    &caller.principal,
                    &cls.id,
                    has_retained_owned,
                    &mut ops,
                )?;
                cls.lifecycle = ViewClassLifecycle::Deleted;
                cls.trash_expires_ms = None;
                cls.disk_mirror_path = None;
                let keep_tags = self.unremovable_view_tags(caller, &cnode);
                ops.push(typed_put_op(OMITTED_ACTOR, cls.id.clone(), &cls, &keep_tags)?);
                ops.push(emit_event_op(
                    &caller.principal,
                    EVENT_VIEW_CLASS_DELETED,
                    &cls.id,
                    json!({
                        "class_id": cls.id,
                        "slug": cls.slug,
                        "lifecycle": "deleted",
                        "data_policy": journal.as_ref().map_or("trash_then_purge", |j| j.data_policy.as_str()),
                        "instance_policy": journal.as_ref().map_or("block_if_active", |j| j.instance_policy.as_str()),
                    }),
                ));
                let pre = [Precondition::NodeVersion {
                    id: cnode.id.clone(),
                    expected: cnode.version,
                }];
                commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

                if let (Some(dir), Some(trash_rel)) =
                    (ui_dir, journal.and_then(|j| j.trash_rel_path))
                {
                    if purge_trash_dir(dir, &trash_rel).map_err(ViewsError::Internal)? {
                        resp.purged_trash_dirs.push(trash_rel);
                    }
                }
                resp.purged_class_ids.push(cls.id);
            }
        }

        // 4. Optionally reconcile missing/drifted `.view.json` mirrors to canonical Store specs.
        if req.reconcile_mirrors.unwrap_or(false) && cfg.mirror_user_specs {
            if let Some(dir) = ui_dir {
                let mut class_nodes = self.load_all_nodes_with_tags(
                    &[NODE_KIND_VIEW_CLASS],
                    &["status:trashed", "status:deleted"],
                )?;
                class_nodes.sort_by(|a, b| a.id.cmp(&b.id));
                for cnode in class_nodes {
                    if !privileged && cnode.owner != caller.principal {
                        continue;
                    }
                    let cls = ViewClassBody::from_node(&cnode).map_err(ViewsError::Internal)?;
                    if !should_mirror_class(cfg, &cls) {
                        continue;
                    }
                    let st = check_spec_mirror(dir, &cls.slug, &cls.spec_sha256)
                        .map_err(ViewsError::Invalid)?;
                    if st != MirrorSyncState::InSync {
                        write_spec_mirror(dir, &cls.slug, &cls.spec, &cls.spec_sha256)
                            .map_err(ViewsError::Invalid)?;
                        resp.reconciled_mirror_slugs.push(cls.slug);
                    }
                }
            }
        }

        // 5. Reconcile view-managed `owns_trigger` cron jobs (auto-sleeping idle triggers whose
        //    open/subscribed leases expired and reaping orphaned view-managed triggers whose
        //    owning class/instance was closed or deleted).
        let trig_report =
            self.reconcile_all_managed_triggers(caller, privileged, now_ms)?;
        resp.slept_trigger_ids.extend(trig_report.slept);
        resp.woke_trigger_ids.extend(trig_report.woke);
        for tid in trig_report.reaped {
            if !resp.reaped_trigger_ids.contains(&tid) {
                resp.reaped_trigger_ids.push(tid);
            }
        }

        // 6. Migrate legacy persisted `view_instance` placement fields and `view:workspace:*` tags
        //    to canonical `workbench_id`/`workbench_scope` and `view:workbench:*` before sweeping.
        self.migrate_legacy_view_instances(caller, privileged, &mut resp)?;

        // 7. Sweep pre-existing orphaned `view:*` tags, closed/deleted index tags, and dangling
        //    cross-instance `link_bindings` / `follows_selection` edges idempotently.
        if privileged {
            self.sweep_orphaned_view_references(caller, ui_dir, &mut resp)?;
        }

        Ok(resp)
    }

    fn load_recovery_candidates(&self, privileged: bool) -> Result<RecoveryCandidates, ViewsError> {
        let mk_read = |tags: &[&str], exclude: &[&str]| StoreRead::Nodes {
            owner: None,
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            any_tags: Vec::new(),
            exclude_tags: exclude.iter().map(|t| (*t).to_string()).collect(),
            order_by: None,
            limit: Some(MAX_QUERY_LIMIT),
        };
        let mut reads = Vec::with_capacity(3);
        if privileged {
            reads.push(mk_read(&[NODE_KIND_VIEW_DELETION_JOURNAL], &["status:completed"]));
        }
        reads.push(mk_read(&[NODE_KIND_VIEW_INSTANCE, "status:soft_closed"], &[]));
        if privileged {
            reads.push(mk_read(&[NODE_KIND_VIEW_CLASS, "status:trashed"], &[]));
        }
        let mut results = self
            .store
            .read_snapshot(reads)
            .map_err(ViewsError::Internal)?
            .results
            .into_iter();
        let mut take_bucket = |tags: &[&str], exclude: &[&str]| -> Result<Vec<Node>, ViewsError> {
            match results.next() {
                Some(StoreReadResult::Nodes(nodes)) if nodes.len() < MAX_QUERY_LIMIT => Ok(nodes),
                Some(StoreReadResult::Nodes(_)) => self.load_all_nodes_with_tags(tags, exclude),
                _ => Err(ViewsError::Internal(
                    "unexpected snapshot result while loading views recovery candidates".into(),
                )),
            }
        };
        let journals = if privileged {
            take_bucket(&[NODE_KIND_VIEW_DELETION_JOURNAL], &["status:completed"])?
        } else {
            Vec::new()
        };
        let soft_closed = take_bucket(&[NODE_KIND_VIEW_INSTANCE, "status:soft_closed"], &[])?;
        let trashed_classes = if privileged {
            take_bucket(&[NODE_KIND_VIEW_CLASS, "status:trashed"], &[])?
        } else {
            Vec::new()
        };
        Ok(RecoveryCandidates {
            journals,
            soft_closed,
            trashed_classes,
        })
    }
}

struct RecoveryCandidates {
    journals: Vec<Node>,
    soft_closed: Vec<Node>,
    trashed_classes: Vec<Node>,
}

#[derive(Default)]
struct StorePhaseOutcome {
    target_lifecycle: ViewClassLifecycle,
    detached_ids: Vec<String>,
    cascaded_ids: Vec<String>,
    orphaned_ids: Vec<String>,
    trashed_ids: Vec<String>,
    purged_ids: Vec<String>,
    reaped_trigger_ids: Vec<String>,
    cleaned_tag_node_ids: Vec<String>,
    pruned_link_instance_ids: Vec<String>,
}

fn resolve_trash_ttl(override_ttl: Option<i64>, default_ttl: i64) -> Result<i64, ViewsError> {
    let ttl = override_ttl.unwrap_or(default_ttl);
    if !(MIN_TRASH_TTL_MS..=MAX_TRASH_TTL_MS).contains(&ttl) {
        return Err(ViewsError::Invalid(format!(
            "out_of_range: trash_ttl_ms {ttl} must be in {MIN_TRASH_TTL_MS}..={MAX_TRASH_TTL_MS}"
        )));
    }
    Ok(ttl)
}

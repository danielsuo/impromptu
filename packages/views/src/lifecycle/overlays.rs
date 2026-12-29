//! View-owned Store overlays (`specs/views.md` 4.2.2 Path D & 4.3.1, M3):
//! - `view_annotation` (`owned_by_class` -> `view_class` + `annotates` -> target node),
//! - `view_saved_filter` (`owned_by_class` -> `view_class`, optional `instance_id` scoping),
//! - `view_rollup` (`owned_by_class` -> `view_class`, zero-token server-side materialization from
//!   bounded `RollupSourceQuery` with `source_query`, `grain`, `as_of_seq`, and `as_of_ms`).
//!
//! All three overlays reject Ring 3b / tainted classes fail-closed with `E_TAINT_BLOCKED`, share
//! the per-class `MAX_OWNED_COLLECTION_ROWS` (`<= 5,000`) safety ceiling, enforce caller ownership,
//! and never mutate or delete upstream `shared_reads` domain nodes.

use super::instances::ensure_instance_caller_access;
use super::*;
use serde_json::Map;

fn annotation_item_from_node(node: &Node) -> Result<ViewAnnotationItem, ViewsError> {
    let annotation = ViewAnnotationBody::from_node(node).map_err(ViewsError::Internal)?;
    Ok(ViewAnnotationItem {
        node_version: node.version,
        owner: node.owner.clone(),
        annotation,
    })
}

fn saved_filter_item_from_node(node: &Node) -> Result<ViewSavedFilterItem, ViewsError> {
    let saved_filter = ViewSavedFilterBody::from_node(node).map_err(ViewsError::Internal)?;
    Ok(ViewSavedFilterItem {
        node_version: node.version,
        owner: node.owner.clone(),
        saved_filter,
    })
}

fn rollup_item_from_node(node: &Node) -> Result<ViewRollupItem, ViewsError> {
    let rollup = ViewRollupBody::from_node(node).map_err(ViewsError::Internal)?;
    Ok(ViewRollupItem {
        node_version: node.version,
        owner: node.owner.clone(),
        rollup,
    })
}

fn clean_optional_text(raw: Option<&str>, max_len: usize, label: &str) -> Result<Option<String>, ViewsError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > max_len || trimmed.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')) {
        return Err(ViewsError::Invalid(format!(
            "invalid_field: {label} exceeds {max_len} bytes or contains control characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

fn ensure_owned_node_caller_access(
    caller: &Caller,
    node: &Node,
    kind_label: &str,
) -> Result<(), ViewsError> {
    if is_privileged_caller(caller) || node.owner == caller.principal {
        return Ok(());
    }
    Err(ViewsError::Forbidden(format!(
        "permission denied: caller '{}' cannot mutate {kind_label} '{}' owned by '{}'",
        caller.principal, node.id, node.owner
    )))
}

fn lookup_node_field<'a>(node: &'a Node, path: &str) -> Option<Value> {
    match path {
        "id" => return Some(Value::String(node.id.clone())),
        "owner" => return Some(Value::String(node.owner.clone())),
        "version" => return Some(Value::from(node.version)),
        "updated_at" => return Some(Value::from(node.updated_at)),
        "tags" => {
            return Some(Value::Array(
                node.tags.iter().cloned().map(Value::String).collect(),
            ))
        }
        _ => {}
    }
    let rel = path.strip_prefix("body.").unwrap_or(path);
    let mut cur: &'a Value = &node.body;
    for seg in rel.split('.') {
        cur = cur.get(seg)?;
    }
    Some(cur.clone())
}

fn value_as_f64(val: &Value) -> Option<f64> {
    val.as_f64().filter(|n| n.is_finite())
}

fn finite_json_number(n: f64) -> Value {
    if !n.is_finite() {
        return Value::from(0);
    }
    if n.fract() == 0.0 && n >= (i64::MIN as f64) && n <= (i64::MAX as f64) {
        return Value::from(n as i64);
    }
    serde_json::Number::from_f64(n)
        .map(Value::Number)
        .unwrap_or_else(|| Value::from(0))
}

fn group_key_for_node(node: &Node, group_by: &str, bucket_ms: Option<u64>) -> (String, Value) {
    let raw = lookup_node_field(node, group_by);
    if let Some(bms) = bucket_ms {
        let bms_i = i64::try_from(bms).unwrap_or(i64::MAX).max(1);
        if let Some(ts) = raw.as_ref().and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
        }) {
            let bucket = ts.div_euclid(bms_i).saturating_mul(bms_i);
            return (format!("{bucket:020}"), Value::from(bucket));
        }
    }
    match raw {
        Some(Value::String(s)) => (format!("s:{s}"), Value::String(s)),
        Some(Value::Bool(b)) => (format!("b:{b}"), Value::Bool(b)),
        Some(Value::Number(n)) => (format!("n:{n}"), Value::Number(n)),
        _ => ("z:__null__".into(), Value::String("(none)".into())),
    }
}

fn compute_rollup_metric(nodes: &[&Node], metric: &RollupMetricSpec) -> Value {
    match metric.agg {
        RollupAgg::Count => match metric.path.as_deref() {
            None => Value::from(nodes.len() as u64),
            Some(path) => {
                let n = nodes
                    .iter()
                    .filter(|node| {
                        lookup_node_field(node, path).is_some_and(|v| match &metric.match_value {
                            Some(target) => &v == target,
                            None => !v.is_null(),
                        })
                    })
                    .count();
                Value::from(n as u64)
            }
        },
        RollupAgg::Sum => {
            let path = metric.path.as_deref().unwrap_or("");
            let sum: f64 = nodes
                .iter()
                .filter_map(|n| lookup_node_field(n, path).and_then(|v| value_as_f64(&v)))
                .sum();
            finite_json_number(sum)
        }
        RollupAgg::Avg => {
            let path = metric.path.as_deref().unwrap_or("");
            let mut sum = 0.0f64;
            let mut count = 0usize;
            for n in nodes {
                if let Some(v) = lookup_node_field(n, path).and_then(|v| value_as_f64(&v)) {
                    sum += v;
                    count += 1;
                }
            }
            if count == 0 {
                Value::from(0)
            } else {
                finite_json_number(sum / (count as f64))
            }
        }
        RollupAgg::Min => {
            let path = metric.path.as_deref().unwrap_or("");
            nodes
                .iter()
                .filter_map(|n| lookup_node_field(n, path).and_then(|v| value_as_f64(&v)))
                .reduce(f64::min)
                .map(finite_json_number)
                .unwrap_or_else(|| Value::from(0))
        }
        RollupAgg::Max => {
            let path = metric.path.as_deref().unwrap_or("");
            nodes
                .iter()
                .filter_map(|n| lookup_node_field(n, path).and_then(|v| value_as_f64(&v)))
                .reduce(f64::max)
                .map(finite_json_number)
                .unwrap_or_else(|| Value::from(0))
        }
        RollupAgg::Pct => {
            if nodes.is_empty() {
                return Value::from(0);
            }
            let path = metric.path.as_deref().unwrap_or("");
            let Some(ref target) = metric.match_value else {
                return Value::from(0);
            };
            let matched = nodes
                .iter()
                .filter(|n| lookup_node_field(n, path).as_ref() == Some(target))
                .count();
            let pct = ((matched as f64) * 10000.0 / (nodes.len() as f64)).round() / 100.0;
            finite_json_number(pct)
        }
    }
}

fn materialize_rollup_rows(nodes: &[Node], query: &RollupSourceQuery) -> Vec<Map<String, Value>> {
    let build_row = |group_val: Option<(&str, Value)>, bucket: &[&Node]| -> Map<String, Value> {
        let mut row = Map::new();
        if let Some((key, val)) = group_val {
            let col = key.rsplit('.').next().unwrap_or("group");
            row.insert(col.to_string(), val);
        }
        if query.metrics.is_empty() {
            row.insert("count".into(), Value::from(bucket.len() as u64));
        } else {
            for m in &query.metrics {
                row.insert(m.id.clone(), compute_rollup_metric(bucket, m));
            }
        }
        row
    };

    if let Some(ref gb) = query.group_by {
        let mut grouped: BTreeMap<String, (Value, Vec<&Node>)> = BTreeMap::new();
        for node in nodes {
            let (sort_key, group_val) = group_key_for_node(node, gb, query.bucket_ms);
            grouped
                .entry(sort_key)
                .or_insert_with(|| (group_val, Vec::new()))
                .1
                .push(node);
        }
        grouped
            .into_values()
            .take(MAX_ROLLUP_ROWS)
            .map(|(val, bucket)| build_row(Some((gb.as_str(), val)), &bucket))
            .collect()
    } else {
        let refs: Vec<&Node> = nodes.iter().collect();
        vec![build_row(None, &refs)]
    }
}

impl ViewsEngine {
    pub(super) fn load_writable_class(
        &self,
        class_id: &str,
        action: &str,
    ) -> Result<(Node, ViewClassBody), ViewsError> {
        if let Some(proj) = self.projected_catalog().find_class(class_id) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_VIEW_CLASS_BUILTIN}: compiled {} view_class '{}' cannot {action}",
                proj.class.origin.as_str(),
                proj.class.id
            )));
        }
        let cls_node = self
            .resolve_class_node(class_id)?
            .ok_or_else(|| ViewsError::NotFound(format!("view_class '{class_id}' not found")))?;
        let cls = ViewClassBody::from_node(&cls_node).map_err(ViewsError::Internal)?;
        if cls.tainted || cls.ring == ViewTrustRing::Ring3b {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_TAINT_BLOCKED}: tainted / Ring 3b view_class '{}' cannot {action}",
                cls.id
            )));
        }
        if !matches!(
            cls.lifecycle,
            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
        ) {
            return Err(ViewsError::Conflict(format!(
                "view_class '{}' is '{}' and cannot {action}",
                cls.id,
                cls.lifecycle.as_str()
            )));
        }
        Ok((cls_node, cls))
    }

    pub(super) fn verify_scoped_instance(
        &self,
        caller: &Caller,
        class_id: &str,
        instance_id: Option<&str>,
    ) -> Result<Option<String>, ViewsError> {
        let Some(raw) = instance_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let inode = self
            .store
            .node_get(raw)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
            .ok_or_else(|| ViewsError::NotFound(format!("view_instance '{raw}' not found")))?;
        let inst = ViewInstanceBody::from_node(&inode).map_err(ViewsError::Internal)?;
        if inst.class_id != class_id {
            return Err(ViewsError::Invalid(format!(
                "view_instance '{raw}' belongs to class '{}', not '{class_id}'",
                inst.class_id
            )));
        }
        ensure_instance_caller_access(caller, &inode, &inst)?;
        Ok(Some(inst.id))
    }

    pub(super) fn verify_existing_instance_access(
        &self,
        caller: &Caller,
        instance_id: Option<&str>,
    ) -> Result<(), ViewsError> {
        let Some(iid) = instance_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        if let Some(inode) = self
            .store
            .node_get(iid)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
        {
            let inst = ViewInstanceBody::from_node(&inode).map_err(ViewsError::Internal)?;
            ensure_instance_caller_access(caller, &inode, &inst)?;
        }
        Ok(())
    }

    fn enforce_class_owned_node_cap(&self, class_id: &str) -> Result<(), ViewsError> {
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{class_id}");
        let mut total = 0usize;
        for kind in VIEWS_OWNED_DATA_NODE_KINDS {
            total = total.saturating_add(
                self.load_all_nodes_with_tags(&[&class_tag, kind], &[])?.len(),
            );
            if total >= MAX_OWNED_COLLECTION_ROWS {
                return Err(ViewsError::Invalid(format!(
                    "{ERR_ROW_CAP_EXCEEDED}: view_class '{class_id}' reached the {MAX_OWNED_COLLECTION_ROWS}-row view-owned Store ceiling"
                )));
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // `view_annotation` (`owned_by_class` + `annotates` -> target node)
    // -----------------------------------------------------------------------

    pub fn annotation_list(
        &self,
        req: &ViewAnnotationListReq,
    ) -> Result<ViewAnnotationListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let resolved_cid = self
            .resolve_class_node(&req.class_id)?
            .map(|n| n.id)
            .unwrap_or_else(|| req.class_id.trim().to_string());
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{resolved_cid}");
        let rows = self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_ANNOTATION], &[])?;
        let include_orphaned = req.include_orphaned.unwrap_or(true);
        let orphan_tag = format!("{TAG_PREFIX_VIEW_ORPHANED}{resolved_cid}");
        let inst_filter = req.instance_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let target_filter = req.target_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let starred_only = req.starred_only.unwrap_or(false);

        let mut total = 0usize;
        let mut out = Vec::new();
        for node in &rows {
            let item = annotation_item_from_node(node)?;
            if item.annotation.lifecycle != ViewRecordLifecycle::Active {
                continue;
            }
            if !include_orphaned && node.has_tag(&orphan_tag) {
                continue;
            }
            total += 1;
            if let Some(iid) = inst_filter {
                if let Some(ref own_iid) = item.annotation.instance_id {
                    if own_iid != iid {
                        continue;
                    }
                }
            }
            if let Some(tid) = target_filter {
                if item.annotation.target_id != tid {
                    continue;
                }
            }
            if starred_only && item.annotation.starred != Some(true) {
                continue;
            }
            out.push(item);
        }
        out.sort_by(|a, b| {
            b.annotation
                .updated_at_ms
                .cmp(&a.annotation.updated_at_ms)
                .then_with(|| a.annotation.id.cmp(&b.annotation.id))
        });
        let truncated = out.len() > limit;
        if truncated {
            out.truncate(limit);
        }
        Ok(ViewAnnotationListResp {
            annotations: out,
            total_class_annotations: total,
            truncated,
        })
    }

    pub fn annotation_save(
        &self,
        caller: &Caller,
        req: &ViewAnnotationSaveReq,
    ) -> Result<ViewAnnotationSaveResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.class_id, "save view_annotation")?;
        if cls
            .data_ownership
            .owned_data
            .as_ref()
            .and_then(|od| od.annotations_enabled)
            != Some(true)
        {
            return Err(ViewsError::Invalid(format!(
                "annotations_disabled: view_class '{}' must declare owned_data.annotations_enabled = true",
                cls.id
            )));
        }
        let scoped_iid = self.verify_scoped_instance(caller, &cls.id, req.instance_id.as_deref())?;
        let target_id = req.target_id.trim();
        if target_id.is_empty()
            || target_id.len() > 128
            || is_proto_segment(target_id)
            || target_id.chars().any(char::is_control)
        {
            return Err(ViewsError::Invalid(format!(
                "invalid_identifier: target_id '{}' is invalid",
                req.target_id
            )));
        }
        if self
            .store
            .node_get(target_id)
            .map_err(ViewsError::Internal)?
            .is_none()
        {
            return Err(ViewsError::NotFound(format!(
                "annotation target node '{target_id}' not found"
            )));
        }
        let note = clean_optional_text(req.note.as_deref(), 4_096, "note")?;
        let labels = match req.labels.as_ref() {
            Some(list) => {
                if list.len() > 16 {
                    return Err(ViewsError::Invalid(
                        "limit_out_of_range: annotation labels cannot exceed 16 entries".into(),
                    ));
                }
                let mut dedup = Vec::new();
                for raw in list {
                    let lbl = raw.trim();
                    if lbl.is_empty() {
                        continue;
                    }
                    if !is_valid_ident(lbl) {
                        return Err(ViewsError::Invalid(format!(
                            "invalid_identifier: annotation label '{lbl}' is invalid"
                        )));
                    }
                    if !dedup.iter().any(|x: &String| x == lbl) {
                        dedup.push(lbl.to_string());
                    }
                }
                (!dedup.is_empty()).then_some(dedup)
            }
            None => None,
        };

        let _write_guard = lock_or_recover(&self.record_write_lock);
        let now_ms = now_unix_ms();
        let (ann_id, existing_node, prev_body) = match req.annotation_id.as_deref() {
            Some(aid) => {
                if !is_valid_ident(aid) || !aid.starts_with("vann_") {
                    return Err(ViewsError::Invalid(format!(
                        "invalid_identifier: annotation_id '{aid}' must match 'vann_<id>'"
                    )));
                }
                let cur = self.store.node_get(aid).map_err(ViewsError::Internal)?;
                let prev = match cur.as_ref() {
                    Some(cn) => {
                        if !cn.has_tag(NODE_KIND_VIEW_ANNOTATION) {
                            return Err(ViewsError::Forbidden(format!(
                                "{ERR_SHARED_DATA_PROTECTED}: node '{aid}' is not a view_annotation"
                            )));
                        }
                        ensure_owned_node_caller_access(caller, cn, NODE_KIND_VIEW_ANNOTATION)?;
                        let p = ViewAnnotationBody::from_node(cn).map_err(ViewsError::Internal)?;
                        if p.class_id != cls.id {
                            return Err(ViewsError::Invalid(format!(
                                "view_annotation '{aid}' belongs to '{}', not '{}'",
                                p.class_id, cls.id
                            )));
                        }
                        self.verify_existing_instance_access(caller, p.instance_id.as_deref())?;
                        Some(p)
                    }
                    None => None,
                };
                (aid.to_string(), cur, prev)
            }
            None => (fresh_id("vann_", now_ms), None, None),
        };

        let created = existing_node.is_none();
        if created {
            self.enforce_class_owned_node_cap(&cls.id)?;
        }
        let body = ViewAnnotationBody {
            id: ann_id.clone(),
            class_id: cls.id.clone(),
            instance_id: scoped_iid.or_else(|| prev_body.as_ref().and_then(|p| p.instance_id.clone())),
            target_id: target_id.to_string(),
            note: if req.note.is_some() {
                note
            } else {
                prev_body.as_ref().and_then(|p| p.note.clone())
            },
            starred: req.starred.or_else(|| prev_body.as_ref().and_then(|p| p.starred)),
            labels: if req.labels.is_some() {
                labels
            } else {
                prev_body.as_ref().and_then(|p| p.labels.clone())
            },
            lifecycle: ViewRecordLifecycle::Active,
            trash_expires_ms: None,
            created_at_ms: prev_body.as_ref().map_or(now_ms, |p| p.created_at_ms),
            updated_at_ms: now_ms,
        };
        if body.note.is_none() && body.starred != Some(true) && body.labels.is_none() && created {
            return Err(ViewsError::Invalid(
                "empty_field: view_annotation requires at least one of note, starred=true, or labels"
                    .into(),
            ));
        }

        let pre = [Precondition::NodeVersion {
            id: ann_id.clone(),
            expected: req
                .expected_version
                .or_else(|| existing_node.as_ref().map(|n| n.version))
                .unwrap_or(0),
        }];
        let mut ops = vec![typed_put_op(OMITTED_ACTOR, ann_id.clone(), &body, &[])?];
        if created {
            ops.push(put_edge_op(
                &caller.principal,
                &ann_id,
                &cls.id,
                EDGE_KIND_OWNED_BY_CLASS,
            ));
            ops.push(put_edge_op(
                &caller.principal,
                &ann_id,
                target_id,
                EDGE_KIND_ANNOTATES,
            ));
        } else if let Some(ref prev) = prev_body {
            if prev.target_id != target_id {
                ops.push(del_edge_op(
                    &caller.principal,
                    &ann_id,
                    &prev.target_id,
                    EDGE_KIND_ANNOTATES,
                ));
                ops.push(put_edge_op(
                    &caller.principal,
                    &ann_id,
                    target_id,
                    EDGE_KIND_ANNOTATES,
                ));
            }
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_ANNOTATION_SAVED,
            &ann_id,
            json!({
                "annotation_id": ann_id,
                "class_id": cls.id,
                "instance_id": body.instance_id,
                "target_id": body.target_id,
                "created": created,
            }),
        ));
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&ann_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("saved annotation '{ann_id}' missing")))?;
        Ok(ViewAnnotationSaveResp {
            item: annotation_item_from_node(&saved)?,
            created,
        })
    }

    pub fn annotation_delete(
        &self,
        caller: &Caller,
        req: &ViewAnnotationDeleteReq,
    ) -> Result<ViewAnnotationDeleteResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.class_id, "delete view_annotation")?;
        let node = self
            .store
            .node_get(&req.annotation_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_annotation '{}' not found", req.annotation_id))
            })?;
        if !is_view_owned_data_node(&node, &cls.id) || !node.has_tag(NODE_KIND_VIEW_ANNOTATION) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_SHARED_DATA_PROTECTED}: node '{}' is not a view_annotation owned by '{}'",
                req.annotation_id, cls.id
            )));
        }
        ensure_owned_node_caller_access(caller, &node, NODE_KIND_VIEW_ANNOTATION)?;
        self.verify_existing_instance_access(
            caller,
            node.body.get("instance_id").and_then(Value::as_str),
        )?;
        let pre = [Precondition::NodeVersion {
            id: node.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let mut ops = vec![del_edge_op(
            &caller.principal,
            &node.id,
            &cls.id,
            EDGE_KIND_OWNED_BY_CLASS,
        )];
        for edge in self
            .store
            .edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_ANNOTATES))
            .map_err(ViewsError::Internal)?
        {
            if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                ops.push(del_edge_op(
                    &caller.principal,
                    &node.id,
                    &dst,
                    EDGE_KIND_ANNOTATES,
                ));
            }
        }
        ops.push(CommitOp::DeleteNode {
            id: node.id.clone(),
            actor: caller.principal.clone(),
        });
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_ANNOTATION_DELETED,
            &node.id,
            json!({ "annotation_id": node.id, "class_id": cls.id }),
        ));
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
        Ok(ViewAnnotationDeleteResp {
            annotation_id: node.id,
            deleted: true,
        })
    }

    // -----------------------------------------------------------------------
    // `view_saved_filter` (`owned_by_class` -> `view_class`)
    // -----------------------------------------------------------------------

    pub fn saved_filter_list(
        &self,
        req: &ViewSavedFilterListReq,
    ) -> Result<ViewSavedFilterListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let resolved_cid = self
            .resolve_class_node(&req.class_id)?
            .map(|n| n.id)
            .unwrap_or_else(|| req.class_id.trim().to_string());
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{resolved_cid}");
        let rows = self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_SAVED_FILTER], &[])?;
        let include_orphaned = req.include_orphaned.unwrap_or(true);
        let orphan_tag = format!("{TAG_PREFIX_VIEW_ORPHANED}{resolved_cid}");
        let inst_filter = req.instance_id.as_deref().map(str::trim).filter(|s| !s.is_empty());

        let mut total = 0usize;
        let mut out = Vec::new();
        for node in &rows {
            let item = saved_filter_item_from_node(node)?;
            if item.saved_filter.lifecycle != ViewRecordLifecycle::Active {
                continue;
            }
            if !include_orphaned && node.has_tag(&orphan_tag) {
                continue;
            }
            total += 1;
            if let Some(iid) = inst_filter {
                if let Some(ref own_iid) = item.saved_filter.instance_id {
                    if own_iid != iid {
                        continue;
                    }
                }
            }
            out.push(item);
        }
        out.sort_by(|a, b| {
            b.saved_filter
                .pinned
                .unwrap_or(false)
                .cmp(&a.saved_filter.pinned.unwrap_or(false))
                .then_with(|| a.saved_filter.name.cmp(&b.saved_filter.name))
                .then_with(|| a.saved_filter.id.cmp(&b.saved_filter.id))
        });
        let truncated = out.len() > limit;
        if truncated {
            out.truncate(limit);
        }
        Ok(ViewSavedFilterListResp {
            saved_filters: out,
            total_class_saved_filters: total,
            truncated,
        })
    }

    pub fn saved_filter_save(
        &self,
        caller: &Caller,
        req: &ViewSavedFilterSaveReq,
    ) -> Result<ViewSavedFilterSaveResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.class_id, "save view_saved_filter")?;
        if cls
            .data_ownership
            .owned_data
            .as_ref()
            .and_then(|od| od.saved_filters_enabled)
            != Some(true)
        {
            return Err(ViewsError::Invalid(format!(
                "saved_filters_disabled: view_class '{}' must declare owned_data.saved_filters_enabled = true",
                cls.id
            )));
        }
        let scoped_iid = self.verify_scoped_instance(caller, &cls.id, req.instance_id.as_deref())?;
        let name = clean_optional_text(Some(&req.name), 96, "name")?
            .ok_or_else(|| ViewsError::Invalid("empty_field: name must be non-empty".into()))?;
        validate_safe_json_map(&req.filters, "$.filters").map_err(ViewsError::Invalid)?;
        let resolved_params = match req.param_values.as_ref() {
            Some(pv) if !pv.is_empty() => {
                validate_safe_json_map(pv, "$.param_values").map_err(ViewsError::Invalid)?;
                for (k, v) in pv {
                    let Some(def) = cls.params_schema.get(k) else {
                        return Err(ViewsError::Invalid(format!(
                            "unknown_param: saved_filter param '{k}' is not in view_class '{}' params_schema",
                            cls.id
                        )));
                    };
                    if !crate::validate::param_value_matches(def.param_type, v) {
                        return Err(ViewsError::Invalid(format!(
                            "type_mismatch: saved_filter param '{k}' must match type '{}'",
                            def.param_type.as_str()
                        )));
                    }
                    if let Some(ref allowed) = def.enum_values {
                        if !allowed.contains(v) {
                            return Err(ViewsError::Invalid(format!(
                                "enum_mismatch: saved_filter param '{k}' value {v} not in {allowed:?}"
                            )));
                        }
                    }
                }
                Some(pv.clone())
            }
            _ => None,
        };

        let _write_guard = lock_or_recover(&self.record_write_lock);
        let now_ms = now_unix_ms();
        let (fid, existing_node, prev_body) = match req.filter_id.as_deref() {
            Some(raw) => {
                if !is_valid_ident(raw) || !raw.starts_with("vsf_") {
                    return Err(ViewsError::Invalid(format!(
                        "invalid_identifier: filter_id '{raw}' must match 'vsf_<id>'"
                    )));
                }
                let cur = self.store.node_get(raw).map_err(ViewsError::Internal)?;
                let prev = match cur.as_ref() {
                    Some(cn) => {
                        if !cn.has_tag(NODE_KIND_VIEW_SAVED_FILTER) {
                            return Err(ViewsError::Forbidden(format!(
                                "{ERR_SHARED_DATA_PROTECTED}: node '{raw}' is not a view_saved_filter"
                            )));
                        }
                        ensure_owned_node_caller_access(caller, cn, NODE_KIND_VIEW_SAVED_FILTER)?;
                        let p = ViewSavedFilterBody::from_node(cn).map_err(ViewsError::Internal)?;
                        if p.class_id != cls.id {
                            return Err(ViewsError::Invalid(format!(
                                "view_saved_filter '{raw}' belongs to '{}', not '{}'",
                                p.class_id, cls.id
                            )));
                        }
                        self.verify_existing_instance_access(caller, p.instance_id.as_deref())?;
                        Some(p)
                    }
                    None => None,
                };
                (raw.to_string(), cur, prev)
            }
            None => (fresh_id("vsf_", now_ms), None, None),
        };

        let created = existing_node.is_none();
        if created {
            self.enforce_class_owned_node_cap(&cls.id)?;
        }
        let body = ViewSavedFilterBody {
            id: fid.clone(),
            class_id: cls.id.clone(),
            instance_id: scoped_iid.or_else(|| prev_body.as_ref().and_then(|p| p.instance_id.clone())),
            name,
            filters: req.filters.clone(),
            param_values: if req.param_values.is_some() {
                resolved_params
            } else {
                prev_body.as_ref().and_then(|p| p.param_values.clone())
            },
            pinned: req.pinned.or_else(|| prev_body.as_ref().and_then(|p| p.pinned)),
            lifecycle: ViewRecordLifecycle::Active,
            trash_expires_ms: None,
            created_at_ms: prev_body.as_ref().map_or(now_ms, |p| p.created_at_ms),
            updated_at_ms: now_ms,
        };

        let pre = [Precondition::NodeVersion {
            id: fid.clone(),
            expected: req
                .expected_version
                .or_else(|| existing_node.as_ref().map(|n| n.version))
                .unwrap_or(0),
        }];
        let mut ops = vec![typed_put_op(OMITTED_ACTOR, fid.clone(), &body, &[])?];
        if created {
            ops.push(put_edge_op(
                &caller.principal,
                &fid,
                &cls.id,
                EDGE_KIND_OWNED_BY_CLASS,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_SAVED_FILTER_SAVED,
            &fid,
            json!({
                "filter_id": fid,
                "class_id": cls.id,
                "instance_id": body.instance_id,
                "name": body.name,
                "created": created,
            }),
        ));
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&fid)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("saved filter '{fid}' missing")))?;
        Ok(ViewSavedFilterSaveResp {
            item: saved_filter_item_from_node(&saved)?,
            created,
        })
    }

    pub fn saved_filter_delete(
        &self,
        caller: &Caller,
        req: &ViewSavedFilterDeleteReq,
    ) -> Result<ViewSavedFilterDeleteResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.class_id, "delete view_saved_filter")?;
        let node = self
            .store
            .node_get(&req.filter_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_saved_filter '{}' not found", req.filter_id))
            })?;
        if !is_view_owned_data_node(&node, &cls.id) || !node.has_tag(NODE_KIND_VIEW_SAVED_FILTER) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_SHARED_DATA_PROTECTED}: node '{}' is not a view_saved_filter owned by '{}'",
                req.filter_id, cls.id
            )));
        }
        ensure_owned_node_caller_access(caller, &node, NODE_KIND_VIEW_SAVED_FILTER)?;
        self.verify_existing_instance_access(
            caller,
            node.body.get("instance_id").and_then(Value::as_str),
        )?;
        let pre = [Precondition::NodeVersion {
            id: node.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let ops = vec![
            del_edge_op(&caller.principal, &node.id, &cls.id, EDGE_KIND_OWNED_BY_CLASS),
            CommitOp::DeleteNode {
                id: node.id.clone(),
                actor: caller.principal.clone(),
            },
            emit_event_op(
                &caller.principal,
                EVENT_VIEW_SAVED_FILTER_DELETED,
                &node.id,
                json!({ "filter_id": node.id, "class_id": cls.id }),
            ),
        ];
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
        Ok(ViewSavedFilterDeleteResp {
            filter_id: node.id,
            deleted: true,
        })
    }

    // -----------------------------------------------------------------------
    // `view_rollup` (`owned_by_class` -> `view_class`, 0-token Store rollup)
    // -----------------------------------------------------------------------

    pub fn rollup_list(&self, req: &ViewRollupListReq) -> Result<ViewRollupListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let resolved_cid = self
            .resolve_class_node(&req.class_id)?
            .map(|n| n.id)
            .unwrap_or_else(|| req.class_id.trim().to_string());
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{resolved_cid}");
        let rows = self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_ROLLUP], &[])?;
        let include_orphaned = req.include_orphaned.unwrap_or(true);
        let orphan_tag = format!("{TAG_PREFIX_VIEW_ORPHANED}{resolved_cid}");
        let inst_filter = req.instance_id.as_deref().map(str::trim).filter(|s| !s.is_empty());

        let mut total = 0usize;
        let mut out = Vec::new();
        for node in &rows {
            let item = rollup_item_from_node(node)?;
            if item.rollup.lifecycle != ViewRecordLifecycle::Active {
                continue;
            }
            if !include_orphaned && node.has_tag(&orphan_tag) {
                continue;
            }
            total += 1;
            if let Some(iid) = inst_filter {
                if let Some(ref own_iid) = item.rollup.instance_id {
                    if own_iid != iid {
                        continue;
                    }
                }
            }
            out.push(item);
        }
        out.sort_by(|a, b| {
            a.rollup
                .name
                .cmp(&b.rollup.name)
                .then_with(|| a.rollup.id.cmp(&b.rollup.id))
        });
        let truncated = out.len() > limit;
        if truncated {
            out.truncate(limit);
        }
        Ok(ViewRollupListResp {
            rollups: out,
            total_class_rollups: total,
            truncated,
        })
    }

    pub fn rollup_save(
        &self,
        caller: &Caller,
        req: &ViewRollupSaveReq,
    ) -> Result<ViewRollupSaveResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.class_id, "save view_rollup")?;
        if cls
            .data_ownership
            .owned_data
            .as_ref()
            .and_then(|od| od.rollups_enabled)
            == Some(false)
        {
            return Err(ViewsError::Invalid(format!(
                "rollups_disabled: view_class '{}' sets owned_data.rollups_enabled = false",
                cls.id
            )));
        }
        let scoped_iid = self.verify_scoped_instance(caller, &cls.id, req.instance_id.as_deref())?;
        let name = clean_optional_text(Some(&req.name), 96, "name")?
            .ok_or_else(|| ViewsError::Invalid("empty_field: name must be non-empty".into()))?;
        let grain = clean_optional_text(req.grain.as_deref(), 64, "grain")?;
        let source_uri = clean_optional_text(req.source_uri.as_deref(), 512, "source_uri")?;
        let etag = clean_optional_text(req.etag.as_deref(), 256, "etag")?;
        validate_rollup_source_query(&req.source_query).map_err(ViewsError::Invalid)?;

        let snap = self
            .store
            .read_snapshot(vec![StoreRead::Nodes {
                owner: req.source_query.owner.clone(),
                tags: req.source_query.tags.clone(),
                any_tags: req.source_query.any_tags.clone().unwrap_or_default(),
                exclude_tags: req.source_query.exclude_tags.clone().unwrap_or_default(),
                limit: Some(req.source_query.limit),
                order_by: None,
            }])
            .map_err(ViewsError::Internal)?;
        let as_of_seq = snap.seq;
        let source_nodes = match snap.results.into_iter().next() {
            Some(StoreReadResult::Nodes(ns)) => ns,
            _ => Vec::new(),
        };
        let (rows, source_row_count) = match req.rows.as_ref() {
            Some(custom) => {
                if custom.len() > MAX_ROLLUP_ROWS {
                    return Err(ViewsError::Invalid(format!(
                        "limit_out_of_range: rollup rows count ({}) exceeds {MAX_ROLLUP_ROWS}",
                        custom.len()
                    )));
                }
                for (idx, row) in custom.iter().enumerate() {
                    validate_safe_json_map(row, &format!("$.rows[{idx}]"))
                        .map_err(ViewsError::Invalid)?;
                }
                (custom.clone(), source_nodes.len())
            }
            None => {
                let computed = materialize_rollup_rows(&source_nodes, &req.source_query);
                (computed, source_nodes.len())
            }
        };

        let _write_guard = lock_or_recover(&self.record_write_lock);
        let now_ms = now_unix_ms();
        let (rid, existing_node, prev_body) = match req.rollup_id.as_deref() {
            Some(raw) => {
                if !is_valid_ident(raw) || !raw.starts_with("vrol_") {
                    return Err(ViewsError::Invalid(format!(
                        "invalid_identifier: rollup_id '{raw}' must match 'vrol_<id>'"
                    )));
                }
                let cur = self.store.node_get(raw).map_err(ViewsError::Internal)?;
                let prev = match cur.as_ref() {
                    Some(cn) => {
                        if !cn.has_tag(NODE_KIND_VIEW_ROLLUP) {
                            return Err(ViewsError::Forbidden(format!(
                                "{ERR_SHARED_DATA_PROTECTED}: node '{raw}' is not a view_rollup"
                            )));
                        }
                        ensure_owned_node_caller_access(caller, cn, NODE_KIND_VIEW_ROLLUP)?;
                        let p = ViewRollupBody::from_node(cn).map_err(ViewsError::Internal)?;
                        if p.class_id != cls.id {
                            return Err(ViewsError::Invalid(format!(
                                "view_rollup '{raw}' belongs to '{}', not '{}'",
                                p.class_id, cls.id
                            )));
                        }
                        self.verify_existing_instance_access(caller, p.instance_id.as_deref())?;
                        Some(p)
                    }
                    None => None,
                };
                (raw.to_string(), cur, prev)
            }
            None => (fresh_id("vrol_", now_ms), None, None),
        };

        let created = existing_node.is_none();
        if created {
            self.enforce_class_owned_node_cap(&cls.id)?;
        }
        let body = ViewRollupBody {
            id: rid.clone(),
            class_id: cls.id.clone(),
            instance_id: scoped_iid.or_else(|| prev_body.as_ref().and_then(|p| p.instance_id.clone())),
            name,
            source_query: req.source_query.clone(),
            grain: if req.grain.is_some() {
                grain
            } else {
                prev_body.as_ref().and_then(|p| p.grain.clone())
            },
            rows,
            source_row_count,
            as_of_seq,
            as_of_ms: now_ms,
            source_uri: if req.source_uri.is_some() {
                source_uri
            } else {
                prev_body.as_ref().and_then(|p| p.source_uri.clone())
            },
            etag: if req.etag.is_some() {
                etag
            } else {
                prev_body.as_ref().and_then(|p| p.etag.clone())
            },
            lifecycle: ViewRecordLifecycle::Active,
            trash_expires_ms: None,
            created_at_ms: prev_body.as_ref().map_or(now_ms, |p| p.created_at_ms),
            updated_at_ms: now_ms,
        };

        let pre = [Precondition::NodeVersion {
            id: rid.clone(),
            expected: req
                .expected_version
                .or_else(|| existing_node.as_ref().map(|n| n.version))
                .unwrap_or(0),
        }];
        let mut ops = vec![typed_put_op(OMITTED_ACTOR, rid.clone(), &body, &[])?];
        if created {
            ops.push(put_edge_op(
                &caller.principal,
                &rid,
                &cls.id,
                EDGE_KIND_OWNED_BY_CLASS,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_ROLLUP_SAVED,
            &rid,
            json!({
                "rollup_id": rid,
                "class_id": cls.id,
                "name": body.name,
                "as_of_seq": as_of_seq,
                "row_count": body.rows.len(),
                "created": created,
            }),
        ));
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&rid)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("saved rollup '{rid}' missing")))?;
        Ok(ViewRollupSaveResp {
            item: rollup_item_from_node(&saved)?,
            created,
        })
    }

    pub fn rollup_delete(
        &self,
        caller: &Caller,
        req: &ViewRollupDeleteReq,
    ) -> Result<ViewRollupDeleteResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.class_id, "delete view_rollup")?;
        let node = self
            .store
            .node_get(&req.rollup_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_rollup '{}' not found", req.rollup_id))
            })?;
        if !is_view_owned_data_node(&node, &cls.id) || !node.has_tag(NODE_KIND_VIEW_ROLLUP) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_SHARED_DATA_PROTECTED}: node '{}' is not a view_rollup owned by '{}'",
                req.rollup_id, cls.id
            )));
        }
        ensure_owned_node_caller_access(caller, &node, NODE_KIND_VIEW_ROLLUP)?;
        self.verify_existing_instance_access(
            caller,
            node.body.get("instance_id").and_then(Value::as_str),
        )?;
        let pre = [Precondition::NodeVersion {
            id: node.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let ops = vec![
            del_edge_op(&caller.principal, &node.id, &cls.id, EDGE_KIND_OWNED_BY_CLASS),
            CommitOp::DeleteNode {
                id: node.id.clone(),
                actor: caller.principal.clone(),
            },
            emit_event_op(
                &caller.principal,
                EVENT_VIEW_ROLLUP_DELETED,
                &node.id,
                json!({ "rollup_id": node.id, "class_id": cls.id }),
            ),
        ];
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
        Ok(ViewRollupDeleteResp {
            rollup_id: node.id,
            deleted: true,
        })
    }

    // -----------------------------------------------------------------------
    // Case 1 `view_overlay` (`presents` -> canonical node, `specs/canonical-view-state.md` §2)
    // -----------------------------------------------------------------------

    pub fn overlay_list(
        &self,
        req: &ViewOverlayListReq,
    ) -> Result<ViewOverlayListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let resolved_vid = self
            .resolve_class_node(&req.view_id)?
            .map(|n| n.id)
            .unwrap_or_else(|| req.view_id.trim().to_string());
        let class_tag = format!("{TAG_PREFIX_VIEW_CLASS}{resolved_vid}");
        let rows = self.load_all_nodes_with_tags(&[&class_tag, NODE_KIND_VIEW_OVERLAY], &[])?;
        let include_orphaned = req.include_orphaned.unwrap_or(true);
        let orphan_tag = format!("{TAG_PREFIX_VIEW_ORPHANED}{resolved_vid}");
        let inst_filter = req.instance_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let ref_filter = req.target_ref.as_deref().map(str::trim).filter(|s| !s.is_empty());

        let mut total = 0usize;
        let mut out = Vec::new();
        for node in &rows {
            let overlay = ViewOverlayBody::from_node(node).map_err(ViewsError::Internal)?;
            if overlay.lifecycle != ViewRecordLifecycle::Active {
                continue;
            }
            if !include_orphaned && node.has_tag(&orphan_tag) {
                continue;
            }
            total += 1;
            if let Some(iid) = inst_filter {
                if overlay.instance_id.as_deref() != Some(iid) {
                    continue;
                }
            }
            if let Some(tref) = ref_filter {
                if overlay.target_ref != tref {
                    continue;
                }
            }
            out.push(ViewOverlayItem {
                node_version: node.version,
                owner: node.owner.clone(),
                overlay,
            });
        }
        out.sort_by(|a, b| {
            b.overlay
                .updated_at_ms
                .cmp(&a.overlay.updated_at_ms)
                .then_with(|| a.overlay.id.cmp(&b.overlay.id))
        });
        let truncated = out.len() > limit;
        if truncated {
            out.truncate(limit);
        }
        Ok(ViewOverlayListResp {
            overlays: out,
            total_view_overlays: total,
            truncated,
        })
    }

    pub fn overlay_save(
        &self,
        caller: &Caller,
        req: &ViewOverlaySaveReq,
    ) -> Result<ViewOverlaySaveResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.view_id, "save view_overlay")?;
        let scoped_iid = self.verify_scoped_instance(caller, &cls.id, req.instance_id.as_deref())?;
        let target_ref = req.target_ref.trim();
        if target_ref.is_empty()
            || target_ref.len() > 256
            || is_proto_segment(target_ref)
            || target_ref.chars().any(char::is_control)
            || crate::validate::is_forbidden_canonical_target_ref(target_ref)
        {
            return Err(ViewsError::Invalid(format!(
                "invalid_overlay_ref: ref '{}' must target a canonical node",
                req.target_ref
            )));
        }
        if req.source_rev < 1 {
            return Err(ViewsError::Invalid(
                "invalid_source_rev: source_rev must be >= 1".into(),
            ));
        }
        let target = self
            .store
            .node_get(target_ref)
            .map_err(ViewsError::Internal)?
            .filter(|n| !n.deleted)
            .ok_or_else(|| {
                ViewsError::NotFound(format!("overlay target node '{target_ref}' not found"))
            })?;
        if target.version != req.source_rev {
            return Err(ViewsError::Conflict(format!(
                "view_overlay source_rev {} does not match canonical '{target_ref}' version {}",
                req.source_rev, target.version
            )));
        }

        let _write_guard = lock_or_recover(&self.record_write_lock);
        let now_ms = now_unix_ms();
        let ov_id = view_overlay_node_id(&cls.id, scoped_iid.as_deref(), target_ref);
        let existing_node = self
            .store
            .node_get(&ov_id)
            .map_err(ViewsError::Internal)?
            .filter(|n| !n.deleted);
        let prev_body = match existing_node.as_ref() {
            Some(cn) => {
                if !cn.has_tag(NODE_KIND_VIEW_OVERLAY) {
                    return Err(ViewsError::Forbidden(format!(
                        "{ERR_SHARED_DATA_PROTECTED}: node '{ov_id}' is not a view_overlay"
                    )));
                }
                ensure_owned_node_caller_access(caller, cn, NODE_KIND_VIEW_OVERLAY)?;
                Some(ViewOverlayBody::from_node(cn).map_err(ViewsError::Internal)?)
            }
            None => None,
        };
        let created = existing_node.is_none();
        if created {
            self.enforce_class_owned_node_cap(&cls.id)?;
        }
        let scope_tags: Vec<String> = target
            .tags
            .iter()
            .filter(|t| t.starts_with("scope_id:"))
            .cloned()
            .collect();
        let generated_by = req
            .generated_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let p = caller.principal.trim();
                matches!(
                    Handle::parse(p),
                    Ok(Handle::Human(_) | Handle::Agent(_) | Handle::Role(_))
                )
                .then(|| p.to_string())
            });
        let body = ViewOverlayBody {
            id: ov_id.clone(),
            target_ref: target_ref.to_string(),
            source_rev: req.source_rev,
            view_id: cls.id.clone(),
            instance_id: scoped_iid,
            display: req.display.clone(),
            generated_by,
            lifecycle: ViewRecordLifecycle::Active,
            trash_expires_ms: None,
            created_at_ms: prev_body.as_ref().map_or(now_ms, |p| p.created_at_ms),
            updated_at_ms: now_ms,
        };
        let pre = [
            Precondition::NodeVersion {
                id: ov_id.clone(),
                expected: req
                    .expected_version
                    .or_else(|| existing_node.as_ref().map(|n| n.version))
                    .unwrap_or(0),
            },
            Precondition::NodeVersion {
                id: target_ref.to_string(),
                expected: req.source_rev,
            },
        ];
        let mut ops = vec![typed_put_op(OMITTED_ACTOR, ov_id.clone(), &body, &scope_tags)?];
        if created {
            ops.push(put_edge_op(
                &caller.principal,
                &ov_id,
                &cls.id,
                EDGE_KIND_OWNED_BY_CLASS,
            ));
            ops.push(put_edge_op(
                &caller.principal,
                &ov_id,
                target_ref,
                EDGE_KIND_PRESENTS,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_OVERLAY_SAVED,
            &ov_id,
            json!({
                "overlay_id": ov_id,
                "view_id": cls.id,
                "instance_id": body.instance_id,
                "ref": body.target_ref,
                "source_rev": body.source_rev,
                "created": created,
            }),
        ));
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&ov_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("saved view_overlay '{ov_id}' missing")))?;
        Ok(ViewOverlaySaveResp {
            item: ViewOverlayItem {
                node_version: saved.version,
                owner: saved.owner.clone(),
                overlay: ViewOverlayBody::from_node(&saved).map_err(ViewsError::Internal)?,
            },
            created,
        })
    }

    pub fn overlay_delete(
        &self,
        caller: &Caller,
        req: &ViewOverlayDeleteReq,
    ) -> Result<ViewOverlayDeleteResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.view_id, "delete view_overlay")?;
        let node = self
            .store
            .node_get(&req.overlay_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_overlay '{}' not found", req.overlay_id))
            })?;
        if !is_view_owned_data_node(&node, &cls.id) || !node.has_tag(NODE_KIND_VIEW_OVERLAY) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_SHARED_DATA_PROTECTED}: node '{}' is not a view_overlay owned by '{}'",
                req.overlay_id, cls.id
            )));
        }
        ensure_owned_node_caller_access(caller, &node, NODE_KIND_VIEW_OVERLAY)?;
        self.verify_existing_instance_access(
            caller,
            node.body.get("instance_id").and_then(Value::as_str),
        )?;
        let pre = [Precondition::NodeVersion {
            id: node.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let mut ops = vec![del_edge_op(
            &caller.principal,
            &node.id,
            &cls.id,
            EDGE_KIND_OWNED_BY_CLASS,
        )];
        for edge in self
            .store
            .edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_PRESENTS))
            .map_err(ViewsError::Internal)?
        {
            if let Ok(Handle::Node(dst)) = Handle::parse(&edge.dst) {
                ops.push(del_edge_op(
                    &caller.principal,
                    &node.id,
                    &dst,
                    EDGE_KIND_PRESENTS,
                ));
            }
        }
        ops.push(CommitOp::DeleteNode {
            id: node.id.clone(),
            actor: caller.principal.clone(),
        });
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_OVERLAY_DELETED,
            &node.id,
            json!({ "overlay_id": node.id, "view_id": cls.id }),
        ));
        commit_views_checked(self.store.as_ref(), caller, &pre, ops).map_err(map_commit_err)?;
        Ok(ViewOverlayDeleteResp {
            overlay_id: node.id,
            deleted: true,
        })
    }
}

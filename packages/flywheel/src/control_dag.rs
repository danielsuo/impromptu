//! DAG prose-blocker synchronization and retired health snapshot archival for `flywheel/control`.

use super::*;

pub(super) fn load_all_active_tasks(store: &dyn StoreBackend) -> Result<BTreeMap<String, Node>, String> {
    let mut map = BTreeMap::new();
    crate::channel::collect_all_nodes_by_tag(store, TAG_TASK, &mut map)?;
    map.retain(|_, node| !node.deleted && has_tag(&node.tags, TAG_TASK));
    if map.is_empty() {
        // Fallback for minimal test stores that populate nodes via `node_query`.
        for node in store.node_query(NodeQuery {
            tags: vec![TAG_TASK.to_string()],
            limit: Some(5_000),
            ..Default::default()
        })? {
            if !node.deleted {
                map.insert(node.id.clone(), node);
            }
        }
    }
    Ok(map)
}

fn dag_reaches(
    adj: &BTreeMap<String, BTreeSet<String>>,
    start: &str,
    goal: &str,
) -> bool {
    if start == goal {
        return true;
    }
    let mut visited = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        if let Some(nexts) = adj.get(cur) {
            for nxt in nexts {
                if nxt == goal {
                    return true;
                }
                if !visited.contains(nxt.as_str()) {
                    stack.push(nxt.as_str());
                }
            }
        }
    }
    false
}

/// Returns `true` iff `reason` only expresses dependency waits on the extracted `task-*` IDs and
/// contains no external, decision, manual, failure, or superseded holds.
fn is_pure_prose_task_dep_reason(reason: &str, refs: &[String]) -> bool {
    if refs.is_empty() {
        return false;
    }
    let lc = reason.to_ascii_lowercase();
    const HOLD_KEYWORDS: &[&str] = &[
        "superseded",
        "duplicate",
        "external",
        "decision",
        "owner",
        "human",
        "approval",
        "permission",
        "failed",
        "failure",
        "panic",
        "timeout",
        "crash",
        "circuit",
        "canary",
        "quota",
        "manual",
        "http://",
        "https://",
    ];
    if HOLD_KEYWORDS.iter().any(|kw| lc.contains(kw)) {
        return false;
    }
    let mut scrubbed = lc;
    for r in refs {
        scrubbed = scrubbed.replace(&format!("node:{r}"), " ");
        scrubbed = scrubbed.replace(r.as_str(), " ");
    }
    const FILLER_WORDS: &[&str] = &[
        "waiting",
        "wait",
        "on",
        "for",
        "blocked",
        "blocking",
        "by",
        "depends",
        "depend",
        "depending",
        "dependency",
        "dependencies",
        "after",
        "until",
        "pending",
        "requires",
        "require",
        "prerequisite",
        "prerequisites",
        "prereq",
        "prereqs",
        "and",
        "or",
        "to",
        "land",
        "lands",
        "landed",
        "finish",
        "finishes",
        "complete",
        "completes",
        "done",
        "merge",
        "merges",
        "submit",
        "submits",
        "ship",
        "ships",
        "first",
        "task",
        "tasks",
    ];
    scrubbed
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|tok| !tok.is_empty())
        .all(|tok| tok.chars().all(|c| c.is_ascii_digit()) || FILLER_WORDS.contains(&tok))
}

pub(super) fn exec_sync_dag_edges(
    ctx: &ExecCtx<'_>,
    req: &ControlReq,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let task_ids = validate_explicit_task_ids(&req.task_ids, "sync_dag_edges")?;
    let dry_run = req.dry_run.unwrap_or(true);

    let all_tasks = load_all_active_tasks(ctx.store).map_err(ControlError::Internal)?;
    for tid in &task_ids {
        if !all_tasks.contains_key(tid) {
            return Err(ControlError::NotFound(format!("task '{tid}' not found")));
        }
    }

    // Build the full active `depends_on` adjacency list and track non-leaf parent tasks.
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut has_open_child: BTreeSet<String> = BTreeSet::new();
    for id in all_tasks.keys() {
        let edges = ctx
            .store
            .edge_list(Some(id.as_str()), None)
            .map_err(ControlError::Internal)?;
        for edge in edges {
            let dst = edge.dst.strip_prefix("node:").unwrap_or(edge.dst.as_str());
            if dst.is_empty()
                || dst.starts_with("human:")
                || dst.starts_with("agent:")
                || dst.starts_with("role:")
            {
                continue;
            }
            match edge.kind.as_str() {
                EDGE_KIND_DEPENDS_ON => {
                    adj.entry(id.clone()).or_default().insert(dst.to_string());
                }
                EDGE_KIND_CHILD_OF => {
                    if let Some(child) = all_tasks.get(id) {
                        if !is_terminal_task(&child.tags, &child.body) {
                            has_open_child.insert(dst.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut proposed_edges: Vec<DagEdgePreview> = Vec::new();
    let mut existing_edges: Vec<DagEdgePreview> = Vec::new();
    let mut cycle_edges: Vec<DagEdgePreview> = Vec::new();
    let mut unresolved_refs: Vec<DagUnresolvedRef> = Vec::new();
    let mut auto_unblock_task_ids: Vec<String> = Vec::new();
    let mut cleared_reason_task_ids: Vec<String> = Vec::new();

    struct PlannedTaskPatch {
        node: Node,
        clear_parked_reason: bool,
        clear_blocked_reason: bool,
        auto_unblock: bool,
        mark_dep_blocked: bool,
        added_deps: Vec<String>,
    }
    let mut patches: Vec<PlannedTaskPatch> = Vec::new();

    for src_id in &task_ids {
        let node = &all_tasks[src_id];
        if is_terminal_task(&node.tags, &node.body) {
            continue;
        }
        let parked_reason = opt_trimmed_str(node.body.get("parked_reason").and_then(Value::as_str));
        let blocked_reason =
            opt_trimmed_str(node.body.get("blocked_reason").and_then(Value::as_str));
        let parked_refs = parked_reason.map(extract_task_id_refs).unwrap_or_default();
        let blocked_refs = blocked_reason.map(extract_task_id_refs).unwrap_or_default();

        let mut all_refs = Vec::new();
        let mut seen_ref = BTreeSet::new();
        for r in parked_refs.iter().chain(blocked_refs.iter()) {
            if seen_ref.insert(r.clone()) {
                all_refs.push(r.clone());
            }
        }

        let mut src_has_cycle = false;
        let mut src_has_unresolved = false;
        let mut added_deps = Vec::new();

        for dst_id in &all_refs {
            if dst_id == src_id {
                src_has_cycle = true;
                cycle_edges.push(DagEdgePreview {
                    src: src_id.clone(),
                    dst: dst_id.clone(),
                    kind: EDGE_KIND_DEPENDS_ON.to_string(),
                    dst_terminal: false,
                });
                continue;
            }
            let Some(dst_node) = all_tasks.get(dst_id) else {
                src_has_unresolved = true;
                unresolved_refs.push(DagUnresolvedRef {
                    src: src_id.clone(),
                    dst: dst_id.clone(),
                    reason: "target_not_found".to_string(),
                });
                continue;
            };
            let dst_terminal = is_terminal_task(&dst_node.tags, &dst_node.body);
            if adj
                .get(src_id)
                .is_some_and(|set| set.contains(dst_id.as_str()))
            {
                existing_edges.push(DagEdgePreview {
                    src: src_id.clone(),
                    dst: dst_id.clone(),
                    kind: EDGE_KIND_DEPENDS_ON.to_string(),
                    dst_terminal,
                });
                continue;
            }
            if dag_reaches(&adj, dst_id, src_id) {
                src_has_cycle = true;
                cycle_edges.push(DagEdgePreview {
                    src: src_id.clone(),
                    dst: dst_id.clone(),
                    kind: EDGE_KIND_DEPENDS_ON.to_string(),
                    dst_terminal,
                });
                continue;
            }
            adj.entry(src_id.clone())
                .or_default()
                .insert(dst_id.clone());
            added_deps.push(dst_id.clone());
            proposed_edges.push(DagEdgePreview {
                src: src_id.clone(),
                dst: dst_id.clone(),
                kind: EDGE_KIND_DEPENDS_ON.to_string(),
                dst_terminal,
            });
        }

        let clean_refs = !src_has_cycle && !src_has_unresolved;
        let has_failure_or_manual_hold = has_tag(&node.tags, TAG_CIRCUIT_OPEN)
            || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
            || opt_trimmed_str(node.body.get("parked_stage").and_then(Value::as_str)).is_some()
            || has_tag(&node.tags, TAG_MANUAL)
            || has_tag(&node.tags, TAG_NEEDS_DECISION)
            || has_tag(&node.tags, TAG_STOPPED)
            || has_tag(&node.tags, TAG_USER_STOPPED)
            || node.body.get("stopped").and_then(Value::as_bool) == Some(true);

        let clear_parked_reason = clean_refs
            && !has_failure_or_manual_hold
            && parked_reason.is_some_and(|r| is_pure_prose_task_dep_reason(r, &parked_refs));
        let clear_blocked_reason = clean_refs
            && !has_failure_or_manual_hold
            && blocked_reason.is_some_and(|r| is_pure_prose_task_dep_reason(r, &blocked_refs));

        let remaining_unscrubbed_hold = (parked_reason.is_some() && !clear_parked_reason)
            || (blocked_reason.is_some() && !clear_blocked_reason);

        let effective_deps = adj.get(src_id);
        let has_any_dep = effective_deps.is_some_and(|s| !s.is_empty());
        let all_deps_terminal = has_any_dep
            && effective_deps.is_some_and(|deps| {
                deps.iter().all(|d| {
                    all_tasks
                        .get(d)
                        .is_some_and(|dn| is_terminal_task(&dn.tags, &dn.body))
                })
            });

        let is_blocked =
            has_tag(&node.tags, TAG_STATUS_BLOCKED) || task_status_lc(node) == STATUS_BLOCKED;
        let is_leaf = !has_tag(&node.tags, TAG_TASK_CONTAINER) && !has_open_child.contains(src_id);
        let eligible_block_kind = node
            .body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none_or(|k| {
                k.eq_ignore_ascii_case(BLOCKED_KIND_DEPENDENCY)
                    || k.eq_ignore_ascii_case(BLOCKED_KIND_PARKED)
            });

        let auto_unblock = clean_refs
            && is_blocked
            && is_leaf
            && !has_failure_or_manual_hold
            && !remaining_unscrubbed_hold
            && eligible_block_kind
            && all_deps_terminal
            && (clear_parked_reason || clear_blocked_reason || !added_deps.is_empty());
        let mark_dep_blocked = clean_refs
            && is_blocked
            && !auto_unblock
            && !has_failure_or_manual_hold
            && !remaining_unscrubbed_hold
            && eligible_block_kind
            && has_any_dep
            && !all_deps_terminal
            && (clear_parked_reason || clear_blocked_reason || !added_deps.is_empty());

        if clear_parked_reason || clear_blocked_reason {
            cleared_reason_task_ids.push(src_id.clone());
        }
        if auto_unblock {
            auto_unblock_task_ids.push(src_id.clone());
        }
        if !added_deps.is_empty()
            || clear_parked_reason
            || clear_blocked_reason
            || auto_unblock
            || mark_dep_blocked
        {
            patches.push(PlannedTaskPatch {
                node: node.clone(),
                clear_parked_reason,
                clear_blocked_reason,
                auto_unblock,
                mark_dep_blocked,
                added_deps,
            });
        }
    }

    let cycle_ok = cycle_edges.is_empty();
    let preview_detail = |applied: bool, recheck_triggered: bool| {
        json!({
            "dry_run": dry_run,
            "applied": applied,
            "cycle_ok": cycle_ok,
            "proposed_edges": proposed_edges,
            "existing_edges": existing_edges,
            "cycle_edges": cycle_edges,
            "unresolved_refs": unresolved_refs,
            "auto_unblock_task_ids": auto_unblock_task_ids,
            "cleared_reason_task_ids": cleared_reason_task_ids,
            "recheck_triggered": recheck_triggered,
        })
    };

    if dry_run {
        let head_seq = ctx.store.head_seq().unwrap_or(0);
        return Ok((
            ControlResp {
                ok: true,
                action: ControlAction::SyncDagEdges.as_str().to_string(),
                changed: false,
                receipt: ProofReceipt {
                    op_id: crate::control::resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", head_seq),
                    store_seq: head_seq,
                    door: DoorClass::Read,
                    actor: ctx.actor.to_string(),
                    touched_ids: Vec::new(),
                    undo: None,
                },
                detail: preview_detail(false, false),
            },
            ControlFollowUp::default(),
        ));
    }

    if !cycle_ok {
        return Err(ControlError::conflict(
            "dag_cycle",
            format!(
                "sync_dag_edges aborted: {} proposed edge(s) would introduce a dependency cycle",
                cycle_edges.len()
            ),
            Some(preview_detail(false, false)),
        ));
    }

    let mut preconds = Vec::new();
    let mut ops = Vec::new();
    let mut touched = Vec::new();

    for p in &patches {
        let mut node_mutated = false;
        for dst in &p.added_deps {
            ops.push(CommitOp::PutEdge {
                actor: ctx.commit_caller.principal.clone(),
                src: p.node.id.clone(),
                dst: Handle::Node(dst.clone()),
                kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
            });
            node_mutated = true;
        }
        if p.clear_parked_reason
            || p.clear_blocked_reason
            || p.auto_unblock
            || p.mark_dep_blocked
        {
            let mut tags = p.node.tags.clone();
            let mut body = p.node.body.clone();
            let obj = body.as_object_mut().ok_or_else(|| {
                ControlError::Internal(format!("task '{}' body is not an object", p.node.id))
            })?;
            if p.clear_parked_reason {
                obj.remove("parked_reason");
                obj.remove("parked");
                tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
            }
            if p.clear_blocked_reason {
                obj.remove("blocked_reason");
            }
            if p.auto_unblock {
                tags.retain(|t| {
                    !t.starts_with(TAG_STATUS_PREFIX) && !t.eq_ignore_ascii_case(TAG_PARKED)
                });
                tags.push(TAG_STATUS_TODO.to_string());
                obj.remove("parked");
                obj.remove("blocked_kind");
                obj.remove("blocked_reason");
                obj.insert("status".into(), Value::String(STATUS_TODO.to_string()));
            } else if p.mark_dep_blocked {
                tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
                obj.remove("parked");
                obj.insert(
                    "blocked_kind".into(),
                    Value::String(BLOCKED_KIND_DEPENDENCY.to_string()),
                );
            }
            obj.insert("updated_at_ms".into(), json!(ctx.now_ms));
            let tags = normalize_tags(tags).map_err(ControlError::Internal)?;
            preconds.push(Precondition::NodeVersion {
                id: p.node.id.clone(),
                expected: p.node.version,
            });
            ops.push(CommitOp::PutNode {
                id: Some(p.node.id.clone()),
                tags,
                owner: crate::channel::preserved_update_owner(
                    &p.node.owner,
                    &ctx.commit_caller.principal,
                ),
                body,
            });
            if p.auto_unblock {
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_UNBLOCKED.to_string(),
                    actor: ctx.commit_caller.principal.clone(),
                    target: p.node.id.clone(),
                    payload: json!({
                        "task_id": p.node.id,
                        "source": ControlAction::SyncDagEdges.as_str(),
                        "actor": ctx.actor,
                    }),
                });
            }
            node_mutated = true;
        }
        if node_mutated {
            touched.push(p.node.id.clone());
        }
    }

    let changed = !touched.is_empty();
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_TRACE_FLYWHEEL_CONTROL.to_string(),
        actor: ctx.commit_caller.principal.clone(),
        target: "flywheel:sync_dag_edges".to_string(),
        payload: json!({
            "action": ControlAction::SyncDagEdges.as_str(),
            "door": DoorClass::OneWay.as_str(),
            "actor": ctx.actor,
            "task_ids": task_ids,
            "edges_added": proposed_edges.len(),
            "auto_unblocked": auto_unblock_task_ids,
            "cleared_reasons": cleared_reason_task_ids,
            "op_id": ctx.op_id,
        }),
    });
    let committed = ctx
        .store
        .commit_as(ctx.commit_caller, &preconds, &ops)
        .map_err(|e| map_commit_err(e, None))?;

    let recheck_suite_id = if changed
        && ctx.config.health.enabled
        && ctx
            .config
            .health
            .suites
            .iter()
            .any(|s| s.enabled && s.id == COORDINATION_AXIOMS_SUITE_ID)
    {
        Some(COORDINATION_AXIOMS_SUITE_ID.to_string())
    } else {
        None
    };

    Ok((
        ControlResp {
            ok: true,
            action: ControlAction::SyncDagEdges.as_str().to_string(),
            changed,
            receipt: ProofReceipt {
                op_id: crate::control::resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", committed.head_seq),
                store_seq: committed.head_seq,
                door: DoorClass::OneWay,
                actor: ctx.actor.to_string(),
                touched_ids: touched,
                undo: None,
            },
            detail: preview_detail(true, recheck_suite_id.is_some()),
        },
        ControlFollowUp {
            recheck_suite_id,
            ..Default::default()
        },
    ))
}

pub(super) fn exec_archive_retired_suite(
    ctx: &ExecCtx<'_>,
    req: &ControlReq,
) -> Result<(ControlResp, ControlFollowUp), ControlError> {
    let suite_id = opt_trimmed_str(req.suite_id.as_deref())
        .ok_or_else(|| ControlError::bad("archive_retired_suite requires non-empty 'suite_id'"))?;
    let snap_id = health_snapshot_node_id(suite_id);
    let archive_id = format!("flywheel_health_snapshot_archived:{suite_id}");

    if req.restore {
        if let Some(live) = ctx
            .store
            .node_get(&snap_id)
            .map_err(ControlError::Internal)?
            .filter(|n| !n.deleted)
        {
            if let Some(expected) = req.expected_version {
                if live.version != expected {
                    return Err(ControlError::conflict(
                        "version_conflict",
                        format!(
                            "snapshot '{snap_id}' version conflict: expected {expected}, current {}",
                            live.version
                        ),
                        Some(json!({
                            "snapshot_id": snap_id,
                            "suite_id": suite_id,
                            "version": live.version,
                            "archived": false,
                        })),
                    ));
                }
            }
            let head_seq = ctx.store.head_seq().unwrap_or(0);
            return Ok((
                ControlResp {
                    ok: true,
                    action: ControlAction::ArchiveRetiredSuite.as_str().to_string(),
                    changed: false,
                    receipt: ProofReceipt {
                        op_id: crate::control::resolve_receipt_op_id(
                            ctx.op_id.as_deref(),
                            "ctrl",
                            head_seq,
                        ),
                        store_seq: head_seq,
                        door: DoorClass::TwoWay,
                        actor: ctx.actor.to_string(),
                        touched_ids: Vec::new(),
                        undo: None,
                    },
                    detail: json!({
                        "suite_id": suite_id,
                        "snapshot_id": snap_id,
                        "archived": false,
                        "version": live.version,
                    }),
                },
                ControlFollowUp::default(),
            ));
        }

        let archived = ctx
            .store
            .node_get(&archive_id)
            .map_err(ControlError::Internal)?
            .filter(|n| !n.deleted)
            .ok_or_else(|| {
                ControlError::NotFound(format!(
                    "archived health snapshot for suite '{suite_id}' not found"
                ))
            })?;
        let deleted_ver = archived
            .body
            .get("deleted_version")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if let Some(expected) = req.expected_version {
            if deleted_ver > 0 && deleted_ver != expected {
                return Err(ControlError::conflict(
                    "version_conflict",
                    format!(
                        "snapshot '{snap_id}' version conflict: expected {expected}, current {deleted_ver}"
                    ),
                    Some(json!({
                        "snapshot_id": snap_id,
                        "suite_id": suite_id,
                        "version": deleted_ver,
                        "archived": true,
                    })),
                ));
            }
        }
        let saved_tags: Vec<String> = archived
            .body
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let tags = if saved_tags.is_empty() {
            normalize_tags([
                FLYWHEEL_HEALTH_SNAPSHOT_TAG.to_string(),
                format!("suite:{suite_id}"),
            ])
            .map_err(ControlError::Internal)?
        } else {
            normalize_tags(saved_tags).map_err(ControlError::Internal)?
        };
        let restored_body = archived
            .body
            .get("snapshot")
            .cloned()
            .unwrap_or(Value::Object(Default::default()));
        let pre = [
            Precondition::NodeVersion {
                id: archive_id.clone(),
                expected: archived.version,
            },
            Precondition::NodeVersion {
                id: snap_id.clone(),
                expected: 0,
            },
        ];
        let committed = ctx
            .store
            .commit_as(
                ctx.commit_caller,
                &pre,
                &[
                    CommitOp::PutNode {
                        id: Some(snap_id.clone()),
                        tags,
                        owner: ctx.commit_caller.principal.clone(),
                        body: restored_body,
                    },
                    CommitOp::DeleteNode {
                        id: archive_id,
                        actor: ctx.commit_caller.principal.clone(),
                    },
                    CommitOp::EmitEvent {
                        kind: EVENT_TRACE_FLYWHEEL_CONTROL.to_string(),
                        actor: ctx.commit_caller.principal.clone(),
                        target: snap_id.clone(),
                        payload: json!({
                            "action": ControlAction::ArchiveRetiredSuite.as_str(),
                            "restore": true,
                            "door": DoorClass::TwoWay.as_str(),
                            "actor": ctx.actor,
                            "suite_id": suite_id,
                            "op_id": ctx.op_id,
                        }),
                    },
                ],
            )
            .map_err(|e| map_commit_err(e, None))?;
        let new_ver = committed
            .nodes
            .first()
            .map_or(deleted_ver + 1, |n| n.version);
        return Ok((
            ControlResp {
                ok: true,
                action: ControlAction::ArchiveRetiredSuite.as_str().to_string(),
                changed: true,
                receipt: ProofReceipt {
                    op_id: crate::control::resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", committed.head_seq),
                    store_seq: committed.head_seq,
                    door: DoorClass::TwoWay,
                    actor: ctx.actor.to_string(),
                    touched_ids: vec![snap_id.clone()],
                    undo: None,
                },
                detail: json!({
                    "suite_id": suite_id,
                    "snapshot_id": snap_id,
                    "archived": false,
                    "version": new_ver,
                }),
            },
            ControlFollowUp::default(),
        ));
    }

    if ctx
        .config
        .effective_health_suites()
        .iter()
        .any(|s| s.id == suite_id)
    {
        return Err(ControlError::conflict(
            "suite_configured",
            format!(
                "suite '{suite_id}' is still configured in [plugins.flywheel.health.suites]; only retired suites may be archived"
            ),
            Some(json!({
                "suite_id": suite_id,
                "configured": true,
            })),
        ));
    }

    let node = ctx
        .store
        .node_get(&snap_id)
        .map_err(ControlError::Internal)?
        .filter(|n| !n.deleted && has_tag(&n.tags, FLYWHEEL_HEALTH_SNAPSHOT_TAG))
        .ok_or_else(|| {
            ControlError::NotFound(format!(
                "retired health snapshot for suite '{suite_id}' not found"
            ))
        })?;
    if let Some(expected) = req.expected_version {
        if node.version != expected {
            return Err(ControlError::conflict(
                "version_conflict",
                format!(
                    "snapshot '{snap_id}' version conflict: expected {expected}, current {}",
                    node.version
                ),
                Some(json!({
                    "snapshot_id": snap_id,
                    "suite_id": suite_id,
                    "version": node.version,
                    "archived": false,
                })),
            ));
        }
    }

    let new_ver = node.version + 1;
    let committed = ctx
        .store
        .commit_as(
            ctx.commit_caller,
            &[Precondition::NodeVersion {
                id: snap_id.clone(),
                expected: node.version,
            }],
            &[
                CommitOp::PutNode {
                    id: Some(archive_id),
                    tags: vec!["flywheel_health_snapshot_archived".to_string()],
                    owner: ctx.commit_caller.principal.clone(),
                    body: json!({
                        "suite_id": suite_id,
                        "archived_by": ctx.actor,
                        "archived_at_ms": ctx.now_ms,
                        "reason": ctx.reason,
                        "deleted_version": new_ver,
                        "tags": node.tags,
                        "snapshot": node.body,
                    }),
                },
                CommitOp::DeleteNode {
                    id: snap_id.clone(),
                    actor: ctx.commit_caller.principal.clone(),
                },
                CommitOp::EmitEvent {
                    kind: EVENT_TRACE_FLYWHEEL_CONTROL.to_string(),
                    actor: ctx.commit_caller.principal.clone(),
                    target: snap_id.clone(),
                    payload: json!({
                        "action": ControlAction::ArchiveRetiredSuite.as_str(),
                        "restore": false,
                        "door": DoorClass::TwoWay.as_str(),
                        "actor": ctx.actor,
                        "suite_id": suite_id,
                        "reason": ctx.reason,
                        "op_id": ctx.op_id,
                    }),
                },
            ],
        )
        .map_err(|e| map_commit_err(e, None))?;
    let undo = UndoHint {
        action: ControlAction::ArchiveRetiredSuite.as_str().to_string(),
        label: format!("Restore {suite_id} snapshot"),
        endpoint: CONTROL_ENDPOINT.to_string(),
        payload: json!({
            "action": ControlAction::ArchiveRetiredSuite.as_str(),
            "suite_id": suite_id,
            "restore": true,
            "expected_version": new_ver,
        }),
    };

    Ok((
        ControlResp {
            ok: true,
            action: ControlAction::ArchiveRetiredSuite.as_str().to_string(),
            changed: true,
            receipt: ProofReceipt {
                op_id: crate::control::resolve_receipt_op_id(ctx.op_id.as_deref(), "ctrl", committed.head_seq),
                store_seq: committed.head_seq,
                door: DoorClass::TwoWay,
                actor: ctx.actor.to_string(),
                touched_ids: vec![snap_id.clone()],
                undo: Some(undo),
            },
            detail: json!({
                "suite_id": suite_id,
                "snapshot_id": snap_id,
                "archived": true,
                "version": new_ver,
            }),
        },
        ControlFollowUp::default(),
    ))
}

//! Idempotent, cursor-paged (`> 500` nodes), CAS-retried legacy task/wrapper migration
//! (`task_migrate` / `tasks/migrate`, `specs/tasks.md` §9.3, §10.1 M1.3).

use crate::badge::{edge_list_kind_or_bounded, load_nodes_by_tag_paginated};
use crate::dag::compute_container_status;
use crate::engine::{canonicalize_legacy_change_fields, now_unix_ms};
use crate::types::{
    build_dag_epoch_bump, build_seq_put_op, has_open_decision, has_tag, is_container_node,
    parse_node_handle, parse_task_seq, read_dag_epoch_state, read_seq_state, status_of_node,
    status_tags_in, DecisionKind, FrontierSummary, TaskDecision, TaskMigrateConflict,
    TaskMigrateReq, TaskMigrateResp, TaskResolution, TaskRollup, TaskStatus, EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO, EDGE_KIND_SUBTASK_OF, EDGE_KIND_SUPERSEDED_BY,
    MAX_FRONTIER_ITEMS, MAX_TASK_DEPTH, MAX_TASK_SUMMARY_CHARS, TAG_MANUAL,
    TAG_MESSAGE, TAG_PREFIX_STATUS, TAG_STATE, TAG_SUPERSEDED, TAG_TASK, TAG_TASK_CONTAINER,
    TASKS_DAG_EPOCH_NODE_ID, TASKS_MIGRATION_V1_NODE_ID, TASKS_SEQ_NODE_ID,
};
use impromptu_core::state::{
    is_human_principal, is_store_principal, normalize_tag, Caller, CommitError, CommitOp, Edge,
    Handle, Node, Precondition, StoreBackend, StoreBackendExt, OMITTED_ACTOR,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_CAS_RETRIES: usize = 8;
pub(crate) const LEGACY_KIND_TAG: &str = "goal";
const LEGACY_SWARM_SEQ_NODE_ID: &str = "swarm:task_seq";
pub(crate) const LEGACY_EDGE_STEP_OF: &str = "step_of";
const LEGACY_EDGE_BLOCKS: &str = "blocks";
/// Read-only legacy reply edge alias for pre-backfill `origin_thread_id` resolution.
pub(crate) const LEGACY_EDGE_REPLY_TO: &str = "reply_to";

fn migrate_edges_of_kind(store: &dyn StoreBackend, kind: &str) -> Result<Vec<Edge>, String> {
    edge_list_kind_or_bounded(store, Some(kind), true, || {
        let mut ids: Vec<String> = load_nodes_by_tag_paginated(store, TAG_TASK, &[])?
            .into_iter()
            .map(|n| n.id)
            .collect();
        ids.extend(
            load_nodes_by_tag_paginated(store, LEGACY_KIND_TAG, &[])?
                .into_iter()
                .map(|n| n.id),
        );
        Ok(ids)
    })
}
const LEGACY_WRAPPER_PREFIX_A: &str = "goal-auto-";
const LEGACY_WRAPPER_PREFIX_B: &str = "goal-autoh-";

fn stamp_quiet(body: &mut Value, actor: &str, cur_ver: u64) {
    if (is_store_principal(actor) || is_human_principal(actor)) && cur_ver >= 1 {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("_consolidated_at_version".into(), json!(cur_ver + 1));
        }
    }
}

pub struct TaskMigrator;

impl TaskMigrator {
    pub fn migrate(
        store: &dyn StoreBackend,
        caller: &Caller,
        req: TaskMigrateReq,
    ) -> Result<TaskMigrateResp, String> {
        let dry_run = req.dry_run.unwrap_or(false);
        let backfill_prose = req.backfill_prose_origins.unwrap_or(false);
        let preserve_legacy = req.preserve_legacy_change_fields.unwrap_or(false);
        let actor = caller.principal.as_str();
        let now_ms = now_unix_ms();

        let mut resp = TaskMigrateResp {
            dry_run,
            ..TaskMigrateResp::default()
        };

        // 0. Cursor-paged scan (>500 safe) of all `task` and legacy `goal` nodes.
        let mut nodes_by_id = load_task_and_legacy_nodes(store)?;
        resp.scanned_nodes = nodes_by_id.len();

        // 1. Seed `tasks:seq` from max(existing task-<N>, swarm:task_seq, tasks:seq).
        let desired_max_seq = compute_desired_max_seq(store, &nodes_by_id)?;
        resp.max_seq = desired_max_seq;
        if seed_tasks_seq(store, actor, desired_max_seq, now_ms, dry_run)? {
            resp.writes += 1;
        }

        // 2. Partition auto-wrappers into collapsible (0/1 child) vs promoted (>=2 children).
        let mut wrapper_ids: Vec<String> = nodes_by_id
            .values()
            .filter(|n| is_auto_wrapper_candidate(n))
            .map(|n| n.id.clone())
            .collect();
        wrapper_ids.sort();

        let mut wrapper_actions: Vec<(String, Option<String>)> = Vec::new();
        let mut collapsible_wrappers: BTreeSet<String> = BTreeSet::new();
        for wid in &wrapper_ids {
            let live_children = collect_live_wrapper_children(store, wid, &nodes_by_id)?;
            let origin_task_id = nodes_by_id
                .get(wid)
                .and_then(|n| n.body.get("origin_task_id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if live_children.is_empty() {
                collapsible_wrappers.insert(wid.clone());
                wrapper_actions.push((wid.clone(), None));
            } else if live_children.len() == 1
                && origin_task_id
                    .as_deref()
                    .is_none_or(|orig| orig == live_children[0])
            {
                collapsible_wrappers.insert(wid.clone());
                wrapper_actions.push((wid.clone(), Some(live_children[0].clone())));
            } else {
                // >= 2 live children (or mismatched single-child origin): promote to real container task.
                let already_promoted = nodes_by_id.get(wid).is_some_and(|n| {
                    has_tag(&n.tags, TAG_TASK) && !has_tag(&n.tags, LEGACY_KIND_TAG)
                });
                if !already_promoted {
                    resp.wrappers_promoted += 1;
                }
            }
        }

        // Snapshot of live child counts (across both `step_of` and `subtask_of`) for step 4.
        let child_counts = collect_child_counts(store, &nodes_by_id)?;
        let existing_subtask_parents = collect_existing_subtask_parents(store)?;

        // 4 (pre-collapse). Convert live non-collapsible `task` and legacy `goal` nodes in place
        // first so `resolved`/`shipped` -> `done` and `cancelled` -> `archived` are canonical before
        // `TaskDag`-checked edge migrations in steps 3 & 5.
        let mut node_ids: Vec<String> = nodes_by_id.keys().cloned().collect();
        node_ids.sort();
        for nid in &node_ids {
            if collapsible_wrappers.contains(nid) {
                continue;
            }
            let Some(node) = nodes_by_id.get(nid) else {
                continue;
            };
            if node.deleted {
                continue;
            }
            let was_legacy_goal = has_tag(&node.tags, LEGACY_KIND_TAG);
            let has_children = child_counts.get(nid).copied().unwrap_or(0) > 0;
            let already_container = existing_subtask_parents
                .values()
                .any(|p| p == nid)
                || is_container_node(node);

            let (wrote, cf) = migrate_node_in_place(
                store,
                caller,
                nid,
                MigrateNodeOpts {
                    has_children,
                    already_subtask_container: already_container,
                    backfill_prose,
                    preserve_legacy,
                    now_ms,
                    dry_run,
                },
            )?;
            if wrote {
                resp.writes += 1;
                resp.change_fields_migrated += cf;
                if was_legacy_goal {
                    resp.migrated_goals += 1;
                } else {
                    resp.migrated_tasks += 1;
                }
            }
        }

        if !dry_run && (resp.migrated_goals + resp.migrated_tasks > 0) {
            nodes_by_id = load_task_and_legacy_nodes(store)?;
        }

        // 3. Collapse 0-child / 1-child auto-wrappers now that target nodes are canonicalized.
        for (wid, maybe_child) in wrapper_actions {
            match maybe_child {
                None => {
                    let archived_res =
                        archive_orphan_wrapper(store, caller, &wid, dry_run, &mut resp.conflicts)?;
                    if archived_res.wrote {
                        resp.wrappers_archived += 1;
                        resp.edges_normalized += archived_res.edges_normalized;
                        resp.writes += 1;
                    }
                }
                Some(child_id) => {
                    let collapsed_res = collapse_single_child_wrapper(
                        store,
                        caller,
                        CollapseWrapperArgs {
                            wid: &wid,
                            child_id: &child_id,
                            nodes_by_id: &nodes_by_id,
                            now_ms,
                            dry_run,
                        },
                        &mut resp.conflicts,
                    )?;
                    if collapsed_res.wrote {
                        resp.wrappers_archived += 1;
                        resp.edges_normalized += collapsed_res.edges_normalized.max(1);
                        resp.writes += 1;
                    }
                }
            }
            if let Some(n) = nodes_by_id.get_mut(&wid) {
                if !has_tag(&n.tags, TAG_SUPERSEDED) {
                    n.tags.push(TAG_SUPERSEDED.to_string());
                }
            }
        }

        // Refresh scanned map after wrapper archival/merges when not dry_run.
        if !dry_run && resp.wrappers_archived > 0 {
            nodes_by_id = load_task_and_legacy_nodes(store)?;
        }

        // 5. Normalize `step_of` -> `subtask_of` and `blocks` -> `depends_on` (detecting cycles and
        // active-task unfinished-prereq conflicts).
        let (norm_counts, effective_parent_of) = normalize_legacy_edges(
            store,
            caller,
            &nodes_by_id,
            now_ms,
            dry_run,
            &mut resp.conflicts,
        )?;
        resp.edges_normalized += norm_counts.edges_normalized;
        resp.writes += norm_counts.writes;

        // Audit any pre-existing `subtask_of` / `depends_on` cycles written before `task_dag` was active.
        audit_existing_cycles(store, &nodes_by_id, &mut resp.conflicts)?;

        // 6. Initialize `tasks:dag_epoch` & recompute container rollups bottom-up.
        if ensure_dag_epoch_initialized(store, actor, now_ms, dry_run)? {
            resp.writes += 1;
        }
        let dry_parents = if dry_run {
            Some(&effective_parent_of)
        } else {
            None
        };
        let rollup_writes = recompute_container_rollups(
            store,
            caller,
            dry_run,
            now_ms,
            dry_parents,
            &mut resp.rollups_updated,
        )?;
        resp.writes += rollup_writes;

        // Persist `tasks:migration_v1` only on first run or when state changed so 2nd run = 0 writes.
        let prev_marker = store.node_get(TASKS_MIGRATION_V1_NODE_ID)?;
        let prev_conflicts = prev_marker
            .as_ref()
            .filter(|n| !n.deleted)
            .and_then(|n| n.body.get("conflicts"))
            .and_then(|v| serde_json::from_value::<Vec<TaskMigrateConflict>>(v.clone()).ok())
            .unwrap_or_default();
        let marker_missing = prev_marker.as_ref().is_none_or(|n| n.deleted);

        if resp.writes == 0
            && !marker_missing
            && (resp.conflicts.is_empty() || prev_conflicts == resp.conflicts)
        {
            resp.already_converged = true;
            return Ok(resp);
        }

        if !dry_run {
            write_migration_marker(store, actor, &resp, now_ms)?;
            resp.writes += 1;
        }
        resp.already_converged = resp.writes == 0;
        Ok(resp)
    }
}

fn load_task_and_legacy_nodes(store: &dyn StoreBackend) -> Result<BTreeMap<String, Node>, String> {
    let mut map = BTreeMap::new();
    for n in load_nodes_by_tag_paginated(store, TAG_TASK, &[])? {
        map.insert(n.id.clone(), n);
    }
    for n in load_nodes_by_tag_paginated(store, LEGACY_KIND_TAG, &[])? {
        map.entry(n.id.clone()).or_insert(n);
    }
    Ok(map)
}

fn compute_desired_max_seq(store: &dyn StoreBackend, nodes: &BTreeMap<String, Node>) -> Result<u64, String> {
    let mut max_seq = read_seq_state(store.node_get(TASKS_SEQ_NODE_ID)?.as_ref()).0;
    if let Some(swarm_seq) = store.node_get(LEGACY_SWARM_SEQ_NODE_ID)? {
        if !swarm_seq.deleted {
            let s = swarm_seq
                .body
                .get("max_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            max_seq = max_seq.max(s);
        }
    }
    for id in nodes.keys() {
        if let Some(n) = parse_task_seq(id) {
            max_seq = max_seq.max(n);
        }
    }
    Ok(max_seq)
}

fn seed_tasks_seq(
    store: &dyn StoreBackend,
    actor: &str,
    desired: u64,
    now_ms: i64,
    dry_run: bool,
) -> Result<bool, String> {
    for _ in 0..MAX_CAS_RETRIES {
        let cur = store.node_get(TASKS_SEQ_NODE_ID)?;
        let (cur_max, ver, existing_owner) = read_seq_state(cur.as_ref());
        if cur.as_ref().is_some_and(|n| !n.deleted) && cur_max >= desired {
            return Ok(false);
        }
        if dry_run {
            return Ok(true);
        }
        let target_max = cur_max.max(desired);
        let pre = [Precondition::NodeVersion {
            id: TASKS_SEQ_NODE_ID.to_string(),
            expected: ver,
        }];
        let op = build_seq_put_op(existing_owner.as_deref(), actor, target_max, now_ms);
        match store.commit_as(&Caller::raw(actor), &pre, &[op]) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("tasks:seq seed exceeded CAS retry budget".into())
}

fn is_auto_wrapper_candidate(node: &Node) -> bool {
    if node.deleted || has_tag(&node.tags, TAG_SUPERSEDED) {
        return false;
    }
    node.id.starts_with(LEGACY_WRAPPER_PREFIX_A) || node.id.starts_with(LEGACY_WRAPPER_PREFIX_B)
}

fn collect_live_wrapper_children(
    store: &dyn StoreBackend,
    wid: &str,
    nodes_by_id: &BTreeMap<String, Node>,
) -> Result<Vec<String>, String> {
    let dst = Handle::Node(wid.to_string()).as_str();
    let mut children = BTreeSet::new();
    for kind in [LEGACY_EDGE_STEP_OF, EDGE_KIND_SUBTASK_OF] {
        for e in store.edge_list_kind(None, Some(&dst), Some(kind))? {
            if let Some(cn) = nodes_by_id.get(&e.src) {
                if !cn.deleted && !has_tag(&cn.tags, TAG_SUPERSEDED) {
                    children.insert(e.src);
                }
            }
        }
    }
    Ok(children.into_iter().collect())
}

struct WrapperOpResult {
    wrote: bool,
    edges_normalized: usize,
}

fn effective_legacy_status(node: &Node) -> TaskStatus {
    let raw = status_tags_in(&node.tags).into_iter().next().or_else(|| {
        node.body
            .get("status")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
    });
    match raw.as_deref() {
        Some("shipped") | Some("resolved") => TaskStatus::Done,
        Some("archived") | Some("cancelled") | Some("canceled") => TaskStatus::Archived,
        Some("waiting_on_human") => TaskStatus::NeedsDecision,
        Some("active") => TaskStatus::Todo,
        Some(other) => TaskStatus::parse(other).unwrap_or(TaskStatus::Todo),
        None => TaskStatus::Todo,
    }
}

fn is_live_non_wrapper_task(node: &Node) -> bool {
    !node.deleted
        && !has_tag(&node.tags, TAG_SUPERSEDED)
        && (has_tag(&node.tags, TAG_TASK) || has_tag(&node.tags, LEGACY_KIND_TAG))
}

fn check_active_dep_safe(
    dep_id: &str,
    prereq_id: &str,
    nodes_by_id: &BTreeMap<String, Node>,
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let prereq_done = nodes_by_id
        .get(prereq_id)
        .is_some_and(|n| is_live_non_wrapper_task(n) && effective_legacy_status(n) == TaskStatus::Done);
    if prereq_done {
        return Ok(());
    }
    let prereq_desc = match nodes_by_id.get(prereq_id) {
        Some(n) if is_live_non_wrapper_task(n) => effective_legacy_status(n).as_str().to_string(),
        _ => "missing_or_archived".to_string(),
    };
    let mut visited = BTreeSet::new();
    let mut q = VecDeque::from([dep_id.to_string()]);
    while let Some(cur) = q.pop_front() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        let live_kids: Vec<String> = children_by_parent
            .get(&cur)
            .into_iter()
            .flatten()
            .filter(|k| nodes_by_id.get(*k).is_some_and(is_live_non_wrapper_task))
            .cloned()
            .collect();
        if live_kids.is_empty() {
            if let Some(leaf) = nodes_by_id.get(&cur).filter(|n| is_live_non_wrapper_task(n)) {
                let st = effective_legacy_status(leaf);
                if st.requires_prerequisites_done() {
                    return Err(format!(
                        "leaf '{cur}' in '{st}' cannot depend on unfinished '{prereq_id}' ('{prereq_desc}')"
                    ));
                }
            }
        } else {
            for k in live_kids {
                q.push_back(k);
            }
        }
    }
    Ok(())
}

fn check_active_subtask_safe(
    child_id: &str,
    parent_id: &str,
    nodes_by_id: &BTreeMap<String, Node>,
    parent_of: &BTreeMap<String, String>,
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
    prereqs_of: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let mut chain = vec![parent_id.to_string()];
    chain.extend(ancestors_in(parent_id, parent_of));
    for anc in chain {
        if let Some(rids) = prereqs_of.get(&anc) {
            for rid in rids {
                check_active_dep_safe(child_id, rid, nodes_by_id, children_by_parent)?;
            }
        }
    }
    Ok(())
}

fn archive_orphan_wrapper(
    store: &dyn StoreBackend,
    caller: &Caller,
    wid: &str,
    dry_run: bool,
    conflicts: &mut Vec<TaskMigrateConflict>,
) -> Result<WrapperOpResult, String> {
    let dst = Handle::Node(wid.to_string());
    let dst_str = dst.as_str();
    let incoming_deps = store.edge_list_kind(None, Some(&dst_str), Some(EDGE_KIND_DEPENDS_ON))?;
    let incoming_blocks = store.edge_list_kind(None, Some(&dst_str), Some(LEGACY_EDGE_BLOCKS))?;
    let outgoing_blocks = store.edge_list_kind(Some(wid), None, Some(LEGACY_EDGE_BLOCKS))?;
    let mut cleaned_edges = 0usize;
    for e in &incoming_deps {
        conflicts.push(TaskMigrateConflict {
            node_id: e.src.clone(),
            kind: "orphan_wrapper_dep".into(),
            detail: format!(
                "removed depends_on '{}' -> '{wid}' (0-child orphan wrapper archived)",
                e.src
            ),
        });
        cleaned_edges += 1;
    }
    for e in &incoming_blocks {
        conflicts.push(TaskMigrateConflict {
            node_id: wid.to_string(),
            kind: "orphan_wrapper_dep".into(),
            detail: format!(
                "removed blocks '{}' -> '{wid}' (0-child orphan wrapper archived)",
                e.src
            ),
        });
        cleaned_edges += 1;
    }
    for e in &outgoing_blocks {
        if let Some(target) = parse_node_handle(&e.dst) {
            conflicts.push(TaskMigrateConflict {
                node_id: target.to_string(),
                kind: "orphan_wrapper_dep".into(),
                detail: format!(
                    "removed blocks '{wid}' -> '{target}' (0-child orphan wrapper archived)"
                ),
            });
            cleaned_edges += 1;
        }
    }
    if dry_run {
        return Ok(WrapperOpResult {
            wrote: true,
            edges_normalized: cleaned_edges,
        });
    }
    let actor = caller.principal.as_str();
    for _ in 0..MAX_CAS_RETRIES {
        let Some(latest) = store.node_get(wid)? else {
            return Ok(WrapperOpResult {
                wrote: false,
                edges_normalized: 0,
            });
        };
        if latest.deleted || has_tag(&latest.tags, TAG_SUPERSEDED) {
            return Ok(WrapperOpResult {
                wrote: false,
                edges_normalized: 0,
            });
        }
        let step_edges = store.edge_list_kind(None, Some(&dst_str), Some(LEGACY_EDGE_STEP_OF))?;
        let sub_edges = store.edge_list_kind(None, Some(&dst_str), Some(EDGE_KIND_SUBTASK_OF))?;
        let incoming_deps =
            store.edge_list_kind(None, Some(&dst_str), Some(EDGE_KIND_DEPENDS_ON))?;
        let incoming_blocks =
            store.edge_list_kind(None, Some(&dst_str), Some(LEGACY_EDGE_BLOCKS))?;
        let outgoing_blocks = store.edge_list_kind(Some(wid), None, Some(LEGACY_EDGE_BLOCKS))?;
        let outgoing_deps = store.edge_list_kind(Some(wid), None, Some(EDGE_KIND_DEPENDS_ON))?;

        let mut pre = vec![Precondition::NodeVersion {
            id: wid.to_string(),
            expected: latest.version,
        }];
        let mut ops = Vec::new();
        if !sub_edges.is_empty() || !incoming_deps.is_empty() || !outgoing_deps.is_empty() {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            let (ep_pre, ep_op, _) =
                build_dag_epoch_bump(epoch_node.as_ref(), actor, now_unix_ms());
            pre.push(ep_pre);
            ops.push(ep_op);
        }
        let mut norm_count = 0usize;
        for (kind, list) in [
            (LEGACY_EDGE_STEP_OF, step_edges),
            (EDGE_KIND_SUBTASK_OF, sub_edges),
            (EDGE_KIND_DEPENDS_ON, incoming_deps),
            (LEGACY_EDGE_BLOCKS, incoming_blocks),
        ] {
            for e in list {
                norm_count += 1;
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: e.src,
                    dst: dst.clone(),
                    kind: Some(kind.to_string()),
                });
            }
        }
        for (kind, list) in [
            (LEGACY_EDGE_BLOCKS, outgoing_blocks),
            (EDGE_KIND_DEPENDS_ON, outgoing_deps),
        ] {
            for e in list {
                if let Ok(edst) = Handle::parse(&e.dst) {
                    norm_count += 1;
                    ops.push(CommitOp::DeleteEdge {
                        actor: caller.principal.clone(),
                        src: e.src,
                        dst: edst,
                        kind: Some(kind.to_string()),
                    });
                }
            }
        }
        let mut tags = archived_superseded_tags(&latest.tags);
        tags.sort();
        tags.dedup();
        let mut body = latest.body.clone();
        if let Some(obj) = body.as_object_mut() {
            obj.insert("status".into(), json!(TaskStatus::Archived.as_str()));
            obj.insert(
                "resolution".into(),
                json!(TaskResolution::OrphanWrapper.as_str()),
            );
        }
        stamp_quiet(&mut body, caller.principal.as_str(), latest.version);
        ops.push(CommitOp::PutNode {
            id: Some(wid.to_string()),
            tags,
            owner: OMITTED_ACTOR.to_string(),
            body,
        });
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => {
                return Ok(WrapperOpResult {
                    wrote: true,
                    edges_normalized: norm_count,
                });
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!(
        "archive_orphan_wrapper '{wid}' exceeded CAS retry budget"
    ))
}

struct CollapseWrapperArgs<'a> {
    wid: &'a str,
    child_id: &'a str,
    nodes_by_id: &'a BTreeMap<String, Node>,
    now_ms: i64,
    dry_run: bool,
}

fn collapse_single_child_wrapper(
    store: &dyn StoreBackend,
    caller: &Caller,
    args: CollapseWrapperArgs<'_>,
    conflicts: &mut Vec<TaskMigrateConflict>,
) -> Result<WrapperOpResult, String> {
    let CollapseWrapperArgs {
        wid,
        child_id,
        nodes_by_id,
        now_ms,
        dry_run,
    } = args;
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut parent_of: BTreeMap<String, String> = BTreeMap::new();
    for e in migrate_edges_of_kind(store, EDGE_KIND_SUBTASK_OF)? {
        if let Some(pid) = parse_node_handle(&e.dst) {
            if nodes_by_id.get(&e.src).is_some_and(is_live_non_wrapper_task)
                && nodes_by_id.get(pid).is_some_and(is_live_non_wrapper_task)
            {
                children_by_parent
                    .entry(pid.to_string())
                    .or_default()
                    .insert(e.src.clone());
                parent_of.entry(e.src).or_insert_with(|| pid.to_string());
            }
        }
    }
    let mut prereqs_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in migrate_edges_of_kind(store, EDGE_KIND_DEPENDS_ON)? {
        if let Some(rid) = parse_node_handle(&e.dst) {
            if nodes_by_id.get(&e.src).is_some_and(is_live_non_wrapper_task)
                && nodes_by_id.get(rid).is_some_and(is_live_non_wrapper_task)
            {
                prereqs_of.entry(e.src).or_default().insert(rid.to_string());
            }
        }
    }
    let is_live_other = |id: &str| -> bool {
        id != wid && id != child_id && nodes_by_id.get(id).is_some_and(is_live_non_wrapper_task)
    };

    if dry_run {
        let w_handle_str = Handle::Node(wid.to_string()).as_str();
        let mut count = 1usize;
        for e in store.edge_list_kind(Some(wid), None, Some(EDGE_KIND_DEPENDS_ON))? {
            if let Some(rid) = parse_node_handle(&e.dst) {
                if is_live_other(rid) {
                    count += 1;
                    if let Err(reason) = can_add_depends(child_id, rid, &parent_of, &prereqs_of)
                        .and_then(|()| check_active_dep_safe(child_id, rid, nodes_by_id, &children_by_parent))
                    {
                        conflicts.push(TaskMigrateConflict {
                            node_id: child_id.to_string(),
                            kind: "wrapper_dep_downgraded".into(),
                            detail: format!("wrapper '{wid}' dep '{rid}' -> relates_to: {reason}"),
                        });
                    }
                }
            }
        }
        for e in store.edge_list_kind(None, Some(&w_handle_str), Some(EDGE_KIND_DEPENDS_ON))? {
            if is_live_other(&e.src) {
                count += 1;
                if let Err(reason) = can_add_depends(&e.src, child_id, &parent_of, &prereqs_of)
                    .and_then(|()| check_active_dep_safe(&e.src, child_id, nodes_by_id, &children_by_parent))
                {
                    conflicts.push(TaskMigrateConflict {
                        node_id: e.src.clone(),
                        kind: "wrapper_dep_downgraded".into(),
                        detail: format!(
                            "incoming dep '{}' -> wrapper '{wid}' -> relates_to: {reason}",
                            e.src
                        ),
                    });
                }
            }
        }
        for e in store.edge_list_kind(Some(wid), None, Some(LEGACY_EDGE_BLOCKS))? {
            if let Some(bid) = parse_node_handle(&e.dst) {
                if is_live_other(bid) {
                    count += 1;
                    if let Err(reason) = can_add_depends(bid, child_id, &parent_of, &prereqs_of)
                        .and_then(|()| check_active_dep_safe(bid, child_id, nodes_by_id, &children_by_parent))
                    {
                        conflicts.push(TaskMigrateConflict {
                            node_id: bid.to_string(),
                            kind: "wrapper_dep_downgraded".into(),
                            detail: format!("wrapper '{wid}' blocks '{bid}' -> relates_to: {reason}"),
                        });
                    }
                }
            }
        }
        for e in store.edge_list_kind(None, Some(&w_handle_str), Some(LEGACY_EDGE_BLOCKS))? {
            if is_live_other(&e.src) {
                count += 1;
                if let Err(reason) = can_add_depends(child_id, &e.src, &parent_of, &prereqs_of)
                    .and_then(|()| check_active_dep_safe(child_id, &e.src, nodes_by_id, &children_by_parent))
                {
                    conflicts.push(TaskMigrateConflict {
                        node_id: child_id.to_string(),
                        kind: "wrapper_dep_downgraded".into(),
                        detail: format!("'{}' blocks wrapper '{wid}' -> relates_to: {reason}", e.src),
                    });
                }
            }
        }
        return Ok(WrapperOpResult {
            wrote: true,
            edges_normalized: count,
        });
    }

    let actor = caller.principal.as_str();
    for _ in 0..MAX_CAS_RETRIES {
        let Some(w) = store.node_get(wid)? else {
            return Ok(WrapperOpResult {
                wrote: false,
                edges_normalized: 0,
            });
        };
        if w.deleted || has_tag(&w.tags, TAG_SUPERSEDED) {
            return Ok(WrapperOpResult {
                wrote: false,
                edges_normalized: 0,
            });
        }
        let Some(c) = store.node_get(child_id)? else {
            return archive_orphan_wrapper(store, caller, wid, false, conflicts);
        };
        if c.deleted {
            return archive_orphan_wrapper(store, caller, wid, false, conflicts);
        }

        let mut pre = vec![
            Precondition::NodeVersion {
                id: wid.to_string(),
                expected: w.version,
            },
            Precondition::NodeVersion {
                id: child_id.to_string(),
                expected: c.version,
            },
        ];
        let mut ops = Vec::new();
        let mut norm_count = 0usize;

        // Merge caller tags from wrapper onto child (excluding structural/status/wl tags).
        let mut c_tags = c.tags.clone();
        if !has_tag(&c_tags, TAG_TASK) {
            c_tags.push(TAG_TASK.to_string());
        }
        for raw in &w.tags {
            let Ok(norm) = normalize_tag(raw) else {
                continue;
            };
            if norm == LEGACY_KIND_TAG
                || norm == TAG_TASK
                || norm == TAG_SUPERSEDED
                || norm == TAG_TASK_CONTAINER
                || norm.starts_with(TAG_PREFIX_STATUS)
                || norm.starts_with("wl:")
                || norm == "auto_grouped"
            {
                continue;
            }
            if !has_tag(&c_tags, &norm) {
                c_tags.push(norm);
            }
        }
        c_tags.sort();
        c_tags.dedup();

        let mut c_body = c.body.clone();
        if let Some(c_obj) = c_body.as_object_mut() {
            let c_has_summary = c_obj
                .get("summary")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !c_has_summary {
                if let Some(ws) = w
                    .body
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.ends_with("..."))
                {
                    let trimmed: String = ws.chars().take(MAX_TASK_SUMMARY_CHARS).collect();
                    c_obj.insert("summary".into(), json!(trimmed));
                }
            }
            if c_obj
                .get("goal_id")
                .and_then(Value::as_str)
                .is_some_and(|g| g.trim() == wid)
            {
                c_obj.remove("goal_id");
            }
        }
        stamp_quiet(&mut c_body, caller.principal.as_str(), c.version);
        ops.push(CommitOp::PutNode {
            id: Some(child_id.to_string()),
            tags: c_tags,
            owner: OMITTED_ACTOR.to_string(),
            body: c_body,
        });

        let mut need_epoch = false;
        let existing_c_rel: BTreeSet<String> = store
            .edge_list_kind(Some(child_id), None, Some(EDGE_KIND_RELATES_TO))?
            .into_iter()
            .map(|e| e.dst)
            .collect();
        let existing_c_orig: BTreeSet<String> = store
            .edge_list_kind(Some(child_id), None, Some(EDGE_KIND_DERIVED_FROM))?
            .into_iter()
            .map(|e| e.dst)
            .collect();

        for (kind, existing_dsts) in [
            (EDGE_KIND_DERIVED_FROM, &existing_c_orig),
            (EDGE_KIND_RELATES_TO, &existing_c_rel),
        ] {
            for e in store.edge_list_kind(Some(wid), None, Some(kind))? {
                if parse_node_handle(&e.dst) == Some(child_id) || existing_dsts.contains(&e.dst) {
                    continue;
                }
                if kind == EDGE_KIND_DERIVED_FROM {
                    store.isolate_edge_kind(EDGE_KIND_DERIVED_FROM);
                }
                if let Ok(dst) = Handle::parse(&e.dst) {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: child_id.to_string(),
                        dst,
                        kind: Some(kind.to_string()),
                    });
                }
            }
        }

        let mut placed_deps: BTreeSet<(String, String)> = BTreeSet::new();
        let mut placed_rels: BTreeSet<(String, String)> = BTreeSet::new();
        let mut stage_dep_or_rel = |dep_src: &str,
                                    prereq_dst: &str,
                                    reason_ctx: &str,
                                    ops: &mut Vec<CommitOp>,
                                    need_epoch: &mut bool|
         -> Result<(), String> {
            let safe = can_add_depends(dep_src, prereq_dst, &parent_of, &prereqs_of).and_then(
                |()| check_active_dep_safe(dep_src, prereq_dst, nodes_by_id, &children_by_parent),
            );
            let dst_handle = Handle::Node(prereq_dst.to_string());
            let dst_str = dst_handle.as_str();
            match safe {
                Ok(()) => {
                    let missing = store
                        .edge_list_kind(Some(dep_src), Some(&dst_str), Some(EDGE_KIND_DEPENDS_ON))?
                        .is_empty()
                        && !placed_deps.contains(&(dep_src.to_string(), prereq_dst.to_string()));
                    if missing {
                        *need_epoch = true;
                        placed_deps.insert((dep_src.to_string(), prereq_dst.to_string()));
                        prereqs_of
                            .entry(dep_src.to_string())
                            .or_default()
                            .insert(prereq_dst.to_string());
                        ops.push(CommitOp::PutEdge {
                            actor: caller.principal.clone(),
                            src: dep_src.to_string(),
                            dst: dst_handle,
                            kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
                        });
                    }
                }
                Err(reason) => {
                    conflicts.push(TaskMigrateConflict {
                        node_id: dep_src.to_string(),
                        kind: "wrapper_dep_downgraded".into(),
                        detail: format!("{reason_ctx}: {reason}"),
                    });
                    let missing = store
                        .edge_list_kind(Some(dep_src), Some(&dst_str), Some(EDGE_KIND_RELATES_TO))?
                        .is_empty()
                        && !placed_rels.contains(&(dep_src.to_string(), prereq_dst.to_string()));
                    if missing {
                        placed_rels.insert((dep_src.to_string(), prereq_dst.to_string()));
                        ops.push(CommitOp::PutEdge {
                            actor: caller.principal.clone(),
                            src: dep_src.to_string(),
                            dst: dst_handle,
                            kind: Some(EDGE_KIND_RELATES_TO.to_string()),
                        });
                    }
                }
            }
            Ok(())
        };

        let w_handle = Handle::Node(wid.to_string());
        let w_handle_str = w_handle.as_str();

        for e in store.edge_list_kind(Some(wid), None, Some(EDGE_KIND_DEPENDS_ON))? {
            if let Ok(edst) = Handle::parse(&e.dst) {
                need_epoch = true;
                norm_count += 1;
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: wid.to_string(),
                    dst: edst,
                    kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
                });
            }
            if let Some(rid) = parse_node_handle(&e.dst) {
                if is_live_other(rid) {
                    stage_dep_or_rel(
                        child_id,
                        rid,
                        &format!("wrapper '{wid}' dep '{rid}' converted to relates_to"),
                        &mut ops,
                        &mut need_epoch,
                    )?;
                }
            }
        }
        for e in store.edge_list_kind(None, Some(&w_handle_str), Some(EDGE_KIND_DEPENDS_ON))? {
            need_epoch = true;
            norm_count += 1;
            ops.push(CommitOp::DeleteEdge {
                actor: caller.principal.clone(),
                src: e.src.clone(),
                dst: w_handle.clone(),
                kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
            });
            if is_live_other(&e.src) {
                stage_dep_or_rel(
                    &e.src,
                    child_id,
                    &format!(
                        "incoming dep '{}' -> wrapper '{wid}' converted to relates_to",
                        e.src
                    ),
                    &mut ops,
                    &mut need_epoch,
                )?;
            }
        }
        for e in store.edge_list_kind(Some(wid), None, Some(LEGACY_EDGE_BLOCKS))? {
            if let Ok(edst) = Handle::parse(&e.dst) {
                norm_count += 1;
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: wid.to_string(),
                    dst: edst,
                    kind: Some(LEGACY_EDGE_BLOCKS.to_string()),
                });
            }
            if let Some(bid) = parse_node_handle(&e.dst) {
                if is_live_other(bid) {
                    stage_dep_or_rel(
                        bid,
                        child_id,
                        &format!("wrapper '{wid}' blocks '{bid}' converted to relates_to"),
                        &mut ops,
                        &mut need_epoch,
                    )?;
                }
            }
        }
        for e in store.edge_list_kind(None, Some(&w_handle_str), Some(LEGACY_EDGE_BLOCKS))? {
            norm_count += 1;
            ops.push(CommitOp::DeleteEdge {
                actor: caller.principal.clone(),
                src: e.src.clone(),
                dst: w_handle.clone(),
                kind: Some(LEGACY_EDGE_BLOCKS.to_string()),
            });
            if is_live_other(&e.src) {
                stage_dep_or_rel(
                    child_id,
                    &e.src,
                    &format!("'{}' blocks wrapper '{wid}' converted to relates_to", e.src),
                    &mut ops,
                    &mut need_epoch,
                )?;
            }
        }

        // Delete child's step_of/subtask_of edge to wrapper.
        for e in store.edge_list_kind(Some(child_id), Some(&w_handle_str), Some(LEGACY_EDGE_STEP_OF))? {
            norm_count += 1;
            ops.push(CommitOp::DeleteEdge {
                actor: caller.principal.clone(),
                src: e.src,
                dst: w_handle.clone(),
                kind: Some(LEGACY_EDGE_STEP_OF.to_string()),
            });
        }
        for e in store.edge_list_kind(Some(child_id), Some(&w_handle_str), Some(EDGE_KIND_SUBTASK_OF))? {
            need_epoch = true;
            norm_count += 1;
            ops.push(CommitOp::DeleteEdge {
                actor: caller.principal.clone(),
                src: e.src,
                dst: w_handle.clone(),
                kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
            });
        }

        if need_epoch {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            let (ep_pre, ep_op, _) = build_dag_epoch_bump(epoch_node.as_ref(), actor, now_ms);
            pre.push(ep_pre);
            ops.push(ep_op);
        }

        // Archive wrapper with superseded + resolution="superseded" + superseded_by -> child.
        let mut w_tags = archived_superseded_tags(&w.tags);
        w_tags.sort();
        w_tags.dedup();
        let mut w_body = w.body.clone();
        if let Some(w_obj) = w_body.as_object_mut() {
            w_obj.insert("status".into(), json!(TaskStatus::Archived.as_str()));
            w_obj.insert("resolution".into(), json!(TaskResolution::Superseded.as_str()));
        }
        stamp_quiet(&mut w_body, caller.principal.as_str(), w.version);
        ops.push(CommitOp::PutNode {
            id: Some(wid.to_string()),
            tags: w_tags,
            owner: OMITTED_ACTOR.to_string(),
            body: w_body,
        });
        ops.push(CommitOp::PutEdge {
            actor: caller.principal.clone(),
            src: wid.to_string(),
            dst: Handle::Node(child_id.to_string()),
            kind: Some(EDGE_KIND_SUPERSEDED_BY.to_string()),
        });

        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => {
                return Ok(WrapperOpResult {
                    wrote: true,
                    edges_normalized: norm_count,
                });
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!(
        "collapse_single_child_wrapper '{wid}' -> '{child_id}' exceeded CAS retry budget"
    ))
}

fn archived_superseded_tags(existing: &[String]) -> Vec<String> {
    let mut out: Vec<String> = existing
        .iter()
        .filter(|t| {
            !t.eq_ignore_ascii_case(LEGACY_KIND_TAG)
                && !t.eq_ignore_ascii_case(TAG_TASK_CONTAINER)
                && !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS)
        })
        .cloned()
        .collect();
    for req in [TAG_TASK, TaskStatus::Archived.tag(), TAG_SUPERSEDED] {
        if !has_tag(&out, req) {
            out.push(req.to_string());
        }
    }
    out
}

fn collect_child_counts(
    store: &dyn StoreBackend,
    nodes_by_id: &BTreeMap<String, Node>,
) -> Result<BTreeMap<String, usize>, String> {
    let mut counts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for kind in [LEGACY_EDGE_STEP_OF, EDGE_KIND_SUBTASK_OF] {
        for e in migrate_edges_of_kind(store, kind)? {
            if let Some(pid) = parse_node_handle(&e.dst) {
                if let Some(cn) = nodes_by_id.get(&e.src) {
                    if !cn.deleted && !has_tag(&cn.tags, TAG_SUPERSEDED) {
                        counts.entry(pid.to_string()).or_default().insert(e.src);
                    }
                }
            }
        }
    }
    Ok(counts.into_iter().map(|(k, v)| (k, v.len())).collect())
}

fn collect_existing_subtask_parents(store: &dyn StoreBackend) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for e in migrate_edges_of_kind(store, EDGE_KIND_SUBTASK_OF)? {
        if let Some(pid) = parse_node_handle(&e.dst) {
            map.insert(e.src, pid.to_string());
        }
    }
    Ok(map)
}

struct MigrateNodeOpts {
    has_children: bool,
    already_subtask_container: bool,
    backfill_prose: bool,
    preserve_legacy: bool,
    now_ms: i64,
    dry_run: bool,
}

fn migrate_node_in_place(
    store: &dyn StoreBackend,
    caller: &Caller,
    nid: &str,
    opts: MigrateNodeOpts,
) -> Result<(bool, usize), String> {
    let MigrateNodeOpts {
        has_children, already_subtask_container, backfill_prose, preserve_legacy, now_ms, dry_run,
    } = opts;
    let actor = caller.principal.as_str();
    for _ in 0..MAX_CAS_RETRIES {
        let Some(latest) = store.node_get(nid)? else { return Ok((false, 0)); };
        if latest.deleted { return Ok((false, 0)); }
        let mut new_tags = latest.tags.clone();
        let mut body = latest.body.clone();
        let Some(obj) = body.as_object_mut() else { return Ok((false, 0)); };
        let cf = canonicalize_legacy_change_fields(obj, preserve_legacy);
        if has_tag(&latest.tags, TAG_SUPERSEDED) {
            if cf == 0 { return Ok((false, 0)); }
            if dry_run { return Ok((true, cf)); }
            stamp_quiet(&mut body, actor, latest.version);
            let pre = [Precondition::NodeVersion { id: nid.into(), expected: latest.version }];
            let op = CommitOp::PutNode { id: Some(nid.into()), tags: new_tags, owner: OMITTED_ACTOR.into(), body };
            match store.commit_as(caller, &pre, &[op]) {
                Ok(_) => return Ok((true, cf)),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }

        let was_goal = has_tag(&new_tags, LEGACY_KIND_TAG);
        new_tags.retain(|t| !t.eq_ignore_ascii_case(LEGACY_KIND_TAG));
        if !has_tag(&new_tags, TAG_TASK) {
            new_tags.push(TAG_TASK.to_string());
        }

        // Map legacy status strings and sync `status:<variant>` (preferring body.status on multi-tag ties).
        let st_tags = status_tags_in(&latest.tags);
        let body_st = obj.get("status").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase());
        let raw_status = if st_tags.len() > 1 {
            body_st.filter(|b| st_tags.contains(b)).or_else(|| st_tags.into_iter().next())
        } else {
            st_tags.into_iter().next().or(body_st)
        };

        let mapped_status = match raw_status.as_deref() {
            Some("waiting_on_human") => {
                if !has_open_decision(&Value::Object(obj.clone())) {
                    let q = obj
                        .get("summary")
                        .or_else(|| obj.get("title"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(nid)
                        .chars()
                        .take(MAX_TASK_SUMMARY_CHARS)
                        .collect::<String>();
                    let dec = TaskDecision {
                        id: format!("dec-mig-{}", latest.version),
                        kind: DecisionKind::Question,
                        question: q,
                        why_blocked: None,
                        options: Vec::new(),
                        recommendation: None,
                        decider: None,
                        requested_by: actor.to_string(),
                        requested_at_ms: now_ms,
                        resume_status: TaskStatus::Todo,
                        message_id: None,
                        inbox_id: None,
                    };
                    obj.insert(
                        "decision".into(),
                        serde_json::to_value(&dec).map_err(|e| e.to_string())?,
                    );
                }
                TaskStatus::NeedsDecision
            }
            // Stage shipped parent goals via `todo` so Step 5/6 TaskDag rolls them up to `done`
            // as `store` without tripping ReviewGate's leaf-task approval quorum.
            Some("shipped") | Some("resolved")
                if was_goal && has_children && !is_store_principal(actor) =>
            {
                TaskStatus::Todo
            }
            Some("shipped") | Some("resolved") => TaskStatus::Done,
            Some("archived") => TaskStatus::Archived,
            Some("cancelled") | Some("canceled") => {
                if obj
                    .get("resolution")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    obj.insert("resolution".into(), json!(TaskResolution::Cancelled.as_str()));
                }
                TaskStatus::Archived
            }
            Some("active") => {
                if !has_children && !has_tag(&new_tags, TAG_MANUAL) {
                    new_tags.push(TAG_MANUAL.to_string());
                }
                TaskStatus::Todo
            }
            Some(other) => TaskStatus::parse(other).unwrap_or(TaskStatus::Todo),
            None => {
                if was_goal && !has_children && !has_tag(&new_tags, TAG_MANUAL) {
                    new_tags.push(TAG_MANUAL.to_string());
                }
                TaskStatus::Todo
            }
        };

        // Keep container status untouched when TaskDag is active and node already has live
        // `subtask_of` children (unless archiving or opening a decision); Step 6 rollup reconciles
        // it via TaskDag::on_after.
        let keep_container_status = already_subtask_container
            && !matches!(mapped_status, TaskStatus::Archived | TaskStatus::NeedsDecision);

        if !keep_container_status {
            new_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS));
            new_tags.push(mapped_status.tag().to_string());
            obj.insert("status".into(), json!(mapped_status.as_str()));
        }

        // Move `body.thread_id` pointing into `imp::flywheel` or `[task] ` audit root -> `activity_thread_id`.
        if let Some(tid) = obj
            .get("thread_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        {
            if is_activity_or_audit_thread(store, &tid)? {
                // Keep `thread_id` when already mirrored in `activity_thread_id` so an active
                // flywheel channel hook does not rewrite it back on every pass.
                let mirrored = obj
                    .get("activity_thread_id")
                    .and_then(Value::as_str)
                    .is_some_and(|a| a.trim() == tid);
                if !mirrored {
                    if !obj.contains_key("activity_thread_id") {
                        obj.insert("activity_thread_id".into(), json!(tid));
                    }
                    obj.remove("thread_id");
                }
            }
        }
        if !obj.contains_key("discussion_thread_id") {
            if let Some(otid) = obj
                .get("origin_thread_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                obj.insert("discussion_thread_id".into(), json!(otid));
            }
        }

        // Optional `--backfill-prose-origins`: link only verified existing `message` nodes.
        let mut origin_adds = Vec::new();
        if backfill_prose {
            let existing_origins: BTreeSet<String> = store
                .edge_list_kind(Some(nid), None, Some(EDGE_KIND_DERIVED_FROM))?
                .into_iter()
                .map(|e| e.dst)
                .collect();
            for cand in extract_verified_message_ids(store, obj)? {
                let h = Handle::Node(cand).as_str();
                if !existing_origins.contains(&h) && !origin_adds.contains(&h) {
                    origin_adds.push(h);
                }
            }
        }

        new_tags.sort();
        new_tags.dedup();
        let mut prev_norm = latest.tags.clone();
        prev_norm.sort();
        prev_norm.dedup();

        let body_changed = Value::Object(obj.clone()) != latest.body;
        let tags_changed = new_tags != prev_norm;
        if !body_changed && !tags_changed && origin_adds.is_empty() {
            return Ok((false, 0));
        }
        if dry_run {
            return Ok((true, cf));
        }

        let mut ops = Vec::new();
        if body_changed || tags_changed {
            stamp_quiet(&mut body, actor, latest.version);
            ops.push(CommitOp::PutNode {
                id: Some(nid.to_string()),
                tags: new_tags,
                owner: OMITTED_ACTOR.to_string(),
                body,
            });
        }
        if !origin_adds.is_empty() {
            store.isolate_edge_kind(EDGE_KIND_DERIVED_FROM);
            for dst_str in origin_adds {
                if let Ok(dst) = Handle::parse(&dst_str) {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: nid.to_string(),
                        dst,
                        kind: Some(EDGE_KIND_DERIVED_FROM.to_string()),
                    });
                }
            }
        }
        match store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: nid.to_string(),
                expected: latest.version,
            }],
            &ops,
        ) {
            Ok(_) => return Ok((true, cf)),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!(
        "migrate_node_in_place '{nid}' exceeded CAS retry budget"
    ))
}

fn is_activity_or_audit_thread(store: &dyn StoreBackend, tid: &str) -> Result<bool, String> {
    let Some(n) = store.node_get(tid)? else {
        return Ok(false);
    };
    if n.deleted {
        return Ok(false);
    }
    if has_tag(&n.tags, "flywheel")
        || has_tag(&n.tags, "channel:imp::flywheel")
        || has_tag(&n.tags, "flywheel_task_root")
    {
        return Ok(true);
    }
    if n.body
        .get("channel")
        .and_then(Value::as_str)
        .is_some_and(|c| {
            let t = c.trim();
            t.eq_ignore_ascii_case("flywheel") || t.eq_ignore_ascii_case("imp::flywheel")
        })
    {
        return Ok(true);
    }
    let text = n
        .body
        .get("text")
        .or_else(|| n.body.get("body"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(text.trim_start().starts_with("[task] "))
}

fn extract_verified_message_ids(
    store: &dyn StoreBackend,
    obj: &Map<String, Value>,
) -> Result<Vec<String>, String> {
    let mut ids = BTreeSet::new();
    for field in ["title", "summary", "description"] {
        let Some(text) = obj.get(field).and_then(Value::as_str) else {
            continue;
        };
        for tok in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_') {
            if !(tok.starts_with("msg-") || tok.starts_with("post-")) {
                continue;
            }
            if let Some(n) = store.node_get(tok)? {
                if !n.deleted
                    && (has_tag(&n.tags, TAG_MESSAGE) || has_tag(&n.tags, "chat_message"))
                {
                    ids.insert(n.id);
                }
            }
        }
    }
    Ok(ids.into_iter().collect())
}

#[derive(Default)]
struct EdgeNormResult {
    edges_normalized: usize,
    writes: usize,
}

fn normalize_legacy_edges(
    store: &dyn StoreBackend,
    caller: &Caller,
    nodes_by_id: &BTreeMap<String, Node>,
    now_ms: i64,
    dry_run: bool,
    conflicts: &mut Vec<TaskMigrateConflict>,
) -> Result<(EdgeNormResult, BTreeMap<String, String>), String> {
    let mut out = EdgeNormResult::default();
    let actor = caller.principal.as_str();

    let is_live_task = |id: &str| -> bool {
        nodes_by_id.get(id).is_some_and(|n| {
            !n.deleted
                && !has_tag(&n.tags, TAG_SUPERSEDED)
                && (has_tag(&n.tags, TAG_TASK) || dry_run && has_tag(&n.tags, LEGACY_KIND_TAG))
        })
    };

    // Build in-memory projection of current `subtask_of` and `depends_on` edges for cycle/depth/status checks.
    let mut parent_of: BTreeMap<String, String> = BTreeMap::new();
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in migrate_edges_of_kind(store, EDGE_KIND_SUBTASK_OF)? {
        if let Some(pid) = parse_node_handle(&e.dst) {
            if is_live_task(&e.src) && is_live_task(pid) {
                children_by_parent
                    .entry(pid.to_string())
                    .or_default()
                    .insert(e.src.clone());
                parent_of.entry(e.src).or_insert_with(|| pid.to_string());
            }
        }
    }
    let mut prereqs_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in migrate_edges_of_kind(store, EDGE_KIND_DEPENDS_ON)? {
        if let Some(rid) = parse_node_handle(&e.dst) {
            if is_live_task(&e.src) && is_live_task(rid) {
                prereqs_of.entry(e.src).or_default().insert(rid.to_string());
            }
        }
    }

    // 5a. Convert `step_of` -> `subtask_of` (multi-parent extras -> `relates_to` + conflict).
    let mut step_by_src: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
    for e in migrate_edges_of_kind(store, LEGACY_EDGE_STEP_OF)? {
        step_by_src.entry(e.src.clone()).or_default().push(e);
    }

    for (src, mut edges) in step_by_src {
        edges.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.dst.cmp(&b.dst)));
        // Prefer an explicit `body.goal_id` pin if it matches one of the step_of targets.
        let pinned_goal = nodes_by_id
            .get(&src)
            .and_then(|n| n.body.get("goal_id").and_then(Value::as_str))
            .map(|s| Handle::Node(s.trim().to_string()).as_str());
        if let Some(ref pg) = pinned_goal {
            if let Some(pos) = edges.iter().position(|e| &e.dst == pg) {
                if pos > 0 {
                    let chosen = edges.remove(pos);
                    edges.insert(0, chosen);
                }
            }
        }

        for e in edges {
            let Some(pid) = parse_node_handle(&e.dst).map(str::to_string) else {
                if delete_edge_cas(store, caller, &e, false, now_ms, dry_run)? {
                    out.edges_normalized += 1;
                    out.writes += 1;
                }
                continue;
            };
            if !is_live_task(&src) || !is_live_task(&pid) || src == pid {
                if src == pid {
                    conflicts.push(TaskMigrateConflict {
                        node_id: src.clone(),
                        kind: "self_step_of".into(),
                        detail: format!("dropped self step_of edge '{src}' -> '{pid}'"),
                    });
                }
                if delete_edge_cas(store, caller, &e, false, now_ms, dry_run)? {
                    out.edges_normalized += 1;
                    out.writes += 1;
                }
                continue;
            }

            if let Some(cur_p) = parent_of.get(&src).cloned() {
                if cur_p == pid {
                    if delete_edge_cas(store, caller, &e, false, now_ms, dry_run)? {
                        out.edges_normalized += 1;
                        out.writes += 1;
                    }
                } else {
                    conflicts.push(TaskMigrateConflict {
                        node_id: src.clone(),
                        kind: "multi_parent_step_of".into(),
                        detail: format!(
                            "task '{src}' kept parent '{cur_p}'; extra step_of '{pid}' converted to relates_to"
                        ),
                    });
                    if replace_edge_cas(
                        store,
                        caller,
                        EdgeReplace {
                            old_edge: &e,
                            new_src: &src,
                            new_dst_id: &pid,
                            new_kind: EDGE_KIND_RELATES_TO,
                            bump_epoch: false,
                            now_ms,
                            dry_run,
                        },
                    )? {
                        out.edges_normalized += 1;
                        out.writes += 1;
                    }
                }
                continue;
            }

            if let Err(reason) = can_add_subtask(&src, &pid, &parent_of, &prereqs_of) {
                conflicts.push(TaskMigrateConflict {
                    node_id: src.clone(),
                    kind: "step_of_cycle_or_depth".into(),
                    detail: format!(
                        "step_of '{src}' -> '{pid}' converted to relates_to: {reason}"
                    ),
                });
                if replace_edge_cas(
                    store,
                    caller,
                    EdgeReplace {
                        old_edge: &e,
                        new_src: &src,
                        new_dst_id: &pid,
                        new_kind: EDGE_KIND_RELATES_TO,
                        bump_epoch: false,
                        now_ms,
                        dry_run,
                    },
                )? {
                    out.edges_normalized += 1;
                    out.writes += 1;
                }
                continue;
            }

            if let Err(reason) = check_active_subtask_safe(
                &src,
                &pid,
                nodes_by_id,
                &parent_of,
                &children_by_parent,
                &prereqs_of,
            ) {
                conflicts.push(TaskMigrateConflict {
                    node_id: src.clone(),
                    kind: "active_task_unfinished_prereq".into(),
                    detail: format!(
                        "step_of '{src}' -> '{pid}' converted to relates_to: {reason}"
                    ),
                });
                if replace_edge_cas(
                    store,
                    caller,
                    EdgeReplace {
                        old_edge: &e,
                        new_src: &src,
                        new_dst_id: &pid,
                        new_kind: EDGE_KIND_RELATES_TO,
                        bump_epoch: false,
                        now_ms,
                        dry_run,
                    },
                )? {
                    out.edges_normalized += 1;
                    out.writes += 1;
                }
                continue;
            }

            if replace_edge_cas(
                store,
                caller,
                EdgeReplace {
                    old_edge: &e,
                    new_src: &src,
                    new_dst_id: &pid,
                    new_kind: EDGE_KIND_SUBTASK_OF,
                    bump_epoch: true,
                    now_ms,
                    dry_run,
                },
            )? {
                children_by_parent
                    .entry(pid.clone())
                    .or_default()
                    .insert(src.clone());
                parent_of.insert(src.clone(), pid);
                out.edges_normalized += 1;
                out.writes += 1;
            }
        }
    }

    // 5b. Convert `A --blocks--> node:B` -> `B --depends_on--> node:A`.
    // Downgrade invalid/cycle/unfinished `blocks` edges to `relates_to` before promoting valid
    // `depends_on` edges so live `blocks`-aware `TaskDag` hooks never observe a sibling un-migrated
    // unfinished `blocks` edge on the same target.
    let mut blocks_edges = migrate_edges_of_kind(store, LEGACY_EDGE_BLOCKS)?;
    let mut deferred_depends: Vec<(Edge, String, String)> = Vec::new();
    blocks_edges.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.src.cmp(&b.src)));
    for e in blocks_edges {
        let a_id = e.src.clone();
        let Some(b_id) = parse_node_handle(&e.dst).map(str::to_string) else {
            if delete_edge_cas(store, caller, &e, false, now_ms, dry_run)? {
                out.edges_normalized += 1;
                out.writes += 1;
            }
            continue;
        };
        if !is_live_task(&a_id) || !is_live_task(&b_id) || a_id == b_id {
            if a_id == b_id {
                conflicts.push(TaskMigrateConflict {
                    node_id: a_id.clone(),
                    kind: "self_blocks".into(),
                    detail: format!("dropped self blocks edge '{a_id}' -> '{b_id}'"),
                });
            }
            if delete_edge_cas(store, caller, &e, false, now_ms, dry_run)? {
                out.edges_normalized += 1;
                out.writes += 1;
            }
            continue;
        }
        if prereqs_of.get(&b_id).is_some_and(|s| s.contains(&a_id)) {
            if delete_edge_cas(store, caller, &e, false, now_ms, dry_run)? {
                out.edges_normalized += 1;
                out.writes += 1;
            }
            continue;
        }
        if let Err(reason) = can_add_depends(&b_id, &a_id, &parent_of, &prereqs_of) {
            conflicts.push(TaskMigrateConflict {
                node_id: b_id.clone(),
                kind: "blocks_cycle_or_cross_axis".into(),
                detail: format!(
                    "blocks '{a_id}' -> '{b_id}' converted to relates_to: {reason}"
                ),
            });
            if replace_edge_cas(
                store,
                caller,
                EdgeReplace {
                    old_edge: &e,
                    new_src: &b_id,
                    new_dst_id: &a_id,
                    new_kind: EDGE_KIND_RELATES_TO,
                    bump_epoch: false,
                    now_ms,
                    dry_run,
                },
            )? {
                out.edges_normalized += 1;
                out.writes += 1;
            }
            continue;
        }

        if let Err(reason) = check_active_dep_safe(&b_id, &a_id, nodes_by_id, &children_by_parent) {
            conflicts.push(TaskMigrateConflict {
                node_id: b_id.clone(),
                kind: "active_task_unfinished_prereq".into(),
                detail: format!(
                    "blocks '{a_id}' -> '{b_id}' converted to relates_to: {reason}"
                ),
            });
            if replace_edge_cas(
                store,
                caller,
                EdgeReplace {
                    old_edge: &e,
                    new_src: &b_id,
                    new_dst_id: &a_id,
                    new_kind: EDGE_KIND_RELATES_TO,
                    bump_epoch: false,
                    now_ms,
                    dry_run,
                },
            )? {
                out.edges_normalized += 1;
                out.writes += 1;
            }
            continue;
        }

        prereqs_of.entry(b_id.clone()).or_default().insert(a_id.clone());
        deferred_depends.push((e, b_id, a_id));
    }
    for (e, b_id, a_id) in deferred_depends {
        if replace_edge_cas(
            store,
            caller,
            EdgeReplace {
                old_edge: &e,
                new_src: &b_id,
                new_dst_id: &a_id,
                new_kind: EDGE_KIND_DEPENDS_ON,
                bump_epoch: true,
                now_ms,
                dry_run,
            },
        )? {
            out.edges_normalized += 1;
            out.writes += 1;
        }
    }
    let _ = actor;
    Ok((out, parent_of))
}

fn delete_edge_cas(
    store: &dyn StoreBackend,
    caller: &Caller,
    edge: &Edge,
    bump_epoch: bool,
    now_ms: i64,
    dry_run: bool,
) -> Result<bool, String> {
    if dry_run {
        return Ok(true);
    }
    let Ok(dst) = Handle::parse(&edge.dst) else {
        return Ok(false);
    };
    let actor = caller.principal.as_str();
    for _ in 0..MAX_CAS_RETRIES {
        let mut pre = Vec::new();
        let mut ops = vec![CommitOp::DeleteEdge {
            actor: caller.principal.clone(),
            src: edge.src.clone(),
            dst: dst.clone(),
            kind: Some(edge.kind.clone()),
        }];
        if bump_epoch {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            let (ep_pre, ep_op, _) = build_dag_epoch_bump(epoch_node.as_ref(), actor, now_ms);
            pre.push(ep_pre);
            ops.push(ep_op);
        }
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("delete_edge_cas exceeded CAS retry budget".into())
}

struct EdgeReplace<'a> {
    old_edge: &'a Edge,
    new_src: &'a str,
    new_dst_id: &'a str,
    new_kind: &'a str,
    bump_epoch: bool,
    now_ms: i64,
    dry_run: bool,
}

fn replace_edge_cas(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: EdgeReplace<'_>,
) -> Result<bool, String> {
    let EdgeReplace {
        old_edge,
        new_src,
        new_dst_id,
        new_kind,
        bump_epoch,
        now_ms,
        dry_run,
    } = req;
    if dry_run {
        return Ok(true);
    }
    let Ok(old_dst) = Handle::parse(&old_edge.dst) else {
        return Ok(false);
    };
    let actor = caller.principal.as_str();
    for _ in 0..MAX_CAS_RETRIES {
        let mut pre = Vec::new();
        let mut ops = vec![
            CommitOp::DeleteEdge {
                actor: caller.principal.clone(),
                src: old_edge.src.clone(),
                dst: old_dst.clone(),
                kind: Some(old_edge.kind.clone()),
            },
            CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: new_src.to_string(),
                dst: Handle::Node(new_dst_id.to_string()),
                kind: Some(new_kind.to_string()),
            },
        ];
        if bump_epoch {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            let (ep_pre, ep_op, _) = build_dag_epoch_bump(epoch_node.as_ref(), actor, now_ms);
            pre.push(ep_pre);
            ops.push(ep_op);
        }
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!(
        "replace_edge_cas '{new_src}' --{new_kind}--> '{new_dst_id}' exceeded CAS retry budget"
    ))
}

fn ancestors_in(id: &str, parent_of: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::from([id.to_string()]);
    let mut cur = id.to_string();
    for _ in 0..=MAX_TASK_DEPTH {
        let Some(p) = parent_of.get(&cur) else {
            break;
        };
        if !seen.insert(p.clone()) {
            break;
        }
        out.push(p.clone());
        cur = p.clone();
    }
    out
}

fn subtree_in(root: &str, parent_of: &BTreeMap<String, String>) -> (BTreeSet<String>, usize) {
    let mut children_by_parent: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (c, p) in parent_of {
        children_by_parent.entry(p.as_str()).or_default().push(c.as_str());
    }
    let mut nodes = BTreeSet::from([root.to_string()]);
    let mut q = VecDeque::from([(root.to_string(), 0usize)]);
    let mut max_d = 0usize;
    while let Some((cur, d)) = q.pop_front() {
        max_d = max_d.max(d);
        if let Some(ch) = children_by_parent.get(cur.as_str()) {
            for &c in ch {
                if nodes.insert(c.to_string()) {
                    q.push_back((c.to_string(), d + 1));
                }
            }
        }
    }
    (nodes, max_d)
}

fn wait_for_reaches_any(
    starts: &[String],
    targets: &BTreeSet<String>,
    parent_of: &BTreeMap<String, String>,
    prereqs_of: &BTreeMap<String, BTreeSet<String>>,
) -> Option<String> {
    let mut children_by_parent: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (c, p) in parent_of {
        children_by_parent.entry(p.as_str()).or_default().push(c.as_str());
    }
    let mut visited = BTreeSet::new();
    let mut q = VecDeque::new();
    for s in starts {
        if targets.contains(s) {
            return Some(s.clone());
        }
        if visited.insert(s.clone()) {
            q.push_back(s.clone());
        }
    }
    while let Some(cur) = q.pop_front() {
        let mut nexts = Vec::new();
        if let Some(rs) = prereqs_of.get(&cur) {
            nexts.extend(rs.iter().cloned());
        }
        if let Some(ch) = children_by_parent.get(cur.as_str()) {
            for &c in ch {
                nexts.push(c.to_string());
            }
        }
        for n in nexts {
            if targets.contains(&n) {
                return Some(n);
            }
            if visited.insert(n.clone()) {
                q.push_back(n);
            }
        }
    }
    None
}

fn can_add_subtask(
    child: &str,
    parent: &str,
    parent_of: &BTreeMap<String, String>,
    prereqs_of: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let anc = ancestors_in(parent, parent_of);
    if parent == child || anc.iter().any(|a| a == child) {
        return Err(format!("subtask_of cycle between '{child}' and '{parent}'"));
    }
    let (subtree, sub_depth) = subtree_in(child, parent_of);
    let total_depth = anc.len() + 1 + sub_depth;
    if total_depth > MAX_TASK_DEPTH {
        return Err(format!("containment depth {total_depth} exceeds {MAX_TASK_DEPTH}"));
    }
    let mut anc_plus_parent: BTreeSet<String> = anc.into_iter().collect();
    anc_plus_parent.insert(parent.to_string());
    for x in &subtree {
        if let Some(rs) = prereqs_of.get(x) {
            if rs.iter().any(|r| anc_plus_parent.contains(r)) {
                return Err(format!("descendant '{x}' depends_on ancestor"));
            }
        }
    }
    let mut anc_prereqs = Vec::new();
    for a in &anc_plus_parent {
        if let Some(rs) = prereqs_of.get(a) {
            if rs.iter().any(|r| subtree.contains(r)) {
                return Err(format!("ancestor '{a}' depends_on descendant"));
            }
            anc_prereqs.extend(rs.iter().cloned());
        }
    }
    let parent_set = BTreeSet::from([parent.to_string()]);
    if wait_for_reaches_any(&[child.to_string()], &parent_set, parent_of, prereqs_of).is_some() {
        return Err(format!("wait-for deadlock '{child}' -> '{parent}'"));
    }
    if let Some(hit) = wait_for_reaches_any(&anc_prereqs, &subtree, parent_of, prereqs_of) {
        return Err(format!("inherited ancestor deadlock reaching '{hit}'"));
    }
    Ok(())
}

fn can_add_depends(
    dep: &str,
    prereq: &str,
    parent_of: &BTreeMap<String, String>,
    prereqs_of: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let anc: BTreeSet<String> = ancestors_in(dep, parent_of).into_iter().collect();
    if anc.contains(prereq) {
        return Err(format!("'{dep}' cannot depend_on ancestor '{prereq}'"));
    }
    let (dep_subtree, _) = subtree_in(dep, parent_of);
    if dep_subtree.contains(prereq) {
        return Err(format!("'{dep}' cannot depend_on descendant '{prereq}'"));
    }
    if let Some(hit) =
        wait_for_reaches_any(&[prereq.to_string()], &dep_subtree, parent_of, prereqs_of)
    {
        return Err(format!("depends_on cycle '{dep}' -> '{prereq}' reaches '{hit}'"));
    }
    Ok(())
}

fn audit_existing_cycles(
    store: &dyn StoreBackend,
    nodes_by_id: &BTreeMap<String, Node>,
    conflicts: &mut Vec<TaskMigrateConflict>,
) -> Result<(), String> {
    let mut prereqs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in migrate_edges_of_kind(store, EDGE_KIND_DEPENDS_ON)? {
        if let Some(rid) = parse_node_handle(&e.dst) {
            if nodes_by_id.contains_key(&e.src) && nodes_by_id.contains_key(rid) {
                prereqs.entry(e.src).or_default().insert(rid.to_string());
            }
        }
    }
    for src in prereqs.keys() {
        let mut seen = BTreeSet::new();
        let mut q = VecDeque::new();
        if let Some(rs) = prereqs.get(src) {
            for r in rs {
                if seen.insert(r.clone()) {
                    q.push_back(r.clone());
                }
            }
        }
        while let Some(cur) = q.pop_front() {
            if &cur == src {
                conflicts.push(TaskMigrateConflict {
                    node_id: src.clone(),
                    kind: "existing_depends_on_cycle".into(),
                    detail: format!("pre-existing depends_on cycle involving '{src}'"),
                });
                break;
            }
            if let Some(nexts) = prereqs.get(&cur) {
                for n in nexts {
                    if seen.insert(n.clone()) {
                        q.push_back(n.clone());
                    }
                }
            }
        }
    }
    Ok(())
}

fn ensure_dag_epoch_initialized(
    store: &dyn StoreBackend,
    actor: &str,
    now_ms: i64,
    dry_run: bool,
) -> Result<bool, String> {
    for _ in 0..MAX_CAS_RETRIES {
        let cur = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
        let (ep, _, _) = read_dag_epoch_state(cur.as_ref());
        if cur.as_ref().is_some_and(|n| !n.deleted) && ep >= 1 {
            return Ok(false);
        }
        if dry_run {
            return Ok(true);
        }
        let (pre, op, _) = build_dag_epoch_bump(cur.as_ref(), actor, now_ms);
        match store.commit_as(&Caller::raw(actor), &[pre], &[op]) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("ensure_dag_epoch_initialized exceeded CAS retry budget".into())
}

fn recompute_container_rollups(
    store: &dyn StoreBackend,
    caller: &Caller,
    dry_run: bool,
    now_ms: i64,
    dry_parents: Option<&BTreeMap<String, String>>,
    rollups_updated: &mut usize,
) -> Result<usize, String> {
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut parent_by_child: BTreeMap<String, String> = BTreeMap::new();
    let node_eligible = |n: &Node| -> bool {
        if dry_parents.is_some() {
            is_live_non_wrapper_task(n)
        } else {
            !n.deleted && has_tag(&n.tags, TAG_TASK)
        }
    };
    if let Some(pmap) = dry_parents {
        for (cid, pid) in pmap {
            if let (Some(cn), Some(pn)) = (store.node_get(cid)?, store.node_get(pid)?) {
                if node_eligible(&cn) && node_eligible(&pn) {
                    children_by_parent
                        .entry(pid.clone())
                        .or_default()
                        .insert(cid.clone());
                    parent_by_child.entry(cid.clone()).or_insert_with(|| pid.clone());
                }
            }
        }
    } else {
        for e in migrate_edges_of_kind(store, EDGE_KIND_SUBTASK_OF)? {
            if let Some(pid) = parse_node_handle(&e.dst) {
                if let (Some(cn), Some(pn)) = (store.node_get(&e.src)?, store.node_get(pid)?) {
                    if node_eligible(&cn) && node_eligible(&pn) {
                        children_by_parent
                            .entry(pid.to_string())
                            .or_default()
                            .insert(e.src.clone());
                        parent_by_child.entry(e.src).or_insert_with(|| pid.to_string());
                    }
                }
            }
        }
    }

    if children_by_parent.is_empty() {
        return Ok(0);
    }

    let mut depth_buckets: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for pid in children_by_parent.keys() {
        let d = ancestors_in(pid, &parent_by_child).len();
        depth_buckets.entry(d).or_default().insert(pid.clone());
    }

    let mut writes = 0usize;
    let mut staged_statuses: BTreeMap<String, TaskStatus> = BTreeMap::new();
    for (_d, ids) in depth_buckets.into_iter().rev() {
        for pid in ids {
            let Some(pnode) = store.node_get(&pid)? else {
                continue;
            };
            if !node_eligible(&pnode) {
                continue;
            }
            let (want_status, want_rollup) = compute_store_container_rollup(
                store,
                &pid,
                &pnode,
                &children_by_parent,
                &staged_statuses,
                dry_parents.is_some(),
            )?;
            staged_statuses.insert(pid.clone(), want_status);

            let cur_status = if dry_parents.is_some() {
                effective_legacy_status(&pnode)
            } else {
                status_of_node(&pnode)
            };
            let has_container_tag = has_tag(&pnode.tags, TAG_TASK_CONTAINER);
            let cur_rollup = pnode
                .body
                .get("rollup")
                .and_then(|v| serde_json::from_value::<TaskRollup>(v.clone()).ok());
            if has_container_tag
                && cur_status == want_status
                && cur_rollup.as_ref() == Some(&want_rollup)
            {
                continue;
            }
            *rollups_updated += 1;
            if dry_run {
                writes += 1;
                continue;
            }

            // First trigger TaskDag::on_after via a benign touch on the container (if TaskDag is
            // installed, its `store` callback commits `task:container` + `body.rollup` + status).
            let mut touched = false;
            for _ in 0..MAX_CAS_RETRIES {
                let Some(latest) = store.node_get(&pid)? else {
                    break;
                };
                let mut tbody = latest.body.clone();
                if let Some(obj) = tbody.as_object_mut() {
                    obj.insert("migrated_at_ms".into(), json!(now_ms));
                }
                stamp_quiet(&mut tbody, caller.principal.as_str(), latest.version);
                match store.commit_as(
                    caller,
                    &[Precondition::NodeVersion {
                        id: pid.clone(),
                        expected: latest.version,
                    }],
                    &[CommitOp::PutNode {
                        id: Some(pid.clone()),
                        tags: latest.tags,
                        owner: OMITTED_ACTOR.to_string(),
                        body: tbody,
                    }],
                ) {
                    Ok(_) => {
                        touched = true;
                        writes += 1;
                        break;
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(e) => return Err(e.to_string()),
                }
            }

            if !touched {
                continue;
            }
            // If TaskDag is not active on this Store (e.g. bare Store unit test), write rollup directly.
            let Some(after) = store.node_get(&pid)? else {
                continue;
            };
            let after_rollup = after
                .body
                .get("rollup")
                .and_then(|v| serde_json::from_value::<TaskRollup>(v.clone()).ok());
            if !has_tag(&after.tags, TAG_TASK_CONTAINER)
                || status_of_node(&after) != want_status
                || after_rollup.as_ref() != Some(&want_rollup)
            {
                for _ in 0..MAX_CAS_RETRIES {
                    let Some(latest) = store.node_get(&pid)? else {
                        break;
                    };
                    let mut ntags: Vec<String> = latest
                        .tags
                        .iter()
                        .filter(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS))
                        .cloned()
                        .collect();
                    ntags.push(want_status.tag().to_string());
                    if !has_tag(&ntags, TAG_TASK_CONTAINER) {
                        ntags.push(TAG_TASK_CONTAINER.to_string());
                    }
                    ntags.sort();
                    ntags.dedup();
                    let mut nbody = latest.body.clone();
                    if let Some(obj) = nbody.as_object_mut() {
                        obj.insert("status".into(), json!(want_status.as_str()));
                        obj.insert(
                            "rollup".into(),
                            serde_json::to_value(&want_rollup).map_err(|e| e.to_string())?,
                        );
                    }
                    stamp_quiet(&mut nbody, caller.principal.as_str(), latest.version);
                    match store.commit_as(
                        caller,
                        &[Precondition::NodeVersion {
                            id: pid.clone(),
                            expected: latest.version,
                        }],
                        &[CommitOp::PutNode {
                            id: Some(pid.clone()),
                            tags: ntags,
                            owner: OMITTED_ACTOR.to_string(),
                            body: nbody,
                        }],
                    ) {
                        Ok(_) => {
                            writes += 1;
                            break;
                        }
                        Err(CommitError::PreconditionFailed(_)) => continue,
                        Err(e) => return Err(e.to_string()),
                    }
                }
            }
        }
    }
    Ok(writes)
}

#[derive(Default)]
struct StoreSubtreeMetrics {
    leaf_counts: BTreeMap<String, u64>,
    leaf_done: u64,
    leaf_total: u64,
    active_leaves: u64,
    descendant_decisions: u64,
    frontier: Vec<FrontierSummary>,
}

fn collect_store_subtree_metrics(
    store: &dyn StoreBackend,
    container_id: &str,
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
    visited: &mut BTreeSet<String>,
    staged_statuses: &BTreeMap<String, TaskStatus>,
    use_legacy_status: bool,
) -> Result<StoreSubtreeMetrics, String> {
    let mut metrics = StoreSubtreeMetrics::default();
    let mut children = Vec::new();
    for cid in children_by_parent
        .get(container_id)
        .into_iter()
        .flatten()
    {
        if let Some(cn) = store.node_get(cid)? {
            let ok = if use_legacy_status {
                is_live_non_wrapper_task(&cn)
            } else {
                !cn.deleted && has_tag(&cn.tags, TAG_TASK)
            };
            if ok {
                children.push(cn);
            }
        }
    }
    children.sort_by(|a, b| a.id.cmp(&b.id));
    for child in children {
        let st = staged_statuses.get(&child.id).copied().unwrap_or_else(|| {
            if use_legacy_status {
                effective_legacy_status(&child)
            } else {
                status_of_node(&child)
            }
        });
        if st == TaskStatus::Archived {
            continue;
        }
        if !visited.insert(child.id.clone()) {
            continue;
        }
        let has_live_grandchildren = children_by_parent
            .get(&child.id)
            .is_some_and(|s| !s.is_empty());
        if has_live_grandchildren {
            if has_open_decision(&child.body) {
                metrics.descendant_decisions += 1;
            }
            let sub = collect_store_subtree_metrics(
                store,
                &child.id,
                children_by_parent,
                visited,
                staged_statuses,
                use_legacy_status,
            )?;
            for (k, v) in sub.leaf_counts {
                *metrics.leaf_counts.entry(k).or_insert(0) += v;
            }
            metrics.leaf_done += sub.leaf_done;
            metrics.leaf_total += sub.leaf_total;
            metrics.active_leaves += sub.active_leaves;
            metrics.descendant_decisions += sub.descendant_decisions;
            for f in sub.frontier {
                if metrics.frontier.len() < MAX_FRONTIER_ITEMS {
                    metrics.frontier.push(f);
                }
            }
        } else {
            *metrics
                .leaf_counts
                .entry(st.as_str().to_string())
                .or_insert(0) += 1;
            metrics.leaf_total += 1;
            if st == TaskStatus::Done {
                metrics.leaf_done += 1;
            }
            if st.is_active() {
                metrics.active_leaves += 1;
            }
            if st == TaskStatus::NeedsDecision || has_open_decision(&child.body) {
                metrics.descendant_decisions += 1;
            }
            if (st.is_active() || st == TaskStatus::NeedsDecision)
                && metrics.frontier.len() < MAX_FRONTIER_ITEMS
            {
                metrics.frontier.push(FrontierSummary {
                    id: child.id.clone(),
                    title: child
                        .body
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(&child.id)
                        .to_string(),
                    status: st,
                    active_form: child
                        .body
                        .get("active_form")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string),
                });
            }
        }
    }
    Ok(metrics)
}

fn compute_store_container_rollup(
    store: &dyn StoreBackend,
    pid: &str,
    pnode: &Node,
    children_by_parent: &BTreeMap<String, BTreeSet<String>>,
    staged_statuses: &BTreeMap<String, TaskStatus>,
    use_legacy_status: bool,
) -> Result<(TaskStatus, TaskRollup), String> {
    let mut direct_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut active_children = Vec::new();
    for cid in children_by_parent.get(pid).into_iter().flatten() {
        if let Some(cn) = store.node_get(cid)? {
            let ok = if use_legacy_status {
                is_live_non_wrapper_task(&cn)
            } else {
                !cn.deleted && has_tag(&cn.tags, TAG_TASK)
            };
            if ok {
                let st = staged_statuses.get(&cn.id).copied().unwrap_or_else(|| {
                    if use_legacy_status {
                        effective_legacy_status(&cn)
                    } else {
                        status_of_node(&cn)
                    }
                });
                if st != TaskStatus::Archived {
                    *direct_counts.entry(st.as_str().to_string()).or_insert(0) += 1;
                    active_children.push(st);
                }
            }
        }
    }
    let own_decision = has_open_decision(&pnode.body);
    let prev_st = if use_legacy_status {
        effective_legacy_status(pnode)
    } else {
        status_of_node(pnode)
    };
    let want_status = if prev_st == TaskStatus::Archived
        && (active_children.is_empty() || active_children.iter().all(|s| s.is_terminal()))
    {
        TaskStatus::Archived
    } else {
        compute_container_status(own_decision, &active_children)
    };
    let mut visited = BTreeSet::from([pid.to_string()]);
    let metrics = collect_store_subtree_metrics(
        store,
        pid,
        children_by_parent,
        &mut visited,
        staged_statuses,
        use_legacy_status,
    )?;
    let want_rollup = TaskRollup {
        direct_counts,
        leaf_counts: metrics.leaf_counts,
        leaf_done: metrics.leaf_done,
        leaf_total: metrics.leaf_total,
        active_leaves: metrics.active_leaves,
        live: metrics.active_leaves > 0,
        own_decision,
        descendant_decisions: metrics.descendant_decisions,
        frontier: metrics.frontier,
    };
    Ok((want_status, want_rollup))
}

fn write_migration_marker(
    store: &dyn StoreBackend,
    actor: &str,
    resp: &TaskMigrateResp,
    now_ms: i64,
) -> Result<(), String> {
    for _ in 0..MAX_CAS_RETRIES {
        let cur = store.node_get(TASKS_MIGRATION_V1_NODE_ID)?;
        let ver = cur.as_ref().filter(|n| !n.deleted).map_or(0, |n| n.version);
        let owner = if cur.as_ref().is_some_and(|n| !n.deleted && !n.owner.trim().is_empty()) {
            OMITTED_ACTOR.to_string()
        } else {
            actor.to_string()
        };
        let pre = [Precondition::NodeVersion {
            id: TASKS_MIGRATION_V1_NODE_ID.to_string(),
            expected: ver,
        }];
        let op = CommitOp::PutNode {
            id: Some(TASKS_MIGRATION_V1_NODE_ID.to_string()),
            tags: vec![crate::types::TAG_TASK_MIGRATION.to_string(), TAG_STATE.to_string()],
            owner,
            body: json!({
                "version": 1,
                "migrated_at_ms": now_ms,
                "max_seq": resp.max_seq,
                "conflicts": resp.conflicts,
            }),
        };
        match store.commit_as(&Caller::raw(actor), &pre, &[op]) {
            Ok(_) => return Ok(()),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("write_migration_marker exceeded CAS retry budget".into())
}

//! `task_organize`: hybrid bottom-up clustering (`OrganizeMode::Hybrid | ProposeOnly | Off`),
//! `task_proposal` lifecycle (`accept` / `dismiss` with `grouping_exclusions`), and `cron.tick`
//! sweep (`specs/tasks.md`).

use crate::badge::{edge_list_kind_or_bounded, load_active_tasks, load_nodes_by_tag_paginated};
use crate::config::{TaskOrganizeConfig, OrganizeMode};
use crate::dag::format_commit_err;
use crate::engine::now_unix_ms;
use crate::pulse::proposal_pulse_signal;
use crate::types::{
    build_dag_epoch_bump, build_seq_put_op, clean_single_line, has_tag, is_container_node,
    read_dag_epoch_state, read_seq_state, strip_managed_caller_tags, TaskGrouping,
    TaskOrganizeAction, TaskOrganizeReq, TaskStatus, EDGE_KIND_SUBTASK_OF, EVENT_CRON_TICK,
    EVENT_TASK_GROUPED, EVENT_TASK_PROPOSAL_CREATED, MAX_GROUPING_EXCLUSIONS,
    MAX_TASK_TITLE_CHARS, TAG_AUTO_GROUPED, TAG_MANUAL, TAG_PREFIX_AREA, TAG_PREFIX_PRIORITY,
    TAG_SUPERSEDED, TAG_TASK, TAG_TASK_PROPOSAL, TASKS_DAG_EPOCH_NODE_ID, TASKS_SEQ_NODE_ID,
    TASK_ORGANIZE_NAME,
};
use impromptu_core::state::{
    Caller, CommitError, CommitOp, Handle, Node, Precondition, StoreBackend, StoreBackendExt,
    OMITTED_ACTOR,
};
use impromptu_core::{annotate_contract_with_lifecycle, Context, Event, Func, Input, Output, Plugin};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OrganizeCluster {
    pub title: String,
    pub rule: String,
    pub fingerprint: String,
    pub score: f64,
    pub auto_group: bool,
    pub member_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OrganizePlan {
    pub dag_epoch: u64,
    pub dag_epoch_version: u64,
    pub clusters: Vec<OrganizeCluster>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskOrganizeResp {
    pub action: TaskOrganizeAction,
    pub dry_run: bool,
    pub clusters: Vec<OrganizeCluster>,
    pub created_containers: Vec<String>,
    pub created_proposals: Vec<String>,
    pub grouped_tasks: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_proposal_id: Option<String>,
}

fn title_tokens(title: &str) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "from", "into", "that", "this", "add", "fix", "update",
    ];
    title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() >= 3 && !STOP.contains(&s.as_str()))
        .collect()
}

fn title_prefix(title: &str) -> Option<String> {
    let (p, _) = title.split_once(':')?;
    let clean = p.trim().to_ascii_lowercase();
    (!clean.is_empty()
        && clean.len() <= 24
        && clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    .then_some(clean)
}

fn feature_set(node: &Node) -> BTreeSet<String> {
    let mut feats = BTreeSet::new();
    let title = node.body.get("title").and_then(Value::as_str).unwrap_or("");
    for tok in title_tokens(title) {
        feats.insert(format!("tok:{tok}"));
    }
    if let Some(pref) = title_prefix(title) {
        feats.insert(format!("pref:{pref}"));
    }
    if let Ok(user_tags) = strip_managed_caller_tags(&node.tags) {
        for t in user_tags {
            feats.insert(format!("tag:{t}"));
        }
    }
    for t in &node.tags {
        if let Some(area) = t.strip_prefix(TAG_PREFIX_AREA) {
            feats.insert(format!("area:{area}"));
        }
    }
    feats
}

fn exclusions_of(node: &Node) -> BTreeSet<String> {
    node.body
        .get("grouping_exclusions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn pair_similarity(a: &Node, fa: &BTreeSet<String>, b: &Node, fb: &BTreeSet<String>) -> f64 {
    if exclusions_of(a).contains(&b.id) || exclusions_of(b).contains(&a.id) {
        return 0.0;
    }
    if fa.is_empty() || fb.is_empty() {
        return 0.0;
    }
    let inter = fa.intersection(fb).count() as f64;
    let union = fa.union(fb).count() as f64;
    if union == 0.0 {
        return 0.0;
    }
    let mut sim = inter / union;
    // Strong structural signal boost when two tasks share an area:* tag or prefix: token.
    let shared_strong = fa
        .intersection(fb)
        .any(|f| f.starts_with("area:") || f.starts_with("pref:"));
    if shared_strong {
        sim = (sim + 0.35).min(1.0);
    }
    sim
}

fn cluster_fingerprint(ids: &[String]) -> String {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.join(",")
}

fn cluster_title(nodes: &[&Node]) -> String {
    let mut freq: BTreeMap<String, usize> = BTreeMap::new();
    for n in nodes {
        let title = n.body.get("title").and_then(Value::as_str).unwrap_or("");
        if let Some(p) = title_prefix(title) {
            *freq.entry(p).or_insert(0) += 3;
        }
        for t in &n.tags {
            if let Some(area) = t.strip_prefix(TAG_PREFIX_AREA) {
                *freq.entry(area.to_string()).or_insert(0) += 3;
            }
        }
        for tok in title_tokens(title) {
            *freq.entry(tok).or_insert(0) += 1;
        }
    }
    let best = freq
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(k, _)| k)
        .unwrap_or_else(|| "grouped".to_string());
    format!("{best} tasks")
}

pub struct TaskOrganizePlanner;

impl TaskOrganizePlanner {
    pub fn plan(store: &dyn StoreBackend, cfg: &TaskOrganizeConfig, now_ms: i64) -> Result<OrganizePlan, String> {
        if cfg.mode == OrganizeMode::Off {
            return Ok(OrganizePlan::default());
        }
        let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
        let (dag_epoch, dag_epoch_version, _) = read_dag_epoch_state(epoch_node.as_ref());

        let active = load_active_tasks(store)?;
        let subtask_edges =
            edge_list_kind_or_bounded(store, Some(EDGE_KIND_SUBTASK_OF), false, || {
                Ok(active.iter().map(|n| n.id.clone()).collect())
            })?;
        let has_parent: BTreeSet<String> = subtask_edges.iter().map(|e| e.src.clone()).collect();

        let existing_proposals = load_nodes_by_tag_paginated(store, TAG_TASK_PROPOSAL, &[])?;
        let pending_fps: BTreeSet<String> = existing_proposals
            .iter()
            .filter(|n| !n.deleted && has_tag(&n.tags, "status:pending"))
            .filter_map(|n| n.body.get("fingerprint").and_then(Value::as_str).map(str::to_string))
            .collect();

        let mut candidates = Vec::new();
        for n in active {
            if n.deleted
                || is_container_node(&n)
                || has_tag(&n.tags, TAG_MANUAL)
                || has_tag(&n.tags, TAG_SUPERSEDED)
                || has_parent.contains(&n.id)
                || n.body.get("parent_lock").is_some_and(|v| !v.is_null())
            {
                continue;
            }
            if n.updated_at > 0 && cfg.cluster_window_ms > 0 {
                let age_ms = now_ms.saturating_sub(n.updated_at);
                if age_ms > cfg.cluster_window_ms {
                    continue;
                }
            }
            candidates.push(n);
        }
        candidates.sort_by(|a, b| a.id.cmp(&b.id));

        let feats: Vec<BTreeSet<String>> = candidates.iter().map(feature_set).collect();
        let mut assigned = vec![false; candidates.len()];
        let mut clusters = Vec::new();

        for i in 0..candidates.len() {
            if assigned[i] {
                continue;
            }
            let mut members = vec![i];
            let mut min_score = 1.0_f64;
            for j in (i + 1)..candidates.len() {
                if assigned[j] {
                    continue;
                }
                let sim = pair_similarity(&candidates[i], &feats[i], &candidates[j], &feats[j]);
                if sim >= cfg.propose_threshold {
                    min_score = min_score.min(sim);
                    members.push(j);
                }
            }
            if members.len() < cfg.min_cluster_size {
                continue;
            }
            // Verify all pairs in cluster are mutually compatible (no exclusion / zero link).
            let mut pair_sum = 0.0_f64;
            let mut pair_cnt = 0usize;
            let mut all_ok = true;
            for a_idx in 0..members.len() {
                for b_idx in (a_idx + 1)..members.len() {
                    let ia = members[a_idx];
                    let ib = members[b_idx];
                    let s = pair_similarity(&candidates[ia], &feats[ia], &candidates[ib], &feats[ib]);
                    if s < cfg.propose_threshold {
                        all_ok = false;
                        break;
                    }
                    pair_sum += s;
                    pair_cnt += 1;
                }
                if !all_ok {
                    break;
                }
            }
            if !all_ok || pair_cnt == 0 {
                continue;
            }
            let score = pair_sum / (pair_cnt as f64);
            let member_ids: Vec<String> = members.iter().map(|&idx| candidates[idx].id.clone()).collect();
            let fp = cluster_fingerprint(&member_ids);
            if pending_fps.contains(&fp) {
                continue;
            }
            for &idx in &members {
                assigned[idx] = true;
            }
            let member_refs: Vec<&Node> = members.iter().map(|&idx| &candidates[idx]).collect();
            let auto_group =
                cfg.mode == OrganizeMode::Hybrid && score >= cfg.auto_group_threshold;
            clusters.push(OrganizeCluster {
                title: cluster_title(&member_refs),
                rule: if auto_group {
                    "hybrid_auto_group".into()
                } else {
                    "hybrid_proposal".into()
                },
                fingerprint: fp,
                score,
                auto_group,
                member_ids,
            });
        }

        Ok(OrganizePlan {
            dag_epoch,
            dag_epoch_version,
            clusters,
        })
    }
}

pub struct TaskOrganizeApplier;

impl TaskOrganizeApplier {
    pub fn apply(
        store: &dyn StoreBackend,
        caller: &Caller,
        cfg: &TaskOrganizeConfig,
        plan: &OrganizePlan,
        now_ms: i64,
    ) -> Result<TaskOrganizeResp, String> {
        if plan.clusters.is_empty() {
            return Ok(TaskOrganizeResp {
                action: TaskOrganizeAction::Run,
                dry_run: false,
                ..Default::default()
            });
        }
        let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
        let (cur_epoch, cur_epoch_ver, _) = read_dag_epoch_state(epoch_node.as_ref());
        if cur_epoch != plan.dag_epoch || cur_epoch_ver != plan.dag_epoch_version {
            return Err(format!(
                "PreconditionFailed: tasks:dag_epoch moved from {}/{} to {cur_epoch}/{cur_epoch_ver}",
                plan.dag_epoch, plan.dag_epoch_version
            ));
        }

        let seq_node = store.node_get(TASKS_SEQ_NODE_ID)?;
        let (mut max_seq, seq_ver, seq_owner) = read_seq_state(seq_node.as_ref());
        let mut next_seq = max_seq + 1;
        while store.node_get(&format!("task-{next_seq}"))?.is_some() {
            next_seq += 1;
        }

        let existing_pending = load_nodes_by_tag_paginated(store, TAG_TASK_PROPOSAL, &[])?
            .into_iter()
            .filter(|n| !n.deleted && has_tag(&n.tags, "status:pending"))
            .count();
        let mut open_proposals = existing_pending;
        let mut proposal_seq = open_proposals;
        let mut used_proposal_ids: BTreeSet<String> = BTreeSet::new();

        let mut preconditions = Vec::new();
        let mut ops = Vec::new();
        let mut created_containers = Vec::new();
        let mut created_proposals = Vec::new();
        let mut grouped_tasks = Vec::new();
        let mut mutated_dag = false;
        let mut allocated_seq = false;

        for cl in &plan.clusters {
            if cl.auto_group {
                let mut valid_members = Vec::new();
                for mid in &cl.member_ids {
                    if let Some(mn) = store.node_get(mid)? {
                        if !mn.deleted
                            && has_tag(&mn.tags, TAG_TASK)
                            && !has_tag(&mn.tags, TAG_MANUAL)
                            && mn.body.get("parent_lock").is_none_or(Value::is_null)
                            && store
                                .edge_list_kind(Some(mid), None, Some(EDGE_KIND_SUBTASK_OF))?
                                .is_empty()
                        {
                            valid_members.push(mn);
                        }
                    }
                }
                if valid_members.len() < cfg.min_cluster_size {
                    continue;
                }
                mutated_dag = true;
                allocated_seq = true;
                while store.node_get(&format!("task-{next_seq}"))?.is_some() {
                    next_seq += 1;
                }
                let cid = format!("task-{next_seq}");
                max_seq = next_seq;
                next_seq += 1;
                created_containers.push(cid.clone());

                let grouping = TaskGrouping {
                    source: TASK_ORGANIZE_NAME.to_string(),
                    rule: cl.rule.clone(),
                    fingerprint: cl.fingerprint.clone(),
                    score: cl.score,
                    grouped_at_ms: now_ms,
                };
                ops.push(CommitOp::PutNode {
                    id: Some(cid.clone()),
                    tags: vec![
                        TAG_TASK.into(),
                        TAG_AUTO_GROUPED.into(),
                        TaskStatus::Todo.tag().into(),
                        format!("{TAG_PREFIX_PRIORITY}2"),
                    ],
                    owner: caller.principal.as_str().to_string(),
                    body: json!({
                        "title": cl.title,
                        "status": TaskStatus::Todo.as_str(),
                        "priority": 2,
                        "grouping": grouping,
                    }),
                });
                for mn in valid_members {
                    preconditions.push(Precondition::NodeVersion {
                        id: mn.id.clone(),
                        expected: mn.version,
                    });
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: mn.id.clone(),
                        dst: Handle::Node(cid.clone()),
                        kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
                    });
                    grouped_tasks.push((mn.id, cid.clone()));
                }
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_GROUPED.into(),
                    target: cid.clone(),
                    payload: json!({
                        "container_id": cid,
                        "fingerprint": cl.fingerprint,
                        "score": cl.score,
                    }),
                    actor: caller.principal.as_str().to_string(),
                });
            } else if open_proposals < cfg.max_open_proposals {
                open_proposals += 1;
                let pid = loop {
                    proposal_seq += 1;
                    let cand = format!("task-proposal-{now_ms}-{proposal_seq}");
                    if !used_proposal_ids.contains(&cand) && store.node_get(&cand)?.is_none() {
                        used_proposal_ids.insert(cand.clone());
                        break cand;
                    }
                };
                created_proposals.push(pid.clone());
                preconditions.push(Precondition::NodeVersion {
                    id: pid.clone(),
                    expected: 0,
                });
                ops.push(CommitOp::PutNode {
                    id: Some(pid.clone()),
                    tags: vec![TAG_TASK_PROPOSAL.into(), "status:pending".into()],
                    owner: caller.principal.as_str().to_string(),
                    body: json!({
                        "title": cl.title,
                        "rule": cl.rule,
                        "fingerprint": cl.fingerprint,
                        "score": cl.score,
                        "member_ids": cl.member_ids,
                        "created_at_ms": now_ms,
                    }),
                });
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_PROPOSAL_CREATED.into(),
                    target: pid.clone(),
                    payload: json!({
                        "proposal_id": pid,
                        "fingerprint": cl.fingerprint,
                        "score": cl.score,
                        "member_ids": cl.member_ids,
                    }),
                    actor: caller.principal.as_str().to_string(),
                });
            }
        }

        if ops.is_empty() {
            return Ok(TaskOrganizeResp {
                action: TaskOrganizeAction::Run,
                dry_run: false,
                clusters: plan.clusters.clone(),
                ..Default::default()
            });
        }

        if mutated_dag {
            let (ep_pre, ep_op, _) =
                build_dag_epoch_bump(epoch_node.as_ref(), caller.principal.as_str(), now_ms);
            preconditions.push(ep_pre);
            ops.push(ep_op);
        }
        if allocated_seq {
            preconditions.push(Precondition::NodeVersion {
                id: TASKS_SEQ_NODE_ID.to_string(),
                expected: seq_ver,
            });
            ops.push(build_seq_put_op(
                seq_owner.as_deref(),
                caller.principal.as_str(),
                max_seq,
                now_ms,
            ));
        }

        store
            .commit_as(caller, &preconditions, &ops)
            .map_err(format_commit_err)?;

        Ok(TaskOrganizeResp {
            action: TaskOrganizeAction::Run,
            dry_run: false,
            clusters: plan.clusters.clone(),
            created_containers,
            created_proposals,
            grouped_tasks,
            dismissed_proposal_id: None,
        })
    }

    pub fn handle_tool(
        store: &dyn StoreBackend,
        caller: &Caller,
        cfg: &TaskOrganizeConfig,
        req: TaskOrganizeReq,
    ) -> Result<TaskOrganizeResp, String> {
        let now_ms = now_unix_ms();
        let action = req.action.unwrap_or_default();
        match action {
            TaskOrganizeAction::Run => {
                let plan = TaskOrganizePlanner::plan(store, cfg, now_ms)?;
                if req.dry_run.unwrap_or(false) {
                    return Ok(TaskOrganizeResp {
                        action: TaskOrganizeAction::Run,
                        dry_run: true,
                        clusters: plan.clusters,
                        ..Default::default()
                    });
                }
                Self::apply(store, caller, cfg, &plan, now_ms)
            }
            TaskOrganizeAction::Accept => {
                let pid = req
                    .proposal_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "proposal_id is required for action='accept'".to_string())?;
                let pnode = store
                    .node_get(pid)?
                    .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK_PROPOSAL))
                    .ok_or_else(|| format!("task_proposal '{pid}' not found"))?;
                if !has_tag(&pnode.tags, "status:pending") {
                    return Err(format!("task_proposal '{pid}' is not pending"));
                }
                let member_ids: Vec<String> = pnode
                    .body
                    .get("member_ids")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let raw_title = req
                    .title
                    .as_deref()
                    .or_else(|| pnode.body.get("title").and_then(Value::as_str))
                    .unwrap_or("accepted task group");
                let title = clean_single_line("title", raw_title, MAX_TASK_TITLE_CHARS)?;

                let mut valid_members = Vec::new();
                for mid in member_ids {
                    if let Some(mn) = store.node_get(&mid)? {
                        if !mn.deleted
                            && has_tag(&mn.tags, TAG_TASK)
                            && store
                                .edge_list_kind(Some(&mid), None, Some(EDGE_KIND_SUBTASK_OF))?
                                .is_empty()
                        {
                            valid_members.push(mn);
                        }
                    }
                }
                if valid_members.is_empty() {
                    return Err(format!(
                        "cannot accept task_proposal '{pid}': no eligible unparented tasks remain"
                    ));
                }

                let seq_node = store.node_get(TASKS_SEQ_NODE_ID)?;
                let (mut max_seq, seq_ver, seq_owner) = read_seq_state(seq_node.as_ref());
                let mut next_seq = max_seq + 1;
                while store.node_get(&format!("task-{next_seq}"))?.is_some() {
                    next_seq += 1;
                }
                let cid = format!("task-{next_seq}");
                max_seq = next_seq;

                let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
                let (ep_pre, ep_op, _) =
                    build_dag_epoch_bump(epoch_node.as_ref(), caller.principal.as_str(), now_ms);

                let mut preconditions = vec![
                    Precondition::NodeVersion {
                        id: pnode.id.clone(),
                        expected: pnode.version,
                    },
                    Precondition::NodeVersion {
                        id: TASKS_SEQ_NODE_ID.to_string(),
                        expected: seq_ver,
                    },
                    ep_pre,
                ];
                let mut ops = vec![
                    build_seq_put_op(seq_owner.as_deref(), caller.principal.as_str(), max_seq, now_ms),
                    ep_op,
                    CommitOp::PutNode {
                        id: Some(cid.clone()),
                        tags: vec![
                            TAG_TASK.into(),
                            TaskStatus::Todo.tag().into(),
                            format!("{TAG_PREFIX_PRIORITY}2"),
                        ],
                        owner: caller.principal.as_str().to_string(),
                        body: json!({
                            "title": title,
                            "status": TaskStatus::Todo.as_str(),
                            "priority": 2,
                            "accepted_from_proposal": pnode.id,
                        }),
                    },
                ];

                let mut grouped_tasks = Vec::new();
                for mn in valid_members {
                    preconditions.push(Precondition::NodeVersion {
                        id: mn.id.clone(),
                        expected: mn.version,
                    });
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: mn.id.clone(),
                        dst: Handle::Node(cid.clone()),
                        kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
                    });
                    grouped_tasks.push((mn.id, cid.clone()));
                }

                let mut pbody = pnode.body.clone();
                if let Some(obj) = pbody.as_object_mut() {
                    obj.insert("accepted_container_id".into(), json!(cid));
                    obj.insert("accepted_at_ms".into(), json!(now_ms));
                }
                let mut ptags = pnode.tags.clone();
                ptags.retain(|t| t != "status:pending");
                ptags.push("status:accepted".into());
                ops.push(CommitOp::PutNode {
                    id: Some(pnode.id.clone()),
                    tags: ptags,
                    owner: OMITTED_ACTOR.to_string(),
                    body: pbody,
                });
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_GROUPED.into(),
                    target: cid.clone(),
                    payload: json!({ "container_id": cid, "proposal_id": pnode.id }),
                    actor: caller.principal.as_str().to_string(),
                });

                store
                    .commit_as(caller, &preconditions, &ops)
                    .map_err(format_commit_err)?;

                Ok(TaskOrganizeResp {
                    action: TaskOrganizeAction::Accept,
                    dry_run: false,
                    clusters: Vec::new(),
                    created_containers: vec![cid],
                    created_proposals: Vec::new(),
                    grouped_tasks,
                    dismissed_proposal_id: None,
                })
            }
            TaskOrganizeAction::Dismiss => {
                let pid = req
                    .proposal_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "proposal_id is required for action='dismiss'".to_string())?;
                let pnode = store
                    .node_get(pid)?
                    .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK_PROPOSAL))
                    .ok_or_else(|| format!("task_proposal '{pid}' not found"))?;
                let member_ids: Vec<String> = pnode
                    .body
                    .get("member_ids")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();

                let mut preconditions = vec![Precondition::NodeVersion {
                    id: pnode.id.clone(),
                    expected: pnode.version,
                }];
                let mut pbody = pnode.body.clone();
                if let Some(obj) = pbody.as_object_mut() {
                    obj.insert("dismissed_at_ms".into(), json!(now_ms));
                }
                let mut ptags = pnode.tags.clone();
                ptags.retain(|t| t != "status:pending");
                ptags.push("status:dismissed".into());
                let mut ops = vec![CommitOp::PutNode {
                    id: Some(pnode.id.clone()),
                    tags: ptags,
                    owner: OMITTED_ACTOR.to_string(),
                    body: pbody,
                }];

                for mid in &member_ids {
                    if let Some(mn) = store.node_get(mid)? {
                        if mn.deleted || !has_tag(&mn.tags, TAG_TASK) {
                            continue;
                        }
                        let mut excl = exclusions_of(&mn);
                        for other in &member_ids {
                            if other != mid {
                                excl.insert(other.clone());
                            }
                        }
                        let mut excl_vec: Vec<String> = excl.into_iter().collect();
                        if excl_vec.len() > MAX_GROUPING_EXCLUSIONS {
                            excl_vec.drain(..excl_vec.len() - MAX_GROUPING_EXCLUSIONS);
                        }
                        let mut mbody = mn.body.clone();
                        if let Some(obj) = mbody.as_object_mut() {
                            obj.insert("grouping_exclusions".into(), json!(excl_vec));
                        }
                        preconditions.push(Precondition::NodeVersion {
                            id: mn.id.clone(),
                            expected: mn.version,
                        });
                        ops.push(CommitOp::PutNode {
                            id: Some(mn.id.clone()),
                            tags: mn.tags.clone(),
                            owner: OMITTED_ACTOR.to_string(),
                            body: mbody,
                        });
                    }
                }

                store
                    .commit_as(caller, &preconditions, &ops)
                    .map_err(|e| match e {
                        CommitError::PreconditionFailed(m) => format!("PreconditionFailed: {m}"),
                        other => other.to_string(),
                    })?;

                Ok(TaskOrganizeResp {
                    action: TaskOrganizeAction::Dismiss,
                    dry_run: false,
                    dismissed_proposal_id: Some(pnode.id),
                    ..Default::default()
                })
            }
        }
    }
}

/// Store-scope `task_organize` policy plugin (`cron.tick`).
#[derive(Clone)]
pub struct TaskOrganize {
    pub config: TaskOrganizeConfig,
    pub store: Option<Arc<dyn StoreBackend>>,
}

impl TaskOrganize {
    pub fn new(config: TaskOrganizeConfig, store: Option<Arc<dyn StoreBackend>>) -> Self {
        Self { config, store }
    }
}

impl Plugin for TaskOrganize {
    fn name(&self) -> &str {
        TASK_ORGANIZE_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if self.config.mode == OrganizeMode::Off {
            return Ok(());
        }
        let cfg = self.config.clone();
        let store_opt = self.store.clone();
        ctx.func(annotate_contract_with_lifecycle(
            Func::on(TASK_ORGANIZE_NAME, [EVENT_CRON_TICK], move |_inp: Input, _sf| {
                let cfg = cfg.clone();
                let store_opt = store_opt.clone();
                async move {
                    let Some(st) = store_opt else {
                        return Ok(Output::default());
                    };
                    let now_ms = now_unix_ms();
                    let Some(resp) = tokio::task::spawn_blocking(move || {
                        let plan = TaskOrganizePlanner::plan(st.as_ref(), &cfg, now_ms)?;
                        if plan.clusters.is_empty() {
                            return Ok::<_, String>(None);
                        }
                        let caller =
                            Caller::agent(TASK_ORGANIZE_NAME).map_err(|e| e.to_string())?;
                        let resp = TaskOrganizeApplier::apply(
                            st.as_ref(),
                            &caller,
                            &cfg,
                            &plan,
                            now_ms,
                        )?;
                        Ok(Some(resp))
                    })
                    .await
                    .map_err(|e| format!("tasks worker join: {e}"))??
                    else {
                        return Ok(Output::default());
                    };
                    let mut out = Output::default();
                    for cid in resp.created_containers {
                        out = out.with_emit(Event::new(
                            EVENT_TASK_GROUPED,
                            json!({ "container_id": cid }),
                        ));
                    }
                    for pid in resp.created_proposals {
                        out = out.with_emit(Event::new(
                            EVENT_TASK_PROPOSAL_CREATED,
                            json!({ "proposal_id": pid }),
                        ));
                        out = out.with_emit(proposal_pulse_signal(&pid, &pid, None, now_ms));
                    }
                    Ok(out)
                }
            }),
            "Periodic bottom-up clustering sweep over standalone tasks on cron.tick.",
            &[],
            &[EVENT_TASK_GROUPED, EVENT_TASK_PROPOSAL_CREATED, crate::types::EVENT_PULSE_SIGNAL],
            &["node:*", "nodes?*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

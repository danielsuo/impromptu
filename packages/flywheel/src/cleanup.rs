//! Automatic (`store.commit.after`) and on-demand (`flywheel_cleanup` / `flywheel/cleanup`)
//! idempotent self-cleanup for finished ephemeral workers, verified-clean isolated workspaces,
//! and closed-task scratch directories.

use crate::config::{sanitize_slug, FlywheelConfig, WorkspaceMode};
use crate::landing_gate::{
    extract_submitted_token, has_tag, is_done_status, is_task_or_legacy_goal,
    sanitize_submitted_slug,
};
use crate::scrub_flywheel_child_env;
use crate::child::{run_command_pgid, CommandRunOutcome};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::epoch_now_ms;
use impromptu_core::state::{
    Caller, CommitOp, Edge, Handle, Node, NodeQuery, Precondition, StoreBackend, StoreBackendExt, StoreAfterCommit,
    EVENT_STORE_COMMIT_AFTER, STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

pub const CLEANUP_GROUP_NAME: &str = "cleanup";
pub const EVENT_TRACE_CLEANUP: &str = "trace.flywheel_cleanup";

const TAG_ACTOR: &str = "actor";
const TAG_AGENT: &str = "agent";
const TAG_EPHEMERAL: &str = "ephemeral";
const TAG_STANDING: &str = "standing";
const TAG_USER_CREATED: &str = "user_created";
pub(crate) const TAG_OFFLINE: &str = "offline";
pub(crate) const TAG_RETIRED: &str = "retired";
const TAG_PAGED_OUT: &str = "paged_out";
const TAG_PREFIX_EPHEMERAL_FOR: &str = "ephemeral_for:";
// Mirrors `impromptu_swarm::PoolBinding::GoalShepherd` without adding a `swarm` crate dep.
const POOL_BINDING_GOAL_SHEPHERD: &str = "goal_shepherd";
const EDGE_WORKING_ON: &str = "working_on";
const CMD_TIMEOUT_SECS: u64 = 30;
const NODE_QUERY_CAP: usize = 500;

/// Request payload for `flywheel_cleanup` tool and `flywheel/cleanup` RPC.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CleanupReq {
    pub task_id: Option<String>,
    pub dry_run: bool,
}

/// Structured record for a preserved worker, dirty workspace, or skipped scratch directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreservedEntry {
    pub target: String,
    pub reason: String,
}

/// Structured result of an automatic or on-demand cleanup pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupReport {
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub reaped_workers: Vec<String>,
    pub removed_agent_state_dirs: Vec<String>,
    pub preserved_workers: Vec<PreservedEntry>,
    pub removed_workspaces: Vec<String>,
    pub preserved_dirty: Vec<PreservedEntry>,
    pub removed_tmp_dirs: Vec<String>,
    pub skipped_tmp_dirs: Vec<PreservedEntry>,
}

impl CleanupReport {
    pub fn has_activity(&self) -> bool {
        !self.reaped_workers.is_empty()
            || !self.removed_agent_state_dirs.is_empty()
            || !self.removed_workspaces.is_empty()
            || !self.preserved_dirty.is_empty()
            || !self.removed_tmp_dirs.is_empty()
    }
}

#[derive(Deserialize)]
struct AfterCommitEvent {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    target: String,
}

/// Store-scoped automatic self-cleanup policy (`name() == "cleanup"`).
#[derive(Clone, Debug, Default)]
pub struct WorkspaceCleaner {
    pub config: FlywheelConfig,
}

impl WorkspaceCleaner {
    pub fn new(config: FlywheelConfig) -> Self {
        Self { config }
    }

    pub async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        if !self.config.enabled || self.config.pure_store {
            return Ok(Output::default());
        }
        let Ok(ev) = serde_json::from_value::<AfterCommitEvent>(payload.clone()) else {
            return Ok(Output::default());
        };
        if !matches!(ev.kind.as_str(), "node.put" | "node.tags_added" | "node.tags_removed")
            || ev.target.trim().is_empty()
        {
            return Ok(Output::default());
        }
        let Some(task_node) = read_node_state(sf, &ev.target).await? else {
            return Ok(Output::default());
        };
        if task_node.deleted
            || !is_task_or_legacy_goal(&task_node.tags)
            || !is_done_status(&task_node.tags, &task_node.body)
            || !self.config.is_task_in_scope(&task_node.tags, &task_node.body)
        {
            return Ok(Output::default());
        }

        let active_actors = read_nodes_state(
            sf,
            &format!("nodes?tag=actor&exclude_tag=retired&limit={NODE_QUERY_CAP}"),
        )
        .await?;
        let retired_actors = if self.config.cleanup.agent_state_root.is_some() {
            read_nodes_state(sf, &format!("nodes?tag=actor,retired&limit={NODE_QUERY_CAP}")).await?
        } else {
            Vec::new()
        };
        let mut active_tasks = read_nodes_state(
            sf,
            &format!(
                "nodes?tag=task&exclude_tag=status:done,status:resolved&limit={NODE_QUERY_CAP}"
            ),
        )
        .await?;
        let mut seen_active: BTreeSet<String> =
            active_tasks.iter().map(|n| n.id.clone()).collect();
        for g in read_nodes_state(
            sf,
            &format!(
                "nodes?tag=goal&exclude_tag=status:done,status:resolved&limit={NODE_QUERY_CAP}"
            ),
        )
        .await?
        {
            if seen_active.insert(g.id.clone()) {
                active_tasks.push(g);
            }
        }
        let working_edges = read_edges_state(sf, "edges?kind=working_on").await?;

        let (report, store_commits) = execute_cleanup(
            &self.config,
            Some(&task_node.id),
            false,
            &CleanupSnapshot {
                active_actors: &active_actors,
                retired_actors: &retired_actors,
                active_tasks: &active_tasks,
                done_tasks: std::slice::from_ref(&task_node),
                working_edges: &working_edges,
                now_ms: epoch_now_ms(),
            },
        )
        .await?;

        let mut out = Output::default();
        for (_, commit) in store_commits {
            out = out.with_emit(commit.into_event());
        }
        if report.has_activity() {
            if let Some(root_id) =
                crate::channel::resolve_existing_task_root_state(&task_node, sf).await?
            {
                let reply_id = crate::channel::cleanup_reply_message_id(&task_node.id, &report);
                let existing_reply = read_node_state(sf, &reply_id).await?;
                if let Some(reply_commit) = crate::channel::build_cleanup_reply_commit(
                    &task_node,
                    &root_id,
                    &report,
                    existing_reply.as_ref(),
                    STORE_PRINCIPAL,
                    epoch_now_ms(),
                )? {
                    out = out.with_emit(reply_commit.into_event());
                }
            }
            out = out.with_emit(Event::new(
                EVENT_TRACE_CLEANUP,
                serde_json::to_value(&report).unwrap_or_else(|_| json!({})),
            ));
        }
        Ok(out)
    }
}

impl Plugin for WorkspaceCleaner {
    fn name(&self) -> &str {
        CLEANUP_GROUP_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        if !self.config.enabled || self.config.pure_store {
            return Ok(());
        }
        let cleaner = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                CLEANUP_GROUP_NAME,
                [EVENT_STORE_COMMIT_AFTER],
                move |inp: Input, state: Option<StateFn>| {
                    let cleaner = cleaner.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        cleaner.on_after(&inp.event.payload, &sf).await
                    }
                },
            ),
            "Automatic self-cleanup on task status:done reaping finished ephemeral workers, clean workspaces, and closed-task scratch dirs.",
            &[EVENT_TRACE_CLEANUP],
            &["node:*", "nodes?*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

/// Runs an idempotent cleanup pass directly against a [`Store`] handle (used by `flywheel_cleanup`
/// tool and `flywheel/cleanup` RPC).
pub async fn run_store_cleanup(
    store: &dyn StoreBackend,
    caller: &Caller,
    config: &FlywheelConfig,
    req: &CleanupReq,
) -> Result<CleanupReport, String> {
    config.validate()?;
    let filter_task = match req.task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(tid) => Some(sanitize_slug("task_id", tid)?.to_string()),
        None => None,
    };
    let active_actors = store
        .node_query(NodeQuery {
            tags: vec![TAG_ACTOR.to_string()],
            exclude_tags: vec![TAG_RETIRED.to_string()],
            limit: Some(NODE_QUERY_CAP),
            ..NodeQuery::default()
        })
        .map_err(|e| format!("query active actors: {e}"))?;
    let retired_actors = if config.cleanup.agent_state_root.is_some() {
        store
            .node_query(NodeQuery {
                tags: vec![TAG_ACTOR.to_string(), TAG_RETIRED.to_string()],
                limit: Some(NODE_QUERY_CAP),
                ..NodeQuery::default()
            })
            .map_err(|e| format!("query retired actors: {e}"))?
    } else {
        Vec::new()
    };
    let active_tasks = store
        .node_query(NodeQuery {
            any_tags: vec!["task".to_string(), "goal".to_string()],
            exclude_tags: vec!["status:done".to_string(), "status:resolved".to_string()],
            limit: Some(NODE_QUERY_CAP),
            ..NodeQuery::default()
        })
        .map_err(|e| format!("query active tasks: {e}"))?;
    let done_tasks = match filter_task.as_deref() {
        Some(tid) => match store.node_get(tid).map_err(|e| format!("read task '{tid}': {e}"))? {
            Some(n) if !n.deleted => vec![n],
            _ => Vec::new(),
        },
        None => {
            let mut merged = store
                .node_query(NodeQuery {
                    any_tags: vec!["task".to_string(), "goal".to_string()],
                    tags: vec!["status:done".to_string()],
                    limit: Some(NODE_QUERY_CAP),
                    ..NodeQuery::default()
                })
                .map_err(|e| format!("query done tasks: {e}"))?;
            let mut seen_done: BTreeSet<String> = merged.iter().map(|n| n.id.clone()).collect();
            for n in store
                .node_query(NodeQuery {
                    any_tags: vec!["task".to_string(), "goal".to_string()],
                    tags: vec!["status:resolved".to_string()],
                    limit: Some(NODE_QUERY_CAP),
                    ..NodeQuery::default()
                })
                .map_err(|e| format!("query resolved tasks: {e}"))?
            {
                if seen_done.insert(n.id.clone()) {
                    merged.push(n);
                }
            }
            merged
        }
    };
    let working_edges = load_working_edges(store, &active_actors, &retired_actors, &active_tasks)?;

    let (mut report, store_commits) = execute_cleanup(
        config,
        filter_task.as_deref(),
        req.dry_run,
        &CleanupSnapshot {
            active_actors: &active_actors,
            retired_actors: &retired_actors,
            active_tasks: &active_tasks,
            done_tasks: &done_tasks,
            working_edges: &working_edges,
            now_ms: store.now_ms(),
        },
    )
    .await?;

    if !req.dry_run {
        let mut failed_workers: Vec<(String, String)> = Vec::new();
        for (actor_id, commit) in store_commits {
            if let Err(err) = store.commit_as(caller, &commit.preconditions, &commit.ops) {
                failed_workers.push((actor_id, format!("commit_failed:{err}")));
            }
        }
        if !failed_workers.is_empty() {
            let failed_ids: BTreeSet<String> =
                failed_workers.iter().map(|(id, _)| id.clone()).collect();
            report.reaped_workers.retain(|id| !failed_ids.contains(id));
            for (target, reason) in failed_workers {
                report.preserved_workers.push(PreservedEntry { target, reason });
            }
        }
    }
    Ok(report)
}

fn load_working_edges(
    store: &dyn StoreBackend,
    active_actors: &[Node],
    retired_actors: &[Node],
    active_tasks: &[Node],
) -> Result<Vec<Edge>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for actor in active_actors.iter().chain(retired_actors.iter()) {
        for edge in store
            .edge_list_kind(Some(&actor.id), None, Some(EDGE_WORKING_ON))
            .map_err(|e| format!("query working_on edges for '{}': {e}", actor.id))?
        {
            if seen.insert((edge.src.clone(), edge.dst.clone(), edge.kind.clone())) {
                out.push(edge);
            }
        }
    }
    for task in active_tasks {
        let dst = Handle::Node(task.id.clone()).to_string();
        for edge in store
            .edge_list_kind(None, Some(&dst), Some(EDGE_WORKING_ON))
            .map_err(|e| format!("query working_on edges to '{dst}': {e}"))?
        {
            if seen.insert((edge.src.clone(), edge.dst.clone(), edge.kind.clone())) {
                out.push(edge);
            }
        }
    }
    Ok(out)
}

struct CleanupSnapshot<'a> {
    active_actors: &'a [Node],
    retired_actors: &'a [Node],
    active_tasks: &'a [Node],
    done_tasks: &'a [Node],
    working_edges: &'a [Edge],
    now_ms: i64,
}

async fn execute_cleanup(
    config: &FlywheelConfig,
    filter_task: Option<&str>,
    dry_run: bool,
    snap: &CleanupSnapshot<'_>,
) -> Result<(CleanupReport, Vec<(String, StoreAfterCommit)>), String> {
    let mut report = CleanupReport {
        dry_run,
        task_id: filter_task.map(str::to_string),
        ..CleanupReport::default()
    };
    let mut commits = Vec::new();

    // Fail closed if the Store's 500-row cap is saturated on active tasks so we can never
    // silently miss a 501st active task and reap its busy worker or delete its scratch/workspace.
    if snap.active_tasks.len() >= NODE_QUERY_CAP {
        report.preserved_workers.push(PreservedEntry {
            target: "*".to_string(),
            reason: "active_tasks_query_saturated".to_string(),
        });
        return Ok((report, commits));
    }

    let mut task_by_id: BTreeMap<&str, &Node> = BTreeMap::new();
    for n in snap.done_tasks.iter().chain(snap.active_tasks.iter()).filter(|n| !n.deleted) {
        task_by_id.insert(n.id.as_str(), n);
    }
    let active_task_ids: BTreeSet<&str> = task_by_id
        .iter()
        .filter(|(_, n)| !is_done_status(&n.tags, &n.body))
        .map(|(&id, _)| id)
        .collect();

    if config.cleanup.reap_ephemeral_workers {
        reap_workers(
            filter_task,
            dry_run,
            snap,
            &task_by_id,
            &active_task_ids,
            &mut report,
            &mut commits,
        );
        if snap.active_actors.len() >= NODE_QUERY_CAP {
            report.preserved_workers.push(PreservedEntry {
                target: config
                    .cleanup
                    .agent_state_root
                    .clone()
                    .unwrap_or_else(|| "agent_state_root".to_string()),
                reason: "active_actors_query_saturated".to_string(),
            });
        } else {
            prune_agent_state_dirs(
                config,
                filter_task,
                dry_run,
                snap,
                &task_by_id,
                &active_task_ids,
                &mut report,
            );
        }
    }

    if config.cleanup.remove_clean_workspaces {
        cleanup_workspaces(
            config,
            filter_task,
            dry_run,
            &task_by_id,
            &active_task_ids,
            &mut report,
        )
        .await;
    }

    if config.cleanup.prune_tmp_dirs {
        prune_tmp_dirs(config, filter_task, dry_run, &active_task_ids, &mut report);
    }

    Ok((report, commits))
}

fn is_protected_standing_actor(node: &Node) -> bool {
    if has_tag(&node.tags, TAG_STANDING)
        || has_tag(&node.tags, TAG_USER_CREATED)
        || has_tag(&node.tags, "service")
        || has_tag(&node.tags, "role:standing")
        || has_tag(&node.tags, "role:service")
        || has_tag(&node.tags, "role:lead")
        || has_tag(&node.tags, "role:reviewer")
        || has_tag(&node.tags, "role:chat")
    {
        return true;
    }
    let bare = node.id.strip_prefix("agent:").unwrap_or(&node.id);
    if matches!(bare, "lead" | "reviewer") {
        return true;
    }
    let meta = node.body.get("meta");
    let explicit_ephemeral = has_tag(&node.tags, TAG_EPHEMERAL)
        || node.tags.iter().any(|t| t.starts_with(TAG_PREFIX_EPHEMERAL_FOR))
        || meta.and_then(|m| m.get(TAG_EPHEMERAL)).and_then(Value::as_bool) == Some(true)
        || meta.and_then(|m| m.get("lifecycle")).and_then(Value::as_str) == Some(TAG_EPHEMERAL);
    if !explicit_ephemeral
        && node.body.get("spec").and_then(|s| s.get("keep_alive")).and_then(Value::as_bool)
            == Some(true)
    {
        return true;
    }
    !explicit_ephemeral
}

fn actor_meta_pid(node: &Node) -> Option<u32> {
    node.body
        .get("meta")
        .and_then(|m| m.get("pid"))
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .filter(|&pid| pid > 0)
}

fn actor_pid_alive(node: &Node) -> bool {
    actor_meta_pid(node).is_some_and(is_pid_alive)
}

pub(crate) fn actor_has_active_turn(node: &Node) -> bool {
    !node.deleted
        && !has_tag(&node.tags, TAG_OFFLINE)
        && node
            .body
            .get("meta")
            .and_then(|m| m.get("active_turn"))
            .is_some_and(|v| !v.is_null() && v != &json!(false))
}

/// Returns `true` when `node` reports an active turn, is not retired, and is not owned by a
/// known-dead local PID.
pub(crate) fn actor_has_live_active_turn(node: &Node) -> bool {
    !has_tag(&node.tags, TAG_RETIRED)
        && actor_has_active_turn(node)
        && actor_meta_pid(node).is_none_or(crate::stage::is_pid_alive)
}

fn task_has_hold_pending(task: &Node) -> bool {
    has_tag(&task.tags, "hold_pending")
        || task.body.get("hold_pending").and_then(Value::as_bool) == Some(true)
}

fn bound_tasks_for_actor(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    for t in &node.tags {
        if let Some(tid) = t.strip_prefix(TAG_PREFIX_EPHEMERAL_FOR) {
            let clean = tid.trim();
            if !clean.is_empty() && !out.iter().any(|x| x == clean) {
                out.push(clean.to_string());
            }
        }
    }
    if let Some(tid) = node
        .body
        .get("meta")
        .and_then(|m| m.get("task_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !out.iter().any(|x| x == tid) {
            out.push(tid.to_string());
        }
    }
    out
}

fn actor_matches_name(actor_id: &str, candidate: &str) -> bool {
    let a = actor_id.strip_prefix("agent:").unwrap_or(actor_id);
    let c = candidate.trim().strip_prefix('@').unwrap_or(candidate.trim());
    let c = c.strip_prefix("agent:").unwrap_or(c);
    !c.is_empty() && a.eq_ignore_ascii_case(c)
}

fn actor_has_active_task(
    actor_id: &str,
    task_by_id: &BTreeMap<&str, &Node>,
    active_task_ids: &BTreeSet<&str>,
    working_edges: &[Edge],
) -> Option<String> {
    for edge in working_edges {
        if edge.src == actor_id {
            if let Ok(Handle::Node(tid)) = Handle::parse(&edge.dst) {
                if active_task_ids.contains(tid.as_str()) {
                    return Some(tid);
                }
            }
        }
    }
    for &tid in active_task_ids {
        let Some(task) = task_by_id.get(tid) else {
            continue;
        };
        if actor_matches_name(actor_id, &task.owner)
            || task
                .body
                .get("owner")
                .and_then(Value::as_str)
                .is_some_and(|o| actor_matches_name(actor_id, o))
            || task
                .body
                .get("dispatched_worker")
                .and_then(Value::as_str)
                .is_some_and(|w| actor_matches_name(actor_id, w))
            || task
                .body
                .get("dispatched_workers")
                .and_then(Value::as_array)
                .is_some_and(|ws| {
                    ws.iter().filter_map(Value::as_str).any(|w| actor_matches_name(actor_id, w))
                })
            || task
                .body
                .get("dispatched_reviewer")
                .and_then(Value::as_str)
                .is_some_and(|r| actor_matches_name(actor_id, r))
            || task
                .body
                .get("dispatched_reviewers")
                .and_then(Value::as_array)
                .is_some_and(|rs| {
                    rs.iter().filter_map(Value::as_str).any(|r| actor_matches_name(actor_id, r))
                })
        {
            return Some(tid.to_string());
        }
    }
    None
}

fn reap_workers(
    filter_task: Option<&str>,
    dry_run: bool,
    snap: &CleanupSnapshot<'_>,
    task_by_id: &BTreeMap<&str, &Node>,
    active_task_ids: &BTreeSet<&str>,
    report: &mut CleanupReport,
    commits: &mut Vec<(String, StoreAfterCommit)>,
) {
    for actor in snap.active_actors {
        if actor.deleted || (!has_tag(&actor.tags, TAG_AGENT) && !actor.id.starts_with("agent:")) {
            continue;
        }
        if is_protected_standing_actor(actor) {
            continue;
        }
        let bound = bound_tasks_for_actor(actor);
        if let Some(target_tid) = filter_task {
            let working_on_target = snap.working_edges.iter().any(|e| {
                e.src == actor.id
                    && matches!(Handle::parse(&e.dst), Ok(Handle::Node(ref t)) if t == target_tid)
            });
            if !bound.iter().any(|t| t == target_tid) && !working_on_target {
                continue;
            }
        }
        let already_retired = has_tag(&actor.tags, TAG_OFFLINE)
            && has_tag(&actor.tags, TAG_RETIRED)
            && actor.body.get("meta").and_then(|m| m.get("retired")).and_then(Value::as_bool)
                == Some(true);
        if already_retired {
            continue;
        }
        let is_paged_out = has_tag(&actor.tags, TAG_PAGED_OUT)
            || actor.body.get("meta").and_then(|m| m.get(TAG_PAGED_OUT)).and_then(Value::as_bool)
                == Some(true);
        let is_goal_shepherd = actor
            .body
            .get("meta")
            .and_then(|m| m.get("pool_binding"))
            .and_then(Value::as_str)
            == Some(POOL_BINDING_GOAL_SHEPHERD);
        if is_goal_shepherd {
            // Task-scoped `pm-task-<id>` (and legacy `pm-<id>`) shepherds are retired by
            // `TaskDispatcher` once their scope reaches a terminal status; preserve
            // active/paged-out shepherds here.
            if is_paged_out || !has_tag(&actor.tags, TAG_OFFLINE) {
                report.preserved_workers.push(PreservedEntry {
                    target: actor.id.clone(),
                    reason: POOL_BINDING_GOAL_SHEPHERD.to_string(),
                });
                continue;
            }
        }
        if let Some(busy_tid) =
            bound.iter().find(|tid| active_task_ids.contains(tid.as_str())).cloned().or_else(|| {
                actor_has_active_task(&actor.id, task_by_id, active_task_ids, snap.working_edges)
            })
        {
            report.preserved_workers.push(PreservedEntry {
                target: actor.id.clone(),
                reason: format!("active_task:{busy_tid}"),
            });
            continue;
        }
        if actor_has_active_turn(actor) {
            report.preserved_workers.push(PreservedEntry {
                target: actor.id.clone(),
                reason: "active_turn".to_string(),
            });
            continue;
        }
        if actor_pid_alive(actor) {
            report
                .preserved_workers
                .push(PreservedEntry { target: actor.id.clone(), reason: "live_pid".to_string() });
            continue;
        }

        report.reaped_workers.push(actor.id.clone());
        if dry_run {
            continue;
        }
        let mut next_body = actor.body.clone();
        if !next_body.is_object() {
            next_body = json!({});
        }
        let meta =
            next_body.as_object_mut().expect("object").entry("meta").or_insert_with(|| json!({}));
        if !meta.is_object() {
            *meta = json!({});
        }
        if let Some(obj) = meta.as_object_mut() {
            obj.remove("active_turn");
            obj.insert("ephemeral".to_string(), json!(true));
            obj.insert("retired".to_string(), json!(true));
            obj.insert("lifecycle".to_string(), json!("retired"));
            obj.entry("retired_at_ms".to_string()).or_insert_with(|| json!(snap.now_ms));
            obj.entry("retired_reason".to_string()).or_insert_with(|| json!("flywheel_task_done"));
        }

        let mut ops = Vec::new();
        for edge in snap.working_edges.iter().filter(|e| e.src == actor.id) {
            if let Ok(dst) = Handle::parse(&edge.dst) {
                ops.push(CommitOp::DeleteEdge {
                    src: actor.id.clone(),
                    dst,
                    kind: Some(EDGE_WORKING_ON.to_string()),
                    actor: STORE_PRINCIPAL.to_string(),
                });
            }
        }
        ops.push(CommitOp::PutNode {
            id: Some(actor.id.clone()),
            tags: Vec::new(),
            owner: impromptu_core::state::OMITTED_ACTOR.to_string(),
            body: next_body,
        });
        let mut add_tags = Vec::new();
        if !has_tag(&actor.tags, TAG_OFFLINE) {
            add_tags.push(TAG_OFFLINE.to_string());
        }
        if !has_tag(&actor.tags, TAG_RETIRED) {
            add_tags.push(TAG_RETIRED.to_string());
        }
        if !add_tags.is_empty() {
            ops.push(CommitOp::AddTags {
                id: actor.id.clone(),
                tags: add_tags,
                actor: STORE_PRINCIPAL.to_string(),
            });
        }
        commits.push((
            actor.id.clone(),
            StoreAfterCommit {
                preconditions: vec![Precondition::NodeVersion {
                    id: actor.id.clone(),
                    expected: actor.version,
                }],
                ops,
                on_ok_emit: Vec::new(),
            },
        ));
    }
}

struct WorkspaceCandidate {
    task_id: String,
    submitted_cl: Option<String>,
    path: PathBuf,
}

fn task_workspace_path(task: &Node, root: &Path) -> Option<PathBuf> {
    if let Some(raw) = task
        .body
        .get("workspace_path")
        .and_then(Value::as_str)
        .or_else(|| {
            task.body
                .get("workspace")
                .and_then(|w| w.get("path").and_then(Value::as_str).or_else(|| w.as_str()))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(raw));
    }
    sanitize_slug("task_id", &task.id).ok().map(|slug| root.join(slug))
}

async fn cleanup_workspaces(
    config: &FlywheelConfig,
    filter_task: Option<&str>,
    dry_run: bool,
    task_by_id: &BTreeMap<&str, &Node>,
    active_task_ids: &BTreeSet<&str>,
    report: &mut CleanupReport,
) {
    if config.workspace.mode == WorkspaceMode::None {
        return;
    }
    let Some(root_raw) = config.workspace.root.as_deref().map(str::trim).filter(|s| !s.is_empty())
    else {
        return;
    };
    let Ok(canon_root) = fs::canonicalize(root_raw) else {
        return;
    };
    if is_forbidden_deletion_root(&canon_root) {
        return;
    }

    let mut candidates: Vec<WorkspaceCandidate> = Vec::new();
    let mut seen_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut active_ws_paths: Vec<PathBuf> = Vec::new();
    let mut active_ws_names: BTreeSet<String> = BTreeSet::new();
    let mut held_task_ids: BTreeSet<&str> = BTreeSet::new();

    for (&tid, &task) in task_by_id {
        if task_has_hold_pending(task) {
            held_task_ids.insert(tid);
        }
        if active_task_ids.contains(tid) || task_has_hold_pending(task) {
            if let Some(ws_id) = task
                .body
                .get("workspace_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                active_ws_names.insert(ws_id.to_string());
            }
            if let Some(path) = task_workspace_path(task, &canon_root) {
                if let Ok(cp) = fs::canonicalize(&path) {
                    active_ws_paths.push(cp);
                }
                active_ws_paths.push(path);
            }
        }
        if let Some(ft) = filter_task {
            if tid != ft {
                continue;
            }
        }
        if active_task_ids.contains(tid) {
            continue;
        }
        if let Some(path) = task_workspace_path(task, &canon_root) {
            if crate::prewarm::is_prewarm_managed_path(&config.workspace, &path) {
                seen_paths.insert(path);
                continue;
            }
            if task_has_hold_pending(task) {
                seen_paths.insert(path.clone());
                if path.exists() {
                    report.preserved_dirty.push(PreservedEntry {
                        target: path.display().to_string(),
                        reason: "hold_pending".to_string(),
                    });
                }
                continue;
            }
            if seen_paths.insert(path.clone()) {
                candidates.push(WorkspaceCandidate {
                    task_id: tid.to_string(),
                    submitted_cl: extract_submitted_token(&task.body),
                    path,
                });
            }
        }
    }

    // In sweep mode, also check direct subdirectories of `workspace.root` past `stale_ttl_secs`
    // that do not belong to any active or `hold_pending` task.
    if filter_task.is_none() {
        if let Ok(entries) = fs::read_dir(&canon_root) {
            let now = SystemTime::now();
            let stale_ttl = Duration::from_secs(config.workspace.stale_ttl_secs);
            for ent in entries.flatten() {
                let p = ent.path();
                if seen_paths.contains(&p)
                    || crate::prewarm::is_prewarm_managed_path(&config.workspace, &p)
                {
                    continue;
                }
                let name = ent.file_name().to_string_lossy().into_owned();
                if active_task_ids.contains(name.as_str())
                    || held_task_ids.contains(name.as_str())
                    || active_ws_names.contains(&name)
                {
                    continue;
                }
                let canon_p = fs::canonicalize(&p).ok();
                if active_ws_paths.iter().any(|ap| {
                    ap == &p
                        || ap.starts_with(&p)
                        || p.starts_with(ap)
                        || canon_p
                            .as_ref()
                            .is_some_and(|cp| ap == cp || ap.starts_with(cp) || cp.starts_with(ap))
                }) {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    continue;
                }
                let past_ttl = meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|age| age >= stale_ttl);
                if past_ttl && sanitize_slug("workspace", &name).is_ok() {
                    seen_paths.insert(p.clone());
                    candidates.push(WorkspaceCandidate {
                        task_id: name,
                        submitted_cl: None,
                        path: p,
                    });
                }
            }
        }
    }

    for cand in candidates {
        let Ok(clean_task) = sanitize_slug("task_id", &cand.task_id) else {
            report.preserved_dirty.push(PreservedEntry {
                target: cand.path.display().to_string(),
                reason: "invalid_task_slug".to_string(),
            });
            continue;
        };
        let meta = match fs::symlink_metadata(&cand.path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                report.preserved_dirty.push(PreservedEntry {
                    target: cand.path.display().to_string(),
                    reason: format!("stat_failed:{e}"),
                });
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            report.preserved_dirty.push(PreservedEntry {
                target: cand.path.display().to_string(),
                reason: "symlink_refused".to_string(),
            });
            continue;
        }
        let Ok(canon_cand) = fs::canonicalize(&cand.path) else {
            continue;
        };
        if !is_strictly_confined(&canon_cand, &canon_root) {
            report.preserved_dirty.push(PreservedEntry {
                target: cand.path.display().to_string(),
                reason: "outside_workspace_root".to_string(),
            });
            continue;
        }

        match check_workspace_clean(config, clean_task, cand.submitted_cl.as_deref(), &canon_cand)
            .await
        {
            Ok(()) => {}
            Err(reason) => {
                if config.cleanup.preserve_dirty {
                    report
                        .preserved_dirty
                        .push(PreservedEntry { target: canon_cand.display().to_string(), reason });
                    continue;
                }
            }
        }

        if dry_run {
            report.removed_workspaces.push(canon_cand.display().to_string());
            continue;
        }
        match remove_workspace(config, clean_task, cand.submitted_cl.as_deref(), &canon_cand).await
        {
            Ok(()) => report.removed_workspaces.push(canon_cand.display().to_string()),
            Err(reason) => report
                .preserved_dirty
                .push(PreservedEntry { target: canon_cand.display().to_string(), reason }),
        }
    }
}

fn is_forbidden_deletion_root(path: &Path) -> bool {
    if path.parent().is_none() {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME").and_then(|h| fs::canonicalize(h).ok()) {
        if path == home {
            return true;
        }
    }
    false
}

fn is_strictly_confined(canon_cand: &Path, canon_root: &Path) -> bool {
    if !canon_cand.starts_with(canon_root) || canon_cand == canon_root {
        return false;
    }
    if let Some(home) = std::env::var_os("HOME").and_then(|h| fs::canonicalize(h).ok()) {
        if canon_cand == home || home.starts_with(canon_cand) {
            return false;
        }
    }
    if let Ok(cwd) = std::env::current_dir().and_then(fs::canonicalize) {
        if canon_cand == cwd || cwd.starts_with(canon_cand) {
            return false;
        }
    }
    true
}

async fn run_pgid_checked(
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    envs: Vec<(String, String)>,
    label: &'static str,
) -> Result<(bool, String), String> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    scrub_flywheel_child_env(&mut cmd);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    match run_command_pgid(cmd, None, Duration::from_secs(CMD_TIMEOUT_SECS), None).await {
        Ok(CommandRunOutcome::Exited { code, stdout, .. }) => {
            Ok((code == 0, String::from_utf8_lossy(&stdout).into_owned()))
        }
        Ok(CommandRunOutcome::TimedOut) => Err(format!("{label}_timeout")),
        Ok(CommandRunOutcome::Cancelled) => Err(format!("{label}_cancelled")),
        Err(e) => Err(format!("{label}_spawn_failed:{e}")),
    }
}

async fn check_workspace_clean(
    config: &FlywheelConfig,
    task_id: &str,
    submitted_cl: Option<&str>,
    ws_path: &Path,
) -> Result<(), String> {
    let argv: Vec<String> = match (&config.workspace.status_cmd, config.workspace.mode) {
        (Some(cmd), _) => cmd.clone(),
        (None, WorkspaceMode::Worktree) => {
            vec!["git".to_string(), "status".to_string(), "--porcelain".to_string()]
        }
        (None, _) => return Err("missing_status_cmd".to_string()),
    };
    let mut envs = vec![
        ("FLYWHEEL_TASK_ID".to_string(), task_id.to_string()),
        ("FLYWHEEL_WORKSPACE_PATH".to_string(), ws_path.display().to_string()),
    ];
    if let Some(cl) = submitted_cl {
        if let Ok(clean_cl) = sanitize_submitted_slug(cl) {
            envs.push(("FLYWHEEL_SUBMITTED_CL".to_string(), clean_cl));
        }
    }
    let (ok, stdout) =
        run_pgid_checked(argv, Some(ws_path.to_path_buf()), envs, "status_cmd").await?;
    if !ok {
        return Err("status_cmd_nonzero".to_string());
    }
    if !stdout.trim().is_empty() {
        return Err("dirty_workspace".to_string());
    }
    Ok(())
}

async fn remove_workspace(
    config: &FlywheelConfig,
    task_id: &str,
    submitted_cl: Option<&str>,
    ws_path: &Path,
) -> Result<(), String> {
    if let Some(ref argv) = config.workspace.remove_cmd {
        let mut envs = vec![
            ("FLYWHEEL_TASK_ID".to_string(), task_id.to_string()),
            ("FLYWHEEL_WORKSPACE_PATH".to_string(), ws_path.display().to_string()),
        ];
        if let Some(cl) = submitted_cl {
            if let Ok(clean_cl) = sanitize_submitted_slug(cl) {
                envs.push(("FLYWHEEL_SUBMITTED_CL".to_string(), clean_cl));
            }
        }
        let (ok, _) = run_pgid_checked(argv.clone(), None, envs, "remove_cmd").await?;
        if !ok {
            return Err("remove_cmd_nonzero".to_string());
        }
        return Ok(());
    }

    if config.workspace.mode == WorkspaceMode::Worktree {
        // Attempt `git worktree remove` using the repo common dir so git metadata is pruned too.
        if let Ok((true, raw_stdout)) = run_pgid_checked(
            vec!["git".to_string(), "rev-parse".to_string(), "--git-common-dir".to_string()],
            Some(ws_path.to_path_buf()),
            Vec::new(),
            "git_common_dir",
        )
        .await
        {
            let raw_common = raw_stdout.trim().to_string();
            if !raw_common.is_empty() {
                let git_dir = if Path::new(&raw_common).is_absolute() {
                    PathBuf::from(raw_common)
                } else {
                    ws_path.join(raw_common)
                };
                match run_pgid_checked(
                    vec![
                        "git".to_string(),
                        "--git-dir".to_string(),
                        git_dir.display().to_string(),
                        "worktree".to_string(),
                        "remove".to_string(),
                        ws_path.display().to_string(),
                    ],
                    None,
                    Vec::new(),
                    "git_worktree_remove",
                )
                .await
                {
                    Ok((true, _)) => {
                        if ws_path.exists() {
                            fs::remove_dir_all(ws_path)
                                .map_err(|e| format!("remove_dir_failed:{e}"))?;
                        }
                        return Ok(());
                    }
                    Ok((false, _)) => return Err("git_worktree_remove_nonzero".to_string()),
                    Err(reason) => return Err(reason),
                }
            }
        }
        if ws_path.exists() {
            fs::remove_dir_all(ws_path).map_err(|e| format!("remove_dir_failed:{e}"))?;
        }
        return Ok(());
    }

    Err("missing_remove_cmd".to_string())
}

fn prune_tmp_dirs(
    config: &FlywheelConfig,
    filter_task: Option<&str>,
    dry_run: bool,
    active_task_ids: &BTreeSet<&str>,
    report: &mut CleanupReport,
) {
    let now = SystemTime::now();
    let grace = Duration::from_secs(config.cleanup.tmp_grace_secs);
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();

    for raw_prefix in &config.cleanup.tmp_prefixes {
        let p = Path::new(raw_prefix);
        let (Some(parent), Some(name_prefix)) =
            (p.parent(), p.file_name().and_then(|s| s.to_str()))
        else {
            continue;
        };
        let Ok(canon_parent) = fs::canonicalize(parent) else {
            continue;
        };
        if is_forbidden_deletion_root(&canon_parent) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&canon_parent) else {
            continue;
        };
        for ent in rd.flatten() {
            let fname = ent.file_name().to_string_lossy().into_owned();
            let Some(suffix) = fname.strip_prefix(name_prefix) else {
                continue;
            };
            if suffix.is_empty() {
                continue;
            }
            if let Some(ft) = filter_task {
                if !tmp_suffix_matches_task(suffix, ft) {
                    continue;
                }
                if active_task_ids.contains(ft) {
                    report.skipped_tmp_dirs.push(PreservedEntry {
                        target: ent.path().display().to_string(),
                        reason: "task_active".to_string(),
                    });
                    continue;
                }
            } else if active_task_ids.iter().any(|&tid| tmp_suffix_matches_task(suffix, tid)) {
                report.skipped_tmp_dirs.push(PreservedEntry {
                    target: ent.path().display().to_string(),
                    reason: "task_active".to_string(),
                });
                continue;
            }

            let entry_path = ent.path();
            let Ok(meta) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            let Ok(canon_entry) = fs::canonicalize(&entry_path) else {
                continue;
            };
            if canon_entry.parent() != Some(canon_parent.as_path())
                || !seen.insert(canon_entry.clone())
            {
                continue;
            }

            if has_live_holder_pid(&canon_entry) {
                report.skipped_tmp_dirs.push(PreservedEntry {
                    target: canon_entry.display().to_string(),
                    reason: "live_holder_pid".to_string(),
                });
                continue;
            }

            if !grace.is_zero() {
                let old_enough = meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|age| age >= grace);
                if !old_enough {
                    report.skipped_tmp_dirs.push(PreservedEntry {
                        target: canon_entry.display().to_string(),
                        reason: "within_grace_age".to_string(),
                    });
                    continue;
                }
            }

            if dry_run || fs::remove_dir_all(&canon_entry).is_ok() {
                report.removed_tmp_dirs.push(canon_entry.display().to_string());
            }
        }
    }
}

fn prune_agent_state_dirs(
    config: &FlywheelConfig,
    filter_task: Option<&str>,
    dry_run: bool,
    snap: &CleanupSnapshot<'_>,
    task_by_id: &BTreeMap<&str, &Node>,
    active_task_ids: &BTreeSet<&str>,
    report: &mut CleanupReport,
) {
    let Some(raw_root) = config.cleanup.agent_state_root.as_deref() else {
        return;
    };
    let root_path = PathBuf::from(raw_root);
    let Ok(canon_root) = fs::canonicalize(&root_path) else {
        return;
    };
    if !canon_root.is_dir() || is_forbidden_deletion_root(&canon_root) {
        return;
    }

    // Build set of protected bare actor names: standing/service actors, live-PID actors,
    // busy actors, and every non-deleted, non-retired actor in `snap.active_actors` not reaped
    // in this pass (e.g. preserved for `active_turn`, `ephemeral_for:task-active`, or `filter_task`).
    let reaped_bare: BTreeSet<String> = report
        .reaped_workers
        .iter()
        .map(|id| id.strip_prefix("agent:").unwrap_or(id).to_string())
        .collect();
    let mut protected_names: BTreeSet<String> = BTreeSet::new();
    let mut retired_ephemeral_names: BTreeSet<String> = BTreeSet::new();
    for actor in snap.active_actors.iter().chain(snap.retired_actors.iter()) {
        let bare = actor.id.strip_prefix("agent:").unwrap_or(&actor.id).to_string();
        if actor.deleted {
            if !is_protected_standing_actor(actor) {
                retired_ephemeral_names.insert(bare);
            }
            continue;
        }
        let is_retired = has_tag(&actor.tags, TAG_RETIRED)
            || actor.body.get("status").and_then(Value::as_str) == Some("retired")
            || actor.body.get("meta").and_then(|m| m.get("retired")).and_then(Value::as_bool)
                == Some(true);
        if is_protected_standing_actor(actor)
            || actor_pid_alive(actor)
            || bound_tasks_for_actor(actor)
                .iter()
                .any(|tid| active_task_ids.contains(tid.as_str()))
            || actor_has_active_task(&actor.id, task_by_id, active_task_ids, snap.working_edges)
                .is_some()
            || (!is_retired && !reaped_bare.contains(&bare))
        {
            protected_names.insert(bare);
        } else if is_retired {
            retired_ephemeral_names.insert(bare);
        }
    }

    let Ok(rd) = fs::read_dir(&canon_root) else {
        return;
    };
    let grace = Duration::from_secs(config.cleanup.tmp_grace_secs);
    let now = SystemTime::now();
    let Some(live_proc_dirs) = collect_live_proc_agent_dirs(&canon_root) else {
        report.preserved_workers.push(PreservedEntry {
            target: canon_root.display().to_string(),
            reason: "proc_unreadable".to_string(),
        });
        return;
    };
    let mut seen = BTreeSet::new();

    for ent in rd.flatten() {
        let fname = ent.file_name().to_string_lossy().into_owned();
        if fname.is_empty() || fname.starts_with('.') {
            continue;
        }
        if is_standing_dir_name(&fname)
            || protected_names.contains(&fname)
            || actor_has_active_task(&fname, task_by_id, active_task_ids, snap.working_edges)
                .is_some()
            || agent_dir_matches_active_task(&fname, active_task_ids)
        {
            continue;
        }
        let just_reaped = reaped_bare.contains(&fname);
        let known_retired = retired_ephemeral_names.contains(&fname);
        let is_orphan_ephemeral_dir = is_orphan_ephemeral_dir_name(&fname);
        if filter_task.is_some() && !just_reaped {
            continue;
        }
        if !just_reaped && !known_retired && !is_orphan_ephemeral_dir {
            continue;
        }

        let entry_path = ent.path();
        let Ok(meta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let Ok(canon_entry) = fs::canonicalize(&entry_path) else {
            continue;
        };
        if canon_entry.parent() != Some(canon_root.as_path())
            || !is_strictly_confined(&canon_entry, &canon_root)
            || !seen.insert(canon_entry.clone())
        {
            continue;
        }
        if live_proc_dirs.contains(&fname) || has_live_holder_pid(&canon_entry) {
            report.preserved_workers.push(PreservedEntry {
                target: canon_entry.display().to_string(),
                reason: "live_holder_pid".to_string(),
            });
            continue;
        }
        let (protected_marker, newest_mtime) = inspect_agent_state_dir(&canon_entry, &meta);
        if let Some(marker) = protected_marker {
            report.preserved_workers.push(PreservedEntry {
                target: canon_entry.display().to_string(),
                reason: format!("protected_marker:{marker}"),
            });
            continue;
        }
        // Orphaned directories not just reaped and not already marked retired respect
        // tmp_grace_secs against their newest nested activity mtime (not just spawn-time dir mtime).
        if !just_reaped && !known_retired && !grace.is_zero() {
            let old_enough = newest_mtime
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age >= grace);
            if !old_enough {
                continue;
            }
        }

        if dry_run || fs::remove_dir_all(&canon_entry).is_ok() {
            report.removed_agent_state_dirs.push(canon_entry.display().to_string());
        }
    }
}

const EPHEMERAL_AGENT_PREFIXES: &[&str] = &["w-", "worker-", "reviewer-", "pm-", "lead-f-"];
const TASK_BOUND_AGENT_PREFIXES: &[&str] = &["w-", "worker-", "reviewer-", "pm-"];
const PROTECTED_AGENT_STATE_MARKERS: &[&str] = &[
    "store.db",
    "swarm.db",
    "telemetry.db",
    "traces.db",
    "pause_checkpoint.json",
    ".git",
    ".jj",
    ".hg",
];

fn is_orphan_ephemeral_dir_name(name: &str) -> bool {
    EPHEMERAL_AGENT_PREFIXES
        .iter()
        .any(|prefix| name.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty()))
}

fn agent_dir_matches_active_task(name: &str, active_task_ids: &BTreeSet<&str>) -> bool {
    TASK_BOUND_AGENT_PREFIXES.iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|suffix| active_task_ids.iter().any(|&tid| tmp_suffix_matches_task(suffix, tid)))
    })
}

/// Scans `dir` (without following symlinks) for protected state/VCS markers and
/// returns the newest observed mtime. Avoids walking inside dense `blobs/`
/// directories (whose own mtime advances on insert/remove), probing only the
/// fixed marker names inside `blobs/` in O(1).
fn inspect_agent_state_dir(
    dir: &Path,
    root_meta: &fs::Metadata,
) -> (Option<&'static str>, Option<SystemTime>) {
    let mut newest = root_meta.modified().ok();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            return (Some("unreadable"), newest);
        };
        for ent in rd {
            let Ok(ent) = ent else {
                return (Some("unreadable"), newest);
            };
            let name = ent.file_name().to_string_lossy().into_owned();
            if let Some(&marker) =
                PROTECTED_AGENT_STATE_MARKERS.iter().find(|&&m| m == name.as_str())
            {
                return (Some(marker), newest);
            }
            let path = ent.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return (Some("unreadable"), newest);
            };
            if let Ok(m) = meta.modified() {
                newest = Some(newest.map_or(m, |prev| prev.max(m)));
            }
            if meta.is_dir() && !meta.file_type().is_symlink() {
                if name == "blobs" {
                    for &marker in PROTECTED_AGENT_STATE_MARKERS {
                        if fs::symlink_metadata(path.join(marker)).is_ok() {
                            return (Some(marker), newest);
                        }
                    }
                } else {
                    stack.push(path);
                }
            }
        }
    }
    (None, newest)
}

#[cfg(target_os = "linux")]
fn record_proc_child_dir(canon_root: &Path, raw: &Path, out: &mut BTreeSet<String>) {
    let Ok(rel) = raw.strip_prefix(canon_root) else {
        return;
    };
    if let Some(std::path::Component::Normal(first)) = rel.components().next() {
        let name = first.to_string_lossy();
        let cleaned = name.strip_suffix(" (deleted)").unwrap_or(&name);
        if !cleaned.is_empty() {
            out.insert(cleaned.to_string());
        }
    }
}

fn collect_live_proc_agent_dirs(canon_root: &Path) -> Option<BTreeSet<String>> {
    #[cfg(target_os = "linux")]
    {
        let mut held = BTreeSet::new();
        let rd = fs::read_dir("/proc").ok()?;
        for ent in rd.flatten() {
            let fname = ent.file_name();
            let Some(s) = fname.to_str() else {
                continue;
            };
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let pdir = ent.path();
            for link in ["cwd", "exe"] {
                if let Ok(target) = fs::read_link(pdir.join(link)) {
                    record_proc_child_dir(canon_root, &target, &mut held);
                }
            }
            if let Ok(fds) = fs::read_dir(pdir.join("fd")) {
                for fd in fds.flatten() {
                    if let Ok(target) = fs::read_link(fd.path()) {
                        record_proc_child_dir(canon_root, &target, &mut held);
                    }
                }
            }
            if let Ok(env_bytes) = fs::read(pdir.join("environ")) {
                for item in env_bytes.split(|&b| b == 0) {
                    if let Some(val) = item.strip_prefix(b"XDG_STATE_HOME=") {
                        if let Ok(val_str) = std::str::from_utf8(val) {
                            let p = Path::new(val_str.trim());
                            if p.starts_with(canon_root) {
                                record_proc_child_dir(canon_root, p, &mut held);
                            } else if let Ok(canon) = fs::canonicalize(p) {
                                record_proc_child_dir(canon_root, &canon, &mut held);
                            }
                        }
                    }
                }
            }
        }
        Some(held)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = canon_root;
        Some(BTreeSet::new())
    }
}

fn is_standing_dir_name(name: &str) -> bool {
    if matches!(name, "lead" | "reviewer" | "worker" | "cos") {
        return true;
    }
    if let Some(rest) = name.strip_prefix("worker") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    if let Some(rest) = name.strip_prefix("reviewer") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn tmp_suffix_matches_task(suffix: &str, task_id: &str) -> bool {
    suffix == task_id
        || suffix.strip_prefix(task_id).is_some_and(|rest| {
            rest.starts_with('-') || rest.starts_with('_') || rest.starts_with('.')
        })
}

fn has_live_holder_pid(dir: &Path) -> bool {
    let nested = dir.join("impromptu");
    for candidate in [dir, nested.as_path()] {
        if fs::symlink_metadata(candidate).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        let Ok(rd) = fs::read_dir(candidate) else {
            continue;
        };
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name == "pid" || name == ".pid" || name.ends_with(".pid") {
                let Ok(raw) = fs::read_to_string(ent.path()) else {
                    continue;
                };
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    if pid > 0 && is_pid_alive(pid) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn is_pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut cmd = Command::new("kill");
        scrub_flywheel_child_env(&mut cmd);
        cmd.args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
}

pub(crate) async fn read_node_state(sf: &StateFn, id: &str) -> Result<Option<Node>, String> {
    let Some(val) = sf(format!("node:{id}")).await? else {
        return Ok(None);
    };
    serde_json::from_value::<Node>(val).map(Some).map_err(|e| format!("decode node '{id}': {e}"))
}

pub(crate) async fn read_nodes_state(sf: &StateFn, query: &str) -> Result<Vec<Node>, String> {
    let Some(val) = sf(query.to_string()).await? else {
        return Ok(Vec::new());
    };
    serde_json::from_value::<Vec<Node>>(val).map_err(|e| format!("decode {query}: {e}"))
}

pub(crate) async fn read_edges_state(sf: &StateFn, query: &str) -> Result<Vec<Edge>, String> {
    let Some(val) = sf(query.to_string()).await? else {
        return Ok(Vec::new());
    };
    serde_json::from_value::<Vec<Edge>>(val).map_err(|e| format!("decode {query}: {e}"))
}

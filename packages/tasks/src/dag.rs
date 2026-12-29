//! Fail-closed `task_dag` Store policy (`store.commit.before` + `store.commit.after`) and
//! readiness / wait-for graph algorithms (`specs/tasks.md` §3.4, §3.5, §9.1).

use crate::blocker::{format_blocked_by_tasks, summarize_node_failure};
use crate::config::caller_can_force_with_roles;
use crate::engine::now_unix_ms;
use crate::projection::{
    body_waiting_on_targets, classify_work_hold_state, is_cancelled_task, WorkHoldSignals,
};
use crate::pulse::decision_pulse_signal_for_node;
use crate::schema::register_tasks_graph_schemas_into;
use crate::types::{
    blocked_kind_of, external_hold_of, has_open_decision, has_tag, is_container_node,
    parse_node_handle, raw_status_label, read_dag_epoch_state, status_of_node, status_of_raw,
    status_tags_in, validate_reason_task_deps, BlockedKind, BlockingDep, BlockingDepState,
    FrontierSummary, TaskReadiness, TaskRollup, TaskStatus, WorkHoldState, EDGE_KIND_BLOCKS,
    EDGE_KIND_CHILD_OF, EDGE_KIND_DEPENDS_ON, EDGE_KIND_STEP_OF, EDGE_KIND_SUBTASK_OF,
    EVENT_TASK_CREATED, EVENT_TASK_DECIDED, EVENT_TASK_DONE, EVENT_TASK_FORCE_OVERRIDE,
    EVENT_TASK_NEEDS_DECISION, EVENT_TASK_REOPENED, EVENT_TASK_UNBLOCKED, EVENT_TASK_UPDATED,
    MAX_FRONTIER_ITEMS, MAX_TASK_DEPTH, TAG_CIRCUIT_OPEN, TAG_MANUAL, TAG_PARKED,
    TAG_PREFIX_STATUS, TAG_SUPERSEDED, TAG_TASK, TAG_TASK_CONTAINER, TASKS_DAG_EPOCH_NODE_ID,
    TASK_DAG_NAME,
};
use impromptu_core::state::{
    apply_json_merge_patch, normalize_tag, CommitError, CommitOp, Edge, GraphSchemaProvider,
    GraphSchemaSink, Handle, Node, Precondition, StoreAfterCommit, StoreBackend, StoreBackendExt,
    StoreEvent, StoreEventKind, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use impromptu_core::{
    annotate_contract_with_lifecycle, Context, Event, Func, Input, Output, Plugin, StateFn,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Explicit namespaced tag gating a dependent task (and its `subtask_of` descendants) on full
/// live-promoted `status:done` prerequisites instead of `status:approved` + `submitted_change`.
pub const TAG_REQUIRES_PROMOTED: &str = "requires:promoted";

const CHANGE_OBJECT_KEYS: &[&str] = &[
    "id",
    "cl",
    "change_id",
    "number",
    "change_ref",
    "revision",
    "rev_id",
    "rev",
    "commit",
    "ref",
];

fn is_empty_change_value(val: &Value) -> bool {
    matches!(val, Value::Null) || matches!(val, Value::String(s) if s.trim().is_empty())
}

fn has_scalar_change_token(val: &Value) -> bool {
    match val {
        Value::Number(n) => n.as_u64().is_some_and(|v| v > 0),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t.bytes().all(|b| b == b'0') || t.contains('\0') {
                return false;
            }
            let low = t.to_ascii_lowercase();
            if let Some(rest) = low.strip_prefix("cl/").or_else(|| low.strip_prefix('#')) {
                let r = rest.trim();
                if r.is_empty() || r.bytes().all(|b| b == b'0') {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

/// Returns `true` when `body` carries a non-empty submitted change token, preferring canonical
/// `submitted_change` over legacy `submitted_cl` so a malformed canonical value never silently
/// falls back to a stale legacy key.
pub fn has_verified_submitted_change(body: &Value) -> bool {
    let Some(val) = ["submitted_change", "submitted_cl"]
        .into_iter()
        .find_map(|key| body.get(key).filter(|v| !is_empty_change_value(v)))
    else {
        return false;
    };
    match val {
        Value::Object(obj) => CHANGE_OBJECT_KEYS
            .iter()
            .find_map(|k| obj.get(*k).filter(|v| !is_empty_change_value(v)))
            .is_some_and(has_scalar_change_token),
        other => has_scalar_change_token(other),
    }
}

/// Returns `true` when `tags` includes [`TAG_REQUIRES_PROMOTED`].
pub fn requires_promoted_prereqs(tags: &[String]) -> bool {
    has_tag(tags, TAG_REQUIRES_PROMOTED)
}

/// Returns `true` when a prerequisite task is strictly `status:approved` (no conflicting
/// `status:blocked` or multi-status tag), unparked, and carries a non-empty `submitted_change`.
pub fn is_prereq_verified_submitted_raw(tags: &[String], body: &Value) -> bool {
    if has_tag(tags, TAG_PARKED)
        || body.get("parked").and_then(Value::as_bool) == Some(true)
        || body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .and_then(BlockedKind::parse)
            == Some(BlockedKind::Parked)
    {
        return false;
    }
    let statuses = status_tags_in(tags);
    if !statuses.is_empty() {
        if statuses.len() != 1 || !statuses.contains(TaskStatus::Approved.as_str()) {
            return false;
        }
    } else if status_of_raw(tags, body) != Some(TaskStatus::Approved) {
        return false;
    }
    has_verified_submitted_change(body)
}

/// Returns `true` when a task prerequisite satisfies a dependent's `depends_on` gate:
/// always on `status:done`, or on verified-submitted `status:approved` when `!requires_promoted`.
pub fn is_prereq_satisfied_raw(tags: &[String], body: &Value, requires_promoted: bool) -> bool {
    status_of_raw(tags, body) == Some(TaskStatus::Done)
        || (!requires_promoted && is_prereq_verified_submitted_raw(tags, body))
}

/// Returns `true` when `node` is a live `task` satisfying a dependent's `depends_on` gate.
pub fn is_prereq_satisfied(node: &Node, requires_promoted: bool) -> bool {
    !node.deleted
        && has_tag(&node.tags, TAG_TASK)
        && is_prereq_satisfied_raw(&node.tags, &node.body, requires_promoted)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDag {
    pub enabled: bool,
    pub override_roles: Vec<String>,
}

impl GraphSchemaProvider for TaskDag {
    fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
        register_tasks_graph_schemas_into(sink)
    }
}

impl TaskDag {
    pub fn with_override_roles(override_roles: Vec<String>) -> Self {
        Self {
            enabled: true,
            override_roles,
        }
    }
}

impl Default for TaskDag {
    fn default() -> Self {
        Self {
            enabled: true,
            override_roles: Vec::new(),
        }
    }
}

impl Plugin for TaskDag {
    fn name(&self) -> &str {
        TASK_DAG_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(
            annotate_contract_with_lifecycle(
                Func::on(
                    TASK_DAG_NAME,
                    [EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER],
                    move |inp: Input, state: Option<StateFn>| {
                        let cfg = cfg.clone();
                        async move {
                            let Some(sf) = state else {
                                return Err(
                                    "task_dag requires Store state access (fail-closed)".into()
                                );
                            };
                            match inp.event.kind.as_str() {
                                EVENT_STORE_COMMIT_BEFORE => cfg.on_before(&inp.event.payload, &sf).await,
                                EVENT_STORE_COMMIT_AFTER => cfg.on_after(&inp.event.payload, &sf).await,
                                _ => Ok(Output::default()),
                            }
                        }
                    },
                )
                .with_priority(10),
                "Fail-closed subtask_of/depends_on cycle, cross-axis deadlock, depth-8, premature-start, and container-spoof vetoes plus single-commit batched ancestor rollups.",
                &[],
                &[
                    EVENT_TASK_CREATED,
                    EVENT_TASK_UPDATED,
                    EVENT_TASK_UNBLOCKED,
                    EVENT_TASK_NEEDS_DECISION,
                    EVENT_TASK_DECIDED,
                    EVENT_TASK_DONE,
                    EVENT_TASK_REOPENED,
                ],
                &["node:*", "nodes?*", "edges?*"],
                &[],
                &["store"],
            ),
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct ProjectedNode {
    id: String,
    existed: bool,
    deleted: bool,
    prev_tags: Vec<String>,
    tags: Vec<String>,
    prev_body: Value,
    body: Value,
    owner: String,
}

fn canonicalize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in tags {
        if let Ok(norm) = normalize_tag(t) {
            out.push(norm);
        }
    }
    out.sort();
    out.dedup();
    out
}

pub fn parse_before_commit(payload: &Value) -> Result<(String, Vec<CommitOp>), String> {
    let caller = payload.get("caller").and_then(Value::as_str).unwrap_or("").to_string();
    let ops: Vec<CommitOp> = match payload.get("ops") {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid store.commit.before ops: {e}"))?,
        None => Vec::new(),
    };
    Ok((caller, ops))
}

pub async fn state_read_node(sf: &StateFn, id: &str) -> Result<Option<Node>, String> {
    match sf(format!("node:{}", id.trim())).await? {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value::<Node>(v).map(Some).map_err(|e| e.to_string()),
    }
}

pub async fn state_read_edges(sf: &StateFn, query: &str) -> Result<Vec<Edge>, String> {
    match sf(query.to_string()).await? {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) => serde_json::from_value::<Vec<Edge>>(v).map_err(|e| e.to_string()),
    }
}

async fn ensure_projected<'a>(
    map: &'a mut BTreeMap<String, ProjectedNode>,
    key: &str,
    sf: &StateFn,
) -> Result<&'a mut ProjectedNode, String> {
    if !map.contains_key(key) {
        let existing = state_read_node(sf, key).await?;
        let pn = match existing {
            Some(n) => ProjectedNode {
                id: key.to_string(),
                existed: !n.deleted,
                deleted: n.deleted,
                prev_tags: n.tags.clone(),
                tags: n.tags,
                prev_body: n.body.clone(),
                body: n.body,
                owner: n.owner,
            },
            None => ProjectedNode {
                id: key.to_string(),
                existed: false,
                deleted: false,
                prev_tags: Vec::new(),
                tags: Vec::new(),
                prev_body: json!({}),
                body: json!({}),
                owner: String::new(),
            },
        };
        map.insert(key.to_string(), pn);
    }
    Ok(map.get_mut(key).expect("projected node inserted"))
}

async fn project_batch_nodes(
    ops: &[CommitOp],
    sf: &StateFn,
) -> Result<BTreeMap<String, ProjectedNode>, String> {
    let mut map: BTreeMap<String, ProjectedNode> = BTreeMap::new();
    let mut created_in_batch: BTreeSet<String> = BTreeSet::new();
    for (idx, op) in ops.iter().enumerate() {
        match op {
            CommitOp::PutNode { id, tags, owner, body } => {
                let norm = canonicalize_tags(tags);
                let key = match id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(eid) => eid.to_string(),
                    None => format!("__anon_put_{idx}"),
                };
                let was_created = created_in_batch.contains(&key);
                let entry = ensure_projected(&mut map, &key, sf).await?;
                let fresh_or_tombstoned = entry.deleted || (!entry.existed && !was_created);
                entry.deleted = false;
                entry.tags = norm;
                entry.body = body.clone();
                if (fresh_or_tombstoned || entry.owner.is_empty()) && owner != OMITTED_ACTOR {
                    entry.owner = owner.clone();
                }
                if !entry.existed {
                    created_in_batch.insert(key);
                }
            }
            CommitOp::PatchNode { id, patch, actor } => {
                let key = id.trim();
                if key.is_empty() {
                    continue;
                }
                let was_created = created_in_batch.contains(key);
                let entry = ensure_projected(&mut map, key, sf).await?;
                if entry.deleted || (!entry.existed && !was_created) {
                    entry.deleted = false;
                    entry.tags.clear();
                    entry.body = json!({});
                    if !actor.is_empty() && actor != OMITTED_ACTOR {
                        entry.owner = actor.clone();
                    }
                    if !entry.existed {
                        created_in_batch.insert(key.to_string());
                    }
                }
                let _ = apply_json_merge_patch(&mut entry.body, patch);
            }
            CommitOp::AddTags { id, tags, .. } => {
                let key = id.trim();
                if key.is_empty() {
                    continue;
                }
                let norm = canonicalize_tags(tags);
                let entry = ensure_projected(&mut map, key, sf).await?;
                if !entry.deleted {
                    entry.tags.extend(norm);
                    entry.tags.sort();
                    entry.tags.dedup();
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let key = id.trim();
                if key.is_empty() {
                    continue;
                }
                let norm = canonicalize_tags(tags);
                let entry = ensure_projected(&mut map, key, sf).await?;
                if !entry.deleted {
                    entry.tags.retain(|t| !norm.contains(t));
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let key = id.trim();
                if key.is_empty() {
                    continue;
                }
                created_in_batch.remove(key);
                let entry = ensure_projected(&mut map, key, sf).await?;
                entry.deleted = true;
                entry.tags.clear();
            }
            _ => {}
        }
    }
    Ok(map)
}

#[derive(Default)]
struct StagedGraphOverlay {
    projected: BTreeMap<String, ProjectedNode>,
    added_subtask: Vec<(String, String)>,
    removed_subtask: BTreeSet<(String, String)>,
    added_deps: Vec<(String, String)>,
    removed_deps: BTreeSet<(String, String)>,
}

impl StagedGraphOverlay {
    async fn read_effective_node(
        &self,
        sf: &StateFn,
        id: &str,
    ) -> Result<Option<(Vec<String>, Value)>, String> {
        if let Some(pn) = self.projected.get(id) {
            if pn.deleted {
                return Ok(None);
            }
            return Ok(Some((pn.tags.clone(), pn.body.clone())));
        }
        Ok(state_read_node(sf, id)
            .await?
            .filter(|n| !n.deleted)
            .map(|n| (n.tags, n.body)))
    }

    async fn is_live_task(&self, sf: &StateFn, id: &str) -> Result<bool, String> {
        Ok(self
            .read_effective_node(sf, id)
            .await?
            .is_some_and(|(tags, _)| has_tag(&tags, TAG_TASK)))
    }

    async fn effective_parents(&self, sf: &StateFn, child: &str) -> Result<Vec<String>, String> {
        let mut out = BTreeSet::new();
        for e in state_read_edges(sf, &format!("edges?src={child}&kind={EDGE_KIND_SUBTASK_OF}")).await?
        {
            if let Some(pid) = parse_node_handle(&e.dst) {
                let pair = (child.to_string(), pid.to_string());
                if !self.removed_subtask.contains(&pair)
                    && self.is_live_task(sf, pid).await?
                {
                    out.insert(pid.to_string());
                }
            }
        }
        for (c, p) in &self.added_subtask {
            if c == child {
                out.insert(p.clone());
            }
        }
        Ok(out.into_iter().collect())
    }

    async fn effective_parent(&self, sf: &StateFn, child: &str) -> Result<Option<String>, String> {
        let ps = self.effective_parents(sf, child).await?;
        if ps.len() > 1 {
            return Err(format!(
                "task '{child}' cannot have more than one subtask_of parent: {ps:?}"
            ));
        }
        Ok(ps.into_iter().next())
    }

    async fn effective_children(&self, sf: &StateFn, parent: &str) -> Result<Vec<String>, String> {
        let mut out = BTreeSet::new();
        for e in state_read_edges(
            sf,
            &format!("edges?dst=node:{parent}&kind={EDGE_KIND_SUBTASK_OF}"),
        )
        .await?
        {
            let pair = (e.src.clone(), parent.to_string());
            if !self.removed_subtask.contains(&pair) && self.is_live_task(sf, &e.src).await? {
                out.insert(e.src);
            }
        }
        for (c, p) in &self.added_subtask {
            if p == parent && self.is_live_task(sf, c).await? {
                out.insert(c.clone());
            }
        }
        Ok(out.into_iter().collect())
    }

    async fn effective_prereqs(&self, sf: &StateFn, dep: &str) -> Result<Vec<String>, String> {
        let mut out = BTreeSet::new();
        for e in state_read_edges(sf, &format!("edges?src={dep}&kind={EDGE_KIND_DEPENDS_ON}")).await?
        {
            if let Some(rid) = parse_node_handle(&e.dst) {
                let pair = (dep.to_string(), rid.to_string());
                if !self.removed_deps.contains(&pair) {
                    out.insert(rid.to_string());
                }
            }
        }
        for e in
            state_read_edges(sf, &format!("edges?dst=node:{dep}&kind={EDGE_KIND_BLOCKS}")).await?
        {
            let blocker = e.src.trim();
            if !blocker.is_empty() {
                let pair = (dep.to_string(), blocker.to_string());
                if !self.removed_deps.contains(&pair) {
                    out.insert(blocker.to_string());
                }
            }
        }
        for (d, r) in &self.added_deps {
            if d == dep {
                out.insert(r.clone());
            }
        }
        Ok(out.into_iter().collect())
    }

    async fn ancestors(&self, sf: &StateFn, start: &str) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::from([start.to_string()]);
        let mut cur = start.to_string();
        for _ in 0..=MAX_TASK_DEPTH {
            let Some(p) = self.effective_parent(sf, &cur).await? else {
                break;
            };
            if !seen.insert(p.clone()) {
                return Err(format!("subtask_of cycle detected involving '{p}'"));
            }
            out.push(p.clone());
            cur = p;
        }
        Ok(out)
    }

    async fn subtree_nodes_and_max_depth(
        &self,
        sf: &StateFn,
        root: &str,
    ) -> Result<(BTreeSet<String>, usize), String> {
        let mut seen = BTreeSet::from([root.to_string()]);
        let mut q = VecDeque::from([(root.to_string(), 0usize)]);
        let mut max_d = 0usize;
        while let Some((cur, d)) = q.pop_front() {
            max_d = max_d.max(d);
            if d > MAX_TASK_DEPTH {
                return Err(format!(
                    "task containment depth exceeds MAX_TASK_DEPTH ({MAX_TASK_DEPTH})"
                ));
            }
            for child in self.effective_children(sf, &cur).await? {
                if !seen.insert(child.clone()) {
                    return Err(format!("subtask_of cycle detected involving '{child}'"));
                }
                q.push_back((child, d + 1));
            }
        }
        Ok((seen, max_d))
    }

    async fn wait_for_neighbors(&self, sf: &StateFn, u: &str) -> Result<Vec<String>, String> {
        let mut out = BTreeSet::new();
        for c in self.effective_children(sf, u).await? {
            out.insert(c);
        }
        for r in self.effective_prereqs(sf, u).await? {
            out.insert(r);
        }
        for a in self.ancestors(sf, u).await? {
            for r in self.effective_prereqs(sf, &a).await? {
                out.insert(r);
            }
        }
        Ok(out.into_iter().collect())
    }

    async fn wait_for_reaches_any(
        &self,
        sf: &StateFn,
        starts: &[String],
        targets: &BTreeSet<String>,
    ) -> Result<Option<String>, String> {
        if starts.is_empty() || targets.is_empty() {
            return Ok(None);
        }
        let mut visited = BTreeSet::new();
        let mut q = VecDeque::new();
        for s in starts {
            if targets.contains(s) {
                return Ok(Some(s.clone()));
            }
            if visited.insert(s.clone()) {
                q.push_back(s.clone());
            }
        }
        while let Some(cur) = q.pop_front() {
            for nxt in self.wait_for_neighbors(sf, &cur).await? {
                if targets.contains(&nxt) {
                    return Ok(Some(nxt));
                }
                if visited.insert(nxt.clone()) {
                    q.push_back(nxt);
                }
            }
        }
        Ok(None)
    }
}

fn is_task_dag_edge_kind(kind: &str) -> bool {
    let k = kind.trim();
    k.eq_ignore_ascii_case(EDGE_KIND_SUBTASK_OF) || k.eq_ignore_ascii_case(EDGE_KIND_DEPENDS_ON)
}

impl TaskDag {
    async fn on_before(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let (caller, ops) = parse_before_commit(payload)?;
        let is_store = caller.trim() == STORE_PRINCIPAL;
        let projected = project_batch_nodes(&ops, sf).await?;

        let mut added_subtask: Vec<(String, String)> = Vec::new();
        let mut removed_subtask: BTreeSet<(String, String)> = BTreeSet::new();
        let mut added_deps: Vec<(String, String)> = Vec::new();
        let mut removed_deps: BTreeSet<(String, String)> = BTreeSet::new();
        let mut forced_tasks: BTreeSet<String> = BTreeSet::new();
        let mut mutated_dag_edge = false;

        for op in &ops {
            match op {
                CommitOp::EmitEvent { kind, target, .. }
                    if kind.trim() == EVENT_TASK_FORCE_OVERRIDE =>
                {
                    let gid = target.trim();
                    if !gid.is_empty() {
                        forced_tasks.insert(gid.to_string());
                    }
                }
                CommitOp::PutEdge { src, dst, kind: Some(k), .. } if is_task_dag_edge_kind(k) => {
                    mutated_dag_edge = true;
                    let s = src.trim();
                    let Handle::Node(raw_d) = dst else {
                        return Err(format!(
                            "{} edge requires a node handle target (node:<id>), got '{}'",
                            k.trim(),
                            dst.as_str()
                        ));
                    };
                    let d = raw_d.trim();
                    if s.is_empty() || d.is_empty() {
                        return Err(format!("{} edge has empty endpoint", k.trim()));
                    }
                    if s == d {
                        return Err(format!("{} self-loop on '{s}' is forbidden", k.trim()));
                    }
                    let pair = (s.to_string(), d.to_string());
                    if k.trim().eq_ignore_ascii_case(EDGE_KIND_SUBTASK_OF) {
                        removed_subtask.remove(&pair);
                        if !added_subtask.contains(&pair) {
                            added_subtask.push(pair);
                        }
                    } else {
                        removed_deps.remove(&pair);
                        if !added_deps.contains(&pair) {
                            added_deps.push(pair);
                        }
                    }
                }
                CommitOp::DeleteEdge { src, dst, kind: Some(k), .. }
                    if is_task_dag_edge_kind(k) =>
                {
                    mutated_dag_edge = true;
                    if let Handle::Node(raw_d) = dst {
                        let pair = (src.trim().to_string(), raw_d.trim().to_string());
                        if k.trim().eq_ignore_ascii_case(EDGE_KIND_SUBTASK_OF) {
                            added_subtask.retain(|p| p != &pair);
                            removed_subtask.insert(pair);
                        } else {
                            added_deps.retain(|p| p != &pair);
                            removed_deps.insert(pair);
                        }
                    }
                }
                CommitOp::PutEdge { src, dst, kind: Some(k), .. }
                    if k.trim().eq_ignore_ascii_case(EDGE_KIND_BLOCKS) =>
                {
                    let blocker = src.trim();
                    let Handle::Node(raw_dep) = dst else {
                        return Err(format!(
                            "{EDGE_KIND_BLOCKS} edge requires a node handle target (node:<id>), got '{}'",
                            dst.as_str()
                        ));
                    };
                    let dep = raw_dep.trim();
                    if blocker.is_empty() || dep.is_empty() {
                        return Err(format!("{EDGE_KIND_BLOCKS} edge has empty endpoint"));
                    }
                    if blocker == dep {
                        return Err(format!(
                            "dependency self-loop on '{blocker}' is forbidden"
                        ));
                    }
                    let pair = (dep.to_string(), blocker.to_string());
                    removed_deps.remove(&pair);
                    if !added_deps.contains(&pair) {
                        added_deps.push(pair);
                    }
                }
                CommitOp::DeleteEdge { src, dst: Handle::Node(raw_dep), kind: Some(k), .. }
                    if k.trim().eq_ignore_ascii_case(EDGE_KIND_BLOCKS) =>
                {
                    let pair = (raw_dep.trim().to_string(), src.trim().to_string());
                    added_deps.retain(|p| p != &pair);
                    removed_deps.insert(pair);
                }
                _ => {}
            }
        }

        // Reject non-store subtask_of / depends_on mutations that omit an atomic tasks:dag_epoch bump.
        if mutated_dag_edge && !is_store {
            let cur_node = state_read_node(sf, TASKS_DAG_EPOCH_NODE_ID).await?;
            let (cur_epoch, _, _) = read_dag_epoch_state(cur_node.as_ref());
            let next_epoch = projected
                .get(TASKS_DAG_EPOCH_NODE_ID)
                .filter(|p| !p.deleted)
                .and_then(|p| p.body.get("epoch").and_then(Value::as_u64));
            if next_epoch.is_none_or(|e| e <= cur_epoch) {
                return Err(format!(
                    "subtask_of/depends_on mutation must atomically bump '{TASKS_DAG_EPOCH_NODE_ID}' past epoch {cur_epoch}"
                ));
            }
        }

        // Validate single canonical status:* tag, tag/body agreement, and open-decision status on every touched live task node.
        for pn in projected.values() {
            if pn.deleted || !has_tag(&pn.tags, TAG_TASK) {
                continue;
            }
            let st_tags = status_tags_in(&pn.tags);
            if st_tags.len() > 1 {
                return Err(format!(
                    "task '{}' cannot carry multiple status tags {:?}",
                    pn.id, st_tags
                ));
            }
            let mut parsed_tag_st = None;
            for s in &st_tags {
                let Some(st) = TaskStatus::parse(s) else {
                    return Err(format!("task '{}' has invalid status tag 'status:{s}'", pn.id));
                };
                parsed_tag_st = Some(st);
            }
            let parsed_body_st = match pn.body.get("status").and_then(Value::as_str) {
                Some(raw_st) => {
                    let Some(st) = TaskStatus::parse(raw_st) else {
                        return Err(format!("task '{}' has invalid body.status '{raw_st}'", pn.id));
                    };
                    Some(st)
                }
                None => None,
            };
            if let (Some(ts), Some(bs)) = (parsed_tag_st, parsed_body_st) {
                if ts != bs {
                    return Err(format!(
                        "task '{}' has mismatched status tag ('{}') and body.status ('{}')",
                        pn.id,
                        ts.as_str(),
                        bs.as_str()
                    ));
                }
            }
            let eff_st = parsed_tag_st.or(parsed_body_st);
            if !is_store && has_open_decision(&pn.body) && eff_st != Some(TaskStatus::NeedsDecision)
            {
                return Err(format!(
                    "task '{}' has an open decision and must remain '{}' until resolved or archived",
                    pn.id,
                    TaskStatus::NeedsDecision.as_str()
                ));
            }
        }

        let overlay = StagedGraphOverlay {
            projected,
            added_subtask,
            removed_subtask,
            added_deps,
            removed_deps,
        };

        // 1. Validate endpoints exist and are live task nodes.
        for (child, parent) in &overlay.added_subtask {
            if !overlay.is_live_task(sf, child).await? {
                return Err(format!(
                    "subtask_of source '{child}' must be an existing non-deleted task node"
                ));
            }
            if !overlay.is_live_task(sf, parent).await? {
                return Err(format!(
                    "subtask_of target '{parent}' must be an existing non-deleted task node"
                ));
            }
        }
        for (dep, prereq) in &overlay.added_deps {
            if !overlay.is_live_task(sf, dep).await? {
                return Err(format!(
                    "depends_on source '{dep}' must be an existing non-deleted task node"
                ));
            }
            if !overlay.is_live_task(sf, prereq).await? {
                return Err(format!(
                    "depends_on target '{prereq}' must be an existing non-deleted task node"
                ));
            }
        }

        // 2. Validate containment tree: single parent, acyclicity, MAX_TASK_DEPTH <= 8,
        //    and cross-axis wait-for deadlocks for added subtask_of edges.
        for (child, parent) in &overlay.added_subtask {
            let _ = overlay.effective_parent(sf, child).await?;
            let anc = overlay.ancestors(sf, parent).await?;
            if anc.iter().any(|a| a == child) || parent == child {
                return Err(format!(
                    "subtask_of cycle detected: '{parent}' is a descendant of '{child}'"
                ));
            }
            let (subtree, sub_depth) = overlay.subtree_nodes_and_max_depth(sf, child).await?;
            let total_depth = anc.len() + 1 + sub_depth;
            if total_depth > MAX_TASK_DEPTH {
                return Err(format!(
                    "task containment depth {total_depth} exceeds MAX_TASK_DEPTH ({MAX_TASK_DEPTH})"
                ));
            }
            let mut anc_plus_parent: BTreeSet<String> = anc.iter().cloned().collect();
            anc_plus_parent.insert(parent.clone());
            // Veto direct depends_on between ancestor and descendant in either direction.
            for x in &subtree {
                for r in overlay.effective_prereqs(sf, x).await? {
                    if anc_plus_parent.contains(&r) {
                        return Err(format!(
                            "cross-axis violation: descendant '{x}' cannot depend_on ancestor '{r}'"
                        ));
                    }
                }
            }
            let mut anc_prereqs = Vec::new();
            for a in &anc_plus_parent {
                for r in overlay.effective_prereqs(sf, a).await? {
                    if subtree.contains(&r) {
                        return Err(format!(
                            "cross-axis violation: ancestor '{a}' cannot depend_on descendant '{r}'"
                        ));
                    }
                    anc_prereqs.push(r);
                }
            }
            // Wait-for deadlock: check child ->* parent and anc_prereqs ->* subtree.
            let parent_set = BTreeSet::from([parent.clone()]);
            if overlay
                .wait_for_reaches_any(sf, std::slice::from_ref(child), &parent_set)
                .await?
                .is_some()
            {
                return Err(format!(
                    "cross-axis wait-for deadlock adding subtask_of '{child}' -> '{parent}'"
                ));
            }
            if let Some(hit) = overlay
                .wait_for_reaches_any(sf, &anc_prereqs, &subtree)
                .await?
            {
                return Err(format!(
                    "cross-axis wait-for deadlock via inherited ancestor prerequisite reaching '{hit}'"
                ));
            }
        }

        // 3. Validate depends_on: no ancestor/descendant dependency, no wait-for cycle.
        for (dep, prereq) in &overlay.added_deps {
            let dep_anc: BTreeSet<String> = overlay.ancestors(sf, dep).await?.into_iter().collect();
            if dep_anc.contains(prereq) {
                return Err(format!(
                    "cross-axis violation: '{dep}' cannot depend_on its ancestor '{prereq}'"
                ));
            }
            let (dep_subtree, _) = overlay.subtree_nodes_and_max_depth(sf, dep).await?;
            if dep_subtree.contains(prereq) {
                return Err(format!(
                    "cross-axis violation: '{dep}' cannot depend_on its descendant '{prereq}'"
                ));
            }
            if let Some(hit) = overlay
                .wait_for_reaches_any(sf, std::slice::from_ref(prereq), &dep_subtree)
                .await?
            {
                return Err(format!(
                    "dependency/cross-axis cycle detected: '{dep}' -> '{prereq}' reaches '{hit}'"
                ));
            }
        }

        // 4. Validate premature start on affected leaves (status in in_progress | in_review | approved
        //    while any own or ancestor depends_on prerequisite is missing or unsatisfied).
        let mut leaf_candidates: BTreeSet<String> = overlay.projected.keys().cloned().collect();
        for (dep, _) in &overlay.added_deps {
            if let Ok((sub, _)) = overlay.subtree_nodes_and_max_depth(sf, dep).await {
                leaf_candidates.extend(sub);
            }
        }
        for (child, _) in &overlay.added_subtask {
            if let Ok((sub, _)) = overlay.subtree_nodes_and_max_depth(sf, child).await {
                leaf_candidates.extend(sub);
            }
        }
        let caller_override_ok = if forced_tasks.is_empty() {
            false
        } else {
            let caller_tags = state_read_node(sf, caller.trim())
                .await?
                .map(|n| n.tags)
                .unwrap_or_default();
            caller_can_force_with_roles(&caller, &caller_tags, &self.override_roles)
        };
        for gid in leaf_candidates {
            if caller_override_ok && forced_tasks.contains(&gid) {
                continue;
            }
            let Some((tags, body)) = overlay.read_effective_node(sf, &gid).await? else {
                continue;
            };
            if !has_tag(&tags, TAG_TASK) {
                continue;
            }
            if !overlay.effective_children(sf, &gid).await?.is_empty() {
                continue;
            }
            let Some(st) = status_of_raw(&tags, &body) else {
                continue;
            };
            if !st.requires_prerequisites_done() {
                continue;
            }
            let mut requires_promoted = requires_promoted_prereqs(&tags);
            let mut prereqs = overlay.effective_prereqs(sf, &gid).await?;
            for a in overlay.ancestors(sf, &gid).await? {
                if !requires_promoted {
                    if let Some((atags, _)) = overlay.read_effective_node(sf, &a).await? {
                        requires_promoted = requires_promoted_prereqs(&atags);
                    }
                }
                prereqs.extend(overlay.effective_prereqs(sf, &a).await?);
            }
            for rid in prereqs {
                let Some((rtags, rbody)) = overlay.read_effective_node(sf, &rid).await? else {
                    return Err(format!(
                        "task '{gid}' cannot enter '{st}' while prerequisite '{rid}' is missing or deleted"
                    ));
                };
                if !has_tag(&rtags, TAG_TASK) {
                    return Err(format!(
                        "task '{gid}' cannot enter '{st}' while prerequisite '{rid}' is not a task"
                    ));
                }
                if !is_prereq_satisfied_raw(&rtags, &rbody, requires_promoted) {
                    let rst = status_of_raw(&rtags, &rbody)
                        .map(|s| s.as_str().to_string())
                        .or_else(|| raw_status_label(&rtags, &rbody))
                        .unwrap_or_else(|| "unset".to_string());
                    let req = if requires_promoted {
                        format!("must be done; tagged {TAG_REQUIRES_PROMOTED}")
                    } else {
                        "must be done or approved with submitted_change".to_string()
                    };
                    return Err(format!(
                        "task '{gid}' cannot enter '{st}' while prerequisite '{rid}' is '{rst}' ({req})"
                    ));
                }
            }
        }

        // 5. Reject spoofed container state (tag or body.rollup) from non-store callers.
        if !is_store {
            for pn in overlay.projected.values() {
                let prev_has = has_tag(&pn.prev_tags, TAG_TASK_CONTAINER);
                let next_has = !pn.deleted && has_tag(&pn.tags, TAG_TASK_CONTAINER);
                if prev_has != next_has {
                    return Err(format!(
                        "only store may add or remove '{TAG_TASK_CONTAINER}' on '{}'",
                        pn.id
                    ));
                }
                if !pn.deleted && has_tag(&pn.tags, TAG_TASK) {
                    let prev_rollup = pn.prev_body.get("rollup").filter(|v| !v.is_null());
                    let next_rollup = pn.body.get("rollup").filter(|v| !v.is_null());
                    if prev_rollup != next_rollup {
                        return Err(format!(
                            "only store may add or mutate body.rollup on '{}'",
                            pn.id
                        ));
                    }
                }
                if pn.existed && !pn.deleted && has_tag(&pn.tags, TAG_TASK) {
                    let has_children = !overlay.effective_children(sf, &pn.id).await?.is_empty();
                    if prev_has || has_children {
                        let prev_st = status_of_raw(&pn.prev_tags, &pn.prev_body);
                        let next_st = status_of_raw(&pn.tags, &pn.body);
                        if prev_st != next_st {
                            let archiving = next_st == Some(TaskStatus::Archived);
                            let opening_decision = !has_open_decision(&pn.prev_body)
                                && has_open_decision(&pn.body)
                                && next_st == Some(TaskStatus::NeedsDecision);
                            let clearing_decision =
                                has_open_decision(&pn.prev_body) && !has_open_decision(&pn.body);
                            if !archiving && !opening_decision && !clearing_decision {
                                return Err(format!(
                                    "cannot directly overwrite container task '{}' status from {:?} to {:?}",
                                    pn.id, prev_st, next_st
                                ));
                            }
                        }
                    }
                }
            }
        }

        // 6. Enforce typed `depends_on` DAG prerequisites over prose-only `parked_reason` /
        //    `blocked_reason` `task-*` references (fail-closed without matching `depends_on`).
        //    Untouched or cleared legacy reasons pass cleanly so pre-existing tasks remain closable.
        if !is_store {
            let mut reason_candidates: BTreeSet<String> = BTreeSet::new();
            for pn in overlay.projected.values() {
                if pn.deleted || !has_tag(&pn.tags, TAG_TASK) {
                    continue;
                }
                for field in ["parked_reason", "blocked_reason"] {
                    let prev_r = pn
                        .prev_body
                        .get(field)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let next_r = pn
                        .body
                        .get(field)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if next_r.is_some() && next_r != prev_r {
                        reason_candidates.insert(pn.id.clone());
                    }
                }
            }
            let mut dep_removed_tasks: BTreeSet<String> = BTreeSet::new();
            for (dep, _) in &overlay.removed_deps {
                if let Ok((sub, _)) = overlay.subtree_nodes_and_max_depth(sf, dep).await {
                    dep_removed_tasks.extend(sub);
                } else {
                    dep_removed_tasks.insert(dep.clone());
                }
            }
            for (child, _) in &overlay.removed_subtask {
                if let Ok((sub, _)) = overlay.subtree_nodes_and_max_depth(sf, child).await {
                    dep_removed_tasks.extend(sub);
                } else {
                    dep_removed_tasks.insert(child.clone());
                }
            }
            reason_candidates.extend(dep_removed_tasks.iter().cloned());

            for gid in reason_candidates {
                if caller_override_ok && forced_tasks.contains(&gid) {
                    continue;
                }
                let Some((tags, body)) = overlay.read_effective_node(sf, &gid).await? else {
                    continue;
                };
                if !has_tag(&tags, TAG_TASK) {
                    continue;
                }
                let mut prereq_set: BTreeSet<String> =
                    overlay.effective_prereqs(sf, &gid).await?.into_iter().collect();
                for anc in overlay.ancestors(sf, &gid).await? {
                    prereq_set.extend(overlay.effective_prereqs(sf, &anc).await?);
                }
                let pn = overlay.projected.get(&gid);
                let lost_dep = dep_removed_tasks.contains(&gid);
                for field in ["parked_reason", "blocked_reason"] {
                    let next_r = body
                        .get(field)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let Some(reason) = next_r else {
                        continue;
                    };
                    let prev_r = pn.and_then(|p| {
                        p.prev_body
                            .get(field)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                    let modified = pn.is_some_and(|_| prev_r != Some(reason));
                    if modified || lost_dep {
                        validate_reason_task_deps(&gid, field, reason, &prereq_set)?;
                    }
                }
            }
        }

        Ok(Output::default())
    }

    async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let Ok(ev) = serde_json::from_value::<StoreEvent>(payload.clone()) else {
            return Ok(Output::default());
        };
        let mut out = Output::default();
        let mut start_parents: BTreeSet<String> = BTreeSet::new();
        let mut unblock_leaf_candidates: BTreeSet<String> = BTreeSet::new();
        let mut deleted_dep_candidates: BTreeSet<String> = BTreeSet::new();
        let mut node_put_unblock_candidates: BTreeSet<String> = BTreeSet::new();

        match StoreEventKind::parse(&ev.kind) {
            Some(ev_kind @ (StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted)) => {
                let kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
                let src = ev.payload.get("src").and_then(Value::as_str).unwrap_or("").trim();
                let dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("").trim();
                if kind.eq_ignore_ascii_case(EDGE_KIND_SUBTASK_OF) {
                    if let Some(pid) = parse_node_handle(dst) {
                        start_parents.insert(pid.to_string());
                    }
                    if ev_kind == StoreEventKind::EdgeDeleted && !src.is_empty() {
                        collect_leaf_descendants_state(sf, src, &mut unblock_leaf_candidates)
                            .await?;
                    }
                } else if kind.eq_ignore_ascii_case(EDGE_KIND_DEPENDS_ON)
                    && ev_kind == StoreEventKind::EdgeDeleted
                    && !src.is_empty()
                {
                    collect_leaf_descendants_state(sf, src, &mut deleted_dep_candidates).await?;
                } else if kind.eq_ignore_ascii_case(EDGE_KIND_BLOCKS)
                    && ev_kind == StoreEventKind::EdgeDeleted
                {
                    if let Some(dep_id) = parse_node_handle(dst) {
                        collect_leaf_descendants_state(sf, dep_id, &mut deleted_dep_candidates)
                            .await?;
                    }
                }
            }
            Some(
                ev_kind @ (StoreEventKind::NodePut
                | StoreEventKind::NodeTagsAdded
                | StoreEventKind::NodeTagsRemoved
                | StoreEventKind::NodeDeleted),
            ) => {
                let nid = ev.target.trim();
                if nid.is_empty() || nid == TASKS_DAG_EPOCH_NODE_ID || nid.starts_with("tasks:") {
                    return Ok(Output::default());
                }
                if let Some(parent) = direct_parent_of_state(sf, nid).await? {
                    start_parents.insert(parent);
                }
                if ev_kind != StoreEventKind::NodeDeleted {
                    if let Some(node) = state_read_node(sf, nid).await? {
                        if !node.deleted && has_tag(&node.tags, TAG_TASK) {
                            let is_live_container = is_container_node(&node)
                                || !state_read_edges(
                                    sf,
                                    &format!("edges?dst=node:{nid}&kind={EDGE_KIND_SUBTASK_OF}"),
                                )
                                .await?
                                .is_empty();
                            if is_live_container {
                                start_parents.insert(nid.to_string());
                            }
                            if matches!(
                                ev_kind,
                                StoreEventKind::NodePut | StoreEventKind::NodeTagsAdded
                            ) {
                                if let Some(sig) =
                                    decision_pulse_signal_for_node(&node, now_unix_ms())
                                {
                                    out = out.with_emit(sig);
                                }
                            }
                            // `node_tags_delta_payload` stores removed tags in `delta` and the
                            // remaining post-removal set in `tags`.
                            let removed_requires_promoted = ev_kind
                                == StoreEventKind::NodeTagsRemoved
                                && ev
                                    .payload
                                    .get("delta")
                                    .and_then(Value::as_array)
                                    .is_some_and(|arr| {
                                        arr.iter().any(|v| {
                                            v.as_str().is_some_and(|t| {
                                                t.eq_ignore_ascii_case(TAG_REQUIRES_PROMOTED)
                                            })
                                        })
                                    });
                            if removed_requires_promoted {
                                if is_live_container {
                                    collect_leaf_descendants_state(
                                        sf,
                                        nid,
                                        &mut unblock_leaf_candidates,
                                    )
                                    .await?;
                                } else {
                                    unblock_leaf_candidates.insert(nid.to_string());
                                }
                            } else if ev_kind == StoreEventKind::NodePut
                                && !requires_promoted_prereqs(&node.tags)
                            {
                                // `task_update(remove_tags = ["requires:promoted"])` commits a
                                // `PutNode` (`NodePut`), not `NodeTagsRemoved`.
                                if is_live_container {
                                    if status_of_node(&node) == TaskStatus::Blocked
                                        || rollup_blocked_leaf_count(&node) > 0
                                    {
                                        collect_leaf_descendants_state(
                                            sf,
                                            nid,
                                            &mut node_put_unblock_candidates,
                                        )
                                        .await?;
                                    }
                                } else if status_of_node(&node) == TaskStatus::Blocked
                                    && matches!(
                                        blocked_kind_of(&node),
                                        Some(BlockedKind::Dependency) | None
                                    )
                                {
                                    node_put_unblock_candidates.insert(nid.to_string());
                                }
                            }
                        }
                        if is_prereq_satisfied(&node, false) {
                            let dep_edges = state_read_edges(
                                sf,
                                &format!("edges?dst=node:{nid}&kind={EDGE_KIND_DEPENDS_ON}"),
                            )
                            .await?;
                            for de in dep_edges {
                                collect_leaf_descendants_state(
                                    sf,
                                    &de.src,
                                    &mut unblock_leaf_candidates,
                                )
                                .await?;
                            }
                            let block_edges = state_read_edges(
                                sf,
                                &format!("edges?src={nid}&kind={EDGE_KIND_BLOCKS}"),
                            )
                            .await?;
                            for be in block_edges {
                                if let Some(dep_id) = parse_node_handle(&be.dst) {
                                    collect_leaf_descendants_state(
                                        sf,
                                        dep_id,
                                        &mut unblock_leaf_candidates,
                                    )
                                    .await?;
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }

        // 1. Auto-unblock eligible dependency-blocked leaf dependents (never needs_decision/parked/circuit-open).
        let mut candidates: BTreeMap<String, UnblockTrigger> = BTreeMap::new();
        for dep_id in node_put_unblock_candidates {
            candidates.insert(dep_id, UnblockTrigger::NodePut);
        }
        for dep_id in unblock_leaf_candidates {
            candidates.insert(dep_id, UnblockTrigger::Standard);
        }
        for dep_id in deleted_dep_candidates {
            candidates.insert(dep_id, UnblockTrigger::DepDeleted);
        }
        for (dep_id, trigger) in candidates {
            if let Some(apply) = try_build_unblock_commit(sf, &dep_id, ev.seq, trigger).await? {
                out = out.with_emit(apply.into_event());
            }
        }

        // 2. Single-commit batched ancestor rollup across all affected parent chains (`+1` depth).
        if !start_parents.is_empty() {
            if let Some(apply) = build_batched_rollup_commit(sf, &start_parents, ev.seq).await? {
                out = out.with_emit(apply.into_event());
            }
        }

        Ok(out)
    }
}

async fn direct_parent_of_state(sf: &StateFn, id: &str) -> Result<Option<String>, String> {
    for e in state_read_edges(sf, &format!("edges?src={id}&kind={EDGE_KIND_SUBTASK_OF}")).await? {
        if let Some(pid) = parse_node_handle(&e.dst) {
            return Ok(Some(pid.to_string()));
        }
    }
    Ok(None)
}

async fn collect_leaf_descendants_state(
    sf: &StateFn,
    root_id: &str,
    out: &mut BTreeSet<String>,
) -> Result<(), String> {
    let mut visited = BTreeSet::from([root_id.to_string()]);
    let mut q = VecDeque::from([root_id.to_string()]);
    while let Some(cur) = q.pop_front() {
        let child_edges = state_read_edges(
            sf,
            &format!("edges?dst=node:{cur}&kind={EDGE_KIND_SUBTASK_OF}"),
        )
        .await?;
        let mut live_children = Vec::new();
        for ce in child_edges {
            if let Some(cn) = state_read_node(sf, &ce.src).await? {
                if !cn.deleted && has_tag(&cn.tags, TAG_TASK) {
                    live_children.push(cn.id);
                }
            }
        }
        if live_children.is_empty() {
            out.insert(cur);
        } else {
            for cid in live_children {
                if visited.insert(cid.clone()) {
                    q.push_back(cid);
                }
            }
        }
    }
    Ok(())
}

async fn collect_all_prereqs_state(
    sf: &StateFn,
    task_id: &str,
) -> Result<(Vec<(String, Option<String>)>, bool), String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut anc_requires_promoted = false;
    for e in state_read_edges(sf, &format!("edges?src={task_id}&kind={EDGE_KIND_DEPENDS_ON}")).await?
    {
        if let Some(rid) = parse_node_handle(&e.dst) {
            let key = (rid.to_string(), None);
            if seen.insert(key.clone()) {
                out.push(key);
            }
        }
    }
    let mut cur = task_id.to_string();
    let mut visited = BTreeSet::from([cur.clone()]);
    for _ in 0..=MAX_TASK_DEPTH {
        let Some(anc) = direct_parent_of_state(sf, &cur).await? else {
            break;
        };
        if !visited.insert(anc.clone()) {
            break;
        }
        if !anc_requires_promoted {
            if let Some(an) = state_read_node(sf, &anc).await? {
                if !an.deleted && has_tag(&an.tags, TAG_TASK) {
                    anc_requires_promoted = requires_promoted_prereqs(&an.tags);
                }
            }
        }
        for e in
            state_read_edges(sf, &format!("edges?src={anc}&kind={EDGE_KIND_DEPENDS_ON}")).await?
        {
            if let Some(rid) = parse_node_handle(&e.dst) {
                let key = (rid.to_string(), Some(anc.clone()));
                if seen.insert(key.clone()) {
                    out.push(key);
                }
            }
        }
        cur = anc;
    }
    Ok((out, anc_requires_promoted))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnblockTrigger {
    Standard,
    DepDeleted,
    NodePut,
}

fn rollup_blocked_leaf_count(node: &Node) -> u64 {
    node.body
        .get("rollup")
        .and_then(|r| r.get("leaf_counts"))
        .and_then(|c| c.get(TaskStatus::Blocked.as_str()))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

async fn try_build_unblock_commit(
    sf: &StateFn,
    dep_id: &str,
    source_seq: u64,
    trigger: UnblockTrigger,
) -> Result<Option<StoreAfterCommit>, String> {
    let Some(dep) = state_read_node(sf, dep_id).await? else {
        return Ok(None);
    };
    if dep.deleted || !has_tag(&dep.tags, TAG_TASK) {
        return Ok(None);
    }
    let st = status_of_node(&dep);
    if st != TaskStatus::Blocked || has_open_decision(&dep.body) {
        return Ok(None);
    }
    if has_tag(&dep.tags, TAG_PARKED)
        || has_tag(&dep.tags, TAG_CIRCUIT_OPEN)
        || dep.body.get("parked").and_then(Value::as_bool) == Some(true)
        || dep.body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || has_verified_submitted_change(&dep.body)
    {
        return Ok(None);
    }
    let bkind = blocked_kind_of(&dep);
    if !matches!(bkind, Some(BlockedKind::Dependency) | None) {
        return Ok(None);
    }
    // Never treat an untyped blocked task carrying an unrecognized `blocked_kind` or a recorded
    // failure (e.g. a promotion rollback patched without `blocked_kind`/`parked`) as a pure
    // dependency hold.
    if bkind.is_none()
        && (dep
            .body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            || summarize_node_failure(&dep, trigger == UnblockTrigger::NodePut, 64).is_some())
    {
        return Ok(None);
    }
    // Check zero live children (leaf only).
    for ce in state_read_edges(
        sf,
        &format!("edges?dst=node:{dep_id}&kind={EDGE_KIND_SUBTASK_OF}"),
    )
    .await?
    {
        if let Some(cn) = state_read_node(sf, &ce.src).await? {
            if !cn.deleted && has_tag(&cn.tags, TAG_TASK) {
                return Ok(None);
            }
        }
    }

    let (mut prereqs, anc_requires_promoted) = collect_all_prereqs_state(sf, dep_id).await?;
    let requires_promoted = requires_promoted_prereqs(&dep.tags) || anc_requires_promoted;
    for be in state_read_edges(sf, &format!("edges?dst=node:{dep_id}&kind={EDGE_KIND_BLOCKS}")).await?
    {
        let blocker = be.src.trim();
        if !blocker.is_empty() {
            prereqs.push((blocker.to_string(), None));
        }
    }
    if prereqs.is_empty()
        && (trigger == UnblockTrigger::NodePut
            || (bkind.is_none() && trigger != UnblockTrigger::DepDeleted))
    {
        return Ok(None);
    }
    for (rid, _) in &prereqs {
        let Some(rn) = state_read_node(sf, rid).await? else {
            return Ok(None);
        };
        if !is_prereq_satisfied(&rn, requires_promoted) {
            return Ok(None);
        }
    }

    let mut new_tags: Vec<String> = dep
        .tags
        .iter()
        .filter(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS))
        .cloned()
        .collect();
    new_tags.push(TaskStatus::Todo.tag().to_string());
    new_tags.sort();
    new_tags.dedup();

    let mut new_body = dep.body.clone();
    if let Some(obj) = new_body.as_object_mut() {
        obj.insert("status".into(), json!(TaskStatus::Todo.as_str()));
        obj.remove("blocked_kind");
        obj.remove("blocked_reason");
    }
    let ev_payload = json!({
        "task_id": dep.id,
        "node_id": dep.id,
        "status": TaskStatus::Todo.as_str(),
        "source_seq": source_seq,
    });
    let ops = vec![
        CommitOp::PutNode {
            id: Some(dep.id.clone()),
            tags: new_tags,
            owner: dep.owner.clone(),
            body: new_body,
        },
        CommitOp::EmitEvent {
            kind: EVENT_TASK_UNBLOCKED.into(),
            target: dep.id.clone(),
            payload: ev_payload.clone(),
            actor: STORE_PRINCIPAL.into(),
        },
    ];
    Ok(Some(StoreAfterCommit {
        preconditions: vec![Precondition::NodeVersion { id: dep.id, expected: dep.version }],
        ops,
        on_ok_emit: vec![Event::new(EVENT_TASK_UNBLOCKED, ev_payload)],
    }))
}

#[derive(Default)]
struct SubtreeMetrics {
    leaf_counts: BTreeMap<String, u64>,
    leaf_done: u64,
    leaf_total: u64,
    active_leaves: u64,
    descendant_decisions: u64,
    frontier: Vec<FrontierSummary>,
}

async fn collect_subtree_metrics(
    sf: &StateFn,
    container_id: &str,
    visited: &mut BTreeSet<String>,
    staged_statuses: &BTreeMap<String, TaskStatus>,
) -> Result<SubtreeMetrics, String> {
    let mut metrics = SubtreeMetrics::default();
    let child_edges = state_read_edges(
        sf,
        &format!("edges?dst=node:{container_id}&kind={EDGE_KIND_SUBTASK_OF}"),
    )
    .await?;
    let mut children = Vec::new();
    for ce in child_edges {
        if let Some(cn) = state_read_node(sf, &ce.src).await? {
            if !cn.deleted && has_tag(&cn.tags, TAG_TASK) {
                children.push(cn);
            }
        }
    }
    children.sort_by(|a, b| a.id.cmp(&b.id));
    for child in children {
        let st = staged_statuses
            .get(&child.id)
            .copied()
            .unwrap_or_else(|| status_of_node(&child));
        if matches!(st, TaskStatus::Archived | TaskStatus::Cancelled) {
            continue;
        }
        if !visited.insert(child.id.clone()) {
            continue;
        }
        let grand_edges = state_read_edges(
            sf,
            &format!("edges?dst=node:{id}&kind={EDGE_KIND_SUBTASK_OF}", id = child.id),
        )
        .await?;
        let mut has_live_grandchildren = false;
        for ge in &grand_edges {
            if let Some(gn) = state_read_node(sf, &ge.src).await? {
                if !gn.deleted && has_tag(&gn.tags, TAG_TASK) {
                    has_live_grandchildren = true;
                    break;
                }
            }
        }
        if has_live_grandchildren {
            if has_open_decision(&child.body) {
                metrics.descendant_decisions += 1;
            }
            let sub = Box::pin(collect_subtree_metrics(
                sf,
                &child.id,
                visited,
                staged_statuses,
            ))
            .await?;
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
            *metrics.leaf_counts.entry(st.as_str().to_string()).or_insert(0) += 1;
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
                        .map(str::to_string),
                });
            }
        }
    }
    Ok(metrics)
}

pub fn compute_container_status(own_decision: bool, active_children: &[TaskStatus]) -> TaskStatus {
    if own_decision || active_children.contains(&TaskStatus::NeedsDecision) {
        return TaskStatus::NeedsDecision;
    }
    if active_children.is_empty() {
        return TaskStatus::Archived;
    }
    if active_children.iter().all(|&s| s == TaskStatus::Done) {
        return TaskStatus::Done;
    }
    if active_children.iter().all(|&s| s == TaskStatus::Done || s == TaskStatus::Blocked) {
        return TaskStatus::Blocked;
    }
    if active_children.contains(&TaskStatus::InProgress) {
        return TaskStatus::InProgress;
    }
    if active_children.contains(&TaskStatus::InReview) {
        return TaskStatus::InReview;
    }
    if active_children.iter().all(|&s| s == TaskStatus::Done || s == TaskStatus::Approved) {
        return TaskStatus::Approved;
    }
    if active_children
        .iter()
        .any(|&s| s == TaskStatus::Done || s == TaskStatus::Approved)
    {
        return TaskStatus::InProgress;
    }
    TaskStatus::Todo
}

async fn node_depth_state(sf: &StateFn, id: &str) -> Result<usize, String> {
    let mut depth = 0usize;
    let mut cur = id.to_string();
    let mut seen = BTreeSet::from([cur.clone()]);
    for _ in 0..=MAX_TASK_DEPTH {
        let Some(p) = direct_parent_of_state(sf, &cur).await? else {
            break;
        };
        if !seen.insert(p.clone()) {
            break;
        }
        depth += 1;
        cur = p;
    }
    Ok(depth)
}

async fn build_batched_rollup_commit(
    sf: &StateFn,
    start_parents: &BTreeSet<String>,
    source_seq: u64,
) -> Result<Option<StoreAfterCommit>, String> {
    // Walk strictly deepest-first across all start parent chains so child containers are always
    // evaluated and staged before their ancestors.
    let mut buckets: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for sp in start_parents {
        let d = node_depth_state(sf, sp).await?;
        buckets.entry(d).or_default().insert(sp.clone());
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut staged: BTreeMap<String, (Node, Vec<String>, Value, TaskStatus, TaskStatus)> =
        BTreeMap::new();
    let mut hops = 0usize;

    while let Some((depth, mut ids)) = buckets.pop_last() {
        let Some(pid) = ids.pop_first() else {
            continue;
        };
        if !ids.is_empty() {
            buckets.insert(depth, ids);
        }
        if !seen.insert(pid.clone()) {
            continue;
        }
        hops += 1;
        if hops > (MAX_TASK_DEPTH + 2) * start_parents.len().max(1) {
            break;
        }
        let Some(pnode) = state_read_node(sf, &pid).await? else {
            continue;
        };
        if pnode.deleted || !has_tag(&pnode.tags, TAG_TASK) {
            continue;
        }
        let prev_status = status_of_node(&pnode);

        let child_edges = state_read_edges(
            sf,
            &format!("edges?dst=node:{pid}&kind={EDGE_KIND_SUBTASK_OF}"),
        )
        .await?;
        let mut live_children = Vec::new();
        for ce in child_edges {
            if let Some(cn) = state_read_node(sf, &ce.src).await? {
                if !cn.deleted && has_tag(&cn.tags, TAG_TASK) {
                    live_children.push(cn);
                }
            }
        }

        let mut new_tags = pnode.tags.clone();
        let mut new_body = pnode.body.clone();
        let next_status: TaskStatus;

        if live_children.is_empty() {
            // Last-child removal (`specs/tasks.md`): clear task:container & rollup,
            // tag `manual`, preserve `done` else `needs_decision` (if own decision) else `todo`.
            next_status = if prev_status == TaskStatus::Done {
                TaskStatus::Done
            } else if has_open_decision(&pnode.body) {
                TaskStatus::NeedsDecision
            } else {
                TaskStatus::Todo
            };
            new_tags.retain(|t| {
                !t.eq_ignore_ascii_case(TAG_TASK_CONTAINER)
                    && !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS)
            });
            new_tags.push(TAG_MANUAL.to_string());
            new_tags.push(next_status.tag().to_string());
            if let Some(obj) = new_body.as_object_mut() {
                obj.remove("rollup");
                obj.insert("status".into(), json!(next_status.as_str()));
            }
        } else {
            let own_decision = has_open_decision(&pnode.body);
            let mut direct_counts: BTreeMap<String, u64> = BTreeMap::new();
            let mut active_child_statuses: Vec<TaskStatus> = Vec::new();
            for ch in &live_children {
                let cs = staged
                    .get(&ch.id)
                    .map(|(_, _, _, _, ns)| *ns)
                    .unwrap_or_else(|| status_of_node(ch));
                if !matches!(cs, TaskStatus::Archived | TaskStatus::Cancelled) {
                    *direct_counts.entry(cs.as_str().to_string()).or_insert(0) += 1;
                    active_child_statuses.push(cs);
                }
            }
            next_status = compute_container_status(own_decision, &active_child_statuses);

            let mut vis = BTreeSet::from([pid.clone()]);
            let staged_statuses: BTreeMap<String, TaskStatus> = staged
                .iter()
                .map(|(k, (_, _, _, _, ns))| (k.clone(), *ns))
                .collect();
            let metrics = collect_subtree_metrics(sf, &pid, &mut vis, &staged_statuses).await?;
            let rollup = TaskRollup {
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
            let rollup_val = serde_json::to_value(&rollup).map_err(|e| e.to_string())?;
            new_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS));
            if !has_tag(&new_tags, TAG_TASK_CONTAINER) {
                new_tags.push(TAG_TASK_CONTAINER.to_string());
            }
            new_tags.push(next_status.tag().to_string());
            if let Some(obj) = new_body.as_object_mut() {
                obj.insert("rollup".into(), rollup_val);
                obj.insert("status".into(), json!(next_status.as_str()));
                obj.remove("blocked_kind");
                obj.remove("blocked_reason");
            }
        }

        new_tags.sort();
        new_tags.dedup();
        let mut orig_tags = pnode.tags.clone();
        orig_tags.sort();
        orig_tags.dedup();

        let changed = new_tags != orig_tags || new_body != pnode.body;
        if changed {
            staged.insert(pid.clone(), (pnode, new_tags, new_body, prev_status, next_status));
        }

        if let Some(grand_id) = direct_parent_of_state(sf, &pid).await? {
            buckets.entry(depth.saturating_sub(1)).or_default().insert(grand_id);
        }
    }

    if staged.is_empty() {
        return Ok(None);
    }

    let mut preconditions = Vec::with_capacity(staged.len());
    let mut ops = Vec::with_capacity(staged.len() * 2);
    let mut on_ok_emit = Vec::new();

    for (pid, (pnode, new_tags, new_body, prev_status, next_status)) in staged {
        preconditions.push(Precondition::NodeVersion {
            id: pid.clone(),
            expected: pnode.version,
        });
        ops.push(CommitOp::PutNode {
            id: Some(pid.clone()),
            tags: new_tags,
            owner: pnode.owner.clone(),
            body: new_body,
        });
        let kind = if prev_status == TaskStatus::Done && next_status != TaskStatus::Done {
            EVENT_TASK_REOPENED
        } else if prev_status != TaskStatus::Done && next_status == TaskStatus::Done {
            EVENT_TASK_DONE
        } else {
            EVENT_TASK_UPDATED
        };
        let ev_payload = json!({
            "task_id": pid,
            "node_id": pid,
            "prev_status": prev_status.as_str(),
            "status": next_status.as_str(),
            "source_seq": source_seq,
        });
        ops.push(CommitOp::EmitEvent {
            kind: kind.into(),
            target: pid.clone(),
            payload: ev_payload.clone(),
            actor: STORE_PRINCIPAL.into(),
        });
        on_ok_emit.push(Event::new(kind, ev_payload));
    }

    Ok(Some(StoreAfterCommit { preconditions, ops, on_ok_emit }))
}

fn collect_node_waiting_on(
    store: &dyn StoreBackend,
    node: &Node,
    extra_waiting_on: &[String],
) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let t = raw.trim();
        let t = t.strip_prefix("node:").unwrap_or(t).trim();
        if !t.is_empty() && seen.insert(t.to_string()) {
            out.push(t.to_string());
        }
    };
    for target in body_waiting_on_targets(&node.body) {
        push(&target);
    }
    for edge in store.edge_list_kind(Some(&node.id), None, Some("awaits"))? {
        push(&edge.dst);
    }
    for target in extra_waiting_on {
        push(target);
    }
    Ok(out)
}

fn node_has_unsatisfied_direct_dep(
    store: &dyn StoreBackend,
    node_id: &str,
    requires_promoted: bool,
) -> Result<bool, String> {
    for e in store.edge_list_kind(Some(node_id), None, Some(EDGE_KIND_DEPENDS_ON))? {
        if let Some(rid) = parse_node_handle(&e.dst) {
            if !store.node_get(rid)?.is_some_and(|rn| is_prereq_satisfied(&rn, requires_promoted)) {
                return Ok(true);
            }
        }
    }
    let dst = Handle::Node(node_id.to_string()).as_str();
    for e in store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_BLOCKS))? {
        let blocker = e.src.trim();
        if !blocker.is_empty()
            && !store
                .node_get(blocker)?
                .is_some_and(|rn| is_prereq_satisfied(&rn, requires_promoted))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Computes task readiness reflecting `status`, `waiting_on` (`body.waiting_on` + `awaits` edges),
/// `external_hold`, live subtasks, and own + inherited ancestor `depends_on`/`blocks`
/// prerequisites, plus transitive `unblocks_count` (`task_readiness`).
pub fn compute_task_readiness(store: &dyn StoreBackend, task_id: &str) -> Result<TaskReadiness, String> {
    compute_task_readiness_with_waits(store, task_id, &[])
}

/// Variant of [`compute_task_readiness`] that also merges caller-projected wait targets (e.g.
/// from the wait-state owner plugin) without parsing raw wait tags inside `packages/tasks`.
pub fn compute_task_readiness_with_waits(
    store: &dyn StoreBackend,
    task_id: &str,
    extra_waiting_on: &[String],
) -> Result<TaskReadiness, String> {
    let id = task_id.trim();
    if id.is_empty() {
        return Err("task_id must not be empty".into());
    }
    let Some(root) = store.node_get(id)? else {
        return Err(format!("task '{id}' not found"));
    };
    if root.deleted || !has_tag(&root.tags, TAG_TASK) {
        return Err(format!("node '{id}' is not a task"));
    }

    // Gather own + ancestor depends_on prerequisites (`<= MAX_TASK_DEPTH` hops).
    let mut prereq_entries: Vec<(String, Option<String>)> = Vec::new();
    let mut seen_prereq = BTreeSet::new();
    for e in store.edge_list_kind(Some(id), None, Some(EDGE_KIND_DEPENDS_ON))? {
        if let Some(rid) = parse_node_handle(&e.dst) {
            let key = (rid.to_string(), None);
            if seen_prereq.insert(key.clone()) {
                prereq_entries.push(key);
            }
        }
    }
    let root_dst = Handle::Node(id.to_string()).as_str();
    for e in store.edge_list_kind(None, Some(&root_dst), Some(EDGE_KIND_BLOCKS))? {
        let blocker = e.src.trim();
        if !blocker.is_empty() {
            let key = (blocker.to_string(), None);
            if seen_prereq.insert(key.clone()) {
                prereq_entries.push(key);
            }
        }
    }
    let mut requires_promoted = requires_promoted_prereqs(&root.tags);
    let mut cur = id.to_string();
    let mut anc_seen = BTreeSet::from([cur.clone()]);
    for _ in 0..=MAX_TASK_DEPTH {
        let parents = store.edge_list_kind(Some(&cur), None, Some(EDGE_KIND_SUBTASK_OF))?;
        let Some(pe) = parents.into_iter().next() else {
            break;
        };
        let Some(anc) = parse_node_handle(&pe.dst).map(str::to_string) else {
            break;
        };
        if !anc_seen.insert(anc.clone()) {
            break;
        }
        if !requires_promoted {
            if let Some(an) = store.node_get(&anc)? {
                if !an.deleted && has_tag(&an.tags, TAG_TASK) {
                    requires_promoted = requires_promoted_prereqs(&an.tags);
                }
            }
        }
        for e in store.edge_list_kind(Some(&anc), None, Some(EDGE_KIND_DEPENDS_ON))? {
            if let Some(rid) = parse_node_handle(&e.dst) {
                let key = (rid.to_string(), Some(anc.clone()));
                if seen_prereq.insert(key.clone()) {
                    prereq_entries.push(key);
                }
            }
        }
        let anc_dst = Handle::Node(anc.clone()).as_str();
        for e in store.edge_list_kind(None, Some(&anc_dst), Some(EDGE_KIND_BLOCKS))? {
            let blocker = e.src.trim();
            if !blocker.is_empty() {
                let key = (blocker.to_string(), Some(anc.clone()));
                if seen_prereq.insert(key.clone()) {
                    prereq_entries.push(key);
                }
            }
        }
        cur = anc;
    }

    let mut blocking = Vec::new();
    for (rid, via_ancestor) in prereq_entries {
        match store.node_get(&rid)? {
            Some(rn) if !rn.deleted && has_tag(&rn.tags, TAG_TASK) => {
                if !is_prereq_satisfied(&rn, requires_promoted) {
                    blocking.push(BlockingDep {
                        node_id: rid,
                        via_edge: EDGE_KIND_DEPENDS_ON.to_string(),
                        via_ancestor,
                        state: BlockingDepState::Unresolved,
                        node: Some(rn),
                    });
                }
            }
            maybe => {
                blocking.push(BlockingDep {
                    node_id: rid,
                    via_edge: EDGE_KIND_DEPENDS_ON.to_string(),
                    via_ancestor,
                    state: BlockingDepState::Missing,
                    node: maybe,
                });
            }
        }
    }

    // Exact transitive `unblocks_count`: count distinct live non-terminal tasks reachable downstream
    // via reverse `depends_on` (seeding `id` and its `subtask_of` ancestors, plus walking
    // `subtask_of` descendants of any downstream blocked container).
    let mut unblocks = BTreeSet::new();
    let mut q = VecDeque::from([id.to_string()]);
    let mut visited = BTreeSet::from([id.to_string()]);
    let mut anc = id.to_string();
    for _ in 0..=MAX_TASK_DEPTH {
        let Some(p) = store
            .edge_list_kind(Some(&anc), None, Some(EDGE_KIND_SUBTASK_OF))?
            .into_iter()
            .find_map(|e| parse_node_handle(&e.dst).map(str::to_string))
        else {
            break;
        };
        if !visited.insert(p.clone()) {
            break;
        }
        q.push_back(p.clone());
        anc = p;
    }
    let seed_count = visited.len();
    let mut processed = 0usize;
    while let Some(u) = q.pop_front() {
        let is_seed = processed < seed_count;
        processed += 1;
        let rev_deps = store.edge_list_kind(
            None,
            Some(&Handle::Node(u.clone()).as_str()),
            Some(EDGE_KIND_DEPENDS_ON),
        )?;
        for e in rev_deps {
            if let Some(dn) = store.node_get(&e.src)? {
                if !dn.deleted && has_tag(&dn.tags, TAG_TASK) && !status_of_node(&dn).is_terminal()
                {
                    unblocks.insert(dn.id.clone());
                    if visited.insert(dn.id.clone()) {
                        q.push_back(dn.id);
                    }
                }
            }
        }
        // If `u` is a downstream blocked container, walk its children too.
        if !is_seed {
            let children = store.edge_list_kind(
                None,
                Some(&Handle::Node(u).as_str()),
                Some(EDGE_KIND_SUBTASK_OF),
            )?;
            for ce in children {
                if let Some(cn) = store.node_get(&ce.src)? {
                    if !cn.deleted
                        && has_tag(&cn.tags, TAG_TASK)
                        && !status_of_node(&cn).is_terminal()
                    {
                        unblocks.insert(cn.id.clone());
                        if visited.insert(cn.id.clone()) {
                            q.push_back(cn.id);
                        }
                    }
                }
            }
        }
    }

    let deps_ready = blocking.is_empty();
    let status = status_of_node(&root);
    let cancelled = status == TaskStatus::Cancelled || is_cancelled_task(&root);
    let external_hold = external_hold_of(&root);
    let waiting_on = collect_node_waiting_on(store, &root, extra_waiting_on)?;

    // Inspect live non-terminal, non-superseded subtasks (up to `MAX_TASK_DEPTH`) so containers
    // with blocked, held, waiting, or prerequisite-gated children never report `ready: true`.
    let mut blocking_children_set = BTreeSet::new();
    let mut held_children_count = 0usize;
    let mut held_targets = BTreeSet::new();
    let mut child_seen = BTreeSet::from([id.to_string()]);
    let mut child_q = VecDeque::from([(id.to_string(), requires_promoted, 0usize)]);
    while let Some((pid, parent_req_prom, depth)) = child_q.pop_front() {
        if depth >= MAX_TASK_DEPTH {
            continue;
        }
        let pdst = Handle::Node(pid).as_str();
        for kind in [EDGE_KIND_SUBTASK_OF, EDGE_KIND_CHILD_OF, EDGE_KIND_STEP_OF] {
            for ce in store.edge_list_kind(None, Some(&pdst), Some(kind))? {
                if !child_seen.insert(ce.src.clone()) {
                    continue;
                }
                let Some(cn) = store.node_get(&ce.src)? else {
                    continue;
                };
                if cn.deleted
                    || !has_tag(&cn.tags, TAG_TASK)
                    || has_tag(&cn.tags, TAG_SUPERSEDED)
                    || is_cancelled_task(&cn)
                {
                    continue;
                }
                let cst = status_of_node(&cn);
                if cst.is_terminal() {
                    continue;
                }
                let creq_prom = parent_req_prom || requires_promoted_prereqs(&cn.tags);
                let cwaits = collect_node_waiting_on(store, &cn, &[])?;
                let c_unres_dep = node_has_unsatisfied_direct_dep(store, &cn.id, creq_prom)?;
                let mut csig = WorkHoldSignals {
                    has_unresolved_deps: c_unres_dep,
                    ..WorkHoldSignals::default()
                };
                for w in &cwaits {
                    csig.record_wait_target(w);
                }
                let chold = classify_work_hold_state(&cn, &csig);
                let c_ext = external_hold_of(&cn);
                let c_blocked = matches!(cst, TaskStatus::Blocked | TaskStatus::NeedsDecision)
                    || c_ext.is_some()
                    || !cwaits.is_empty()
                    || c_unres_dep
                    || chold.is_some();
                if c_blocked
                    && blocking_children_set.insert(cn.id.clone())
                    && chold == Some(WorkHoldState::HeldExternal)
                {
                    held_children_count += 1;
                    if let Some(ref eh) = c_ext {
                        held_targets.insert(eh.target.clone());
                    }
                }
                child_q.push_back((cn.id, creq_prom, depth + 1));
            }
        }
    }
    let blocking_children: Vec<String> = blocking_children_set.into_iter().collect();

    let mut sig = WorkHoldSignals {
        has_unresolved_deps: !deps_ready,
        ..WorkHoldSignals::default()
    };
    for w in &waiting_on {
        sig.record_wait_target(w);
    }
    let mut block_category = classify_work_hold_state(&root, &sig);
    let all_children_held =
        !blocking_children.is_empty() && held_children_count == blocking_children.len();
    if block_category.is_none() && !status.is_terminal() && !cancelled && !blocking_children.is_empty()
    {
        block_category = Some(if all_children_held {
            WorkHoldState::HeldExternal
        } else {
            WorkHoldState::WaitingOnDep
        });
    }

    let status_ready = !status.is_terminal()
        && !cancelled
        && !matches!(status, TaskStatus::Blocked | TaskStatus::NeedsDecision);
    let ready = deps_ready
        && status_ready
        && external_hold.is_none()
        && waiting_on.is_empty()
        && blocking_children.is_empty()
        && block_category.is_none();

    let reason = if ready {
        None
    } else if cancelled {
        Some("Cancelled".to_string())
    } else if status == TaskStatus::Done {
        Some("Done".to_string())
    } else if status == TaskStatus::Archived {
        Some("Archived".to_string())
    } else if block_category == Some(WorkHoldState::AwaitingDecision) {
        Some("Awaiting decision".to_string())
    } else if let Some(ref eh) = external_hold {
        Some(format!("Held externally on {}", eh.target))
    } else if block_category == Some(WorkHoldState::FailedParked) {
        Some("Parked after repeated failures".to_string())
    } else if !blocking.is_empty() {
        Some(format_blocked_by_tasks(blocking.len()))
    } else if all_children_held {
        let n = blocking_children.len();
        let noun = if n == 1 { "subtask" } else { "subtasks" };
        if held_targets.len() == 1 {
            let target = held_targets.iter().next().cloned().unwrap_or_default();
            Some(format!("Held externally ({n} {noun} on {target})"))
        } else {
            Some(format!("Held externally ({n} {noun})"))
        }
    } else if !waiting_on.is_empty() {
        Some(format!("Waiting on {}", waiting_on.join(", ")))
    } else if !blocking_children.is_empty() {
        let n = blocking_children.len();
        let noun = if n == 1 { "subtask" } else { "subtasks" };
        Some(format!("Blocked by {n} {noun}"))
    } else {
        Some("Blocked".to_string())
    };

    Ok(TaskReadiness {
        task_id: id.to_string(),
        ready,
        deps_ready,
        blocking,
        unblocks_count: unblocks.len(),
        status,
        block_category,
        external_hold,
        waiting_on,
        blocking_children,
        reason,
    })
}

/// Validates added `depends_on` edges (`task_id -> prereq`) against `store` in `O(V + E)`,
/// rejecting self-loops and any directed cycle across canonical `depends_on` and legacy inverse
/// `blocks` edges (accounting for `removed_direct` edges dropped in the same commit).
pub fn validate_added_depends_on_in_store(
    store: &dyn StoreBackend,
    task_id: &str,
    added_prereqs: &[String],
    removed_direct: &BTreeSet<String>,
) -> Result<(), String> {
    for prereq in added_prereqs {
        if prereq == task_id {
            return Err(format!(
                "{EDGE_KIND_DEPENDS_ON} self-loop on '{task_id}' is forbidden"
            ));
        }
    }
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for prereq in added_prereqs {
        if visited.insert(prereq.clone()) {
            queue.push_back(prereq.clone());
        }
    }
    while let Some(cur) = queue.pop_front() {
        let mut nexts = Vec::new();
        for e in store.edge_list_kind(Some(&cur), None, Some(EDGE_KIND_DEPENDS_ON))? {
            if let Some(rid) = parse_node_handle(&e.dst) {
                if !(cur == task_id && removed_direct.contains(rid)) {
                    nexts.push(rid.to_string());
                }
            }
        }
        let cur_dst = Handle::Node(cur.clone()).as_str();
        for e in store.edge_list_kind(None, Some(&cur_dst), Some(EDGE_KIND_BLOCKS))? {
            let blocker = e.src.trim();
            let skipped = cur == task_id && removed_direct.contains(blocker);
            if !blocker.is_empty() && !skipped {
                nexts.push(blocker.to_string());
            }
        }
        if cur == task_id {
            nexts.extend(added_prereqs.iter().cloned());
        }
        for nxt in nexts {
            if nxt == task_id {
                return Err(format!(
                    "dependency cycle detected adding '{EDGE_KIND_DEPENDS_ON}' from '{task_id}' (reaches '{task_id}')"
                ));
            }
            if visited.insert(nxt.clone()) {
                queue.push_back(nxt);
            }
        }
    }
    Ok(())
}

pub fn format_commit_err(err: CommitError) -> String {
    match err {
        CommitError::PreconditionFailed(m) => format!("PreconditionFailed: {m}"),
        CommitError::PermissionDenied(m) => format!("PermissionDenied: {m}"),
        other => other.to_string(),
    }
}

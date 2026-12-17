//! `TaskDag` (Store scope): dependency-cycle & incomplete-prerequisite vetoes in
//! `store.commit.before`, CAS auto-unblock + `task.unblocked` emission in `store.commit.after`,
//! plus standalone client-side [`NodeWatch`] for `turn: false` store watchers.

use crate::store_util::{
    has_tag, parse_after_event, parse_before_commit, project_batch_nodes, read_edges, read_node,
    status_of,
};
use crate::edges::{
    blocking_deps_with, dependency_pair, dependent_edges_for, is_dependency_edge_kind,
    EDGE_KIND_BLOCKS, EDGE_KIND_DEPENDS_ON,
};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::{
    normalize_tag, opt_trimmed_str, CommitError, CommitOp, Handle, Node, Precondition, Store,
    StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, VecDeque};

pub const TASK_DAG_NAME: &str = "task_dag";
pub const EVENT_TASK_UNBLOCKED: &str = "task.unblocked";
pub const EVENT_NODE_UNBLOCKED: &str = "node.unblocked";

pub const STATUS_BLOCKED: &str = "status:blocked";
pub const STATUS_TODO: &str = "status:todo";
pub const STATUS_IN_PROGRESS: &str = "status:in_progress";
pub const STATUS_DONE: &str = "status:done";

pub const DEFAULT_NODE_WATCH_ACTOR: &str = "node-watch";
pub const DEFAULT_NODE_WATCH_CAS_RETRIES: usize = 4;

fn default_true() -> bool {
    true
}
fn default_unblocked_tag() -> String {
    STATUS_TODO.into()
}

/// Store-scoped dependency DAG rule (`name() == "task_dag"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskDag {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_unblocked_tag")]
    pub unblocked_status: String,
}

impl Default for TaskDag {
    fn default() -> Self {
        Self { enabled: true, unblocked_status: default_unblocked_tag() }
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
        ctx.func(impromptu_host::annotate_contract(
            Func::on(
                TASK_DAG_NAME,
                [EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        match inp.event.kind.as_str() {
                            EVENT_STORE_COMMIT_BEFORE => cfg.on_before(&inp.event.payload, &sf).await,
                            EVENT_STORE_COMMIT_AFTER => cfg.on_after(&inp.event.payload, &sf).await,
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "Veto cyclic dependency edges and premature status:in_progress transitions; CAS-unblock ready dependents on status:done.",
            &[EVENT_TASK_UNBLOCKED],
            &["node:*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

impl TaskDag {
    async fn on_before(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let (_caller, ops) = parse_before_commit(payload)?;
        // Collect staged dependency additions and removals: (blocker, dependent).
        let mut added_deps: Vec<(String, String)> = Vec::new();
        let mut removed_deps: BTreeSet<(String, String)> = BTreeSet::new();
        for op in &ops {
            match op {
                CommitOp::PutEdge { src, dst: Handle::Node(d), kind: Some(k), .. }
                    if is_dependency_edge_kind(k) =>
                {
                    if let Some((dep, blocker)) =
                        dependency_pair(src, &format!("node:{}", d.trim()), k)
                    {
                        removed_deps.remove(&(blocker.clone(), dep.clone()));
                        added_deps.push((blocker, dep));
                    }
                }
                CommitOp::PutEdge { dst, kind: Some(k), .. } if is_dependency_edge_kind(k) => {
                    return Err(format!(
                        "dependency edge '{}' requires a node handle target (node:<id>), got '{}'",
                        k.trim().to_ascii_lowercase(),
                        dst.as_str()
                    ));
                }
                CommitOp::DeleteEdge { src, dst: Handle::Node(d), kind: Some(k), .. }
                    if is_dependency_edge_kind(k) =>
                {
                    if let Some((dep, blocker)) =
                        dependency_pair(src, &format!("node:{}", d.trim()), k)
                    {
                        let pair = (blocker, dep);
                        added_deps.retain(|p| p != &pair);
                        removed_deps.insert(pair);
                    }
                }
                _ => {}
            }
        }

        // 1. Veto self-loops and multi-hop dependency cycles across existing + staged edges.
        for (blocker, dep) in &added_deps {
            if blocker == dep {
                return Err(format!("dependency cycle: '{blocker}' cannot block itself"));
            }
            if has_blocker_path(sf, dep, blocker, &added_deps, &removed_deps).await? {
                return Err(format!(
                    "dependency cycle detected between '{blocker}' and '{dep}'"
                ));
            }
        }

        // 2. Veto conflicting multi-status tags and transitioning a node into `status:in_progress`,
        //    `status:in_review`, or `status:approved` while any live blocker is not `done`.
        let projected = project_batch_nodes(&ops, sf).await?;
        for (id, proj) in &projected {
            if proj.deleted {
                continue;
            }
            proj.validate_single_status()?;
            let next_sts = proj.statuses();
            let prev_sts = proj.prev_statuses();
            let Some(entering) = ["in_progress", "in_review", "approved"]
                .into_iter()
                .find(|s| next_sts.contains(*s) && !prev_sts.contains(*s))
            else {
                continue;
            };
            let mut blockers = collect_blockers_via_state(sf, id).await?;
            for (b, d) in &added_deps {
                if d == id {
                    blockers.insert(b.clone());
                }
            }
            for (b, d) in &removed_deps {
                if d == id {
                    blockers.remove(b);
                }
            }
            for blocker_id in blockers {
                let done = if let Some(bp) = projected.get(&blocker_id) {
                    let bsts = bp.statuses();
                    bp.deleted || (bsts.len() == 1 && bsts.contains("done"))
                } else {
                    match read_node(sf, &blocker_id).await? {
                        None => true,
                        Some(bn) => bn.deleted || is_node_done(&bn),
                    }
                };
                if !done {
                    return Err(format!(
                        "cannot move '{id}' to status:{entering}: prerequisite '{blocker_id}' is not done"
                    ));
                }
            }
        }
        Ok(Output::default())
    }

    async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Output::default());
        };
        let mut candidates: Vec<(String, String)> = Vec::new();
        match ev.kind.as_str() {
            "node.put" | "node.tags_added" | "node.tags_removed" => {
                if let Some(node) = read_node(sf, &ev.target).await? {
                    if is_node_done(&node) {
                        for dep in collect_dependents_via_state(sf, &ev.target).await? {
                            candidates.push((dep, ev.target.clone()));
                        }
                    }
                }
            }
            "node.deleted" => {
                for dep in collect_dependents_via_state(sf, &ev.target).await? {
                    candidates.push((dep, ev.target.clone()));
                }
            }
            "edge.deleted" => {
                let src = ev.payload.get("src").and_then(Value::as_str).unwrap_or("");
                let dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("");
                let kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
                if let Some((dep, blocker)) = dependency_pair(src, dst, kind) {
                    candidates.push((dep, blocker));
                }
            }
            "edge.put" => {
                let src = ev.payload.get("src").and_then(Value::as_str).unwrap_or("");
                let dst = ev.payload.get("dst").and_then(Value::as_str).unwrap_or("");
                let kind = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
                if let Some((dep, blocker)) = dependency_pair(src, dst, kind) {
                    candidates.push((dep, blocker));
                }
            }
            _ => return Ok(Output::default()),
        }
        if candidates.is_empty() {
            return Ok(Output::default());
        }

        let mut seen = BTreeSet::new();
        let mut out = Output::default();
        let next_tag = normalize_tag(&self.unblocked_status).unwrap_or_else(|_| STATUS_TODO.into());
        let next_status_name = next_tag.strip_prefix("status:").unwrap_or("todo");

        for (dep_id, cause_id) in candidates {
            if !seen.insert(dep_id.clone()) {
                continue;
            }
            let Some(dep) = read_node(sf, &dep_id).await? else {
                continue;
            };
            if dep.deleted || !is_node_blocked(&dep) {
                continue;
            }
            let blockers = collect_blockers_via_state(sf, &dep_id).await?;
            let mut all_done = true;
            let mut blocker_ids = Vec::new();
            for bid in blockers {
                if let Some(bn) = read_node(sf, &bid).await? {
                    if !bn.deleted && !is_node_done(&bn) {
                        all_done = false;
                        break;
                    }
                }
                blocker_ids.push(bid);
            }
            if !all_done {
                continue;
            }

            let mut ops = Vec::new();
            let had_blocked_tag = has_tag(&dep.tags, STATUS_BLOCKED);
            let mut new_tags: Vec<String> = dep
                .tags
                .iter()
                .filter(|t| *t != STATUS_BLOCKED)
                .cloned()
                .collect();
            if !new_tags.iter().any(|t| t.starts_with("status:")) {
                new_tags.push(next_tag.clone());
            }
            let body_was_blocked = dep
                .body
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("blocked"));
            if body_was_blocked {
                let mut body = dep.body.clone();
                body["status"] = Value::String(next_status_name.to_string());
                ops.push(CommitOp::PutNode {
                    id: Some(dep.id.clone()),
                    tags: new_tags,
                    owner: dep.owner.clone(),
                    body,
                });
            } else if had_blocked_tag {
                ops.push(CommitOp::RemoveTags {
                    id: dep.id.clone(),
                    tags: vec![STATUS_BLOCKED.into()],
                    actor: STORE_PRINCIPAL.into(),
                });
                if !dep.tags.iter().any(|t| t != STATUS_BLOCKED && t.starts_with("status:")) {
                    let tag_actor = if dep.owner.starts_with("agent:") {
                        dep.owner.clone()
                    } else {
                        STORE_PRINCIPAL.to_string()
                    };
                    ops.push(CommitOp::AddTags {
                        id: dep.id.clone(),
                        tags: vec![next_tag.clone()],
                        actor: tag_actor,
                    });
                }
            }
            let ev_payload = json!({
                "task_id": dep.id,
                "node_id": dep.id,
                "unblocked_by": cause_id,
                "blockers": blocker_ids,
                "owner": dep.owner,
                "status": next_tag,
                "source_seq": ev.seq,
            });
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_TASK_UNBLOCKED.into(),
                target: dep.id.clone(),
                payload: ev_payload.clone(),
                actor: STORE_PRINCIPAL.into(),
            });
            let apply = StoreAfterCommit {
                preconditions: vec![Precondition::NodeVersion {
                    id: dep.id.clone(),
                    expected: dep.version,
                }],
                ops,
                on_ok_emit: vec![Event::new(EVENT_TASK_UNBLOCKED, ev_payload)],
            };
            out = out.with_emit(apply.into_event());
        }
        Ok(out)
    }
}

fn is_node_done(node: &Node) -> bool {
    status_of(&node.tags, &node.body).as_deref() == Some("done")
}

fn is_node_blocked(node: &Node) -> bool {
    has_tag(&node.tags, STATUS_BLOCKED)
        || status_of(&node.tags, &node.body).as_deref() == Some("blocked")
}

/// Returns `true` if `from` reaches `goal` following `blocker -> dependent` edges.
async fn has_blocker_path(
    sf: &StateFn,
    from: &str,
    goal: &str,
    added: &[(String, String)],
    removed: &BTreeSet<(String, String)>,
) -> Result<bool, String> {
    let mut visited = BTreeSet::from([from.to_string()]);
    let mut q = VecDeque::from([from.to_string()]);
    while let Some(cur) = q.pop_front() {
        let mut nexts = collect_dependents_via_state(sf, &cur).await?;
        for (b, d) in added {
            if b == &cur {
                nexts.insert(d.clone());
            }
        }
        for (b, d) in removed {
            if b == &cur {
                nexts.remove(d);
            }
        }
        for n in nexts {
            if n == goal {
                return Ok(true);
            }
            if visited.insert(n.clone()) {
                q.push_back(n);
            }
        }
    }
    Ok(false)
}

async fn collect_blockers_via_state(sf: &StateFn, node_id: &str) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for e in read_edges(sf, &format!("edges?dst=node:{node_id}&kind=blocks")).await? {
        out.insert(e.src);
    }
    for e in read_edges(sf, &format!("edges?src={node_id}&kind=depends_on")).await? {
        if let Ok(Handle::Node(b)) = Handle::parse(&e.dst) {
            out.insert(b);
        }
    }
    Ok(out)
}

async fn collect_dependents_via_state(
    sf: &StateFn,
    blocker_id: &str,
) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for e in read_edges(sf, &format!("edges?src={blocker_id}&kind=blocks")).await? {
        if let Ok(Handle::Node(d)) = Handle::parse(&e.dst) {
            out.insert(d);
        }
    }
    for e in read_edges(sf, &format!("edges?dst=node:{blocker_id}&kind=depends_on")).await? {
        out.insert(e.src);
    }
    Ok(out)
}

// --- Relocated standalone client-side `NodeWatch` (for `turn: false` store.event reconciliation) ---

use impromptu_host::config::{match_role_entry, try_load_config_section};
use impromptu_store::{
    validate_id, Caller, StoreEventKind, StoreWatchFilter, StoreWatcher, StoreWatcherConfig,
    DEFAULT_STORE_ALIAS,
};
use std::collections::BTreeMap;
use std::path::Path;

const NODE_WATCH_EVENT_KIND: &str = "store.node_watch";
const NW_STATUS_BLOCKED: &str = "blocked";
const NW_STATUS_TODO: &str = "todo";
const NW_STATUS_DONE: &str = "done";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeWatchConfig {
    pub actor: String,
    pub max_cas_retries: usize,
    pub since_seq: Option<u64>,
}

impl Default for NodeWatchConfig {
    fn default() -> Self {
        Self {
            actor: DEFAULT_NODE_WATCH_ACTOR.into(),
            max_cas_retries: DEFAULT_NODE_WATCH_CAS_RETRIES,
            since_seq: None,
        }
    }
}

impl NodeWatchConfig {
    pub fn validate(&self) -> Result<(), String> {
        validate_id("node_watch.actor", &self.actor)?;
        if self.max_cas_retries == 0 {
            return Err("node_watch.max_cas_retries must be >= 1".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnblockedNode {
    pub id: String,
    pub owner: String,
    pub wake_target: Option<String>,
    pub previous_status: String,
    pub status: String,
    pub version: u64,
    pub unblocked_by: String,
}

fn parse_bool_field(raw: Option<&Value>, label: &str) -> Result<Option<bool>, String> {
    let Some(v) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    v.as_bool()
        .map(Some)
        .ok_or_else(|| format!("invalid {label}: expected boolean (true or false)"))
}

/// Resolve whether `NodeWatch` should attach for a live-watching store lifecycle.
///
/// Order: `[roles.<role>].node_watch` -> `[store].node_watch` -> `role == "lead"` (false when
/// `!watcher_bg` so non-watching / one-shot runs never spawn a background dependency watcher).
pub fn resolve_node_watch_enabled(
    cfg_path: Option<&Path>,
    role: Option<&str>,
    watcher_bg: bool,
) -> Result<bool, String> {
    if !watcher_bg {
        return Ok(false);
    }
    let norm_role = role.and_then(|s| opt_trimmed_str(Some(s)));
    let default_on = norm_role.is_some_and(|r| r.eq_ignore_ascii_case("lead"));
    let Some(p) = cfg_path.filter(|p| p.exists()) else {
        return Ok(default_on);
    };
    if let Some(ref r) = norm_role {
        let roles: BTreeMap<String, Value> = try_load_config_section(p, "roles")?;
        if let Some(rc) = match_role_entry(&roles, Some(r)) {
            if let Some(flag) = parse_bool_field(rc.get("node_watch"), &format!("[roles.{r}].node_watch"))? {
                return Ok(flag);
            }
        }
    }
    let store_sec: Value = try_load_config_section(p, "store")?;
    if let Some(flag) = parse_bool_field(store_sec.get("node_watch"), "[store].node_watch")? {
        return Ok(flag);
    }
    Ok(default_on)
}

fn is_done_status(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| s.trim().eq_ignore_ascii_case(NW_STATUS_DONE))
}

fn is_done_node(node: &Node) -> bool {
    !node.deleted && is_done_status(node.body["status"].as_str())
}

fn blocked_status_of(node: &Node) -> Option<String> {
    if node.deleted || !node.body.is_object() {
        return None;
    }
    let s = node.body["status"].as_str()?.trim();
    s.eq_ignore_ascii_case(NW_STATUS_BLOCKED).then(|| s.to_string())
}

fn parse_owner_handle(raw: &str, self_agent: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let h = if t == "human" || t.contains(':') {
        Handle::parse(t).ok().filter(Handle::is_actor)?
    } else {
        let id = validate_id("owner", t).ok()?;
        Handle::Agent(id.into())
    };
    let s = h.as_str();
    (s != self_agent).then_some(s)
}

fn resolve_owner_wake_target(
    store: &Store,
    node: &Node,
    actor: &str,
) -> Result<Option<String>, String> {
    let self_agent = Caller::new(actor).principal;
    let edges = store.edge_list_by_kind(Some(&node.id), None, Some(""))?;
    if let Some(t) = edges
        .iter()
        .filter(|e| e.dst.starts_with("agent:"))
        .find_map(|e| parse_owner_handle(&e.dst, &self_agent))
    {
        return Ok(Some(t));
    }
    if let Some(t) = edges
        .iter()
        .filter(|e| e.dst.starts_with("role:"))
        .find_map(|e| parse_owner_handle(&e.dst, &self_agent))
    {
        return Ok(Some(t));
    }
    if let Some(t) = node.body["owner"].as_str().and_then(|s| parse_owner_handle(s, &self_agent)) {
        return Ok(Some(t));
    }
    if let Some(t) = parse_owner_handle(&node.owner, &self_agent) {
        return Ok(Some(t));
    }
    Ok(edges
        .iter()
        .filter(|e| e.dst.starts_with("human:"))
        .find_map(|e| parse_owner_handle(&e.dst, &self_agent)))
}

fn live_done_prereq_versions(
    store: &Store,
    node_id: &str,
) -> Result<Option<Vec<(String, u64)>>, String> {
    let versions = std::cell::RefCell::new(BTreeMap::new());
    let blocking = blocking_deps_with(store, node_id, |n| {
        let ok = is_done_node(n);
        if ok {
            versions.borrow_mut().insert(n.id.clone(), n.version);
        }
        ok
    })?;
    Ok(blocking.is_empty().then(|| versions.into_inner().into_iter().collect()))
}

/// Atomically CAS-transition `node_id` from `"blocked"` -> `"todo"` if all incoming
/// `depends_on` / `blocks` prerequisites currently have `status == "done"`, emitting a single
/// targeted `node.unblocked` wake event for the node's owner in the same transaction.
pub fn try_unblock_node(
    store: &Store,
    cfg: &NodeWatchConfig,
    node_id: &str,
    unblocked_by: &str,
) -> Result<Option<UnblockedNode>, String> {
    cfg.validate()?;
    let node_id = validate_id("node id", node_id)?.to_string();
    let actor = cfg.actor.trim().to_string();
    let trigger = unblocked_by.trim().to_string();
    for _ in 0..cfg.max_cas_retries {
        let Some(node) = store.node_get(&node_id)? else {
            return Ok(None);
        };
        let Some(previous_status) = blocked_status_of(&node) else {
            return Ok(None);
        };
        let Some(prereq_versions) = live_done_prereq_versions(store, &node.id)? else {
            return Ok(None);
        };
        let wake_target = resolve_owner_wake_target(store, &node, &actor)?;
        let mut next_body = node.body.clone();
        next_body["status"] = json!(NW_STATUS_TODO);
        let next_version = node.version.saturating_add(1);
        let mut pre = Vec::with_capacity(1 + prereq_versions.len());
        pre.push(Precondition::NodeVersion { id: node.id.clone(), expected: node.version });
        for (pid, pv) in &prereq_versions {
            if pid != &node.id {
                pre.push(Precondition::NodeVersion { id: pid.clone(), expected: *pv });
            }
        }
        let mut ops = Vec::with_capacity(1 + usize::from(wake_target.is_some()));
        ops.push(CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: Vec::new(),
            owner: node.owner.clone(),
            body: next_body,
        });
        if let Some(ref target) = wake_target {
            let mut pl = json!({
                "id": node.id,
                "node_id": node.id,
                "owner": node.owner,
                "status": NW_STATUS_TODO,
                "previous_status": previous_status,
                "version": next_version,
                "unblocked_by": trigger,
            });
            if let Some(title) = opt_trimmed_str(node.body["title"].as_str()) {
                pl["title"] = json!(title);
            }
            let watch_caller = Caller::new(&actor);
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_NODE_UNBLOCKED.into(),
                actor: watch_caller.principal,
                target: target.clone(),
                payload: pl,
            });
        }
        match store.commit_as(&Caller::new(&actor), &pre, &ops) {
            Ok(res) => {
                let version = res.nodes.first().map_or(next_version, |n| n.version);
                return Ok(Some(UnblockedNode {
                    id: node.id,
                    owner: node.owner,
                    wake_target,
                    previous_status,
                    status: NW_STATUS_TODO.into(),
                    version,
                    unblocked_by: trigger,
                }));
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(String::from(e)),
        }
    }
    Ok(None)
}

/// Inspect all dependents of `prerequisite_id` (`depends_on` and `blocks`) and atomically
/// unblock any `"blocked"` dependent whose prerequisites have all reached `"done"`.
pub fn unblock_ready_dependents(
    store: &Store,
    cfg: &NodeWatchConfig,
    prerequisite_id: &str,
) -> Result<Vec<UnblockedNode>, String> {
    cfg.validate()?;
    let prereq = validate_id("prerequisite id", prerequisite_id)?.to_string();
    let dep_ids: BTreeSet<String> =
        dependent_edges_for(store, &prereq)?.into_iter().map(|(id, _)| id).collect();
    let mut out = Vec::new();
    for dep_id in dep_ids {
        if let Some(u) = try_unblock_node(store, cfg, &dep_id, &prereq)? {
            out.push(u);
        }
    }
    Ok(out)
}

/// Reconcile one `store.node_watch` event envelope with a zero-read fast path for unrelated
/// commits (`node.put` with `status != "done"` or `edge.deleted` of non-dependency edges).
pub fn reconcile_dependency_event(
    store: &Store,
    cfg: &NodeWatchConfig,
    event_payload: &Value,
) -> Result<Vec<UnblockedNode>, String> {
    let inner = &event_payload["payload"];
    match event_payload["kind"].as_str() {
        Some(k) if k == StoreEventKind::NodePut.as_str() => {
            if !is_done_status(inner["status"].as_str()) {
                return Ok(Vec::new());
            }
            let Some(id) = opt_trimmed_str(inner["id"].as_str()) else {
                return Ok(Vec::new());
            };
            unblock_ready_dependents(store, cfg, id)
        }
        Some(k) if k == StoreEventKind::EdgeDeleted.as_str() => {
            let (dep, by) = match inner["kind"].as_str() {
                Some(EDGE_KIND_DEPENDS_ON) => (
                    opt_trimmed_str(inner["src"].as_str()),
                    inner["dst"].as_str().and_then(|d| d.strip_prefix("node:")).and_then(|s| opt_trimmed_str(Some(s))),
                ),
                Some(EDGE_KIND_BLOCKS) => (
                    inner["dst"].as_str().and_then(|d| d.strip_prefix("node:")).and_then(|s| opt_trimmed_str(Some(s))),
                    opt_trimmed_str(inner["src"].as_str()),
                ),
                _ => return Ok(Vec::new()),
            };
            let Some(dep_id) = dep else {
                return Ok(Vec::new());
            };
            let trigger = by.unwrap_or_default();
            Ok(try_unblock_node(store, cfg, dep_id, trigger)?.into_iter().collect())
        }
        _ => Ok(Vec::new()),
    }
}

#[derive(Clone)]
pub struct NodeWatch {
    pub store: Store,
    pub cfg: NodeWatchConfig,
    store_alias: Option<String>,
}

impl NodeWatch {
    pub fn new(store: Store, cfg: NodeWatchConfig) -> Self {
        Self { store, cfg, store_alias: None }
    }

    pub fn with_defaults(store: Store) -> Self {
        Self::new(store, NodeWatchConfig::default())
    }

    pub fn with_store_alias(mut self, alias: impl Into<String>) -> Self {
        self.store_alias = impromptu_store::opt_trimmed(Some(&alias.into()));
        self
    }

    pub fn event_kind(&self) -> String {
        match self.store_alias.as_deref() {
            Some(a) if a != DEFAULT_STORE_ALIAS => format!("{NODE_WATCH_EVENT_KIND}.{a}"),
            _ => NODE_WATCH_EVENT_KIND.into(),
        }
    }

    pub fn watcher(&self) -> Result<StoreWatcher, String> {
        self.cfg.validate()?;
        let actor = self.cfg.actor.trim().to_string();
        let since_seq = Some(match self.cfg.since_seq {
            Some(seq) => seq,
            None => self.store.head_seq()?,
        });
        let filter = StoreWatchFilter {
            targets: vec!["*".into()],
            kinds: vec![
                StoreEventKind::NodePut.as_str().into(),
                StoreEventKind::EdgeDeleted.as_str().into(),
            ],
            mentions: Vec::new(),
            exclude_actor: Some(actor.clone()),
            urgent_kinds: Some(Vec::new()),
            urgent_fields: Some(Vec::new()),
            control_kinds: Some(Vec::new()),
            ..Default::default()
        };
        let watcher_alias = match self.store_alias.as_deref() {
            Some(a) if a != DEFAULT_STORE_ALIAS => format!("{DEFAULT_NODE_WATCH_ACTOR}:{a}"),
            _ => DEFAULT_NODE_WATCH_ACTOR.into(),
        };
        Ok(StoreWatcher::new(
            self.store.clone(),
            StoreWatcherConfig {
                caller: Caller::new(actor),
                filter,
                since_seq,
                turn: false,
                hooks: None,
            },
        )
        .with_alias(watcher_alias)
        .with_event_kind(self.event_kind()))
    }

    pub fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let watcher = self.watcher()?;
        let ev_kind = self.event_kind();
        let handler_name = match self.store_alias.as_deref() {
            Some(a) if a != DEFAULT_STORE_ALIAS => format!("node-watch:{a}"),
            _ => "node-watch".into(),
        };
        ctx.source(move |sink, stop| {
            let w = watcher.clone();
            async move { w.run(sink, stop).await }
        });
        let (store, cfg) = (self.store.clone(), self.cfg.clone());
        ctx.on(handler_name, [ev_kind], move |input, _| {
            let (store, cfg) = (store.clone(), cfg.clone());
            async move {
                if input.event.payload["turn"].as_bool() != Some(false) {
                    return Ok(Output::default());
                }
                let is_actionable = match input.event.payload["kind"].as_str() {
                    Some(k) if k == StoreEventKind::NodePut.as_str() => {
                        is_done_status(input.event.payload["payload"]["status"].as_str())
                    }
                    Some(k) if k == StoreEventKind::EdgeDeleted.as_str() => matches!(
                        input.event.payload["payload"]["kind"].as_str(),
                        Some(EDGE_KIND_DEPENDS_ON | EDGE_KIND_BLOCKS)
                    ),
                    _ => false,
                };
                if !is_actionable {
                    return Ok(Output::default());
                }
                let payload = input.event.payload;
                match tokio::task::spawn_blocking(move || {
                    reconcile_dependency_event(&store, &cfg, &payload)
                })
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => eprintln!("[node-watch] reconcile failed: {e}"),
                    Err(e) => eprintln!("[node-watch] reconcile task panicked: {e}"),
                }
                Ok(Output::default())
            }
        });
        Ok(())
    }
}


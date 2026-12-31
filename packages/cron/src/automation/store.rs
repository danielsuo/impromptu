//! Pure Store-backed CRUD and atomic run persistence for `Automation` and `AutomationRun`
//! (`specs/automations.md` §§3, 5.1).

use super::types::{
    automation_node_id, automation_run_node_id, automation_tags, new_automation_id,
    parse_automation_node_id, validate_automation_id, Automation, AutomationCreateReq,
    AutomationDeleteReq, AutomationDeleteRes, AutomationListItem, AutomationListReq,
    AutomationListRes, AutomationPauseReq, AutomationResumeReq, AutomationRun, AutomationRunEdge,
    AutomationStatus, AutomationStatusFilter, AutomationUpdateReq, AutomationVersionedRes,
};
use super::{
    AutomationError, AUTOMATION_KIND, DEFAULT_CALL_TIMEOUT_S, DEFAULT_LIST_LIMIT,
    DEFAULT_RUNS_LIMIT, EVENT_CRON_AUTOMATION_ALERT, MAX_LIST_LIMIT, MAX_RUNS_LIMIT,
};
use crate::trigger::{normalize_tenant_id, DEFAULT_TENANT_ID};
use impromptu_core::state::{
    cas_conflict, normalize_tags, sha256_hex_json, validate_id, Caller, CommitError, CommitMeta,
    CommitOp, Handle, Node, NodeQuery, Precondition, StoreBackend, StoreBackendExt, TypedNode,
    OMITTED_ACTOR,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const STATUS_DELETED_TAG: &str = "status:deleted";
const STATUS_PAUSED_TAG: &str = "status:paused";
const STATUS_ENABLED_TAG: &str = "status:enabled";
const MAX_STORE_SCAN_LIMIT: usize = 4_096;
const CLIENT_OP_DIGEST_HEX_LEN: usize = 48;
const MAX_RUN_CAS_RETRIES: usize = 4;

fn is_tombstoned(node: &Node) -> bool {
    node.deleted || node.has_tag(STATUS_DELETED_TAG)
}

fn effective_caller(caller: &Caller, tenant_id: &str) -> Caller {
    if caller.principal.trim().is_empty() {
        Caller::new(tenant_id)
    } else {
        caller.clone()
    }
}

fn validate_limit(
    field: &str,
    raw: Option<usize>,
    default: usize,
    max: usize,
) -> Result<usize, AutomationError> {
    let val = raw.unwrap_or(default);
    if val == 0 || val > max {
        return Err(AutomationError::InvalidArguments(format!(
            "{field} ({val}) must be within 1..={max}"
        )));
    }
    Ok(val)
}

fn resolve_tenant_and_id(
    tenant_id: Option<&str>,
    raw_id: &str,
) -> Result<(String, String, String), AutomationError> {
    let tenant = normalize_tenant_id(tenant_id).map_err(AutomationError::InvalidArguments)?;
    let id = validate_automation_id(raw_id)?;
    let node_id = automation_node_id(&tenant, &id);
    Ok((tenant, id, node_id))
}

fn build_automation_put_op(
    node_id: &str,
    tenant_id: &str,
    automation: &Automation,
    status: AutomationStatus,
) -> Result<CommitOp, AutomationError> {
    validate_id("node id", node_id).map_err(AutomationError::InvalidArguments)?;
    let raw_tags = automation_tags(
        tenant_id,
        automation.source.kind(),
        status,
        automation.guardrails.one_shot,
    );
    let tags = normalize_tags(&raw_tags).map_err(AutomationError::InvalidArguments)?;
    let body = automation
        .to_body()
        .map_err(AutomationError::InvalidArguments)?;
    Automation::schema()
        .validate(&tags, &body)
        .map_err(AutomationError::InvalidArguments)?;
    Ok(CommitOp::PutNode {
        id: Some(node_id.to_string()),
        tags,
        owner: OMITTED_ACTOR.into(),
        body,
    })
}

fn decode_active_automation(node: &Node) -> Result<Automation, AutomationError> {
    Automation::from_node(node).map_err(AutomationError::Internal)
}

fn read_node_version_after_commit(
    store: &dyn StoreBackend,
    node_id: &str,
    committed_nodes: Vec<Node>,
) -> Result<u64, AutomationError> {
    if let Some(n) = committed_nodes.into_iter().rev().find(|n| n.id == node_id) {
        return Ok(n.version);
    }
    store
        .node_get(node_id)
        .map_err(AutomationError::from_store_msg)?
        .map(|n| n.version)
        .ok_or_else(|| {
            AutomationError::Internal(format!("automation '{node_id}' missing after commit"))
        })
}

fn automation_client_op_id(tag: &str, parts: &Value) -> String {
    let digest = sha256_hex_json(parts);
    format!("cron:auto:{tag}:{}", &digest[..CLIENT_OP_DIGEST_HEX_LEN])
}

/// Creates a new `automation` node under `Precondition::NodeVersion { expected: 0 }`.
///
/// Idempotent when an existing active node with the same `(tenant_id, id)` has an identical
/// authored specification; returns [`AutomationError::Conflict`] on divergent or tombstoned IDs.
pub fn store_create_automation(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: AutomationCreateReq,
    caller_ceiling: Option<&BTreeSet<String>>,
    now_ms: i64,
) -> Result<AutomationVersionedRes, AutomationError> {
    let tenant =
        normalize_tenant_id(req.tenant_id.as_deref()).map_err(AutomationError::InvalidArguments)?;
    let id = match req.id.as_deref() {
        Some(raw) => validate_automation_id(raw)?,
        None => new_automation_id(),
    };
    let candidate = Automation {
        id: id.clone(),
        title: req.title,
        enabled: req.enabled.unwrap_or(true),
        source: req.source,
        when: req.when,
        action: req.action,
        guardrails: req.guardrails.unwrap_or_default(),
        allowed_tools: req.allowed_tools.unwrap_or_default(),
        timeout_s: req.timeout_s.unwrap_or(DEFAULT_CALL_TIMEOUT_S),
        budget: req.budget,
        next_check_at_ms: None,
        consecutive_failures: 0,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    }
    .validated(caller_ceiling)?;

    let node_id = automation_node_id(&tenant, &candidate.id);
    if let Some(existing) = store
        .node_get(&node_id)
        .map_err(AutomationError::from_store_msg)?
    {
        return check_idempotent_create(&node_id, &existing, &candidate);
    }

    let status = AutomationStatus::from_enabled(candidate.enabled);
    let op = build_automation_put_op(&node_id, &tenant, &candidate, status)?;
    let eff_caller = effective_caller(caller, &tenant);
    let res = store.commit_as(
        &eff_caller,
        &[Precondition::NodeVersion {
            id: node_id.clone(),
            expected: 0,
        }],
        &[op],
    );
    match res {
        Ok(committed) => {
            let version = read_node_version_after_commit(store, &node_id, committed.nodes)?;
            Ok(AutomationVersionedRes {
                automation: candidate,
                version,
            })
        }
        Err(CommitError::PreconditionFailed(msg)) => {
            if let Some(existing) = store
                .node_get(&node_id)
                .map_err(AutomationError::from_store_msg)?
            {
                return check_idempotent_create(&node_id, &existing, &candidate);
            }
            Err(AutomationError::Conflict(msg))
        }
        Err(err) => Err(AutomationError::from_commit_error(err)),
    }
}

fn check_idempotent_create(
    node_id: &str,
    existing: &Node,
    candidate: &Automation,
) -> Result<AutomationVersionedRes, AutomationError> {
    if is_tombstoned(existing) {
        return Err(AutomationError::Conflict(format!(
            "automation '{node_id}' already exists as a deleted tombstone (version {})",
            existing.version
        )));
    }
    let decoded = decode_active_automation(existing)?;
    if decoded.same_spec(candidate) {
        return Ok(AutomationVersionedRes {
            automation: decoded,
            version: existing.version,
        });
    }
    Err(AutomationError::Conflict(cas_conflict(
        "node",
        node_id,
        0,
        existing.version,
    )))
}

/// Reads an active (non-tombstoned) `automation` node and its Store version.
pub fn store_get_automation(
    store: &dyn StoreBackend,
    tenant_id: Option<&str>,
    id: &str,
) -> Result<Option<(Automation, u64)>, AutomationError> {
    let (_, _, node_id) = resolve_tenant_and_id(tenant_id, id)?;
    let Some(node) = store
        .node_get(&node_id)
        .map_err(AutomationError::from_store_msg)?
    else {
        return Ok(None);
    };
    if is_tombstoned(&node) {
        return Ok(None);
    }
    let decoded = decode_active_automation(&node)?;
    Ok(Some((decoded, node.version)))
}

/// Lists all active (non-tombstoned) automations for daemon reconciliation.
pub(crate) fn store_list_all_active_automations(
    store: &dyn StoreBackend,
) -> Result<Vec<AutomationListItem>, AutomationError> {
    let nodes = store
        .node_query(NodeQuery {
            tags: vec![AUTOMATION_KIND.into()],
            exclude_tags: vec![STATUS_DELETED_TAG.into()],
            limit: Some(MAX_STORE_SCAN_LIMIT),
            ..Default::default()
        })
        .map_err(AutomationError::from_store_msg)?;
    let mut out = Vec::new();
    for node in nodes {
        if is_tombstoned(&node) {
            continue;
        }
        let Ok(automation) = Automation::from_node(&node) else {
            continue;
        };
        let tenant_id = parse_automation_node_id(&node.id)
            .map(|(t, _)| t)
            .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string());
        out.push(AutomationListItem {
            node_id: node.id,
            tenant_id,
            automation,
            version: node.version,
        });
    }
    out.sort_by(|a, b| a.node_id.cmp(&b.node_id));
    Ok(out)
}

/// Lists active automations with status/source/query filtering and deterministic cursor paging.
pub fn store_list_automations(
    store: &dyn StoreBackend,
    req: &AutomationListReq,
) -> Result<AutomationListRes, AutomationError> {
    let limit = validate_limit("limit", req.limit, DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT)?;
    let tenant_filter = req
        .tenant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_tenant_id(Some(s)))
        .transpose()
        .map_err(AutomationError::InvalidArguments)?;
    let status = req.status.unwrap_or_default();
    let query_lc = req
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let cursor = req
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut tags = vec![AUTOMATION_KIND.to_string()];
    if let Some(ref tf) = tenant_filter {
        tags.push(format!("tenant:{tf}"));
    }
    if let Some(sk) = req.source_kind {
        tags.push(format!("source:{}", sk.as_str()));
    }
    match status {
        AutomationStatusFilter::Enabled => tags.push(STATUS_ENABLED_TAG.to_string()),
        AutomationStatusFilter::Paused => tags.push(STATUS_PAUSED_TAG.to_string()),
        AutomationStatusFilter::All => {}
    }

    let nodes = store
        .node_query(NodeQuery {
            tags,
            exclude_tags: vec![STATUS_DELETED_TAG.into()],
            limit: Some(MAX_STORE_SCAN_LIMIT),
            ..Default::default()
        })
        .map_err(AutomationError::from_store_msg)?;

    let mut items = Vec::new();
    for node in nodes {
        if is_tombstoned(&node) {
            continue;
        }
        let Ok(automation) = Automation::from_node(&node) else {
            continue;
        };
        let tenant_id = parse_automation_node_id(&node.id)
            .map(|(t, _)| t)
            .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string());
        if let Some(ref tf) = tenant_filter {
            if &tenant_id != tf {
                continue;
            }
        }
        if let Some(sk) = req.source_kind {
            if automation.source.kind() != sk {
                continue;
            }
        }
        match status {
            AutomationStatusFilter::Enabled if !automation.enabled => continue,
            AutomationStatusFilter::Paused if automation.enabled => continue,
            _ => {}
        }
        if let Some(ref q) = query_lc {
            let matches_id = automation.id.to_lowercase().contains(q);
            let matches_title = automation.title.to_lowercase().contains(q);
            if !matches_id && !matches_title {
                continue;
            }
        }
        if let Some(cur) = cursor {
            if node.id.as_str() <= cur {
                continue;
            }
        }
        items.push(AutomationListItem {
            node_id: node.id,
            tenant_id,
            automation,
            version: node.version,
        });
    }
    items.sort_by(|a, b| a.node_id.cmp(&b.node_id));
    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|i| i.node_id.clone())
    } else {
        None
    };
    Ok(AutomationListRes { items, next_cursor })
}

/// Applies a partial CAS-guarded patch to an active `automation` node.
pub fn store_update_automation(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: AutomationUpdateReq,
    caller_ceiling: Option<&BTreeSet<String>>,
    now_ms: i64,
) -> Result<AutomationVersionedRes, AutomationError> {
    let (tenant, id, node_id) = resolve_tenant_and_id(req.tenant_id.as_deref(), &req.id)?;
    let existing = store
        .node_get(&node_id)
        .map_err(AutomationError::from_store_msg)?
        .filter(|n| !is_tombstoned(n))
        .ok_or_else(|| AutomationError::NotFound(format!("automation '{id}' not found")))?;
    if let Some(exp) = req.expected_version {
        if exp != existing.version {
            return Err(AutomationError::Conflict(cas_conflict(
                "node",
                &node_id,
                exp,
                existing.version,
            )));
        }
    }
    let current = decode_active_automation(&existing)?;
    let mut next = current.clone();
    if let Some(title) = req.title {
        next.title = title;
    }
    if let Some(source) = req.source {
        next.source = source;
    }
    if let Some(when) = req.when {
        next.when = when;
    }
    if let Some(action) = req.action {
        next.action = action;
    }
    if let Some(guardrails) = req.guardrails {
        next.guardrails = guardrails;
    }
    if let Some(allowed_tools) = req.allowed_tools {
        next.allowed_tools = allowed_tools;
    }
    if let Some(timeout_s) = req.timeout_s {
        next.timeout_s = timeout_s;
    }
    if let Some(budget_patch) = req.budget {
        next.budget = budget_patch;
    }
    if let Some(enabled) = req.enabled {
        next.enabled = enabled;
    }
    let mut validated = next.validated(caller_ceiling)?;
    if validated.same_spec(&current) {
        return Ok(AutomationVersionedRes {
            automation: current,
            version: existing.version,
        });
    }
    validated.updated_at_ms = now_ms;
    let status = AutomationStatus::from_enabled(validated.enabled);
    let op = build_automation_put_op(&node_id, &tenant, &validated, status)?;
    let eff_caller = effective_caller(caller, &tenant);
    let committed = store
        .commit_as(
            &eff_caller,
            &[Precondition::NodeVersion {
                id: node_id.clone(),
                expected: existing.version,
            }],
            &[op],
        )
        .map_err(AutomationError::from_commit_error)?;
    let version = read_node_version_after_commit(store, &node_id, committed.nodes)?;
    Ok(AutomationVersionedRes {
        automation: validated,
        version,
    })
}

/// Idempotently pauses an active automation (`enabled = false`, `status:paused`).
pub fn store_pause_automation(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: &AutomationPauseReq,
    now_ms: i64,
) -> Result<AutomationVersionedRes, AutomationError> {
    let (tenant, id, node_id) = resolve_tenant_and_id(req.tenant_id.as_deref(), &req.id)?;
    let existing = store
        .node_get(&node_id)
        .map_err(AutomationError::from_store_msg)?
        .filter(|n| !is_tombstoned(n))
        .ok_or_else(|| AutomationError::NotFound(format!("automation '{id}' not found")))?;
    if let Some(exp) = req.expected_version {
        if exp != existing.version {
            return Err(AutomationError::Conflict(cas_conflict(
                "node",
                &node_id,
                exp,
                existing.version,
            )));
        }
    }
    let mut automation = decode_active_automation(&existing)?;
    if !automation.enabled && existing.has_tag(STATUS_PAUSED_TAG) {
        return Ok(AutomationVersionedRes {
            automation,
            version: existing.version,
        });
    }
    automation.enabled = false;
    automation.updated_at_ms = now_ms;
    let op = build_automation_put_op(&node_id, &tenant, &automation, AutomationStatus::Paused)?;
    let eff_caller = effective_caller(caller, &tenant);
    let committed = store
        .commit_as(
            &eff_caller,
            &[Precondition::NodeVersion {
                id: node_id.clone(),
                expected: existing.version,
            }],
            &[op],
        )
        .map_err(AutomationError::from_commit_error)?;
    let version = read_node_version_after_commit(store, &node_id, committed.nodes)?;
    Ok(AutomationVersionedRes {
        automation,
        version,
    })
}

/// Idempotently resumes an active automation, clearing `consecutive_failures` and
/// `next_check_at_ms` (`specs/automations.md` §5.1).
pub fn store_resume_automation(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: &AutomationResumeReq,
    now_ms: i64,
) -> Result<AutomationVersionedRes, AutomationError> {
    let (tenant, id, node_id) = resolve_tenant_and_id(req.tenant_id.as_deref(), &req.id)?;
    let existing = store
        .node_get(&node_id)
        .map_err(AutomationError::from_store_msg)?
        .filter(|n| !is_tombstoned(n))
        .ok_or_else(|| AutomationError::NotFound(format!("automation '{id}' not found")))?;
    if let Some(exp) = req.expected_version {
        if exp != existing.version {
            return Err(AutomationError::Conflict(cas_conflict(
                "node",
                &node_id,
                exp,
                existing.version,
            )));
        }
    }
    let mut automation = decode_active_automation(&existing)?;
    if automation.enabled
        && automation.consecutive_failures == 0
        && automation.next_check_at_ms.is_none()
        && existing.has_tag(STATUS_ENABLED_TAG)
    {
        return Ok(AutomationVersionedRes {
            automation,
            version: existing.version,
        });
    }
    automation.enabled = true;
    automation.consecutive_failures = 0;
    automation.next_check_at_ms = None;
    automation.updated_at_ms = now_ms;
    let op = build_automation_put_op(&node_id, &tenant, &automation, AutomationStatus::Enabled)?;
    let eff_caller = effective_caller(caller, &tenant);
    let committed = store
        .commit_as(
            &eff_caller,
            &[Precondition::NodeVersion {
                id: node_id.clone(),
                expected: existing.version,
            }],
            &[op],
        )
        .map_err(AutomationError::from_commit_error)?;
    let version = read_node_version_after_commit(store, &node_id, committed.nodes)?;
    Ok(AutomationVersionedRes {
        automation,
        version,
    })
}

/// Idempotently tombstones an automation (`enabled = false`, `status:deleted`) while retaining
/// all historical `automation_run` audit nodes and `automation.run` edges.
pub fn store_delete_automation(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: &AutomationDeleteReq,
    now_ms: i64,
) -> Result<AutomationDeleteRes, AutomationError> {
    let (tenant, id, node_id) = resolve_tenant_and_id(req.tenant_id.as_deref(), &req.id)?;
    let existing = store
        .node_get(&node_id)
        .map_err(AutomationError::from_store_msg)?
        .ok_or_else(|| AutomationError::NotFound(format!("automation '{id}' not found")))?;
    if let Some(exp) = req.expected_version {
        if exp != existing.version {
            return Err(AutomationError::Conflict(cas_conflict(
                "node",
                &node_id,
                exp,
                existing.version,
            )));
        }
    }
    if is_tombstoned(&existing) {
        return Ok(AutomationDeleteRes { id, deleted: true });
    }
    let mut automation = decode_active_automation(&existing)?;
    automation.enabled = false;
    automation.updated_at_ms = now_ms;
    let op = build_automation_put_op(&node_id, &tenant, &automation, AutomationStatus::Deleted)?;
    let eff_caller = effective_caller(caller, &tenant);
    store
        .commit_as(
            &eff_caller,
            &[Precondition::NodeVersion {
                id: node_id,
                expected: existing.version,
            }],
            &[op],
        )
        .map_err(AutomationError::from_commit_error)?;
    Ok(AutomationDeleteRes { id, deleted: true })
}

fn load_all_runs_via_edges(
    store: &dyn StoreBackend,
    auto_node_id: &str,
    automation_id: &str,
) -> Result<Vec<AutomationRun>, AutomationError> {
    let edges = store
        .edge_list_kind(Some(auto_node_id), None, Some(AutomationRunEdge::KIND))
        .map_err(AutomationError::from_store_msg)?;
    let mut runs = Vec::with_capacity(edges.len());
    for edge in edges {
        let Ok(Handle::Node(run_node_id)) = Handle::parse(&edge.dst) else {
            continue;
        };
        let Some(node) = store
            .node_get(&run_node_id)
            .map_err(AutomationError::from_store_msg)?
        else {
            continue;
        };
        if node.deleted {
            continue;
        }
        let Ok(run) = AutomationRun::from_node(&node) else {
            continue;
        };
        if run.automation_id == automation_id {
            runs.push(run);
        }
    }
    Ok(runs)
}

/// Lists historical `automation_run` nodes linked by `automation.run` edges, newest first.
///
/// Works for both active and tombstoned automations so audit history remains inspectable.
pub fn store_list_automation_runs(
    store: &dyn StoreBackend,
    tenant_id: Option<&str>,
    id: &str,
    limit: Option<usize>,
) -> Result<Vec<AutomationRun>, AutomationError> {
    let limit = validate_limit("runs_limit", limit, DEFAULT_RUNS_LIMIT, MAX_RUNS_LIMIT)?;
    let (_, clean_id, auto_node_id) = resolve_tenant_and_id(tenant_id, id)?;
    let mut runs = load_all_runs_via_edges(store, &auto_node_id, &clean_id)?;
    runs.sort_by(|a, b| {
        b.started_at_ms
            .cmp(&a.started_at_ms)
            .then_with(|| b.finished_at_ms.cmp(&a.finished_at_ms))
            .then_with(|| b.run_id.cmp(&a.run_id))
    });
    runs.truncate(limit);
    Ok(runs)
}

/// Summary of prior `do` fires used to enforce `cooldown_s` and `max_fires_per_hour`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FireWindowStats {
    pub latest_fire_ms: Option<i64>,
    pub fires_in_window: u32,
}

pub(crate) fn store_fire_window_stats(
    store: &dyn StoreBackend,
    auto_node_id: &str,
    automation_id: &str,
    now_ms: i64,
    window_ms: i64,
) -> Result<FireWindowStats, AutomationError> {
    let cutoff = now_ms.saturating_sub(window_ms);
    let runs = load_all_runs_via_edges(store, auto_node_id, automation_id)?;
    let mut stats = FireWindowStats::default();
    for run in runs {
        if !run.counted_as_do_fire() {
            continue;
        }
        let ts = run.started_at_ms;
        stats.latest_fire_ms = Some(stats.latest_fire_ms.map_or(ts, |prev| prev.max(ts)));
        if ts > cutoff && ts <= now_ms {
            stats.fires_in_window = stats.fires_in_window.saturating_add(1);
        }
    }
    Ok(stats)
}

/// Rule-state mutation applied atomically alongside an `automation_run` commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostRunRuleTransition {
    None,
    Skipped { next_check_at_ms: Option<i64> },
    Succeeded,
    Failed,
}

pub(crate) struct CommitRunRequest<'a> {
    pub tenant_id: &'a str,
    pub run: AutomationRun,
    pub transition: PostRunRuleTransition,
    pub origin_chain: &'a [String],
}

/// Atomically persists an `automation_run` `Node`, its `automation.run` `Edge`, any CAS-guarded
/// `automation` state transition (`next_check_at_ms`, `consecutive_failures`, `one_shot`, or
/// circuit-breaker auto-pause), and a durable `cron.automation_alert` event when the circuit
/// breaker trips.
pub(crate) fn store_commit_automation_run(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: CommitRunRequest<'_>,
) -> Result<AutomationRun, AutomationError> {
    let auto_node_id = automation_node_id(req.tenant_id, &req.run.automation_id);
    let run_node_id = automation_run_node_id(&req.run.automation_id, &req.run.run_id);
    let eff_caller = effective_caller(caller, req.tenant_id);

    for attempt in 0..MAX_RUN_CAS_RETRIES {
        let mut run = req.run.clone();
        let mut preconditions = vec![Precondition::NodeVersion {
            id: run_node_id.clone(),
            expected: 0,
        }];
        let mut extra_ops = Vec::new();

        if req.transition != PostRunRuleTransition::None {
            if let Some(auto_node) = store
                .node_get(&auto_node_id)
                .map_err(AutomationError::from_store_msg)?
                .filter(|n| !is_tombstoned(n))
            {
                let current = decode_active_automation(&auto_node)?;
                let mut next = current.clone();
                let mut tripped_breaker = false;
                let mut disabled = false;

                match req.transition {
                    PostRunRuleTransition::None => {}
                    PostRunRuleTransition::Skipped { next_check_at_ms } => {
                        next.next_check_at_ms = next_check_at_ms;
                    }
                    PostRunRuleTransition::Succeeded => {
                        next.consecutive_failures = 0;
                        next.next_check_at_ms = None;
                        if next.guardrails.one_shot {
                            disabled = current.enabled;
                            next.enabled = false;
                        }
                    }
                    PostRunRuleTransition::Failed => {
                        next.consecutive_failures = next.consecutive_failures.saturating_add(1);
                        let cap = next.guardrails.max_consecutive_failures;
                        if cap > 0 && next.consecutive_failures >= cap {
                            disabled = current.enabled;
                            tripped_breaker = current.enabled;
                            next.enabled = false;
                        }
                    }
                }

                run.disabled_after_run = disabled;
                if next != current {
                    next.updated_at_ms = run.finished_at_ms;
                    let status = AutomationStatus::from_enabled(next.enabled);
                    preconditions.push(Precondition::NodeVersion {
                        id: auto_node_id.clone(),
                        expected: auto_node.version,
                    });
                    extra_ops.push(build_automation_put_op(
                        &auto_node_id,
                        req.tenant_id,
                        &next,
                        status,
                    )?);
                }
                if tripped_breaker {
                    extra_ops.push(CommitOp::EmitEvent {
                        kind: EVENT_CRON_AUTOMATION_ALERT.to_string(),
                        actor: OMITTED_ACTOR.into(),
                        target: auto_node_id.clone(),
                        payload: json!({
                            "automation_id": next.id,
                            "tenant_id": req.tenant_id,
                            "run_id": run.run_id,
                            "trace_id": run.trace_id,
                            "reason": "max_consecutive_failures",
                            "consecutive_failures": next.consecutive_failures,
                            "max_consecutive_failures": next.guardrails.max_consecutive_failures,
                            "origin_automation_id": next.id,
                            "origin_chain": req.origin_chain,
                            "occurred_at_ms": run.finished_at_ms,
                        }),
                    });
                }
            }
        }

        let run_put = CommitOp::put_typed_node(Some(run_node_id.clone()), OMITTED_ACTOR, &run)
            .map_err(AutomationError::InvalidArguments)?;
        let edge_kind = AutomationRunEdge::kind().map_err(AutomationError::InvalidArguments)?;
        validate_id("edge src", &auto_node_id).map_err(AutomationError::InvalidArguments)?;
        let edge_put = CommitOp::PutEdge {
            actor: OMITTED_ACTOR.into(),
            src: auto_node_id.clone(),
            dst: Handle::Node(run_node_id.clone()),
            kind: Some(edge_kind.into_inner()),
        };

        let mut ops = Vec::with_capacity(2 + extra_ops.len());
        ops.push(run_put);
        ops.push(edge_put);
        ops.extend(extra_ops);

        // Omit privileged CommitMeta fields so direct and BridgeStoreBackend commits both succeed.
        let client_op_id = automation_client_op_id(
            "run",
            &json!([auto_node_id, run.run_id, attempt]),
        );
        match store.commit_with_meta(
            &eff_caller.principal,
            &preconditions,
            &ops,
            &CommitMeta::with_client_op_id(client_op_id),
        ) {
            Ok(_) => return Ok(run),
            Err(CommitError::PreconditionFailed(msg)) => {
                if attempt + 1 == MAX_RUN_CAS_RETRIES {
                    return Err(AutomationError::Conflict(msg));
                }
            }
            Err(err) => return Err(AutomationError::from_commit_error(err)),
        }
    }

    Err(AutomationError::Conflict(format!(
        "failed to commit automation run '{run_node_id}' after {MAX_RUN_CAS_RETRIES} CAS attempts"
    )))
}

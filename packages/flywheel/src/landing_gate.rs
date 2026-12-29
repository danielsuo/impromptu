//! Fail-closed `store.commit.before` landing gate (`group = "landing_gate"`, `kind = "policy"`).
//!
//! Vetoes transitioning a code task to `status:done` (or `status:resolved`) when:
//! - `require_submitted_on_done` is enabled and `pending_cl` lacks a verified `submitted_cl`, or
//! - `require_dev_gate && promotion.dev_url.is_some()` and a repo-code task lacks a `dev_verified`
//!   receipt/tag.
//!
//! Cleanly allows explicit `hold_pending`, exempt resolutions (`already_shipped`, `superseded`,
//! `no_code`, `duplicate`, `wontfix`), and non-code tasks.

use crate::config::{FlywheelConfig, sanitize_slug};
use crate::scrub_flywheel_child_env;
use crate::triage::{FLYWHEEL_BINDING_PREFIX, FLYWHEEL_BINDING_TAG, is_human_principal};
use crate::child::{CommandRunOutcome, run_command_pgid};
use impromptu_core::{Context, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::{CommitOp, Edge, Handle, Node, EVENT_STORE_COMMIT_BEFORE};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

pub const LANDING_GATE_NAME: &str = "landing_gate";
pub const EVENT_TRACE_LANDING_BLOCKED: &str = "trace.flywheel_landing_blocked";

pub(crate) const EXEMPT_RESOLUTIONS: &[&str] = &[
    "already_shipped",
    "superseded",
    "no_code",
    "duplicate",
    "wontfix",
];
const VERIFY_SUBMITTED_TIMEOUT_SECS: u64 = 10;

/// Store-scoped fail-closed landing gate (`name() == "landing_gate"`).
#[derive(Clone, Debug, Default)]
pub struct LandingGate {
    pub config: FlywheelConfig,
}

impl LandingGate {
    pub fn new(config: FlywheelConfig) -> Self {
        Self { config }
    }

    pub async fn on_before(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        self.on_before_with_meta(payload, &Value::Null, sf).await
    }

    pub async fn on_before_with_meta(
        &self,
        payload: &Value,
        meta: &Value,
        sf: &StateFn,
    ) -> Result<Output, String> {
        if !self.config.enabled {
            return Ok(Output::default());
        }
        let caller_principal = payload
            .get("caller")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let ops = parse_before_ops(payload)?;
        let projected = project_batch_nodes(&ops, sf).await?;
        let touches_receipt = projected.iter().any(|(id, proj)| {
            crate::pure_store::is_landing_receipt_id(id)
                || crate::pure_store::has_landing_receipt_tag(&proj.tags)
                || crate::pure_store::has_landing_receipt_tag(&proj.prev_tags)
        }) || ops.iter().any(|op| {
            matches!(
                op,
                CommitOp::PutNode { id, tags, .. }
                    if id.as_deref().is_none_or(|s| s.trim().is_empty())
                        && crate::pure_store::has_landing_receipt_tag(tags)
            )
        });
        if touches_receipt {
            crate::pure_store::validate_landing_receipt_ops_from_before(
                &self.config,
                caller_principal,
                meta,
                &ops,
                sf,
            )
            .await?;
        }
        let mut run_blocking_health = false;

        for (node_id, proj) in &projected {
            if is_flywheel_binding_node(node_id, proj) {
                let caller_privileged = is_human_principal(caller_principal)
                    || caller_principal.eq_ignore_ascii_case("store");
                if !caller_privileged {
                    return Err(format!(
                        "permission denied: principal '{caller_principal}' cannot mutate flywheel_binding '{node_id}' (human principal required)"
                    ));
                }
            }
            if proj.deleted || !is_task_or_legacy_goal(&proj.tags) {
                continue;
            }
            if !is_human_principal(caller_principal) {
                // Keep circuit_reset_at_ms out of legacy LandingGate until S1b wires
                // TaskUnparkValidator so existing override-role retry resets keep working.
                for field in crate::unpark_guard::GUARDED_TASK_UNPARK_FIELDS {
                    if field == "circuit_reset_at_ms" {
                        continue;
                    }
                    let prev_val = if proj.existed {
                        proj.prev_body.get(field).filter(|v| !v.is_null())
                    } else {
                        None
                    };
                    let next_val = proj.body.get(field).filter(|v| !v.is_null());
                    if prev_val != next_val {
                        return Err(format!(
                            "permission denied: principal '{caller_principal}' cannot mutate '{field}' on task '{node_id}' (human principal required)"
                        ));
                    }
                }
            }
            let task_id = node_id;
            let in_scope_now = self.config.is_task_in_scope(&proj.tags, &proj.body);
            let in_scope_prev = proj.existed
                && self
                    .config
                    .is_task_in_scope(&proj.prev_tags, &proj.prev_body);
            if !in_scope_now && !in_scope_prev {
                continue;
            }
            let next_done = is_done_status(&proj.tags, &proj.body);
            if !next_done {
                continue;
            }
            let prev_done = proj.existed && is_done_status(&proj.prev_tags, &proj.prev_body);
            let prev_pending = extract_pending_guard_token(&proj.prev_body);
            let next_pending = extract_pending_guard_token(&proj.body);
            let next_submitted = extract_submitted_token(&proj.body);
            let prev_submitted = extract_submitted_token(&proj.prev_body);

            // Container rollups skip `LandingGate` ONLY when live `subtask_of` / `step_of`
            // children exist AND the container carries no `pending_change`/`pending_cl` or
            // `submitted_change`/`submitted_cl` of its own (closing dummy-child bypasses).
            if next_pending.is_none()
                && prev_pending.is_none()
                && next_submitted.is_none()
                && prev_submitted.is_none()
                && has_live_subtask_children(task_id, &ops, &projected, sf).await?
            {
                continue;
            }

            // Allow benign edits to already-done tasks unless they strip `submitted_cl`,
            // introduce a new unsubmitted `pending_cl`, strip `dev_verified` on a code task,
            // or strip an existing landing-gate exemption.
            let stripped_submitted_on_close =
                proj.existed && prev_submitted.is_some() && next_submitted.is_none();
            let stripped_submitted = prev_done && stripped_submitted_on_close;
            let introduced_unsubmitted_pending = prev_done
                && next_pending.is_some()
                && next_submitted.is_none()
                && (prev_pending != next_pending || prev_submitted.is_some());
            let stripped_dev_verified = prev_done
                && self.config.should_enforce_dev_gate()
                && has_valid_dev_verified(
                    &proj.prev_tags,
                    &proj.prev_body,
                    prev_submitted.as_deref(),
                )
                && !has_valid_dev_verified(&proj.tags, &proj.body, next_submitted.as_deref());
            let next_exempt = is_exempt_from_landing_gate(&proj.tags, &proj.body);
            let stripped_exemption = prev_done
                && is_exempt_from_landing_gate(&proj.prev_tags, &proj.prev_body)
                && !next_exempt;
            if prev_done
                && !stripped_submitted
                && !introduced_unsubmitted_pending
                && !stripped_dev_verified
                && !stripped_exemption
            {
                continue;
            }

            if next_exempt && !(self.config.require_submitted_on_done && stripped_submitted_on_close)
            {
                continue;
            }
            // Tasks whose CL is already submitted in VCS and verified/promoted through the
            // active dev gate (`PromoteTrain::close_task_promoted`) are recording terminal
            // closeout bookkeeping, not landing new code; blocking closeout on a global health
            // snapshot cannot un-submit the CL and would strand promoted tasks in `approved`.
            let post_promote_closeout = self.config.should_enforce_dev_gate()
                && next_submitted.is_some()
                && next_pending.is_none()
                && has_valid_dev_verified(&proj.tags, &proj.body, next_submitted.as_deref());
            if !prev_done && !post_promote_closeout {
                run_blocking_health = true;
            }

            // 1. Check submitted_cl when pending_cl is present (or was stripped in the same commit
            //    that closed the task without setting submitted_cl or an exempt resolution).
            let effective_pending = next_pending.as_deref().or(prev_pending.as_deref());
            if self.config.require_submitted_on_done && effective_pending.is_some() {
                let Some(ref sub) = next_submitted else {
                    let pending_label = effective_pending.unwrap_or("unknown");
                    return Err(format!(
                        "cannot close '{task_id}' as status:done: pending_cl '{pending_label}' has no verified submitted_cl (next step: submit -> dev gate -> promote -> done; or tag 'hold_pending' / set resolution='already_shipped'|'superseded'|'no_code'|'duplicate'|'wontfix')"
                    ));
                };
                self.verify_submitted_for_done(task_id, sub, &projected, sf)
                    .await?;
            } else if self.config.require_submitted_on_done {
                if stripped_submitted_on_close {
                    let prev_label = prev_submitted.as_deref().unwrap_or("unknown");
                    return Err(format!(
                        "cannot close '{task_id}' as status:done: cannot strip submitted_cl '{prev_label}' from a landed task (no verified submitted_cl)"
                    ));
                }
                if let Some(sub) = next_submitted.as_ref() {
                    self.verify_submitted_for_done(task_id, sub, &projected, sf)
                        .await?;
                }
            }

            // 2. Check dev_verified when dev_url + require_dev_gate are active and task touches code.
            if self.config.should_enforce_dev_gate()
                && task_touches_repo_code(
                    &proj.tags,
                    &proj.body,
                    effective_pending,
                    next_submitted.as_deref(),
                )
            {
                let dev_url = self.config.promotion.dev_url.as_deref().unwrap_or("");
                if !has_valid_dev_verified(&proj.tags, &proj.body, next_submitted.as_deref()) {
                    return Err(format!(
                        "cannot close '{task_id}' as status:done: missing dev_verified receipt for dev_url '{dev_url}' (next step: submit -> dev gate -> promote -> done; or tag 'hold_pending' / set resolution='already_shipped'|'superseded'|'no_code'|'duplicate'|'wontfix')"
                    ));
                }
            }
        }

        if run_blocking_health {
            // O(1) snapshot-only validation via `StateFn` — NEVER spawn health check
            // subprocesses inside `store.commit.before` while holding `StoreHooks::commit_gate`.
            crate::health::check_blocking_health_snapshots(&self.config, sf).await?;
        }

        Ok(Output::default())
    }

    async fn verify_submitted_for_done(
        &self,
        task_id: &str,
        submitted: &str,
        projected: &BTreeMap<String, ProjectedTask>,
        sf: &StateFn,
    ) -> Result<(), String> {
        if self.config.pure_store {
            if !crate::pure_store::requires_landing_receipt(&self.config) {
                return Ok(());
            }
            let receipt_id = crate::pure_store::landing_receipt_node_id(task_id, submitted)?;
            if let Some(proj) = projected.get(&receipt_id) {
                if proj.deleted {
                    return Err(format!(
                        "cannot close '{task_id}' as status:done: missing landing verification receipt '{receipt_id}'"
                    ));
                }
                let receipt: crate::pure_store::LandingVerificationReceipt =
                    serde_json::from_value(proj.body.clone()).map_err(|e| {
                        format!(
                            "cannot close '{task_id}' as status:done: corrupt landing verification receipt '{receipt_id}': {e}"
                        )
                    })?;
                if !receipt.verified {
                    return Err(format!(
                        "cannot close '{task_id}' as status:done: landing receipt '{receipt_id}' is not verified"
                    ));
                }
                if proj.existed && proj.body == proj.prev_body {
                    crate::pure_store::check_landing_receipt_state(
                        &self.config,
                        task_id,
                        submitted,
                        sf,
                    )
                    .await?;
                }
                return Ok(());
            }
            crate::pure_store::check_landing_receipt_state(&self.config, task_id, submitted, sf)
                .await?;
            return Ok(());
        }
        if let Some(ref verify_cmd) = self.config.landing.verify_submitted_cmd {
            verify_submitted_cl(verify_cmd, task_id, submitted).await?;
        }
        Ok(())
    }
}

impl Plugin for LandingGate {
    fn name(&self) -> &str {
        LANDING_GATE_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        if !self.config.enabled {
            return Ok(());
        }
        let gate = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                LANDING_GATE_NAME,
                [EVENT_STORE_COMMIT_BEFORE],
                move |inp: Input, state: Option<StateFn>| {
                    let gate = gate.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        gate.on_before_with_meta(&inp.event.payload, &inp.event.meta, &sf)
                            .await
                    }
                },
            ),
            "Fail-closed landing gate blocking status:done on unsubmitted pending_cl or missing dev_verified receipt.",
            &[EVENT_TRACE_LANDING_BLOCKED],
            &["node:*", "edges?*", "table:*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
struct ProjectedTask {
    existed: bool,
    deleted: bool,
    prev_tags: Vec<String>,
    prev_body: Value,
    tags: Vec<String>,
    body: Value,
}

fn parse_before_ops(payload: &Value) -> Result<Vec<CommitOp>, String> {
    let ops_val = payload
        .get("ops")
        .ok_or_else(|| "store.commit.before payload missing 'ops'".to_string())?;
    serde_json::from_value::<Vec<CommitOp>>(ops_val.clone())
        .map_err(|e| format!("invalid store.commit.before ops: {e}"))
}

async fn read_node(sf: &StateFn, id: &str) -> Result<Option<Node>, String> {
    let Some(val) = sf(format!("node:{id}")).await? else {
        return Ok(None);
    };
    serde_json::from_value::<Node>(val)
        .map(Some)
        .map_err(|e| format!("decode node '{id}': {e}"))
}

async fn read_edges(sf: &StateFn, query: &str) -> Result<Vec<Edge>, String> {
    let Some(val) = sf(query.to_string()).await? else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value::<Vec<Edge>>(val).map_err(|e| format!("decode {query}: {e}"))
}

fn is_hierarchy_edge_kind(kind: &str) -> bool {
    let k = kind.trim();
    k.eq_ignore_ascii_case("subtask_of") || k.eq_ignore_ascii_case("step_of")
}

async fn has_live_subtask_children(
    task_id: &str,
    ops: &[CommitOp],
    projected: &BTreeMap<String, ProjectedTask>,
    sf: &StateFn,
) -> Result<bool, String> {
    let mut children: BTreeSet<String> = BTreeSet::new();
    for kind in ["subtask_of", "step_of"] {
        for e in read_edges(sf, &format!("edges?dst=node:{task_id}&kind={kind}")).await? {
            let src = e.src.trim();
            if !src.is_empty() {
                children.insert(src.to_string());
            }
        }
    }
    for op in ops {
        match op {
            CommitOp::PutEdge { src, dst: Handle::Node(d), kind: Some(k), .. }
                if is_hierarchy_edge_kind(k) && d.trim() == task_id =>
            {
                let child = src.trim();
                if !child.is_empty() {
                    children.insert(child.to_string());
                }
            }
            CommitOp::DeleteEdge { src, dst: Handle::Node(d), kind: Some(k), .. }
                if is_hierarchy_edge_kind(k) && d.trim() == task_id =>
            {
                children.remove(src.trim());
            }
            _ => {}
        }
    }
    for child_id in children {
        let is_live = if let Some(p) = projected.get(&child_id) {
            !p.deleted && !has_tag(&p.tags, "superseded")
        } else {
            read_node(sf, &child_id)
                .await?
                .is_some_and(|n| !n.deleted && !has_tag(&n.tags, "superseded"))
        };
        if is_live {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn project_batch_nodes(
    ops: &[CommitOp],
    sf: &StateFn,
) -> Result<BTreeMap<String, ProjectedTask>, String> {
    let mut map: BTreeMap<String, ProjectedTask> = BTreeMap::new();
    let mut seq = 0usize;

    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, body, .. } => {
                let nid = match id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(s) => s.to_string(),
                    None => {
                        seq += 1;
                        format!("__new_{seq}")
                    }
                };
                if !map.contains_key(&nid) {
                    let prev = if nid.starts_with("__new_") {
                        None
                    } else {
                        read_node(sf, &nid).await?
                    };
                    let entry = match prev {
                        Some(n) => ProjectedTask {
                            existed: !n.deleted,
                            deleted: n.deleted,
                            prev_tags: n.tags.clone(),
                            prev_body: n.body.clone(),
                            tags: n.tags,
                            body: n.body,
                        },
                        None => ProjectedTask {
                            prev_body: json!({}),
                            body: json!({}),
                            ..ProjectedTask::default()
                        },
                    };
                    map.insert(nid.clone(), entry);
                }
                let entry = map.get_mut(&nid).expect("just inserted");
                entry.deleted = false;
                merge_tags(&mut entry.tags, tags);
                entry.body = body.clone();
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let nid = id.trim().to_string();
                if nid.is_empty() {
                    continue;
                }
                ensure_loaded(&mut map, &nid, sf).await?;
                if let Some(entry) = map.get_mut(&nid) {
                    if entry.deleted {
                        entry.deleted = false;
                        entry.tags.clear();
                        entry.body = json!({});
                    }
                    let _ = impromptu_core::state::apply_json_merge_patch(&mut entry.body, patch);
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                let nid = id.trim().to_string();
                if nid.is_empty() {
                    continue;
                }
                ensure_loaded(&mut map, &nid, sf).await?;
                if let Some(entry) = map.get_mut(&nid) {
                    merge_tags(&mut entry.tags, tags);
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let nid = id.trim().to_string();
                if nid.is_empty() {
                    continue;
                }
                ensure_loaded(&mut map, &nid, sf).await?;
                if let Some(entry) = map.get_mut(&nid) {
                    let drop_set: BTreeSet<&str> = tags
                        .iter()
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .collect();
                    entry.tags.retain(|t| !drop_set.contains(t.trim()));
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim().to_string();
                if nid.is_empty() {
                    continue;
                }
                ensure_loaded(&mut map, &nid, sf).await?;
                if let Some(entry) = map.get_mut(&nid) {
                    entry.deleted = true;
                }
            }
            _ => {}
        }
    }
    Ok(map)
}

async fn ensure_loaded(
    map: &mut BTreeMap<String, ProjectedTask>,
    nid: &str,
    sf: &StateFn,
) -> Result<(), String> {
    if map.contains_key(nid) {
        return Ok(());
    }
    if let Some(n) = read_node(sf, nid).await? {
        map.insert(
            nid.to_string(),
            ProjectedTask {
                existed: !n.deleted,
                deleted: n.deleted,
                prev_tags: n.tags.clone(),
                prev_body: n.body.clone(),
                tags: n.tags,
                body: n.body,
            },
        );
    }
    Ok(())
}

fn merge_tags(dst: &mut Vec<String>, src: &[String]) {
    for tag in src {
        let t = tag.trim();
        if !t.is_empty() && !dst.iter().any(|existing| existing == t) {
            dst.push(t.to_string());
        }
    }
}

pub(crate) fn has_tag(tags: &[String], want: &str) -> bool {
    tags.iter().any(|t| t.eq_ignore_ascii_case(want))
}

pub(crate) fn is_task_or_legacy_goal(tags: &[String]) -> bool {
    has_tag(tags, "task") || has_tag(tags, "goal")
}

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

fn is_absent_change_value(val: &Value) -> bool {
    match val {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        _ => false,
    }
}

/// Selects the authoritative change field from `body`, preferring `canonical` over `legacy`
/// without falling back when `canonical` is present with a malformed value.
pub fn select_change_field<'a>(
    body: &'a Value,
    canonical: &'static str,
    legacy: &'static str,
) -> Option<(&'static str, &'a Value)> {
    if let Some(v) = body.get(canonical).filter(|v| !is_absent_change_value(v)) {
        return Some((canonical, v));
    }
    body.get(legacy)
        .filter(|v| !is_absent_change_value(v))
        .map(|v| (legacy, v))
}

fn extract_scalar_change_token(val: &Value) -> Option<String> {
    match val {
        Value::Number(n) => n.as_u64().filter(|&v| v > 0).map(|v| v.to_string()),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t.bytes().all(|b| b == b'0') || t.contains('\0') {
                return None;
            }
            let low = t.to_ascii_lowercase();
            if let Some(rest) = low.strip_prefix("cl/").or_else(|| low.strip_prefix('#')) {
                let r = rest.trim();
                if r.is_empty() || r.bytes().all(|b| b == b'0') {
                    return None;
                }
            }
            Some(t.to_string())
        }
        _ => None,
    }
}

/// Extracts a raw, NUL-free change token from a positive integer, non-empty string, or 1-level
/// structured change object (checking the first non-empty key in `CHANGE_OBJECT_KEYS`).
pub fn extract_change_value_token(val: &Value) -> Option<String> {
    match val {
        Value::Object(obj) => CHANGE_OBJECT_KEYS
            .iter()
            .find_map(|k| obj.get(*k).filter(|v| !is_absent_change_value(v)))
            .and_then(extract_scalar_change_token),
        other => extract_scalar_change_token(other),
    }
}

pub(crate) fn extract_pending_token(body: &Value) -> Option<String> {
    select_change_field(body, "pending_change", "pending_cl")
        .and_then(|(_, v)| extract_change_value_token(v))
}

pub(crate) fn extract_submitted_token(body: &Value) -> Option<String> {
    select_change_field(body, "submitted_change", "submitted_cl")
        .and_then(|(_, v)| extract_change_value_token(v))
}

const MAX_EXACT_F64_INT: f64 = (1_i64 << 53) as f64;

/// Parses a strictly positive epoch-millisecond timestamp from a JSON integer or an exact
/// integral float (`<= 2^53`), rejecting `<= 0`, fractional, non-finite, and non-numeric values.
pub(crate) fn parse_pos_ts_ms(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    if let Some(ts) = v.as_i64() {
        return (ts > 0).then_some(ts);
    }
    let f = v.as_f64()?;
    (f.is_finite() && f > 0.0 && f <= MAX_EXACT_F64_INT && f.fract() == 0.0).then_some(f as i64)
}

/// Extracts a task body's positive creation timestamp (`created_ms`, falling back to `created_at`
/// and `created_at_ms`).
pub(crate) fn extract_task_created_ms(body: &Value) -> Option<i64> {
    ["created_ms", "created_at", "created_at_ms"]
        .into_iter()
        .find_map(|key| parse_pos_ts_ms(body.get(key)))
}

/// Like [`extract_pending_token`], except a malformed `pending_change` never masks a legacy
/// `pending_cl` or bypasses `LandingGate`'s unsubmitted-change guard.
fn extract_pending_guard_token(body: &Value) -> Option<String> {
    let (field, val) = select_change_field(body, "pending_change", "pending_cl")?;
    extract_change_value_token(val).or_else(|| {
        if field == "pending_change" {
            body.get("pending_cl")
                .and_then(extract_change_value_token)
                .or_else(|| Some("<invalid pending_change>".to_string()))
        } else {
            Some(format!("<invalid {field}>"))
        }
    })
}

pub(crate) fn is_done_status(tags: &[String], body: &Value) -> bool {
    let mut found_status_tag = false;
    for t in tags {
        if let Some(rest) = t.strip_prefix("status:") {
            let s = rest.trim().to_ascii_lowercase();
            if !s.is_empty() {
                found_status_tag = true;
                if matches!(s.as_str(), "done" | "resolved") {
                    return true;
                }
            }
        }
    }
    if found_status_tag {
        return false;
    }
    body.get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|s| matches!(s.as_str(), "done" | "resolved"))
}

pub(crate) fn extract_exempt_resolution(tags: &[String], body: &Value) -> Option<&'static str> {
    if let Some(res) = body.get("resolution").and_then(Value::as_str) {
        let trimmed = res.trim();
        if let Some(&canon) = EXEMPT_RESOLUTIONS
            .iter()
            .find(|cand| cand.eq_ignore_ascii_case(trimmed))
        {
            return Some(canon);
        }
    }
    tags.iter().find_map(|t| {
        let rest = t.strip_prefix("resolution:")?.trim();
        EXEMPT_RESOLUTIONS
            .iter()
            .copied()
            .find(|cand| cand.eq_ignore_ascii_case(rest))
    })
}

pub(crate) fn has_exempt_resolution(tags: &[String], body: &Value) -> bool {
    extract_exempt_resolution(tags, body).is_some()
}

pub(crate) fn is_exempt_from_landing_gate(tags: &[String], body: &Value) -> bool {
    has_tag(tags, "hold_pending")
        || body.get("hold_pending").and_then(Value::as_bool) == Some(true)
        || has_exempt_resolution(tags, body)
}

pub(crate) fn extract_cl_token(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(extract_change_value_token)
}

pub(crate) fn task_touches_repo_code(
    tags: &[String],
    body: &Value,
    pending_cl: Option<&str>,
    submitted_cl: Option<&str>,
) -> bool {
    if has_tag(tags, "non_code") || has_tag(tags, "no_code") {
        return false;
    }
    if pending_cl.is_some()
        || submitted_cl.is_some()
        || has_tag(tags, "code")
        || body.get("touches_code").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    if tags.iter().any(|t| {
        t.strip_prefix("scope:")
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }) {
        return true;
    }
    for key in ["scopes", "file_scopes", "paths"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            if arr
                .iter()
                .filter_map(Value::as_str)
                .any(|s| !s.trim().is_empty())
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn parse_cl_number(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Some(n) = trimmed.parse::<u64>().ok().filter(|&n| n > 0) {
        return Some(n);
    }
    let lowered = trimmed.to_ascii_lowercase();
    let stripped = lowered
        .strip_prefix("cl/")
        .or_else(|| lowered.strip_prefix('#'))
        .unwrap_or(&lowered);
    stripped.trim().parse::<u64>().ok().filter(|&n| n > 0)
}

fn revision_satisfies_submitted(rev: &str, submitted_num: Option<u64>) -> bool {
    let trimmed = rev.trim();
    if trimmed.is_empty() {
        return false;
    }
    match (submitted_num, parse_cl_number(trimmed)) {
        (Some(sub_n), Some(ver_n)) => ver_n >= sub_n,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn has_valid_dev_verified(tags: &[String], body: &Value, submitted_cl: Option<&str>) -> bool {
    let submitted_num = submitted_cl.and_then(parse_cl_number);

    // Inspect explicit `dev_verified:<rev>` tags first so stale tags never bypass a newer CL.
    let mut saw_stamped_tag = false;
    let mut any_valid_stamped_tag = false;
    let mut saw_bare_tag = false;
    for t in tags {
        let trimmed = t.trim();
        if trimmed.eq_ignore_ascii_case("dev_verified") {
            saw_bare_tag = true;
        } else if let Some(rest) = trimmed
            .strip_prefix("dev_verified:")
            .or_else(|| trimmed.strip_prefix("DEV_VERIFIED:"))
        {
            let rev = rest.trim();
            if !rev.is_empty() {
                saw_stamped_tag = true;
                if revision_satisfies_submitted(rev, submitted_num) {
                    any_valid_stamped_tag = true;
                }
            }
        }
    }
    if any_valid_stamped_tag {
        return true;
    }
    if saw_bare_tag && !saw_stamped_tag {
        return true;
    }

    if let Some(cl) = extract_cl_token(body, "dev_verified_cl") {
        return revision_satisfies_submitted(&cl, submitted_num);
    }

    match body.get("dev_verified") {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => revision_satisfies_submitted(s, submitted_num),
        Some(Value::Number(n)) => n
            .as_u64()
            .is_some_and(|ver_n| ver_n > 0 && submitted_num.is_none_or(|sub_n| ver_n >= sub_n)),
        Some(v @ Value::Object(obj)) => {
            if obj.get("gate_passed").and_then(Value::as_bool) == Some(false)
                || obj.get("ok").and_then(Value::as_bool) == Some(false)
            {
                return false;
            }
            for key in ["build_cl", "cl", "commit"] {
                if let Some(tok) = extract_cl_token(v, key) {
                    return revision_satisfies_submitted(&tok, submitted_num);
                }
            }
            obj.get("gate_passed").and_then(Value::as_bool) == Some(true)
                || obj.get("ok").and_then(Value::as_bool) == Some(true)
        }
        _ => false,
    }
}

pub(crate) fn sanitize_submitted_slug(raw: &str) -> Result<String, String> {
    if let Some(n) = parse_cl_number(raw) {
        return Ok(n.to_string());
    }
    sanitize_slug("submitted_cl", raw).map(str::to_string)
}

async fn verify_submitted_cl(
    argv: &[String],
    task_id: &str,
    submitted_cl: &str,
) -> Result<(), String> {
    let clean_task = sanitize_slug("task_id", task_id)?;
    let clean_cl = sanitize_submitted_slug(submitted_cl)?;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    scrub_flywheel_child_env(&mut cmd);
    cmd.env("FLYWHEEL_TASK_ID", clean_task)
        .env("FLYWHEEL_SUBMITTED_CL", &clean_cl);
    let outcome = run_command_pgid(
        cmd,
        None,
        std::time::Duration::from_secs(VERIFY_SUBMITTED_TIMEOUT_SECS),
        None,
    )
    .await
    .map_err(|e| {
        format!("cannot close '{task_id}' as status:done: failed to run verify_submitted_cmd: {e}")
    })?;
    match outcome {
        CommandRunOutcome::Exited { code: 0, .. } => Ok(()),
        CommandRunOutcome::Exited { code, stderr, .. } => {
            let err_text = String::from_utf8_lossy(&stderr).trim().to_string();
            let detail = if err_text.is_empty() {
                format!("exit {code}")
            } else {
                err_text
            };
            Err(format!(
                "cannot close '{task_id}' as status:done: submitted_cl '{clean_cl}' failed verification ({detail}) (next step: submit -> dev gate -> promote -> done)"
            ))
        }
        CommandRunOutcome::TimedOut | CommandRunOutcome::Cancelled => Err(format!(
            "cannot close '{task_id}' as status:done: verify_submitted_cmd timed out verifying submitted_cl '{clean_cl}'"
        )),
    }
}

fn is_flywheel_binding_node(node_id: &str, proj: &ProjectedTask) -> bool {
    node_id.starts_with(FLYWHEEL_BINDING_PREFIX)
        || has_tag(&proj.tags, FLYWHEEL_BINDING_TAG)
        || has_tag(&proj.prev_tags, FLYWHEEL_BINDING_TAG)
}

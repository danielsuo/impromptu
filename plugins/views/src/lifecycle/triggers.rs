//! Store-first managed ingestion triggers (`owns_trigger`: `view_class | view_instance ->
//! cron_trigger`, `specs/views.md` 4.2.2 Path F, 4.3.3, 6.4, M3).
//!
//! Preserves the strict zero-sibling-Cargo-edge DAG (`0` dep on `impromptu_cron`): writes standard
//! `cron_trigger:<tenant_id>:<name>` Store nodes reconciled directly by `plugins/cron`'s Store
//! watcher (`status:active` / `status:paused` tags + `body.status` + `body.spec.status`), stores
//! budgets and open/subscribed attachment leases under `body.spec.source_config.views_managed`,
//! auto-sleeps triggers when `active_attachments == 0 && !keep_alive_detached` (or when no live
//! instance remains), fails closed with `E_TAINT_BLOCKED` on Ring 3b / tainted classes, and reaps
//! triggers deterministically on instance close, class deletion, and crash-journal recovery.

use super::instances::ensure_instance_caller_access;
use super::*;

const CRON_TRIGGER_PREFIX: &str = "cron_trigger:";
const DEFAULT_TENANT_ID: &str = "default";
const VIEWS_MANAGED_KEY: &str = "views_managed";
const MAX_ATTACHMENTS_PER_TRIGGER: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ManagedTriggerMeta {
    class_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instance_id: Option<String>,
    scope: ViewTriggerScope,
    budget: ViewTriggerBudget,
    #[serde(default)]
    keep_alive_detached: bool,
    #[serde(default)]
    manual_pause: bool,
    #[serde(default)]
    sleep_reason: Option<ViewTriggerSleepReason>,
    #[serde(default)]
    attachments: Vec<ViewTriggerAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    as_of_ms: Option<i64>,
}

fn validate_tenant_id(raw: Option<&str>) -> Result<String, ViewsError> {
    let Some(t) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DEFAULT_TENANT_ID.to_string());
    };
    if t.len() > 64
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(ViewsError::Invalid(format!(
            "invalid_identifier: tenant_id '{t}' must match [A-Za-z0-9_.-] (<= 64 bytes)"
        )));
    }
    Ok(t.to_string())
}

fn validate_trigger_name(raw: &str) -> Result<String, ViewsError> {
    let t = raw.trim();
    if t.is_empty()
        || t.len() > 96
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(ViewsError::Invalid(format!(
            "invalid_identifier: trigger name '{raw}' must match [A-Za-z0-9_.-] (1..=96 bytes)"
        )));
    }
    Ok(t.to_string())
}

fn validate_cron_5field(expr: &str) -> Result<String, ViewsError> {
    let trimmed = expr.trim();
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(ViewsError::Invalid(format!(
            "invalid_cron: '{expr}' must be a 5-field cron expression (min hour dom mon dow)"
        )));
    }
    let bounds = [(0u32, 59u32), (0, 23), (1, 31), (1, 12), (0, 7)];
    for (field, (lo, hi)) in fields.iter().zip(bounds) {
        if field.is_empty() {
            return Err(ViewsError::Invalid(format!("invalid_cron: empty field in '{expr}'")));
        }
        for part in field.split(',') {
            let (range_part, step_opt) = match part.split_once('/') {
                Some((r, s)) => {
                    let step: u32 = s.parse().map_err(|_| {
                        ViewsError::Invalid(format!("invalid_cron: bad step '{s}' in '{expr}'"))
                    })?;
                    if step == 0 {
                        return Err(ViewsError::Invalid(format!(
                            "invalid_cron: zero step in '{expr}'"
                        )));
                    }
                    (r, Some(step))
                }
                None => (part, None),
            };
            let _ = step_opt;
            if range_part == "*" {
                continue;
            }
            if let Some((a, b)) = range_part.split_once('-') {
                let start: u32 = a.parse().map_err(|_| {
                    ViewsError::Invalid(format!("invalid_cron: bad range '{part}' in '{expr}'"))
                })?;
                let end: u32 = b.parse().map_err(|_| {
                    ViewsError::Invalid(format!("invalid_cron: bad range '{part}' in '{expr}'"))
                })?;
                if start < lo || end > hi || start > end {
                    return Err(ViewsError::Invalid(format!(
                        "invalid_cron: range '{part}' out of bounds {lo}..={hi} in '{expr}'"
                    )));
                }
            } else {
                let v: u32 = range_part.parse().map_err(|_| {
                    ViewsError::Invalid(format!("invalid_cron: bad value '{part}' in '{expr}'"))
                })?;
                if v < lo || v > hi {
                    return Err(ViewsError::Invalid(format!(
                        "invalid_cron: value '{v}' out of bounds {lo}..={hi} in '{expr}'"
                    )));
                }
            }
        }
    }
    Ok(trimmed.to_string())
}

fn read_managed_meta(node: &Node) -> Option<ManagedTriggerMeta> {
    let raw = node
        .body
        .get("spec")
        .and_then(|s| s.get("source_config"))
        .and_then(|sc| sc.get(VIEWS_MANAGED_KEY))?;
    serde_json::from_value(raw.clone()).ok()
}

fn trigger_tags(tenant_id: &str, class_id: &str, instance_id: Option<&str>, active: bool) -> Vec<String> {
    let status = if active { "active" } else { "paused" };
    let mut tags = vec![
        NODE_KIND_CRON_TRIGGER.to_string(),
        format!("tenant:{tenant_id}"),
        "source:schedule".to_string(),
        format!("status:{status}"),
        format!("{TAG_PREFIX_VIEW_CLASS}{class_id}"),
    ];
    if let Some(iid) = instance_id {
        tags.push(format!("{TAG_PREFIX_VIEW_INSTANCE}{iid}"));
    }
    tags
}

fn status_tags_for_transition(node: &Node, next_active: bool) -> (Option<String>, Option<String>) {
    let (want, drop) = if next_active {
        ("status:active", "status:paused")
    } else {
        ("status:paused", "status:active")
    };
    let rem = node.has_tag(drop).then(|| drop.to_string());
    let add = if !node.has_tag(want) && (node.has_tag(drop) || node.has_tag(want)) {
        Some(want.to_string())
    } else {
        None
    };
    (rem, add)
}

/// Appends Store ops that pause both canonical `plugins/cron` `cron_trigger` nodes (`status =
/// "paused"` + `spec.status = "paused"` + `status:paused` tag) and lightweight unmanaged
/// `cron_trigger` nodes (`enabled = false`, `paused_by_view`).
pub(super) fn append_trigger_pause_ops(
    actor: &str,
    node: &Node,
    paused_by: &str,
    reason: ViewTriggerSleepReason,
    ops: &mut Vec<CommitOp>,
) {
    let mut patch = serde_json::Map::new();
    patch.insert("enabled".into(), Value::Bool(false));
    patch.insert("paused_by_view".into(), Value::String(paused_by.to_string()));
    if node.body.get("spec").is_some() || node.body.get("status").is_some() {
        patch.insert("status".into(), Value::String("paused".into()));
    }
    if let Some(mut meta) = read_managed_meta(node) {
        meta.sleep_reason = Some(reason);
        if matches!(reason, ViewTriggerSleepReason::SoftClosed | ViewTriggerSleepReason::ClassTrashed) {
            meta.attachments.clear();
        }
        let tenant = node
            .body
            .get("tenant_id")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_TENANT_ID);
        patch.insert(
            "tags".into(),
            json!([
                NODE_KIND_CRON_TRIGGER,
                format!("tenant:{tenant}"),
                "source:schedule",
                "status:paused",
            ]),
        );
        patch.insert(
            "spec".into(),
            json!({
                "status": "paused",
                "source_config": { VIEWS_MANAGED_KEY: meta },
            }),
        );
    } else if node.body.get("spec").is_some() {
        patch.insert("spec".into(), json!({ "status": "paused" }));
    }
    ops.push(CommitOp::PatchNode {
        id: node.id.clone(),
        patch: Value::Object(patch),
        actor: actor.to_string(),
    });
    let (rem, add) = status_tags_for_transition(node, false);
    if let Some(r) = rem {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: vec![r],
            actor: actor.to_string(),
        });
    }
    if let Some(a) = add {
        ops.push(CommitOp::AddTags {
            id: node.id.clone(),
            tags: vec![a],
            actor: actor.to_string(),
        });
    }
}

/// Appends Store ops that restore an instance-scoped `owns_trigger` node on `view_instance_delete(
/// restore=true)`: unmanaged triggers re-enable directly; view-managed triggers wake immediately if
/// `keep_alive_detached || active_attachments > 0`, otherwise transition cleanly into
/// `idle_no_attachments` auto-sleep until a client re-subscribes.
pub(super) fn append_trigger_restore_ops(
    actor: &str,
    node: &Node,
    now_ms: i64,
    ops: &mut Vec<CommitOp>,
) {
    if let Some(mut meta) = read_managed_meta(node) {
        meta.attachments.retain(|a| a.expires_at_ms > now_ms);
        let should_run = !meta.manual_pause && (meta.keep_alive_detached || !meta.attachments.is_empty());
        meta.sleep_reason = if meta.manual_pause {
            Some(ViewTriggerSleepReason::ManualPause)
        } else if should_run {
            None
        } else {
            Some(ViewTriggerSleepReason::IdleNoAttachments)
        };
        let status_str = if should_run { "active" } else { "paused" };
        let tenant = node
            .body
            .get("tenant_id")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_TENANT_ID);
        ops.push(CommitOp::PatchNode {
            id: node.id.clone(),
            patch: json!({
                "enabled": should_run,
                "paused_by_view": if should_run { Value::Null } else { json!(meta.instance_id.as_deref().unwrap_or(&meta.class_id)) },
                "status": status_str,
                "tags": [
                    NODE_KIND_CRON_TRIGGER,
                    format!("tenant:{tenant}"),
                    "source:schedule",
                    format!("status:{status_str}"),
                ],
                "spec": {
                    "status": status_str,
                    "source_config": { VIEWS_MANAGED_KEY: meta },
                },
            }),
            actor: actor.to_string(),
        });
        let (rem, add) = status_tags_for_transition(node, should_run);
        if let Some(r) = rem {
            ops.push(CommitOp::RemoveTags {
                id: node.id.clone(),
                tags: vec![r],
                actor: actor.to_string(),
            });
        }
        if let Some(a) = add {
            ops.push(CommitOp::AddTags {
                id: node.id.clone(),
                tags: vec![a],
                actor: actor.to_string(),
            });
        }
    } else {
        ops.push(CommitOp::PatchNode {
            id: node.id.clone(),
            patch: json!({ "enabled": true, "paused_by_view": Value::Null }),
            actor: actor.to_string(),
        });
    }
}

fn desired_state(
    meta: &ManagedTriggerMeta,
    class_active: bool,
    has_live_instance: bool,
    instance_soft_closed: bool,
) -> (bool, Option<ViewTriggerSleepReason>) {
    if !class_active {
        return (false, Some(ViewTriggerSleepReason::ClassTrashed));
    }
    if instance_soft_closed {
        return (false, Some(ViewTriggerSleepReason::SoftClosed));
    }
    if meta.manual_pause {
        return (false, Some(ViewTriggerSleepReason::ManualPause));
    }
    if !has_live_instance {
        return (false, Some(ViewTriggerSleepReason::IdleNoAttachments));
    }
    if !meta.attachments.is_empty() || meta.keep_alive_detached {
        (true, None)
    } else {
        (false, Some(ViewTriggerSleepReason::IdleNoAttachments))
    }
}

fn trigger_item_from_node(node: &Node, owner_node_id: &str, now_ms: i64) -> ViewTriggerItem {
    let status = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            if node.has_tag("status:paused")
                || node.body.get("enabled").and_then(Value::as_bool) == Some(false)
            {
                "paused".into()
            } else {
                "active".into()
            }
        });
    let spec = node.body.get("spec");
    let name = node
        .body
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| spec.and_then(|s| s.get("name")).and_then(Value::as_str))
        .unwrap_or(&node.id)
        .to_string();
    let tenant_id = node
        .body
        .get("tenant_id")
        .and_then(Value::as_str)
        .or_else(|| spec.and_then(|s| s.get("tenant_id")).and_then(Value::as_str))
        .unwrap_or(DEFAULT_TENANT_ID)
        .to_string();
    let every_secs = spec
        .and_then(|s| s.get("every_secs"))
        .and_then(Value::as_u64)
        .or_else(|| {
            node.body
                .get("interval_ms")
                .and_then(Value::as_u64)
                .map(|ms| (ms / 1_000).max(1))
        })
        .unwrap_or(0);
    let cron = spec
        .and_then(|s| s.get("cron"))
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(meta) = read_managed_meta(node) {
        let active_attachments = meta
            .attachments
            .iter()
            .filter(|a| a.expires_at_ms > now_ms)
            .count();
        let sleeping = status != "active";
        ViewTriggerItem {
            trigger_id: node.id.clone(),
            owner_node_id: owner_node_id.to_string(),
            scope: meta.scope,
            class_id: meta.class_id,
            instance_id: meta.instance_id,
            name,
            tenant_id,
            status,
            sleeping,
            sleep_reason: if sleeping { meta.sleep_reason } else { None },
            keep_alive_detached: meta.keep_alive_detached,
            active_attachments,
            budget: meta.budget,
            every_secs,
            cron,
            source_uri: meta.source_uri,
            etag: meta.etag,
            as_of_ms: meta.as_of_ms,
            node_version: node.version,
            owner: node.owner.clone(),
        }
    } else {
        let scope = if owner_node_id.starts_with("vi_") {
            ViewTriggerScope::Instance
        } else {
            ViewTriggerScope::Class
        };
        let min_ms = every_secs.saturating_mul(1_000).max(MIN_TRIGGER_INTERVAL_MS);
        let sleeping = status != "active";
        ViewTriggerItem {
            trigger_id: node.id.clone(),
            owner_node_id: owner_node_id.to_string(),
            scope,
            class_id: owner_node_id.to_string(),
            instance_id: (scope == ViewTriggerScope::Instance).then(|| owner_node_id.to_string()),
            name,
            tenant_id,
            status,
            sleeping,
            sleep_reason: None,
            keep_alive_detached: true,
            active_attachments: 0,
            budget: ViewTriggerBudget {
                min_interval_ms: min_ms,
                max_runs_per_day: ((86_400_000u64 / min_ms).max(1) as u32)
                    .min(MAX_TRIGGER_RUNS_PER_DAY),
                max_tokens_per_run: 0,
            },
            every_secs,
            cron,
            source_uri: None,
            etag: None,
            as_of_ms: None,
            node_version: node.version,
            owner: node.owner.clone(),
        }
    }
}

struct TriggerReconcileCtx<'a> {
    class_active: bool,
    live_instances: &'a BTreeSet<String>,
    instance_soft_closed: bool,
    now_ms: i64,
}

pub(super) struct TriggerReconcileReport {
    pub(super) slept: Vec<String>,
    pub(super) woke: Vec<String>,
    pub(super) reaped: Vec<String>,
}

impl ViewsEngine {
    fn class_live_active_instance_ids(&self, class_id: &str) -> Result<BTreeSet<String>, ViewsError> {
        let mut live = BTreeSet::new();
        for inode in self.load_class_instances(class_id)? {
            if let Ok(inst) = ViewInstanceBody::from_node(&inode) {
                if matches!(
                    inst.lifecycle,
                    ViewInstanceLifecycle::Active | ViewInstanceLifecycle::Constructing
                ) && inst.detached_snapshot.is_none()
                {
                    live.insert(inst.id);
                }
            }
        }
        Ok(live)
    }

    fn apply_managed_trigger_reconcile(
        &self,
        caller: &Caller,
        tnode: &Node,
        mut meta: ManagedTriggerMeta,
        ctx: TriggerReconcileCtx<'_>,
    ) -> Result<Option<bool>, ViewsError> {
        let stored_attachments = read_managed_meta(tnode)
            .map(|m| m.attachments)
            .unwrap_or_default();
        meta.attachments.retain(|a| {
            a.expires_at_ms > ctx.now_ms
                && a.instance_id
                    .as_deref()
                    .is_none_or(|iid| ctx.live_instances.contains(iid))
        });
        let has_live = match meta.scope {
            ViewTriggerScope::Class => !ctx.live_instances.is_empty(),
            ViewTriggerScope::Instance => meta
                .instance_id
                .as_deref()
                .is_some_and(|iid| ctx.live_instances.contains(iid)),
        };
        let (should_run, reason) =
            desired_state(&meta, ctx.class_active, has_live, ctx.instance_soft_closed);
        let cur_active = tnode.body.get("status").and_then(Value::as_str) == Some("active")
            && !tnode.has_tag("status:paused");
        if cur_active == should_run
            && meta.sleep_reason == reason
            && meta.attachments == stored_attachments
        {
            return Ok(None);
        }
        meta.sleep_reason = reason;
        let status_str = if should_run { "active" } else { "paused" };
        let tenant = tnode
            .body
            .get("tenant_id")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_TENANT_ID);
        let paused_by = if should_run {
            Value::Null
        } else {
            json!(meta.instance_id.as_deref().unwrap_or(&meta.class_id))
        };
        let mut ops = vec![CommitOp::PatchNode {
            id: tnode.id.clone(),
            patch: json!({
                "enabled": should_run,
                "paused_by_view": paused_by,
                "status": status_str,
                "tags": [
                    NODE_KIND_CRON_TRIGGER,
                    format!("tenant:{tenant}"),
                    "source:schedule",
                    format!("status:{status_str}"),
                ],
                "spec": {
                    "status": status_str,
                    "source_config": { VIEWS_MANAGED_KEY: meta },
                },
            }),
            actor: caller.principal.clone(),
        }];
        let (rem, add) = status_tags_for_transition(tnode, should_run);
        if let Some(r) = rem {
            ops.push(CommitOp::RemoveTags {
                id: tnode.id.clone(),
                tags: vec![r],
                actor: caller.principal.clone(),
            });
        }
        if let Some(a) = add {
            ops.push(CommitOp::AddTags {
                id: tnode.id.clone(),
                tags: vec![a],
                actor: caller.principal.clone(),
            });
        }
        if cur_active != should_run {
            ops.push(emit_event_op(
                &caller.principal,
                EVENT_VIEW_TRIGGER_STATE,
                &tnode.id,
                json!({
                    "trigger_id": tnode.id,
                    "status": status_str,
                    "sleep_reason": reason.map(ViewTriggerSleepReason::as_str),
                }),
            ));
        }
        let pre = [Precondition::NodeVersion {
            id: tnode.id.clone(),
            expected: tnode.version,
        }];
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;
        Ok((cur_active != should_run).then_some(should_run))
    }

    pub(super) fn reconcile_class_triggers(
        &self,
        caller: &Caller,
        class_id: &str,
        now_ms: i64,
    ) -> Result<(Vec<String>, Vec<String>), ViewsError> {
        let privileged = is_privileged_caller(caller);
        let class_active = self
            .resolve_class_node(class_id)?
            .and_then(|n| ViewClassBody::from_node(&n).ok())
            .is_some_and(|c| {
                !c.tainted
                    && c.ring != ViewTrustRing::Ring3b
                    && matches!(
                        c.lifecycle,
                        ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
                    )
            });
        let live_instances = self.class_live_active_instance_ids(class_id)?;
        let mut slept = Vec::new();
        let mut woke = Vec::new();
        for tid in self.load_owned_trigger_ids(class_id)? {
            let Some(tnode) = self.store.node_get(&tid).map_err(ViewsError::Internal)? else {
                continue;
            };
            if !privileged && tnode.owner != caller.principal {
                continue;
            }
            if let Some(meta) = read_managed_meta(&tnode) {
                match self.apply_managed_trigger_reconcile(
                    caller,
                    &tnode,
                    meta,
                    TriggerReconcileCtx {
                        class_active,
                        live_instances: &live_instances,
                        instance_soft_closed: false,
                        now_ms,
                    },
                )? {
                    Some(true) => woke.push(tid),
                    Some(false) => slept.push(tid),
                    None => {}
                }
            }
        }
        Ok((slept, woke))
    }

    pub(super) fn reconcile_all_managed_triggers(
        &self,
        caller: &Caller,
        privileged: bool,
        now_ms: i64,
    ) -> Result<TriggerReconcileReport, ViewsError> {
        let edges = self
            .store
            .edge_list_kind(None, None, Some(EDGE_KIND_OWNS_TRIGGER))
            .map_err(ViewsError::Internal)?;
        let mut slept = Vec::new();
        let mut woke = Vec::new();
        let mut reaped = Vec::new();
        let mut live_cache: BTreeMap<String, (bool, BTreeSet<String>)> = BTreeMap::new();

        for edge in edges {
            let Ok(Handle::Node(tid)) = Handle::parse(&edge.dst) else {
                continue;
            };
            let Some(tnode) = self.store.node_get(&tid).map_err(ViewsError::Internal)? else {
                continue;
            };
            if !tnode.has_tag(NODE_KIND_CRON_TRIGGER) {
                continue;
            }
            if !privileged && tnode.owner != caller.principal {
                continue;
            }
            let Some(meta) = read_managed_meta(&tnode) else {
                continue;
            };

            // Reap orphaned view-managed triggers whose owning class is deleted/missing or whose
            // owning instance is closed/missing.
            let cls_opt = self
                .store
                .node_get(&meta.class_id)
                .map_err(ViewsError::Internal)?
                .filter(|n| n.has_tag(NODE_KIND_VIEW_CLASS))
                .and_then(|n| ViewClassBody::from_node(&n).ok());
            let class_gone = cls_opt
                .as_ref()
                .is_none_or(|c| c.lifecycle == ViewClassLifecycle::Deleted);
            let mut instance_gone = false;
            let mut instance_soft_closed = false;
            if let Some(ref iid) = meta.instance_id {
                match self
                    .store
                    .node_get(iid)
                    .map_err(ViewsError::Internal)?
                    .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
                    .and_then(|n| ViewInstanceBody::from_node(&n).ok())
                {
                    None => instance_gone = true,
                    Some(inst) if inst.lifecycle == ViewInstanceLifecycle::Closed => {
                        instance_gone = true;
                    }
                    Some(inst) if inst.lifecycle == ViewInstanceLifecycle::SoftClosed => {
                        instance_soft_closed = true;
                    }
                    Some(_) => {}
                }
            }
            if class_gone || instance_gone {
                let mut ops = vec![del_edge_op(
                    &caller.principal,
                    &edge.src,
                    &tid,
                    EDGE_KIND_OWNS_TRIGGER,
                )];
                let deleted = self.append_delete_or_strip_view_node_ops(caller, &tnode, &mut ops);
                if !deleted {
                    append_trigger_pause_ops(
                        &caller.principal,
                        &tnode,
                        &meta.class_id,
                        ViewTriggerSleepReason::ClassTrashed,
                        &mut ops,
                    );
                }
                let pre = [Precondition::NodeVersion {
                    id: tid.clone(),
                    expected: tnode.version,
                }];
                commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;
                if deleted {
                    reaped.push(tid);
                }
                continue;
            }

            let entry = if let Some(cached) = live_cache.get(&meta.class_id) {
                cached
            } else {
                let active = cls_opt.as_ref().is_some_and(|c| {
                    !c.tainted
                        && c.ring != ViewTrustRing::Ring3b
                        && matches!(
                            c.lifecycle,
                            ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
                        )
                });
                let live = self.class_live_active_instance_ids(&meta.class_id)?;
                live_cache.entry(meta.class_id.clone()).or_insert((active, live))
            };
            match self.apply_managed_trigger_reconcile(
                caller,
                &tnode,
                meta,
                TriggerReconcileCtx {
                    class_active: entry.0,
                    live_instances: &entry.1,
                    instance_soft_closed,
                    now_ms,
                },
            )? {
                Some(true) => woke.push(tid),
                Some(false) => slept.push(tid),
                None => {}
            }
        }

        // Also reap any dangling view-managed `cron_trigger` node whose `owns_trigger` edge was
        // dropped while its owning class/instance is already deleted/closed.
        if privileged {
            let all_trigs = self.load_all_nodes_with_tags(&[NODE_KIND_CRON_TRIGGER], &[])?;
            for tnode in all_trigs {
                if reaped.contains(&tnode.id) {
                    continue;
                }
                let Some(meta) = read_managed_meta(&tnode) else {
                    continue;
                };
                let dst_handle = Handle::Node(tnode.id.clone()).to_string();
                let incoming = self
                    .store
                    .edge_list_kind(None, Some(&dst_handle), Some(EDGE_KIND_OWNS_TRIGGER))
                    .map_err(ViewsError::Internal)?;
                if !incoming.is_empty() {
                    continue;
                }
                let owner_dead = match meta.instance_id.as_deref() {
                    Some(iid) => self
                        .store
                        .node_get(iid)
                        .map_err(ViewsError::Internal)?
                        .and_then(|n| ViewInstanceBody::from_node(&n).ok())
                        .is_none_or(|i| i.lifecycle == ViewInstanceLifecycle::Closed),
                    None => self
                        .store
                        .node_get(&meta.class_id)
                        .map_err(ViewsError::Internal)?
                        .and_then(|n| ViewClassBody::from_node(&n).ok())
                        .is_none_or(|c| c.lifecycle == ViewClassLifecycle::Deleted),
                };
                if owner_dead {
                    let mut ops = Vec::new();
                    let deleted =
                        self.append_delete_or_strip_view_node_ops(caller, &tnode, &mut ops);
                    if !deleted && !tnode.has_tag("status:paused") {
                        append_trigger_pause_ops(
                            &caller.principal,
                            &tnode,
                            &meta.class_id,
                            ViewTriggerSleepReason::ClassTrashed,
                            &mut ops,
                        );
                    }
                    if !ops.is_empty() {
                        let pre = [Precondition::NodeVersion {
                            id: tnode.id.clone(),
                            expected: tnode.version,
                        }];
                        commit_views_checked(&self.store, caller, &pre, ops)
                            .map_err(map_commit_err)?;
                    }
                    if deleted {
                        reaped.push(tnode.id);
                    }
                }
            }
        }

        Ok(TriggerReconcileReport { slept, woke, reaped })
    }

    // -----------------------------------------------------------------------
    // Public `view_trigger_*` / `views/trigger_*` methods
    // -----------------------------------------------------------------------

    pub fn trigger_list(&self, req: &ViewTriggerListReq) -> Result<ViewTriggerListResp, ViewsError> {
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_QUERY_LIMIT);
        let now_ms = now_unix_ms();
        let resolved_cid = match req.class_id.as_deref() {
            Some(cid) if !cid.trim().is_empty() => Some(
                self.resolve_class_node(cid)?
                    .map(|n| n.id)
                    .unwrap_or_else(|| cid.trim().to_string()),
            ),
            _ => None,
        };
        let inst_filter = req.instance_id.as_deref().map(str::trim).filter(|s| !s.is_empty());

        let mut owner_ids: BTreeSet<String> = BTreeSet::new();
        if let Some(iid) = inst_filter {
            owner_ids.insert(iid.to_string());
            if let Some(ref cid) = resolved_cid {
                owner_ids.insert(cid.clone());
            }
        } else if let Some(ref cid) = resolved_cid {
            owner_ids.insert(cid.clone());
            for inode in self.load_class_instances(cid)? {
                owner_ids.insert(inode.id);
            }
        }

        let edges = self
            .store
            .edge_list_kind(None, None, Some(EDGE_KIND_OWNS_TRIGGER))
            .map_err(ViewsError::Internal)?;
        let mut seen = BTreeSet::new();
        let mut items = Vec::new();
        for edge in edges {
            if (resolved_cid.is_some() || inst_filter.is_some()) && !owner_ids.contains(&edge.src) {
                continue;
            }
            let Ok(Handle::Node(tid)) = Handle::parse(&edge.dst) else {
                continue;
            };
            if !seen.insert(tid.clone()) {
                continue;
            }
            let Some(tnode) = self.store.node_get(&tid).map_err(ViewsError::Internal)? else {
                continue;
            };
            if !tnode.has_tag(NODE_KIND_CRON_TRIGGER) {
                continue;
            }
            let item = trigger_item_from_node(&tnode, &edge.src, now_ms);
            if let Some(iid) = inst_filter {
                if item.scope == ViewTriggerScope::Instance
                    && item.instance_id.as_deref() != Some(iid)
                {
                    continue;
                }
            }
            items.push(item);
        }
        items.sort_by(|a, b| a.trigger_id.cmp(&b.trigger_id));
        let truncated = items.len() > limit;
        if truncated {
            items.truncate(limit);
        }
        Ok(ViewTriggerListResp {
            triggers: items,
            truncated,
        })
    }

    pub fn trigger_save(
        &self,
        caller: &Caller,
        req: &ViewTriggerSaveReq,
    ) -> Result<ViewTriggerSaveResp, ViewsError> {
        let (_, cls) = self.load_writable_class(&req.class_id, "register owns_trigger ingestion")?;
        validate_trigger_budget(&req.budget).map_err(ViewsError::Invalid)?;
        let name = validate_trigger_name(&req.name)?;
        let tenant_id = validate_tenant_id(req.tenant_id.as_deref())?;
        let scoped_iid = self.verify_scoped_instance(caller, &cls.id, req.instance_id.as_deref())?;

        let every_secs = req.every_secs.unwrap_or(0);
        let cron = match req.cron.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(expr) => Some(validate_cron_5field(expr)?),
            None => None,
        };
        if cron.is_some() && every_secs > 0 {
            return Err(ViewsError::Invalid(
                "ambiguous_schedule: set either 'every_secs' or 'cron', not both".into(),
            ));
        }
        let effective_every_secs = if cron.is_some() {
            0
        } else if every_secs > 0 {
            every_secs
        } else {
            req.budget.min_interval_ms.div_ceil(1_000).max(1)
        };
        if effective_every_secs > 0
            && effective_every_secs.saturating_mul(1_000) < req.budget.min_interval_ms
        {
            return Err(ViewsError::Invalid(format!(
                "budget_violation: every_secs ({effective_every_secs}s) is shorter than budget.min_interval_ms ({} ms)",
                req.budget.min_interval_ms
            )));
        }
        if let Some(ref p) = req.prompt {
            if !p.trim().is_empty() && req.budget.max_tokens_per_run == 0 {
                return Err(ViewsError::Invalid(
                    "budget_violation: prompt-driven owns_trigger requires budget.max_tokens_per_run > 0 (use max_tokens_per_run = 0 for zero-token ingestion)"
                        .into(),
                ));
            }
        }
        if req.cmd.is_some() && !is_privileged_caller(caller) {
            return Err(ViewsError::Forbidden(
                "permission denied: non-human caller cannot set shell 'cmd' on view owns_trigger"
                    .into(),
            ));
        }

        let trigger_id = format!("{CRON_TRIGGER_PREFIX}{tenant_id}:{name}");
        let owner_node_id = scoped_iid.clone().unwrap_or_else(|| cls.id.clone());
        let scope = if scoped_iid.is_some() {
            ViewTriggerScope::Instance
        } else {
            ViewTriggerScope::Class
        };

        let existing = self.store.node_get(&trigger_id).map_err(ViewsError::Internal)?;
        let prev_meta = match existing.as_ref() {
            Some(en) => {
                if !en.has_tag(NODE_KIND_CRON_TRIGGER) {
                    return Err(ViewsError::Forbidden(format!(
                        "{ERR_SHARED_DATA_PROTECTED}: node '{trigger_id}' is not a cron_trigger"
                    )));
                }
                let Some(pm) = read_managed_meta(en) else {
                    return Err(ViewsError::Forbidden(format!(
                        "{ERR_SHARED_DATA_PROTECTED}: cron_trigger '{trigger_id}' is not owned by views"
                    )));
                };
                if pm.class_id != cls.id || pm.instance_id != scoped_iid {
                    return Err(ViewsError::Conflict(format!(
                        "cron_trigger '{trigger_id}' is already owned by '{}{}'",
                        pm.class_id,
                        pm.instance_id
                            .as_deref()
                            .map(|i| format!("/{i}"))
                            .unwrap_or_default()
                    )));
                }
                if !is_privileged_caller(caller) && en.owner != caller.principal {
                    return Err(ViewsError::Forbidden(format!(
                        "permission denied: caller '{}' cannot mutate trigger '{trigger_id}' owned by '{}'",
                        caller.principal, en.owner
                    )));
                }
                Some(pm)
            }
            None => None,
        };

        let now_ms = now_unix_ms();
        let live_instances = self.class_live_active_instance_ids(&cls.id)?;
        let mut attachments = prev_meta
            .as_ref()
            .map(|m| m.attachments.clone())
            .unwrap_or_default();
        attachments.retain(|a| {
            a.expires_at_ms > now_ms
                && a.instance_id
                    .as_deref()
                    .is_none_or(|iid| live_instances.contains(iid))
        });

        let keep_alive_detached = req
            .keep_alive_detached
            .or_else(|| prev_meta.as_ref().map(|m| m.keep_alive_detached))
            .unwrap_or(false);
        let manual_pause = req
            .paused
            .or_else(|| prev_meta.as_ref().map(|m| m.manual_pause))
            .unwrap_or(false);
        let instance_soft_closed = match scoped_iid.as_deref() {
            Some(iid) => self
                .store
                .node_get(iid)
                .map_err(ViewsError::Internal)?
                .and_then(|n| ViewInstanceBody::from_node(&n).ok())
                .is_some_and(|i| i.lifecycle == ViewInstanceLifecycle::SoftClosed),
            None => false,
        };
        let has_live = match scope {
            ViewTriggerScope::Class => !live_instances.is_empty(),
            ViewTriggerScope::Instance => scoped_iid
                .as_deref()
                .is_some_and(|iid| live_instances.contains(iid)),
        };
        let mut meta = ManagedTriggerMeta {
            class_id: cls.id.clone(),
            instance_id: scoped_iid.clone(),
            scope,
            budget: req.budget.clone(),
            keep_alive_detached,
            manual_pause,
            sleep_reason: None,
            attachments,
            source_uri: req
                .source_uri
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| prev_meta.as_ref().and_then(|m| m.source_uri.clone())),
            etag: req
                .etag
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| prev_meta.as_ref().and_then(|m| m.etag.clone())),
            as_of_ms: req
                .as_of_ms
                .or_else(|| prev_meta.as_ref().and_then(|m| m.as_of_ms)),
        };
        let (should_run, sleep_reason) =
            desired_state(&meta, true, has_live, instance_soft_closed);
        meta.sleep_reason = sleep_reason;

        let status_str = if should_run { "active" } else { "paused" };
        let cron_tags = json!([
            NODE_KIND_CRON_TRIGGER,
            format!("tenant:{tenant_id}"),
            "source:schedule",
            format!("status:{status_str}"),
        ]);
        let mut spec_map = serde_json::Map::new();
        spec_map.insert("name".into(), json!(name));
        spec_map.insert("tenant_id".into(), json!(tenant_id));
        spec_map.insert("source_kind".into(), json!("schedule"));
        spec_map.insert("status".into(), json!(status_str));
        spec_map.insert("every_secs".into(), json!(effective_every_secs));
        spec_map.insert("cron".into(), json!(cron));
        spec_map.insert(
            "prompt".into(),
            json!(req.prompt.as_deref().map(str::trim).filter(|s| !s.is_empty())),
        );
        spec_map.insert(
            "cmd".into(),
            json!(req.cmd.as_deref().map(str::trim).filter(|s| !s.is_empty())),
        );
        spec_map.insert("presence_aware".into(), json!(!keep_alive_detached));
        spec_map.insert(
            "source_config".into(),
            json!({ VIEWS_MANAGED_KEY: meta }),
        );

        let body = json!({
            "title": format!("{tenant_id}:{name}"),
            "tenant_id": tenant_id,
            "name": name,
            "source_kind": "schedule",
            "status": status_str,
            "enabled": should_run,
            "paused_by_view": if should_run { Value::Null } else { json!(owner_node_id) },
            "tags": cron_tags,
            "spec": Value::Object(spec_map),
        });

        let created = existing.is_none();
        let node_owner = existing
            .as_ref()
            .map(|n| n.owner.clone())
            .unwrap_or_else(|| caller.principal.clone());
        let pre = [Precondition::NodeVersion {
            id: trigger_id.clone(),
            expected: req
                .expected_version
                .or_else(|| existing.as_ref().map(|n| n.version))
                .unwrap_or(0),
        }];
        let mut ops = vec![CommitOp::PutNode {
            id: Some(trigger_id.clone()),
            tags: trigger_tags(&tenant_id, &cls.id, scoped_iid.as_deref(), should_run),
            owner: node_owner,
            body,
        }];
        if created {
            ops.push(put_edge_op(
                &caller.principal,
                &owner_node_id,
                &trigger_id,
                EDGE_KIND_OWNS_TRIGGER,
            ));
        }
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_TRIGGER_SAVED,
            &trigger_id,
            json!({
                "trigger_id": trigger_id,
                "owner_node_id": owner_node_id,
                "class_id": cls.id,
                "instance_id": scoped_iid,
                "status": status_str,
                "sleep_reason": sleep_reason.map(ViewTriggerSleepReason::as_str),
                "created": created,
            }),
        ));
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;

        let saved = self
            .store
            .node_get(&trigger_id)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::Internal(format!("saved trigger '{trigger_id}' missing")))?;
        Ok(ViewTriggerSaveResp {
            item: trigger_item_from_node(&saved, &owner_node_id, now_ms),
            created,
        })
    }

    /// Updates open/subscribed attachment presence for a `ViewInstance`, waking sleeping
    /// instance- and class-scoped `owns_trigger` cron jobs on open and auto-sleeping them
    /// immediately once the last subscriber detaches (unless `keep_alive_detached == true`).
    pub fn trigger_presence(
        &self,
        caller: &Caller,
        req: &ViewTriggerPresenceReq,
    ) -> Result<ViewTriggerPresenceResp, ViewsError> {
        let privileged = is_privileged_caller(caller);
        if req.now_ms.is_some() && !privileged {
            return Err(ViewsError::Forbidden(
                "permission denied: overriding now_ms in view_trigger_presence requires a human/store caller"
                    .into(),
            ));
        }
        let client_id = req.client_id.trim();
        if !is_valid_ident(client_id) {
            return Err(ViewsError::Invalid(format!(
                "invalid_identifier: client_id '{}' is invalid",
                req.client_id
            )));
        }
        let lease_ttl = req.lease_ttl_ms.unwrap_or(DEFAULT_TRIGGER_LEASE_TTL_MS);
        if !(MIN_TRIGGER_LEASE_TTL_MS..=MAX_TRIGGER_LEASE_TTL_MS).contains(&lease_ttl) {
            return Err(ViewsError::Invalid(format!(
                "out_of_range: lease_ttl_ms ({lease_ttl}) must be in {MIN_TRIGGER_LEASE_TTL_MS}..={MAX_TRIGGER_LEASE_TTL_MS}"
            )));
        }
        let inode = self
            .store
            .node_get(&req.instance_id)
            .map_err(ViewsError::Internal)?
            .filter(|n| n.has_tag(NODE_KIND_VIEW_INSTANCE))
            .ok_or_else(|| {
                ViewsError::NotFound(format!("view_instance '{}' not found", req.instance_id))
            })?;
        let inst = ViewInstanceBody::from_node(&inode).map_err(ViewsError::Internal)?;
        ensure_instance_caller_access(caller, &inode, &inst)?;

        let cls_opt = self
            .resolve_class_node(&inst.class_id)?
            .and_then(|n| ViewClassBody::from_node(&n).ok());
        if let Some(ref cls) = cls_opt {
            if (cls.tainted || cls.ring == ViewTrustRing::Ring3b) && req.subscribed {
                return Err(ViewsError::Forbidden(format!(
                    "{ERR_TAINT_BLOCKED}: tainted / Ring 3b view_class '{}' cannot activate owns_trigger",
                    cls.id
                )));
            }
        }
        let class_active = cls_opt.as_ref().is_some_and(|c| {
            !c.tainted
                && c.ring != ViewTrustRing::Ring3b
                && matches!(
                    c.lifecycle,
                    ViewClassLifecycle::Active | ViewClassLifecycle::Deprecated
                )
        });
        let inst_openable = matches!(
            inst.lifecycle,
            ViewInstanceLifecycle::Active | ViewInstanceLifecycle::Constructing
        ) && inst.detached_snapshot.is_none();
        let inst_soft_closed = inst.lifecycle == ViewInstanceLifecycle::SoftClosed;

        let now_ms = req.now_ms.unwrap_or_else(now_unix_ms);
        let live_instances = self.class_live_active_instance_ids(&inst.class_id)?;
        let mut candidates: Vec<(String, String)> = Vec::new();
        for tid in self.load_owned_trigger_ids(&inst.id)? {
            candidates.push((inst.id.clone(), tid));
        }
        for tid in self.load_owned_trigger_ids(&inst.class_id)? {
            if !candidates.iter().any(|(_, x)| x == &tid) {
                candidates.push((inst.class_id.clone(), tid));
            }
        }

        const MAX_PRESENCE_CAS_RETRIES: usize = 8;
        let _write_guard = lock_or_recover(&self.record_write_lock);
        let mut woke = Vec::new();
        let mut slept = Vec::new();
        let mut items = Vec::new();
        for (owner_id, tid) in candidates {
            for attempt in 0..MAX_PRESENCE_CAS_RETRIES {
                let Some(tnode) = self.store.node_get(&tid).map_err(ViewsError::Internal)? else {
                    break;
                };
                let Some(mut meta) = read_managed_meta(&tnode) else {
                    break;
                };
                if !privileged && tnode.owner != caller.principal {
                    break;
                }
                meta.attachments.retain(|a| {
                    a.expires_at_ms > now_ms
                        && !(a.client_id == client_id
                            && a.principal == caller.principal
                            && a.instance_id.as_deref() == Some(inst.id.as_str()))
                });
                if req.subscribed && inst_openable && class_active {
                    if meta.attachments.len() >= MAX_ATTACHMENTS_PER_TRIGGER {
                        meta.attachments.remove(0);
                    }
                    meta.attachments.push(ViewTriggerAttachment {
                        client_id: client_id.to_string(),
                        principal: caller.principal.clone(),
                        instance_id: Some(inst.id.clone()),
                        expires_at_ms: now_ms.saturating_add(lease_ttl),
                    });
                }
                let sc = meta.scope == ViewTriggerScope::Instance && inst_soft_closed;
                match self.apply_managed_trigger_reconcile(
                    caller,
                    &tnode,
                    meta,
                    TriggerReconcileCtx {
                        class_active,
                        live_instances: &live_instances,
                        instance_soft_closed: sc,
                        now_ms,
                    },
                ) {
                    Ok(Some(true)) => {
                        woke.push(tid.clone());
                        break;
                    }
                    Ok(Some(false)) => {
                        slept.push(tid.clone());
                        break;
                    }
                    Ok(None) => break,
                    Err(ViewsError::Conflict(_)) if attempt + 1 < MAX_PRESENCE_CAS_RETRIES => {
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            if let Some(fresh) = self.store.node_get(&tid).map_err(ViewsError::Internal)? {
                items.push(trigger_item_from_node(&fresh, &owner_id, now_ms));
            }
        }

        Ok(ViewTriggerPresenceResp {
            instance_id: inst.id,
            class_id: inst.class_id,
            woke_trigger_ids: woke,
            slept_trigger_ids: slept,
            triggers: items,
        })
    }

    pub fn trigger_delete(
        &self,
        caller: &Caller,
        req: &ViewTriggerDeleteReq,
    ) -> Result<ViewTriggerDeleteResp, ViewsError> {
        let tid = req.trigger_id.trim();
        let node = self
            .store
            .node_get(tid)
            .map_err(ViewsError::Internal)?
            .ok_or_else(|| ViewsError::NotFound(format!("cron_trigger '{tid}' not found")))?;
        if !node.has_tag(NODE_KIND_CRON_TRIGGER) {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_SHARED_DATA_PROTECTED}: node '{tid}' is not a cron_trigger"
            )));
        }
        let dst_handle = Handle::Node(tid.to_string()).to_string();
        let edges = self
            .store
            .edge_list_kind(None, Some(&dst_handle), Some(EDGE_KIND_OWNS_TRIGGER))
            .map_err(ViewsError::Internal)?;
        let meta = read_managed_meta(&node);
        if edges.is_empty() && meta.is_none() {
            return Err(ViewsError::Forbidden(format!(
                "{ERR_SHARED_DATA_PROTECTED}: cron_trigger '{tid}' is not linked via owns_trigger"
            )));
        }
        if let Some(ref m) = meta {
            if let Some(ref raw_cid) = req.class_id {
                let want = self
                    .resolve_class_node(raw_cid)?
                    .map(|n| n.id)
                    .unwrap_or_else(|| raw_cid.trim().to_string());
                if m.class_id != want {
                    return Err(ViewsError::Invalid(format!(
                        "cron_trigger '{tid}' belongs to class '{}', not '{want}'",
                        m.class_id
                    )));
                }
            }
            if let Some(ref raw_iid) = req.instance_id {
                if m.instance_id.as_deref() != Some(raw_iid.trim()) {
                    return Err(ViewsError::Invalid(format!(
                        "cron_trigger '{tid}' is not scoped to instance '{}'",
                        raw_iid.trim()
                    )));
                }
            }
            self.verify_existing_instance_access(caller, m.instance_id.as_deref())?;
            if let Some(cnode) = self.resolve_class_node(&m.class_id)? {
                let cls = ViewClassBody::from_node(&cnode).map_err(ViewsError::Internal)?;
                if cls.tainted || cls.ring == ViewTrustRing::Ring3b {
                    return Err(ViewsError::Forbidden(format!(
                        "{ERR_TAINT_BLOCKED}: tainted / Ring 3b view_class '{}' cannot mutate triggers",
                        cls.id
                    )));
                }
            }
        }
        if !is_privileged_caller(caller) && node.owner != caller.principal {
            return Err(ViewsError::Forbidden(format!(
                "permission denied: caller '{}' cannot delete trigger '{tid}' owned by '{}'",
                caller.principal, node.owner
            )));
        }

        let pre = [Precondition::NodeVersion {
            id: node.id.clone(),
            expected: req.expected_version.unwrap_or(node.version),
        }];
        let mut ops: Vec<CommitOp> = edges
            .iter()
            .map(|e| del_edge_op(&caller.principal, &e.src, &node.id, EDGE_KIND_OWNS_TRIGGER))
            .collect();
        ops.push(CommitOp::DeleteNode {
            id: node.id.clone(),
            actor: caller.principal.clone(),
        });
        ops.push(emit_event_op(
            &caller.principal,
            EVENT_VIEW_TRIGGER_DELETED,
            &node.id,
            json!({ "trigger_id": node.id }),
        ));
        commit_views_checked(&self.store, caller, &pre, ops).map_err(map_commit_err)?;
        Ok(ViewTriggerDeleteResp {
            trigger_id: node.id,
            deleted: true,
        })
    }
}

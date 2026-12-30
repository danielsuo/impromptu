//! Health-binding `>= 2` consecutive clean-run auto-resolution (`specs/flywheel.md` §2.4, OD-5).

use super::*;

const HEALTH_SNAPSHOT_TAG_FOR_RECONCILE: &str = "flywheel_health_snapshot";

fn is_non_executed_health_status(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "pending" | "error" | "skipped" | "timeout" | "not_run"
    )
}

fn is_ratchet_health_binding(binding: &FlywheelBinding) -> bool {
    binding
        .metadata
        .get("gate_id")
        .and_then(Value::as_str)
        .is_some_and(|g| g.trim().eq_ignore_ascii_case("RATCHET"))
        || binding.source_item_id.contains(":ratchet:")
        || binding.dedup_key.ends_with(":ratchet")
}

fn extract_binding_fingerprints(meta: &Value) -> Vec<&str> {
    let mut fps = Vec::new();
    if let Some(arr) = meta.get("fingerprints").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !fps.contains(&s) {
                    fps.push(s);
                }
            }
        }
    }
    if let Some(single) = meta
        .get("fingerprint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !fps.contains(&single) {
            fps.push(single);
        }
    }
    fps
}

fn health_binding_sighted_in_snapshot(binding: &FlywheelBinding, snap: &Value) -> bool {
    if is_ratchet_health_binding(binding) {
        let ratchet_ok = snap
            .get("ratchet_ok")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let has_failures = snap
            .get("ratchet_failures")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let linked = snap
            .get("ratchet_binding_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id == binding.binding_id);
        return !ratchet_ok || has_failures || linked;
    }
    let Some(open) = snap.get("open_violations").and_then(Value::as_array) else {
        return false;
    };
    let fps = extract_binding_fingerprints(&binding.metadata);
    let rule = binding
        .metadata
        .get("rule_id")
        .or_else(|| binding.metadata.get("gate_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let want_sev = binding
        .metadata
        .get("severity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let suite_id = binding
        .source_name
        .strip_prefix("health:")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let is_rule_group = binding
        .metadata
        .get("health_group_kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.eq_ignore_ascii_case("rule"))
        || suite_id
            .and_then(|sid| parse_health_group_occurrence(sid, &binding.source_item_id))
            .is_some_and(|(gk, _)| gk.starts_with("rule:"));
    let enforce_error_sev =
        is_rule_group && want_sev.is_some_and(|ws| ws.eq_ignore_ascii_case("error"));
    open.iter().any(|v| {
        let sev_match = want_sev.is_none_or(|ws| {
            v.get("severity")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none_or(|vs| vs.eq_ignore_ascii_case(ws))
        });
        if enforce_error_sev && !sev_match {
            return false;
        }
        if v.get("binding_id")
            .and_then(Value::as_str)
            .is_some_and(|bid| bid == binding.binding_id)
        {
            return true;
        }
        if v.get("fingerprint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|vfp| fps.contains(&vfp))
        {
            return true;
        }
        if fps.is_empty() || is_rule_group {
            if let Some(rid) = rule {
                let vg = v.get("gate_id").and_then(Value::as_str).map(str::trim).unwrap_or("");
                let gate_match = vg == rid || (vg.is_empty() && suite_id == Some(rid));
                if gate_match && sev_match {
                    return true;
                }
            }
        }
        false
    })
}

fn history_point_clean_for_binding(binding: &FlywheelBinding, pt: &Value) -> Option<bool> {
    let status = pt.get("status").and_then(Value::as_str).unwrap_or("");
    if is_non_executed_health_status(status) {
        return None;
    }
    if is_ratchet_health_binding(binding) {
        return Some(pt.get("ratchet_ok").and_then(Value::as_bool).unwrap_or(true));
    }
    let status_lc = status.trim().to_ascii_lowercase();
    if status_lc == "pass" || pt.get("violation_count").and_then(Value::as_u64) == Some(0) {
        return Some(true);
    }
    let binding_is_error = binding
        .metadata
        .get("severity")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().eq_ignore_ascii_case("error"));
    Some(
        binding_is_error
            && pt
                .get("severity_counts")
                .and_then(|c| c.get("error"))
                .and_then(Value::as_u64)
                == Some(0),
    )
}

fn count_tail_clean_runs_in_history(
    binding: &FlywheelBinding,
    snap: &Value,
    last_seen_ms: i64,
) -> usize {
    let Some(history) = snap.get("history").and_then(Value::as_array) else {
        return 0;
    };
    let mut clean = 0usize;
    for pt in history.iter().rev() {
        let ts = pt.get("ts_ms").and_then(Value::as_i64).unwrap_or(0);
        if ts <= last_seen_ms {
            break;
        }
        match history_point_clean_for_binding(binding, pt) {
            None => continue,
            Some(true) => clean += 1,
            Some(false) => break,
        }
    }
    clean
}

fn has_dirty_history_between(
    binding: &FlywheelBinding,
    snap: &Value,
    after_ms: i64,
    before_ms: i64,
) -> bool {
    let Some(history) = snap.get("history").and_then(Value::as_array) else {
        return false;
    };
    history.iter().any(|pt| {
        let ts = pt.get("ts_ms").and_then(Value::as_i64).unwrap_or(0);
        ts > after_ms
            && ts < before_ms
            && history_point_clean_for_binding(binding, pt) == Some(false)
    })
}

fn snapshot_revision_label(store: &dyn StoreBackend, snap: &Value) -> Option<String> {
    snap.get("last_promoted_rev")
        .or_else(|| snap.get("last_run_rev"))
        .and_then(Value::as_u64)
        .filter(|&r| r > 0)
        .map(|r| r.to_string())
        .or_else(|| {
            snap.get("last_revision")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            store
                .node_get("state:flywheel.promote_train.state")
                .ok()
                .flatten()
                .filter(|n| !n.deleted)
                .and_then(|n| n.body.get("last_promoted_rev").and_then(Value::as_u64))
                .filter(|&r| r > 0)
                .map(|r| r.to_string())
        })
}

fn has_human_triage_decision(binding: &FlywheelBinding) -> bool {
    binding.triage_audit.iter().any(|entry| {
        is_human_principal(&entry.actor) && matches!(entry.action.as_str(), "accept" | "reject")
    })
}

fn is_undispatched_policy_auto_health_binding(binding: &FlywheelBinding) -> bool {
    is_policy_auto_self_binding(binding)
        && binding
            .source_name
            .trim()
            .strip_prefix("health:")
            .is_some_and(|sid| !sid.trim().is_empty())
        && binding
            .execution_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
        && !has_human_triage_decision(binding)
}

fn is_eligible_for_clean_run_auto_resolve(binding: &FlywheelBinding, now_ms: i64) -> bool {
    match &binding.triage_state {
        TriageState::Accepted { .. } => is_undispatched_policy_auto_health_binding(binding),
        TriageState::Rejected { .. } => false,
        TriageState::Deferred {
            until_ms: Some(until),
            ..
        } => now_ms >= *until,
        TriageState::Deferred { until_ms: None, .. } => false,
        TriageState::Pending { .. } => !has_human_triage_decision(binding),
    }
}

fn ensure_metadata_obj(meta: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !meta.is_object() {
        *meta = Value::Object(serde_json::Map::new());
    }
    meta.as_object_mut().expect("ensured object above")
}

/// Auto-resolves superseded untriaged `Pending`, expired `Deferred`, and undispatched `policy:auto`
/// `Accepted` `health:<suite>` bindings once their fingerprints are absent across `>= 2`
/// consecutive clean executed runs of `<suite>` (`specs/flywheel.md` §2.4, §7.3, `OD-5`).
///
/// Closes matched bindings with `execution_phase = Cancelled`, records an audit receipt
/// `auto_resolved_clean_runs(count=<n>, rev=<rev>)`, and emits [`EVENT_TRACE_FLYWHEEL_TRIAGE`].
/// Reopens previously auto-resolved bindings to `Pending` + `AwaitingTriage` if a fingerprint
/// later recurs without an open sibling. Human `Accepted` bindings, dispatched `policy:auto`
/// bindings, explicit `Rejected` dismissals, and future/open-ended `Deferred` snoozes are never
/// closed.
fn load_health_snapshots_by_suite(
    store: &dyn StoreBackend,
    suite_filter: Option<&str>,
) -> Result<BTreeMap<String, Value>, String> {
    let filter_sid = suite_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.strip_prefix("health:").unwrap_or(s));
    let mut snaps_by_suite = BTreeMap::new();
    for sn in query_all_nodes_by_tag(store, HEALTH_SNAPSHOT_TAG_FOR_RECONCILE)? {
        if sn.deleted {
            continue;
        }
        let Some(sid) = sn
            .body
            .get("suite_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if filter_sid.is_some_and(|want| want != sid) {
            continue;
        }
        snaps_by_suite.insert(sid.to_string(), sn.body);
    }
    Ok(snaps_by_suite)
}

/// Reconciles open `health:<suite>` bindings against persisted `flywheel_health_snapshot` runs
/// (`specs/flywheel.md` §2.4 & OD-5): closes eligible `Pending`, expired `Deferred`, and
/// undispatched `policy:auto` `Accepted` bindings after `>= 2` consecutive clean executed runs
/// (`execution_phase = Cancelled`), records `auto_resolved_clean_runs(count=<n>, rev=<rev>)`, and
/// emits [`EVENT_TRACE_FLYWHEEL_TRIAGE`].
pub fn reconcile_clean_health_bindings(
    store: &dyn StoreBackend,
    caller: &Caller,
    suite_filter: Option<&str>,
    now_ms: i64,
) -> Result<Vec<HealthBindingAutoResolution>, String> {
    if !is_human_principal(&caller.principal) && !caller.principal.eq_ignore_ascii_case("store") {
        return Ok(Vec::new());
    }
    let snaps_by_suite = load_health_snapshots_by_suite(store, suite_filter)?;
    if snaps_by_suite.is_empty() {
        return Ok(Vec::new());
    }

    let mut outcome = ReconcileOutcome::default();
    reconcile_clean_health_bindings_for_map(
        store,
        caller,
        &snaps_by_suite,
        None,
        now_ms,
        &mut outcome,
    )?;
    Ok(outcome.resolved)
}

const RATCHET_GROUP_KEY: &str = "ratchet:__metric_ratchet__";
const RATCHET_OPEN_KEY: &str = "ratchet_open:__metric_ratchet__";

#[derive(Default)]
struct SuiteReconcileDelta {
    resolved_total: usize,
    upgraded_same_run: usize,
    held_open: usize,
    collapsed_emitted: usize,
}

#[derive(Default)]
struct ReconcileOutcome {
    resolved: Vec<HealthBindingAutoResolution>,
    per_suite: BTreeMap<String, SuiteReconcileDelta>,
}

impl ReconcileOutcome {
    fn apply_totals(&self, emitted: Option<&mut usize>, resolved: &mut usize) {
        let (mut add_res, mut sub_res, mut sub_emit) = (0usize, 0usize, 0usize);
        for d in self.per_suite.values() {
            add_res = add_res.saturating_add(d.resolved_total.saturating_sub(d.upgraded_same_run));
            sub_res = sub_res.saturating_add(d.held_open);
            sub_emit = sub_emit.saturating_add(d.collapsed_emitted);
        }
        if let Some(em) = emitted {
            *em = em.saturating_sub(sub_emit);
        }
        *resolved = resolved.saturating_add(add_res).saturating_sub(sub_res);
    }
}

fn run_post_health_reconcile(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &FlywheelConfig,
    suite_filter: Option<&str>,
    now_ms: i64,
) -> Result<ReconcileOutcome, String> {
    let mut outcome = ReconcileOutcome::default();
    if !is_human_principal(&caller.principal) && !caller.principal.eq_ignore_ascii_case("store") {
        return Ok(outcome);
    }
    let snaps_by_suite = load_health_snapshots_by_suite(store, suite_filter)?;
    if snaps_by_suite.is_empty() {
        return Ok(outcome);
    }
    let active_triage_suites: std::collections::BTreeSet<&str> = if cfg.health.enabled {
        cfg.health
            .suites
            .iter()
            .filter(|s| s.enabled && s.gate == crate::config::HealthGateMode::Triage)
            .map(|s| s.id.as_str())
            .collect()
    } else {
        std::collections::BTreeSet::new()
    };
    reconcile_clean_health_bindings_for_map(
        store,
        caller,
        &snaps_by_suite,
        Some(&active_triage_suites),
        now_ms,
        &mut outcome,
    )?;
    Ok(outcome)
}

/// Applies clean-run `>= 2` hysteresis immediately after [`crate::health::run_health_suites`]
/// executes at `now_ms`, holding first-clean-run (and future-snoozed) `health:<suite>` bindings
/// open on active `gate = "triage"` suites, preserving active snoozes/held-open cards across
/// `fail -> clean -> fail` flaps, and stamping canonical `Cancelled` + audit receipts +
/// [`EVENT_TRACE_FLYWHEEL_TRIAGE`] once `>= 2` consecutive clean executed runs complete.
pub fn reconcile_after_health_run(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &FlywheelConfig,
    suite_filter: Option<&str>,
    now_ms: i64,
    triage_resolved: &mut usize,
) -> Result<Vec<HealthBindingAutoResolution>, String> {
    let outcome = run_post_health_reconcile(store, caller, cfg, suite_filter, now_ms)?;
    outcome.apply_totals(None, triage_resolved);
    Ok(outcome.resolved)
}

/// Same as [`reconcile_after_health_run`], keeping both top-level and per-suite
/// [`crate::health::HealthRunReport`] `{triage_emitted, triage_resolved}` counts in 1:1 parity.
pub fn reconcile_health_run_report(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &FlywheelConfig,
    suite_filter: Option<&str>,
    now_ms: i64,
    report: &mut crate::health::HealthRunReport,
) -> Result<Vec<HealthBindingAutoResolution>, String> {
    let outcome = run_post_health_reconcile(store, caller, cfg, suite_filter, now_ms)?;
    for res in &mut report.results {
        if let Some(d) = outcome.per_suite.get(&res.suite_id) {
            res.triage_emitted = res.triage_emitted.saturating_sub(d.collapsed_emitted);
            let net_new = d.resolved_total.saturating_sub(d.upgraded_same_run);
            res.triage_resolved = res
                .triage_resolved
                .saturating_add(net_new)
                .saturating_sub(d.held_open);
        }
    }
    outcome.apply_totals(Some(&mut report.triage_emitted), &mut report.triage_resolved);
    Ok(outcome.resolved)
}

fn parse_health_group_occurrence(suite_id: &str, source_item_id: &str) -> Option<(String, u64)> {
    let rest = source_item_id.trim().strip_prefix(suite_id)?.strip_prefix(':')?;
    let (group, occ_str) = rest.rsplit_once(":occ-")?;
    let occ = occ_str.parse::<u64>().ok().filter(|&n| n >= 1)?;
    if group == "ratchet" {
        Some((RATCHET_GROUP_KEY.to_string(), occ))
    } else if group.starts_with("rule:") && group.len() > "rule:".len() {
        Some((group.to_string(), occ))
    } else {
        None
    }
}

fn is_fresh_same_tick_health_duplicate(binding: &FlywheelBinding, now_ms: i64) -> bool {
    binding.created_at_ms == now_ms
        && binding.updated_at_ms == now_ms
        && binding.execution_phase == ExecutionPhase::AwaitingTriage
        && binding.execution_id.is_none()
        && binding.triage_audit.is_empty()
        && matches!(
            binding.triage_state,
            TriageState::Pending {
                re_triage_reason: None,
                prior_revision: None,
            }
        )
}

/// Commits a binding CAS update, returning `Ok(false)` on [`CommitError::PreconditionFailed`] so a
/// racing human triage action on one card never aborts reconciliation of sibling bindings.
fn commit_binding_cas_if_current(
    store: &dyn StoreBackend,
    caller: &Caller,
    binding: &FlywheelBinding,
    expected_version: u64,
    trace_event: Option<(&str, Value)>,
    delete_dup: Option<(&str, u64)>,
) -> Result<bool, String> {
    let body = serde_json::to_value(binding)
        .map_err(|e| format!("serialize flywheel_binding '{}': {e}", binding.binding_id))?;
    let mut ops = vec![CommitOp::PutNode {
        id: Some(binding.binding_id.clone()),
        tags: binding.node_tags(),
        owner: caller.principal.clone(),
        body,
    }];
    let mut pre = vec![Precondition::NodeVersion {
        id: binding.binding_id.clone(),
        expected: expected_version,
    }];
    if let Some((dup_id, dup_ver)) = delete_dup {
        ops.push(CommitOp::DeleteNode {
            id: dup_id.to_string(),
            actor: caller.principal.clone(),
        });
        pre.push(Precondition::NodeVersion {
            id: dup_id.to_string(),
            expected: dup_ver,
        });
    }
    if let Some((kind, payload)) = trace_event {
        ops.push(CommitOp::EmitEvent {
            kind: kind.to_string(),
            actor: caller.principal.clone(),
            target: binding.binding_id.clone(),
            payload,
        });
    }
    match store.commit_as(caller, &pre, &ops) {
        Ok(_) => Ok(true),
        Err(CommitError::PreconditionFailed(_)) => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

struct SnapshotBindingRepoint {
    is_ratchet: bool,
    dup_binding_id: String,
    keep_binding_id: String,
    keep_occurrence: u64,
}

fn repoint_health_snapshot_bindings(
    store: &dyn StoreBackend,
    caller: &Caller,
    suite_id: &str,
    repoints: &[SnapshotBindingRepoint],
) -> Result<(), String> {
    let snap_id = format!("{HEALTH_SNAPSHOT_TAG_FOR_RECONCILE}:{suite_id}");
    for attempt in 0..2 {
        let Some(sn) = store.node_get(&snap_id).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        if sn.deleted {
            return Ok(());
        }
        let mut body = sn.body.clone();
        let mut dirty = false;
        for rp in repoints {
            if rp.is_ratchet {
                let matches_dup = body.get("ratchet_binding_id").and_then(Value::as_str)
                    == Some(rp.dup_binding_id.as_str());
                if matches_dup {
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert(
                            "ratchet_binding_id".into(),
                            Value::String(rp.keep_binding_id.clone()),
                        );
                        if let Some(rf) = obj
                            .get_mut("resolved_fingerprints")
                            .and_then(Value::as_object_mut)
                        {
                            rf.insert(RATCHET_OPEN_KEY.into(), json!(rp.keep_occurrence));
                        }
                        dirty = true;
                    }
                }
            } else if let Some(arr) = body
                .get_mut("open_violations")
                .and_then(Value::as_array_mut)
            {
                for v in arr {
                    let matches_dup = v.get("binding_id").and_then(Value::as_str)
                        == Some(rp.dup_binding_id.as_str());
                    if matches_dup {
                        if let Some(vo) = v.as_object_mut() {
                            vo.insert(
                                "binding_id".into(),
                                Value::String(rp.keep_binding_id.clone()),
                            );
                            vo.insert("occurrence".into(), json!(rp.keep_occurrence));
                            dirty = true;
                        }
                    }
                }
            }
        }
        if !dirty {
            return Ok(());
        }
        let pre = [Precondition::NodeVersion {
            id: sn.id.clone(),
            expected: sn.version,
        }];
        let ops = [CommitOp::PutNode {
            id: Some(sn.id),
            tags: sn.tags,
            owner: crate::channel::preserved_update_owner(&sn.owner, &caller.principal),
            body,
        }];
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => return Ok(()),
            Err(CommitError::PreconditionFailed(_)) if attempt == 0 => continue,
            Err(CommitError::PreconditionFailed(_)) => return Ok(()),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn is_triage_eligible_health_binding(binding: &FlywheelBinding) -> bool {
    if is_ratchet_health_binding(binding) {
        return true;
    }
    binding
        .metadata
        .get("severity")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().eq_ignore_ascii_case("error"))
}

fn health_binding_rule_id(binding: &FlywheelBinding) -> Option<&str> {
    binding
        .metadata
        .get("rule_id")
        .or_else(|| binding.metadata.get("gate_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn health_binding_group_and_occurrence(
    suite_id: &str,
    binding: &FlywheelBinding,
) -> (Option<String>, Option<u64>) {
    if let Some((group_key, occ)) = parse_health_group_occurrence(suite_id, &binding.source_item_id)
    {
        return (Some(group_key), Some(occ));
    }
    let meta_occ = binding
        .metadata
        .get("occurrence")
        .and_then(Value::as_u64)
        .filter(|&n| n >= 1);
    if is_ratchet_health_binding(binding) {
        return (Some(RATCHET_GROUP_KEY.to_string()), meta_occ);
    }
    if let Some(rule_id) = health_binding_rule_id(binding) {
        let is_finding = binding.source_item_id.contains(":finding:")
            || binding.dedup_key.contains(":finding:");
        if !is_finding {
            return (Some(format!("rule:{rule_id}")), meta_occ);
        }
    }
    let dedup = binding.dedup_key.trim();
    if !dedup.is_empty() {
        (Some(format!("dedup:{dedup}")), meta_occ)
    } else {
        (None, meta_occ)
    }
}

fn is_sibling_health_binding(
    target: &FlywheelBinding,
    target_group: Option<&str>,
    target_ratchet: bool,
    target_rule: Option<&str>,
    target_fps: &[&str],
    suite_id: &str,
    other: &FlywheelBinding,
) -> bool {
    if other.binding_id == target.binding_id {
        return false;
    }
    if other.source_name.strip_prefix("health:").map(str::trim) != Some(suite_id) {
        return false;
    }
    if target_ratchet && is_ratchet_health_binding(other) {
        return true;
    }
    let (other_group, _) = health_binding_group_and_occurrence(suite_id, other);
    if target_group.is_some() && target_group == other_group.as_deref() {
        return true;
    }
    // Manual `:finding:` bindings are scoped to their explicit finding set (or overlapping
    // fingerprints), not to every unrelated finding that shares a rule/gate ID.
    let target_is_finding = target.source_item_id.contains(":finding:")
        || target.dedup_key.contains(":finding:");
    let other_is_finding =
        other.source_item_id.contains(":finding:") || other.dedup_key.contains(":finding:");
    if !target_is_finding && !other_is_finding {
        let other_rule = health_binding_rule_id(other);
        if target_rule.is_some() && target_rule == other_rule {
            return true;
        }
    }
    let other_fps = extract_binding_fingerprints(&other.metadata);
    !target_fps.is_empty() && target_fps.iter().any(|fp| other_fps.contains(fp))
}

fn sibling_supersedes_for_auto_reopen(
    target: &FlywheelBinding,
    target_occ: Option<u64>,
    other: &FlywheelBinding,
    other_occ: Option<u64>,
) -> bool {
    match (target_occ, other_occ) {
        (Some(t), Some(o)) if o != t => o > t,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        _ => (other.created_at_ms, other.binding_id.as_str())
            > (target.created_at_ms, target.binding_id.as_str()),
    }
}

fn health_binding_sighted_for_auto_reopen(binding: &FlywheelBinding, snap: &Value) -> bool {
    if is_ratchet_health_binding(binding) {
        let linked_bid = snap
            .get("ratchet_binding_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if linked_bid.is_some_and(|id| id != binding.binding_id) {
            return false;
        }
        let ratchet_ok = snap
            .get("ratchet_ok")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let has_failures = snap
            .get("ratchet_failures")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        return !ratchet_ok || has_failures || linked_bid == Some(binding.binding_id.as_str());
    }
    let Some(open) = snap.get("open_violations").and_then(Value::as_array) else {
        return false;
    };
    let fps = extract_binding_fingerprints(&binding.metadata);
    let rule = health_binding_rule_id(binding);
    let want_sev = binding
        .metadata
        .get("severity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let suite_id = binding
        .source_name
        .strip_prefix("health:")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let is_rule_group = binding
        .metadata
        .get("health_group_kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.eq_ignore_ascii_case("rule"))
        || suite_id
            .and_then(|sid| parse_health_group_occurrence(sid, &binding.source_item_id))
            .is_some_and(|(gk, _)| gk.starts_with("rule:"));
    let enforce_error_sev =
        is_rule_group && want_sev.is_some_and(|ws| ws.eq_ignore_ascii_case("error"));

    open.iter().any(|v| {
        let sev_match = want_sev.is_none_or(|ws| {
            v.get("severity")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none_or(|vs| vs.eq_ignore_ascii_case(ws))
        });
        if enforce_error_sev && !sev_match {
            return false;
        }
        let linked_bid = v
            .get("binding_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if linked_bid == Some(binding.binding_id.as_str()) {
            return true;
        }
        // Snapshot explicitly links this violation to a different sibling (e.g. a newer or
        // Rejected occurrence); never steal or resurrect an older occurrence from it.
        if linked_bid.is_some() {
            return false;
        }
        if v.get("fingerprint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|vfp| fps.contains(&vfp))
        {
            return true;
        }
        // Only fall back to rule-level matching when the binding itself has no recorded
        // fingerprints (legacy pre-fingerprint bindings); never resurrect a stale rule card
        // whose fingerprints are disjoint from the currently open violations.
        if fps.is_empty() {
            if let Some(rid) = rule {
                let vg = v
                    .get("gate_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let gate_match = vg == rid || (vg.is_empty() && suite_id == Some(rid));
                if gate_match && sev_match {
                    return true;
                }
            }
        }
        false
    })
}

fn has_blocking_sibling_for_auto_reopen(
    target: &FlywheelBinding,
    suite_id: &str,
    last_run_at_ms: i64,
    all: &[(impromptu_core::state::Node, FlywheelBinding)],
) -> bool {
    let target_ratchet = is_ratchet_health_binding(target);
    let target_rule = health_binding_rule_id(target);
    let target_fps = extract_binding_fingerprints(&target.metadata);
    let (target_group, target_occ) = health_binding_group_and_occurrence(suite_id, target);

    all.iter().any(|(_, other)| {
        if !is_sibling_health_binding(
            target,
            target_group.as_deref(),
            target_ratchet,
            target_rule,
            &target_fps,
            suite_id,
            other,
        ) {
            return false;
        }
        if !other.execution_phase.is_terminal() {
            return true;
        }
        if matches!(
            other.triage_state,
            TriageState::Rejected { rejected_at, .. } if rejected_at >= last_run_at_ms
        ) {
            return true;
        }
        let (_, other_occ) = health_binding_group_and_occurrence(suite_id, other);
        sibling_supersedes_for_auto_reopen(target, target_occ, other, other_occ)
    })
}

fn auto_reopen_fresh_since_resolved(binding: &FlywheelBinding, last_run_at_ms: i64) -> bool {
    match binding.metadata.get("resolved_at_ms").and_then(Value::as_i64) {
        Some(resolved_at_ms) if resolved_at_ms > 0 => last_run_at_ms > resolved_at_ms,
        _ => true,
    }
}

fn reconcile_clean_health_bindings_for_map(
    store: &dyn StoreBackend,
    caller: &Caller,
    snaps_by_suite: &BTreeMap<String, Value>,
    active_triage_suites: Option<&std::collections::BTreeSet<&str>>,
    now_ms: i64,
    outcome: &mut ReconcileOutcome,
) -> Result<(), String> {
    let mut all_bindings = load_all_bindings(store)?;
    // Index same-tick fresh untriaged `occ-(k+1)` bindings on active `gate = "triage"` suites so a
    // `fail -> clean -> fail` flap collapses the duplicate back into the held-open or actively
    // snoozed `occ-k` card instead of silently closing `occ-k` as `Landed` and wiping any snooze.
    let mut fresh_dups: BTreeMap<(String, String), (u64, u64, FlywheelBinding)> = BTreeMap::new();
    if let Some(active_set) = active_triage_suites {
        for (dn, db) in &all_bindings {
            let Some(sid) = db
                .source_name
                .strip_prefix("health:")
                .map(str::trim)
                .filter(|s| !s.is_empty() && active_set.contains(*s))
            else {
                continue;
            };
            if !is_fresh_same_tick_health_duplicate(db, now_ms) {
                continue;
            }
            if let Some((group_key, dup_occ)) =
                parse_health_group_occurrence(sid, &db.source_item_id).filter(|(_, o)| *o > 1)
            {
                let key = (sid.to_string(), group_key);
                if fresh_dups
                    .get(&key)
                    .is_none_or(|(prev_occ, _, _)| dup_occ > *prev_occ)
                {
                    fresh_dups.insert(key, (dup_occ, dn.version, db.clone()));
                }
            }
        }
    }
    let mut deleted_dup_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut repoints_by_suite: BTreeMap<String, Vec<SnapshotBindingRepoint>> = BTreeMap::new();
    let mut reopened_groups: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();

    for idx in 0..all_bindings.len() {
        let (bnode, mut binding) = all_bindings[idx].clone();
        if deleted_dup_ids.contains(&binding.binding_id) {
            continue;
        }
        let Some(suite_id) = binding
            .source_name
            .strip_prefix("health:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let Some(snap) = snaps_by_suite.get(&suite_id) else {
            continue;
        };
        let last_status = snap.get("last_status").and_then(Value::as_str).unwrap_or("");
        let last_run_at_ms = snap.get("last_run_at_ms").and_then(Value::as_i64).unwrap_or(0);
        if last_run_at_ms <= 0 || is_non_executed_health_status(last_status) {
            continue;
        }

        let sighted = health_binding_sighted_in_snapshot(&binding, snap);
        let closed_this_triage_tick = binding.execution_phase == ExecutionPhase::Landed
            && matches!(
                binding.triage_state,
                TriageState::Pending { .. } | TriageState::Deferred { .. }
            )
            && binding.metadata.get("health_resolved") == Some(&Value::Bool(true))
            && binding.metadata.get("resolved_at_ms").and_then(Value::as_i64) == Some(now_ms)
            && binding.metadata.get("auto_resolve_reason").is_none()
            && is_triage_eligible_health_binding(&binding)
            && active_triage_suites.is_some_and(|set| set.contains(suite_id.as_str()));

        // `fail -> clean -> fail` on a held-open `Pending` or active/expired `Deferred` card:
        // restore `occ-k` in place (preserving snooze + audit), delete fresh duplicate `occ-(k+1)`,
        // and repoint the suite snapshot back to `(occ-k, k)`.
        let matching_dup = (sighted && closed_this_triage_tick)
            .then(|| parse_health_group_occurrence(&suite_id, &binding.source_item_id))
            .flatten()
            .and_then(|(group_key, orig_occ)| {
                let (dup_occ, dup_ver, dup) =
                    fresh_dups.get(&(suite_id.clone(), group_key.clone()))?;
                (*dup_occ > orig_occ && !deleted_dup_ids.contains(&dup.binding_id))
                    .then_some((group_key, orig_occ, *dup_ver, dup))
            });
        if let Some((group_key, orig_occ, dup_ver, dup)) = matching_dup {
            let dup_id = dup.binding_id.clone();
            binding.execution_phase = ExecutionPhase::AwaitingTriage;
            binding.updated_at_ms = now_ms;
            if matches!(binding.triage_state, TriageState::Pending { .. }) {
                binding.title = dup.title.clone();
                binding.body = dup.body.clone();
                binding.file_scopes = dup.file_scopes.clone();
                binding.revision_fingerprint = dup.revision_fingerprint.clone();
                binding.metadata = dup.metadata.clone();
                ensure_metadata_obj(&mut binding.metadata)
                    .insert("occurrence".into(), json!(orig_occ));
            } else {
                binding.file_scopes = dup.file_scopes.clone();
                let obj = ensure_metadata_obj(&mut binding.metadata);
                for key in [
                    "fingerprints",
                    "fingerprint",
                    "finding_count",
                    "context",
                    "path",
                    "line",
                ] {
                    match dup.metadata.get(key) {
                        Some(v) => {
                            obj.insert(key.into(), v.clone());
                        }
                        None => {
                            obj.remove(key);
                        }
                    }
                }
            }
            let obj = ensure_metadata_obj(&mut binding.metadata);
            obj.remove("health_resolved");
            obj.remove("resolved_at_ms");
            obj.remove("last_clean_run_at_ms");
            obj.remove("auto_resolve_reason");
            obj.remove("resolved_rev");
            obj.insert("consecutive_clean_runs".into(), json!(0));
            obj.insert("last_seen_at_ms".into(), json!(last_run_at_ms));
            if commit_binding_cas_if_current(
                store,
                caller,
                &binding,
                bnode.version,
                None,
                Some((&dup_id, dup_ver)),
            )? {
                all_bindings[idx].1 = binding.clone();
                deleted_dup_ids.insert(dup_id.clone());
                let delta = outcome.per_suite.entry(suite_id.clone()).or_default();
                delta.held_open += 1;
                delta.collapsed_emitted += 1;
                repoints_by_suite
                    .entry(suite_id)
                    .or_default()
                    .push(SnapshotBindingRepoint {
                        is_ratchet: group_key == RATCHET_GROUP_KEY,
                        dup_binding_id: dup_id,
                        keep_binding_id: binding.binding_id,
                        keep_occurrence: orig_occ,
                    });
            }
            continue;
        }

        let just_closed_in_triage_run = !sighted && closed_this_triage_tick;

        if binding.execution_phase.is_terminal() && !just_closed_in_triage_run {
            // Reopen to `AwaitingTriage` if previously auto-resolved on clean runs and the
            // underlying fingerprint recurred in a newer executed run, without superseding a
            // newer, open, snapshot-linked, or recently rejected sibling.
            let (group_key_opt, _) = health_binding_group_and_occurrence(&suite_id, &binding);
            let group_already_reopened = group_key_opt
                .as_ref()
                .is_some_and(|gk| reopened_groups.contains(&(suite_id.clone(), gk.clone())));
            if !group_already_reopened
                && binding.execution_phase == ExecutionPhase::Cancelled
                && (matches!(
                    binding.triage_state,
                    TriageState::Pending { .. } | TriageState::Deferred { .. }
                ) || is_undispatched_policy_auto_health_binding(&binding))
                && binding.metadata.get("auto_resolve_reason").is_some()
                && auto_reopen_fresh_since_resolved(&binding, last_run_at_ms)
                && health_binding_sighted_for_auto_reopen(&binding, snap)
                && !has_blocking_sibling_for_auto_reopen(
                    &binding,
                    &suite_id,
                    last_run_at_ms,
                    &all_bindings,
                )
            {
                let system_actor = format!("system:health:{suite_id}");
                binding.triage_state = TriageState::Pending {
                    re_triage_reason: Some("recurred".to_string()),
                    prior_revision: None,
                };
                binding.execution_phase = ExecutionPhase::AwaitingTriage;
                binding.updated_at_ms = now_ms;
                binding.triage_audit.push(TriageAuditEntry {
                    action: "auto_reopen".to_string(),
                    actor: system_actor,
                    at_ms: now_ms,
                    revision: binding.revision_fingerprint.clone(),
                    executor: None,
                    note: Some("fingerprint_recurred".to_string()),
                    until_ms: None,
                });
                let obj = ensure_metadata_obj(&mut binding.metadata);
                obj.insert("health_resolved".into(), Value::Bool(false));
                obj.insert("consecutive_clean_runs".into(), json!(0));
                obj.insert("last_seen_at_ms".into(), json!(last_run_at_ms));
                obj.remove("last_clean_run_at_ms");
                obj.remove("auto_resolve_reason");
                obj.remove("resolved_at_ms");
                obj.remove("resolved_rev");
                if commit_binding_cas_if_current(
                    store,
                    caller,
                    &binding,
                    bnode.version,
                    Some((
                        EVENT_TRACE_FLYWHEEL_TRIAGE,
                        json!({
                            "action": "auto_reopen",
                            "actor": caller.principal,
                            "binding_id": binding.binding_id,
                            "source_name": binding.source_name,
                            "source_item_id": binding.source_item_id,
                            "suite_id": suite_id,
                            "reason": "fingerprint_recurred",
                        }),
                    )),
                    None,
                )? {
                    if let Some(gk) = group_key_opt {
                        reopened_groups.insert((suite_id.clone(), gk));
                    }
                    all_bindings[idx].1 = binding;
                }
            }
            continue;
        }

        // Human `Accepted` tasks, dispatched `policy:auto` tasks, and explicit `Rejected`
        // dismissals are never modified.
        if matches!(binding.triage_state, TriageState::Rejected { .. })
            || (matches!(binding.triage_state, TriageState::Accepted { .. })
                && !is_undispatched_policy_auto_health_binding(&binding))
        {
            continue;
        }

        let prev_clean = binding
            .metadata
            .get("consecutive_clean_runs")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let prev_clean_ts = binding
            .metadata
            .get("last_clean_run_at_ms")
            .and_then(Value::as_i64);
        if sighted {
            if prev_clean > 0 || prev_clean_ts.is_some() {
                let obj = ensure_metadata_obj(&mut binding.metadata);
                obj.insert("consecutive_clean_runs".into(), json!(0));
                obj.insert("last_seen_at_ms".into(), json!(last_run_at_ms));
                obj.remove("last_clean_run_at_ms");
                let _ =
                    commit_binding_cas_if_current(store, caller, &binding, bnode.version, None, None)?;
            }
            continue;
        }

        let last_seen_ms = binding
            .metadata
            .get("last_seen_at_ms")
            .and_then(Value::as_i64)
            .unwrap_or(binding.created_at_ms);
        let history_clean = count_tail_clean_runs_in_history(&binding, snap, last_seen_ms);
        let base_clean = if prev_clean_ts
            .is_some_and(|t| has_dirty_history_between(&binding, snap, t, last_run_at_ms))
        {
            0
        } else {
            prev_clean
        };
        let is_new_clean_run =
            last_run_at_ms > last_seen_ms && prev_clean_ts.is_none_or(|t| last_run_at_ms > t);
        let stepped_clean = if is_new_clean_run {
            base_clean.saturating_add(1)
        } else {
            base_clean
        };
        let clean_runs = stepped_clean.max(history_clean);

        if is_eligible_for_clean_run_auto_resolve(&binding, now_ms)
            && clean_runs >= HEALTH_CLEAN_RUNS_TO_AUTO_RESOLVE
        {
            let rev = snapshot_revision_label(store, snap);
            let rev_display = rev.as_deref().unwrap_or("none");
            let note = format!("auto_resolved_clean_runs(count={clean_runs}, rev={rev_display})");
            let system_actor = format!("system:health:{suite_id}");
            binding.execution_phase = ExecutionPhase::Cancelled;
            binding.updated_at_ms = now_ms;
            binding.triage_audit.push(TriageAuditEntry {
                action: "auto_resolve".to_string(),
                actor: system_actor,
                at_ms: now_ms,
                revision: binding.revision_fingerprint.clone(),
                executor: None,
                note: Some(note.clone()),
                until_ms: None,
            });
            let obj = ensure_metadata_obj(&mut binding.metadata);
            obj.insert("health_resolved".into(), Value::Bool(true));
            obj.insert("resolved_at_ms".into(), json!(now_ms));
            obj.insert("consecutive_clean_runs".into(), json!(clean_runs));
            obj.insert("last_clean_run_at_ms".into(), json!(last_run_at_ms));
            obj.insert("auto_resolve_reason".into(), Value::String(note.clone()));
            if let Some(ref r) = rev {
                obj.insert("resolved_rev".into(), Value::String(r.clone()));
            }
            if commit_binding_cas_if_current(
                store,
                caller,
                &binding,
                bnode.version,
                Some((
                    EVENT_TRACE_FLYWHEEL_TRIAGE,
                    json!({
                        "action": "auto_resolve",
                        "actor": caller.principal,
                        "binding_id": binding.binding_id,
                        "source_name": binding.source_name,
                        "source_item_id": binding.source_item_id,
                        "suite_id": suite_id,
                        "consecutive_clean_runs": clean_runs,
                        "rev": rev,
                        "reason": note,
                    }),
                )),
                None,
            )? {
                let delta = outcome.per_suite.entry(suite_id.clone()).or_default();
                delta.resolved_total += 1;
                if just_closed_in_triage_run {
                    delta.upgraded_same_run += 1;
                }
                outcome.resolved.push(HealthBindingAutoResolution {
                    binding_id: binding.binding_id,
                    suite_id,
                    clean_runs,
                    rev,
                    note,
                });
            }
        } else if just_closed_in_triage_run {
            binding.execution_phase = ExecutionPhase::AwaitingTriage;
            binding.updated_at_ms = now_ms;
            let obj = ensure_metadata_obj(&mut binding.metadata);
            obj.remove("health_resolved");
            obj.remove("resolved_at_ms");
            if is_new_clean_run {
                obj.insert("consecutive_clean_runs".into(), json!(clean_runs));
                obj.insert("last_clean_run_at_ms".into(), json!(last_run_at_ms));
            }
            if commit_binding_cas_if_current(store, caller, &binding, bnode.version, None, None)? {
                outcome.per_suite.entry(suite_id).or_default().held_open += 1;
            }
        } else if is_new_clean_run
            && (clean_runs != prev_clean || prev_clean_ts != Some(last_run_at_ms))
            && (matches!(
                binding.triage_state,
                TriageState::Pending { .. }
                    | TriageState::Deferred {
                        until_ms: Some(_),
                        ..
                    }
            ) || is_undispatched_policy_auto_health_binding(&binding))
        {
            let obj = ensure_metadata_obj(&mut binding.metadata);
            obj.insert("consecutive_clean_runs".into(), json!(clean_runs));
            obj.insert("last_clean_run_at_ms".into(), json!(last_run_at_ms));
            let _ =
                commit_binding_cas_if_current(store, caller, &binding, bnode.version, None, None)?;
        }
    }
    for (suite_id, repoints) in &repoints_by_suite {
        repoint_health_snapshot_bindings(store, caller, suite_id, repoints)?;
    }
    Ok(())
}

/// Canonical `accepted_by` principal for policy-driven `triage = "auto"` acceptance.
pub const AUTO_TRIAGE_POLICY_ACTOR: &str = "policy:auto";
/// Metadata key stamped onto `Pending` `self` bindings held back from auto-triage by the risk gate.
pub const AUTO_TRIAGE_HOLD_REASON_KEY: &str = "auto_triage_hold_reason";
/// Maximum concurrently active dispatched `policy:auto` `self` tasks across health and shift-left.
pub const MAX_ACTIVE_AUTO_SELF_TASKS: usize = 3;
/// Minimum (numerically lowest-urgency floor) priority for `policy:auto` `self` tasks (`P3`).
pub const AUTO_SELF_TASK_MIN_PRIORITY: i64 = 3;

/// Fail-closed risk classification for `kind = "self"` `triage = "auto"` eligibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelfAutoTriageRisk {
    /// Eligible for low-risk autonomous acceptance and P3 capped dispatch.
    LowRisk,
    /// Held in `Pending` for human triage with a concise, plain-English reason.
    Hold { reason: String },
}

impl SelfAutoTriageRisk {
    pub fn is_low_risk(&self) -> bool {
        matches!(self, Self::LowRisk)
    }

    pub fn hold_reason(&self) -> Option<&str> {
        match self {
            Self::LowRisk => None,
            Self::Hold { reason } => Some(reason.as_str()),
        }
    }
}

/// Borrowed input bundle for [`classify_self_auto_triage_risk`].
pub struct SelfAutoTriageInput<'a> {
    pub source_name: &'a str,
    pub source_item_id: &'a str,
    pub dedup_key: &'a str,
    pub item_kind: &'a SourceItemKind,
    pub trusted_author: bool,
    pub labels: &'a [String],
    pub file_scopes: &'a [String],
    pub metadata: &'a Value,
    pub config: &'a FlywheelConfig,
    pub executor_id: Option<&'a str>,
}

impl<'a> SelfAutoTriageInput<'a> {
    pub fn from_source_item(
        item: &'a SourceItem,
        config: &'a FlywheelConfig,
        executor_id: Option<&'a str>,
    ) -> Self {
        Self {
            source_name: &item.source_name,
            source_item_id: &item.source_item_id,
            dedup_key: &item.dedup_key,
            item_kind: &item.item_kind,
            trusted_author: item.trusted_author,
            labels: &item.labels,
            file_scopes: &item.file_scopes,
            metadata: &item.metadata,
            config,
            executor_id,
        }
    }

    pub fn from_binding(
        binding: &'a FlywheelBinding,
        config: &'a FlywheelConfig,
        executor_id: Option<&'a str>,
    ) -> Self {
        Self {
            source_name: &binding.source_name,
            source_item_id: &binding.source_item_id,
            dedup_key: &binding.dedup_key,
            item_kind: &binding.item_kind,
            trusted_author: binding.trusted_author,
            labels: &binding.labels,
            file_scopes: &binding.file_scopes,
            metadata: &binding.metadata,
            config,
            executor_id,
        }
    }
}

/// Returns `true` iff `source_name` belongs to the local `kind = "self"` family (`health:*` or
/// `shift_left`).
pub fn is_self_source_name(source_name: &str) -> bool {
    let trimmed = source_name.trim();
    trimmed.starts_with("health:")
        || trimmed.eq_ignore_ascii_case(crate::shift_left::SHIFT_LEFT_SOURCE_NAME)
}

/// Clamps `policy:auto` `self` task priority to `3..=4` (`P3` floor so autonomous self-maintenance
/// never starves human `P0`–`P2` work).
pub fn clamp_auto_self_priority(priority: i64) -> i64 {
    priority.clamp(AUTO_SELF_TASK_MIN_PRIORITY, 4)
}

/// Returns `true` iff `binding` is a `self` binding accepted via `policy:auto`.
pub fn is_policy_auto_self_binding(binding: &FlywheelBinding) -> bool {
    is_self_source_name(&binding.source_name)
        && matches!(
            &binding.triage_state,
            TriageState::Accepted { accepted_by, .. }
                if accepted_by.eq_ignore_ascii_case(AUTO_TRIAGE_POLICY_ACTOR)
        )
}

/// Returns `true` iff `binding` currently occupies one of the `MAX_ACTIVE_AUTO_SELF_TASKS`
/// dispatched `policy:auto` `self` execution slots.
pub fn is_active_dispatched_auto_self_binding(binding: &FlywheelBinding) -> bool {
    is_policy_auto_self_binding(binding)
        && binding
            .execution_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        && !binding.execution_phase.is_terminal()
}

/// Returns `true` iff `executor_id` resolves to an enabled local `kind = "impromptu"` executor.
pub fn is_local_impromptu_executor(config: &FlywheelConfig, executor_id: Option<&str>) -> bool {
    let resolved = executor_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config
                .active_self_source()
                .and_then(|s| config.resolve_source_executor(s))
        });
    let Some(exec_id) = resolved else {
        return false;
    };
    if let Some(cfg_exec) = config
        .executors
        .iter()
        .find(|e| e.id.trim().eq_ignore_ascii_case(exec_id))
    {
        cfg_exec.enabled
            && cfg_exec
                .effective_kind()
                .eq_ignore_ascii_case(crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID)
    } else {
        exec_id.eq_ignore_ascii_case(crate::config::DEFAULT_IMPROMPTU_EXECUTOR_ID)
    }
}

fn is_ratchet_breach_input(inp: &SelfAutoTriageInput<'_>) -> bool {
    let item_id_lc = inp.source_item_id.trim().to_ascii_lowercase();
    let dedup_lc = inp.dedup_key.trim().to_ascii_lowercase();
    if item_id_lc.contains(":ratchet:") || dedup_lc.ends_with(":ratchet") {
        return true;
    }
    for key in ["gate_id", "rule_id"] {
        if inp
            .metadata
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|v| {
                let t = v.trim();
                t.eq_ignore_ascii_case("RATCHET") || t.eq_ignore_ascii_case("SEM-RATCHET")
            })
        {
            return true;
        }
    }
    if inp
        .metadata
        .get("fingerprint")
        .and_then(Value::as_str)
        .is_some_and(|fp| fp.trim().to_ascii_lowercase().starts_with("ratchet:"))
    {
        return true;
    }
    if inp
        .metadata
        .get("ratchet_breach")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    for key in ["kind", "item_kind", "event_kind"] {
        if inp
            .metadata
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("ratchet_breach"))
        {
            return true;
        }
    }
    inp.labels.iter().any(|lbl| {
        let low = lbl.trim().to_ascii_lowercase();
        matches!(
            low.as_str(),
            "gate:ratchet" | "gate:sem-ratchet" | "ratchet_breach" | "ratchet-breach"
        )
    })
}

fn is_safety_defect_input(inp: &SelfAutoTriageInput<'_>) -> bool {
    if inp
        .metadata
        .get("defect_class")
        .and_then(Value::as_str)
        .is_some_and(|d| d.trim().eq_ignore_ascii_case("safety"))
    {
        return true;
    }
    if inp
        .metadata
        .get("fingerprint")
        .and_then(Value::as_str)
        .is_some_and(|fp| fp.trim().eq_ignore_ascii_case("defect:safety"))
    {
        return true;
    }
    inp.labels.iter().any(|lbl| {
        let low = lbl.trim().to_ascii_lowercase();
        low == "defect-class:safety" || low == "defect:safety"
    })
}

fn is_blocking_gate_input(inp: &SelfAutoTriageInput<'_>) -> bool {
    if inp
        .metadata
        .get("blocks_landing")
        .and_then(Value::as_bool)
        == Some(true)
        || inp
            .metadata
            .get("triage_context")
            .and_then(|c| c.get("blocks_landing"))
            .and_then(Value::as_bool)
            == Some(true)
    {
        return true;
    }
    if inp
        .metadata
        .get("gate")
        .and_then(Value::as_str)
        .is_some_and(|g| g.trim().eq_ignore_ascii_case("blocking"))
    {
        return true;
    }
    if inp
        .labels
        .iter()
        .any(|lbl| lbl.trim().eq_ignore_ascii_case("gate:blocking"))
    {
        return true;
    }
    let suite_id = inp
        .metadata
        .get("health_suite_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| inp.source_name.strip_prefix("health:").map(str::trim));
    if let Some(sid) = suite_id {
        if inp
            .config
            .health
            .suites
            .iter()
            .any(|s| s.id == sid && s.gate == crate::config::HealthGateMode::Blocking)
        {
            return true;
        }
    }
    false
}

fn classify_file_scope_risk(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let replaced = trimmed.replace('\\', "/");
    let raw_segs: Vec<&str> = replaced.split('/').filter(|s| !s.is_empty()).collect();
    if raw_segs.contains(&"..") {
        return Some(format!("path traversal scope '{trimmed}' requires human review"));
    }
    let clean_segs: Vec<String> = raw_segs
        .into_iter()
        .filter(|&seg| seg != ".")
        .map(str::to_ascii_lowercase)
        .collect();
    if clean_segs.is_empty() {
        return Some(format!("broad root scope '{trimmed}' requires human review"));
    }
    if clean_segs[0] == "*" || clean_segs[0] == "**" {
        return Some(format!("wildcard file scope '{trimmed}' requires human review"));
    }
    if clean_segs[0] == "core" {
        return Some("protected root core/ requires human review".to_string());
    }
    if clean_segs[0] == "imp" {
        return Some("protected root imp/ requires human review".to_string());
    }
    if clean_segs.iter().any(|seg| {
        seg.ends_with("_ratchet.toml")
            || seg
                .split(':')
                .next()
                .is_some_and(|base| base.ends_with("_ratchet.toml"))
    }) {
        return Some(format!("ratchet file '{trimmed}' requires human review"));
    }
    if clean_segs.len() >= 4
        && clean_segs[0] == "clients"
        && clean_segs[1] == "web"
        && clean_segs[2] == "tests"
        && clean_segs[3].starts_with("invariants")
    {
        return Some(format!("UI invariants test '{trimmed}' requires human review"));
    }
    None
}

/// Pure, fail-closed risk classifier for `kind = "self"` `triage = "auto"` items (`health:*` and
/// `shift_left`). Any untrusted, non-local-executor, blocking-gate, safety-defect, ratchet-breach,
/// protected-root, ratchet-file, UI-invariant, traversal, or bare-wildcard item is held in
/// `Pending` with a concise `metadata.auto_triage_hold_reason`.
pub fn classify_self_auto_triage_risk(inp: &SelfAutoTriageInput<'_>) -> SelfAutoTriageRisk {
    if !is_self_source_name(inp.source_name) {
        return SelfAutoTriageRisk::Hold {
            reason: "non-self source requires manual triage".to_string(),
        };
    }
    let kind_str = inp.item_kind.as_str();
    if !kind_str.eq_ignore_ascii_case("health_finding")
        && !kind_str.eq_ignore_ascii_case("shift_left_ratchet")
    {
        return SelfAutoTriageRisk::Hold {
            reason: format!("item kind '{kind_str}' requires manual triage"),
        };
    }
    if !inp.trusted_author {
        return SelfAutoTriageRisk::Hold {
            reason: "untrusted author requires human review".to_string(),
        };
    }
    if !is_local_impromptu_executor(inp.config, inp.executor_id) {
        return SelfAutoTriageRisk::Hold {
            reason: "non-local executor requires human review".to_string(),
        };
    }
    if is_blocking_gate_input(inp) {
        return SelfAutoTriageRisk::Hold {
            reason: "blocking landing gate requires human review".to_string(),
        };
    }
    if is_ratchet_breach_input(inp) {
        return SelfAutoTriageRisk::Hold {
            reason: "metric ratchet breach requires human review".to_string(),
        };
    }
    if is_safety_defect_input(inp) {
        return SelfAutoTriageRisk::Hold {
            reason: "safety defect class requires human review".to_string(),
        };
    }
    for scope in inp.file_scopes {
        if let Some(reason) = classify_file_scope_risk(scope) {
            return SelfAutoTriageRisk::Hold { reason };
        }
    }
    if let Some(meta_path) = inp
        .metadata
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(reason) = classify_file_scope_risk(meta_path) {
            return SelfAutoTriageRisk::Hold { reason };
        }
    }
    SelfAutoTriageRisk::LowRisk
}

/// Idempotently promotes untouched low-risk `Pending` `self` bindings (`health:*` and `shift_left`)
/// to `Accepted { accepted_by: "policy:auto" }` with `execution_phase = Queued` and `P3` floor
/// when `active_self_source()` has `triage == Auto` and `caller` is privileged (`store` or
/// `human:*`). Never mutates `Deferred`, `Rejected`, `defer_expired`, `revision_changed`,
/// human-reopened (non-empty `triage_audit`), terminal, or non-`self` bindings.
pub fn promote_untouched_self_auto_triage_bindings(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &FlywheelConfig,
    source_filter: Option<&str>,
    now_ms: i64,
) -> Result<usize, String> {
    if !is_human_principal(&caller.principal)
        && !caller
            .principal
            .eq_ignore_ascii_case(impromptu_core::state::STORE_PRINCIPAL)
    {
        return Ok(0);
    }
    let Some(self_src) = cfg.active_self_source() else {
        return Ok(0);
    };
    if self_src.triage != crate::config::TriageModeKind::Auto {
        return Ok(0);
    }
    let only_trimmed = source_filter.map(str::trim).filter(|s| !s.is_empty());
    let only_is_self = only_trimmed.is_some_and(|only| self_src.id.eq_ignore_ascii_case(only));
    if let Some(only) = only_trimmed {
        if !only_is_self && !is_self_source_name(only) {
            return Ok(0);
        }
    }
    let self_exec = cfg.resolve_source_executor(self_src);
    let mut promoted = 0usize;

    for (node, mut binding) in load_all_bindings(store)? {
        if !is_self_source_name(&binding.source_name) {
            continue;
        }
        if let Some(only) = only_trimmed {
            if !only_is_self && binding.source_name != only {
                continue;
            }
        }
        let is_untouched_pending = matches!(
            binding.triage_state,
            TriageState::Pending {
                re_triage_reason: None,
                prior_revision: None,
            }
        ) && binding.triage_audit.is_empty()
            && binding.execution_id.is_none()
            && !binding.execution_phase.is_terminal();
        if !is_untouched_pending {
            continue;
        }
        let eff_exec = binding
            .executor_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self_exec);
        match classify_self_auto_triage_risk(&SelfAutoTriageInput::from_binding(
            &binding, cfg, eff_exec,
        )) {
            SelfAutoTriageRisk::LowRisk => {
                binding.triage_state = TriageState::Accepted {
                    accepted_by: AUTO_TRIAGE_POLICY_ACTOR.to_string(),
                    accepted_at: now_ms,
                    accepted_revision: binding.revision_fingerprint.clone(),
                };
                binding.execution_phase = ExecutionPhase::Queued;
                binding.priority = clamp_auto_self_priority(binding.priority);
                if binding.executor_name.is_none() {
                    binding.executor_name = eff_exec.map(str::to_string);
                }
                ensure_metadata_obj(&mut binding.metadata).remove(AUTO_TRIAGE_HOLD_REASON_KEY);
                binding.updated_at_ms = now_ms;
                let trace_payload = json!({
                    "action": "auto_accept",
                    "actor": caller.principal,
                    "accepted_by": AUTO_TRIAGE_POLICY_ACTOR,
                    "binding_id": binding.binding_id,
                    "source_name": binding.source_name,
                    "source_item_id": binding.source_item_id,
                    "priority": binding.priority,
                });
                if commit_binding_cas_if_current(
                    store,
                    caller,
                    &binding,
                    node.version,
                    Some((EVENT_TRACE_FLYWHEEL_TRIAGE, trace_payload)),
                    None,
                )? {
                    promoted += 1;
                }
            }
            SelfAutoTriageRisk::Hold { reason } => {
                let already_recorded = binding
                    .metadata
                    .get(AUTO_TRIAGE_HOLD_REASON_KEY)
                    .and_then(Value::as_str)
                    == Some(reason.as_str());
                if !already_recorded {
                    ensure_metadata_obj(&mut binding.metadata).insert(
                        AUTO_TRIAGE_HOLD_REASON_KEY.to_string(),
                        Value::String(reason),
                    );
                    binding.updated_at_ms = now_ms;
                    let _ = commit_binding_cas_if_current(
                        store,
                        caller,
                        &binding,
                        node.version,
                        None,
                        None,
                    )?;
                }
            }
        }
    }
    Ok(promoted)
}



//! Bounded, SWR-cached `M1.3` Project Health severity, strict `ratchet_ok`, and schedule/path
//! freshness projection for `GET /api/flywheel/health` (`specs/flywheel.md` §2.3, §3.4, `OD-2`,
//! `OD-8`).
//!
//! Mirrors `plugins/flywheel/src/health/policy.rs` without adding a direct UI -> `impromptu_flywheel`
//! crate dependency, using a single bounded `StoreRead::Snapshot` and zero subprocess or filesystem
//! I/O. Keeps all legacy scorecard fields intact until `M2.2` migrates `plugins/flywheel/ui/`.

use crate::flywheel_index::{EncodedPayload, BINDING_TAG, HEALTH_SNAPSHOT_TAG};
use axum::body::Bytes;
use chrono::{Datelike, TimeZone, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use impromptu_store::{Node, Store, StoreRead, StoreReadResult};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const PATH_FRESHNESS_GRACE_MS: i64 = 5 * MINUTE_MS;
const MIN_CRON_FRESHNESS_BUDGET_MS: i64 = 30 * MINUTE_MS;
const POST_FIX_RECHECK_DEBOUNCE_MS: i64 = 60_000;

const MAX_HEALTH_SNAPSHOTS: usize = 128;
const MAX_HEALTH_BINDINGS: usize = 1_024;
const MAX_HEALTH_TASKS: usize = 1_024;
const MAX_HEALTH_POINT_LOOKUPS: usize = 64;
const ENRICHED_SWR_TTL: Duration = Duration::from_secs(2);
const MAX_CACHED_STORES: usize = 32;

#[derive(Clone)]
struct EnrichedSlot {
    /// Retains the exact upstream `EncodedPayload.raw` buffer so `ptr_eq` identity is O(1) and ABA-free.
    base_raw: Bytes,
    checked_at: Instant,
    payload: EncodedPayload,
}

#[derive(Default)]
struct StorePolicyEntry {
    invalidated_epoch: u64,
    slim_refreshing: bool,
    full_refreshing: bool,
    slim: Option<EnrichedSlot>,
    full: Option<EnrichedSlot>,
}

static POLICY_CACHE: OnceLock<Mutex<HashMap<PathBuf, StorePolicyEntry>>> = OnceLock::new();

fn lock_policy_cache() -> std::sync::MutexGuard<'static, HashMap<PathBuf, StorePolicyEntry>> {
    POLICY_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn invalidate_enriched_cache(store_path: &Path) {
    let mut g = lock_policy_cache();
    if let Some(entry) = g.get_mut(store_path) {
        entry.invalidated_epoch = entry.invalidated_epoch.wrapping_add(1);
        entry.slim = None;
        entry.full = None;
    }
}

pub(super) fn lookup_enriched_swr(
    store_path: &Path,
    detail_full: bool,
    base: &EncodedPayload,
) -> Option<(EncodedPayload, bool)> {
    let g = lock_policy_cache();
    let entry = g.get(store_path)?;
    let slot = if detail_full {
        entry.full.as_ref()?
    } else {
        entry.slim.as_ref()?
    };
    if !std::ptr::eq(slot.base_raw.as_ptr(), base.raw.as_ptr())
        || slot.base_raw.len() != base.raw.len()
    {
        return None;
    }
    Some((
        slot.payload.clone(),
        slot.checked_at.elapsed() >= ENRICHED_SWR_TTL,
    ))
}

pub(super) fn refresh_enriched_bounded(
    store_path: &Path,
    detail_full: bool,
    base: &EncodedPayload,
    store: &Store,
    now_ms: i64,
) -> Result<EncodedPayload, String> {
    let inv_epoch = lock_policy_cache()
        .get(store_path)
        .map_or(0, |e| e.invalidated_epoch);
    let base_val: Value =
        serde_json::from_slice(&base.raw).map_err(|e| format!("decode health cache json: {e}"))?;
    let enriched = enrich_health_scorecard_json(base_val, store, now_ms)?;
    let raw = Bytes::from(
        serde_json::to_vec(&enriched).map_err(|e| format!("encode health scorecard json: {e}"))?,
    );
    let gzip = crate::asset_pack::gzip_bytes(&raw, flate2::Compression::fast());
    let payload = EncodedPayload { raw, gzip };
    let slot = EnrichedSlot {
        base_raw: base.raw.clone(),
        checked_at: Instant::now(),
        payload: payload.clone(),
    };

    let mut g = lock_policy_cache();
    if !g.contains_key(store_path) && g.len() >= MAX_CACHED_STORES {
        let oldest = g
            .iter()
            .min_by_key(|(_, e)| {
                e.slim
                    .as_ref()
                    .map(|s| s.checked_at)
                    .or_else(|| e.full.as_ref().map(|s| s.checked_at))
            })
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            g.remove(&k);
        }
    }
    let entry = g.entry(store_path.to_path_buf()).or_default();
    if entry.invalidated_epoch == inv_epoch {
        if detail_full {
            entry.full = Some(slot);
        } else {
            entry.slim = Some(slot);
        }
    }
    Ok(payload)
}

pub(super) fn spawn_policy_bg_refresh(
    store_path: &Path,
    detail_full: bool,
    base: EncodedPayload,
    store: &Store,
    now_ms: i64,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    {
        let mut g = lock_policy_cache();
        let Some(entry) = g.get_mut(store_path) else {
            return;
        };
        let flag = if detail_full {
            &mut entry.full_refreshing
        } else {
            &mut entry.slim_refreshing
        };
        if *flag {
            return;
        }
        *flag = true;
    }
    let path_b = store_path.to_path_buf();
    let store_b = store.clone();
    std::mem::drop(handle.spawn_blocking(move || {
        struct ResetFlag(PathBuf, bool);
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                if let Some(entry) = lock_policy_cache().get_mut(&self.0) {
                    if self.1 {
                        entry.full_refreshing = false;
                    } else {
                        entry.slim_refreshing = false;
                    }
                }
            }
        }
        let _guard = ResetFlag(path_b.clone(), detail_full);
        let _ = refresh_enriched_bounded(&path_b, detail_full, &base, &store_b, now_ms);
    }));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MetricCheck {
    OverLimit,
    WithinLimit,
    AboveGoal,
    AtGoal,
    Observed,
}

#[derive(Clone, Default)]
struct SuiteCounts {
    unhandled_errors: usize,
    unhandled_warnings: usize,
    fixing: usize,
    snoozed: usize,
    dismissed: usize,
    baseline_capped: usize,
    over_limit: usize,
    within_limit: usize,
    above_goal: usize,
    at_goal: usize,
}

impl SuiteCounts {
    fn to_json(&self) -> Value {
        json!({
            "unhandled_errors": self.unhandled_errors,
            "unhandled_warnings": self.unhandled_warnings,
            "fixing": self.fixing,
            "snoozed": self.snoozed,
            "dismissed": self.dismissed,
            "baseline_capped": self.baseline_capped,
            "over_limit": self.over_limit,
            "within_limit": self.within_limit,
            "above_goal": self.above_goal,
            "at_goal": self.at_goal,
        })
    }
}

#[derive(Clone)]
struct BindingRow {
    id: String,
    source_name: String,
    triage_kind: String,
    deferred_until_ms: Option<i64>,
    execution_id: Option<String>,
    terminal: bool,
    is_ratchet: bool,
    fingerprints: Vec<String>,
}

#[derive(Clone)]
struct TaskRow {
    task_id: String,
    binding_id: Option<String>,
    promoted_rev: Option<u64>,
    promoted_at_ms: i64,
    paths: Vec<String>,
    is_active: bool,
}

struct PolicyContext {
    current_promoted_rev: Option<u64>,
    snapshots: BTreeMap<String, Value>,
    bindings: BTreeMap<String, BindingRow>,
    tasks: BTreeMap<String, TaskRow>,
}

#[derive(Clone)]
enum Disposition {
    Unhandled,
    Fixing(Option<String>),
    Snoozed,
    Dismissed,
}

fn load_policy_context(
    store: &Store,
    current_promoted_rev: Option<u64>,
) -> Result<PolicyContext, String> {
    let reads = vec![
        StoreRead::Nodes {
            owner: None,
            tags: vec![HEALTH_SNAPSHOT_TAG.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(MAX_HEALTH_SNAPSHOTS),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec![BINDING_TAG.into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(MAX_HEALTH_BINDINGS),
        },
        StoreRead::Nodes {
            owner: None,
            tags: vec!["task".into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(MAX_HEALTH_TASKS),
        },
    ];
    let mut results = match store.read(StoreRead::Snapshot { reads })? {
        StoreReadResult::Snapshot(s) => s.results.into_iter(),
        other => return Err(format!("unexpected StoreRead::Snapshot result: {other:?}")),
    };
    let take_nodes = |r: Option<StoreReadResult>| match r {
        Some(StoreReadResult::Nodes(v)) => v,
        _ => Vec::new(),
    };
    let snap_nodes = take_nodes(results.next());
    let binding_nodes = take_nodes(results.next());
    let task_nodes = take_nodes(results.next());

    let mut snapshots = BTreeMap::new();
    for n in snap_nodes {
        if n.deleted {
            continue;
        }
        let sid = n
            .body
            .get("suite_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                n.id.strip_prefix("flywheel_health_snapshot:")
                    .map(str::to_string)
            });
        if let Some(sid) = sid {
            snapshots.insert(sid, n.body);
        }
    }

    let mut bindings = BTreeMap::new();
    for n in binding_nodes {
        if n.deleted {
            continue;
        }
        if let Some(row) = parse_binding_row(&n) {
            bindings.insert(row.id.clone(), row);
        }
    }

    let mut tasks = BTreeMap::new();
    for n in task_nodes {
        if n.deleted {
            continue;
        }
        if let Some(row) = parse_task_row(n, current_promoted_rev) {
            tasks.insert(row.task_id.clone(), row);
        }
    }

    // Bounded point lookups for older violation `binding_id`s or binding `execution_id`s that
    // aged past the 1,024-node snapshot windows so large stores never lose active health linkage.
    let missing_bids: Vec<String> = snapshots
        .values()
        .filter_map(|s| s.get("open_violations").and_then(Value::as_array))
        .flatten()
        .filter_map(|v| v.get("binding_id").and_then(Value::as_str).map(str::trim))
        .filter(|id| !id.is_empty() && !bindings.contains_key(*id))
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_HEALTH_POINT_LOOKUPS)
        .collect();
    for bid in missing_bids {
        if let Ok(Some(n)) = store.node_get(&bid) {
            if !n.deleted {
                if let Some(row) = parse_binding_row(&n) {
                    bindings.insert(row.id.clone(), row);
                }
            }
        }
    }
    let missing_tids: Vec<String> = bindings
        .values()
        .filter_map(|b| b.execution_id.as_deref())
        .filter(|id| !id.is_empty() && !tasks.contains_key(*id))
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_HEALTH_POINT_LOOKUPS)
        .collect();
    for tid in missing_tids {
        if let Ok(Some(n)) = store.node_get(&tid) {
            if !n.deleted {
                if let Some(row) = parse_task_row(n, current_promoted_rev) {
                    tasks.insert(row.task_id.clone(), row);
                }
            }
        }
    }

    Ok(PolicyContext {
        current_promoted_rev,
        snapshots,
        bindings,
        tasks,
    })
}

fn parse_binding_row(n: &Node) -> Option<BindingRow> {
    let source_name = n
        .body
        .get("source_name")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if !source_name.starts_with("health:") {
        return None;
    }
    let id = n
        .body
        .get("binding_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&n.id)
        .to_string();
    let ts = n.body.get("triage_state");
    let triage_kind = ts
        .and_then(|v| {
            v.get("state")
                .and_then(Value::as_str)
                .or_else(|| v.as_str())
        })
        .unwrap_or("pending")
        .trim()
        .to_ascii_lowercase();
    let deferred_until_ms = ts.and_then(|v| v.get("until_ms")).and_then(Value::as_i64);
    let execution_id = n
        .body
        .get("execution_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let phase = n
        .body
        .get("execution_phase")
        .and_then(|v| {
            v.as_str()
                .or_else(|| v.get("phase").and_then(Value::as_str))
        })
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let terminal = matches!(
        phase.as_str(),
        "landed" | "rejected" | "failed" | "cancelled" | "canceled"
    );
    let meta = n.body.get("metadata");
    let is_ratchet = meta
        .and_then(|m| m.get("rule_id"))
        .and_then(Value::as_str)
        .is_some_and(|r| r == "RATCHET");
    let mut fingerprints = Vec::new();
    if let Some(arr) = meta
        .and_then(|m| m.get("fingerprints"))
        .and_then(Value::as_array)
    {
        for fp in arr.iter().filter_map(Value::as_str) {
            if !fp.is_empty() {
                fingerprints.push(fp.to_string());
            }
        }
    } else if let Some(fp) = meta
        .and_then(|m| m.get("fingerprint"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        fingerprints.push(fp.to_string());
    }
    Some(BindingRow {
        id,
        source_name,
        triage_kind,
        deferred_until_ms,
        execution_id,
        terminal,
        is_ratchet,
        fingerprints,
    })
}

fn parse_rev_value(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return (n > 0).then_some(n);
    }
    let s = val.as_str()?.trim();
    let tail = s
        .strip_prefix("cl/")
        .or_else(|| s.strip_prefix("rev/"))
        .or_else(|| s.strip_prefix('@'))
        .unwrap_or(s);
    tail.parse::<u64>().ok().filter(|&n| n > 0)
}

fn extract_task_paths(body: &Value, tags: &[String]) -> Vec<String> {
    let mut exact = BTreeSet::new();
    for key in ["changed_paths", "changed_files"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    exact.insert(p.trim_start_matches("./").to_string());
                }
            }
        }
    }
    if !exact.is_empty() {
        return exact.into_iter().collect();
    }
    let mut scoped = BTreeSet::new();
    for key in ["file_scopes", "scopes", "paths"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    scoped.insert(p.trim_start_matches("./").to_string());
                }
            }
        }
    }
    for tag in tags {
        if let Some(p) = tag
            .strip_prefix("scope:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            scoped.insert(p.trim_start_matches("./").to_string());
        }
    }
    scoped.into_iter().collect()
}

fn parse_task_row(n: Node, current_promoted_rev: Option<u64>) -> Option<TaskRow> {
    let status = n
        .tags
        .iter()
        .find_map(|t| t.strip_prefix("status:").map(str::trim))
        .or_else(|| n.body.get("status").and_then(Value::as_str).map(str::trim))
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_active = !matches!(
        status.as_str(),
        "done" | "cancelled" | "canceled" | "failed" | "deleted"
    );
    let promoted_rev = if status == "done" {
        n.body
            .get("dev_verified_cl")
            .and_then(parse_rev_value)
            .or_else(|| {
                n.body
                    .get("dev_verified")
                    .and_then(|d| d.get("build_cl"))
                    .and_then(parse_rev_value)
            })
            .or_else(|| n.body.get("promoted_rev").and_then(parse_rev_value))
            .or_else(|| {
                n.tags.iter().find_map(|t| {
                    t.strip_prefix("dev_verified:")?
                        .trim()
                        .parse::<u64>()
                        .ok()
                        .filter(|&r| r > 0)
                })
            })
            .or_else(|| {
                ["submitted_cl", "submitted_change"]
                    .into_iter()
                    .find_map(|k| n.body.get(k).and_then(parse_rev_value))
            })
            .filter(|&r| current_promoted_rev.is_none_or(|cur| r <= cur))
    } else {
        None
    };
    let binding_id = n
        .body
        .get("binding_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if !is_active && promoted_rev.is_none() && binding_id.is_none() {
        return None;
    }
    let promoted_at_ms = n
        .body
        .get("promoted_at_ms")
        .and_then(Value::as_i64)
        .or_else(|| n.body.get("updated_at_ms").and_then(Value::as_i64))
        .unwrap_or(n.updated_at);
    Some(TaskRow {
        task_id: n.id,
        binding_id,
        promoted_rev,
        promoted_at_ms,
        paths: extract_task_paths(&n.body, &n.tags),
        is_active,
    })
}

fn metric_is_up(m: &Value) -> bool {
    m.get("direction")
        .and_then(Value::as_str)
        .is_some_and(|d| d.trim().eq_ignore_ascii_case("up"))
}

fn classify_metric_json(m: &Value) -> (MetricCheck, bool, bool) {
    let val = m.get("value").and_then(Value::as_f64).unwrap_or(0.0);
    let baseline = m.get("baseline").and_then(Value::as_f64);
    let target = m.get("target").and_then(Value::as_f64);
    let up = metric_is_up(m);
    let check = match (baseline, target) {
        (Some(lim), tgt) => {
            let breached = if up { val < lim } else { val > lim };
            if breached {
                MetricCheck::OverLimit
            } else {
                let at_goal = match tgt {
                    Some(g) => {
                        if up {
                            val >= g
                        } else {
                            val <= g
                        }
                    }
                    None => !up && lim == 0.0 && val <= 0.0,
                };
                if at_goal {
                    MetricCheck::AtGoal
                } else {
                    MetricCheck::WithinLimit
                }
            }
        }
        (None, Some(g)) => {
            let missed = if up { val < g } else { val > g };
            if missed {
                MetricCheck::AboveGoal
            } else {
                MetricCheck::AtGoal
            }
        }
        (None, None) => MetricCheck::Observed,
    };
    let goal_gap = target.is_some_and(|g| if up { val < g } else { val > g })
        && check != MetricCheck::OverLimit;
    let active_debt_cap = baseline.is_some_and(|lim| {
        if up {
            val >= lim && target.is_some_and(|g| val < g)
        } else {
            lim > 0.0 && val <= lim && target.map_or(val > 0.0, |g| val > g)
        }
    });
    (check, goal_gap, active_debt_cap)
}

fn label_mentions_gate(label: &str, gid: &str) -> bool {
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut rest = label;
        while let Some(s) = rest.find(open) {
            let after = &rest[s + 1..];
            let Some(e) = after.find(close) else {
                break;
            };
            if after[..e]
                .split(|c: char| matches!(c, '/' | ',' | ';' | '|') || c.is_ascii_whitespace())
                .any(|tok| !tok.is_empty() && tok.eq_ignore_ascii_case(gid))
            {
                return true;
            }
            rest = &after[e + 1..];
        }
    }
    false
}

fn infer_baseline_capped_json(
    v: &Value,
    last_status: &str,
    has_binding: bool,
    metrics: &[Value],
    ratchet_ok: bool,
) -> bool {
    if v.get("baseline_capped").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if has_binding {
        return false;
    }
    let is_raw_fail = last_status.trim().eq_ignore_ascii_case("fail");
    let sev = v
        .get("severity")
        .and_then(Value::as_str)
        .unwrap_or("warning")
        .trim();
    let gid = v
        .get("gate_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !gid.is_empty() {
        let matched: Vec<&Value> = metrics
            .iter()
            .filter(|m| {
                let id = m.get("id").and_then(Value::as_str).unwrap_or("").trim();
                let label = m.get("label").and_then(Value::as_str).unwrap_or("");
                id.eq_ignore_ascii_case(gid) || label_mentions_gate(label, gid)
            })
            .collect();
        if !matched.is_empty() {
            let all_within = matched
                .iter()
                .all(|m| classify_metric_json(m).0 != MetricCheck::OverLimit);
            let any_debt_cap = matched.iter().any(|m| classify_metric_json(m).2);
            if !all_within || !any_debt_cap {
                return false;
            }
            return if sev.eq_ignore_ascii_case("error") {
                matched
                    .iter()
                    .all(|m| m.get("baseline").and_then(Value::as_f64).is_some())
                    && (!is_raw_fail || !ratchet_ok)
            } else {
                true
            };
        }
    }
    gid.is_empty()
        && sev.eq_ignore_ascii_case("warning")
        && ratchet_ok
        && !is_raw_fail
        && !metrics.is_empty()
        && metrics
            .iter()
            .all(|m| m.get("baseline").and_then(Value::as_f64).is_some())
        && metrics.iter().any(|m| classify_metric_json(m).2)
}

fn task_promoted_after(
    task: &TaskRow,
    snap_run_ms: Option<i64>,
    snap_promoted_rev: Option<u64>,
) -> bool {
    let Some(rev) = task.promoted_rev else {
        return false;
    };
    if let Some(last_rev) = snap_promoted_rev.filter(|&r| r > 0) {
        return rev > last_rev;
    }
    snap_run_ms.is_some_and(|run_ms| task.promoted_at_ms > run_ms)
}

fn binding_disposition(
    b: &BindingRow,
    snap_run_ms: Option<i64>,
    snap_promoted_rev: Option<u64>,
    ctx: &PolicyContext,
    now_ms: i64,
) -> Disposition {
    match b.triage_kind.as_str() {
        "accepted" => {
            let task_id = b.execution_id.clone().or_else(|| {
                ctx.tasks
                    .values()
                    .find(|t| t.binding_id.as_deref() == Some(b.id.as_str()))
                    .map(|t| t.task_id.clone())
            });
            if let Some(ref tid) = task_id {
                if let Some(task) = ctx.tasks.get(tid) {
                    if task.is_active && !b.terminal {
                        return Disposition::Fixing(task_id);
                    }
                    if task_promoted_after(task, snap_run_ms, snap_promoted_rev) {
                        return Disposition::Fixing(task_id);
                    }
                    return Disposition::Unhandled;
                }
            }
            if !b.terminal {
                Disposition::Fixing(task_id)
            } else {
                Disposition::Unhandled
            }
        }
        "deferred" => {
            if b.terminal {
                Disposition::Unhandled
            } else if b.deferred_until_ms.is_none_or(|u| u > now_ms) {
                Disposition::Snoozed
            } else {
                Disposition::Unhandled
            }
        }
        "rejected" => Disposition::Dismissed,
        _ => Disposition::Unhandled,
    }
}

fn detect_fix_promoted(
    suite_id: &str,
    snap_run_ms: Option<i64>,
    snap_promoted_rev: Option<u64>,
    ctx: &PolicyContext,
) -> (bool, Option<i64>) {
    if snap_run_ms.is_none() {
        return (false, None);
    }
    let source = format!("health:{suite_id}");
    let mut accepted_bids = BTreeSet::new();
    let mut linked = BTreeSet::new();
    for (bid, b) in &ctx.bindings {
        if b.source_name == source && b.triage_kind == "accepted" {
            accepted_bids.insert(bid.as_str());
            if let Some(ref tid) = b.execution_id {
                linked.insert(tid.clone());
            }
        }
    }
    for task in ctx.tasks.values() {
        if let Some(ref bid) = task.binding_id {
            if accepted_bids.contains(bid.as_str()) {
                linked.insert(task.task_id.clone());
            }
        }
    }
    let mut latest_ms: Option<i64> = None;
    for tid in linked {
        if let Some(task) = ctx.tasks.get(&tid) {
            if task_promoted_after(task, snap_run_ms, snap_promoted_rev) {
                latest_ms =
                    Some(latest_ms.map_or(task.promoted_at_ms, |m| m.max(task.promoted_at_ms)));
            }
        }
    }
    (latest_ms.is_some(), latest_ms)
}

fn parse_cron_bits(field: &str, min: u32, max: u32, fold_seven: bool) -> Option<u64> {
    let mut bits = 0u64;
    for part in field.split(',') {
        let part = part.trim();
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => (r.trim(), s.trim().parse::<u32>().ok().filter(|&n| n >= 1)?),
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let (s, e) = (a.trim().parse::<u32>().ok()?, b.trim().parse::<u32>().ok()?);
            if s < min || e > max || s > e {
                return None;
            }
            (s, e)
        } else {
            let v = range_part
                .parse::<u32>()
                .ok()
                .filter(|&v| v >= min && v <= max)?;
            (v, v)
        };
        let mut cur = start;
        while cur <= end {
            bits |= 1u64 << (if fold_seven && cur == 7 { 0 } else { cur });
            cur = match cur.checked_add(step) {
                Some(n) => n,
                None => break,
            };
        }
    }
    (bits != 0).then_some(bits)
}

fn next_cron_mask_ms(masks: (u64, u64, u64, u64, u64), anchor_ms: i64) -> Option<i64> {
    let (mins, hours, doms, months, dows) = masks;
    let start_min = anchor_ms.div_euclid(MINUTE_MS).checked_add(1)?;
    let start_day = start_min.div_euclid(1_440);
    for offset in 0..=(5 * 366i64) {
        let day = start_day.checked_add(offset)?;
        let dt = Utc
            .timestamp_millis_opt(day.checked_mul(DAY_MS)?)
            .single()?;
        if (months & (1u64 << dt.month())) == 0
            || (doms & (1u64 << dt.day())) == 0
            || (dows & (1u64 << dt.weekday().num_days_from_sunday())) == 0
        {
            continue;
        }
        let min_of_day = if offset == 0 {
            start_min.rem_euclid(1_440) as u32
        } else {
            0
        };
        for hour in (min_of_day / 60)..24 {
            if (hours & (1u64 << hour)) == 0 {
                continue;
            }
            let m0 = if hour == min_of_day / 60 {
                min_of_day % 60
            } else {
                0
            };
            let shifted = mins >> m0;
            if shifted != 0 {
                let minute = m0 + shifted.trailing_zeros();
                return Some(
                    day * DAY_MS + i64::from(hour) * HOUR_MS + i64::from(minute) * MINUTE_MS,
                );
            }
        }
    }
    None
}

fn parse_cron_masks(expr: &str) -> Option<(u64, u64, u64, u64, u64)> {
    let f: Vec<&str> = expr.split_whitespace().collect();
    if f.len() != 5 {
        return None;
    }
    Some((
        parse_cron_bits(f[0], 0, 59, false)?,
        parse_cron_bits(f[1], 0, 23, false)?,
        parse_cron_bits(f[2], 1, 31, false)?,
        parse_cron_bits(f[3], 1, 12, false)?,
        parse_cron_bits(f[4], 0, 7, true)?,
    ))
}

fn next_cron_after_ms(expr: &str, anchor_ms: i64) -> Option<i64> {
    next_cron_mask_ms(parse_cron_masks(expr)?, anchor_ms)
}

fn cron_interval_ms(expr: &str, anchor_ms: i64) -> Option<i64> {
    let masks = parse_cron_masks(expr)?;
    let t1 = next_cron_mask_ms(masks, anchor_ms)?;
    let t2 = next_cron_mask_ms(masks, t1)?;
    let steady = (t2 - t1).max(MINUTE_MS);
    let first_gap = (t1 - anchor_ms.div_euclid(MINUTE_MS) * MINUTE_MS).max(MINUTE_MS);
    Some(steady.max(first_gap))
}

fn compile_globset(trigger_paths: &[String]) -> Option<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    let mut added = false;
    for pat in trigger_paths {
        let t = pat.trim();
        if !t.is_empty() {
            if let Ok(g) = Glob::new(t) {
                builder.add(g);
                added = true;
            }
        }
    }
    added.then(|| builder.build().ok()).flatten()
}

fn globset_matches(gs: &GlobSet, raw: &str) -> bool {
    let norm = raw.trim().trim_start_matches("./");
    if norm.is_empty() {
        return false;
    }
    if gs.is_match(norm) {
        return true;
    }
    norm.strip_suffix('/')
        .filter(|d| !d.is_empty())
        .is_some_and(|d| gs.is_match(format!("{d}/__match__")))
}

fn resolve_last_relevant(
    trigger_paths: &[String],
    raw_snap: Option<&Value>,
    ctx: &PolicyContext,
) -> (Option<u64>, Option<i64>) {
    let Some(gs) = compile_globset(trigger_paths) else {
        return (None, None);
    };
    let mut best_rev = raw_snap
        .and_then(|s| s.get("last_relevant_rev"))
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    let mut best_at = raw_snap
        .and_then(|s| s.get("last_relevant_at_ms"))
        .and_then(Value::as_i64);
    for task in ctx.tasks.values() {
        let Some(rev) = task.promoted_rev else {
            continue;
        };
        if ctx.current_promoted_rev.is_some_and(|cur| rev > cur) {
            continue;
        }
        if !task.paths.iter().any(|p| globset_matches(&gs, p)) {
            continue;
        }
        match best_rev {
            None => {
                best_rev = Some(rev);
                best_at = Some(task.promoted_at_ms);
            }
            Some(cur) if rev > cur => {
                best_rev = Some(rev);
                best_at = Some(task.promoted_at_ms);
            }
            Some(cur) if rev == cur => {
                best_at = Some(best_at.map_or(task.promoted_at_ms, |t| t.max(task.promoted_at_ms)));
            }
            _ => {}
        }
    }
    (best_rev, best_at)
}

fn format_compact_duration(ms: i64) -> String {
    let clamped = ms.max(0);
    if clamped < MINUTE_MS {
        return format!("{}s", clamped / 1_000);
    }
    if clamped < HOUR_MS {
        return format!("{}m", clamped / MINUTE_MS);
    }
    if clamped < DAY_MS {
        let hrs = clamped / HOUR_MS;
        let rem_mins = (clamped % HOUR_MS) / MINUTE_MS;
        if hrs < 6 && rem_mins > 0 {
            return format!("{hrs}h {rem_mins}m");
        }
        return format!("{hrs}h");
    }
    format!("{}d", clamped / DAY_MS)
}

fn min_opt(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn freshness_json(
    state: &str,
    label: String,
    detail: String,
    next_due_at_ms: Option<i64>,
    last_relevant_rev: Option<u64>,
    fix_promoted_since_run: bool,
) -> Value {
    let mut m = Map::new();
    m.insert("state".into(), json!(state));
    m.insert("label".into(), json!(label));
    m.insert("detail".into(), json!(detail));
    if let Some(due) = next_due_at_ms {
        m.insert("next_due_at_ms".into(), json!(due));
    }
    if let Some(rel) = last_relevant_rev {
        m.insert("last_relevant_rev".into(), json!(rel));
    }
    m.insert(
        "fix_promoted_since_run".into(),
        json!(fix_promoted_since_run),
    );
    Value::Object(m)
}

fn format_current_path_copy(
    last_rev: Option<u64>,
    cur_rev: Option<u64>,
    behind_relevant: Option<u64>,
    fix_promoted: bool,
    age_text: &str,
) -> (String, String) {
    if fix_promoted {
        return (
            "Fix landed · re-checking".into(),
            format!("Linked fix promoted; targeted re-check scheduled (last run {age_text} ago)."),
        );
    }
    if let Some(rel) = behind_relevant {
        return (
            format!("Current · @{rel} pending"),
            format!("Matching path promoted at @{rel}; within 5m post-promote grace window."),
        );
    }
    match (last_rev, cur_rev) {
        (Some(last), Some(cur)) if cur > last => (
            format!("Current · no matching changes since @{last}"),
            format!(
                "No watched paths changed between @{last} and @{cur} (last run {age_text} ago)."
            ),
        ),
        (Some(last), _) => (
            format!("Current · @{last}"),
            format!("Checked at @{last} ({age_text} ago)."),
        ),
        (None, _) => (
            format!("Current · {age_text} ago"),
            format!("No unchecked watched-path promotions (last run {age_text} ago)."),
        ),
    }
}

struct FreshnessParams<'a> {
    configured: bool,
    enabled: bool,
    schedule_cron: Option<&'a str>,
    trigger_paths: &'a [String],
    last_run_at_ms: Option<i64>,
    last_promoted_rev: Option<u64>,
    current_promoted_rev: Option<u64>,
    last_relevant_rev: Option<u64>,
    last_relevant_at_ms: Option<i64>,
    fix_promoted: bool,
    fix_promoted_at_ms: Option<i64>,
    now_ms: i64,
}

fn project_freshness_json(p: &FreshnessParams<'_>) -> Value {
    let FreshnessParams {
        configured,
        enabled,
        schedule_cron,
        trigger_paths,
        last_run_at_ms,
        last_promoted_rev,
        current_promoted_rev,
        last_relevant_rev,
        last_relevant_at_ms,
        fix_promoted,
        fix_promoted_at_ms,
        now_ms,
    } = *p;
    if !configured {
        return freshness_json(
            "retired",
            "Retired".into(),
            "Suite is no longer configured; snapshot retained until archived.".into(),
            None,
            None,
            false,
        );
    }
    if !enabled {
        return freshness_json(
            "disabled",
            "Disabled".into(),
            "Suite is disabled in configuration.".into(),
            None,
            None,
            false,
        );
    }
    let cron = schedule_cron.map(str::trim).filter(|s| !s.is_empty());
    let has_paths = trigger_paths.iter().any(|p| !p.trim().is_empty());
    let rel_rev = if has_paths {
        last_relevant_rev.filter(|&r| r > 0)
    } else {
        None
    };
    let Some(last_run_ms) = last_run_at_ms else {
        let next = cron.and_then(|c| next_cron_after_ms(c, now_ms));
        return freshness_json(
            "never_run",
            "Not run".into(),
            "Suite has not executed yet.".into(),
            next,
            rel_rev,
            false,
        );
    };

    let age_ms = (now_ms - last_run_ms).max(0);
    let age_text = format_compact_duration(age_ms);
    let recheck_due = fix_promoted
        .then(|| fix_promoted_at_ms.map(|t| t.saturating_add(POST_FIX_RECHECK_DEBOUNCE_MS)))
        .flatten();
    let cron_eval = cron.and_then(|expr| {
        let next = next_cron_after_ms(expr, last_run_ms)?;
        let interval = cron_interval_ms(expr, last_run_ms)?;
        let budget = MIN_CRON_FRESHNESS_BUDGET_MS.max(interval.saturating_mul(3) / 2);
        Some((next, budget, age_ms > budget))
    });
    let last_rev = last_promoted_rev.filter(|&r| r > 0);
    let cur_rev = current_promoted_rev.filter(|&r| r > 0);
    let behind_relevant = if has_paths {
        match (rel_rev, last_rev) {
            (Some(rel), Some(last)) if rel > last => Some(rel),
            (Some(rel), None) if last_relevant_at_ms.is_some_and(|t| t > last_run_ms) => Some(rel),
            _ => None,
        }
    } else {
        None
    };
    let (path_overdue, path_grace_due) = match behind_relevant {
        Some(_) => {
            let anchor = last_relevant_at_ms.unwrap_or(last_run_ms);
            (
                (now_ms - anchor).max(0) > PATH_FRESHNESS_GRACE_MS,
                Some(anchor.saturating_add(PATH_FRESHNESS_GRACE_MS)),
            )
        }
        None => (false, None),
    };
    let cron_next = cron_eval.map(|(n, _, _)| n);
    let cron_overdue = cron_eval.is_some_and(|(_, _, o)| o);
    let next_due = min_opt(recheck_due, min_opt(cron_next, path_grace_due));

    match (has_paths, cron.is_some()) {
        (false, true) => {
            if cron_overdue {
                let budget_text = cron_eval
                    .map(|(_, b, _)| format_compact_duration(b))
                    .unwrap_or_else(|| "schedule".into());
                freshness_json(
                    "stale",
                    format!("Stale · {age_text} ago"),
                    format!(
                        "Last run {age_text} ago (overdue past {budget_text} schedule window)."
                    ),
                    next_due,
                    None,
                    fix_promoted,
                )
            } else {
                let label = if fix_promoted {
                    "Fix landed · re-checking".into()
                } else if let Some(next) = cron_next {
                    if next > now_ms {
                        format!(
                            "{} ago · next {}",
                            age_text,
                            format_compact_duration(next - now_ms)
                        )
                    } else {
                        format!("{age_text} ago · due now")
                    }
                } else {
                    format!("{age_text} ago")
                };
                let detail = if fix_promoted {
                    format!(
                        "Linked fix promoted; targeted re-check scheduled (last run {age_text} ago)."
                    )
                } else {
                    format!("On schedule; last run {age_text} ago.")
                };
                freshness_json("scheduled_ok", label, detail, next_due, None, fix_promoted)
            }
        }
        (true, false) => {
            if let (true, Some(rel)) = (path_overdue, behind_relevant) {
                freshness_json(
                    "stale",
                    format!("Stale · behind @{rel}"),
                    format!(
                        "Matching path promoted at @{rel} over 5m ago (last run {age_text} ago)."
                    ),
                    next_due,
                    rel_rev,
                    fix_promoted,
                )
            } else {
                let (label, detail) = format_current_path_copy(
                    last_rev,
                    cur_rev,
                    behind_relevant,
                    fix_promoted,
                    &age_text,
                );
                freshness_json("current", label, detail, next_due, rel_rev, fix_promoted)
            }
        }
        (true, true) => {
            if path_overdue || cron_overdue {
                let (label, detail) = match (path_overdue, behind_relevant, cron_overdue) {
                    (true, Some(rel), true) => (
                        format!("Stale · behind @{rel}"),
                        format!(
                            "Matching path promoted at @{rel} over 5m ago and schedule overdue (last run {age_text} ago)."
                        ),
                    ),
                    (true, Some(rel), false) => (
                        format!("Stale · behind @{rel}"),
                        format!(
                            "Matching path promoted at @{rel} over 5m ago (last run {age_text} ago)."
                        ),
                    ),
                    _ => (
                        format!("Stale · {age_text} ago"),
                        format!("Schedule overdue (last run {age_text} ago)."),
                    ),
                };
                freshness_json("stale", label, detail, next_due, rel_rev, fix_promoted)
            } else {
                let (label, detail) = format_current_path_copy(
                    last_rev,
                    cur_rev,
                    behind_relevant,
                    fix_promoted,
                    &age_text,
                );
                freshness_json("current", label, detail, next_due, rel_rev, fix_promoted)
            }
        }
        (false, false) => {
            let (label, detail) = if fix_promoted {
                (
                    "Fix landed · re-checking".into(),
                    format!(
                        "Linked fix promoted; targeted re-check scheduled (last run {age_text} ago)."
                    ),
                )
            } else {
                (
                    format!("Current · {age_text} ago"),
                    format!("Manual suite; last run {age_text} ago."),
                )
            };
            freshness_json("current", label, detail, next_due, None, fix_promoted)
        }
    }
}

fn enrich_suite(suite: &mut Map<String, Value>, ctx: &PolicyContext, now_ms: i64) {
    let suite_id = suite
        .get("suite_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let gate = suite
        .get("gate")
        .and_then(Value::as_str)
        .unwrap_or("triage")
        .trim()
        .to_ascii_lowercase();
    let configured = suite
        .get("configured")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let enabled = suite
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let schedule_cron = suite
        .get("schedule_cron")
        .and_then(Value::as_str)
        .map(str::to_string);
    let trigger_paths: Vec<String> = suite
        .get("trigger_paths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let has_ratchet_file = suite
        .get("ratchet_file")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let last_run_at_ms = suite.get("last_run_at_ms").and_then(Value::as_i64);
    let last_promoted_rev = suite
        .get("last_promoted_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    let raw_snap = ctx.snapshots.get(&suite_id);

    let (last_relevant_rev, last_relevant_at_ms) = if configured {
        resolve_last_relevant(&trigger_paths, raw_snap, ctx)
    } else {
        (None, None)
    };
    let (fix_promoted, fix_promoted_at_ms) = if configured {
        detect_fix_promoted(&suite_id, last_run_at_ms, last_promoted_rev, ctx)
    } else {
        (false, None)
    };
    let freshness = project_freshness_json(&FreshnessParams {
        configured,
        enabled,
        schedule_cron: schedule_cron.as_deref(),
        trigger_paths: &trigger_paths,
        last_run_at_ms,
        last_promoted_rev,
        current_promoted_rev: ctx.current_promoted_rev,
        last_relevant_rev,
        last_relevant_at_ms,
        fix_promoted,
        fix_promoted_at_ms,
        now_ms,
    });

    if last_run_at_ms.is_none() {
        suite.insert("has_ratchet".into(), json!(has_ratchet_file));
        suite.insert("ratchet_ok".into(), json!(true));
        suite.insert("ratchet_failures".into(), json!([]));
        suite.insert("display_status".into(), json!("not_run"));
        suite.insert("freshness".into(), freshness);
        suite.insert("counts".into(), SuiteCounts::default().to_json());
        suite.insert("linked_tasks".into(), json!([]));
        return;
    }

    let metrics: Vec<Value> = suite
        .get("metrics")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let has_ratchet = has_ratchet_file
        || metrics
            .iter()
            .any(|m| m.get("baseline").and_then(Value::as_f64).is_some());
    let mut counts = SuiteCounts::default();
    let mut toward_goal = 0usize;
    for m in &metrics {
        let (state, gap, _) = classify_metric_json(m);
        match state {
            MetricCheck::OverLimit => counts.over_limit += 1,
            MetricCheck::WithinLimit => counts.within_limit += 1,
            MetricCheck::AboveGoal => counts.above_goal += 1,
            MetricCheck::AtGoal => counts.at_goal += 1,
            MetricCheck::Observed => {}
        }
        if gap {
            toward_goal += 1;
        }
    }

    let has_metric_failure_text = suite
        .get("ratchet_failures")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|f| f.contains("missing from HealthReport") || f.contains("regressed "))
        });
    let ratchet_ok = counts.over_limit == 0 && !has_metric_failure_text;
    if ratchet_ok {
        suite.insert("ratchet_failures".into(), json!([]));
    }

    let source = format!("health:{suite_id}");
    let mut fp_to_binding: BTreeMap<&str, &BindingRow> = BTreeMap::new();
    let mut ratchet_binding = raw_snap
        .and_then(|s| s.get("ratchet_binding_id"))
        .and_then(Value::as_str)
        .and_then(|bid| ctx.bindings.get(bid));
    for b in ctx.bindings.values() {
        if b.source_name != source {
            continue;
        }
        if ratchet_binding.is_none() && b.is_ratchet {
            ratchet_binding = Some(b);
        }
        for fp in &b.fingerprints {
            fp_to_binding.entry(fp.as_str()).or_insert(b);
        }
    }

    // Count across the full snapshot's `open_violations` (never truncated by the 12-item slim
    // preview) while annotating `baseline_capped` on the returned `open_violations` slice.
    let full_violations = raw_snap
        .and_then(|s| s.get("open_violations"))
        .and_then(Value::as_array)
        .or_else(|| suite.get("open_violations").and_then(Value::as_array));
    let mut linked_tasks = BTreeSet::new();
    let mut unhandled_infos = 0usize;
    let status_lc = suite
        .get("last_status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if let Some(vs) = full_violations {
        for v in vs {
            let fp = v.get("fingerprint").and_then(Value::as_str).unwrap_or("");
            let bound = v
                .get("binding_id")
                .and_then(Value::as_str)
                .and_then(|bid| ctx.bindings.get(bid))
                .or_else(|| fp_to_binding.get(fp).copied());
            if infer_baseline_capped_json(v, &status_lc, bound.is_some(), &metrics, ratchet_ok) {
                counts.baseline_capped += 1;
                continue;
            }
            let disp = bound.map_or(Disposition::Unhandled, |b| {
                binding_disposition(b, last_run_at_ms, last_promoted_rev, ctx, now_ms)
            });
            match disp {
                Disposition::Fixing(tid) => {
                    counts.fixing += 1;
                    if let Some(tid) = tid {
                        linked_tasks.insert(tid);
                    }
                }
                Disposition::Snoozed => counts.snoozed += 1,
                Disposition::Dismissed => counts.dismissed += 1,
                Disposition::Unhandled => {
                    let sev = v
                        .get("severity")
                        .and_then(Value::as_str)
                        .unwrap_or("warning")
                        .trim();
                    if sev.eq_ignore_ascii_case("error") {
                        counts.unhandled_errors += 1;
                    } else if sev.eq_ignore_ascii_case("info") {
                        unhandled_infos += 1;
                    } else {
                        counts.unhandled_warnings += 1;
                    }
                }
            }
        }
    }

    if let Some(out_vs) = suite
        .get_mut("open_violations")
        .and_then(Value::as_array_mut)
    {
        for v in out_vs {
            let fp = v.get("fingerprint").and_then(Value::as_str).unwrap_or("");
            let is_bound = v
                .get("binding_id")
                .and_then(Value::as_str)
                .is_some_and(|bid| ctx.bindings.contains_key(bid))
                || fp_to_binding.contains_key(fp);
            let capped = infer_baseline_capped_json(v, &status_lc, is_bound, &metrics, ratchet_ok);
            if let Some(obj) = v.as_object_mut() {
                if capped {
                    obj.insert("baseline_capped".into(), Value::Bool(true));
                } else {
                    obj.remove("baseline_capped");
                }
            }
        }
    }

    let mut ratchet_breach_unhandled = !ratchet_ok;
    if !ratchet_ok {
        if let Some(rb) = ratchet_binding {
            match binding_disposition(rb, last_run_at_ms, last_promoted_rev, ctx, now_ms) {
                Disposition::Fixing(tid) => {
                    ratchet_breach_unhandled = false;
                    counts.fixing += 1;
                    if let Some(tid) = tid {
                        linked_tasks.insert(tid);
                    }
                }
                Disposition::Snoozed => {
                    ratchet_breach_unhandled = false;
                    counts.snoozed += 1;
                }
                Disposition::Dismissed => {
                    ratchet_breach_unhandled = false;
                    counts.dismissed += 1;
                }
                Disposition::Unhandled => {}
            }
        }
    }

    let has_last_error = suite
        .get("last_error")
        .and_then(Value::as_str)
        .is_some_and(|e| !e.trim().is_empty());
    let is_exec_error = status_lc == "error" || has_last_error;
    let is_raw_fail = status_lc == "fail";
    let has_resolved_or_capped = counts.fixing > 0
        || counts.snoozed > 0
        || counts.dismissed > 0
        || counts.baseline_capped > 0;

    let display_status = match gate.as_str() {
        "blocking" => {
            if is_exec_error || is_raw_fail || !ratchet_ok || counts.unhandled_errors > 0 {
                "blocking_fail"
            } else if counts.unhandled_warnings > 0 {
                "advisory"
            } else {
                "passing"
            }
        }
        "advisory" => {
            if is_exec_error {
                "run_error"
            } else if ratchet_breach_unhandled
                || counts.unhandled_errors > 0
                || counts.unhandled_warnings > 0
                || unhandled_infos > 0
                || (is_raw_fail && !has_resolved_or_capped)
            {
                "advisory"
            } else {
                "passing"
            }
        }
        _ => {
            if is_exec_error {
                "run_error"
            } else if ratchet_breach_unhandled
                || counts.unhandled_errors > 0
                || (is_raw_fail && !has_resolved_or_capped)
            {
                "needs_triage"
            } else if counts.fixing > 0 {
                "fixing"
            } else if counts.unhandled_warnings > 0 {
                "advisory"
            } else {
                "passing"
            }
        }
    };

    if display_status == "passing" {
        let mut parts = Vec::new();
        if toward_goal > 0 {
            parts.push(format!("{toward_goal} toward goal"));
        }
        if counts.snoozed > 0 {
            parts.push(format!("{} snoozed", counts.snoozed));
        }
        if !parts.is_empty() {
            suite.insert("display_subtext".into(), json!(parts.join(" · ")));
        }
    }

    let linked: Vec<String> = linked_tasks.into_iter().collect();
    suite.insert("has_ratchet".into(), json!(has_ratchet));
    suite.insert("ratchet_ok".into(), json!(ratchet_ok));
    suite.insert("display_status".into(), json!(display_status));
    suite.insert("freshness".into(), freshness);
    suite.insert("counts".into(), counts.to_json());
    suite.insert("linked_tasks".into(), json!(linked));
}

/// Enriches a base health scorecard JSON object with `M1.3` severity, strict `ratchet_ok`,
/// orthogonal `counts`, `linked_tasks`, and schedule/path-aware `freshness`.
pub(crate) fn enrich_health_scorecard_json(
    mut base: Value,
    store: &Store,
    now_ms: i64,
) -> Result<Value, String> {
    let current_promoted_rev = base
        .get("current_promoted_rev")
        .and_then(Value::as_u64)
        .filter(|&r| r > 0);
    let ctx = load_policy_context(store, current_promoted_rev)?;
    if let Some(root) = base.as_object_mut() {
        root.insert("now_ms".into(), json!(now_ms));
        if let Some(suites) = root.get_mut("suites").and_then(Value::as_array_mut) {
            for s in suites {
                if let Some(obj) = s.as_object_mut() {
                    enrich_suite(obj, &ctx, now_ms);
                }
            }
        }
    }
    Ok(base)
}

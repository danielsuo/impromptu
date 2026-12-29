//! Caller-scoped, monotonic per-scope UI read markers over `impromptu_store`
//! (`specs/offline.md` §5.2 / M2.2).
//!
//! Rows live in the versioned `ui_read_markers` table keyed deterministically by
//! `(principal, scope_key)` via [`read_marker_row_pk`]. Writes are strictly
//! `TablePut` with `silent = true` (never emitting events or waking agents) and
//! clamp `last_read_seq = max(existing, incoming)` under bounded
//! `Precondition::TableVersion` CAS retries so stale or concurrent offline
//! replays never regress a newer watermark.

use impromptu_core::state::{
    canonical_caller_principal, compute_commit_request_hash, is_human_principal, is_store_principal,
    stamp_ops_for_caller, validate_id, validate_multi_user_principal, Caller, CommitError,
    CommitMeta, CommitOp, CommitResult, Filter, FilterOp, OrderBy, Precondition, SqlVal,
    StoreRecord, TableQuery, DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_core::store_table;
use impromptu_core::state::is_effective_multi_user_backend;
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const TABLE_UI_READ_MARKERS: &str = "ui_read_markers";
pub const MAX_READ_MARKER_SCOPE_KEY_BYTES: usize = 256;
/// Matches the UI's `MAX_TRACKED_THREADS (512) + MAX_TRACKED_CHANNELS (256)` cap.
pub const MAX_READ_MARKERS_PER_FEED: usize = 768;
const READ_MARKER_PRIORITY_CHUNK: usize = 200;
const MAX_READ_MARKER_CAS_RETRIES: usize = 8;

store_table! {
    #[derive(Default, Eq, Serialize, Deserialize)]
    pub struct UiReadMarker {
        table: "ui_read_markers",
        pk: id,
        versioned: true,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] principal: Text,
            #[serde(default)] scope_key: Text,
            #[serde(default)] last_read_seq: Int,
        },
        indexes: [
            idx_ui_read_markers_principal(principal),
        ],
    }
}

/// Ensures the `ui_read_markers` table exists in `store`.
pub fn ensure_read_marker_table(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_table(&UiReadMarker::SCHEMA)
}

/// Loads up to [`MAX_READ_MARKERS_PER_FEED`] newest read markers strictly owned by `principal`,
/// plus any missing `priority_scopes` (e.g. visible channels and current-page thread roots) when
/// the newest slice is saturated. Returns an empty map cleanly when `ui_read_markers` is not yet
/// registered (never calling `ensure_table` on a read path).
pub fn read_markers_for_principal(
    store: &dyn StoreBackend,
    principal: &str,
    priority_scopes: &[String],
) -> Result<BTreeMap<String, i64>, String> {
    let Ok(norm) = canonical_caller_principal(principal) else {
        return Ok(BTreeMap::new());
    };
    if norm.is_empty() || is_store_principal(&norm) {
        return Ok(BTreeMap::new());
    }
    let q = TableQuery::where_eq("principal", SqlVal::Text(norm.clone()))
        .order_by(OrderBy::desc("last_read_seq"))
        .limit(MAX_READ_MARKERS_PER_FEED);
    let rows = store.try_table_query::<UiReadMarker>(q)?;
    let saturated = rows.len() >= MAX_READ_MARKERS_PER_FEED;
    let mut out = BTreeMap::new();
    let ingest = |out: &mut BTreeMap<String, i64>, batch: Vec<UiReadMarker>| {
        for row in batch {
            if row.principal != norm || row.last_read_seq < 0 || row.scope_key.is_empty() {
                continue;
            }
            out.entry(row.scope_key)
                .and_modify(|cur| *cur = (*cur).max(row.last_read_seq))
                .or_insert(row.last_read_seq);
        }
    };
    ingest(&mut out, rows);
    if saturated && !priority_scopes.is_empty() {
        let mut seen = BTreeSet::new();
        let missing_pks: Vec<SqlVal> = priority_scopes
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !out.contains_key(*s) && seen.insert(*s))
            .take(MAX_READ_MARKERS_PER_FEED)
            .map(|s| SqlVal::Text(read_marker_row_pk(&norm, s)))
            .collect();
        for chunk in missing_pks.chunks(READ_MARKER_PRIORITY_CHUNK) {
            let pq = TableQuery::new()
                .filter(Filter { column: "id".into(), op: FilterOp::In(chunk.to_vec()) })
                .limit(chunk.len());
            ingest(&mut out, store.try_table_query::<UiReadMarker>(pq)?);
        }
    }
    Ok(out)
}

fn is_read_markers_table_name(table: &str) -> bool {
    table.trim().eq_ignore_ascii_case(TABLE_UI_READ_MARKERS)
}

/// Returns `true` if any op in `ops` targets `ui_read_markers`.
pub fn ops_touch_read_markers(ops: &[CommitOp]) -> bool {
    ops.iter().any(|op| match op {
        CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } => is_read_markers_table_name(table),
        _ => false,
    })
}

/// Validates and trims a read-marker `scope_key` (e.g. `main`, `channel:imp::flywheel`,
/// `thread:msg-...`).
pub fn validate_read_marker_scope_key(raw: &str) -> Result<String, String> {
    let clean = validate_id("scope_key", raw)?;
    if clean.len() > MAX_READ_MARKER_SCOPE_KEY_BYTES {
        return Err(format!("scope_key exceeds {MAX_READ_MARKER_SCOPE_KEY_BYTES} bytes"));
    }
    if clean.chars().any(char::is_control) {
        return Err("scope_key must not contain control characters".into());
    }
    Ok(clean.to_string())
}

/// Deterministic, collision-free primary key for `(principal, scope_key)`.
pub fn read_marker_row_pk(principal: &str, scope_key: &str) -> String {
    format!("rm:{}:{principal}:{scope_key}", principal.len())
}

/// Parses a primary key produced by [`read_marker_row_pk`] back into `(principal, scope_key)`.
pub fn parse_read_marker_row_pk(pk: &str) -> Option<(String, String)> {
    let rest = pk.strip_prefix("rm:")?;
    let (len_s, after_len) = rest.split_once(':')?;
    let p_len: usize = len_s.parse().ok()?;
    if p_len == 0 || !after_len.is_char_boundary(p_len) {
        return None;
    }
    let (principal, after_p) = after_len.split_at(p_len);
    let scope_key = after_p.strip_prefix(':')?;
    if scope_key.is_empty() || read_marker_row_pk(principal, scope_key) != pk {
        return None;
    }
    Some((principal.to_string(), scope_key.to_string()))
}

fn sql_text<'a>(
    map: &'a BTreeMap<String, SqlVal>,
    col: &str,
) -> Result<Option<&'a str>, CommitError> {
    match map.get(col) {
        None | Some(SqlVal::Null) => Ok(None),
        Some(SqlVal::Text(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(CommitError::Validation(format!("column '{col}' must be text"))),
    }
}

fn sql_int(map: &BTreeMap<String, SqlVal>, col: &str) -> Result<Option<i64>, CommitError> {
    match map.get(col) {
        None | Some(SqlVal::Null) => Ok(None),
        Some(SqlVal::Int(n)) => Ok(Some(*n)),
        Some(_) => Err(CommitError::Validation(format!("column '{col}' must be integer"))),
    }
}

fn check_allowed_columns(values: &BTreeMap<String, SqlVal>) -> Result<(), CommitError> {
    for col in values.keys() {
        if !matches!(col.as_str(), "id" | "principal" | "scope_key" | "last_read_seq") {
            return Err(CommitError::Validation(format!(
                "unknown ui_read_markers column '{col}'"
            )));
        }
    }
    Ok(())
}

fn check_pk_owner(
    pk: &SqlVal,
    caller: &str,
    is_allowed: impl Fn(&str) -> bool,
) -> Result<(), CommitError> {
    if let SqlVal::Text(pk_str) = pk {
        if let Some((pk_principal, _)) = parse_read_marker_row_pk(pk_str) {
            if !is_allowed(&pk_principal) {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: caller '{caller}' cannot modify read marker for '{pk_principal}'"
                )));
            }
        }
    }
    Ok(())
}

fn parse_non_negative_seq(values: &BTreeMap<String, SqlVal>) -> Result<i64, CommitError> {
    let seq = sql_int(values, "last_read_seq")?
        .ok_or_else(|| CommitError::Validation("last_read_seq is required".into()))?;
    if seq < 0 {
        return Err(CommitError::Validation("last_read_seq must be >= 0".into()));
    }
    Ok(seq)
}

/// Purely validates and canonicalizes `ui_read_markers` ops submitted through `/api/commit`
/// *before* `Store::lookup_commit_dedupe`, enforcing caller ownership, deterministic PKs,
/// non-negative `last_read_seq`, `TablePut`-only semantics, and `silent = true`.
///
/// Monotonic clamping against existing rows is intentionally deferred to
/// [`commit_with_monotonic_read_markers`] so `client_op_id` request hashes stay anchored to
/// the caller's incoming payload even after newer watermarks advance the row.
pub fn validate_and_normalize_read_marker_commit_ops(
    caller: &Caller,
    allowed_principals: &[String],
    ops: &mut [CommitOp],
) -> Result<(), CommitError> {
    if !ops_touch_read_markers(ops) {
        return Ok(());
    }
    let is_allowed = |candidate: &str| {
        let Ok(norm) = canonical_caller_principal(candidate) else {
            return false;
        };
        !norm.is_empty()
            && !is_store_principal(&norm)
            && allowed_principals
                .iter()
                .any(|a| canonical_caller_principal(a).is_ok_and(|an| an == norm))
    };

    validate_and_normalize_read_marker_commit_ops_with(caller, is_allowed, ops)
}

fn validate_and_normalize_read_marker_commit_ops_with(
    caller: &Caller,
    is_allowed: impl Fn(&str) -> bool + Copy,
    ops: &mut [CommitOp],
) -> Result<(), CommitError> {
    for op in ops.iter_mut() {
        match op {
            CommitOp::TablePatch { table, pk, .. } if is_read_markers_table_name(table) => {
                check_pk_owner(pk, &caller.principal, is_allowed)?;
                return Err(CommitError::Validation(
                    "ui_read_markers rows must be updated via TablePut".into(),
                ));
            }
            CommitOp::TableDelete { table, pk, .. } if is_read_markers_table_name(table) => {
                check_pk_owner(pk, &caller.principal, is_allowed)?;
                return Err(CommitError::Validation(
                    "ui_read_markers rows are monotonic and cannot be deleted".into(),
                ));
            }
            CommitOp::TablePut { table, pk, values, silent, .. }
                if is_read_markers_table_name(table) =>
            {
                *table = TABLE_UI_READ_MARKERS.into();
                check_allowed_columns(values)?;
                let raw_principal = sql_text(values, "principal")?.unwrap_or(&caller.principal);
                let principal =
                    canonical_caller_principal(raw_principal).map_err(CommitError::Validation)?;
                if !is_allowed(&principal) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot update read marker for '{principal}'",
                        caller.principal
                    )));
                }
                check_pk_owner(pk, &caller.principal, is_allowed)?;
                let raw_scope = sql_text(values, "scope_key")?
                    .ok_or_else(|| CommitError::Validation("scope_key is required".into()))?;
                let scope_key =
                    validate_read_marker_scope_key(raw_scope).map_err(CommitError::Validation)?;
                let last_read_seq = parse_non_negative_seq(values)?;
                let expected_pk = read_marker_row_pk(&principal, &scope_key);
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation("ui_read_markers pk must be text".into()));
                };
                if pk_str != &expected_pk {
                    return Err(CommitError::Validation(
                        "ui_read_markers pk does not match (principal, scope_key)".into(),
                    ));
                }
                if let Some(id_col) = sql_text(values, "id")? {
                    if id_col != expected_pk {
                        return Err(CommitError::Validation(
                            "ui_read_markers id does not match (principal, scope_key)".into(),
                        ));
                    }
                }
                values.clear();
                values.insert("id".into(), SqlVal::Text(expected_pk));
                values.insert("principal".into(), SqlVal::Text(principal));
                values.insert("scope_key".into(), SqlVal::Text(scope_key));
                values.insert("last_read_seq".into(), SqlVal::Int(last_read_seq));
                *silent = true;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Mode-aware normalization and validation of `ui_read_markers` ops matching
/// [`validate_read_marker_before_commit_with_mode`]'s caller-ownership rules.
pub(crate) fn validate_and_normalize_read_marker_ops_with_mode(
    caller: &Caller,
    multi_user: bool,
    ops: &mut [CommitOp],
) -> Result<(), CommitError> {
    if !ops_touch_read_markers(ops) {
        return Ok(());
    }
    let caller_norm = if multi_user {
        validate_multi_user_principal("caller", &caller.principal)?
    } else {
        canonical_caller_principal(&caller.principal).map_err(CommitError::PermissionDenied)?
    };
    let is_allowed = |candidate: &str| {
        let Ok(norm) = canonical_caller_principal(candidate) else {
            return false;
        };
        if norm.is_empty() || is_store_principal(&norm) {
            return false;
        }
        if multi_user && norm.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return false;
        }
        if is_store_principal(&caller_norm) {
            true
        } else if !multi_user && caller_norm == DEFAULT_HUMAN_PRINCIPAL {
            is_human_principal(&norm)
        } else {
            norm == caller_norm
        }
    };
    validate_and_normalize_read_marker_commit_ops_with(caller, is_allowed, ops)
}

/// Monotonically clamps every `ui_read_markers` `TablePut` in `ops` to `max(existing, incoming)`
/// via bounded `table:ui_read_markers?pk=<val>` `StateFn` point lookups so `BeforeStateRecorder`
/// records `Precondition::TableVersion` without full-table scans.
pub(crate) async fn clamp_read_marker_ops_with_state(
    state: &impromptu_core::StateFn,
    ops: &mut [CommitOp],
) -> Result<(), CommitError> {
    let mut seen: BTreeMap<String, i64> = BTreeMap::new();
    for op in ops.iter_mut() {
        let CommitOp::TablePut { table, pk, values, silent, .. } = op else {
            continue;
        };
        if !is_read_markers_table_name(table) {
            continue;
        }
        let SqlVal::Text(pk_str) = pk else {
            return Err(CommitError::Validation("ui_read_markers pk must be text".into()));
        };
        let incoming = parse_non_negative_seq(values)?;
        let cur_max = if let Some(&prev) = seen.get(pk_str) {
            prev
        } else {
            read_existing_read_marker_seq(state, pk_str).await?
        };
        let clamped = cur_max.max(incoming);
        seen.insert(pk_str.clone(), clamped);
        values.insert("last_read_seq".into(), SqlVal::Int(clamped));
        *silent = true;
    }
    Ok(())
}

/// Verifies every `ui_read_markers` `TablePut` in `ops` is non-regressing against existing rows
/// via bounded `table:ui_read_markers?pk=<val>` `StateFn` point lookups.
pub(crate) async fn verify_read_marker_monotonic_with_state(
    state: &impromptu_core::StateFn,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    let mut seen: BTreeMap<String, i64> = BTreeMap::new();
    for op in ops {
        let CommitOp::TablePut { table, pk, values, .. } = op else {
            continue;
        };
        if !is_read_markers_table_name(table) {
            continue;
        }
        let SqlVal::Text(pk_str) = pk else {
            return Err(CommitError::Validation("ui_read_markers pk must be text".into()));
        };
        let incoming = parse_non_negative_seq(values)?;
        let cur_max = if let Some(&prev) = seen.get(pk_str) {
            prev
        } else {
            read_existing_read_marker_seq(state, pk_str).await?
        };
        if incoming < cur_max {
            return Err(CommitError::PreconditionFailed(format!(
                "ui_read_markers '{pk_str}' cannot regress last_read_seq from {cur_max} to {incoming}"
            )));
        }
        seen.insert(pk_str.clone(), incoming);
    }
    Ok(())
}

async fn read_existing_read_marker_seq(
    state: &impromptu_core::StateFn,
    pk: &str,
) -> Result<i64, CommitError> {
    let Some(row) =
        crate::commit_policy::read_table_row_by_pk(state, TABLE_UI_READ_MARKERS, pk).await?
    else {
        return Ok(0);
    };
    row.get("last_read_seq").and_then(serde_json::Value::as_i64).ok_or_else(|| {
        CommitError::Backend(format!(
            "ui_read_markers row '{pk}' missing integer last_read_seq"
        ))
    })
}

/// Pure `store.commit.before` guard enforcing `ui_read_markers` invariants on all Store commit
/// paths (including non-HTTP callers such as the agent `commit` tool).
pub fn validate_read_marker_before_commit(
    caller: &str,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    validate_read_marker_before_commit_with_mode(caller, ops, false)
}

/// Mode-aware variant of [`validate_read_marker_before_commit`] that disables the legacy
/// `SingleUser` `DEFAULT_HUMAN_PRINCIPAL` widening when `multi_user` is `true`.
pub fn validate_read_marker_before_commit_with_mode(
    caller: &str,
    ops: &[CommitOp],
    multi_user: bool,
) -> Result<(), CommitError> {
    if !ops_touch_read_markers(ops) {
        return Ok(());
    }
    let caller_norm = if multi_user {
        validate_multi_user_principal("caller", caller)?
    } else {
        canonical_caller_principal(caller).map_err(CommitError::PermissionDenied)?
    };
    let is_allowed = |candidate: &str| {
        let Ok(norm) = canonical_caller_principal(candidate) else {
            return false;
        };
        if is_store_principal(&norm) {
            return false;
        }
        if multi_user && norm.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return false;
        }
        if is_store_principal(&caller_norm) {
            true
        } else if !multi_user && caller_norm == DEFAULT_HUMAN_PRINCIPAL {
            // Single-user default UI human session may write its resolved `human:<viewer>` alias
            // (narrowed further by HTTP `allowed_principals` in `/api/commit`).
            is_human_principal(&norm)
        } else {
            norm == caller_norm
        }
    };

    for op in ops {
        match op {
            CommitOp::TablePatch { table, pk, .. } if is_read_markers_table_name(table) => {
                check_pk_owner(pk, &caller_norm, is_allowed)?;
                return Err(CommitError::Validation(
                    "ui_read_markers rows must be updated via TablePut".into(),
                ));
            }
            CommitOp::TableDelete { table, pk, .. } if is_read_markers_table_name(table) => {
                check_pk_owner(pk, &caller_norm, is_allowed)?;
                return Err(CommitError::Validation(
                    "ui_read_markers rows are monotonic and cannot be deleted".into(),
                ));
            }
            CommitOp::TablePut { table, pk, values, silent, .. }
                if is_read_markers_table_name(table) =>
            {
                if !*silent {
                    return Err(CommitError::Validation(
                        "ui_read_markers writes must set silent = true".into(),
                    ));
                }
                check_allowed_columns(values)?;
                let raw_principal = sql_text(values, "principal")?
                    .ok_or_else(|| CommitError::Validation("principal is required".into()))?;
                let principal =
                    canonical_caller_principal(raw_principal).map_err(CommitError::Validation)?;
                if raw_principal != principal {
                    return Err(CommitError::Validation(
                        "principal must be a canonical principal".into(),
                    ));
                }
                if is_store_principal(&principal) {
                    return Err(CommitError::Validation(
                        "ui_read_markers principal cannot be 'store'".into(),
                    ));
                }
                if !is_allowed(&principal) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{caller_norm}' cannot update read marker for '{principal}'"
                    )));
                }
                let raw_scope = sql_text(values, "scope_key")?
                    .ok_or_else(|| CommitError::Validation("scope_key is required".into()))?;
                let scope_key =
                    validate_read_marker_scope_key(raw_scope).map_err(CommitError::Validation)?;
                if raw_scope != scope_key {
                    return Err(CommitError::Validation(
                        "scope_key must be canonical (no surrounding whitespace)".into(),
                    ));
                }
                let _ = parse_non_negative_seq(values)?;
                let expected_pk = read_marker_row_pk(&principal, &scope_key);
                if !matches!(pk, SqlVal::Text(s) if s == &expected_pk) {
                    return Err(CommitError::Validation(
                        "ui_read_markers pk does not match (principal, scope_key)".into(),
                    ));
                }
                if let Some(id_col) = sql_text(values, "id")? {
                    if id_col != expected_pk {
                        return Err(CommitError::Validation(
                            "ui_read_markers id does not match (principal, scope_key)".into(),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Commits `ops` (previously normalized by [`validate_and_normalize_read_marker_commit_ops`])
/// while clamping every `ui_read_markers` `TablePut` to `max(existing, incoming)` under
/// `Precondition::TableVersion` CAS retries and pinning `meta.request_hash` to the pre-clamp
/// `(preconditions, ops)` so idempotent retries remain stable after newer watermarks land.
pub fn commit_with_monotonic_read_markers(
    store: &dyn StoreBackend,
    caller: &Caller,
    preconditions: &[Precondition],
    ops: &[CommitOp],
    mut meta: CommitMeta,
) -> Result<CommitResult, CommitError> {
    if let Err(err) = validate_read_marker_before_commit_with_mode(&caller.principal, ops, true) {
        if is_effective_multi_user_backend(store).map_err(CommitError::Backend)? {
            return Err(err);
        }
    }
    if meta.client_op_id.is_some() && meta.request_hash.is_none() {
        let caller_canon =
            canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
        let stamped = stamp_ops_for_caller(&caller_canon, ops);
        meta.request_hash = Some(compute_commit_request_hash(preconditions, &stamped, None));
    }
    ensure_read_marker_table(store).map_err(CommitError::Backend)?;

    for attempt in 0..MAX_READ_MARKER_CAS_RETRIES {
        let mut clamped_ops = ops.to_vec();
        let mut seen: BTreeMap<String, (u64, i64)> = BTreeMap::new();
        let mut synthetic: Vec<(String, u64)> = Vec::new();

        for op in &mut clamped_ops {
            let CommitOp::TablePut { table, pk, values, silent, .. } = op else {
                continue;
            };
            if !is_read_markers_table_name(table) {
                continue;
            }
            let SqlVal::Text(pk_str) = pk else {
                return Err(CommitError::Validation("ui_read_markers pk must be text".into()));
            };
            let incoming = parse_non_negative_seq(values)?;
            let (ver, cur_max) = if let Some(&entry) = seen.get(pk_str) {
                entry
            } else {
                let existing = store
                    .table_get_versioned::<UiReadMarker>(pk_str.as_str())
                    .map_err(CommitError::Backend)?;
                let entry = existing.map_or((0, 0), |r| (r.version, r.record.last_read_seq));
                let has_caller_pre = preconditions.iter().any(|p| {
                    matches!(
                        p,
                        Precondition::TableVersion { table: t, pk: SqlVal::Text(k), .. }
                            if is_read_markers_table_name(t) && k == pk_str
                    )
                });
                if !has_caller_pre {
                    synthetic.push((pk_str.clone(), entry.0));
                }
                entry
            };
            let clamped = cur_max.max(incoming);
            seen.insert(pk_str.clone(), (ver, clamped));
            values.insert("last_read_seq".into(), SqlVal::Int(clamped));
            *silent = true;
        }

        let mut eff_pre = Vec::with_capacity(preconditions.len() + synthetic.len());
        eff_pre.extend_from_slice(preconditions);
        for (pk, expected) in &synthetic {
            eff_pre.push(Precondition::TableVersion {
                table: TABLE_UI_READ_MARKERS.into(),
                pk: SqlVal::Text(pk.clone()),
                expected: *expected,
            });
        }

        match store.commit_with_meta(&caller.principal, &eff_pre, &clamped_ops, &meta) {
            Err(CommitError::PreconditionFailed(msg))
                if attempt + 1 < MAX_READ_MARKER_CAS_RETRIES && !synthetic.is_empty() =>
            {
                let mut marker_moved = false;
                for (pk, expected) in &synthetic {
                    let cur_ver = store
                        .table_get_versioned::<UiReadMarker>(pk.as_str())
                        .map_err(CommitError::Backend)?
                        .map_or(0, |r| r.version);
                    if cur_ver != *expected {
                        marker_moved = true;
                        break;
                    }
                }
                if !marker_moved {
                    return Err(CommitError::PreconditionFailed(msg));
                }
            }
            other => return other,
        }
    }
    Err(CommitError::PreconditionFailed("ui_read_markers CAS retries exhausted".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::in_memory_store;

    fn marker_put(actor: &str, principal: &str, scope_key: &str, seq: i64, silent: bool) -> CommitOp {
        let pk = read_marker_row_pk(principal, scope_key);
        let mut values = BTreeMap::new();
        values.insert("principal".into(), SqlVal::Text(principal.into()));
        values.insert("scope_key".into(), SqlVal::Text(scope_key.into()));
        values.insert("last_read_seq".into(), SqlVal::Int(seq));
        CommitOp::TablePut {
            table: TABLE_UI_READ_MARKERS.into(),
            pk: SqlVal::Text(pk),
            values,
            actor: actor.into(),
            silent,
        }
    }

    #[test]
    fn pk_roundtrip_is_collision_free_and_strict() {
        let a = read_marker_row_pk("human:a:b", "c");
        let b = read_marker_row_pk("human:a", "b:c");
        assert_ne!(a, b);
        assert_eq!(parse_read_marker_row_pk(&a), Some(("human:a:b".into(), "c".into())));
        assert_eq!(parse_read_marker_row_pk(&b), Some(("human:a".into(), "b:c".into())));
        assert_eq!(parse_read_marker_row_pk("rm:07:human:a:b:c"), None);
        assert_eq!(parse_read_marker_row_pk("rm:0::main"), None);
        assert_eq!(parse_read_marker_row_pk("rm:7:human:a:"), None);
    }

    #[test]
    fn clamps_monotonically_in_batch_and_preserves_pre_clamp_dedupe() {
        let store = in_memory_store();
        let alice = Caller::new("human:alice");
        let allowed = vec!["human:alice".to_string()];
        let pk = read_marker_row_pk("human:alice", "channel:imp::flywheel");

        // Initial op-1 at seq=10 (silent forced to true, zero events emitted).
        let mut ops1 = vec![marker_put("human:alice", "human:alice", "channel:imp::flywheel", 10, false)];
        validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut ops1).unwrap();
        let r1 = commit_with_monotonic_read_markers(
            &store,
            &alice,
            &[],
            &ops1,
            CommitMeta::with_client_op_id("rm-op-1"),
        )
        .unwrap();
        assert!(r1.events.is_empty(), "read markers must be silent");
        assert_eq!(store.table_get::<UiReadMarker>(pk.as_str()).unwrap().unwrap().last_read_seq, 10);

        // In-batch [50, 20] clamps to 50.
        let mut ops2 = vec![
            marker_put("human:alice", "human:alice", "channel:imp::flywheel", 50, true),
            marker_put("human:alice", "human:alice", "channel:imp::flywheel", 20, true),
        ];
        validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut ops2).unwrap();
        commit_with_monotonic_read_markers(
            &store,
            &alice,
            &[],
            &ops2,
            CommitMeta::with_client_op_id("rm-op-2"),
        )
        .unwrap();
        assert_eq!(store.table_get::<UiReadMarker>(pk.as_str()).unwrap().unwrap().last_read_seq, 50);

        // Retrying op-1 (seq=10) after watermark reached 50 dedupes cleanly without mismatch.
        let cached = store.lookup_commit_dedupe(&alice, "rm-op-1", &[], &ops1).unwrap().unwrap();
        assert!(cached.deduped);
        assert_eq!(store.table_get::<UiReadMarker>(pk.as_str()).unwrap().unwrap().last_read_seq, 50);

        // Reusing op-1 with a different seq fails with IdempotencyConflict.
        let mut ops1_bad = vec![marker_put("human:alice", "human:alice", "channel:imp::flywheel", 11, true)];
        validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut ops1_bad).unwrap();
        assert!(matches!(
            store.lookup_commit_dedupe(&alice, "rm-op-1", &[], &ops1_bad),
            Err(CommitError::IdempotencyConflict(_))
        ));

        // New stale op-3 (seq=5) succeeds and stays clamped at 50.
        let mut ops3 = vec![marker_put("human:alice", "human:alice", "channel:imp::flywheel", 5, true)];
        validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut ops3).unwrap();
        commit_with_monotonic_read_markers(
            &store,
            &alice,
            &[],
            &ops3,
            CommitMeta::with_client_op_id("rm-op-3"),
        )
        .unwrap();
        assert_eq!(store.table_get::<UiReadMarker>(pk.as_str()).unwrap().unwrap().last_read_seq, 50);
    }

    #[test]
    fn rejects_spoofing_negative_seq_patch_delete_and_non_silent_before_commit() {
        let alice = Caller::new("human:alice");
        let allowed = vec!["human:alice".to_string()];

        let mut spoof = vec![marker_put("human:alice", "human:bob", "main", 5, true)];
        assert!(matches!(
            validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut spoof),
            Err(CommitError::PermissionDenied(_))
        ));

        let mut neg = vec![marker_put("human:alice", "human:alice", "main", -1, true)];
        assert!(matches!(
            validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut neg),
            Err(CommitError::Validation(_))
        ));

        let mut del_other = vec![CommitOp::TableDelete {
            table: TABLE_UI_READ_MARKERS.into(),
            pk: SqlVal::Text(read_marker_row_pk("human:bob", "main")),
            actor: "human:alice".into(),
            silent: true,
        }];
        assert!(matches!(
            validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut del_other),
            Err(CommitError::PermissionDenied(_))
        ));

        let mut del_self = vec![CommitOp::TableDelete {
            table: TABLE_UI_READ_MARKERS.into(),
            pk: SqlVal::Text(read_marker_row_pk("human:alice", "main")),
            actor: "human:alice".into(),
            silent: true,
        }];
        assert!(matches!(
            validate_and_normalize_read_marker_commit_ops(&alice, &allowed, &mut del_self),
            Err(CommitError::Validation(_))
        ));

        let loud = vec![marker_put("agent:w1", "agent:w1", "main", 3, false)];
        assert!(matches!(
            validate_read_marker_before_commit("agent:w1", &loud),
            Err(CommitError::Validation(_))
        ));
        let agent_spoof = vec![marker_put("agent:w1", "human:alice", "main", 3, true)];
        assert!(matches!(
            validate_read_marker_before_commit("agent:w1", &agent_spoof),
            Err(CommitError::PermissionDenied(_))
        ));
    }

    #[test]
    fn reads_are_lazy_principal_scoped_and_backfill_priority_scopes_when_saturated() {
        let store = in_memory_store();
        assert!(read_markers_for_principal(&store, "human:alice", &[]).unwrap().is_empty());
        assert!(store
            .read(impromptu_core::state::StoreRead::TableQuery {
                table: TABLE_UI_READ_MARKERS.into(),
                query: TableQuery::new().limit(1),
            })
            .is_err());

        let alice = Caller::new("human:alice");
        let bob = Caller::new("human:bob");
        let total = MAX_READ_MARKERS_PER_FEED + 5;
        let mut ops = Vec::with_capacity(total + 2);
        ops.push(marker_put("human:alice", "human:alice", "main", 1, true));
        ops.push(marker_put("human:alice", "human:alice", "channel:ops", 2, true));
        for i in 0..total {
            ops.push(marker_put(
                "human:alice",
                "human:alice",
                &format!("thread:t-{i:04}"),
                100 + i as i64,
                true,
            ));
        }
        validate_and_normalize_read_marker_commit_ops(&alice, &["human:alice".into()], &mut ops)
            .unwrap();
        commit_with_monotonic_read_markers(&store, &alice, &[], &ops, CommitMeta::default())
            .unwrap();

        let mut bob_ops = vec![marker_put("human:bob", "human:bob", "main", 999_999, true)];
        validate_and_normalize_read_marker_commit_ops(&bob, &["human:bob".into()], &mut bob_ops)
            .unwrap();
        commit_with_monotonic_read_markers(&store, &bob, &[], &bob_ops, CommitMeta::default())
            .unwrap();

        assert!(read_markers_for_principal(&store, "store", &[]).unwrap().is_empty());
        assert_eq!(
            read_markers_for_principal(&store, "human:bob", &["main".into()]).unwrap(),
            BTreeMap::from([("main".into(), 999_999)])
        );

        let priority = vec!["main".into(), "channel:ops".into(), "thread:t-0000".into()];
        let got = read_markers_for_principal(&store, "human:alice", &priority).unwrap();
        assert_eq!(got.len(), MAX_READ_MARKERS_PER_FEED + 3);
        assert_eq!(got.get("main"), Some(&1));
        assert_eq!(got.get("channel:ops"), Some(&2));
        assert_eq!(got.get("thread:t-0000"), Some(&100));
        assert_eq!(got.get("thread:t-0001"), None);
        assert_eq!(got.get(&format!("thread:t-{:04}", total - 1)), Some(&(100 + total as i64 - 1)));
    }
}

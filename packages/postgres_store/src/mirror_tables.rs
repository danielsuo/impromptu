//! Streaming ORM-table and `blobs/` synchronization helpers for [`crate::mirror`].

use super::{
    approx_json_bytes, chunk_by_rows_and_bytes, prepare_row, push_values_placeholders,
    rows_per_stmt, MirrorCtx, PagedCursor, TableParityReport,
};
use crate::backend::PostgresBackend;
use crate::driver::{PgIsolation, PgValue};
use crate::orm::{
    bump_table_revs_tx, decode_row_data, ensure_table_with_affinity_tx, load_table_spec_tx,
    quote_col_ident, select_cols_sql, sql_val_to_pg,
};
use crate::schema::qualify_table;
use impromptu_core::state::{
    ColType, ExportBlobMeta, ExportTableInfo, ExportTableKey, Filter, FilterOp, RowData, SqlVal,
    StoreBackend, StoreExportRequest, StoreExportResult, StoreFileAction,
    StoreRead, StoreReadResult, TableQuery, TableSpec, MAX_EXPORT_LIMIT,
};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub(super) enum TableHint<'a> {
    Untrusted,
    Untouched,
    Touched(&'a BTreeSet<String>),
    Overflow,
}

struct TouchedSyncResult {
    delta: u64,
    deleted: u64,
    projected: TargetTableStats,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TargetTableStats {
    row_count: u64,
    version_sum: Option<u64>,
    max_updated_at: Option<i64>,
}

impl TargetTableStats {
    fn matches_versioned(self, info: &ExportTableInfo) -> bool {
        self.row_count == info.row_count
            && info.version_sum.is_some()
            && self.version_sum == info.version_sum
            && self.max_updated_at == info.max_updated_at
    }
}

fn read_target_table_stats(
    ctx: &MirrorCtx<'_>,
    table: &str,
    versioned: bool,
) -> Result<TargetTableStats, String> {
    let qt = qualify_table(&ctx.schema, table)?;
    if !versioned {
        let row_count = count_target_table(ctx, table)?;
        return Ok(TargetTableStats {
            row_count,
            version_sum: None,
            max_updated_at: None,
        });
    }
    let rows = ctx.query_pg(
        format!(
            "SELECT COUNT(*), COALESCE(SUM(\"version\"), 0)::TEXT, MAX(\"updated_at\") \
             FROM {qt} WHERE \"scope\" = $1"
        ),
        vec![PgValue::text(&ctx.scope)],
    )?;
    let Some(r) = rows.first() else {
        return Ok(TargetTableStats::default());
    };
    let row_count = r.get_u64(0)?;
    let version_sum = r.get_text(1)?.trim().parse::<u64>().ok();
    let max_updated_at = r.get_opt_i64(2)?;
    Ok(TargetTableStats {
        row_count,
        version_sum,
        max_updated_at,
    })
}

fn cmp_pk(a: &SqlVal, b: &SqlVal) -> Result<Ordering, String> {
    match (a, b) {
        (SqlVal::Text(x), SqlVal::Text(y)) => Ok(x.cmp(y)),
        (SqlVal::Int(x), SqlVal::Int(y)) => Ok(x.cmp(y)),
        _ => Err(format!("incompatible primary key types: {a:?} vs {b:?}")),
    }
}

fn pg_pk_order_expr(spec: &TableSpec) -> Result<String, String> {
    let pk_q = quote_col_ident("primary_key", &spec.primary_key)?;
    if spec.pk_col().ty == ColType::Text {
        Ok(format!("{pk_q} COLLATE \"C\""))
    } else {
        Ok(pk_q)
    }
}

fn parse_pk_from_display(ty: ColType, raw: &str) -> Option<SqlVal> {
    match ty {
        ColType::Text => Some(SqlVal::Text(raw.to_string())),
        ColType::Int => raw.parse::<i64>().ok().map(SqlVal::Int),
        _ => None,
    }
}

fn count_target_table(ctx: &MirrorCtx<'_>, table: &str) -> Result<u64, String> {
    let qt = qualify_table(&ctx.schema, table)?;
    let rows = ctx.query_pg(
        format!("SELECT COUNT(*) FROM {qt} WHERE \"scope\" = $1"),
        vec![PgValue::text(&ctx.scope)],
    )?;
    Ok(rows.first().map(|r| r.get_u64(0)).transpose()?.unwrap_or(0))
}

pub(super) fn sync_table(
    ctx: &mut MirrorCtx<'_>,
    info: &ExportTableInfo,
    override_spec: Option<&TableSpec>,
    full_resync: bool,
    hint: TableHint<'_>,
) -> Result<TableParityReport, String> {
    let req_spec = override_spec.unwrap_or(&info.spec).clone();
    let req_inferred = info.affinity_inferred && override_spec.is_none();
    let source_inferred = info.affinity_inferred;
    let table_name = req_spec.name.clone();

    let (eff_spec, target_exists) = if ctx.dry_run {
        let tname = table_name.clone();
        let existing = ctx.run_tx("mirror_load_table_spec", move |drv, sch, scp| {
            let tname = tname.clone();
            Box::pin(async move {
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                let res = load_table_spec_tx(tx.as_mut(), &sch, &scp, &tname).await?;
                tx.commit().await?;
                Ok(res.map(|(s, _)| s))
            })
        })?;
        match existing {
            Some(s) => (s, true),
            None => {
                return Ok(TableParityReport {
                    table: table_name,
                    source_rows: info.row_count,
                    mirrored_rows: 0,
                    delta_rows: info.row_count,
                    deleted_rows: 0,
                    affinity_inferred: req_inferred,
                    in_parity: false,
                });
            }
        }
    } else {
        let now = ctx.target.now_ms();
        let spec_c = req_spec.clone();
        let eff = ctx.run_tx("mirror_ensure_table", move |drv, sch, scp| {
            let spec_c = spec_c.clone();
            Box::pin(async move {
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                let (eff, _) = ensure_table_with_affinity_tx(
                    tx.as_mut(),
                    &sch,
                    &scp,
                    &spec_c,
                    req_inferred,
                    now,
                )
                .await?;
                tx.commit().await?;
                Ok(eff)
            })
        })?;
        (eff, true)
    };

    let tgt_stats_before = read_target_table_stats(ctx, &table_name, eff_spec.versioned)?;
    let tgt_count_before = tgt_stats_before.row_count;

    if info.row_count == 0 && tgt_count_before == 0 {
        return Ok(TableParityReport {
            table: table_name,
            source_rows: 0,
            mirrored_rows: 0,
            delta_rows: 0,
            deleted_rows: 0,
            affinity_inferred: req_inferred,
            in_parity: true,
        });
    }

    // Fast path for versioned tables: trusted incremental event log saw zero mutations AND
    // `(COUNT, SUM(version), MAX(updated_at))` matches, catching in-place `silent: true` writes
    // while skipping untouched large tables in one aggregate query. Unversioned tables always
    // merge-join because `silent: true` writes emit no event and leave `row_count` unchanged.
    if matches!(hint, TableHint::Untouched)
        && eff_spec.versioned
        && tgt_stats_before.matches_versioned(info)
    {
        return Ok(TableParityReport {
            table: table_name,
            source_rows: info.row_count,
            mirrored_rows: tgt_count_before,
            delta_rows: 0,
            deleted_rows: 0,
            affinity_inferred: req_inferred,
            in_parity: true,
        });
    }

    if ctx.dry_run && tgt_count_before == 0 {
        return Ok(TableParityReport {
            table: table_name,
            source_rows: info.row_count,
            mirrored_rows: 0,
            delta_rows: info.row_count,
            deleted_rows: 0,
            affinity_inferred: req_inferred,
            in_parity: info.row_count == 0,
        });
    }

    // Targeted PK fast path for small incremental deltas on large tables (e.g. 200k+ rows).
    let mut prior_delta = 0u64;
    let mut prior_deleted = 0u64;
    if let TableHint::Touched(pk_strs) = hint {
        if eff_spec.versioned && info.version_sum.is_some() {
            let pk_ty = eff_spec.pk_col().ty;
            if let Some(pks) = pk_strs
                .iter()
                .map(|s| parse_pk_from_display(pk_ty, s))
                .collect::<Option<Vec<_>>>()
            {
                let touched = sync_table_touched_pks(
                    ctx,
                    &info.spec,
                    &eff_spec,
                    source_inferred,
                    &pks,
                    tgt_stats_before,
                )?;
                let (mirrored, matched) = if ctx.dry_run {
                    (tgt_count_before, touched.projected.matches_versioned(info))
                } else {
                    let after_stats = read_target_table_stats(ctx, &table_name, true)?;
                    (after_stats.row_count, after_stats.matches_versioned(info))
                };
                if matched {
                    let in_parity = if ctx.dry_run {
                        mirrored == info.row_count && touched.delta == 0 && touched.deleted == 0
                    } else {
                        true
                    };
                    return Ok(TableParityReport {
                        table: table_name,
                        source_rows: info.row_count,
                        mirrored_rows: mirrored,
                        delta_rows: touched.delta,
                        deleted_rows: touched.deleted,
                        affinity_inferred: req_inferred,
                        in_parity,
                    });
                }
                if !ctx.dry_run {
                    prior_delta = touched.delta;
                    prior_deleted = touched.deleted;
                }
            }
        }
    }

    let (merge_delta, merge_deleted) = if tgt_count_before > 0 && eff_spec.versioned && !full_resync
    {
        sync_table_versioned_keys(ctx, &info.spec, &eff_spec, source_inferred, info.row_count)?
    } else {
        sync_table_rows_merge(
            ctx,
            &eff_spec,
            source_inferred,
            info.row_count,
            tgt_count_before == 0 && prior_delta == 0,
        )?
    };
    let delta_rows = prior_delta.saturating_add(merge_delta);
    let deleted_rows = prior_deleted.saturating_add(merge_deleted);
    let mirrored_rows = if ctx.dry_run {
        tgt_count_before
    } else {
        count_target_table(ctx, &table_name)?
    };
    let in_parity = target_exists
        && mirrored_rows == info.row_count
        && (!ctx.dry_run || (delta_rows == 0 && deleted_rows == 0));
    Ok(TableParityReport {
        table: table_name,
        source_rows: info.row_count,
        mirrored_rows,
        delta_rows,
        deleted_rows,
        affinity_inferred: req_inferred,
        in_parity,
    })
}

fn fetch_rows_by_pks(
    backend: &dyn StoreBackend,
    spec: &TableSpec,
    pks: &[SqlVal],
) -> Result<HashMap<String, RowData>, String> {
    if pks.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::new();
    for chunk in pks.chunks(256) {
        let query = TableQuery {
            filters: vec![Filter {
                column: spec.primary_key.clone(),
                op: FilterOp::In(chunk.to_vec()),
            }],
            order_by: Vec::new(),
            limit: Some(chunk.len().clamp(1, MAX_EXPORT_LIMIT)),
        };
        let res = backend.try_read_table_spec(
            spec,
            StoreRead::TableQuery {
                table: spec.name.clone(),
                query,
            },
        )?;
        if let Some(StoreReadResult::TableRows(rows)) = res {
            for r in rows {
                if let Some(pk) = r.columns.get(&spec.primary_key) {
                    out.insert(pk.display_key(), r);
                }
            }
        }
    }
    Ok(out)
}

fn sync_table_touched_pks(
    ctx: &mut MirrorCtx<'_>,
    src_spec: &TableSpec,
    eff_spec: &TableSpec,
    source_inferred: bool,
    pks: &[SqlVal],
    before: TargetTableStats,
) -> Result<TouchedSyncResult, String> {
    let mut delta = 0u64;
    let mut deleted = 0u64;
    let mut proj = before.row_count;
    let mut proj_vsum = before.version_sum;
    let mut proj_max_ts = before.max_updated_at;
    for chunk in pks.chunks(ctx.batch_size) {
        let mut src_rows = fetch_rows_by_pks(ctx.source, src_spec, chunk)?;
        let tgt_rows = fetch_rows_by_pks(ctx.target, eff_spec, chunk)?;
        let mut upserts = Vec::new();
        let mut deletes = Vec::new();
        for pk in chunk {
            let key = pk.display_key();
            match (src_rows.remove(&key), tgt_rows.get(&key)) {
                (Some(raw), Some(existing)) => {
                    let prep =
                        prepare_row(raw, eff_spec, source_inferred, ctx.redact, &mut ctx.nuls)?;
                    if &prep != existing {
                        let old_v = existing.version.unwrap_or(1);
                        let new_v = prep.version.unwrap_or(1);
                        proj_vsum = proj_vsum
                            .and_then(|s| s.checked_sub(old_v))
                            .and_then(|s| s.checked_add(new_v));
                        if let Some(ts) = prep.updated_at {
                            proj_max_ts = Some(proj_max_ts.map_or(ts, |m| m.max(ts)));
                        }
                        upserts.push(prep);
                        delta += 1;
                    }
                }
                (Some(raw), None) => {
                    let prep =
                        prepare_row(raw, eff_spec, source_inferred, ctx.redact, &mut ctx.nuls)?;
                    let new_v = prep.version.unwrap_or(1);
                    proj_vsum = proj_vsum.and_then(|s| s.checked_add(new_v));
                    if let Some(ts) = prep.updated_at {
                        proj_max_ts = Some(proj_max_ts.map_or(ts, |m| m.max(ts)));
                    }
                    upserts.push(prep);
                    delta += 1;
                    proj = proj.saturating_add(1);
                }
                (None, Some(existing)) => {
                    let old_v = existing.version.unwrap_or(1);
                    proj_vsum = proj_vsum.and_then(|s| s.checked_sub(old_v));
                    if existing.updated_at == proj_max_ts {
                        proj_max_ts = None;
                    }
                    deletes.push(pk.clone());
                    deleted += 1;
                    proj = proj.saturating_sub(1);
                }
                (None, None) => {}
            }
        }
        if !ctx.dry_run && (!upserts.is_empty() || !deletes.is_empty()) {
            flush_table_rows(ctx, eff_spec, upserts, deletes)?;
        }
    }
    Ok(TouchedSyncResult {
        delta,
        deleted,
        projected: TargetTableStats {
            row_count: proj,
            version_sum: proj_vsum,
            max_updated_at: proj_max_ts,
        },
    })
}

fn sync_table_versioned_keys(
    ctx: &mut MirrorCtx<'_>,
    src_spec: &TableSpec,
    eff_spec: &TableSpec,
    source_inferred: bool,
    total_hint: u64,
) -> Result<(u64, u64), String> {
    ctx.progress.reset_stage();
    let source = ctx.source;
    let target = ctx.target;
    let batch_size = ctx.batch_size;
    let tname = eff_spec.name.clone();
    let qt = qualify_table(&ctx.schema, &tname)?;
    let pk_q = quote_col_ident("primary_key", &eff_spec.primary_key)?;
    let pk_expr = pg_pk_order_expr(eff_spec)?;
    let pk_ty = eff_spec.pk_col().ty;
    let scope = ctx.scope.clone();

    let mut src_cur = PagedCursor::new(|after: Option<&SqlVal>| {
        match source.export(StoreExportRequest::TableKeys {
            table: tname.clone(),
            after_pk: after.cloned(),
            limit: Some(batch_size),
        })? {
            StoreExportResult::TableKeys { rows, next_cursor } => Ok((rows, next_cursor)),
            other => Err(format!(
                "unexpected store/export TableKeys response: {other:?}"
            )),
        }
    });
    let mut tgt_cur = PagedCursor::new(|after: Option<&SqlVal>| {
        let mut sql =
            format!("SELECT {pk_q}, \"version\", \"updated_at\" FROM {qt} WHERE \"scope\" = $1");
        let mut params = vec![PgValue::text(&scope)];
        if let Some(pk) = after {
            params.push(sql_val_to_pg(pk, pk_ty)?);
            sql.push_str(&format!(" AND {pk_expr} > ${}", params.len()));
        }
        params.push(PgValue::int64((batch_size + 1) as i64));
        sql.push_str(&format!(" ORDER BY {pk_expr} ASC LIMIT ${}", params.len()));
        let drv = target.driver();
        let pg_rows = target
            .run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })?;
        let mut rows = Vec::with_capacity(pg_rows.len());
        for r in &pg_rows {
            let pk = match pk_ty {
                ColType::Int => SqlVal::Int(r.get_i64(0)?),
                _ => SqlVal::Text(r.get_text(0)?),
            };
            rows.push(ExportTableKey {
                pk,
                version: Some(r.get_u64(1)?),
                updated_at: Some(r.get_i64(2)?),
            });
        }
        let has_more = rows.len() > batch_size;
        rows.truncate(batch_size);
        let next = has_more
            .then(|| rows.last().map(|k| k.pk.clone()))
            .flatten();
        Ok((rows, next))
    });

    let mut changed_pks = Vec::new();
    let mut deletes = Vec::new();
    let mut delta = 0u64;
    let mut deleted = 0u64;
    let mut seen = 0u64;
    let stage = format!("table:{}", eff_spec.name);
    loop {
        let ord = match (src_cur.peek()?, tgt_cur.peek()?) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(s), Some(t)) => cmp_pk(&s.pk, &t.pk)?,
        };
        match ord {
            Ordering::Less => {
                changed_pks.push(src_cur.pop()?.expect("peeked").pk);
                delta += 1;
                seen += 1;
            }
            Ordering::Greater => {
                deletes.push(tgt_cur.pop()?.expect("peeked").pk);
                deleted += 1;
            }
            Ordering::Equal => {
                let s = src_cur.pop()?.expect("peeked");
                let t = tgt_cur.pop()?.expect("peeked");
                if s.version != t.version || s.updated_at != t.updated_at {
                    changed_pks.push(s.pk);
                    delta += 1;
                }
                seen += 1;
            }
        }
        if changed_pks.len() + deletes.len() >= batch_size {
            flush_changed_table_pks(
                ctx,
                src_spec,
                eff_spec,
                source_inferred,
                std::mem::take(&mut changed_pks),
                std::mem::take(&mut deletes),
            )?;
            ctx.progress.tick(&stage, seen, total_hint);
        }
    }
    if !changed_pks.is_empty() || !deletes.is_empty() {
        flush_changed_table_pks(
            ctx,
            src_spec,
            eff_spec,
            source_inferred,
            changed_pks,
            deletes,
        )?;
    }
    Ok((delta, deleted))
}

fn flush_changed_table_pks(
    ctx: &mut MirrorCtx<'_>,
    src_spec: &TableSpec,
    eff_spec: &TableSpec,
    source_inferred: bool,
    changed_pks: Vec<SqlVal>,
    deletes: Vec<SqlVal>,
) -> Result<(), String> {
    if ctx.dry_run {
        return Ok(());
    }
    let fetched = fetch_rows_by_pks(ctx.source, src_spec, &changed_pks)?;
    let mut upserts = Vec::with_capacity(fetched.len());
    for raw in fetched.into_values() {
        upserts.push(prepare_row(
            raw,
            eff_spec,
            source_inferred,
            ctx.redact,
            &mut ctx.nuls,
        )?);
    }
    flush_table_rows(ctx, eff_spec, upserts, deletes)
}

fn sync_table_rows_merge(
    ctx: &mut MirrorCtx<'_>,
    eff_spec: &TableSpec,
    source_inferred: bool,
    total_hint: u64,
    target_empty: bool,
) -> Result<(u64, u64), String> {
    ctx.progress.reset_stage();
    let source = ctx.source;
    let target = ctx.target;
    let batch_size = ctx.batch_size;
    let tname = eff_spec.name.clone();
    let qt = qualify_table(&ctx.schema, &tname)?;
    let cols_sql = select_cols_sql(eff_spec)?;
    let pk_expr = pg_pk_order_expr(eff_spec)?;
    let pk_ty = eff_spec.pk_col().ty;
    let scope = ctx.scope.clone();
    let spec_for_pg = eff_spec.clone();

    let mut src_cur = PagedCursor::new(|after: Option<&SqlVal>| {
        match source.export(StoreExportRequest::TableRows {
            table: tname.clone(),
            after_pk: after.cloned(),
            min_updated_at: None,
            limit: Some(batch_size),
        })? {
            StoreExportResult::TableRows { rows, next_cursor } => Ok((rows, next_cursor)),
            other => Err(format!(
                "unexpected store/export TableRows response: {other:?}"
            )),
        }
    });
    let mut tgt_cur = PagedCursor::new(|after: Option<&SqlVal>| {
        if target_empty {
            return Ok((Vec::new(), None));
        }
        let mut sql = format!("SELECT {cols_sql} FROM {qt} WHERE \"scope\" = $1");
        let mut params = vec![PgValue::text(&scope)];
        if let Some(pk) = after {
            params.push(sql_val_to_pg(pk, pk_ty)?);
            sql.push_str(&format!(" AND {pk_expr} > ${}", params.len()));
        }
        params.push(PgValue::int64((batch_size + 1) as i64));
        sql.push_str(&format!(" ORDER BY {pk_expr} ASC LIMIT ${}", params.len()));
        let drv = target.driver();
        let pg_rows = target
            .run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })?;
        let mut rows = pg_rows
            .iter()
            .map(|r| decode_row_data(r, &spec_for_pg))
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = rows.len() > batch_size;
        rows.truncate(batch_size);
        let next = has_more
            .then(|| {
                rows.last()
                    .and_then(|r| r.columns.get(&spec_for_pg.primary_key).cloned())
            })
            .flatten();
        Ok((rows, next))
    });

    let mut upserts = Vec::new();
    let mut deletes = Vec::new();
    let mut delta = 0u64;
    let mut deleted = 0u64;
    let mut seen = 0u64;
    let stage = format!("table:{}", eff_spec.name);
    let pk_name = &eff_spec.primary_key;
    loop {
        let ord = match (src_cur.peek()?, tgt_cur.peek()?) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(s), Some(t)) => {
                let spk = s.columns.get(pk_name).ok_or_else(|| {
                    format!("source row in '{}' missing pk '{pk_name}'", eff_spec.name)
                })?;
                let tpk = t.columns.get(pk_name).ok_or_else(|| {
                    format!("target row in '{}' missing pk '{pk_name}'", eff_spec.name)
                })?;
                cmp_pk(spk, tpk)?
            }
        };
        match ord {
            Ordering::Less => {
                let raw = src_cur.pop()?.expect("peeked");
                upserts.push(prepare_row(
                    raw,
                    eff_spec,
                    source_inferred,
                    ctx.redact,
                    &mut ctx.nuls,
                )?);
                delta += 1;
                seen += 1;
            }
            Ordering::Greater => {
                let t = tgt_cur.pop()?.expect("peeked");
                if let Some(pk) = t.columns.get(pk_name) {
                    deletes.push(pk.clone());
                    deleted += 1;
                }
            }
            Ordering::Equal => {
                let raw = src_cur.pop()?.expect("peeked");
                let t = tgt_cur.pop()?.expect("peeked");
                let s = prepare_row(raw, eff_spec, source_inferred, ctx.redact, &mut ctx.nuls)?;
                if s != t {
                    upserts.push(s);
                    delta += 1;
                }
                seen += 1;
            }
        }
        if upserts.len() + deletes.len() >= batch_size {
            if !ctx.dry_run {
                flush_table_rows(
                    ctx,
                    eff_spec,
                    std::mem::take(&mut upserts),
                    std::mem::take(&mut deletes),
                )?;
            } else {
                upserts.clear();
                deletes.clear();
            }
            ctx.progress.tick(&stage, seen, total_hint);
        }
    }
    if !ctx.dry_run && (!upserts.is_empty() || !deletes.is_empty()) {
        flush_table_rows(ctx, eff_spec, upserts, deletes)?;
    }
    Ok((delta, deleted))
}

fn approx_row_bytes(row: &RowData) -> usize {
    let mut n = 32usize;
    for v in row.columns.values() {
        n = n.saturating_add(match v {
            SqlVal::Null | SqlVal::Bool(_) | SqlVal::Int(_) | SqlVal::Real(_) => 16,
            SqlVal::Text(s) => s.len(),
            SqlVal::Blob(b) => b.len(),
            SqlVal::Json(j) => approx_json_bytes(j),
        });
    }
    n
}

fn flush_table_rows(
    ctx: &MirrorCtx<'_>,
    spec: &TableSpec,
    upserts: Vec<RowData>,
    deletes: Vec<SqlVal>,
) -> Result<(), String> {
    let synced_bytes: u64 = upserts.iter().map(|r| approx_row_bytes(r) as u64).sum();
    let spec = Arc::new(spec.clone());
    let col_count = 1 + spec.columns.len() + if spec.versioned { 2 } else { 0 };
    let max_rows = rows_per_stmt(col_count, ctx.batch_size);
    let upserts = Arc::new(upserts);
    let deletes = Arc::new(deletes);
    ctx.run_tx("mirror_upsert_table", move |drv, sch, scp| {
        let spec = Arc::clone(&spec);
        let upserts = Arc::clone(&upserts);
        let deletes = Arc::clone(&deletes);
        Box::pin(async move {
            let qt = qualify_table(&sch, &spec.name)?;
            let pk_q = quote_col_ident("primary_key", &spec.primary_key)?;
            let pk_ty = spec.pk_col().ty;
            let mut col_names = vec!["\"scope\"".to_string()];
            let mut update_sets = Vec::new();
            for col in &spec.columns {
                let cq = quote_col_ident("column", &col.name)?;
                if col.name != spec.primary_key {
                    update_sets.push(format!("{cq} = EXCLUDED.{cq}"));
                }
                col_names.push(cq);
            }
            if spec.versioned {
                col_names.push("\"version\"".into());
                col_names.push("\"updated_at\"".into());
                update_sets.push("\"version\" = EXCLUDED.\"version\"".into());
                update_sets.push("\"updated_at\" = EXCLUDED.\"updated_at\"".into());
            }
            let cols_joined = col_names.join(", ");
            let conflict = if update_sets.is_empty() {
                format!(" ON CONFLICT (\"scope\", {pk_q}) DO NOTHING")
            } else {
                format!(
                    " ON CONFLICT (\"scope\", {pk_q}) DO UPDATE SET {}",
                    update_sets.join(", ")
                )
            };

            let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
            let mut affected = 0u64;
            for pk in deletes.iter() {
                let pk_pg = sql_val_to_pg(pk, pk_ty)?;
                affected += tx
                    .execute(
                        &format!("DELETE FROM {qt} WHERE \"scope\" = $1 AND {pk_q} = $2"),
                        &[PgValue::text(&scp), pk_pg],
                    )
                    .await?;
            }
            for chunk in chunk_by_rows_and_bytes(&upserts, max_rows, approx_row_bytes) {
                let mut sql = format!("INSERT INTO {qt} ({cols_joined}) VALUES ");
                push_values_placeholders(&mut sql, chunk.len(), col_count);
                sql.push_str(&conflict);
                let mut params = Vec::with_capacity(chunk.len() * col_count);
                for row in chunk {
                    params.push(PgValue::text(&scp));
                    for col in &spec.columns {
                        let v = row.columns.get(&col.name).unwrap_or(&SqlVal::Null);
                        params.push(sql_val_to_pg(v, col.ty)?);
                    }
                    if spec.versioned {
                        let ver = row.version.unwrap_or(1).max(1);
                        params.push(PgValue::int64(i64::try_from(ver).unwrap_or(i64::MAX)));
                        params.push(PgValue::int64(row.updated_at.unwrap_or(0)));
                    }
                }
                affected += tx.execute(&sql, &params).await?;
            }
            if affected > 0 {
                bump_table_revs_tx(
                    tx.as_mut(),
                    &sch,
                    &scp,
                    &BTreeSet::from([spec.name.as_str()]),
                )
                .await?;
            }
            tx.commit().await?;
            Ok(())
        })
    })?;
    ctx.add_bytes_synced(synced_bytes);
    Ok(())
}

pub(super) fn sync_blobs(
    ctx: &mut MirrorCtx<'_>,
    source_blobs: u64,
    target_blobs: u64,
) -> Result<(u64, u64), String> {
    if ctx.dry_run && target_blobs == 0 {
        return Ok((source_blobs, 0));
    }
    ctx.progress.reset_stage();
    let target_empty = target_blobs == 0;
    let source = ctx.source;
    let target = ctx.target;
    let batch_size = ctx.batch_size;
    let tbl = qualify_table(&ctx.schema, "blobs")?;
    let scope = ctx.scope.clone();

    let mut src_cur = PagedCursor::new(|after: Option<&String>| {
        match source.export(StoreExportRequest::Blobs {
            after_path: after.cloned(),
            limit: Some(batch_size),
        })? {
            StoreExportResult::Blobs { rows, next_cursor } => Ok((rows, next_cursor)),
            other => Err(format!("unexpected store/export Blobs response: {other:?}")),
        }
    });
    let mut tgt_cur = PagedCursor::new(|after: Option<&String>| {
        if target_empty {
            return Ok((Vec::new(), None));
        }
        let mut sql = format!(
            "SELECT path, sha256, size_bytes FROM {tbl} \
             WHERE scope = $1 AND starts_with(path, 'blobs/')"
        );
        let mut params = vec![PgValue::text(&scope)];
        if let Some(c) = after {
            params.push(PgValue::text(c));
            sql.push_str(&format!(" AND path COLLATE \"C\" > ${}", params.len()));
        }
        params.push(PgValue::int64((batch_size + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY path COLLATE \"C\" ASC LIMIT ${}",
            params.len()
        ));
        let drv = target.driver();
        let pg_rows = target
            .run_async(async move { drv.query(&sql, &params).await.map_err(String::from) })?;
        let mut rows = Vec::with_capacity(pg_rows.len());
        for r in &pg_rows {
            rows.push(ExportBlobMeta {
                path: r.get_text(0)?,
                sha256: r.get_text(1)?,
                size_bytes: r.get_u64(2)?,
            });
        }
        let has_more = rows.len() > batch_size;
        rows.truncate(batch_size);
        let next = has_more
            .then(|| rows.last().map(|b| b.path.clone()))
            .flatten();
        Ok((rows, next))
    });

    let mut delta = 0u64;
    let mut deleted = 0u64;
    let mut seen = 0u64;
    loop {
        let ord = match (src_cur.peek()?, tgt_cur.peek()?) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(s), Some(t)) => s.path.cmp(&t.path),
        };
        match ord {
            Ordering::Less => {
                let s = src_cur.pop()?.expect("peeked");
                if !ctx.dry_run {
                    let n = copy_one_blob(ctx.source, ctx.blob_reader, ctx.target, &s)?;
                    ctx.add_bytes_synced(n);
                }
                delta += 1;
                seen += 1;
            }
            Ordering::Greater => {
                let t = tgt_cur.pop()?.expect("peeked");
                if !ctx.dry_run {
                    ctx.target
                        .file_action_unrestricted(&t.path, StoreFileAction::Delete)?;
                }
                deleted += 1;
            }
            Ordering::Equal => {
                let s = src_cur.pop()?.expect("peeked");
                let t = tgt_cur.pop()?.expect("peeked");
                if s.sha256 != t.sha256 || s.size_bytes != t.size_bytes {
                    if !ctx.dry_run {
                        let n = copy_one_blob(ctx.source, ctx.blob_reader, ctx.target, &s)?;
                        ctx.add_bytes_synced(n);
                    }
                    delta += 1;
                }
                seen += 1;
            }
        }
        ctx.progress.tick("blobs", seen, source_blobs);
    }
    Ok((delta, deleted))
}

fn copy_one_blob(
    source: &dyn StoreBackend,
    blob_reader: Option<&super::BlobReader<'_>>,
    target: &PostgresBackend,
    meta: &ExportBlobMeta,
) -> Result<u64, String> {
    let data = match super::read_blob_bytes(source, blob_reader, &meta.path, &meta.sha256)? {
        Some(bytes) => bytes,
        None => {
            return Err(format!(
                "source blob '{}' vanished during mirror",
                meta.path
            ));
        }
    };
    let actual = hex::encode(Sha256::digest(&data));
    if actual != meta.sha256 {
        return Err(format!(
            "source blob '{}' sha256 mismatch (expected {}, got {actual})",
            meta.path, meta.sha256
        ));
    }
    let len = u64::try_from(data.len()).unwrap_or(u64::MAX);
    target.file_action_unrestricted(
        &meta.path,
        StoreFileAction::Write {
            data,
            overwrite: true,
        },
    )?;
    Ok(len)
}

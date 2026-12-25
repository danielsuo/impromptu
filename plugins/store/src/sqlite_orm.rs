//! SQLite WAL generic ORM DDL/query/mutation execution helpers.

use crate::backend::{
    table_event_payload, table_event_target, CommitError, CommitResult, StoreEventKind,
};
use crate::orm::{
    ColSpec, ColType, FilterOp, RowData, SqlVal, TableQuery, TableRowResult,
    TableSpec,
};
use crate::sqlite::{bump_schema_version_conn, csq, push_ev, u64_col, EventStamp};
use crate::sqlite_util::sq;
use rusqlite::{
    params, params_from_iter, types::Value as Sv, types::ValueRef, Connection, OptionalExtension,
    Row, Transaction, TransactionBehavior,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

pub(crate) fn sql_val_to_sv(val: &SqlVal) -> Result<Sv, String> {
    Ok(match val {
        SqlVal::Null => Sv::Null,
        SqlVal::Text(s) => Sv::Text(s.clone()),
        SqlVal::Int(i) => Sv::Integer(*i),
        SqlVal::Real(f) => Sv::Real(*f),
        SqlVal::Bool(b) => Sv::Integer(i64::from(*b)),
        SqlVal::Blob(b) => Sv::Blob(b.clone()),
        SqlVal::Json(v) => Sv::Text(serde_json::to_string(v).map_err(|e| e.to_string())?),
    })
}

pub(crate) fn sv_col_decode(r: &Row<'_>, idx: usize, ty: ColType, nullable: bool) -> rusqlite::Result<SqlVal> {
    if matches!(r.get_ref(idx)?, ValueRef::Null) {
        if nullable {
            return Ok(SqlVal::Null);
        }
        return Err(rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Null,
            "unexpected NULL in non-null column".into(),
        ));
    }
    Ok(match ty {
        ColType::Text => SqlVal::Text(r.get(idx)?),
        ColType::Int => SqlVal::Int(r.get(idx)?),
        ColType::Real => SqlVal::Real(r.get(idx)?),
        ColType::Bool => SqlVal::Bool(r.get::<_, i64>(idx)? != 0),
        ColType::Blob => SqlVal::Blob(r.get(idx)?),
        ColType::Json => {
            let raw: String = r.get(idx)?;
            let v: Value = serde_json::from_str(&raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, e.into())
            })?;
            SqlVal::Json(v)
        }
    })
}

fn orm_col_expr<'a>(col: &'a str, spec: &TableSpec, existing: Option<&TableSpec>) -> &'a str {
    if existing
        .is_none_or(|ex| ex.find_col(col).is_some() || (ex.versioned && matches!(col, "version" | "updated_at")))
    {
        return col;
    }
    match col {
        "version" => "1",
        "updated_at" => "0",
        _ => spec.find_col(col).map_or("NULL", |c| {
            if c.nullable {
                "NULL"
            } else {
                c.ty.default_sql_literal()
            }
        }),
    }
}

pub(crate) fn orm_select_clause(spec: &TableSpec, existing: Option<&TableSpec>) -> String {
    let mut cols: Vec<String> = spec
        .columns
        .iter()
        .map(|c| {
            let expr = orm_col_expr(&c.name, spec, existing);
            if expr == c.name {
                c.name.clone()
            } else {
                format!("{expr} AS {}", c.name)
            }
        })
        .collect();
    if spec.versioned {
        for meta_col in ["version", "updated_at"] {
            let expr = orm_col_expr(meta_col, spec, existing);
            if expr == meta_col {
                cols.push(meta_col.to_string());
            } else {
                cols.push(format!("{expr} AS {meta_col}"));
            }
        }
    }
    cols.join(",")
}

pub(crate) fn row_to_row_data(r: &Row<'_>, spec: &TableSpec) -> rusqlite::Result<RowData> {
    let mut columns = BTreeMap::new();
    for (idx, c) in spec.columns.iter().enumerate() {
        columns.insert(c.name.clone(), sv_col_decode(r, idx, c.ty, c.nullable)?);
    }
    let (version, updated_at) = if spec.versioned {
        let base = spec.columns.len();
        (Some(u64_col(r, base)?), Some(r.get::<_, i64>(base + 1)?))
    } else {
        (None, None)
    };
    Ok(RowData { columns, version, updated_at })
}

pub(crate) fn sqlite_ensure_table_tx(
    conn: &mut Connection,
    spec: &TableSpec,
) -> Result<(), String> {
    crate::backend::validate_noncore_table(&spec.name)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sq("ensure_table tx"))?;
    let mut existing = HashMap::new();
    {
        let mut stmt =
            tx.prepare(&format!("PRAGMA table_info({})", spec.name)).map_err(sq("table_info"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .map_err(sq("table_info"))?;
        for row in rows {
            let (name, ty) = row.map_err(sq("table_info row"))?;
            existing.insert(name, ty.to_ascii_uppercase());
        }
    }
    let mut ddl_changed = false;
    if existing.is_empty() {
        let mut defs: Vec<String> = spec
            .columns
            .iter()
            .map(|c| {
                let nn = if c.nullable { "" } else { " NOT NULL" };
                format!("{} {}{nn}", c.name, c.ty.sqlite_affinity())
            })
            .collect();
        if spec.versioned {
            defs.push("version INTEGER NOT NULL DEFAULT 1".into());
            defs.push("updated_at INTEGER NOT NULL DEFAULT 0".into());
        }
        defs.push(format!("PRIMARY KEY ({})", spec.primary_key));
        let ddl = format!("CREATE TABLE IF NOT EXISTS {} ({});", spec.name, defs.join(", "));
        tx.execute_batch(&ddl).map_err(sq("create table"))?;
        ddl_changed = true;
    } else {
        let mut expected: Vec<(&str, ColType, bool, &str)> = spec
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.ty, c.nullable, c.ty.default_sql_literal()))
            .collect();
        if spec.versioned {
            expected.push(("version", ColType::Int, false, "1"));
            expected.push(("updated_at", ColType::Int, false, "0"));
        }
        for (name, ty, nullable, def_lit) in expected {
            if let Some(cur_ty) = existing.get(name) {
                let want = ty.sqlite_affinity();
                if !cur_ty.is_empty() && cur_ty != want {
                    return Err(format!(
                        "schema drift on '{}.{}': expected {want}, found {cur_ty}",
                        spec.name, name
                    ));
                }
            } else {
                let nn = if nullable {
                    String::new()
                } else {
                    format!(" NOT NULL DEFAULT {def_lit}")
                };
                let alt = format!(
                    "ALTER TABLE {} ADD COLUMN {name} {}{nn};",
                    spec.name,
                    ty.sqlite_affinity()
                );
                tx.execute_batch(&alt).map_err(sq("alter table"))?;
                ddl_changed = true;
            }
        }
    }
    for idx in &spec.indexes {
        let uniq = if idx.unique { "UNIQUE " } else { "" };
        let sql = format!(
            "CREATE {uniq}INDEX IF NOT EXISTS {} ON {} ({});",
            idx.name,
            spec.name,
            idx.columns.join(", ")
        );
        tx.execute_batch(&sql).map_err(sq("create index"))?;
    }
    persist_table_spec_meta(&tx, spec)?;
    if ddl_changed {
        bump_schema_version_conn(&tx)?;
    }
    tx.commit().map_err(sq("ensure_table commit"))
}

fn persist_table_spec_meta(tx: &Transaction<'_>, spec: &TableSpec) -> Result<(), String> {
    let key = crate::export::table_spec_meta_key(&spec.name);
    let prev_raw: Option<String> = tx
        .query_row("SELECT value FROM store_meta WHERE key = ?1", params![&key], |r| r.get(0))
        .optional()
        .map_err(sq("read table_spec meta"))?;
    let mut merged = spec.clone();
    if let Some(prev) = prev_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<TableSpec>(s).ok())
        .filter(|p| p.primary_key == spec.primary_key && p.versioned == spec.versioned)
    {
        for col in prev.columns {
            if merged.find_col(&col.name).is_none() {
                merged.columns.push(col);
            }
        }
        for idx in prev.indexes {
            if !merged.indexes.iter().any(|i| i.name == idx.name) {
                merged.indexes.push(idx);
            }
        }
    }
    let encoded = serde_json::to_string(&merged).map_err(|e| e.to_string())?;
    if prev_raw.as_deref() != Some(encoded.as_str()) {
        tx.execute(
            "INSERT INTO store_meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, encoded],
        )
        .map_err(sq("write table_spec meta"))?;
    }
    Ok(())
}

pub(crate) fn orm_table_get(
    c: &Connection,
    spec: &TableSpec,
    pk: SqlVal,
) -> Result<Option<RowData>, String> {
    orm_table_get_with(c, spec, pk, None)
}

pub(crate) fn orm_table_get_with(
    c: &Connection,
    spec: &TableSpec,
    pk: SqlVal,
    existing: Option<&TableSpec>,
) -> Result<Option<RowData>, String> {
    if let Some(ex) = existing {
        if ex.find_col(&spec.primary_key).is_none() {
            return Err(format!(
                "table '{}' is missing primary key column '{}'",
                spec.name, spec.primary_key
            ));
        }
    }
    let pk = spec.validate_pk(pk)?;
    let sv = sql_val_to_sv(&pk)?;
    let sql = format!(
        "SELECT {} FROM {} WHERE {} = ?1",
        orm_select_clause(spec, existing),
        spec.name,
        spec.primary_key
    );
    c.query_row(&sql, params![sv], |r| row_to_row_data(r, spec))
        .optional()
        .map_err(sq("table_get"))
}

pub(crate) fn orm_table_query(
    c: &Connection,
    spec: &TableSpec,
    q: &TableQuery,
) -> Result<Vec<RowData>, String> {
    orm_table_query_with(c, spec, q, None)
}

pub(crate) fn orm_table_query_with(
    c: &Connection,
    spec: &TableSpec,
    q: &TableQuery,
    existing: Option<&TableSpec>,
) -> Result<Vec<RowData>, String> {
    if let Some(ex) = existing {
        if ex.find_col(&spec.primary_key).is_none() {
            return Err(format!(
                "table '{}' is missing primary key column '{}'",
                spec.name, spec.primary_key
            ));
        }
    }
    q.validate_against(spec)?;
    let mut sql =
        format!("SELECT {} FROM {} WHERE 1=1", orm_select_clause(spec, existing), spec.name);
    let mut args = Vec::new();
    for f in &q.filters {
        let col_expr = orm_col_expr(&f.column, spec, existing);
        let mut push_cmp = |op_str: &str, v: &SqlVal| -> Result<(), String> {
            args.push(sql_val_to_sv(v)?);
            sql.push_str(&format!(" AND {col_expr} {op_str} ?{}", args.len()));
            Ok(())
        };
        match &f.op {
            FilterOp::Eq(v) => push_cmp("=", v)?,
            FilterOp::Ne(v) => push_cmp("!=", v)?,
            FilterOp::Gt(v) => push_cmp(">", v)?,
            FilterOp::Gte(v) => push_cmp(">=", v)?,
            FilterOp::Lt(v) => push_cmp("<", v)?,
            FilterOp::Lte(v) => push_cmp("<=", v)?,
            FilterOp::In(vs) if vs.is_empty() => sql.push_str(" AND 1=0"),
            FilterOp::In(vs) => {
                let mut phs = Vec::with_capacity(vs.len());
                for v in vs {
                    args.push(sql_val_to_sv(v)?);
                    phs.push(format!("?{}", args.len()));
                }
                sql.push_str(&format!(" AND {col_expr} IN ({})", phs.join(",")));
            }
            FilterOp::IsNull => sql.push_str(&format!(" AND {col_expr} IS NULL")),
            FilterOp::IsNotNull => sql.push_str(&format!(" AND {col_expr} IS NOT NULL")),
        }
    }
    if q.order_by.is_empty() {
        sql.push_str(&format!(" ORDER BY {} ASC", spec.primary_key));
    } else {
        let parts: Vec<String> = q
            .order_by
            .iter()
            .map(|o| {
                format!(
                    "{} {}",
                    orm_col_expr(&o.column, spec, existing),
                    if o.desc { "DESC" } else { "ASC" }
                )
            })
            .collect();
        sql.push_str(&format!(" ORDER BY {}", parts.join(", ")));
    }
    args.push(Sv::Integer(q.limit.unwrap_or(500).clamp(1, 5000) as i64));
    sql.push_str(&format!(" LIMIT ?{}", args.len()));
    c.prepare(&sql)
        .map_err(sq("table_query"))?
        .query_map(params_from_iter(args), |r| row_to_row_data(r, spec))
        .map_err(sq("table_query"))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sq("table_query"))
}

pub(crate) fn apply_table_put(
    tx: &Transaction<'_>,
    spec: &TableSpec,
    pk: &SqlVal,
    values: &BTreeMap<String, SqlVal>,
    (actor, silent, now, client_op_id): (&str, bool, i64, Option<&str>),
    r: &mut CommitResult,
) -> Result<(), CommitError> {
    let pk = spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
    for col in values.keys() {
        if spec.find_col(col).is_none() {
            return Err(CommitError::Validation(format!(
                "unknown column '{col}' for table '{}'",
                spec.name
            )));
        }
    }
    if let Some(pv) = values.get(&spec.primary_key) {
        if pv != &pk {
            return Err(CommitError::Validation(format!(
                "table_put primary key mismatch on '{}.{}'",
                spec.name, spec.primary_key
            )));
        }
    }
    let mut cols: Vec<&str> = Vec::with_capacity(spec.columns.len() + 2);
    let mut args: Vec<Sv> = Vec::with_capacity(spec.columns.len() + 2);
    let mut upd: Vec<String> = Vec::new();
    for c in &spec.columns {
        let raw = if c.name == spec.primary_key {
            pk.clone()
        } else if let Some(v) = values.get(&c.name) {
            v.clone().coerce_for_col(c.ty, c.nullable, &c.name).map_err(CommitError::Validation)?
        } else if c.nullable {
            SqlVal::Null
        } else {
            return Err(CommitError::Validation(format!(
                "missing NOT NULL column '{}.{}'",
                spec.name, c.name
            )));
        };
        cols.push(&c.name);
        args.push(sql_val_to_sv(&raw).map_err(CommitError::Validation)?);
        if c.name != spec.primary_key {
            upd.push(format!("{}=excluded.{}", c.name, c.name));
        }
    }
    if spec.versioned {
        cols.push("version");
        cols.push("updated_at");
        args.push(Sv::Integer(1));
        args.push(Sv::Integer(now));
        upd.push(format!("version={}.version+1", spec.name));
        upd.push("updated_at=excluded.updated_at".into());
    }
    let phs: Vec<String> = (1..=args.len()).map(|i| format!("?{i}")).collect();
    let conflict_clause = if upd.is_empty() {
        "DO NOTHING".to_string()
    } else {
        format!("DO UPDATE SET {}", upd.join(","))
    };
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT({}) {conflict_clause}",
        spec.name,
        cols.join(","),
        phs.join(","),
        spec.primary_key
    );
    tx.execute(&sql, params_from_iter(args)).map_err(csq("table_put"))?;
    let row = orm_table_get(tx, spec, pk.clone())
        .map_err(CommitError::Backend)?
        .ok_or_else(|| CommitError::Backend(format!("missing row after table_put on '{}'", spec.name)))?;
    if !silent {
        let pl = table_event_payload(&spec.name, &pk, row.version, None);
        let target = table_event_target(&spec.name, &pk);
        push_ev(
            tx,
            r,
            EventStamp {
                kind: StoreEventKind::TablePut.as_str(),
                actor: actor.trim(),
                target: &target,
                payload: &pl,
                now,
                client_op_id,
            },
        )?;
    }
    r.table_rows.push(TableRowResult { table: spec.name.clone(), row });
    Ok(())
}

pub(crate) fn apply_table_patch(
    tx: &Transaction<'_>,
    spec: &TableSpec,
    pk: &SqlVal,
    fields: &BTreeMap<String, SqlVal>,
    (actor, silent, now, client_op_id): (&str, bool, i64, Option<&str>),
    r: &mut CommitResult,
) -> Result<(), CommitError> {
    let pk = spec.validate_pk(pk.clone()).map_err(CommitError::Validation)?;
    let mut sets = Vec::new();
    let mut args = Vec::new();
    let mut patched_names = Vec::with_capacity(fields.len());
    for (col, val) in fields {
        if col == &spec.primary_key
            || (spec.versioned && matches!(col.as_str(), "version" | "updated_at"))
        {
            return Err(CommitError::Validation(format!(
                "cannot patch reserved/primary column '{col}' on '{}'",
                spec.name
            )));
        }
        let c = spec.find_col(col).ok_or_else(|| {
            CommitError::Validation(format!("unknown column '{col}' for table '{}'", spec.name))
        })?;
        let v = val.clone().coerce_for_col(c.ty, c.nullable, &c.name).map_err(CommitError::Validation)?;
        args.push(sql_val_to_sv(&v).map_err(CommitError::Validation)?);
        sets.push(format!("{col}=?{}", args.len()));
        patched_names.push(col.as_str());
    }
    if spec.versioned {
        sets.push("version=version+1".into());
        args.push(Sv::Integer(now));
        sets.push(format!("updated_at=?{}", args.len()));
    }
    args.push(sql_val_to_sv(&pk).map_err(CommitError::Validation)?);
    let sql = format!(
        "UPDATE {} SET {} WHERE {}=?{}",
        spec.name,
        sets.join(","),
        spec.primary_key,
        args.len()
    );
    if tx.execute(&sql, params_from_iter(args)).map_err(csq("table_patch"))? == 0 {
        return Err(CommitError::PreconditionFailed(format!(
            "row '{}' in table '{}' does not exist",
            pk.display_key(),
            spec.name
        )));
    }
    let row = orm_table_get(tx, spec, pk.clone())
        .map_err(CommitError::Backend)?
        .ok_or_else(|| CommitError::Backend(format!("missing row after table_patch on '{}'", spec.name)))?;
    if !silent {
        let pl = table_event_payload(&spec.name, &pk, row.version, Some(&patched_names));
        let target = table_event_target(&spec.name, &pk);
        push_ev(
            tx,
            r,
            EventStamp {
                kind: StoreEventKind::TablePatch.as_str(),
                actor: actor.trim(),
                target: &target,
                payload: &pl,
                now,
                client_op_id,
            },
        )?;
    }
    r.table_rows.push(TableRowResult { table: spec.name.clone(), row });
    Ok(())
}

pub(crate) fn sqlite_introspect_table(
    conn: &Connection,
    table: &str,
) -> Result<Option<TableSpec>, String> {
    crate::backend::validate_noncore_table(table)?;
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sq("pragma table_info"))?;
    let cols_raw: Vec<(String, String, i64, i64)> = stmt
        .query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(5)?)))
        .map_err(sq("pragma table_info query"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sq("pragma table_info rows"))?;
    if cols_raw.is_empty() {
        return Ok(None);
    }
    let has_version = cols_raw.iter().any(|(n, _, _, _)| n == "version");
    let has_updated = cols_raw.iter().any(|(n, _, _, _)| n == "updated_at");
    let versioned = has_version && has_updated;
    let pk = cols_raw
        .iter()
        .filter(|(_, _, _, pk)| *pk > 0)
        .min_by_key(|(_, _, _, pk)| *pk)
        .map(|(n, _, _, _)| n.clone())
        .unwrap_or_else(|| cols_raw[0].0.clone());
    let columns = cols_raw
        .into_iter()
        .filter(|(n, _, _, _)| !versioned || (n != "version" && n != "updated_at"))
        .map(|(name, ty_raw, notnull, _)| {
            let up = ty_raw.to_ascii_uppercase();
            let ty = if up.contains("INT") {
                ColType::Int
            } else if up.contains("REAL") || up.contains("FLOA") || up.contains("DOUB") {
                ColType::Real
            } else if up.contains("BLOB") {
                ColType::Blob
            } else {
                ColType::Text
            };
            ColSpec { name, ty, nullable: notnull == 0 }
        })
        .collect();
    Ok(Some(TableSpec {
        name: table.to_owned(),
        primary_key: pk,
        columns,
        indexes: Vec::new(),
        versioned,
    }))
}

pub(crate) mod export {
    //! Read-only, bounded-page SQLite implementation of [`crate::export::StoreExportRequest`].

    use crate::backend::{
        validate_noncore_table, validate_store_relative_path, Edge, Node, NodeTagEntry, StoreEvent,
        MAX_STORE_FILE_ACTION_BYTES,
    };
    use crate::export::{
        clamp_export_limit, count_memory_blobs, export_memory_blobs, table_spec_meta_key,
        ExportBlobMeta, ExportEdgeCursor, ExportTableInfo, ExportTableKey, ExportTagCursor,
        StoreExportManifest, StoreExportRequest, StoreExportResult, EXPORT_BLOBS_PREFIX,
        MAX_EXPORT_PAGE_BYTES,
    };
    use crate::orm::{
        is_builtin_store_table, validate_sql_ident, ColType, IndexSpec, RowData, SqlVal, TableSpec,
    };
    use crate::sqlite::{
        read_meta_u64_conn, read_sync_meta_conn, row_to_edge, row_to_event, row_to_node, u64_col,
    };
    use crate::sqlite_orm::{
        orm_select_clause, row_to_row_data, sql_val_to_sv, sqlite_introspect_table, sv_col_decode,
    };
    use crate::sqlite_util::sq;
    use rusqlite::{params, params_from_iter, types::Value as Sv, Connection, OptionalExtension};
    use sha2::{Digest, Sha256};
    use std::collections::{BTreeMap, HashMap};
    use std::io::Read;
    use std::path::Path;

    pub(crate) fn sqlite_export_db(
        conn: &Connection,
        registered: &HashMap<String, TableSpec>,
        req: StoreExportRequest,
        blob_count: Option<u64>,
    ) -> Result<StoreExportResult, String> {
        match req {
            StoreExportRequest::Manifest { .. } => {
                export_manifest(conn, registered, blob_count).map(StoreExportResult::Manifest)
            }
            StoreExportRequest::Nodes { after_id, min_updated_at, limit } => {
                export_nodes(conn, after_id.as_deref(), min_updated_at, limit)
            }
            StoreExportRequest::NodeTagEntries { after, limit } => {
                export_tag_entries(conn, after.as_ref(), limit)
            }
            StoreExportRequest::Edges { after, limit } => export_edges(conn, after.as_ref(), limit),
            StoreExportRequest::Events { after_seq, through_seq, limit } => {
                export_events(conn, after_seq, through_seq, limit)
            }
            StoreExportRequest::TableRows { table, after_pk, min_updated_at, limit } => {
                export_table_rows(conn, registered, &table, after_pk, min_updated_at, limit)
            }
            StoreExportRequest::TableKeys { table, after_pk, limit } => {
                export_table_keys(conn, registered, &table, after_pk, limit)
            }
            StoreExportRequest::Blobs { .. } => {
                Err("internal error: blobs export handled outside SQLite connection".into())
            }
        }
    }

    pub(crate) fn sqlite_count_blobs(
        store_path: Option<&Path>,
        mem_files: &HashMap<String, Vec<u8>>,
    ) -> Result<u64, String> {
        let Some(base_dir) = store_path.and_then(Path::parent) else {
            return Ok(count_memory_blobs(mem_files.keys()));
        };
        let paths = collect_disk_blob_paths(base_dir)?;
        Ok(paths.len() as u64)
    }

    pub(crate) fn sqlite_export_blobs(
        store_path: Option<&Path>,
        mem_files: &HashMap<String, Vec<u8>>,
        after_path: Option<&str>,
        limit: Option<usize>,
    ) -> Result<StoreExportResult, String> {
        let Some(base_dir) = store_path.and_then(Path::parent) else {
            let sorted: BTreeMap<String, Vec<u8>> = mem_files
                .iter()
                .filter(|(k, _)| k.starts_with(EXPORT_BLOBS_PREFIX))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            return Ok(export_memory_blobs(&sorted, after_path, limit));
        };
        let cap = clamp_export_limit(limit);
        let paths = collect_disk_blob_paths(base_dir)?;
        let start = match after_path {
            Some(cur) => paths.partition_point(|p| p.as_str() <= cur),
            None => 0,
        };
        let slice = &paths[start..];
        let has_more = slice.len() > cap;
        let take = slice.len().min(cap);
        let mut rows = Vec::with_capacity(take);
        for rel in &slice[..take] {
            let full = base_dir.join(rel);
            let (sha256, size_bytes) = hash_regular_file(&full, rel)?;
            rows.push(ExportBlobMeta { path: rel.clone(), sha256, size_bytes });
        }
        let next_cursor = has_more.then(|| rows.last().map(|r| r.path.clone())).flatten();
        Ok(StoreExportResult::Blobs { rows, next_cursor })
    }

    fn collect_disk_blob_paths(base_dir: &Path) -> Result<Vec<String>, String> {
        let blobs_root = base_dir.join("blobs");
        match std::fs::symlink_metadata(&blobs_root) {
            Ok(m) => {
                if m.file_type().is_symlink() || !m.is_dir() {
                    return Err(format!(
                        "refusing non-directory or symlink blobs root '{}'",
                        blobs_root.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("stat '{}': {e}", blobs_root.display())),
        }
        let mut out = Vec::new();
        let mut stack = vec![(blobs_root, "blobs".to_string())];
        while let Some((dir, rel_prefix)) = stack.pop() {
            let rd = std::fs::read_dir(&dir)
                .map_err(|e| format!("read_dir '{}': {e}", dir.display()))?;
            for entry in rd {
                let entry = entry.map_err(|e| format!("read_dir entry '{}': {e}", dir.display()))?;
                let name_os = entry.file_name();
                let Some(name) = name_os.to_str() else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                let path = entry.path();
                let meta = std::fs::symlink_metadata(&path)
                    .map_err(|e| format!("stat '{}': {e}", path.display()))?;
                if meta.file_type().is_symlink() {
                    continue;
                }
                let rel = format!("{rel_prefix}/{name}");
                if meta.is_dir() {
                    stack.push((path, rel));
                } else if meta.is_file() {
                    let clean = validate_store_relative_path(&rel)?;
                    out.push(clean);
                }
            }
        }
        out.sort();
        Ok(out)
    }

    fn hash_regular_file(path: &Path, rel: &str) -> Result<(String, u64), String> {
        let meta =
            std::fs::symlink_metadata(path).map_err(|e| format!("stat blob '{rel}': {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("refusing non-regular blob '{rel}'"));
        }
        if meta.len() > MAX_STORE_FILE_ACTION_BYTES as u64 {
            return Err(format!(
                "blob '{rel}' exceeds {MAX_STORE_FILE_ACTION_BYTES} bytes limit (got {})",
                meta.len()
            ));
        }
        let mut file = std::fs::File::open(path).map_err(|e| format!("open blob '{rel}': {e}"))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = file.read(&mut buf).map_err(|e| format!("read blob '{rel}': {e}"))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > MAX_STORE_FILE_ACTION_BYTES as u64 {
                return Err(format!(
                    "blob '{rel}' exceeds {MAX_STORE_FILE_ACTION_BYTES} bytes limit"
                ));
            }
            hasher.update(&buf[..n]);
        }
        Ok((hex::encode(hasher.finalize()), total))
    }

    fn load_persisted_table_spec(conn: &Connection, table: &str) -> Result<Option<TableSpec>, String> {
        let key = table_spec_meta_key(table);
        let raw: Option<String> = conn
            .query_row("SELECT value FROM store_meta WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .map_err(sq("export load table_spec"))?;
        let Some(json) = raw else {
            return Ok(None);
        };
        let spec: TableSpec = serde_json::from_str(&json)
            .map_err(|e| format!("corrupt persisted table spec for '{table}': {e}"))?;
        Ok(Some(spec))
    }

    fn introspect_indexes(conn: &Connection, spec: &TableSpec) -> Result<Vec<IndexSpec>, String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA index_list({})", spec.name))
            .map_err(sq("pragma index_list"))?;
        let list: Vec<(String, i64, String, i64)> = stmt
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map_err(sq("pragma index_list query"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sq("pragma index_list rows"))?;
        let mut out = Vec::new();
        for (idx_name, unique, origin, partial) in list {
            if origin != "c" || partial != 0 || validate_sql_ident("index", &idx_name).is_err() {
                continue;
            }
            let mut info_stmt = conn
                .prepare(&format!("PRAGMA index_info({idx_name})"))
                .map_err(sq("pragma index_info"))?;
            let mut cols_raw: Vec<(i64, Option<String>)> = info_stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(2)?)))
                .map_err(sq("pragma index_info query"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sq("pragma index_info rows"))?;
            cols_raw.sort_by_key(|(seqno, _)| *seqno);
            let mut cols = Vec::with_capacity(cols_raw.len());
            let mut valid = !cols_raw.is_empty();
            for (_, cname) in cols_raw {
                match cname {
                    Some(c) if spec.col_type(&c).is_some() => cols.push(c),
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                out.push(IndexSpec { name: idx_name, columns: cols, unique: unique != 0 });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn resolve_export_table_spec(
        conn: &Connection,
        registered: &HashMap<String, TableSpec>,
        table: &str,
    ) -> Result<(TableSpec, bool), String> {
        let clean = validate_noncore_table(table)?;
        let mut physical = sqlite_introspect_table(conn, &clean)?
            .ok_or_else(|| format!("table '{clean}' does not exist"))?;
        let pk_name = physical.primary_key.clone();
        for col in &mut physical.columns {
            if col.name == pk_name {
                col.nullable = false;
            }
        }
        let known = match registered.get(&clean) {
            Some(s) => Some(s.clone()),
            None => load_persisted_table_spec(conn, &clean)?,
        };
        if let Some(mut spec) = known {
            if spec.primary_key == physical.primary_key && spec.versioned == physical.versioned {
                let mut inferred = false;
                let mut affinity_mismatch = false;
                for pcol in &physical.columns {
                    if let Some(kcol) = spec.find_col(&pcol.name) {
                        if kcol.ty.sqlite_affinity() != pcol.ty.sqlite_affinity() {
                            affinity_mismatch = true;
                            break;
                        }
                    } else {
                        spec.columns.push(pcol.clone());
                        if matches!(pcol.ty, ColType::Int | ColType::Text) {
                            inferred = true;
                        }
                    }
                }
                if !affinity_mismatch && spec.validate().is_ok() {
                    return Ok((spec, inferred));
                }
            }
        }
        physical.indexes = introspect_indexes(conn, &physical)?;
        physical.validate()?;
        let inferred = physical
            .columns
            .iter()
            .any(|c| matches!(c.ty, ColType::Int | ColType::Text));
        Ok((physical, inferred))
    }

    fn export_manifest(
        conn: &Connection,
        registered: &HashMap<String, TableSpec>,
        blobs: Option<u64>,
    ) -> Result<StoreExportManifest, String> {
        let sync_meta = read_sync_meta_conn(conn)?;
        let after_cursor = read_meta_u64_conn(conn, "after_cursor", 0)?;
        let (active_nodes, deleted_nodes, max_node_updated_at): (u64, u64, Option<i64>) = conn
            .query_row(
                "SELECT \
                     COALESCE(SUM(CASE WHEN deleted = 0 THEN 1 ELSE 0 END), 0), \
                     COALESCE(SUM(CASE WHEN deleted <> 0 THEN 1 ELSE 0 END), 0), \
                     MAX(updated_at) \
                 FROM nodes",
                [],
                |r| Ok((u64_col(r, 0)?, u64_col(r, 1)?, r.get(2)?)),
            )
            .map_err(sq("export nodes summary"))?;
        let node_tag_entries: u64 = conn
            .query_row("SELECT COUNT(*) FROM node_tag_index", [], |r| u64_col(r, 0))
            .map_err(sq("export tag_index count"))?;
        let edges: u64 = conn
            .query_row("SELECT COUNT(*) FROM edges", [], |r| u64_col(r, 0))
            .map_err(sq("export edges count"))?;
        let (events, min_ev, max_ev): (u64, Option<i64>, Option<i64>) = conn
            .query_row(
                "SELECT COUNT(*), MIN(seq), MAX(seq) FROM events",
                [],
                |r| Ok((u64_col(r, 0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(sq("export events summary"))?;

        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name COLLATE BINARY ASC",
            )
            .map_err(sq("export list tables"))?;
        let names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(sq("export list tables query"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sq("export list tables rows"))?;

        let mut tables = Vec::new();
        for name in names {
            if is_builtin_store_table(&name) {
                continue;
            }
            let (spec, affinity_inferred) = resolve_export_table_spec(conn, registered, &name)?;
            let (row_count, version_sum, max_updated_at) = if spec.versioned {
                let (cnt, vsum, max_ts): (u64, Option<i64>, Option<i64>) = conn
                    .query_row(
                        &format!(
                            "SELECT COUNT(*), COALESCE(SUM(\"version\"), 0), MAX(\"updated_at\") \
                             FROM \"{}\"",
                            spec.name
                        ),
                        [],
                        |r| Ok((u64_col(r, 0)?, r.get(1)?, r.get(2)?)),
                    )
                    .map_err(sq("export table stats"))?;
                (cnt, vsum.and_then(|v| u64::try_from(v).ok()), max_ts)
            } else {
                let cnt: u64 = conn
                    .query_row(&format!("SELECT COUNT(*) FROM \"{}\"", spec.name), [], |r| {
                        u64_col(r, 0)
                    })
                    .map_err(sq("export table count"))?;
                (cnt, None, None)
            };
            tables.push(ExportTableInfo {
                spec,
                row_count,
                version_sum,
                max_updated_at,
                affinity_inferred,
            });
        }

        Ok(StoreExportManifest {
            source_kind: "sqlite".to_string(),
            sync_meta,
            after_cursor,
            active_nodes,
            deleted_nodes,
            node_tag_entries,
            edges,
            events,
            min_event_seq: min_ev.and_then(|v| u64::try_from(v).ok()),
            max_event_seq: max_ev.and_then(|v| u64::try_from(v).ok()),
            max_node_updated_at,
            tables,
            blobs,
        })
    }

    fn export_nodes(
        conn: &Connection,
        after_id: Option<&str>,
        min_updated_at: Option<i64>,
        limit: Option<usize>,
    ) -> Result<StoreExportResult, String> {
        let cap = clamp_export_limit(limit);
        let mut sql = String::from(
            "SELECT id, tags, owner, body, version, updated_at, deleted, \
                    length(id) + length(tags) + length(owner) + length(body) \
             FROM nodes WHERE 1=1",
        );
        let mut args = Vec::new();
        if let Some(cur) = after_id {
            args.push(Sv::Text(cur.to_string()));
            sql.push_str(&format!(" AND id COLLATE BINARY > ?{}", args.len()));
        }
        if let Some(ts) = min_updated_at {
            args.push(Sv::Integer(ts));
            sql.push_str(&format!(" AND updated_at >= ?{}", args.len()));
        }
        args.push(Sv::Integer((cap + 1) as i64));
        sql.push_str(&format!(" ORDER BY id COLLATE BINARY ASC LIMIT ?{}", args.len()));

        let mut stmt = conn.prepare(&sql).map_err(sq("export nodes prepare"))?;
        let iter = stmt
            .query_map(params_from_iter(args), |r| {
                let node = row_to_node(r)?;
                let sz = r.get::<_, i64>(7).unwrap_or(0).max(0) as usize + 64;
                Ok((node, sz))
            })
            .map_err(sq("export nodes query"))?;

        let mut rows: Vec<Node> = Vec::new();
        let mut used = 0usize;
        let mut has_more = false;
        for item in iter {
            let (node, sz) = item.map_err(sq("export nodes row"))?;
            if rows.len() == cap || (!rows.is_empty() && used.saturating_add(sz) > MAX_EXPORT_PAGE_BYTES)
            {
                has_more = true;
                break;
            }
            used = used.saturating_add(sz);
            rows.push(node);
        }
        let next_cursor = has_more.then(|| rows.last().map(|n| n.id.clone())).flatten();
        Ok(StoreExportResult::Nodes { rows, next_cursor })
    }

    fn export_tag_entries(
        conn: &Connection,
        after: Option<&ExportTagCursor>,
        limit: Option<usize>,
    ) -> Result<StoreExportResult, String> {
        let cap = clamp_export_limit(limit);
        let mut sql =
            String::from("SELECT tag, node_id, source, created_at FROM node_tag_index WHERE 1=1");
        let mut args = Vec::new();
        if let Some(cur) = after {
            args.push(Sv::Text(cur.tag.clone()));
            args.push(Sv::Text(cur.node_id.clone()));
            sql.push_str(
                " AND (tag COLLATE BINARY > ?1 OR (tag COLLATE BINARY = ?1 AND node_id COLLATE BINARY > ?2))",
            );
        }
        args.push(Sv::Integer((cap + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY tag COLLATE BINARY ASC, node_id COLLATE BINARY ASC LIMIT ?{}",
            args.len()
        ));
        let mut stmt = conn.prepare(&sql).map_err(sq("export tag_index prepare"))?;
        let mut rows: Vec<NodeTagEntry> = stmt
            .query_map(params_from_iter(args), |r| {
                Ok(NodeTagEntry {
                    tag: r.get(0)?,
                    node_id: r.get(1)?,
                    source: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })
            .map_err(sq("export tag_index query"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sq("export tag_index rows"))?;
        let has_more = rows.len() > cap;
        rows.truncate(cap);
        let next_cursor = has_more
            .then(|| {
                rows.last()
                    .map(|e| ExportTagCursor { tag: e.tag.clone(), node_id: e.node_id.clone() })
            })
            .flatten();
        Ok(StoreExportResult::NodeTagEntries { rows, next_cursor })
    }

    fn export_edges(
        conn: &Connection,
        after: Option<&ExportEdgeCursor>,
        limit: Option<usize>,
    ) -> Result<StoreExportResult, String> {
        let cap = clamp_export_limit(limit);
        let mut sql = String::from("SELECT src, dst, kind, created_at FROM edges WHERE 1=1");
        let mut args = Vec::new();
        if let Some(cur) = after {
            args.push(Sv::Text(cur.src.clone()));
            args.push(Sv::Text(cur.dst.clone()));
            args.push(Sv::Text(cur.kind.clone()));
            sql.push_str(
                " AND (src COLLATE BINARY > ?1 \
                       OR (src COLLATE BINARY = ?1 AND dst COLLATE BINARY > ?2) \
                       OR (src COLLATE BINARY = ?1 AND dst COLLATE BINARY = ?2 AND kind COLLATE BINARY > ?3))",
            );
        }
        args.push(Sv::Integer((cap + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY src COLLATE BINARY ASC, dst COLLATE BINARY ASC, kind COLLATE BINARY ASC LIMIT ?{}",
            args.len()
        ));
        let mut stmt = conn.prepare(&sql).map_err(sq("export edges prepare"))?;
        let mut rows: Vec<Edge> = stmt
            .query_map(params_from_iter(args), row_to_edge)
            .map_err(sq("export edges query"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sq("export edges rows"))?;
        let has_more = rows.len() > cap;
        rows.truncate(cap);
        let next_cursor = has_more
            .then(|| {
                rows.last().map(|e| ExportEdgeCursor {
                    src: e.src.clone(),
                    dst: e.dst.clone(),
                    kind: e.kind.clone(),
                })
            })
            .flatten();
        Ok(StoreExportResult::Edges { rows, next_cursor })
    }

    fn export_events(
        conn: &Connection,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: Option<usize>,
    ) -> Result<StoreExportResult, String> {
        let cap = clamp_export_limit(limit);
        let mut sql = String::from(
            "SELECT seq, kind, actor, target, payload, created_at, client_op_id, \
                    length(kind) + length(actor) + length(target) + length(payload) \
             FROM events WHERE seq > ?1",
        );
        let mut args = vec![Sv::Integer(after_seq.min(i64::MAX as u64) as i64)];
        if let Some(hi) = through_seq {
            args.push(Sv::Integer(hi.min(i64::MAX as u64) as i64));
            sql.push_str(" AND seq <= ?2");
        }
        args.push(Sv::Integer((cap + 1) as i64));
        sql.push_str(&format!(" ORDER BY seq ASC LIMIT ?{}", args.len()));

        let mut stmt = conn.prepare(&sql).map_err(sq("export events prepare"))?;
        let iter = stmt
            .query_map(params_from_iter(args), |r| {
                let ev = row_to_event(r)?;
                let sz = r.get::<_, i64>(7).unwrap_or(0).max(0) as usize + 64;
                Ok((ev, sz))
            })
            .map_err(sq("export events query"))?;

        let mut rows: Vec<StoreEvent> = Vec::new();
        let mut used = 0usize;
        let mut has_more = false;
        for item in iter {
            let (ev, sz) = item.map_err(sq("export events row"))?;
            if rows.len() == cap || (!rows.is_empty() && used.saturating_add(sz) > MAX_EXPORT_PAGE_BYTES)
            {
                has_more = true;
                break;
            }
            used = used.saturating_add(sz);
            rows.push(ev);
        }
        let next_cursor = has_more.then(|| rows.last().map(|e| e.seq)).flatten();
        Ok(StoreExportResult::Events { rows, next_cursor })
    }

    fn pk_order_expr(spec: &TableSpec) -> String {
        if spec.pk_col().ty == ColType::Text {
            format!("\"{}\" COLLATE BINARY", spec.primary_key)
        } else {
            format!("\"{}\"", spec.primary_key)
        }
    }

    fn approx_row_bytes(row: &RowData) -> usize {
        let mut n = 32usize;
        for (k, v) in &row.columns {
            n = n.saturating_add(k.len() + 8);
            n = n.saturating_add(match v {
                SqlVal::Null | SqlVal::Bool(_) | SqlVal::Int(_) | SqlVal::Real(_) => 16,
                SqlVal::Text(s) => s.len(),
                SqlVal::Blob(b) => b.len().saturating_mul(4),
                SqlVal::Json(j) => j.to_string().len(),
            });
        }
        n
    }

    fn export_table_rows(
        conn: &Connection,
        registered: &HashMap<String, TableSpec>,
        table: &str,
        after_pk: Option<SqlVal>,
        min_updated_at: Option<i64>,
        limit: Option<usize>,
    ) -> Result<StoreExportResult, String> {
        let cap = clamp_export_limit(limit);
        let (spec, _) = resolve_export_table_spec(conn, registered, table)?;
        let physical = sqlite_introspect_table(conn, &spec.name)?;
        let pk_expr = pk_order_expr(&spec);
        let mut sql = format!(
            "SELECT {} FROM \"{}\" WHERE 1=1",
            orm_select_clause(&spec, physical.as_ref()),
            spec.name
        );
        let mut args = Vec::new();
        if let Some(pk) = after_pk {
            let valid = spec.validate_pk(pk)?;
            args.push(sql_val_to_sv(&valid)?);
            sql.push_str(&format!(" AND {pk_expr} > ?{}", args.len()));
        }
        if let Some(ts) = min_updated_at.filter(|_| spec.versioned) {
            args.push(Sv::Integer(ts));
            sql.push_str(&format!(" AND \"updated_at\" >= ?{}", args.len()));
        }
        args.push(Sv::Integer((cap + 1) as i64));
        sql.push_str(&format!(" ORDER BY {pk_expr} ASC LIMIT ?{}", args.len()));

        let mut stmt = conn.prepare(&sql).map_err(sq("export table_rows prepare"))?;
        let iter = stmt
            .query_map(params_from_iter(args), |r| row_to_row_data(r, &spec))
            .map_err(sq("export table_rows query"))?;

        let mut rows: Vec<RowData> = Vec::new();
        let mut used = 0usize;
        let mut has_more = false;
        for item in iter {
            let row = item.map_err(sq("export table_rows row"))?;
            let sz = approx_row_bytes(&row);
            if rows.len() == cap || (!rows.is_empty() && used.saturating_add(sz) > MAX_EXPORT_PAGE_BYTES)
            {
                has_more = true;
                break;
            }
            used = used.saturating_add(sz);
            rows.push(row);
        }
        let next_cursor = has_more
            .then(|| rows.last().and_then(|r| r.columns.get(&spec.primary_key).cloned()))
            .flatten();
        Ok(StoreExportResult::TableRows { rows, next_cursor })
    }

    fn export_table_keys(
        conn: &Connection,
        registered: &HashMap<String, TableSpec>,
        table: &str,
        after_pk: Option<SqlVal>,
        limit: Option<usize>,
    ) -> Result<StoreExportResult, String> {
        let cap = clamp_export_limit(limit);
        let (spec, _) = resolve_export_table_spec(conn, registered, table)?;
        let pk_expr = pk_order_expr(&spec);
        let pk_ty = spec.pk_col().ty;
        let sel = if spec.versioned {
            format!("\"{}\", \"version\", \"updated_at\"", spec.primary_key)
        } else {
            format!("\"{}\"", spec.primary_key)
        };
        let mut sql = format!("SELECT {sel} FROM \"{}\" WHERE 1=1", spec.name);
        let mut args = Vec::new();
        if let Some(pk) = after_pk {
            let valid = spec.validate_pk(pk)?;
            args.push(sql_val_to_sv(&valid)?);
            sql.push_str(&format!(" AND {pk_expr} > ?{}", args.len()));
        }
        args.push(Sv::Integer((cap + 1) as i64));
        sql.push_str(&format!(" ORDER BY {pk_expr} ASC LIMIT ?{}", args.len()));

        let mut stmt = conn.prepare(&sql).map_err(sq("export table_keys prepare"))?;
        let mut rows: Vec<ExportTableKey> = stmt
            .query_map(params_from_iter(args), |r| {
                let pk = sv_col_decode(r, 0, pk_ty, false)?;
                let (version, updated_at) = if spec.versioned {
                    (Some(u64_col(r, 1)?), Some(r.get::<_, i64>(2)?))
                } else {
                    (None, None)
                };
                Ok(ExportTableKey { pk, version, updated_at })
            })
            .map_err(sq("export table_keys query"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sq("export table_keys rows"))?;
        let has_more = rows.len() > cap;
        rows.truncate(cap);
        let next_cursor = has_more.then(|| rows.last().map(|k| k.pk.clone())).flatten();
        Ok(StoreExportResult::TableKeys { rows, next_cursor })
    }
}

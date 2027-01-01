//! SQLite WAL generic ORM DDL/query/mutation execution helpers.

use crate::backend::{
    parse_table_rev_meta, table_event_payload, table_event_target, table_rev_meta_key, CommitError,
    CommitResult, StoreEventKind, STORE_META_TABLE_REV_PREFIX,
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
use std::collections::{BTreeMap, BTreeSet, HashMap};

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

#[derive(Debug, Clone)]
pub(crate) struct EnsuredTableSpec {
    pub(crate) spec: TableSpec,
    /// `true` only when every column in `spec` is explicitly declared and persisted in
    /// `store_meta` (no cold-introspected or unrequested legacy physical columns).
    pub(crate) fully_declared: bool,
}

fn load_persisted_table_spec_entry(
    conn: &Connection,
    table: &str,
) -> Result<Option<(String, TableSpec)>, String> {
    let key = crate::export::table_spec_meta_key(table);
    let raw: Option<String> = conn
        .query_row("SELECT value FROM store_meta WHERE key = ?1", params![key], |r| r.get(0))
        .optional()
        .map_err(sq("load table_spec meta"))?;
    let Some(json) = raw else {
        return Ok(None);
    };
    let spec: TableSpec = serde_json::from_str(&json)
        .map_err(|e| format!("corrupt persisted table spec for '{table}': {e}"))?;
    if spec.name != table {
        return Err(format!(
            "corrupt persisted table spec for '{table}': name mismatch ('{}')",
            spec.name
        ));
    }
    spec.validate()
        .map_err(|e| format!("corrupt persisted table spec for '{table}': {e}"))?;
    Ok(Some((json, spec)))
}

fn load_persisted_table_spec(conn: &Connection, table: &str) -> Result<Option<TableSpec>, String> {
    load_persisted_table_spec_entry(conn, table).map(|opt| opt.map(|(_, spec)| spec))
}

fn merge_table_spec_additive(prev: &TableSpec, spec: &TableSpec) -> Result<TableSpec, String> {
    if prev.primary_key != spec.primary_key {
        return Err(format!(
            "schema drift on '{}': primary key mismatch (expected '{}', found '{}')",
            spec.name, spec.primary_key, prev.primary_key
        ));
    }
    if prev.versioned && !spec.versioned {
        return Err(format!(
            "schema drift on '{}': cannot downgrade versioned table to unversioned",
            spec.name
        ));
    }
    let mut merged = prev.clone();
    for col in &spec.columns {
        if let Some(cur) = merged.find_col(&col.name) {
            if cur.ty != col.ty {
                return Err(format!(
                    "schema drift on '{}.{}': expected {:?}, found {:?}",
                    spec.name, col.name, col.ty, cur.ty
                ));
            }
        } else {
            merged.columns.push(col.clone());
        }
    }
    for idx in &spec.indexes {
        if !merged.indexes.iter().any(|i| i.name == idx.name) {
            merged.indexes.push(idx.clone());
        }
    }
    if spec.versioned {
        merged.versioned = true;
    }
    merged
        .validate()
        .map_err(|e| format!("schema drift on '{}': {e}", spec.name))?;
    Ok(merged)
}

pub(crate) fn sqlite_ensure_table_tx(
    conn: &mut Connection,
    spec: &TableSpec,
) -> Result<EnsuredTableSpec, String> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sq("ensure_table tx"))?;
    let ensured = sqlite_ensure_table_in_tx(&tx, spec)?;
    tx.commit().map_err(sq("ensure_table commit"))?;
    Ok(ensured)
}

pub(crate) fn sqlite_ensure_table_in_tx(
    tx: &Transaction<'_>,
    spec: &TableSpec,
) -> Result<EnsuredTableSpec, String> {
    crate::backend::validate_noncore_table(&spec.name)?;
    spec.validate()?;
    let prev_entry = load_persisted_table_spec_entry(tx, &spec.name)?;
    let mut existing = HashMap::new();
    let mut pk_cols: Vec<(i64, String)> = Vec::new();
    {
        let mut stmt =
            tx.prepare(&format!("PRAGMA table_info({})", spec.name)).map_err(sq("table_info"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(5)?))
            })
            .map_err(sq("table_info"))?;
        for row in rows {
            let (name, ty, pk_ord) = row.map_err(sq("table_info row"))?;
            if pk_ord > 0 {
                pk_cols.push((pk_ord, name.clone()));
            }
            existing.insert(name, ty.to_ascii_uppercase());
        }
    }
    let mut ddl_changed = false;
    let (declared, effective, fully_declared) = if existing.is_empty() {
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
        (spec.clone(), spec.clone(), true)
    } else {
        pk_cols.sort_by_key(|(ord, _)| *ord);
        if pk_cols.len() != 1 || pk_cols[0].1 != spec.primary_key {
            let found = if pk_cols.is_empty() {
                "<none>".to_string()
            } else {
                pk_cols.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ")
            };
            return Err(format!(
                "schema drift on '{}': primary key mismatch (expected '{}', found '{found}')",
                spec.name, spec.primary_key
            ));
        }
        let physical = sqlite_introspect_table(tx, &spec.name)?
            .ok_or_else(|| format!("schema drift on '{}': missing table_info", spec.name))?;
        let declared = match prev_entry.as_ref() {
            Some((_, prev)) => merge_table_spec_additive(prev, spec)?,
            None => {
                if physical.versioned && !spec.versioned {
                    return Err(format!(
                        "schema drift on '{}': cannot downgrade versioned table to unversioned",
                        spec.name
                    ));
                }
                spec.clone()
            }
        };
        // Retain unrequested physical columns in memory only so later authoritative calls can
        // still refine legacy Int -> Bool or Text -> Json columns absent from store_meta.
        let mut effective = declared.clone();
        for pcol in physical.columns {
            if effective.find_col(&pcol.name).is_none() {
                effective.columns.push(pcol);
            }
        }
        let fully_declared = effective.columns.len() == declared.columns.len();
        if !fully_declared {
            effective
                .validate()
                .map_err(|e| format!("schema drift on '{}': {e}", spec.name))?;
        }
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
        (declared, effective, fully_declared)
    };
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
    persist_table_spec_meta(tx, prev_entry.as_ref().map(|(raw, _)| raw.as_str()), &declared)?;
    if ddl_changed {
        bump_schema_version_conn(tx)?;
    }
    Ok(EnsuredTableSpec { spec: effective, fully_declared })
}

fn persist_table_spec_meta(
    tx: &Transaction<'_>,
    prev_raw: Option<&str>,
    declared: &TableSpec,
) -> Result<(), String> {
    let encoded = serde_json::to_string(declared).map_err(|e| e.to_string())?;
    if prev_raw != Some(encoded.as_str()) {
        let key = crate::export::table_spec_meta_key(&declared.name);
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
        let mut parts: Vec<String> = q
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
        if !q.order_by.iter().any(|o| o.column == spec.primary_key) {
            parts.push(format!("{} ASC", spec.primary_key));
        }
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
        let mut pl = table_event_payload(&spec.name, &pk, row.version, None);
        crate::policy::stamp_table_event_payload_scope(
            &mut pl,
            row.columns.get(crate::policy::SCOPE_ID_FIELD),
        );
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
        let mut pl = table_event_payload(&spec.name, &pk, row.version, Some(&patched_names));
        crate::policy::stamp_table_event_payload_scope(
            &mut pl,
            row.columns.get(crate::policy::SCOPE_ID_FIELD),
        );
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

/// Atomically increments `store_meta['table_rev:<table>']` once per distinct table in sorted order.
pub(crate) fn sqlite_bump_table_revs_tx(
    tx: &Transaction<'_>,
    tables: &BTreeSet<&str>,
) -> Result<(), String> {
    if tables.is_empty() {
        return Ok(());
    }
    let mut stmt = tx
        .prepare_cached(
            "INSERT INTO store_meta (key, value) VALUES (?1, '1') \
             ON CONFLICT(key) DO UPDATE SET \
               value = CAST(CAST(store_meta.value AS INTEGER) + 1 AS TEXT)",
        )
        .map_err(sq("bump table_rev prepare"))?;
    for table in tables {
        stmt.execute(params![table_rev_meta_key(table)])
            .map_err(sq("bump table_rev"))?;
    }
    Ok(())
}

/// Reads monotonic `table_rev:<table>` counters for pre-validated, non-empty `tables` in a single
/// non-DDL statement (one atomic WAL snapshot, zero table-row scans).
pub(crate) fn sqlite_read_table_revs(
    conn: &Connection,
    tables: &[String],
) -> Result<BTreeMap<String, u64>, String> {
    if tables.is_empty() {
        return Ok(BTreeMap::new());
    }
    let placeholders = (1..=tables.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT t.name, m.value \
         FROM sqlite_master AS t \
         LEFT JOIN store_meta AS m ON m.key = '{STORE_META_TABLE_REV_PREFIX}' || t.name \
         WHERE t.type = 'table' AND t.name IN ({placeholders})"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sq("table_revs prepare"))?;
    let rows = stmt
        .query_map(params_from_iter(tables.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(sq("table_revs query"))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (name, raw) = row.map_err(sq("table_revs row"))?;
        let rev = parse_table_rev_meta(&name, raw.as_deref())?;
        out.insert(name, rev);
    }
    Ok(out)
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
        load_persisted_table_spec, orm_select_clause, row_to_row_data, sql_val_to_sv,
        sqlite_introspect_table, sv_col_decode,
    };
    use crate::sqlite_util::sq;
    use rusqlite::{params, params_from_iter, types::Value as Sv, Connection};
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
            let sz = crate::export::approx_row_bytes(&row);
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

    /// Summary of a WAL-safe, read-only SQLite snapshot created by [`backup_sqlite_store`].
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct SqliteBackupReport {
        pub source: String,
        pub dest: String,
        pub store_uid: String,
        pub head_seq: u64,
        pub events_floor_seq: u64,
        pub after_cursor: u64,
        pub size_bytes: u64,
        pub sha256: String,
    }

    /// Per-table parity summary emitted by [`import_export_ndjson_to_sqlite`].
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct SqliteImportTableParity {
        pub table: String,
        pub source_rows: u64,
        pub imported_rows: u64,
        pub in_parity: bool,
    }

    /// Parity report emitted after streaming a `store/export` NDJSON dump into a fresh SQLite DB.
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct SqliteImportReport {
        pub dest: String,
        pub source_kind: String,
        pub source_nodes: u64,
        pub imported_nodes: u64,
        pub source_deleted_nodes: u64,
        pub imported_deleted_nodes: u64,
        pub source_node_tag_entries: u64,
        pub imported_node_tag_entries: u64,
        pub source_edges: u64,
        pub imported_edges: u64,
        pub source_events: u64,
        pub imported_events: u64,
        pub source_head_seq: u64,
        pub head_seq: u64,
        pub source_events_floor_seq: u64,
        pub events_floor_seq: u64,
        pub source_after_cursor: u64,
        pub after_cursor: u64,
        pub source_blobs: u64,
        pub imported_blobs: u64,
        pub tables: Vec<SqliteImportTableParity>,
        pub parity_ok: bool,
    }

    fn set_mode_0600(path: &Path) -> Result<(), String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("chmod 0600 '{}': {e}", path.display()))?;
        }
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    fn sha256_and_size(path: &Path) -> Result<(String, u64), String> {
        let mut f = std::fs::File::open(path)
            .map_err(|e| format!("open '{}' for sha256: {e}", path.display()))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let n = f.read(&mut buf).map_err(|e| format!("read '{}': {e}", path.display()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total += n as u64;
        }
        Ok((hex::encode(hasher.finalize()), total))
    }

    fn verify_quick_check(conn: &Connection, label: &Path) -> Result<(), String> {
        let res: String = conn
            .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
            .map_err(sq("quick_check"))?;
        if res.trim() != "ok" {
            return Err(format!("SQLite quick_check failed for '{}': {res}", label.display()));
        }
        Ok(())
    }

    fn u64_to_i64(label: &str, v: u64) -> Result<i64, String> {
        i64::try_from(v).map_err(|_| format!("{label} value {v} exceeds SQLite i64::MAX"))
    }

    /// Creates a self-contained, WAL-consistent `0600` backup of `src_db` at `dest_db` using
    /// `SQLITE_OPEN_READ_ONLY` + `VACUUM INTO`, verifying `PRAGMA quick_check` before atomically
    /// renaming into place.
    pub fn backup_sqlite_store(src_db: &Path, dest_db: &Path) -> Result<SqliteBackupReport, String> {
        use rusqlite::OpenFlags;
        use std::time::Duration;
        let src_raw = src_db.to_string_lossy();
        if crate::adapter::is_remote_store_target(&src_raw) {
            return Err(format!(
                "sqlite backup requires a local file path, got '{}'",
                crate::adapter::redact_store_uri(&src_raw)
            ));
        }
        if !src_db.is_file() {
            return Err(format!("SQLite source store does not exist: {}", src_db.display()));
        }
        crate::sqlite_util::ensure_sqlite_parent_dir(Some(dest_db))?;
        let parent = dest_db
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let stage_name = format!(
            ".{}.backup.{}.{}.tmp",
            dest_db.file_name().and_then(|n| n.to_str()).unwrap_or("store.db"),
            std::process::id(),
            crate::backend::epoch_now_ms()
        );
        let staged = parent.join(stage_name);
        let _ = std::fs::remove_file(&staged);
        let staged_str = staged
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 backup path '{}'", staged.display()))?
            .to_string();

        let res = (|| -> Result<SqliteBackupReport, String> {
            let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let src = Connection::open_with_flags(src_db, ro_flags).map_err(sq("backup open src"))?;
            src.busy_timeout(Duration::from_millis(crate::sqlite_util::SQLITE_BUSY_TIMEOUT_MS))
                .map_err(sq("backup busy_timeout"))?;
            src.execute("VACUUM INTO ?1", params![&staged_str])
                .map_err(sq("backup VACUUM INTO"))?;
            drop(src);

            set_mode_0600(&staged)?;
            let chk =
                Connection::open_with_flags(&staged, ro_flags).map_err(sq("backup open check"))?;
            verify_quick_check(&chk, &staged)?;
            let sync = read_sync_meta_conn(&chk)?;
            let after_cursor = read_meta_u64_conn(&chk, "after_cursor", 0)?;
            drop(chk);

            let (sha256, size_bytes) = sha256_and_size(&staged)?;
            std::fs::rename(&staged, dest_db).map_err(|e| {
                format!("rename backup '{}' -> '{}': {e}", staged.display(), dest_db.display())
            })?;
            Ok(SqliteBackupReport {
                source: src_db.display().to_string(),
                dest: dest_db.display().to_string(),
                store_uid: sync.store_uid,
                head_seq: sync.head_seq,
                events_floor_seq: sync.events_floor_seq,
                after_cursor,
                size_bytes,
                sha256,
            })
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        res
    }

    fn insert_table_rows_tx(
        tx: &rusqlite::Transaction<'_>,
        spec: &TableSpec,
        rows: &[RowData],
    ) -> Result<(), String> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut cols: Vec<String> = spec.columns.iter().map(|c| format!("\"{}\"", c.name)).collect();
        if spec.versioned {
            cols.push("\"version\"".into());
            cols.push("\"updated_at\"".into());
        }
        let placeholders: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
        let sql = format!(
            "INSERT INTO \"{}\" ({}) VALUES ({})",
            spec.name,
            cols.join(", "),
            placeholders.join(", ")
        );
        let mut stmt = tx.prepare_cached(&sql).map_err(sq("import table prepare"))?;
        for row in rows {
            let mut vals = Vec::with_capacity(cols.len());
            for col in &spec.columns {
                let sv = match row.columns.get(&col.name) {
                    Some(v) => sql_val_to_sv(v)?,
                    None => Sv::Null,
                };
                vals.push(sv);
            }
            if spec.versioned {
                vals.push(Sv::Integer(u64_to_i64("table.version", row.version.unwrap_or(1))?));
                vals.push(Sv::Integer(row.updated_at.unwrap_or(0)));
            }
            stmt.execute(params_from_iter(vals)).map_err(sq("import table insert"))?;
        }
        Ok(())
    }

    fn write_imported_blob(
        base_dir: &Path,
        rel_path: &str,
        expected_sha: &str,
        expected_size: u64,
        data_b64: &str,
    ) -> Result<(), String> {
        use base64::Engine as _;
        if !rel_path.starts_with(EXPORT_BLOBS_PREFIX) {
            return Err(format!("imported blob path '{rel_path}' must start with '{EXPORT_BLOBS_PREFIX}'"));
        }
        let clean = validate_store_relative_path(rel_path)?;
        if expected_size > MAX_STORE_FILE_ACTION_BYTES as u64 {
            return Err(format!(
                "imported blob '{rel_path}' exceeds {MAX_STORE_FILE_ACTION_BYTES} bytes ({expected_size})"
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data_b64.as_bytes())
            .map_err(|e| format!("invalid base64 for blob '{rel_path}': {e}"))?;
        if bytes.len() as u64 != expected_size {
            return Err(format!(
                "imported blob '{rel_path}' size mismatch: expected {expected_size}, got {}",
                bytes.len()
            ));
        }
        let got_sha = hex::encode(Sha256::digest(&bytes));
        if !got_sha.eq_ignore_ascii_case(expected_sha) {
            return Err(format!(
                "imported blob '{rel_path}' sha256 mismatch: expected {expected_sha}, got {got_sha}"
            ));
        }
        let full = base_dir.join(clean);
        write_file_atomic_0600(&full, &bytes)
    }

    pub(super) fn write_file_atomic_0600(path: &Path, content: &[u8]) -> Result<(), String> {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicU64, Ordering};
        static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create dir {}: {e}", parent.display()))?;
        }
        let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
        if let Err(e) = (|| -> std::io::Result<()> {
            file.write_all(content)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            file.sync_all()?;
            Ok(())
        })() {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("failed to write {}: {e}", tmp.display()));
        }
        drop(file);
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("failed to replace {}: {e}", path.display()));
        }
        Ok(())
    }

    /// Losslessly imports a streaming [`crate::export::StoreExportRecord`] NDJSON dump into a
    /// brand-new SQLite database at `dest_db` (plus optional sibling `blobs/`), preserving deleted
    /// node tombstones, `node_tag_index`, `edges`, exact `events.seq` + `sqlite_sequence`,
    /// `events_floor_seq`, `after_cursor`, `store_uid`, `schema_version`, and all ORM tables.
    pub fn import_export_ndjson_to_sqlite(
        reader: &mut impl std::io::BufRead,
        dest_db: &Path,
        include_blobs: bool,
    ) -> Result<SqliteImportReport, String> {
        use crate::export::StoreExportRecord as Rec;
        use rusqlite::TransactionBehavior;
        use std::time::Duration;

        crate::sqlite_util::ensure_sqlite_parent_dir(Some(dest_db))?;
        if dest_db.exists() {
            return Err(format!(
                "sqlite import destination already exists (use a fresh staging path): {}",
                dest_db.display()
            ));
        }
        let base_dir = dest_db
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        // Initialize canonical SQLite schema, indexes, and WAL pragmas without duplicating DDL.
        drop(crate::sqlite::SqliteBackend::open(dest_db)?);
        let mut conn = Connection::open(dest_db).map_err(sq("import open"))?;
        conn.busy_timeout(Duration::from_millis(crate::sqlite_util::SQLITE_BUSY_TIMEOUT_MS))
            .map_err(sq("import busy_timeout"))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = OFF;")
            .map_err(sq("import pragmas"))?;

        let mut line = String::new();
        let manifest = loop {
            line.clear();
            if reader.read_line(&mut line).map_err(|e| format!("read export stream: {e}"))? == 0 {
                return Err("export NDJSON stream is empty (missing manifest)".into());
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Rec>(trimmed)
                .map_err(|e| format!("decode export manifest record: {e}"))?
            {
                Rec::Manifest { manifest } => break manifest,
                _ => return Err("first export NDJSON record must be 'manifest'".into()),
            }
        };

        let mut specs: HashMap<String, TableSpec> = HashMap::with_capacity(manifest.tables.len());
        let mut registered: HashMap<String, TableSpec> = HashMap::new();
        for info in &manifest.tables {
            let ensured = crate::sqlite_orm::sqlite_ensure_table_tx(&mut conn, &info.spec)?;
            if info.affinity_inferred {
                let key = table_spec_meta_key(&info.spec.name);
                conn.execute("DELETE FROM store_meta WHERE key = ?1", params![key])
                    .map_err(sq("clear inferred table_spec"))?;
            } else if ensured.fully_declared {
                registered.insert(info.spec.name.clone(), ensured.spec.clone());
            }
            specs.insert(info.spec.name.clone(), ensured.spec);
        }

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sq("import begin tx"))?;
        let mut saw_end = false;
        let mut written_blobs = std::collections::BTreeSet::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).map_err(|e| format!("read export stream: {e}"))? == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if saw_end {
                return Err("unexpected trailing record after export 'end' sentinel".into());
            }
            let rec: Rec = serde_json::from_str(trimmed)
                .map_err(|e| format!("decode export NDJSON record: {e}"))?;
            match rec {
                Rec::Manifest { .. } => {
                    return Err("duplicate 'manifest' record in export NDJSON stream".into());
                }
                Rec::Nodes { rows } => {
                    let mut stmt = tx
                        .prepare_cached(
                            "INSERT INTO nodes (id, tags, owner, body, version, updated_at, deleted) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )
                        .map_err(sq("import nodes prepare"))?;
                    for n in rows {
                        let tags = serde_json::to_string(&n.tags).map_err(|e| e.to_string())?;
                        let body = serde_json::to_string(&n.body).map_err(|e| e.to_string())?;
                        stmt.execute(params![
                            n.id,
                            tags,
                            n.owner,
                            body,
                            u64_to_i64("node.version", n.version)?,
                            n.updated_at,
                            i64::from(n.deleted),
                        ])
                        .map_err(sq("import node insert"))?;
                    }
                }
                Rec::NodeTagEntries { rows } => {
                    let mut stmt = tx
                        .prepare_cached(
                            "INSERT INTO node_tag_index (tag, node_id, source, created_at) \
                             VALUES (?1, ?2, ?3, ?4)",
                        )
                        .map_err(sq("import tags prepare"))?;
                    for t in rows {
                        stmt.execute(params![t.tag, t.node_id, t.source, t.created_at])
                            .map_err(sq("import tag insert"))?;
                    }
                }
                Rec::Edges { rows } => {
                    let mut stmt = tx
                        .prepare_cached(
                            "INSERT INTO edges (src, dst, kind, created_at) VALUES (?1, ?2, ?3, ?4)",
                        )
                        .map_err(sq("import edges prepare"))?;
                    for e in rows {
                        stmt.execute(params![e.src, e.dst, e.kind, e.created_at])
                            .map_err(sq("import edge insert"))?;
                    }
                }
                Rec::Events { rows } => {
                    let mut stmt = tx
                        .prepare_cached(
                            "INSERT INTO events (seq, kind, actor, target, payload, created_at, client_op_id) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )
                        .map_err(sq("import events prepare"))?;
                    for ev in rows {
                        let payload =
                            serde_json::to_string(&ev.payload).map_err(|e| e.to_string())?;
                        stmt.execute(params![
                            u64_to_i64("event.seq", ev.seq)?,
                            ev.kind,
                            ev.actor,
                            ev.target,
                            payload,
                            ev.created_at,
                            ev.client_op_id,
                        ])
                        .map_err(sq("import event insert"))?;
                    }
                }
                Rec::TableRows { table, rows } => {
                    let spec = specs.get(&table).ok_or_else(|| {
                        format!("export stream contains undeclared table '{table}'")
                    })?;
                    insert_table_rows_tx(&tx, spec, &rows)?;
                }
                Rec::Blob { path, sha256, size_bytes, data_b64 } => {
                    if include_blobs {
                        write_imported_blob(base_dir, &path, &sha256, size_bytes, &data_b64)?;
                        written_blobs.insert(path);
                    }
                }
                Rec::End => saw_end = true,
            }
        }
        if !saw_end {
            return Err("export NDJSON stream truncated (missing 'end' sentinel)".into());
        }

        let put_meta = |k: &str, v: &str| -> Result<(), String> {
            tx.execute(
                "INSERT INTO store_meta (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
            .map(|_| ())
            .map_err(sq("import store_meta"))
        };
        if !manifest.sync_meta.store_uid.trim().is_empty() {
            put_meta("store_uid", manifest.sync_meta.store_uid.trim())?;
        }
        put_meta("schema_version", &manifest.sync_meta.schema_version.max(1).to_string())?;
        put_meta("events_floor_seq", &manifest.sync_meta.events_floor_seq.to_string())?;
        put_meta("after_cursor", &manifest.after_cursor.to_string())?;
        let head_seq = manifest.sync_meta.head_seq;
        tx.execute("DELETE FROM sqlite_sequence WHERE name = 'events'", [])
            .map_err(sq("import clear sqlite_sequence"))?;
        if head_seq > 0 {
            tx.execute(
                "INSERT INTO sqlite_sequence (name, seq) VALUES ('events', ?1)",
                params![u64_to_i64("head_seq", head_seq)?],
            )
            .map_err(sq("import set sqlite_sequence"))?;
        }
        tx.commit().map_err(sq("import commit"))?;

        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(sq("import checkpoint"))?;
        verify_quick_check(&conn, dest_db)?;

        let got_blob_count = if include_blobs {
            Some(sqlite_count_blobs(Some(dest_db), &HashMap::new())?)
        } else {
            None
        };
        let got = export_manifest(&conn, &registered, got_blob_count)?;
        drop(conn);
        set_mode_0600(dest_db)?;

        let got_tables: BTreeMap<&str, &ExportTableInfo> =
            got.tables.iter().map(|t| (t.spec.name.as_str(), t)).collect();
        let mut tables = Vec::with_capacity(manifest.tables.len());
        let mut tables_ok = got.tables.len() == manifest.tables.len();
        for src_t in &manifest.tables {
            let (imp_rows, ok) = match got_tables.get(src_t.spec.name.as_str()) {
                Some(gt) => (
                    gt.row_count,
                    gt.row_count == src_t.row_count
                        && gt.version_sum == src_t.version_sum
                        && gt.max_updated_at == src_t.max_updated_at,
                ),
                None => (0, false),
            };
            tables_ok &= ok;
            tables.push(SqliteImportTableParity {
                table: src_t.spec.name.clone(),
                source_rows: src_t.row_count,
                imported_rows: imp_rows,
                in_parity: ok,
            });
        }
        let source_blobs = if include_blobs { manifest.blobs.unwrap_or(0) } else { 0 };
        let imported_blobs = got_blob_count.unwrap_or(0);
        let blobs_ok = !include_blobs
            || (manifest.blobs.is_some()
                && imported_blobs == source_blobs
                && written_blobs.len() as u64 == source_blobs);
        let parity_ok = tables_ok
            && blobs_ok
            && got.active_nodes == manifest.active_nodes
            && got.deleted_nodes == manifest.deleted_nodes
            && got.node_tag_entries == manifest.node_tag_entries
            && got.edges == manifest.edges
            && got.events == manifest.events
            && got.sync_meta.head_seq == manifest.sync_meta.head_seq
            && got.sync_meta.events_floor_seq == manifest.sync_meta.events_floor_seq
            && got.after_cursor == manifest.after_cursor;

        Ok(SqliteImportReport {
            dest: dest_db.display().to_string(),
            source_kind: manifest.source_kind,
            source_nodes: manifest.active_nodes,
            imported_nodes: got.active_nodes,
            source_deleted_nodes: manifest.deleted_nodes,
            imported_deleted_nodes: got.deleted_nodes,
            source_node_tag_entries: manifest.node_tag_entries,
            imported_node_tag_entries: got.node_tag_entries,
            source_edges: manifest.edges,
            imported_edges: got.edges,
            source_events: manifest.events,
            imported_events: got.events,
            source_head_seq: manifest.sync_meta.head_seq,
            head_seq: got.sync_meta.head_seq,
            source_events_floor_seq: manifest.sync_meta.events_floor_seq,
            events_floor_seq: got.sync_meta.events_floor_seq,
            source_after_cursor: manifest.after_cursor,
            after_cursor: got.after_cursor,
            source_blobs,
            imported_blobs,
            tables,
            parity_ok,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{CommitOp, StoreBackend};
    use crate::sqlite::{CompactOptions, SqliteBackend};

    #[test]
    fn sqlite_table_revs_preexisting_readonly_compact_and_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy.db");
        let spec = TableSpec {
            name: "legacy_kv".into(),
            primary_key: "id".into(),
            columns: vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("val", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: false,
        };
        let backend = SqliteBackend::open(&db_path).unwrap();
        backend.ensure_table_spec(&spec).unwrap();
        // Simulate a table populated before `table_rev:` counters existed (no `store_meta` row).
        {
            let raw = Connection::open(&db_path).unwrap();
            raw.execute(
                "INSERT INTO legacy_kv (id, val) VALUES ('k1', 'before')",
                [],
            )
            .unwrap();
            let cnt: i64 = raw
                .query_row(
                    "SELECT COUNT(*) FROM store_meta WHERE key = ?1",
                    params![table_rev_meta_key("legacy_kv")],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(cnt, 0);
        }

        let ro = SqliteBackend::open_read_only(&db_path).unwrap();
        assert_eq!(ro.table_revs(&[]).unwrap(), Some(BTreeMap::new()));
        assert_eq!(
            ro.table_revs(&["legacy_kv".into(), "absent_kv".into()]).unwrap(),
            Some(BTreeMap::from([("legacy_kv".into(), 0)]))
        );
        drop(ro);

        // First silent write bumps 0 -> 1; silent delete bumps 1 -> 2.
        backend
            .commit(
                &[],
                &[CommitOp::TablePatch {
                    table: "legacy_kv".into(),
                    pk: SqlVal::Text("k1".into()),
                    fields: BTreeMap::from([("val".into(), SqlVal::Text("after".into()))]),
                    actor: "human:alice".into(),
                    silent: true,
                }],
            )
            .unwrap();
        assert_eq!(
            backend.table_revs(&["legacy_kv".into()]).unwrap(),
            Some(BTreeMap::from([("legacy_kv".into(), 1)]))
        );
        backend
            .commit(
                &[],
                &[CommitOp::TableDelete {
                    table: "legacy_kv".into(),
                    pk: SqlVal::Text("k1".into()),
                    actor: "human:alice".into(),
                    silent: true,
                }],
            )
            .unwrap();
        assert_eq!(
            backend.table_revs(&["legacy_kv".into()]).unwrap(),
            Some(BTreeMap::from([("legacy_kv".into(), 2)]))
        );

        // `compact` with `drop_empty_tables` bumps and retains the counter across recreate.
        let rep = backend
            .compact(&CompactOptions {
                drop_empty_tables: vec!["legacy_kv".into()],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rep.tables_dropped, vec!["legacy_kv".to_string()]);
        assert_eq!(
            backend.table_revs(&["legacy_kv".into()]).unwrap(),
            Some(BTreeMap::new())
        );
        drop(backend);
        let reopened = SqliteBackend::open(&db_path).unwrap();
        reopened.ensure_table_spec(&spec).unwrap();
        assert_eq!(
            reopened.table_revs(&["legacy_kv".into()]).unwrap(),
            Some(BTreeMap::from([("legacy_kv".into(), 3)]))
        );

        // Corrupt persisted counter fails closed instead of silently returning 0.
        {
            let raw = Connection::open(&db_path).unwrap();
            raw.execute(
                "UPDATE store_meta SET value = 'bogus' WHERE key = ?1",
                params![table_rev_meta_key("legacy_kv")],
            )
            .unwrap();
        }
        assert!(reopened
            .table_revs(&["legacy_kv".into()])
            .unwrap_err()
            .contains("corrupt store_meta.table_rev:legacy_kv"));
    }

    #[test]
    fn write_file_atomic_0600_forces_mode_and_cleans_up_on_rename_error() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("blob.bin");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        super::export::write_file_atomic_0600(&target, b"fresh-bytes").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"fresh-bytes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let blocking_dir = dir.path().join("is_dir");
        std::fs::create_dir(&blocking_dir).unwrap();
        assert!(super::export::write_file_atomic_0600(&blocking_dir, b"nope").is_err());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }
}

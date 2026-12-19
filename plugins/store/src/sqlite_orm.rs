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

fn sv_col_decode(r: &Row<'_>, idx: usize, ty: ColType, nullable: bool) -> rusqlite::Result<SqlVal> {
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

fn orm_select_clause(spec: &TableSpec, existing: Option<&TableSpec>) -> String {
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

fn row_to_row_data(r: &Row<'_>, spec: &TableSpec) -> rusqlite::Result<RowData> {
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
    if ddl_changed {
        bump_schema_version_conn(&tx)?;
    }
    tx.commit().map_err(sq("ensure_table commit"))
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

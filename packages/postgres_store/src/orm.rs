//! Native PostgreSQL `TableSpec` DDL, `store_tables` catalog management, parameterized queries,
//! and atomic `Precondition::TableVersion` CAS mutations (`UPDATE ... WHERE version = $N RETURNING version`).

use crate::backend::queries::QueryExec;
use crate::driver::{CommitTxFailure, PgError, PgRow, PgTx, PgValue, ReadTxFailure};
use crate::schema::{
    advisory_lock_key, qualify_table, quote_ident, validate_dynamic_table_name, validate_pg_schema,
};
use impromptu_core::state::{
    cas_conflict, table_event_payload, table_event_target, table_rev_meta_key, validate_sql_ident,
    ColSpec, ColType, CommitError, DeletedRowRef, FilterOp, RowData, SqlVal, TableQuery, TableSpec,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Physical PostgreSQL column name used when a dynamic ORM [`TableSpec`] declares a logical
/// column named `"scope"` (avoiding collision with the tenant partition column `"scope"`).
pub const ESCAPED_SCOPE_COLUMN: &str = "__imp_col_scope";
const AFFINITY_INFERRED_META_PREFIX: &str = "__imp_affinity_inferred__:";

/// Maps a logical ORM column name to its physical PostgreSQL column name.
pub fn pg_physical_col_name(logical: &str) -> &str {
    if logical == "scope" {
        ESCAPED_SCOPE_COLUMN
    } else {
        logical
    }
}

/// Validates and quotes a logical ORM column identifier, mapping `"scope"` to
/// [`ESCAPED_SCOPE_COLUMN`] so it never collides with the tenant partition column `"scope"`.
pub fn quote_col_ident(label: &str, logical: &str) -> Result<String, String> {
    let ident = validate_sql_ident(label, logical)?;
    if ident == ESCAPED_SCOPE_COLUMN {
        return Err(format!(
            "{label} '{ident}' is reserved for internal postgres_store column escaping"
        ));
    }
    Ok(format!("\"{}\"", pg_physical_col_name(ident)))
}

fn affinity_meta_key(table: &str) -> String {
    format!("{AFFINITY_INFERRED_META_PREFIX}{table}")
}

fn is_affinity_refinement(from: ColType, to: ColType) -> bool {
    matches!(
        (from, to),
        (ColType::Int, ColType::Bool) | (ColType::Text, ColType::Json)
    )
}

fn has_affinity_candidate(stored: &TableSpec, requested: &TableSpec) -> bool {
    requested.columns.iter().any(|rc| {
        stored
            .find_col(&rc.name)
            .is_some_and(|sc| is_affinity_refinement(sc.ty, rc.ty))
    })
}

fn decode_inferred_cols(
    rows: &[PgRow],
    scope: &str,
    table: &str,
) -> Result<BTreeSet<String>, PgError> {
    let Some(row) = rows.first() else {
        return Ok(BTreeSet::new());
    };
    let raw = row.get_text(0).map_err(PgError::Query)?;
    serde_json::from_str::<BTreeSet<String>>(&raw).map_err(|e| {
        PgError::Query(format!(
            "corrupt affinity metadata for table '{table}' (scope '{scope}'): {e}"
        ))
    })
}

pub(crate) async fn load_inferred_cols_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
) -> Result<BTreeSet<String>, PgError> {
    let meta_tbl = qualify_table(pg_schema, "store_meta").map_err(PgError::Query)?;
    let sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let rows = tx
        .query(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::text(affinity_meta_key(table)),
            ],
        )
        .await?;
    decode_inferred_cols(&rows, scope, table)
}

async fn load_inferred_cols_exec(
    exec: &mut QueryExec<'_>,
    pg_schema: &str,
    scope: &str,
    table: &str,
) -> Result<BTreeSet<String>, ReadTxFailure> {
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let rows = exec
        .query(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::text(affinity_meta_key(table)),
            ],
        )
        .await?;
    decode_inferred_cols(&rows, scope, table).map_err(ReadTxFailure::from)
}

async fn save_inferred_cols_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
    cols: &BTreeSet<String>,
) -> Result<(), PgError> {
    let meta_tbl = qualify_table(pg_schema, "store_meta").map_err(PgError::Query)?;
    let key = affinity_meta_key(table);
    if cols.is_empty() {
        let sql = format!("DELETE FROM {meta_tbl} WHERE scope = $1 AND key = $2");
        tx.execute(&sql, &[PgValue::text(scope), PgValue::text(key)])
            .await?;
        return Ok(());
    }
    let raw = serde_json::to_string(cols).map_err(|e| PgError::Query(e.to_string()))?;
    let sql = format!(
        "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
         ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
    );
    tx.execute(
        &sql,
        &[PgValue::text(scope), PgValue::text(key), PgValue::text(raw)],
    )
    .await?;
    Ok(())
}

/// Atomically increments `store_meta` `table_rev:<table>` once per distinct table in sorted
/// `BTreeSet` order (always after ORM row/table mutations and before `head_seq` /
/// `schema_version` locks to avoid deadlocks across concurrent commits).
pub(crate) async fn bump_table_revs_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    tables: &BTreeSet<&str>,
) -> Result<(), PgError> {
    if tables.is_empty() {
        return Ok(());
    }
    let meta_tbl = qualify_table(pg_schema, "store_meta").map_err(PgError::Query)?;
    let sql = format!(
        "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, '1') \
         ON CONFLICT (scope, key) DO UPDATE SET \
           value = ({meta_tbl}.value::BIGINT + 1)::TEXT"
    );
    for table in tables {
        tx.execute(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::text(table_rev_meta_key(table)),
            ],
        )
        .await?;
    }
    Ok(())
}

/// Maps an [`impromptu_core::state::ColType`] to its native PostgreSQL column type.
pub const fn pg_col_type(ty: ColType) -> &'static str {
    match ty {
        ColType::Text => "TEXT",
        ColType::Int => "BIGINT",
        ColType::Real => "DOUBLE PRECISION",
        ColType::Bool => "BOOLEAN",
        ColType::Blob => "BYTEA",
        ColType::Json => "JSONB",
    }
}

/// Default SQL literal used when adding a new `NOT NULL` column to an existing dynamic table.
pub const fn pg_default_literal(ty: ColType) -> &'static str {
    match ty {
        ColType::Text => "''",
        ColType::Int => "0",
        ColType::Real => "0.0",
        ColType::Bool => "FALSE",
        ColType::Blob => "'\\x'::BYTEA",
        ColType::Json => "'null'::JSONB",
    }
}

/// Converts a typed [`SqlVal`] into a typed [`PgValue`], preserving column type on `NULL`.
pub fn sql_val_to_pg(val: &SqlVal, ty: ColType) -> Result<PgValue, String> {
    if val.is_null() {
        return Ok(match ty {
            ColType::Text => PgValue::Text(None),
            ColType::Int => PgValue::Int64(None),
            ColType::Real => PgValue::Float64(None),
            ColType::Bool => PgValue::Bool(None),
            ColType::Blob => PgValue::Bytes(None),
            ColType::Json => PgValue::Jsonb(None),
        });
    }
    match (ty, val) {
        (ColType::Text, SqlVal::Text(s)) => {
            reject_nul_text(s)?;
            Ok(PgValue::text(s.clone()))
        }
        (ColType::Int, SqlVal::Int(i)) => Ok(PgValue::int64(*i)),
        (ColType::Real, SqlVal::Real(f)) => {
            if !f.is_finite() {
                return Err(format!(
                    "REAL value must be finite (got {f}); NaN and Infinity are not permitted"
                ));
            }
            Ok(PgValue::float64(*f))
        }
        (ColType::Bool, SqlVal::Bool(b)) => Ok(PgValue::bool(*b)),
        (ColType::Blob, SqlVal::Blob(b)) => Ok(PgValue::bytes(b.clone())),
        (ColType::Json, SqlVal::Json(v)) => {
            reject_nul_json(v)?;
            Ok(PgValue::jsonb(v.clone()))
        }
        _ => Err(format!("expected {ty:?}, got {val:?}")),
    }
}

pub fn reject_nul_text(s: &str) -> Result<(), String> {
    if s.contains('\0') {
        return Err("PostgreSQL TEXT/JSONB values cannot contain NUL (\\u0000) bytes".into());
    }
    Ok(())
}

pub fn reject_nul_json(v: &Value) -> Result<(), String> {
    match v {
        Value::String(s) => reject_nul_text(s),
        Value::Array(arr) => {
            for item in arr {
                reject_nul_json(item)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, val) in map {
                reject_nul_text(k)?;
                reject_nul_json(val)?;
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

pub(crate) fn pg_decode_col(
    row: &PgRow,
    idx: usize,
    ty: ColType,
    nullable: bool,
) -> Result<SqlVal, String> {
    if row.is_null(idx)? {
        if nullable {
            return Ok(SqlVal::Null);
        }
        return Err(format!(
            "column {idx}: unexpected NULL in NOT NULL {ty:?} column"
        ));
    }
    Ok(match ty {
        ColType::Text => SqlVal::Text(row.get_text(idx)?),
        ColType::Int => SqlVal::Int(row.get_i64(idx)?),
        ColType::Real => SqlVal::Real(row.get_f64(idx)?),
        ColType::Bool => SqlVal::Bool(row.get_bool(idx)?),
        ColType::Blob => SqlVal::Blob(row.get_bytes(idx)?),
        ColType::Json => SqlVal::Json(row.get_jsonb(idx)?),
    })
}

pub(crate) fn decode_row_data(row: &PgRow, spec: &TableSpec) -> Result<RowData, String> {
    let mut columns = BTreeMap::new();
    for (idx, col) in spec.columns.iter().enumerate() {
        columns.insert(
            col.name.clone(),
            pg_decode_col(row, idx, col.ty, col.nullable)?,
        );
    }
    let (version, updated_at) = if spec.versioned {
        let base = spec.columns.len();
        (Some(row.get_u64(base)?), Some(row.get_i64(base + 1)?))
    } else {
        (None, None)
    };
    Ok(RowData {
        columns,
        version,
        updated_at,
    })
}

/// Builds deterministic, idempotent DDL statements (`CREATE TABLE IF NOT EXISTS` + scoped indexes)
/// for a validated [`TableSpec`].
pub fn build_table_ddl(pg_schema: &str, spec: &TableSpec) -> Result<Vec<String>, String> {
    spec.validate()?;
    validate_pg_schema(pg_schema)?;
    validate_dynamic_table_name(&spec.name)?;
    if spec.columns.iter().any(|c| c.name == ESCAPED_SCOPE_COLUMN) {
        return Err(format!(
            "table '{}' cannot declare reserved internal column '{ESCAPED_SCOPE_COLUMN}'",
            spec.name
        ));
    }
    let qt = qualify_table(pg_schema, &spec.name)?;
    let pk_q = quote_col_ident("primary_key", &spec.primary_key)?;
    let mut col_defs = vec!["\"scope\" TEXT NOT NULL".to_string()];
    for col in &spec.columns {
        let cq = quote_col_ident("column", &col.name)?;
        let ty = pg_col_type(col.ty);
        if col.name == spec.primary_key {
            col_defs.push(format!("{cq} {ty} NOT NULL"));
        } else if col.nullable {
            col_defs.push(format!("{cq} {ty}"));
        } else {
            // Mirror `ALTER TABLE ... ADD COLUMN ... NOT NULL DEFAULT <lit>` so sibling scopes
            // registered at an older subset of columns can still insert their scoped rows without
            // hitting `23502` on peer-added columns (per-scope required-column validation remains
            // strictly enforced in `apply_table_put_tx`).
            col_defs.push(format!(
                "{cq} {ty} NOT NULL DEFAULT {}",
                pg_default_literal(col.ty)
            ));
        }
    }
    if spec.versioned {
        col_defs.push("\"version\" BIGINT NOT NULL DEFAULT 1 CHECK (\"version\" >= 1)".into());
        col_defs.push("\"updated_at\" BIGINT NOT NULL DEFAULT 0".into());
    }
    col_defs.push(format!("PRIMARY KEY (\"scope\", {pk_q})"));

    let mut stmts = vec![format!(
        "CREATE TABLE IF NOT EXISTS {qt} ({})",
        col_defs.join(", ")
    )];
    for idx in &spec.indexes {
        validate_sql_ident("index", &idx.name)?;
        let idx_q = quote_ident("index", &idx.name)?;
        // Non-unique single-column JSONB indexes use `GIN (col jsonb_path_ops)` for native `@>`
        // containment and to avoid PostgreSQL's 2704-byte B-tree entry size limit on JSON docs.
        if !idx.unique
            && idx.columns.len() == 1
            && spec
                .find_col(&idx.columns[0])
                .is_some_and(|col| col.ty == ColType::Json)
        {
            let col_q = quote_col_ident("index column", &idx.columns[0])?;
            stmts.push(format!(
                "CREATE INDEX IF NOT EXISTS {idx_q} ON {qt} USING GIN ({col_q} jsonb_path_ops)"
            ));
            continue;
        }
        let uniq = if idx.unique { "UNIQUE " } else { "" };
        let mut idx_cols = vec!["\"scope\"".to_string()];
        for c in &idx.columns {
            idx_cols.push(quote_col_ident("index column", c)?);
        }
        stmts.push(format!(
            "CREATE {uniq}INDEX IF NOT EXISTS {idx_q} ON {qt} ({})",
            idx_cols.join(", ")
        ));
    }
    Ok(stmts)
}

fn validate_spec_compat(
    context: &str,
    existing: &TableSpec,
    requested: &TableSpec,
) -> Result<(), String> {
    validate_spec_compat_with_inferred(context, existing, requested, &BTreeSet::new())
}

fn validate_spec_compat_with_inferred(
    context: &str,
    existing: &TableSpec,
    requested: &TableSpec,
    inferred_cols: &BTreeSet<String>,
) -> Result<(), String> {
    if existing.primary_key != requested.primary_key {
        return Err(format!(
            "table '{}' primary key mismatch{context}: existing '{}', requested '{}'",
            requested.name, existing.primary_key, requested.primary_key
        ));
    }
    if existing.versioned != requested.versioned {
        return Err(format!(
            "table '{}' versioned flag mismatch{context}: existing {}, requested {}",
            requested.name, existing.versioned, requested.versioned
        ));
    }
    for col in &requested.columns {
        if let Some(prev) = existing.find_col(&col.name) {
            if prev.ty != col.ty {
                let can_refine = col.name != requested.primary_key
                    && inferred_cols.contains(&col.name)
                    && is_affinity_refinement(prev.ty, col.ty);
                if !can_refine {
                    return Err(format!(
                        "table '{}.{}' column type mismatch{context}: existing {:?}, requested {:?}",
                        requested.name, col.name, prev.ty, col.ty
                    ));
                }
            }
            if prev.nullable != col.nullable {
                return Err(format!(
                    "table '{}.{}' column nullability mismatch{context}: existing nullable={}, requested nullable={}",
                    requested.name, col.name, prev.nullable, col.nullable
                ));
            }
        }
    }
    for idx in &requested.indexes {
        if let Some(prev) = existing.indexes.iter().find(|i| i.name == idx.name) {
            if prev.columns != idx.columns || prev.unique != idx.unique {
                return Err(format!(
                    "table '{}.{}' index definition mismatch{context}: existing (columns={:?}, unique={}), requested (columns={:?}, unique={})",
                    requested.name, idx.name, prev.columns, prev.unique, idx.columns, idx.unique
                ));
            }
        }
    }
    Ok(())
}

/// Validates that `requested` can safely share the physical `{pg_schema}.{name}` table with a peer
/// tenant scope's `peer` spec without DDL mismatch or cross-scope default-value unique collisions.
fn validate_peer_scope_compat(
    peer_scope: &str,
    peer: &TableSpec,
    requested: &TableSpec,
) -> Result<(), String> {
    let ctx = format!(" with existing scope '{peer_scope}'");
    validate_spec_compat(&ctx, peer, requested)?;
    // A UNIQUE index over `(scope, col)` where `col` is NOT NULL (backed by a scalar DEFAULT) and
    // omitted from another scope's spec would reject the second row inserted by the subset scope.
    for (owner_label, owner, subset_label, subset) in [
        (
            format!("scope '{peer_scope}'"),
            peer,
            "requested spec".to_string(),
            requested,
        ),
        (
            "requested spec".to_string(),
            requested,
            format!("scope '{peer_scope}'"),
            peer,
        ),
    ] {
        for idx in owner.indexes.iter().filter(|i| i.unique) {
            let all_missing_non_null = !idx.columns.is_empty()
                && idx.columns.iter().all(|c| {
                    subset.find_col(c).is_none()
                        && owner.find_col(c).is_some_and(|col| !col.nullable)
                });
            if all_missing_non_null {
                return Err(format!(
                    "table '{}' unique index '{}' in {owner_label} covers non-nullable column(s) {:?} absent from {subset_label}",
                    requested.name, idx.name, idx.columns
                ));
            }
        }
    }
    Ok(())
}

fn merge_table_spec(
    existing: &TableSpec,
    requested: &TableSpec,
    inferred_cols: &BTreeSet<String>,
) -> Result<(TableSpec, Vec<String>, Vec<ColSpec>), String> {
    validate_spec_compat_with_inferred("", existing, requested, inferred_cols)?;
    let mut merged = existing.clone();
    let mut added_cols = Vec::new();
    let mut refined_cols = Vec::new();
    for col in &requested.columns {
        if let Some(prev) = merged.columns.iter_mut().find(|c| c.name == col.name) {
            if prev.ty != col.ty {
                prev.ty = col.ty;
                refined_cols.push(col.clone());
            }
        } else {
            merged.columns.push(col.clone());
            added_cols.push(col.name.clone());
        }
    }
    for idx in &requested.indexes {
        if !merged.indexes.iter().any(|i| i.name == idx.name) {
            merged.indexes.push(idx.clone());
        }
    }
    Ok((merged, added_cols, refined_cols))
}

fn build_refine_column_sql(
    pg_schema: &str,
    qt: &str,
    spec: &TableSpec,
    col: &ColSpec,
) -> Result<(Vec<String>, Vec<String>), String> {
    let cq = quote_col_ident("column", &col.name)?;
    let mut stmts = Vec::new();
    let mut dropped_indexes = Vec::new();
    if col.ty == ColType::Json {
        for idx in &spec.indexes {
            if !idx.unique && idx.columns.len() == 1 && idx.columns[0] == col.name {
                let idx_q = qualify_table(pg_schema, &idx.name)?;
                stmts.push(format!("DROP INDEX IF EXISTS {idx_q}"));
                dropped_indexes.push(idx.name.clone());
            }
        }
    }
    if !col.nullable {
        stmts.push(format!("ALTER TABLE {qt} ALTER COLUMN {cq} DROP DEFAULT"));
    }
    let using_expr = match col.ty {
        ColType::Bool => format!("({cq} <> 0)"),
        ColType::Json => format!("({cq}::JSONB)"),
        other => {
            return Err(format!(
                "unsupported affinity refinement target {other:?} for '{}.{}'",
                spec.name, col.name
            ));
        }
    };
    stmts.push(format!(
        "ALTER TABLE {qt} ALTER COLUMN {cq} TYPE {} USING {using_expr}",
        pg_col_type(col.ty)
    ));
    if !col.nullable {
        stmts.push(format!(
            "ALTER TABLE {qt} ALTER COLUMN {cq} SET DEFAULT {}",
            pg_default_literal(col.ty)
        ));
    }
    Ok((stmts, dropped_indexes))
}

async fn ensure_missing_indexes_tx(
    tx: &mut dyn PgTx,
    spec: &TableSpec,
    ddl: &[String],
    physical_indexes: &BTreeSet<String>,
) -> Result<(), ReadTxFailure> {
    for (idx, idx_stmt) in spec.indexes.iter().zip(ddl.iter().skip(1)) {
        if physical_indexes.contains(&idx.name) {
            continue;
        }
        tx.batch_execute(idx_stmt).await.map_err(|e| {
            ReadTxFailure::from(e).with_context(format!("ensure_table '{}' index DDL", spec.name))
        })?;
    }
    Ok(())
}

fn adopt_known_refined_types(
    spec: &TableSpec,
    existing: Option<&TableSpec>,
    peers: &[(String, TableSpec)],
) -> TableSpec {
    let mut out = spec.clone();
    for col in &mut out.columns {
        if col.name == out.primary_key {
            continue;
        }
        let known = existing
            .into_iter()
            .chain(peers.iter().map(|(_, s)| s))
            .find_map(|s| s.find_col(&col.name));
        if let Some(k) = known {
            if is_affinity_refinement(col.ty, k.ty) {
                col.ty = k.ty;
            }
        }
    }
    out
}

fn build_add_column_sql(qt: &str, col: &ColSpec) -> Result<String, String> {
    let cq = quote_col_ident("column", &col.name)?;
    if col.nullable {
        Ok(format!(
            "ALTER TABLE {qt} ADD COLUMN IF NOT EXISTS {cq} {}",
            pg_col_type(col.ty)
        ))
    } else {
        Ok(format!(
            "ALTER TABLE {qt} ADD COLUMN IF NOT EXISTS {cq} {} NOT NULL DEFAULT {}",
            pg_col_type(col.ty),
            pg_default_literal(col.ty)
        ))
    }
}

async fn load_all_table_specs_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    table: &str,
) -> Result<Vec<(String, TableSpec, u64)>, PgError> {
    let catalog = qualify_table(pg_schema, "store_tables").map_err(PgError::Query)?;
    let sql = format!("SELECT scope, spec_json, version FROM {catalog} WHERE name = $1");
    let rows = tx.query(&sql, &[PgValue::text(table)]).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let row_scope = row.get_text(0).map_err(PgError::Query)?;
        let json = row.get_jsonb(1).map_err(PgError::Query)?;
        let ver = row.get_u64(2).map_err(PgError::Query)?;
        let spec: TableSpec = serde_json::from_value(json).map_err(|e| {
            PgError::Query(format!(
                "corrupt store_tables spec for '{table}' (scope '{row_scope}'): {e}"
            ))
        })?;
        out.push((row_scope, spec, ver));
    }
    Ok(out)
}

/// Ensures `spec` exists in PostgreSQL and is recorded/versioned in `store_tables` (with atomic
/// `UPDATE ... WHERE version = $5 RETURNING version` CAS on catalog evolution and cross-scope
/// physical schema validation + additive evolution when multiple scopes share `pg_schema`).
pub async fn ensure_table_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    spec: &TableSpec,
    now_ms: i64,
) -> Result<(TableSpec, bool), ReadTxFailure> {
    ensure_table_with_affinity_tx(tx, pg_schema, scope, spec, false, now_ms).await
}

/// Like [`ensure_table_tx`], optionally marking newly-created `Int`/`Text` columns as
/// affinity-inferred (from a legacy SQLite export lacking persisted `TableSpec` metadata) so a
/// subsequent authoritative `ensure_table_tx` can losslessly refine `Int -> Bool` and
/// `Text -> Json`, while explicit column-type mismatches on non-inferred tables stay fail-closed.
pub(crate) async fn ensure_table_with_affinity_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    raw_spec: &TableSpec,
    affinity_inferred: bool,
    now_ms: i64,
) -> Result<(TableSpec, bool), ReadTxFailure> {
    let _ = build_table_ddl(pg_schema, raw_spec)?;
    let lock_key = advisory_lock_key(&["ensure_table", pg_schema, &raw_spec.name]);
    tx.query(
        "SELECT pg_advisory_xact_lock($1)",
        &[PgValue::int64(lock_key)],
    )
    .await
    .map_err(|e| {
        ReadTxFailure::from(e).with_context(format!("ensure_table '{}' lock", raw_spec.name))
    })?;

    let catalog = qualify_table(pg_schema, "store_tables")?;
    let all_specs = load_all_table_specs_tx(tx, pg_schema, &raw_spec.name).await?;
    let mut existing: Option<(TableSpec, u64)> = None;
    let mut peers: Vec<(String, TableSpec)> = Vec::new();
    let mut physical_cols: BTreeSet<String> = BTreeSet::new();
    let mut physical_indexes: BTreeSet<String> = BTreeSet::new();
    for (row_scope, row_spec, row_ver) in all_specs {
        for c in &row_spec.columns {
            physical_cols.insert(c.name.clone());
        }
        for idx in &row_spec.indexes {
            physical_indexes.insert(idx.name.clone());
        }
        if row_scope == scope {
            existing = Some((row_spec, row_ver));
        } else {
            peers.push((row_scope, row_spec));
        }
    }
    let adopted;
    let spec = if affinity_inferred {
        adopted = adopt_known_refined_types(raw_spec, existing.as_ref().map(|(s, _)| s), &peers);
        &adopted
    } else {
        raw_spec
    };
    let base_ddl = build_table_ddl(pg_schema, spec)?;
    for (peer_scope, peer_spec) in &peers {
        validate_peer_scope_compat(peer_scope, peer_spec, spec)?;
    }

    let qt = qualify_table(pg_schema, &spec.name)?;
    let (effective, changed) = match existing {
        None => {
            if peers.is_empty() {
                for stmt in &base_ddl {
                    tx.batch_execute(stmt).await.map_err(|e| {
                        ReadTxFailure::from(e)
                            .with_context(format!("ensure_table '{}' DDL", spec.name))
                    })?;
                }
            } else {
                // Physical table was already created by a sibling scope: evolve any newly declared
                // non-PK columns + indexes on the shared physical table after compatibility check.
                for col in &spec.columns {
                    if col.name != spec.primary_key && !physical_cols.contains(&col.name) {
                        let alter = build_add_column_sql(&qt, col)?;
                        tx.batch_execute(&alter).await.map_err(|e| {
                            ReadTxFailure::from(e)
                                .with_context(format!("ensure_table '{}' ALTER", spec.name))
                        })?;
                    }
                }
                ensure_missing_indexes_tx(tx, spec, &base_ddl, &physical_indexes).await?;
            }
            let spec_json = serde_json::to_value(spec).map_err(|e| e.to_string())?;
            let ins = format!(
                "INSERT INTO {catalog} (scope, name, spec_json, version, updated_at) \
                 VALUES ($1, $2, $3, 1, $4) ON CONFLICT (scope, name) DO NOTHING RETURNING version"
            );
            let rows = tx
                .query(
                    &ins,
                    &[
                        PgValue::text(scope),
                        PgValue::text(&spec.name),
                        PgValue::jsonb(spec_json),
                        PgValue::int64(now_ms),
                    ],
                )
                .await
                .map_err(|e| {
                    ReadTxFailure::from(e)
                        .with_context(format!("ensure_table '{}' catalog insert", spec.name))
                })?;
            if rows.is_empty() {
                return Err(ReadTxFailure::Fatal(format!(
                    "concurrent catalog conflict while registering table '{}'",
                    spec.name
                )));
            }
            if affinity_inferred {
                let inferred: BTreeSet<String> = spec
                    .columns
                    .iter()
                    .filter(|c| {
                        c.name != spec.primary_key
                            && !physical_cols.contains(&c.name)
                            && matches!(c.ty, ColType::Int | ColType::Text)
                    })
                    .map(|c| c.name.clone())
                    .collect();
                if !inferred.is_empty() {
                    save_inferred_cols_tx(tx, pg_schema, scope, &spec.name, &inferred).await?;
                }
            }
            (spec.clone(), true)
        }
        Some((prev_spec, prev_ver)) => {
            let mut inferred = if affinity_inferred || has_affinity_candidate(&prev_spec, spec) {
                load_inferred_cols_tx(tx, pg_schema, scope, &spec.name).await?
            } else {
                BTreeSet::new()
            };
            let empty_inferred = BTreeSet::new();
            let allow_refine = if !affinity_inferred {
                &inferred
            } else {
                &empty_inferred
            };
            let (merged, added_cols, refined_cols) =
                merge_table_spec(&prev_spec, spec, allow_refine)?;
            for (peer_scope, peer_spec) in &peers {
                validate_peer_scope_compat(peer_scope, peer_spec, &merged)?;
            }
            for col in &refined_cols {
                let (stmts, dropped_indexes) =
                    build_refine_column_sql(pg_schema, &qt, &prev_spec, col)?;
                for stmt in stmts {
                    tx.batch_execute(&stmt).await.map_err(|e| {
                        ReadTxFailure::from(e).with_context(format!(
                            "ensure_table '{}' refine {}",
                            spec.name, col.name
                        ))
                    })?;
                }
                for dropped in dropped_indexes {
                    physical_indexes.remove(&dropped);
                }
            }
            for col_name in &added_cols {
                if let Some(col) = merged.find_col(col_name) {
                    let alter = build_add_column_sql(&qt, col)?;
                    tx.batch_execute(&alter).await.map_err(|e| {
                        ReadTxFailure::from(e)
                            .with_context(format!("ensure_table '{}' ALTER", spec.name))
                    })?;
                }
            }
            if affinity_inferred {
                let before = inferred.len();
                for col_name in &added_cols {
                    if !physical_cols.contains(col_name)
                        && merged
                            .find_col(col_name)
                            .is_some_and(|c| matches!(c.ty, ColType::Int | ColType::Text))
                    {
                        inferred.insert(col_name.clone());
                    }
                }
                if inferred.len() != before {
                    save_inferred_cols_tx(tx, pg_schema, scope, &spec.name, &inferred).await?;
                }
            } else if !refined_cols.is_empty() {
                for col in &spec.columns {
                    inferred.remove(&col.name);
                }
                save_inferred_cols_tx(tx, pg_schema, scope, &spec.name, &inferred).await?;
            }
            if merged
                .indexes
                .iter()
                .any(|idx| !physical_indexes.contains(&idx.name))
            {
                let merged_ddl = build_table_ddl(pg_schema, &merged)?;
                ensure_missing_indexes_tx(tx, &merged, &merged_ddl, &physical_indexes).await?;
            }
            let schema_changed = merged != prev_spec;
            if schema_changed {
                let spec_json = serde_json::to_value(&merged).map_err(|e| e.to_string())?;
                let prev_i64 = i64::try_from(prev_ver).unwrap_or(i64::MAX);
                let upd = format!(
                    "UPDATE {catalog} SET spec_json = $3, version = version + 1, updated_at = $4 \
                     WHERE scope = $1 AND name = $2 AND version = $5 RETURNING version"
                );
                let rows = tx
                    .query(
                        &upd,
                        &[
                            PgValue::text(scope),
                            PgValue::text(&spec.name),
                            PgValue::jsonb(spec_json),
                            PgValue::int64(now_ms),
                            PgValue::int64(prev_i64),
                        ],
                    )
                    .await
                    .map_err(|e| {
                        ReadTxFailure::from(e)
                            .with_context(format!("ensure_table '{}' catalog update", spec.name))
                    })?;
                if rows.is_empty() {
                    return Err(ReadTxFailure::Fatal(format!(
                        "CAS conflict updating store_tables catalog for '{}'",
                        spec.name
                    )));
                }
            }
            (merged, schema_changed)
        }
    };
    Ok((effective, changed))
}

fn decode_table_spec(rows: &[PgRow], table: &str) -> Result<Option<(TableSpec, u64)>, PgError> {
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let json = row.get_jsonb(0).map_err(PgError::Query)?;
    let ver = row.get_u64(1).map_err(PgError::Query)?;
    let spec: TableSpec = serde_json::from_value(json)
        .map_err(|e| PgError::Query(format!("corrupt store_tables spec for '{table}': {e}")))?;
    Ok(Some((spec, ver)))
}

/// Loads `(TableSpec, catalog_version)` for `table` in `scope` from `store_tables`.
pub async fn load_table_spec_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
) -> Result<Option<(TableSpec, u64)>, PgError> {
    let catalog = qualify_table(pg_schema, "store_tables").map_err(PgError::Query)?;
    let sql = format!("SELECT spec_json, version FROM {catalog} WHERE scope = $1 AND name = $2");
    let rows = tx
        .query(&sql, &[PgValue::text(scope), PgValue::text(table)])
        .await?;
    decode_table_spec(&rows, table)
}

/// Loads `(TableSpec, catalog_version)` via either an autocommit [`PgDriver`] or active [`PgTx`].
pub(crate) async fn load_table_spec_exec(
    exec: &mut QueryExec<'_>,
    pg_schema: &str,
    scope: &str,
    table: &str,
) -> Result<Option<(TableSpec, u64)>, ReadTxFailure> {
    let catalog = qualify_table(pg_schema, "store_tables")?;
    let sql = format!("SELECT spec_json, version FROM {catalog} WHERE scope = $1 AND name = $2");
    let rows = exec
        .query(&sql, &[PgValue::text(scope), PgValue::text(table)])
        .await?;
    decode_table_spec(&rows, table).map_err(ReadTxFailure::from)
}

/// Drops `table` for `scope` (removing its rows + `store_tables` catalog entry, and dropping the
/// physical PostgreSQL table when no other scopes reference it).
pub async fn drop_table_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
) -> Result<bool, ReadTxFailure> {
    validate_dynamic_table_name(table)?;
    let lock_key = advisory_lock_key(&["ensure_table", pg_schema, table]);
    tx.query(
        "SELECT pg_advisory_xact_lock($1)",
        &[PgValue::int64(lock_key)],
    )
    .await?;

    let catalog = qualify_table(pg_schema, "store_tables")?;
    let del_cat = format!("DELETE FROM {catalog} WHERE scope = $1 AND name = $2");
    let removed = tx
        .execute(&del_cat, &[PgValue::text(scope), PgValue::text(table)])
        .await?;
    if removed == 0 {
        return Ok(false);
    }
    save_inferred_cols_tx(tx, pg_schema, scope, table, &BTreeSet::new()).await?;
    let rem_sql = format!("SELECT COUNT(*) FROM {catalog} WHERE name = $1");
    let rem_rows = tx.query(&rem_sql, &[PgValue::text(table)]).await?;
    let other_scopes = rem_rows
        .first()
        .map(|r| r.get_i64(0))
        .transpose()?
        .unwrap_or(0);
    let qt = qualify_table(pg_schema, table)?;
    if other_scopes == 0 {
        tx.batch_execute(&format!("DROP TABLE IF EXISTS {qt}"))
            .await?;
    } else {
        tx.execute(
            &format!("DELETE FROM {qt} WHERE \"scope\" = $1"),
            &[PgValue::text(scope)],
        )
        .await?;
    }
    // Retain the bumped counter across drop+recreate so a recreated table never reuses an old rev.
    bump_table_revs_tx(tx, pg_schema, scope, &BTreeSet::from([table])).await?;
    Ok(true)
}

/// Checks `Precondition::TableVersion` under a transaction-scoped row lock.
pub async fn check_table_version_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    spec: &TableSpec,
    pk: &SqlVal,
    expected: u64,
) -> Result<(), CommitTxFailure> {
    let pk = spec
        .validate_pk(pk.clone())
        .map_err(CommitError::Validation)?;
    let pk_pg = sql_val_to_pg(&pk, spec.pk_col().ty).map_err(CommitError::Validation)?;
    let qt = qualify_table(pg_schema, &spec.name).map_err(CommitError::Validation)?;
    let pk_q =
        quote_col_ident("primary_key", &spec.primary_key).map_err(CommitError::Validation)?;

    if !spec.versioned {
        if expected != 0 {
            return Err(
                CommitError::Validation(format!("table '{}' is not versioned", spec.name)).into(),
            );
        }
        let sql = format!("SELECT 1 FROM {qt} WHERE \"scope\" = $1 AND {pk_q} = $2 FOR UPDATE");
        let rows = tx.query(&sql, &[PgValue::text(scope), pk_pg]).await?;
        if !rows.is_empty() {
            return Err(CommitError::PreconditionFailed(cas_conflict(
                &spec.name,
                &pk.display_key(),
                0,
                1,
            ))
            .into());
        }
        return Ok(());
    }

    let sql =
        format!("SELECT \"version\" FROM {qt} WHERE \"scope\" = $1 AND {pk_q} = $2 FOR UPDATE");
    let rows = tx.query(&sql, &[PgValue::text(scope), pk_pg]).await?;
    let cur = match rows.first() {
        Some(r) => r.get_u64(0).map_err(CommitError::Backend)?,
        None => 0,
    };
    if cur != expected {
        return Err(CommitError::PreconditionFailed(cas_conflict(
            &spec.name,
            &pk.display_key(),
            expected,
            cur,
        ))
        .into());
    }
    Ok(())
}

async fn read_current_row_version(
    tx: &mut dyn PgTx,
    qt: &str,
    pk_q: &str,
    scope: &str,
    pk_pg: PgValue,
) -> Result<u64, CommitTxFailure> {
    let sql = format!("SELECT \"version\" FROM {qt} WHERE \"scope\" = $1 AND {pk_q} = $2");
    let rows = tx.query(&sql, &[PgValue::text(scope), pk_pg]).await?;
    match rows.first() {
        Some(r) => Ok(r.get_u64(0).map_err(CommitError::Backend)?),
        None => Ok(0),
    }
}

/// Scoped PostgreSQL transaction context for dynamic table operations.
#[derive(Debug, Clone, Copy)]
pub struct TableScope<'a> {
    pub pg_schema: &'a str,
    pub scope: &'a str,
}

/// Applies `CommitOp::TablePut` inside `tx`, using atomic `UPDATE ... WHERE version = $expected
/// RETURNING version` (or `INSERT ... ON CONFLICT DO NOTHING RETURNING version` for `expected == 0`)
/// whenever `cas_expected` is active.
pub async fn apply_table_put_tx(
    tx: &mut dyn PgTx,
    ts: TableScope<'_>,
    spec: &TableSpec,
    pk: &SqlVal,
    values: &BTreeMap<String, SqlVal>,
    cas_expected: Option<u64>,
    now_ms: i64,
) -> Result<(RowData, Value, String), CommitTxFailure> {
    let res: Result<(RowData, Value, String), CommitTxFailure> =
        apply_table_put_inner(tx, ts, spec, pk, values, cas_expected, now_ms).await;
    res
}

async fn apply_table_put_inner(
    tx: &mut dyn PgTx,
    ts: TableScope<'_>,
    spec: &TableSpec,
    pk: &SqlVal,
    values: &BTreeMap<String, SqlVal>,
    cas_expected: Option<u64>,
    now_ms: i64,
) -> Result<(RowData, Value, String), CommitTxFailure> {
    let pg_schema = ts.pg_schema;
    let scope = ts.scope;
    let pk = spec
        .validate_pk(pk.clone())
        .map_err(CommitError::Validation)?;
    for col in values.keys() {
        if spec.find_col(col).is_none() {
            return Err(CommitError::Validation(format!(
                "unknown column '{col}' for table '{}'",
                spec.name
            ))
            .into());
        }
    }
    if let Some(pv) = values.get(&spec.primary_key) {
        if pv != &pk {
            return Err(CommitError::Validation(format!(
                "table_put primary key mismatch on '{}.{}'",
                spec.name, spec.primary_key
            ))
            .into());
        }
    }

    let mut columns = BTreeMap::new();
    let mut ordered_pg = Vec::with_capacity(spec.columns.len());
    for col in &spec.columns {
        let val = if col.name == spec.primary_key {
            pk.clone()
        } else if let Some(v) = values.get(&col.name) {
            v.clone()
                .coerce_for_col(col.ty, col.nullable, &col.name)
                .map_err(CommitError::Validation)?
        } else if col.nullable {
            SqlVal::Null
        } else {
            return Err(CommitError::Validation(format!(
                "missing NOT NULL column '{}.{}'",
                spec.name, col.name
            ))
            .into());
        };
        ordered_pg.push(sql_val_to_pg(&val, col.ty).map_err(CommitError::Validation)?);
        columns.insert(col.name.clone(), val);
    }

    let qt = qualify_table(pg_schema, &spec.name).map_err(CommitError::Validation)?;
    let pk_q =
        quote_col_ident("primary_key", &spec.primary_key).map_err(CommitError::Validation)?;
    let pk_pg = sql_val_to_pg(&pk, spec.pk_col().ty).map_err(CommitError::Validation)?;

    let (version, updated_at) = if spec.versioned {
        let new_ver = match cas_expected {
            Some(0) => {
                let (ins_sql, params) =
                    build_versioned_insert_sql(&qt, spec, scope, ordered_pg, now_ms, false)?;
                let rows = tx.query(&ins_sql, &params).await?;
                match rows.first() {
                    Some(r) => r.get_u64(0).map_err(CommitError::Backend)?,
                    None => {
                        let cur = read_current_row_version(tx, &qt, &pk_q, scope, pk_pg).await?;
                        return Err(CommitError::PreconditionFailed(cas_conflict(
                            &spec.name,
                            &pk.display_key(),
                            0,
                            cur,
                        ))
                        .into());
                    }
                }
            }
            Some(expected) => {
                // Atomic CAS UPDATE ... WHERE scope = $1 AND pk = $2 AND version = $3 RETURNING version
                let exp_i64 = i64::try_from(expected).unwrap_or(i64::MAX);
                let mut params = vec![PgValue::text(scope), pk_pg.clone(), PgValue::int64(exp_i64)];
                let mut sets = Vec::new();
                for (col, pv) in spec.columns.iter().zip(ordered_pg) {
                    if col.name == spec.primary_key {
                        continue;
                    }
                    params.push(pv);
                    let cq =
                        quote_col_ident("column", &col.name).map_err(CommitError::Validation)?;
                    sets.push(format!("{cq} = ${}", params.len()));
                }
                params.push(PgValue::int64(now_ms));
                sets.push("\"version\" = \"version\" + 1".into());
                sets.push(format!("\"updated_at\" = ${}", params.len()));
                let upd_sql = format!(
                    "UPDATE {qt} SET {} WHERE \"scope\" = $1 AND {pk_q} = $2 AND \"version\" = $3 \
                     RETURNING \"version\"",
                    sets.join(", ")
                );
                let rows = tx.query(&upd_sql, &params).await?;
                match rows.first() {
                    Some(r) => r.get_u64(0).map_err(CommitError::Backend)?,
                    None => {
                        let cur = read_current_row_version(tx, &qt, &pk_q, scope, pk_pg).await?;
                        return Err(CommitError::PreconditionFailed(cas_conflict(
                            &spec.name,
                            &pk.display_key(),
                            expected,
                            cur,
                        ))
                        .into());
                    }
                }
            }
            None => {
                let (upsert_sql, params) =
                    build_versioned_insert_sql(&qt, spec, scope, ordered_pg, now_ms, true)?;
                let rows = tx.query(&upsert_sql, &params).await?;
                rows.first()
                    .ok_or_else(|| CommitError::Backend("table_put returned no version".into()))?
                    .get_u64(0)
                    .map_err(CommitError::Backend)?
            }
        };
        (Some(new_ver), Some(now_ms))
    } else {
        let do_update = cas_expected != Some(0);
        let (sql, params) = build_unversioned_insert_sql(&qt, spec, scope, ordered_pg, do_update)?;
        let affected = tx.execute(&sql, &params).await?;
        if !do_update && affected == 0 {
            return Err(CommitError::PreconditionFailed(cas_conflict(
                &spec.name,
                &pk.display_key(),
                0,
                1,
            ))
            .into());
        }
        (None, None)
    };

    let row = RowData {
        columns,
        version,
        updated_at,
    };
    let pl = table_event_payload(&spec.name, &pk, row.version, None);
    let tgt = table_event_target(&spec.name, &pk);
    Ok((row, pl, tgt))
}

fn build_versioned_insert_sql(
    qt: &str,
    spec: &TableSpec,
    scope: &str,
    ordered_pg: Vec<PgValue>,
    now_ms: i64,
    upsert: bool,
) -> Result<(String, Vec<PgValue>), CommitError> {
    let pk_q =
        quote_col_ident("primary_key", &spec.primary_key).map_err(CommitError::Validation)?;
    let mut col_names = vec!["\"scope\"".to_string()];
    let mut params = vec![PgValue::text(scope)];
    let mut placeholders = vec!["$1".to_string()];
    let mut update_sets = Vec::new();
    for (col, pv) in spec.columns.iter().zip(ordered_pg) {
        let cq = quote_col_ident("column", &col.name).map_err(CommitError::Validation)?;
        params.push(pv);
        placeholders.push(format!("${}", params.len()));
        if col.name != spec.primary_key {
            update_sets.push(format!("{cq} = EXCLUDED.{cq}"));
        }
        col_names.push(cq);
    }
    col_names.push("\"version\"".into());
    placeholders.push("1".into());
    col_names.push("\"updated_at\"".into());
    params.push(PgValue::int64(now_ms));
    placeholders.push(format!("${}", params.len()));

    let conflict = if upsert {
        update_sets.push(format!("\"version\" = {qt}.\"version\" + 1"));
        update_sets.push("\"updated_at\" = EXCLUDED.\"updated_at\"".into());
        format!(
            "ON CONFLICT (\"scope\", {pk_q}) DO UPDATE SET {}",
            update_sets.join(", ")
        )
    } else {
        format!("ON CONFLICT (\"scope\", {pk_q}) DO NOTHING")
    };
    let sql = format!(
        "INSERT INTO {qt} ({}) VALUES ({}) {conflict} RETURNING \"version\"",
        col_names.join(", "),
        placeholders.join(", ")
    );
    Ok((sql, params))
}

fn build_unversioned_insert_sql(
    qt: &str,
    spec: &TableSpec,
    scope: &str,
    ordered_pg: Vec<PgValue>,
    upsert: bool,
) -> Result<(String, Vec<PgValue>), CommitError> {
    let pk_q =
        quote_col_ident("primary_key", &spec.primary_key).map_err(CommitError::Validation)?;
    let mut col_names = vec!["\"scope\"".to_string()];
    let mut params = vec![PgValue::text(scope)];
    let mut placeholders = vec!["$1".to_string()];
    let mut update_sets = Vec::new();
    for (col, pv) in spec.columns.iter().zip(ordered_pg) {
        let cq = quote_col_ident("column", &col.name).map_err(CommitError::Validation)?;
        params.push(pv);
        placeholders.push(format!("${}", params.len()));
        if col.name != spec.primary_key {
            update_sets.push(format!("{cq} = EXCLUDED.{cq}"));
        }
        col_names.push(cq);
    }
    let conflict = if upsert && !update_sets.is_empty() {
        format!(
            "ON CONFLICT (\"scope\", {pk_q}) DO UPDATE SET {}",
            update_sets.join(", ")
        )
    } else {
        format!("ON CONFLICT (\"scope\", {pk_q}) DO NOTHING")
    };
    let sql = format!(
        "INSERT INTO {qt} ({}) VALUES ({}) {conflict}",
        col_names.join(", "),
        placeholders.join(", ")
    );
    Ok((sql, params))
}

/// Applies `CommitOp::TablePatch` with atomic `UPDATE ... WHERE version = $expected RETURNING *`
/// when `cas_expected` is set.
pub async fn apply_table_patch_tx(
    tx: &mut dyn PgTx,
    ts: TableScope<'_>,
    spec: &TableSpec,
    pk: &SqlVal,
    fields: &BTreeMap<String, SqlVal>,
    cas_expected: Option<u64>,
    now_ms: i64,
) -> Result<(RowData, Value, String), CommitTxFailure> {
    let pg_schema = ts.pg_schema;
    let scope = ts.scope;
    let pk = spec
        .validate_pk(pk.clone())
        .map_err(CommitError::Validation)?;
    let mut patched_names: Vec<&str> = Vec::with_capacity(fields.len());
    let mut params = vec![
        PgValue::text(scope),
        sql_val_to_pg(&pk, spec.pk_col().ty).map_err(CommitError::Validation)?,
    ];
    let mut sets = Vec::new();

    for (col_name, raw_val) in fields {
        if col_name == &spec.primary_key
            || (spec.versioned && matches!(col_name.as_str(), "version" | "updated_at"))
        {
            return Err(CommitError::Validation(format!(
                "cannot patch reserved/primary column '{col_name}' on '{}'",
                spec.name
            ))
            .into());
        }
        let col = spec.find_col(col_name).ok_or_else(|| {
            CommitError::Validation(format!(
                "unknown column '{col_name}' for table '{}'",
                spec.name
            ))
        })?;
        let coerced = raw_val
            .clone()
            .coerce_for_col(col.ty, col.nullable, &col.name)
            .map_err(CommitError::Validation)?;
        let pv = sql_val_to_pg(&coerced, col.ty).map_err(CommitError::Validation)?;
        let cq = quote_col_ident("column", &col.name).map_err(CommitError::Validation)?;
        params.push(pv);
        sets.push(format!("{cq} = ${}", params.len()));
        patched_names.push(col_name.as_str());
    }

    let qt = qualify_table(pg_schema, &spec.name).map_err(CommitError::Validation)?;
    let pk_q =
        quote_col_ident("primary_key", &spec.primary_key).map_err(CommitError::Validation)?;
    let returning = select_cols_sql(spec).map_err(CommitError::Validation)?;

    if spec.versioned {
        params.push(PgValue::int64(now_ms));
        sets.push("\"version\" = \"version\" + 1".into());
        sets.push(format!("\"updated_at\" = ${}", params.len()));
    } else if sets.is_empty() {
        // No-op patch on an unversioned table: verify row exists and return it unchanged.
        let existing = match table_get_tx(tx, pg_schema, scope, spec, pk.clone()).await {
            Ok(row) => row,
            Err(ReadTxFailure::Retryable(e)) => return Err(CommitTxFailure::Retryable(e)),
            Err(ReadTxFailure::Fatal(msg)) => return Err(CommitError::Backend(msg).into()),
        }
        .ok_or_else(|| {
            CommitError::PreconditionFailed(format!(
                "row '{}' in table '{}' does not exist",
                pk.display_key(),
                spec.name
            ))
        })?;
        let pl = table_event_payload(&spec.name, &pk, None, Some(&patched_names));
        let tgt = table_event_target(&spec.name, &pk);
        return Ok((existing, pl, tgt));
    }

    let where_cas = match (spec.versioned, cas_expected) {
        (true, Some(expected)) => {
            params.push(PgValue::int64(i64::try_from(expected).unwrap_or(i64::MAX)));
            format!(" AND \"version\" = ${}", params.len())
        }
        _ => String::new(),
    };
    let sql = format!(
        "UPDATE {qt} SET {} WHERE \"scope\" = $1 AND {pk_q} = $2{where_cas} RETURNING {returning}",
        sets.join(", ")
    );
    let rows = tx.query(&sql, &params).await?;
    let Some(raw_row) = rows.first() else {
        if let (true, Some(expected)) = (spec.versioned, cas_expected) {
            let pk_pg = sql_val_to_pg(&pk, spec.pk_col().ty).map_err(CommitError::Validation)?;
            let cur = read_current_row_version(tx, &qt, &pk_q, scope, pk_pg).await?;
            if cur != expected {
                return Err(CommitError::PreconditionFailed(cas_conflict(
                    &spec.name,
                    &pk.display_key(),
                    expected,
                    cur,
                ))
                .into());
            }
        }
        return Err(CommitError::PreconditionFailed(format!(
            "row '{}' in table '{}' does not exist",
            pk.display_key(),
            spec.name
        ))
        .into());
    };
    let row = decode_row_data(raw_row, spec).map_err(CommitError::Backend)?;
    let pl = table_event_payload(&spec.name, &pk, row.version, Some(&patched_names));
    let tgt = table_event_target(&spec.name, &pk);
    Ok((row, pl, tgt))
}

/// Applies `CommitOp::TableDelete` with atomic `DELETE ... WHERE version = $expected` when guarded.
pub async fn apply_table_delete_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    spec: &TableSpec,
    pk: &SqlVal,
    cas_expected: Option<u64>,
) -> Result<Option<DeletedRowRef>, CommitTxFailure> {
    let pk = spec
        .validate_pk(pk.clone())
        .map_err(CommitError::Validation)?;
    let pk_pg = sql_val_to_pg(&pk, spec.pk_col().ty).map_err(CommitError::Validation)?;
    let qt = qualify_table(pg_schema, &spec.name).map_err(CommitError::Validation)?;
    let pk_q =
        quote_col_ident("primary_key", &spec.primary_key).map_err(CommitError::Validation)?;

    let affected = match (spec.versioned, cas_expected) {
        (true, Some(0)) => {
            let cur = read_current_row_version(tx, &qt, &pk_q, scope, pk_pg).await?;
            if cur != 0 {
                return Err(CommitError::PreconditionFailed(cas_conflict(
                    &spec.name,
                    &pk.display_key(),
                    0,
                    cur,
                ))
                .into());
            }
            0
        }
        (true, Some(expected)) => {
            let exp_i64 = i64::try_from(expected).unwrap_or(i64::MAX);
            let sql = format!(
                "DELETE FROM {qt} WHERE \"scope\" = $1 AND {pk_q} = $2 AND \"version\" = $3"
            );
            let n = tx
                .execute(
                    &sql,
                    &[PgValue::text(scope), pk_pg.clone(), PgValue::int64(exp_i64)],
                )
                .await?;
            if n == 0 {
                let cur = read_current_row_version(tx, &qt, &pk_q, scope, pk_pg).await?;
                return Err(CommitError::PreconditionFailed(cas_conflict(
                    &spec.name,
                    &pk.display_key(),
                    expected,
                    cur,
                ))
                .into());
            }
            n
        }
        _ => {
            let sql = format!("DELETE FROM {qt} WHERE \"scope\" = $1 AND {pk_q} = $2");
            tx.execute(&sql, &[PgValue::text(scope), pk_pg]).await?
        }
    };
    Ok((affected > 0).then(|| DeletedRowRef {
        table: spec.name.clone(),
        pk,
    }))
}

pub(crate) fn select_cols_sql(spec: &TableSpec) -> Result<String, String> {
    let mut cols = Vec::with_capacity(spec.columns.len() + 2);
    for col in &spec.columns {
        cols.push(quote_col_ident("column", &col.name)?);
    }
    if spec.versioned {
        cols.push("\"version\"".into());
        cols.push("\"updated_at\"".into());
    }
    Ok(cols.join(", "))
}

fn projected_col_expr(
    cq: &str,
    col_name: &str,
    stored_ty: ColType,
    req_ty: ColType,
    inferred: &BTreeSet<String>,
) -> String {
    if stored_ty != req_ty && inferred.contains(col_name) {
        match (stored_ty, req_ty) {
            (ColType::Int, ColType::Bool) => return format!("({cq} <> 0)"),
            (ColType::Text, ColType::Json) => return format!("({cq}::JSONB)"),
            _ => {}
        }
    }
    cq.to_string()
}

fn select_projected_cols_sql(
    requested: &TableSpec,
    stored: &TableSpec,
    inferred: &BTreeSet<String>,
) -> Result<String, String> {
    let mut cols = Vec::with_capacity(requested.columns.len() + 2);
    for col in &requested.columns {
        let cq = quote_col_ident("column", &col.name)?;
        if let Some(sc) = stored.find_col(&col.name) {
            let expr = projected_col_expr(&cq, &col.name, sc.ty, col.ty, inferred);
            if expr == cq {
                cols.push(cq);
            } else {
                cols.push(format!("{expr} AS {cq}"));
            }
        } else if col.nullable {
            cols.push(format!("NULL::{} AS {cq}", pg_col_type(col.ty)));
        } else {
            cols.push(format!("{} AS {cq}", pg_default_literal(col.ty)));
        }
    }
    if requested.versioned {
        if stored.versioned {
            cols.push("\"version\"".into());
            cols.push("\"updated_at\"".into());
        } else {
            cols.push("1::BIGINT AS \"version\"".into());
            cols.push("0::BIGINT AS \"updated_at\"".into());
        }
    }
    Ok(cols.join(", "))
}

pub async fn table_get_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    spec: &TableSpec,
    pk: SqlVal,
) -> Result<Option<RowData>, ReadTxFailure> {
    table_get_projected_tx(tx, pg_schema, scope, spec, spec, pk).await
}

pub async fn table_get_projected_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    requested: &TableSpec,
    stored: &TableSpec,
    pk: SqlVal,
) -> Result<Option<RowData>, ReadTxFailure> {
    table_get_projected_exec(
        &mut QueryExec::Tx(tx),
        pg_schema,
        scope,
        requested,
        stored,
        pk,
    )
    .await
}

pub(crate) async fn table_get_projected_exec(
    exec: &mut QueryExec<'_>,
    pg_schema: &str,
    scope: &str,
    requested: &TableSpec,
    stored: &TableSpec,
    pk: SqlVal,
) -> Result<Option<RowData>, ReadTxFailure> {
    if stored.find_col(&requested.primary_key).is_none() {
        return Err(format!(
            "table '{}' is missing primary key column '{}'",
            requested.name, requested.primary_key
        )
        .into());
    }
    let pk = requested.validate_pk(pk)?;
    let pk_pg = sql_val_to_pg(&pk, requested.pk_col().ty)?;
    let qt = qualify_table(pg_schema, &requested.name)?;
    let pk_q = quote_col_ident("primary_key", &requested.primary_key)?;
    let inferred = if has_affinity_candidate(stored, requested) {
        load_inferred_cols_exec(exec, pg_schema, scope, &requested.name).await?
    } else {
        BTreeSet::new()
    };
    let cols = select_projected_cols_sql(requested, stored, &inferred)?;
    let sql = format!("SELECT {cols} FROM {qt} WHERE \"scope\" = $1 AND {pk_q} = $2");
    let rows = exec.query(&sql, &[PgValue::text(scope), pk_pg]).await?;
    Ok(rows
        .first()
        .map(|r| decode_row_data(r, requested))
        .transpose()?)
}

pub async fn table_query_projected_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    requested: &TableSpec,
    stored: &TableSpec,
    query: &TableQuery,
) -> Result<Vec<RowData>, ReadTxFailure> {
    table_query_projected_exec(
        &mut QueryExec::Tx(tx),
        pg_schema,
        scope,
        requested,
        stored,
        query,
    )
    .await
}

pub(crate) async fn table_query_projected_exec(
    exec: &mut QueryExec<'_>,
    pg_schema: &str,
    scope: &str,
    requested: &TableSpec,
    stored: &TableSpec,
    query: &TableQuery,
) -> Result<Vec<RowData>, ReadTxFailure> {
    if stored.find_col(&requested.primary_key).is_none() {
        return Err(format!(
            "table '{}' is missing primary key column '{}'",
            requested.name, requested.primary_key
        )
        .into());
    }
    query.validate_against(requested)?;
    let qt = qualify_table(pg_schema, &requested.name)?;
    let inferred = if has_affinity_candidate(stored, requested) {
        load_inferred_cols_exec(exec, pg_schema, scope, &requested.name).await?
    } else {
        BTreeSet::new()
    };
    let cols = select_projected_cols_sql(requested, stored, &inferred)?;
    let mut sql = format!("SELECT {cols} FROM {qt} WHERE \"scope\" = $1");
    let mut params = vec![PgValue::text(scope)];

    for f in &query.filters {
        let (ty, _) = requested.col_type(&f.column).ok_or_else(|| {
            format!(
                "filter references unknown column '{}' on '{}'",
                f.column, requested.name
            )
        })?;
        let col_expr = filter_col_expr(&f.column, ty, requested, stored, &inferred)?;
        match &f.op {
            FilterOp::Eq(v) => push_bin_filter(&mut sql, &mut params, &col_expr, "=", v, ty)?,
            FilterOp::Ne(v) => push_bin_filter(&mut sql, &mut params, &col_expr, "<>", v, ty)?,
            FilterOp::Gt(v) => push_bin_filter(&mut sql, &mut params, &col_expr, ">", v, ty)?,
            FilterOp::Gte(v) => push_bin_filter(&mut sql, &mut params, &col_expr, ">=", v, ty)?,
            FilterOp::Lt(v) => push_bin_filter(&mut sql, &mut params, &col_expr, "<", v, ty)?,
            FilterOp::Lte(v) => push_bin_filter(&mut sql, &mut params, &col_expr, "<=", v, ty)?,
            FilterOp::In(vals) => {
                if vals.is_empty() {
                    return Ok(Vec::new());
                }
                let mut ph = Vec::with_capacity(vals.len());
                for v in vals {
                    params.push(sql_val_to_pg(v, ty)?);
                    ph.push(format!("${}", params.len()));
                }
                sql.push_str(&format!(" AND {col_expr} IN ({})", ph.join(", ")));
            }
            FilterOp::IsNull => sql.push_str(&format!(" AND {col_expr} IS NULL")),
            FilterOp::IsNotNull => sql.push_str(&format!(" AND {col_expr} IS NOT NULL")),
        }
    }

    let pk_q = quote_col_ident("primary_key", &requested.primary_key)?;
    if !query.order_by.is_empty() {
        let mut clauses = Vec::with_capacity(query.order_by.len() + 1);
        for o in &query.order_by {
            let (ty, req_nullable) = requested.col_type(&o.column).ok_or_else(|| {
                format!(
                    "order_by references unknown column '{}' on '{}'",
                    o.column, requested.name
                )
            })?;
            let expr = filter_col_expr(&o.column, ty, requested, stored, &inferred)?;
            let dir = match (
                o.desc,
                is_order_col_physically_nullable(&o.column, stored, req_nullable),
            ) {
                // Match SQLite/MemoryBackend NULL-first on ASC and NULL-last on DESC for nullable
                // columns; omit NULLS override on physically NOT NULL columns so PostgreSQL uses
                // default B-tree forward (`ASC`) and backward (`DESC`) index scans.
                (true, true) => "DESC NULLS LAST",
                (false, true) => "ASC NULLS FIRST",
                (true, false) => "DESC",
                (false, false) => "ASC",
            };
            clauses.push(format!("{expr} {dir}"));
        }
        if !query
            .order_by
            .iter()
            .any(|o| o.column == requested.primary_key)
        {
            clauses.push(format!("{pk_q} ASC"));
        }
        sql.push_str(&format!(" ORDER BY {}", clauses.join(", ")));
    } else {
        sql.push_str(&format!(" ORDER BY {pk_q} ASC"));
    }

    let lim = i64::try_from(query.limit.unwrap_or(500).clamp(1, 5000)).unwrap_or(500);
    params.push(PgValue::int64(lim));
    sql.push_str(&format!(" LIMIT ${}", params.len()));

    let rows = exec.query(&sql, &params).await?;
    Ok(rows
        .iter()
        .map(|r| decode_row_data(r, requested))
        .collect::<Result<Vec<_>, _>>()?)
}

fn is_order_col_physically_nullable(
    col_name: &str,
    stored: &TableSpec,
    req_nullable: bool,
) -> bool {
    if col_name == stored.primary_key {
        return false;
    }
    if let Some((_, stored_nullable)) = stored.col_type(col_name) {
        return stored_nullable;
    }
    if matches!(col_name, "version" | "updated_at") {
        return false;
    }
    req_nullable
}

fn filter_col_expr(
    col_name: &str,
    ty: ColType,
    requested: &TableSpec,
    stored: &TableSpec,
    inferred: &BTreeSet<String>,
) -> Result<String, String> {
    if let Some((stored_ty, _)) = stored.col_type(col_name) {
        let cq = quote_col_ident("column", col_name)?;
        return Ok(projected_col_expr(&cq, col_name, stored_ty, ty, inferred));
    }
    if matches!(col_name, "version") {
        return Ok("1::BIGINT".into());
    }
    if matches!(col_name, "updated_at") {
        return Ok("0::BIGINT".into());
    }
    let nullable = requested.find_col(col_name).is_none_or(|c| c.nullable);
    if nullable {
        Ok(format!("NULL::{}", pg_col_type(ty)))
    } else {
        Ok(pg_default_literal(ty).to_string())
    }
}

fn push_bin_filter(
    sql: &mut String,
    params: &mut Vec<PgValue>,
    col_expr: &str,
    op: &str,
    val: &SqlVal,
    ty: ColType,
) -> Result<(), String> {
    params.push(sql_val_to_pg(val, ty)?);
    sql.push_str(&format!(" AND {col_expr} {op} ${}", params.len()));
    Ok(())
}

#[cfg(test)]
#[path = "../tests/orm_perf_test.rs"]
mod orm_perf_test;

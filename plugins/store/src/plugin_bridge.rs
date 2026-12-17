//! Generic dynamic-table schema conversion and `store/table_*` RPC dispatch.

use crate::{
    validate_sql_ident, Caller, ColSpec, ColType, CommitError, CommitOp, IndexSpec, Precondition,
    RowData, SqlVal, Store, TableQuery, TableSpec,
};
use impromptu_host::plugin::{
    is_reserved_core_table, Capability, PluginSpec, StoreDeletedResult,
    StoreRowResult, StoreRowsResult, StoreTableDeleteParams, StoreTableFormat,
    StoreTableGetParams, StoreTablePatchParams, StoreTablePutParams, StoreTableQueryParams,
    TableAccessDecl, TableDecl, METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET,
    METHOD_STORE_TABLE_PATCH, METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY,
};
use impromptu_host::rpc::{RpcError, RpcErrorCode};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const MAX_PLUGIN_TABLES: usize = 32;
const MAX_PLUGIN_COLS: usize = 64;
const MAX_PLUGIN_INDEXES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowFormat {
    /// `{ "columns": { ... }, "version": v, "updated_at": u }` for `StoreRowResult` RPC.
    Nested,
    /// `{ "<col>": ..., "_version": v, "_updated_at": u }` for `/api/plugins/widgets/.../tables` &
    /// `/store`.
    Flat,
}

fn parse_col_type(raw: &str) -> Result<ColType, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" | "str" | "string" => Ok(ColType::Text),
        "int" | "i64" | "integer" => Ok(ColType::Int),
        "real" | "f64" | "float" | "double" => Ok(ColType::Real),
        "bool" | "boolean" => Ok(ColType::Bool),
        "blob" | "bytes" => Ok(ColType::Blob),
        "json" => Ok(ColType::Json),
        other => Err(format!("unsupported plugin table column type '{other}'")),
    }
}

pub fn table_decl_to_spec(decl: &TableDecl) -> Result<TableSpec, String> {
    validate_sql_ident("table", &decl.name)?;
    if is_reserved_core_table(&decl.name) {
        return Err(format!("plugin cannot define reserved core table '{}'", decl.name));
    }
    system_table_decl_to_spec(decl)
}

/// Converts a host/system-owned [`TableDecl`] (which may live in `is_reserved_core_table`, but
/// never shadows built-in graph/event storage tables) into a validated [`TableSpec`].
pub fn system_table_decl_to_spec(decl: &TableDecl) -> Result<TableSpec, String> {
    validate_sql_ident("table", &decl.name)?;
    if matches!(
        decl.name.to_ascii_lowercase().as_str(),
        "nodes" | "edges" | "events" | "node_tags" | "store_meta"
    ) || decl.name.to_ascii_lowercase().starts_with("sqlite_")
    {
        return Err(format!("cannot define built-in store table '{}'", decl.name));
    }
    if decl.columns.is_empty() || decl.columns.len() > MAX_PLUGIN_COLS {
        return Err(format!("table '{}' must have 1..={MAX_PLUGIN_COLS} columns", decl.name));
    }
    if decl.indexes.len() > MAX_PLUGIN_INDEXES {
        return Err(format!("table '{}' exceeds {MAX_PLUGIN_INDEXES} indexes", decl.name));
    }
    validate_sql_ident("primary_key", &decl.primary_key)?;
    let columns = decl
        .columns
        .iter()
        .map(|c| {
            validate_sql_ident("column", &c.name)?;
            Ok(ColSpec { name: c.name.clone(), ty: parse_col_type(&c.ty)?, nullable: c.nullable })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let indexes = decl
        .indexes
        .iter()
        .map(|idx| {
            validate_sql_ident("index", &idx.name)?;
            for col in &idx.columns {
                validate_sql_ident("index column", col)?;
            }
            Ok(IndexSpec {
                name: idx.name.clone(),
                columns: idx.columns.clone(),
                unique: idx.unique,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let spec = TableSpec::new(decl.name.clone(), decl.primary_key.clone(), columns)
        .with_indexes(indexes)
        .with_versioned(decl.versioned);
    spec.validate()?;
    Ok(spec)
}

fn json_to_sql(val: &Value, ty: Option<ColType>) -> Result<SqlVal, String> {
    if val.is_null() {
        return Ok(SqlVal::Null);
    }
    match ty {
        Some(ColType::Text) => {
            val.as_str().map(|s| SqlVal::Text(s.to_owned())).ok_or_else(|| "expected string".into())
        }
        Some(ColType::Int) => val.as_i64().map(SqlVal::Int).ok_or_else(|| "expected int".into()),
        Some(ColType::Real) => {
            val.as_f64().map(SqlVal::Real).ok_or_else(|| "expected number".into())
        }
        Some(ColType::Bool) => {
            val.as_bool().map(SqlVal::Bool).ok_or_else(|| "expected bool".into())
        }
        Some(ColType::Json) => Ok(SqlVal::Json(val.clone())),
        Some(ColType::Blob) => {
            let arr = val.as_array().ok_or("expected byte array")?;
            let bytes = arr
                .iter()
                .map(|x| x.as_u64().and_then(|n| u8::try_from(n).ok()).ok_or("expected u8"))
                .collect::<Result<Vec<u8>, _>>()?;
            Ok(SqlVal::Blob(bytes))
        }
        None => match val {
            Value::String(s) => Ok(SqlVal::Text(s.clone())),
            Value::Bool(b) => Ok(SqlVal::Bool(*b)),
            Value::Number(n) => n
                .as_i64()
                .map(SqlVal::Int)
                .or_else(|| n.as_f64().map(SqlVal::Real))
                .ok_or_else(|| "invalid number".into()),
            _ => Ok(SqlVal::Json(val.clone())),
        },
    }
}

fn sql_to_json(v: &SqlVal) -> Value {
    match v {
        SqlVal::Null => Value::Null,
        SqlVal::Text(s) => Value::String(s.clone()),
        SqlVal::Int(i) => Value::Number((*i).into()),
        SqlVal::Real(f) => {
            serde_json::Number::from_f64(*f).map(Value::Number).unwrap_or(Value::Null)
        }
        SqlVal::Bool(b) => Value::Bool(*b),
        SqlVal::Blob(b) => Value::Array(b.iter().map(|x| Value::from(*x)).collect()),
        SqlVal::Json(val) => val.clone(),
    }
}

pub fn row_to_json(row: &RowData, format: RowFormat) -> Value {
    let mut cols = Map::new();
    for (k, v) in &row.columns {
        cols.insert(k.clone(), sql_to_json(v));
    }
    match format {
        RowFormat::Nested => {
            let mut obj = Map::new();
            obj.insert("columns".into(), Value::Object(cols));
            if let Some(v) = row.version {
                obj.insert("version".into(), json!(v));
            }
            if let Some(u) = row.updated_at {
                obj.insert("updated_at".into(), json!(u));
            }
            Value::Object(obj)
        }
        RowFormat::Flat => {
            if let Some(v) = row.version {
                cols.insert("_version".into(), json!(v));
            }
            if let Some(u) = row.updated_at {
                cols.insert("_updated_at".into(), json!(u));
            }
            Value::Object(cols)
        }
    }
}

fn col_type_for(decl: Option<&TableDecl>, col: &str) -> Option<ColType> {
    decl?.columns.iter().find(|c| c.name == col).and_then(|c| parse_col_type(&c.ty).ok())
}

fn pk_from_json(v: &Value, pk_ty: Option<ColType>) -> Result<SqlVal, String> {
    match pk_ty {
        Some(ty) => json_to_sql(v, Some(ty)),
        None => {
            if let Some(s) = v.as_str() {
                Ok(SqlVal::Text(s.into()))
            } else if let Some(n) = v.as_i64() {
                Ok(SqlVal::Int(n))
            } else {
                Err("primary key must be string or integer".into())
            }
        }
    }
}

fn version_pre(table: &str, pk: &SqlVal, expected_version: Option<u64>) -> Vec<Precondition> {
    expected_version
        .map(|expected| {
            vec![Precondition::TableVersion { table: table.to_string(), pk: pk.clone(), expected }]
        })
        .unwrap_or_default()
}

fn commit_err_to_rpc(err: CommitError) -> RpcError {
    crate::rpc::commit_error_to_rpc(err)
}

fn resolve_row_format(req_fmt: Option<StoreTableFormat>, default_fmt: RowFormat) -> RowFormat {
    match req_fmt {
        Some(StoreTableFormat::Nested) => RowFormat::Nested,
        Some(StoreTableFormat::Flat) => RowFormat::Flat,
        None => default_fmt,
    }
}

/// Extracts `(table_name, is_write)` from a `store/table_*` `core::rpc` call for ACL checks.
pub fn extract_store_table_and_write(method: &str, params: &Value) -> Result<(String, bool), RpcError> {
    let write = matches!(
        method,
        METHOD_STORE_TABLE_PUT | METHOD_STORE_TABLE_PATCH | METHOD_STORE_TABLE_DELETE
    );
    let table = params
        .get("table")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "missing 'table'"))?
        .to_string();
    Ok((table, write))
}

fn invalid_params(e: impl Into<String>) -> RpcError {
    RpcError::new(RpcErrorCode::InvalidParams, e.into())
}

fn format_single_row(row: Option<Value>, fmt: RowFormat) -> Value {
    if fmt == RowFormat::Flat {
        row.unwrap_or(Value::Null)
    } else {
        json!(StoreRowResult { row })
    }
}

fn exec_store_table_put(
    store: &Store,
    actor: &str,
    decl: Option<&TableDecl>,
    req: StoreTablePutParams,
    default_format: RowFormat,
) -> Result<Value, RpcError> {
    let pk_ty = decl.and_then(|d| col_type_for(Some(d), &d.primary_key));
    let fmt = resolve_row_format(req.format, default_format);
    let row_obj = req.row.as_object().ok_or_else(|| invalid_params("missing row object"))?;
    let (values, pk) = if let Some(d) = decl {
        let mut values = BTreeMap::new();
        for col in &d.columns {
            let v = row_obj.get(&col.name).unwrap_or(&Value::Null);
            let ty = parse_col_type(&col.ty).map_err(invalid_params)?;
            values.insert(col.name.clone(), json_to_sql(v, Some(ty)).map_err(invalid_params)?);
        }
        let pk = req
            .pk
            .as_ref()
            .map(|v| pk_from_json(v, pk_ty))
            .transpose()
            .map_err(invalid_params)?
            .or_else(|| values.get(&d.primary_key).cloned())
            .ok_or_else(|| invalid_params("missing primary key"))?;
        (values, pk)
    } else {
        let mut values = BTreeMap::new();
        for (k, v) in row_obj {
            values.insert(k.clone(), json_to_sql(v, None).map_err(invalid_params)?);
        }
        let pk = req
            .pk
            .as_ref()
            .map(|v| pk_from_json(v, None))
            .transpose()
            .map_err(invalid_params)?
            .or_else(|| values.get("id").cloned())
            .ok_or_else(|| invalid_params("missing primary key"))?;
        (values, pk)
    };
    let pre = version_pre(&req.table, &pk, req.expected_version);
    let op = CommitOp::TablePut {
        table: req.table,
        pk,
        values,
        actor: actor.to_string(),
        silent: false,
    };
    let res = store.commit_as(&Caller::new(actor), &pre, &[op]).map_err(commit_err_to_rpc)?;
    Ok(format_single_row(res.table_rows.first().map(|r| row_to_json(&r.row, fmt)), fmt))
}

fn exec_store_table_patch(
    store: &Store,
    actor: &str,
    decl: Option<&TableDecl>,
    req: StoreTablePatchParams,
    default_format: RowFormat,
) -> Result<Value, RpcError> {
    let pk_ty = decl.and_then(|d| col_type_for(Some(d), &d.primary_key));
    let fmt = resolve_row_format(req.format, default_format);
    let pk = pk_from_json(&req.pk, pk_ty).map_err(invalid_params)?;
    let mut fields = BTreeMap::new();
    for (k, v) in &req.fields {
        let ty = match decl {
            Some(d) => Some(
                col_type_for(Some(d), k)
                    .ok_or_else(|| invalid_params(format!("unknown column '{k}'")))?,
            ),
            None => None,
        };
        fields.insert(k.clone(), json_to_sql(v, ty).map_err(invalid_params)?);
    }
    let pre = version_pre(&req.table, &pk, req.expected_version);
    let op = CommitOp::TablePatch {
        table: req.table,
        pk,
        fields,
        actor: actor.to_string(),
        silent: false,
    };
    let res = store.commit_as(&Caller::new(actor), &pre, &[op]).map_err(commit_err_to_rpc)?;
    Ok(format_single_row(res.table_rows.first().map(|r| row_to_json(&r.row, fmt)), fmt))
}

fn resolve_target_store<'a>(
    primary: &'a Store,
    file: Option<&str>,
) -> Result<std::borrow::Cow<'a, Store>, RpcError> {
    let Some(f) = file.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(std::borrow::Cow::Borrowed(primary));
    };
    match primary.open_sibling(f) {
        Ok(Some(sib)) => Ok(std::borrow::Cow::Owned(sib)),
        Ok(None) => Ok(std::borrow::Cow::Borrowed(primary)),
        Err(e) => Err(invalid_params(e)),
    }
}

pub fn exec_store_table_rpc(
    store: &Store,
    actor: &str,
    decl: Option<&TableDecl>,
    access: Option<&TableAccessDecl>,
    method: &str,
    params: Value,
    default_format: RowFormat,
) -> Result<Value, RpcError> {
    let pk_ty = decl.and_then(|d| col_type_for(Some(d), &d.primary_key));
    let req_file = match params.get("file") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => return Err(invalid_params("'file' must be a string")),
    };
    let expected_file = match decl {
        Some(d) => d.file.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        None => access.and_then(|a| a.file.as_deref()).map(str::trim).filter(|s| !s.is_empty()),
    };
    if let Some(req_f) = req_file.as_deref() {
        if Some(req_f) != expected_file {
            let tname = params
                .get("table")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| decl.map(|d| d.name.as_str()))
                .or_else(|| access.map(|a| a.name.as_str()))
                .unwrap_or("");
            let msg = match expected_file {
                Some(exp) => format!("table '{tname}' is bound to sibling file '{exp}', not '{req_f}'"),
                None => format!("table '{tname}' is bound to primary store, not sibling file '{req_f}'"),
            };
            return Err(RpcError::new(RpcErrorCode::Forbidden, msg));
        }
    }
    let target_store = resolve_target_store(store, expected_file)?;
    let store = target_store.as_ref();
    match method {
        METHOD_STORE_TABLE_QUERY => {
            let req: StoreTableQueryParams =
                serde_json::from_value(params).map_err(|e| invalid_params(e.to_string()))?;
            let fmt = resolve_row_format(req.format, default_format);
            let rows = store
                .raw_table_query(&req.table, TableQuery { limit: req.limit, ..Default::default() })
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            let mapped: Vec<Value> = rows.iter().map(|r| row_to_json(r, fmt)).collect();
            if fmt == RowFormat::Flat {
                Ok(Value::Array(mapped))
            } else {
                Ok(json!(StoreRowsResult { rows: mapped }))
            }
        }
        METHOD_STORE_TABLE_GET => {
            let req: StoreTableGetParams =
                serde_json::from_value(params).map_err(|e| invalid_params(e.to_string()))?;
            let fmt = resolve_row_format(req.format, default_format);
            let pk = pk_from_json(&req.pk, pk_ty).map_err(invalid_params)?;
            let row = store
                .raw_table_get(&req.table, pk)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
                .as_ref()
                .map(|r| row_to_json(r, fmt));
            Ok(format_single_row(row, fmt))
        }
        METHOD_STORE_TABLE_PUT => {
            let req: StoreTablePutParams =
                serde_json::from_value(params).map_err(|e| invalid_params(e.to_string()))?;
            exec_store_table_put(store, actor, decl, req, default_format)
        }
        METHOD_STORE_TABLE_PATCH => {
            let req: StoreTablePatchParams =
                serde_json::from_value(params).map_err(|e| invalid_params(e.to_string()))?;
            exec_store_table_patch(store, actor, decl, req, default_format)
        }
        METHOD_STORE_TABLE_DELETE => {
            let req: StoreTableDeleteParams =
                serde_json::from_value(params).map_err(|e| invalid_params(e.to_string()))?;
            let fmt = resolve_row_format(req.format, default_format);
            let pk = pk_from_json(&req.pk, pk_ty).map_err(invalid_params)?;
            match fmt {
                RowFormat::Nested => {
                    let deleted = store
                        .raw_table_delete(&Caller::new(actor), &req.table, pk, false)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    Ok(json!(StoreDeletedResult { deleted }))
                }
                RowFormat::Flat => {
                    let pre = version_pre(&req.table, &pk, req.expected_version);
                    let op = CommitOp::TableDelete {
                        table: req.table,
                        pk,
                        actor: actor.to_string(),
                        silent: false,
                    };
                    let res = store.commit_as(&Caller::new(actor), &pre, &[op]).map_err(commit_err_to_rpc)?;
                    Ok(Value::Bool(!res.deleted_rows.is_empty()))
                }
            }
        }
        other => Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("unsupported store rpc method '{other}'"),
        )),
    }
}

pub fn ensure_plugin_tables(
    store: &Store,
    specs: &[PluginSpec],
    require_table_cap: bool,
) -> Result<(), String> {
    for spec in specs {
        if require_table_cap && !spec.allowed.allows(Capability::Tables) {
            continue;
        }
        for decl in &spec.tables {
            if !is_reserved_core_table(&decl.name) {
                let target = match decl.file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(f) => store.open_sibling(f)?,
                    None => None,
                };
                target
                    .as_ref()
                    .unwrap_or(store)
                    .ensure_table_spec(&table_decl_to_spec(decl)?)?;
            }
        }
    }
    Ok(())
}


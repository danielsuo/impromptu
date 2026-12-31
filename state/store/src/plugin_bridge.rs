//! Generic dynamic-table schema conversion and `store/table_*` RPC dispatch.

use crate::rpc::{
    StoreDeletedResult, StoreRowResult, StoreRowsResult, StoreTableDeleteParams, StoreTableFormat,
    StoreTableGetParams, StoreTablePatchParams, StoreTablePutParams, StoreTableQueryParams,
    METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PATCH,
    METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY,
};
use crate::{
    validate_sql_ident, Caller, ColSpec, ColType, CommitError, CommitOp, IndexSpec, Precondition,
    RowData, SqlVal, Store, TableQuery, TableSpec,
};
use impromptu_core::plugin::{
    is_reserved_core_table,
    Capability,
    PluginSpec,
    TableAccessDecl,
    TableDecl,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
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

use impromptu_core::state::parse_plugin_col_type as parse_col_type;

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
    if crate::orm::is_builtin_store_table(&decl.name)
        || decl.name.eq_ignore_ascii_case("node_tags")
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

pub use impromptu_core::state::is_store_bridge_method;

fn resolve_bridge_caller(plugin: &str, requested: Option<&str>) -> Result<Caller, RpcError> {
    use impromptu_core::state::{
        canonical_caller_principal, is_agent_principal, is_human_principal, is_store_principal,
    };
    let plugin_self = format!("agent:{plugin}");
    let plugin_ns = format!("agent:plugin.{plugin}");
    let Some(raw) = requested else {
        // Never let an OOP plugin inherit the host's principal; default strictly to its own
        // namespaced plugin agent identity.
        let fallback = canonical_caller_principal(&plugin_ns)
            .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
        return Ok(Caller::raw(fallback));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "human"
        || is_store_principal(trimmed)
        || is_human_principal(trimmed)
    {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("plugin '{plugin}': caller '{trimmed}' is forbidden over the Store bridge"),
        ));
    }
    let cand = canonical_caller_principal(trimmed)
        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
    if !is_agent_principal(&cand) || (cand != plugin_self && cand != plugin_ns) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("plugin '{plugin}': cannot commit as foreign caller '{cand}'"),
        ));
    }
    Ok(Caller::raw(cand))
}

fn resolve_bridge_base_backend(
    primary: &Store,
    resolver: Option<&dyn impromptu_core::state::TurnStoreResolver>,
    store_alias: Option<&str>,
    access: impromptu_core::state::StoreAccessKind,
) -> Result<std::sync::Arc<dyn crate::StoreBackend>, RpcError> {
    match store_alias {
        None => Ok(primary.as_hooked_backend()),
        Some(alias) => {
            let Some(res) = resolver else {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!(
                        "store alias '{alias}' rejected: no TurnStoreResolver attached to bridge"
                    ),
                ));
            };
            let resolved = res
                .resolve_turn_store(Some(alias), None, access)
                .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
            Ok(resolved.backend)
        }
    }
}

fn open_sibling_err_to_rpc(err: String) -> RpcError {
    if err.contains(crate::policy::PERMISSION_DENIED_PREFIX) {
        RpcError::new(RpcErrorCode::Forbidden, err)
    } else {
        invalid_params(err)
    }
}

fn authorize_bridge_sibling(
    base: &dyn crate::StoreBackend,
    policy: &crate::SessionReadPolicy,
    file: &str,
) -> Result<(), RpcError> {
    let allowed = crate::StoreServerAuth::unarmed().allowed_siblings();
    policy.authorize_open_sibling_for_backend(base, &allowed, file, None)
}

fn open_bridge_target(
    base: std::sync::Arc<dyn crate::StoreBackend>,
    file: Option<&str>,
    policy: &crate::SessionReadPolicy,
    access: impromptu_core::state::StoreAccessKind,
) -> Result<(std::sync::Arc<dyn crate::StoreBackend>, bool), RpcError> {
    let Some(f) = file else {
        return Ok((base, false));
    };
    authorize_bridge_sibling(base.as_ref(), policy, f)?;
    match base.open_sibling(f) {
        Ok(Some(sib)) => {
            let base_multi_user =
                matches!(policy, crate::SessionReadPolicy::Principal { multi_user: true, .. });
            if access == impromptu_core::state::StoreAccessKind::Write && base_multi_user {
                let sib_store = Store::from_backend_unhooked(std::sync::Arc::clone(&sib));
                crate::rpc_server::ensure_store_multi_user_sync(&sib_store)?;
            }
            Ok((sib, true))
        }
        Ok(None) => Ok((base, false)),
        Err(e) => Err(open_sibling_err_to_rpc(e)),
    }
}

fn check_bridge_principal_not_revoked(
    base: &dyn crate::StoreBackend,
    plugin: &str,
    principal: &str,
    prefetched: &BTreeMap<String, Option<crate::backend::Node>>,
) -> Result<(), RpcError> {
    let internal = |e: String| RpcError::new(RpcErrorCode::InternalError, e);
    let revoked = match prefetched.get(principal.trim()) {
        Some(node) => node.as_ref().is_some_and(crate::backend::node_is_revoked),
        None => crate::backend::backend_node_is_revoked(base, principal).map_err(internal)?,
    };
    if revoked {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("plugin '{plugin}': principal '{principal}' is disabled/revoked"),
        ));
    }
    Ok(())
}

fn is_bridge_control_plane_node_ref(raw: &str) -> bool {
    use crate::policy::model::is_global_control_plane_node_id;
    use impromptu_core::state::{is_policy_node_id, POLICY_ID_PREFIX};
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix("node:").unwrap_or(trimmed).trim();
    let low_raw = trimmed.to_ascii_lowercase();
    let low = low_raw.strip_prefix("node:").unwrap_or(&low_raw).trim();
    is_policy_node_id(bare)
        || low.starts_with(POLICY_ID_PREFIX)
        || is_global_control_plane_node_id(low)
        || low.starts_with("human:")
        || low.starts_with("agent:")
}

fn validate_bridge_commit_ops(
    plugin: &str,
    caller_principal: &str,
    ops: &[CommitOp],
) -> Result<(), RpcError> {
    use impromptu_core::state::{Handle, OMITTED_ACTOR};
    let reject_cp = |target: &str| -> Result<(), RpcError> {
        if is_bridge_control_plane_node_ref(target) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!(
                    "plugin '{plugin}': control-plane node '{target}' cannot be mutated over the Store bridge"
                ),
            ));
        }
        Ok(())
    };
    for op in ops {
        match op {
            CommitOp::PutNode { id, owner, .. } => {
                if let Some(id) = id {
                    reject_cp(id)?;
                }
                if !owner.is_empty() && owner != OMITTED_ACTOR && owner != caller_principal {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "plugin '{plugin}': PutNode owner '{owner}' must be empty or match caller '{caller_principal}'"
                        ),
                    ));
                }
            }
            CommitOp::PatchNode { id, .. }
            | CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => reject_cp(id)?,
            CommitOp::PutEdge { src, dst, .. } | CommitOp::DeleteEdge { src, dst, .. } => {
                reject_cp(src)?;
                match dst {
                    Handle::Node(id) => reject_cp(id)?,
                    Handle::Human(id) => reject_cp(&format!("human:{id}"))?,
                    Handle::Agent(id) => reject_cp(&format!("agent:{id}"))?,
                    Handle::Role(_) => {}
                }
            }
            CommitOp::TablePut { .. }
            | CommitOp::TablePatch { .. }
            | CommitOp::TableDelete { .. }
            | CommitOp::EmitEvent { .. } => {}
        }
    }
    Ok(())
}

/// Prefetches `ALL_POLICY_NODE_IDS` (plus `store:meta` and any `principals`) in a single
/// `StoreRead::Snapshot` round-trip, avoiding 10+ serial RPCs per bridge call on remote/OOP
/// backends while falling back to direct `base.read` if a backend omits or rejects snapshots.
fn prefetch_bridge_base_nodes(
    base: &dyn crate::StoreBackend,
    principals: &[&str],
) -> BTreeMap<String, Option<crate::backend::Node>> {
    use impromptu_core::state::{
        StoreRead, StoreReadResult, ALL_POLICY_NODE_IDS, STORE_META_NODE_ID,
    };
    let mut ids: Vec<&str> = Vec::with_capacity(ALL_POLICY_NODE_IDS.len() + 1 + principals.len());
    ids.push(STORE_META_NODE_ID);
    ids.extend_from_slice(&ALL_POLICY_NODE_IDS);
    for &p in principals {
        let clean = p.trim();
        if !clean.is_empty() && !ids.contains(&clean) {
            ids.push(clean);
        }
    }
    let reads = ids.iter().map(|&id| StoreRead::Node { id: id.to_string() }).collect();
    let mut out = BTreeMap::new();
    if let Ok(StoreReadResult::Snapshot(snap)) = base.read(StoreRead::Snapshot { reads }) {
        if snap.results.len() == ids.len() {
            for (id, res) in ids.into_iter().zip(snap.results) {
                if let StoreReadResult::Node(node) = res {
                    out.insert(id.to_string(), node);
                }
            }
        }
    }
    out
}

fn load_bridge_policy_engine(
    base: &dyn crate::StoreBackend,
    prefetched: &BTreeMap<String, Option<crate::backend::Node>>,
) -> Result<std::sync::Arc<dyn crate::pipeline::ReadAuthorizer>, RpcError> {
    use impromptu_core::state::{StoreRead, StoreReadResult};
    let engine = std::sync::Arc::new(crate::policy::DeclarativePolicyEngine::new());
    let rf = |req: StoreRead| {
        if let StoreRead::Node { ref id } = req {
            if let Some(node) = prefetched.get(id.as_str()) {
                return Ok(StoreReadResult::Node(node.clone()));
            }
        }
        base.read(req)
    };
    engine
        .load_bundle_with_read(&rf)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    Ok(engine.read_authorizer())
}

fn build_bridge_read_policy(
    primary: &Store,
    base: &dyn crate::StoreBackend,
    plugin: &str,
    bound_override: Option<&str>,
    store_alias: Option<&str>,
    file: Option<&str>,
    check_revoked: bool,
) -> Result<crate::SessionReadPolicy, RpcError> {
    use crate::pipeline::ReadAuthorizerHandle;
    use crate::policy::DeclarativePolicyEngine;
    use impromptu_core::state::{
        canonical_caller_principal, is_multi_user_backend, is_multi_user_meta_body,
        store_members_is_populated, STORE_META_NODE_ID,
    };
    let internal = |e: String| RpcError::new(RpcErrorCode::InternalError, e);
    let default_bound = canonical_caller_principal(&format!("agent:plugin.{plugin}"))
        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
    let bound = match bound_override {
        Some(raw) => {
            canonical_caller_principal(raw).map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?
        }
        None => default_bound.clone(),
    };
    let primary_authz = if store_alias.is_none() && file.is_none() {
        primary.declarative_policy_read_authorizer()
    } else {
        None
    };
    // Prefetch only when `base` is remote RPC and we need a fresh policy bundle, collapsing
    // `store:meta`, `ALL_POLICY_NODE_IDS`, and the checked principal(s) into one snapshot read.
    let preload_bundle = file.is_some() || (primary_authz.is_none() && base.is_remote_rpc());
    let mut prefetched = if preload_bundle && base.is_remote_rpc() {
        let principals: &[&str] = if check_revoked {
            &[bound.as_str(), default_bound.as_str()]
        } else {
            &[]
        };
        prefetch_bridge_base_nodes(base, principals)
    } else {
        BTreeMap::new()
    };
    if check_revoked {
        check_bridge_principal_not_revoked(base, plugin, &bound, &prefetched)?;
        if bound != default_bound {
            check_bridge_principal_not_revoked(base, plugin, &default_bound, &prefetched)?;
        }
    }
    // Resolve tenancy and declarative RBAC against `base` (before opening any sibling DB) so
    // alias stores keep their own `policy:*` rules and sibling DBs neither bypass tenancy/RBAC
    // nor pollute `primary`'s cached policy engine.
    let meta_mu = match prefetched.remove(STORE_META_NODE_ID) {
        Some(node) => node.filter(|n| !n.deleted).is_some_and(|n| is_multi_user_meta_body(&n.body)),
        None => is_multi_user_backend(base).map_err(|e| internal(e.to_string()))?,
    };
    let multi_user = meta_mu || store_members_is_populated(base).map_err(internal)?;
    let authorizer = if let Some(authz) = primary_authz {
        authz
    } else if preload_bundle {
        load_bridge_policy_engine(base, &prefetched)?
    } else {
        std::sync::Arc::new(DeclarativePolicyEngine::new()).read_authorizer()
    };
    Ok(crate::SessionReadPolicy::Principal {
        bound,
        is_human: false,
        restricted_tables: crate::StoreServerAuth::unarmed().restricted_tables(),
        multi_user,
        authorizer: Some(ReadAuthorizerHandle::new(authorizer)),
    })
}

fn clamp_bridge_event_limits(req: &mut impromptu_core::state::StoreRead) {
    use impromptu_core::state::{EventsPageQuery, StoreRead};
    match req {
        StoreRead::EventsSince { limit, .. } => {
            *limit = Some(EventsPageQuery { limit: *limit, ..Default::default() }.clamped_limit());
        }
        StoreRead::EventsQuery { query } => {
            query.limit = Some(query.clamped_limit());
        }
        StoreRead::Snapshot { reads } => {
            for sub in reads {
                clamp_bridge_event_limits(sub);
            }
        }
        _ => {}
    }
}

/// Executes one of the five host reverse-RPC Store bridge methods
/// (`store/{read,try_read_table,commit,ensure_table,open_sibling}`) against `primary` (or a
/// `TurnStoreResolver`-selected alias when `params.store` is set).
///
/// Kept separate from [`exec_store_table_rpc`] so widget HTTP table routes never expose generic
/// Store commits or reads. Re-validates payload structure, sibling filenames, built-in tables,
/// `state:*` node/edge/event exclusion, and caller identity (strictly `agent:<plugin>` or
/// `agent:plugin.<plugin>`, defaulting omitted callers to `agent:plugin.<plugin>`), and scopes all
/// five methods through [`crate::SessionReadPolicy::Principal`] (with default restricted agent
/// tables, base-store tenancy, and declarative RBAC loaded from the target primary or alias store,
/// plus bounded event-scan limits on `store/read`). Every sibling-targeted call (including
/// `store/open_sibling`) enforces base-store principal revocation and
/// [`crate::SessionReadPolicy::authorize_open_sibling_for_backend`] against
/// `StoreServerAuth::unarmed().allowed_siblings()` before opening (mapping
/// `PERMISSION_DENIED_PREFIX` open errors to `Forbidden`); writable sibling opens
/// (`store/commit` and `store/ensure_table`) on a `MultiUser` base propagate `MultiUser` tenancy
/// onto an opened local sibling or read-verify it fail-closed on a remote RPC sibling, leaving
/// read-only opens, `SingleUser` stores, and single-namespace `Ok(None)` fallbacks untouched.
/// Callers on the plugin-host boundary must also enforce `Capability::Tables`,
/// `Capability::GraphRead`, `Capability::GraphWrite`, operation scope, `Capability::EventsEmit` /
/// `emit_allow`, and manifest table/sibling ACLs (as `PluginChildHandle::spawn` does). On
/// `store/ensure_table`, enforces base-store revocation and static/backend table authorization on
/// the base store before opening any sibling (and again on the opened sibling). On `store/commit`,
/// also enforces base-store principal revocation (and sibling authorization for
/// `agent:plugin.<plugin>` when `caller` differs), denies graph mutations targeting `policy:*`,
/// `store:*`, `system:maintenance`, `system:host_seal_key`, `human:*`, or `agent:*`, rejects
/// forged `PutNode::owner`, and runs
/// [`crate::SessionReadPolicy`] table checks on the base store before opening any sibling plus
/// table/node commit checks on the target backend bound to the resolved caller.
pub fn exec_store_bridge_rpc(
    primary: &Store,
    plugin: &str,
    resolver: Option<&dyn impromptu_core::state::TurnStoreResolver>,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    use impromptu_core::state::{
        parse_and_validate_bridge_request, scrub_bridge_read_result, BridgeOpenSiblingResult,
        BridgeStoreRequest, BridgeTryReadTableResult, CommitMeta, StoreAccessKind,
    };
    let parsed = parse_and_validate_bridge_request(plugin, method, params, |_, _, _| Ok(()))?;
    let to_val = |v: Result<Value, serde_json::Error>| {
        v.map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
    };
    match parsed {
        BridgeStoreRequest::Read(mut p) => {
            let base = resolve_bridge_base_backend(
                primary,
                resolver,
                p.store.as_deref(),
                StoreAccessKind::Read,
            )?;
            let policy = build_bridge_read_policy(
                primary,
                base.as_ref(),
                plugin,
                None,
                p.store.as_deref(),
                p.file.as_deref(),
                p.file.is_some(),
            )?;
            let (backend, _) =
                open_bridge_target(base, p.file.as_deref(), &policy, StoreAccessKind::Read)?;
            clamp_bridge_event_limits(&mut p.req);
            let mut out = policy.execute_read(backend.as_ref(), p.req)?;
            scrub_bridge_read_result(&mut out);
            to_val(serde_json::to_value(out))
        }
        BridgeStoreRequest::TryReadTable(p) => {
            let base = resolve_bridge_base_backend(
                primary,
                resolver,
                p.store.as_deref(),
                StoreAccessKind::Read,
            )?;
            let policy = build_bridge_read_policy(
                primary,
                base.as_ref(),
                plugin,
                None,
                p.store.as_deref(),
                p.file.as_deref(),
                p.file.is_some(),
            )?;
            let (backend, _) =
                open_bridge_target(base, p.file.as_deref(), &policy, StoreAccessKind::Read)?;
            let mut result = policy.execute_try_read_table(backend.as_ref(), &p.spec, p.req)?;
            if let Some(ref mut r) = result {
                scrub_bridge_read_result(r);
            }
            to_val(serde_json::to_value(BridgeTryReadTableResult { result }))
        }
        BridgeStoreRequest::Commit(p) => {
            let caller = resolve_bridge_caller(plugin, p.caller.as_deref())?;
            validate_bridge_commit_ops(plugin, &caller.principal, &p.ops)?;
            let base = resolve_bridge_base_backend(
                primary,
                resolver,
                p.store.as_deref(),
                StoreAccessKind::Write,
            )?;
            let plugin_ns =
                impromptu_core::state::canonical_caller_principal(&format!("agent:plugin.{plugin}"))
                    .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
            let policy = build_bridge_read_policy(
                primary,
                base.as_ref(),
                plugin,
                Some(&caller.principal),
                p.store.as_deref(),
                p.file.as_deref(),
                true,
            )?;
            policy
                .authorize_commit_tables_static(&p.preconditions, &p.ops)
                .map_err(commit_err_to_rpc)?;
            policy
                .authorize_commit_tables_for_backend(base.as_ref(), &p.preconditions, &p.ops)
                .map_err(commit_err_to_rpc)?;
            if let Some(file) = p.file.as_deref().filter(|_| plugin_ns != caller.principal) {
                let mut ns_policy = policy.clone();
                if let crate::SessionReadPolicy::Principal { ref mut bound, .. } = ns_policy {
                    *bound = plugin_ns;
                }
                authorize_bridge_sibling(base.as_ref(), &ns_policy, file)?;
            }
            let (backend, opened_sibling) =
                open_bridge_target(base, p.file.as_deref(), &policy, StoreAccessKind::Write)?;
            if opened_sibling {
                policy
                    .authorize_commit_tables_for_backend(backend.as_ref(), &p.preconditions, &p.ops)
                    .map_err(commit_err_to_rpc)?;
            }
            policy
                .authorize_commit_nodes(backend.as_ref(), &p.preconditions, &p.ops)
                .map_err(commit_err_to_rpc)?;
            let meta = CommitMeta {
                client_op_id: p.client_op_id,
                ..CommitMeta::default()
            };
            let res = backend
                .commit_with_meta(&caller.principal, &p.preconditions, &p.ops, &meta)
                .map_err(commit_err_to_rpc)?;
            to_val(serde_json::to_value(res))
        }
        BridgeStoreRequest::EnsureTable(p) => {
            let base = resolve_bridge_base_backend(
                primary,
                resolver,
                p.store.as_deref(),
                StoreAccessKind::Write,
            )?;
            let policy = build_bridge_read_policy(
                primary,
                base.as_ref(),
                plugin,
                None,
                p.store.as_deref(),
                p.file.as_deref(),
                true,
            )?;
            policy.authorize_ensure_table_static(&p.spec.name)?;
            policy.authorize_ensure_table_for_backend(base.as_ref(), &p.spec.name)?;
            let (backend, opened_sibling) =
                open_bridge_target(base, p.file.as_deref(), &policy, StoreAccessKind::Write)?;
            if opened_sibling {
                policy.authorize_ensure_table_for_backend(backend.as_ref(), &p.spec.name)?;
            }
            backend.ensure_table_spec(&p.spec).map_err(|e| {
                let code = if e.contains(crate::policy::PERMISSION_DENIED_PREFIX) {
                    RpcErrorCode::Forbidden
                } else {
                    RpcErrorCode::InternalError
                };
                RpcError::new(code, e)
            })?;
            Ok(json!({ "ok": true }))
        }
        BridgeStoreRequest::OpenSibling(p) => {
            let base = resolve_bridge_base_backend(
                primary,
                resolver,
                p.store.as_deref(),
                StoreAccessKind::Read,
            )?;
            let policy = build_bridge_read_policy(
                primary,
                base.as_ref(),
                plugin,
                None,
                p.store.as_deref(),
                Some(p.filename.as_str()),
                true,
            )?;
            let (_, opened) = open_bridge_target(
                base,
                Some(p.filename.as_str()),
                &policy,
                StoreAccessKind::Read,
            )?;
            to_val(serde_json::to_value(BridgeOpenSiblingResult { opened }))
        }
    }
}

/// Registers the five host reverse-RPC Store bridge handlers directly onto a bare
/// [`impromptu_core::rpc::RpcRegistry`] (dispatching via `tokio::task::spawn_blocking`) for
/// standalone plugin harnesses and tests that bypass `PluginChildHandle::spawn`.
pub fn register_store_bridge_rpcs(
    reg: &mut impromptu_core::rpc::RpcRegistry,
    store: Store,
    plugin: impl Into<String>,
) -> Result<(), String> {
    let plugin = plugin.into();
    for method in impromptu_core::state::BRIDGE_STORE_METHODS {
        let (store_c, plugin_c) = (store.clone(), plugin.clone());
        reg.register_rpc(method, move |params: Value| {
            let (store_c, plugin_c) = (store_c.clone(), plugin_c.clone());
            async move {
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&store_c, &plugin_c, None, method, params)
                })
                .await
                .map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        format!("Store bridge task failed: {e}"),
                    )
                })?
            }
        })?;
    }
    Ok(())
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

// ── StoreRuntimeBridge (pure-core RuntimeBridge for `scope = "store"` OOP callbacks) ──────────

/// Store-scoped [`impromptu_core::plugin::RuntimeBridge`] wiring `[[callbacks]]` onto
/// [`crate::hooks::StoreHooks`]'s [`impromptu_core::Context`] without depending on `impromptu_turn`.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct StoreRuntimeBridge;

impl impromptu_core::plugin::RuntimeBridge for StoreRuntimeBridge {
    fn validate_hello_methods(
        &self,
        plugin: &str,
        methods: &[impromptu_core::rpc::MethodSpec],
    ) -> Result<(), String> {
        use impromptu_core::plugin::{
            validate_core_hello_methods, EventHandleResult, METHOD_EVENT_HANDLE,
        };
        if let Err(strict_err) = validate_core_hello_methods(plugin, methods) {
            // `core::plugin::EventHandleResult` carries `next`, `patch`, and `decision` as
            // unconstrained `Option<Value>` (`true`) for domain plugins to refine, while
            // `check_schema_compatible` rejects narrowing `true` to a typed object schema.
            // Validate the raw `MethodSpec` first, then widen only those three opaque
            // domain-typed output properties (unused by `StoreRuntimeBridge`) when they are
            // valid object schemas (e.g. plugins built with `impromptu_turn`'s `PluginBuilder`).
            let expected_out = impromptu_core::rpc::schema_for::<EventHandleResult>();
            let Some(expected_props) = expected_out.get("properties").and_then(Value::as_object)
            else {
                return Err(strict_err);
            };
            let mut normalized = Vec::with_capacity(methods.len());
            let mut changed = false;
            for spec in methods {
                let mut entry = spec.clone();
                if entry.method == METHOD_EVENT_HANDLE {
                    entry.validate().map_err(|e| {
                        format!("plugin '{plugin}': invalid HelloReply MethodSpec: {e}")
                    })?;
                    if let Some(props) = entry
                        .output_schema
                        .as_mut()
                        .and_then(|s| s.get_mut("properties"))
                        .and_then(Value::as_object_mut)
                    {
                        for key in ["next", "patch", "decision"] {
                            if let (Some(actual), Some(exp)) =
                                (props.get_mut(key), expected_props.get(key))
                            {
                                if actual.is_object() && *exp == Value::Bool(true) {
                                    *actual = Value::Bool(true);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                normalized.push(entry);
            }
            if !changed {
                return Err(strict_err);
            }
            return validate_core_hello_methods(plugin, &normalized).map_err(|_| strict_err);
        }
        Ok(())
    }

    fn install_prepared_plugin(
        &self,
        ctx: &mut impromptu_core::Context,
        p: &mut impromptu_core::plugin::PreparedSpec,
    ) {
        for cb in p.callbacks.iter().chain(p.reloadable_callbacks.iter()) {
            register_store_callback(ctx, p, cb);
        }
    }
}

fn apply_store_callback_result(
    spec: &PluginSpec,
    res: impromptu_core::plugin::EventHandleResult,
) -> Result<impromptu_core::Output, String> {
    let mut out = impromptu_core::Output::default();
    if let Some(state_val) = res.state {
        out.state_patch.insert(spec.name.clone(), Some(state_val));
    }
    if !res.state_patch.is_empty() {
        validate_state_keys_for_spec(spec, res.state_patch.keys())?;
        out.state_patch.extend(res.state_patch);
    }
    for em in res.emit {
        out.emit.push(validate_emit_allowed(
            &spec.allowed,
            &spec.emit_allow,
            em,
        )?);
    }
    Ok(out)
}

fn build_store_event_params(
    view: impromptu_core::plugin::StateView,
    inp: &impromptu_core::Input,
) -> impromptu_core::plugin::EventParams {
    let state = match view {
        impromptu_core::plugin::StateView::None => None,
        _ => Some(json!({
            "turns": 0,
            "shutting_down": false,
            "plugin_state": {},
        })),
    };
    impromptu_core::plugin::EventParams {
        kind: inp.kind().to_string(),
        turn: 0,
        payload: inp.payload().clone(),
        state,
        state_meta: None,
    }
}

fn encode_store_oneshot_event(
    cb: &impromptu_core::plugin::CallbackDecl,
    inp: &impromptu_core::Input,
) -> Result<Vec<u8>, String> {
    let params = build_store_event_params(cb.effective_state_view(), inp);
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "method": impromptu_core::plugin::METHOD_EVENT_HANDLE,
        "params": params,
    }))
    .map_err(|e| format!("serialize oneshot store callback '{}': {e}", cb.pattern))
}

async fn invoke_store_oneshot_blocking(
    cb: &impromptu_core::plugin::CallbackDecl,
    spec: &PluginSpec,
    inp: &impromptu_core::Input,
) -> Result<impromptu_core::Output, String> {
    use impromptu_core::plugin::{
        EmitMsg, EventHandleResult, OnTimeout, DEFAULT_CALLBACK_TIMEOUT_MS,
    };
    let Some(cmd) = cb.command.as_deref() else {
        return Err(format!("plugin callback '{}' missing command", cb.pattern));
    };
    let ev_json = encode_store_oneshot_event(cb, inp)?;
    let timeout =
        std::time::Duration::from_millis(cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1));
    let cancel = inp.ctx().map(|c| &c.cancel);
    match run_oneshot_command(cmd, &spec.cwd, &spec.env, &ev_json, timeout, cancel).await? {
        Err("timed out") => match cb.on_timeout {
            OnTimeout::FailOpen => Ok(impromptu_core::Output::default()),
            OnTimeout::FailClosed => {
                Err(format!("plugin one-shot callback '{}:{}' timed out", spec.name, cb.pattern))
            }
        },
        Err(other) => {
            Err(format!("plugin one-shot callback '{}:{}' {other}", spec.name, cb.pattern))
        }
        Ok((code, stdout, stderr)) => {
            let trimmed = stdout.trim();
            if trimmed.is_empty() {
                return if code == 0 {
                    Ok(impromptu_core::Output::default())
                } else {
                    Err(format!(
                        "plugin one-shot callback '{}' exited {code}: {}",
                        spec.name,
                        stderr.trim()
                    ))
                };
            }
            let val: Value = serde_json::from_str(trimmed).map_err(|e| {
                format!("plugin one-shot callback '{}' invalid JSON stdout: {e}", spec.name)
            })?;
            if !val["ok"].as_bool().unwrap_or(code == 0) {
                return Err(val["error"].as_str().map(str::to_string).unwrap_or_else(|| {
                    format!("plugin one-shot '{}' denied (exit {code})", spec.name)
                }));
            }
            let state_patch = val
                .get("state_patch")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<std::collections::BTreeMap<String, Option<Value>>>(v.clone()))
                .transpose()
                .map_err(|e| format!("invalid state_patch from '{}': {e}", spec.name))?
                .unwrap_or_default();
            let state = val.get("state").filter(|v| !v.is_null()).cloned();
            let emit = val
                .get("emit")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value::<Vec<EmitMsg>>(v.clone()))
                .transpose()
                .map_err(|e| format!("invalid emit from '{}': {e}", spec.name))?
                .unwrap_or_default();
            apply_store_callback_result(
                spec,
                EventHandleResult {
                    state,
                    state_patch,
                    emit,
                    ..Default::default()
                },
            )
        }
    }
}

async fn spawn_store_oneshot_async_or_observe(
    cb: &impromptu_core::plugin::CallbackDecl,
    spec: &PluginSpec,
    inbox: &impromptu_core::plugin::EmitInbox,
    inp: &impromptu_core::Input,
) {
    use impromptu_core::plugin::{
        CallbackMode, EmitMsg, DEFAULT_CALLBACK_TIMEOUT_MS, METHOD_EVENT_EMIT,
    };
    let Some(cmd) = cb.command.clone() else { return };
    let sem = oneshot_sem();
    let permit = if cb.mode == CallbackMode::Observe {
        if cb.is_non_lossy() {
            let Ok(p) = sem.acquire_owned().await else { return };
            Some(p)
        } else {
            let Ok(p) = sem.try_acquire_owned() else { return };
            Some(p)
        }
    } else {
        None
    };
    let (cwd, env) = (spec.cwd.clone(), spec.env.clone());
    let (allowed, emit_allow) = (spec.allowed.clone(), spec.emit_allow.clone());
    let inbox = inbox.clone();
    let mode = cb.mode;
    let timeout =
        std::time::Duration::from_millis(cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1));
    let Ok(ev_json) = encode_store_oneshot_event(cb, inp) else { return };
    tokio::spawn(async move {
        let _permit = permit;
        let Ok(Ok((_code, stdout, _stderr))) =
            run_oneshot_command(&cmd, &cwd, &env, &ev_json, timeout, None).await
        else {
            return;
        };
        if mode != CallbackMode::Async {
            return;
        }
        for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Ok(req) = serde_json::from_str::<impromptu_core::rpc::Request>(line) {
                if req.method == METHOD_EVENT_EMIT {
                    if let Ok(em) = serde_json::from_value::<EmitMsg>(req.params) {
                        if let Ok(ev) = validate_emit_allowed(&allowed, &emit_allow, em) {
                            inbox.push(ev);
                        }
                    }
                }
            }
        }
    });
}

fn register_store_callback(
    ctx: &mut impromptu_core::Context,
    p: &impromptu_core::plugin::PreparedSpec,
    cb: &impromptu_core::plugin::CallbackDecl,
) {
    use impromptu_core::plugin::{
        CallbackMode, EventHandleResult, EventParams, OnTimeout, StateView,
        DEFAULT_CALLBACK_TIMEOUT_MS, METHOD_EVENT_HANDLE,
    };
    use impromptu_core::{lock_or_recover, Func, Output};

    let fname = format!("oop.{}", p.spec.name);
    let cb = cb.clone();
    let spec = p.spec.clone();
    let handle = p.handle.clone();
    let inbox = p.inbox.clone();
    let live_groups = p.live_groups.clone();
    let priority = cb.priority;
    let pattern = cb.pattern.clone();

    let func = Func::on(fname, [pattern], move |inp, state| {
        let (cb, spec, handle, inbox, live_groups) = (
            cb.clone(),
            spec.clone(),
            handle.clone(),
            inbox.clone(),
            live_groups.clone(),
        );
        async move {
            if !spec.groups.is_empty()
                && !spec.is_callback_enabled_with(&cb.pattern, &lock_or_recover(&live_groups))
            {
                return Ok(Output::default());
            }
            if cb.command.is_some() {
                return match cb.mode {
                    CallbackMode::Blocking => invoke_store_oneshot_blocking(&cb, &spec, &inp).await,
                    CallbackMode::Async | CallbackMode::Observe => {
                        spawn_store_oneshot_async_or_observe(&cb, &spec, &inbox, &inp).await;
                        Ok(Output::default())
                    }
                };
            }
            let Some(handle) = handle else {
                return Ok(Output::default());
            };
            let view = cb.effective_state_view();
            let params = build_store_event_params(view, &inp);
            let cancel = (!matches!(inp.kind(), "turn.done" | "app.shutdown"))
                .then(|| inp.ctx().map(|c| &c.cancel))
                .flatten();
            match cb.mode {
                CallbackMode::Observe => {
                    if cb.is_non_lossy() {
                        handle.send_observe(params, cancel).await;
                    } else {
                        handle.try_observe(params);
                    }
                    Ok(Output::default())
                }
                CallbackMode::Async => {
                    if cb.is_non_lossy() {
                        handle.send_async(params, cancel).await;
                    } else {
                        handle.try_send_async(params);
                    }
                    Ok(Output::default())
                }
                CallbackMode::Blocking => {
                    let timeout = std::time::Duration::from_millis(
                        cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1),
                    );
                    let allow_foreign = matches!(view, StateView::Full | StateView::Delta);
                    let _state_guard = handle.enter_state(state, allow_foreign);
                    match handle
                        .request::<EventParams, EventHandleResult>(
                            METHOD_EVENT_HANDLE,
                            &params,
                            timeout,
                            cancel,
                        )
                        .await
                    {
                        Ok(res) => apply_store_callback_result(&spec, res),
                        Err(e) if e.error_code() == Some(RpcErrorCode::Timeout) => {
                            match cb.on_timeout {
                                OnTimeout::FailOpen => Ok(Output::default()),
                                OnTimeout::FailClosed => {
                                    Err(format!("plugin '{}' event/handle: {e}", spec.name))
                                }
                            }
                        }
                        Err(e) if e.error_code() == Some(RpcErrorCode::InvalidParams) => {
                            Err(e.message)
                        }
                        Err(e) => Err(format!("plugin '{}' event/handle: {e}", spec.name)),
                    }
                }
            }
        }
    })
    .with_priority(priority);
    ctx.func(func);
}

// ── Crate-local plugin validation, oneshot runner, & manifest/exe I/O ─────────────────────────

const ONESHOT_OBS_SEMAPHORE: usize = 8;

fn oneshot_sem() -> std::sync::Arc<tokio::sync::Semaphore> {
    static ONESHOT_SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    ONESHOT_SEM
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(ONESHOT_OBS_SEMAPHORE)))
        .clone()
}

async fn run_oneshot_command(
    cmd_parts: &[String],
    cwd: &std::path::Path,
    env: &BTreeMap<String, String>,
    stdin_bytes: &[u8],
    timeout: std::time::Duration,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<Result<(i32, String, String), &'static str>, String> {
    use crate::daemon::local_io::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};

    let Some((prog, args)) = cmd_parts.split_first() else {
        return Err("oneshot plugin callback command is empty".into());
    };
    let mut c = std::process::Command::new(prog);
    c.args(args);
    if !cwd.as_os_str().is_empty() {
        c.current_dir(cwd);
    }
    scrub_std_child_env(&mut c);
    c.envs(env);
    c.env("IMP_DIE_WITH_PARENT", "1");
    match run_command_pgid(c, Some(stdin_bytes), timeout, cancel).await {
        Ok(CommandRunOutcome::Exited { code, stdout, stderr }) => Ok(Ok((
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ))),
        Ok(CommandRunOutcome::TimedOut) => Ok(Err("timed out")),
        Ok(CommandRunOutcome::Cancelled) => Err("cancelled".into()),
        Err(e) => Err(format!("spawn oneshot '{prog}': {e}")),
    }
}

fn validate_emit_allowed(
    allowed: &impromptu_core::plugin::CapabilitySet,
    emit_allow: &[String],
    msg: impromptu_core::plugin::EmitMsg,
) -> Result<impromptu_core::Event, String> {
    if !allowed.allows(Capability::EventsEmit) {
        return Err("capability 'events.emit' is not granted".into());
    }
    let ev = msg.into_event()?;
    if !emit_allow.is_empty()
        && !emit_allow.iter().any(|k| {
            k == "*"
                || k == &ev.kind
                || (k.ends_with(".*") && ev.kind.starts_with(&k[..k.len() - 1]))
        })
    {
        return Err(format!("emit event kind '{}' is not in emit_allow", ev.kind));
    }
    Ok(ev)
}

fn is_own_state_key(plugin_name: &str, key: &str) -> bool {
    key == plugin_name || key.strip_prefix(plugin_name).is_some_and(|rest| rest.starts_with('.'))
}

fn is_store_graph_query_key(key: &str) -> bool {
    key.starts_with("node:")
        || key == "nodes"
        || key.starts_with("nodes?")
        || key == "edges"
        || key.starts_with("edges?")
        || key == "events"
        || key.starts_with("events?")
}

fn validate_state_keys_for_spec<'a, T>(
    spec: &PluginSpec<T>,
    keys: impl IntoIterator<Item = &'a String>,
) -> Result<(), String> {
    let store_scope = spec.is_store_scope();
    for key in keys {
        let store_shared = store_scope
            && !is_store_graph_query_key(key)
            && !key.starts_with("state:")
            && key.strip_prefix("swarm.").is_some_and(|rest| !rest.is_empty());
        let group_declared =
            !is_store_graph_query_key(key) && spec.allows_group_state_key(key, true);
        if !is_own_state_key(&spec.name, key) && !store_shared && !group_declared {
            return Err(format!(
                "plugin '{}' attempted to patch foreign plugin_state key '{key}'",
                spec.name
            ));
        }
    }
    Ok(())
}

pub(crate) fn is_store_backend_plugin(name: &str) -> bool {
    let t = name.trim();
    t == "store" || t.ends_with("_store") || t.ends_with("-store")
}

/// Resolves a bare plugin executable name (no path separator) via
/// `PLUGIN_BIN_DIR_ENV` -> directory of `current_exe()` (and `deps` parent) -> workspace target
/// -> test runfiles.
pub(crate) fn resolve_bare_plugin_exe(prog: &str) -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};

    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) =
        std::env::var_os(impromptu_core::plugin::PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty())
    {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

fn check_confined_exe<T>(
    candidate: &std::path::Path,
    spec: &PluginSpec<T>,
    prog: &str,
) -> Result<std::path::PathBuf, String> {
    let folded = crate::daemon::local_io::fold_lex_path_in_root(candidate, &spec.root_dir)?;
    if !spec.root_dir.as_os_str().is_empty() && folded.exists() {
        if let (Ok(root_c), Ok(exe_c)) =
            (std::fs::canonicalize(&spec.root_dir), std::fs::canonicalize(&folded))
        {
            if !exe_c.starts_with(&root_c) {
                return Err(format!(
                    "plugin '{}': command '{}' escapes root '{}'",
                    spec.name,
                    prog,
                    spec.root_dir.display()
                ));
            }
        }
    }
    Ok(folded)
}

pub(crate) fn resolve_command_program<T>(
    prog: &str,
    spec: &PluginSpec<T>,
) -> Result<std::path::PathBuf, String> {
    use std::path::{Path, PathBuf};

    let raw = Path::new(prog);
    if raw.is_absolute() {
        return Ok(raw.to_path_buf());
    }
    if prog.contains('/') || prog.contains('\\') {
        let from_cwd = check_confined_exe(&spec.cwd.join(raw), spec, prog)?;
        if from_cwd.exists() {
            return Ok(from_cwd);
        }
        return check_confined_exe(&spec.root_dir.join(raw), spec, prog);
    }
    let local_cwd = spec.cwd.join(prog);
    if local_cwd.is_file() {
        return Ok(local_cwd);
    }
    let local = spec.root_dir.join(prog);
    if local.is_file() {
        return Ok(local);
    }
    Ok(resolve_bare_plugin_exe(prog).unwrap_or_else(|| PathBuf::from(prog)))
}

fn load_policies_from_config(
    cfg_path: Option<&std::path::Path>,
) -> Result<BTreeMap<String, impromptu_core::plugin::PluginPolicyConfig>, String> {
    use crate::daemon::local_io::{load_config_json, resolve_config_path, try_load_config_section};

    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok(BTreeMap::new());
    };
    let root_val = load_config_json(&cfg)?;
    if let Some(root_obj) = root_val.as_object() {
        impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
    }
    let section: impromptu_core::plugin::PluginsConfig = try_load_config_section(&cfg, "plugins")?;
    section.parse_policies()
}

pub(crate) fn policy_for_plugin(
    cfg_path: Option<&std::path::Path>,
    name: &str,
) -> Result<impromptu_core::plugin::PluginPolicyConfig, String> {
    Ok(load_policies_from_config(cfg_path)?.remove(name).unwrap_or_default())
}

fn parse_plugin_manifest_entry(
    entry_path: &std::path::Path,
    policies: &BTreeMap<String, impromptu_core::plugin::PluginPolicyConfig>,
) -> Result<PluginSpec, String> {
    use impromptu_core::plugin::{
        plugin_spec_from_manifest, validate_plugin_name, PluginManifest,
    };
    use std::path::Path;

    let (root_dir, manifest_path) = if entry_path.is_dir() {
        (entry_path.to_path_buf(), entry_path.join("plugin.toml"))
    } else {
        if entry_path.file_name().and_then(|s| s.to_str()) != Some("plugin.toml") {
            return Err(format!(
                "plugin path '{}' must be a directory or plugin.toml file",
                entry_path.display()
            ));
        }
        let dir = entry_path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        (dir, entry_path.to_path_buf())
    };
    if !manifest_path.is_file() {
        return Err(format!("missing plugin manifest: {}", manifest_path.display()));
    }
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let manifest: PluginManifest =
        impromptu_core::pkg::runtime::parse_toml_str(&raw).map_err(|e| {
            let detail = e.strip_prefix("invalid TOML: ").unwrap_or(&e);
            format!("invalid TOML in {}: {detail}", manifest_path.display())
        })?;
    let dir_name = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin");
    let name = validate_plugin_name(manifest.name.as_deref().unwrap_or(dir_name))?;
    let policy = policies.get(&name).cloned().unwrap_or_default();
    plugin_spec_from_manifest(&name, manifest, root_dir, &policy)
}

pub(crate) fn load_spec_from_path(
    path: &std::path::Path,
    cfg_path: Option<&std::path::Path>,
) -> Result<PluginSpec, String> {
    let policies = load_policies_from_config(cfg_path)?;
    parse_plugin_manifest_entry(path, &policies)
}

fn resolve_entry_path(
    raw: &str,
    cfg_dir: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let p = crate::daemon::local_io::resolve_path(raw)?;
    if p.is_relative() {
        if let Some(base) = cfg_dir {
            let joined = base.join(&p);
            if joined.exists() {
                return Some(joined);
            }
        }
    }
    Some(p)
}

pub(crate) fn load_plugins_from_config(
    cfg_path: Option<&std::path::Path>,
) -> Result<Vec<PluginSpec>, String> {
    use crate::daemon::local_io::{load_config_json, resolve_config_path, try_load_config_section};
    use impromptu_core::plugin::{
        is_spec_enabled_in_config, lookup_builtin_plugin,
        merge_scoped_plugin_config_stripping_enabled, plugin_spec_from_manifest_toml,
        resolve_spec_group_configs, HostContext, PluginsConfig,
    };
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let root_val = load_config_json(&cfg)?;
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys(obj, Some(&cfg))?;
    }
    let section: PluginsConfig = try_load_config_section(&cfg, "plugins")?;
    let policies = section.parse_policies()?;
    let cfg_dir = cfg.parent();
    let host = HostContext {
        config_path: Some(cfg.clone()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut push_spec = |mut spec: PluginSpec, seen: &mut BTreeSet<String>| -> Result<(), String> {
        if !spec.is_agent_oop_eligible() {
            return Ok(());
        }
        spec.host = host.clone();
        let scope = spec.effective_scope();
        let mut merged = if scope.eq_ignore_ascii_case("store") {
            Value::Null
        } else {
            root_obj.and_then(|root| root.get(&spec.name)).cloned().unwrap_or(Value::Null)
        };
        merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            root_obj,
            scope,
            &spec.name,
            None,
            None,
        );
        spec.config = merged;
        spec.group_configs =
            resolve_spec_group_configs(&spec, root_obj, None, None, &BTreeMap::new())?;
        spec.group_config_error = None;
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            return Ok(());
        }
        if !seen.insert(spec.name.clone()) {
            return Err(format!("duplicate plugin name '{}'", spec.name));
        }
        out.push(spec);
        Ok(())
    };
    for raw in &section.paths {
        let Some(p) = resolve_entry_path(raw, cfg_dir) else {
            continue;
        };
        let spec = parse_plugin_manifest_entry(&p, &policies)?;
        push_spec(spec, &mut seen_names)?;
    }
    for (name, policy) in &policies {
        if policy.enabled != Some(true) || seen_names.contains(name) {
            continue;
        }
        let Some(entry) = lookup_builtin_plugin(name) else {
            continue;
        };
        let Some(manifest_toml) = entry.manifest_toml else {
            continue;
        };
        let spec = plugin_spec_from_manifest_toml(name, manifest_toml, PathBuf::new(), policy)?;
        push_spec(spec, &mut seen_names)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn resolve_command_program_confines_relative_and_symlink_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugin");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let inside = bin_dir.join("run.sh");
        std::fs::write(&inside, "#!/bin/sh\n").unwrap();
        let outside = dir.path().join("escape.sh");
        std::fs::write(&outside, "#!/bin/sh\n").unwrap();

        let spec: PluginSpec = PluginSpec {
            name: "demo".into(),
            root_dir: root.clone(),
            cwd: root.clone(),
            ..Default::default()
        };
        assert_eq!(
            resolve_command_program("bin/run.sh", &spec).unwrap(),
            std::fs::canonicalize(&inside).unwrap()
        );
        assert!(resolve_command_program("../escape.sh", &spec).is_err());
        assert!(resolve_command_program("missing/../run.sh", &spec).is_err());
        #[cfg(unix)]
        {
            let link = bin_dir.join("link.sh");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(resolve_command_program("bin/link.sh", &spec).is_err());
        }
    }

    #[test]
    fn load_plugins_from_config_rejects_legacy_keys_and_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy.toml");
        std::fs::write(&legacy, "[plugins.oop.foo]\nenabled = true\n").unwrap();
        assert!(load_plugins_from_config(Some(&legacy))
            .unwrap_err()
            .contains("legacy [plugins.oop]"));

        for sub in ["p1", "p2"] {
            let pdir = dir.path().join(sub);
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(
                pdir.join("plugin.toml"),
                "name = \"dup_plug\"\nrpc_version = 1\ncmd = [\"dup-bin\"]\n",
            )
            .unwrap();
        }
        let dup_cfg = dir.path().join("dup.toml");
        std::fs::write(&dup_cfg, "[plugins]\npaths = [\"p1\", \"p2\"]\n").unwrap();
        assert!(load_plugins_from_config(Some(&dup_cfg))
            .unwrap_err()
            .contains("duplicate plugin name 'dup_plug'"));
    }

    #[test]
    fn state_key_and_emit_validators_enforce_scope() {
        use impromptu_core::plugin::{CapabilitySet, EmitMsg};

        let store_spec: PluginSpec = PluginSpec {
            name: "alpha".into(),
            scope: Some("store".into()),
            ..Default::default()
        };
        assert!(validate_state_keys_for_spec(
            &store_spec,
            &["alpha".to_string(), "alpha.k".to_string(), "swarm.flag".to_string()]
        )
        .is_ok());
        assert!(validate_state_keys_for_spec(&store_spec, &["beta.k".to_string()]).is_err());
        assert!(validate_state_keys_for_spec(&store_spec, &["swarm.".to_string()]).is_err());
        assert!(validate_state_keys_for_spec(&store_spec, &["node:x".to_string()]).is_err());

        let allowed = CapabilitySet::from_strings(["events.emit"]).unwrap();
        let msg = EmitMsg {
            kind: "alpha.ready".into(),
            payload: json!({}),
            ..Default::default()
        };
        assert!(validate_emit_allowed(&CapabilitySet::default(), &[], msg.clone()).is_err());
        assert!(validate_emit_allowed(&allowed, &["beta.*".into()], msg.clone()).is_err());
        assert!(validate_emit_allowed(&allowed, &["alpha.*".into()], msg).is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_oneshot_command_handles_io_env_timeout_pgid_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = BTreeMap::new();
        env.insert("STORE_TEST_MARKER".into(), "ok".into());
        let cmd = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "printf '%s|%s|' \"$STORE_TEST_MARKER\" \"$IMP_DIE_WITH_PARENT\"; cat".to_string(),
        ];
        let (code, stdout, _stderr) = run_oneshot_command(
            &cmd,
            dir.path(),
            &env,
            b"ping",
            Duration::from_secs(5),
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(code, 0);
        assert_eq!(stdout, "ok|1|ping");

        // Timeout returns Err("timed out") and reaps a background grandchild in the same PGID.
        let pid_file = dir.path().join("grandchild.pid");
        let timeout_cmd = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "sleep 30 & echo $! > \"$1\"; sleep 30".to_string(),
            "sh".to_string(),
            pid_file.display().to_string(),
        ];
        let res = run_oneshot_command(
            &timeout_cmd,
            dir.path(),
            &BTreeMap::new(),
            b"",
            Duration::from_millis(400),
            None,
        )
        .await
        .unwrap();
        assert_eq!(res, Err("timed out"));
        let assert_reaped = |pid: i32, label: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut alive = true;
            while std::time::Instant::now() < deadline {
                let exists = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
                let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .and_then(|s| s.rsplit_once(')').map(|(_, r)| r.trim_start().starts_with('Z')))
                    .unwrap_or(false);
                if !exists || zombie {
                    alive = false;
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            assert!(!alive, "grandchild pid={pid} survived oneshot PGID {label} kill");
        };
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                assert_reaped(pid, "timeout");
            }
        }

        // Cancellation deterministically waits for the grandchild to spawn, then reaps the PGID.
        let cancel_pid_file = dir.path().join("cancel_grandchild.pid");
        let cancel_pid_watch = cancel_pid_file.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            let dl = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < dl {
                if std::fs::read_to_string(&cancel_pid_watch)
                    .is_ok_and(|s| s.ends_with('\n'))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            cancel_clone.cancel();
        });
        let sleep_cmd = vec![
            "/bin/sh".into(),
            "-c".into(),
            "sleep 30 & echo $! > \"$1\"; sleep 30".into(),
            "sh".into(),
            cancel_pid_file.display().to_string(),
        ];
        let err = run_oneshot_command(
            &sleep_cmd,
            dir.path(),
            &BTreeMap::new(),
            b"",
            Duration::from_secs(5),
            Some(&cancel),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "cancelled");
        let cancel_pid: i32 = std::fs::read_to_string(&cancel_pid_file)
            .expect("grandchild pid file written before cancel")
            .trim()
            .parse()
            .expect("valid grandchild pid");
        assert_reaped(cancel_pid, "cancel");
    }

    fn bridge_test_table_spec(name: &str) -> TableSpec {
        TableSpec {
            name: name.into(),
            primary_key: "id".into(),
            versioned: true,
            columns: vec![
                ColSpec { name: "id".into(), ty: ColType::Text, nullable: false },
                ColSpec { name: "val".into(), ty: ColType::Text, nullable: false },
            ],
            indexes: Vec::new(),
        }
    }

    #[test]
    fn hooked_store_backend_and_core_seam_preserve_hooks_and_types() {
        use crate::orm::{CoreSchemaProvider, GraphSchemaRegistry};
        use crate::policy::{ProtectedWrites, ProtectedWritesRules};
        use crate::{
            in_memory_store, MemoryBackend, NodeKind, NodePutReq, NodeQuery, NodeSchema,
            StoreBackend, StoreHooks, StoreTarget,
        };
        use impromptu_core::state::{
            GraphSchemaProvider as CoreGraphSchemaProvider, GraphSchemaSink, StoreBackendExt,
            StoreTarget as CoreStoreTarget,
        };
        use std::any::TypeId;
        use std::sync::Arc;

        // Unified `ProtectedWritesRules` TypeId across core and store.
        assert_eq!(
            TypeId::of::<ProtectedWritesRules>(),
            TypeId::of::<impromptu_core::state::ProtectedWritesRules>()
        );
        let mut r1 = ProtectedWritesRules::default();
        r1.protected_node_tags.insert("pinned".into());
        r1.protected_tag_prefixes.push("sec:".into());
        let mut r2 = ProtectedWritesRules::default();
        r2.protected_tag_prefixes.push("sec:".into());
        r2.protected_tag_prefixes.push("audit:".into());
        r1.extend(r2);
        assert_eq!(r1.protected_tag_prefixes, vec!["sec:", "audit:"]);

        // `StoreTarget` roundtrip between pure core and store.
        let core_t = CoreStoreTarget::parse("sqlite:///tmp/demo.db").unwrap();
        let store_t = StoreTarget::from(core_t.clone());
        assert_eq!(CoreStoreTarget::from(store_t), core_t);
        assert_eq!(CoreStoreTarget::parse("memory://").unwrap(), CoreStoreTarget::Memory);
        assert_eq!(
            CoreStoreTarget::parse("postgres://host/db").unwrap(),
            CoreStoreTarget::Uri("postgres://host/db".into())
        );

        // `GraphSchemaSink` + `CoreSchemaProvider` register into `GraphSchemaRegistry`.
        struct DemoSchemas;
        impl CoreGraphSchemaProvider for DemoSchemas {
            fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
                sink.register_node(NodeSchema::new(NodeKind::new("demo_item")?))
            }
        }
        let mut reg = GraphSchemaRegistry::new();
        DemoSchemas.register_graph_schemas(&mut reg).unwrap();
        assert!(reg.has_node_kind("demo_item"));
        let schema_store = in_memory_store();
        schema_store.register_schema_provider(&CoreSchemaProvider(DemoSchemas)).unwrap();
        assert!(schema_store.has_registered_node_kind("demo_item"));

        // `HookedStoreBackend` enforces `ProtectedWrites` on both primary and opened siblings.
        let raw: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let pw = ProtectedWrites::default().with_rules(r1);
        let hooks = StoreHooks::with_default_policy("hooked-test", Arc::clone(&raw), pw.clone())
            .unwrap();
        let store = Store::from_backend_unhooked(raw).with_protected_writes(pw).with_hooks(hooks);
        let hooked = store.as_hooked_backend();
        assert!(!hooked.is_remote_rpc());

        let agent = Caller::new("worker");
        let human = Caller::raw("human:owner");
        let denied = hooked.commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some("n-prot".into()),
                tags: vec!["pinned".into()],
                owner: agent.principal.clone(),
                body: json!({}),
            }],
        );
        assert!(matches!(denied, Err(CommitError::PermissionDenied(_))), "got {denied:?}");

        let sib = hooked.open_sibling("telemetry.db").unwrap().expect("memory sibling");
        let sib_denied = sib.commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some("s-prot".into()),
                tags: vec!["pinned".into()],
                owner: agent.principal.clone(),
                body: json!({}),
            }],
        );
        assert!(matches!(sib_denied, Err(CommitError::PermissionDenied(_))), "got {sib_denied:?}");

        // `StoreBackendExt` CRUD, events, and table helpers.
        let put = hooked
            .node_put(
                &human,
                NodePutReq {
                    id: Some("n-ok".into()),
                    tags: vec!["note".into()],
                    body: json!({ "k": 1 }),
                    expected_version: None,
                },
            )
            .unwrap();
        assert_eq!(put.id, "n-ok");
        assert_eq!(hooked.node_get("n-ok").unwrap().unwrap().id, "n-ok");
        assert_eq!(
            hooked
                .node_query(NodeQuery { tags: vec!["note".into()], ..Default::default() })
                .unwrap()
                .len(),
            1
        );
        assert!(hooked.node_delete(&human, "n-ok", Some(put.version)).unwrap());
        let ev = hooked.emit_event(&agent, "quota.updated", "quota", Some(json!({"ok": 1}))).unwrap();
        assert!(hooked.head_seq().unwrap() >= ev.seq);

        assert_eq!(hooked.raw_table_get("missing_tbl", "k1").unwrap(), None);
        assert!(hooked.raw_table_query("missing_tbl", TableQuery::new()).unwrap().is_empty());
        let spec = bridge_test_table_spec("items");
        hooked.ensure_table_spec(&spec).unwrap();
        hooked
            .commit_as(
                &agent,
                &[],
                &[CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text("k1".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("k1".into())),
                        ("val".into(), SqlVal::Text("v1".into())),
                    ]),
                    actor: agent.principal.clone(),
                    silent: false,
                }],
            )
            .unwrap();
        assert!(hooked.raw_table_get("items", "k1").unwrap().is_some());
        assert_eq!(hooked.raw_table_query("items", TableQuery::new()).unwrap().len(), 1);
        assert!(hooked.raw_table_delete(&agent, "items", "k1", false).unwrap());
        assert!(!hooked.raw_table_delete(&agent, "items", "k1", false).unwrap());

        // `HookedStoreBackend::file_action` delegates through `Store::file_action` validation.
        assert!(hooked
            .file_action("../escape.txt", impromptu_core::state::StoreFileAction::Exists)
            .is_err());
        let oversized = hooked
            .file_action(
                "sub/ok.bin",
                impromptu_core::state::StoreFileAction::Write {
                    data: vec![0u8; crate::backend::MAX_STORE_FILE_ACTION_BYTES + 1],
                    overwrite: true,
                },
            )
            .unwrap_err();
        assert!(oversized.contains("bytes limit"), "got {oversized}");
    }

    #[test]
    fn exec_store_bridge_rpc_enforces_security_boundaries_and_roundtrips() {
        use crate::adapter::StoreAccessMode;
        use crate::{in_memory_store, StoreBackend, StoreRouter};
        use impromptu_core::state::{
            commit_error_to_rpc, rpc_error_to_commit, BridgeStoreBackend, CommitMeta,
            CommitPrivilege, CommitProvenance, StoreBackendExt, StoreRead, StoreReadResult,
            BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
            BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
            BRIDGE_METHOD_STORE_TRY_READ_TABLE,
        };
        use std::sync::Arc;

        let store = in_memory_store();
        let emit_op = |kind: &str, actor: &str| {
            json!({
                "EmitEvent": {
                    "kind": kind,
                    "actor": actor,
                    "target": "quota",
                    "payload": {}
                }
            })
        };

        // 1. Caller spoofing rejected (incl. foreign host agents); strictly `agent:<plugin>` or
        //    `agent:plugin.<plugin>` allowed; omitted caller defaults to `agent:plugin.<plugin>`.
        for bad_caller in ["", "human", "human:alice", "store", "agent:other", "agent:lead"] {
            let err = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({ "ops": [emit_op("quota.updated", bad_caller)], "caller": bad_caller }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "caller={bad_caller}: {err:?}");
        }
        for ok_caller in ["agent:gemini", "agent:plugin.gemini"] {
            let val = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({ "ops": [emit_op("quota.updated", ok_caller)], "caller": ok_caller }),
            )
            .unwrap();
            assert_eq!(val["events"][0]["actor"], json!(ok_caller));
        }
        for foreign_actor in ["human:owner", "store", "agent:lead"] {
            let spoof = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({ "ops": [emit_op("quota.updated", foreign_actor)] }),
            )
            .unwrap_err();
            assert!(
                matches!(rpc_error_to_commit(spoof), CommitError::PermissionDenied(_)),
                "omitted caller must not allow emitting as {foreign_actor}"
            );
        }
        let defaulted = exec_store_bridge_rpc(
            &store,
            "gemini",
            None,
            BRIDGE_METHOD_STORE_COMMIT,
            json!({ "ops": [emit_op("quota.updated", "agent:plugin.gemini")] }),
        )
        .unwrap();
        assert_eq!(defaulted["events"][0]["actor"], json!("agent:plugin.gemini"));

        // 2. Privileged `CommitMeta` fields rejected via `deny_unknown_fields` and client proxy.
        for (field, val) in [
            ("delegated_tags", json!(["role:owner"])),
            ("caller_privilege", json!("Owner")),
            ("provenance", json!("Directive")),
            ("initiating_principal", json!("human:owner")),
            ("request_hash", json!("deadbeef")),
            ("wake_token", json!("tok")),
            ("wake_verified", json!(true)),
        ] {
            let mut body = json!({ "ops": [emit_op("quota.updated", "agent:gemini")] });
            body.as_object_mut().unwrap().insert(field.into(), val);
            let err = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                body,
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "field={field}: {err:?}");
        }

        let st_c = store.clone();
        let proxy = BridgeStoreBackend::new(Arc::new(move |m, p| {
            exec_store_bridge_rpc(&st_c, "gemini", None, m, p)
        }));
        assert!(proxy.is_remote_rpc());
        for meta in [
            CommitMeta { delegated_tags: vec!["role:x".into()], ..Default::default() },
            CommitMeta { caller_privilege: Some(CommitPrivilege::Owner), ..Default::default() },
            CommitMeta { provenance: Some(CommitProvenance::Directive), ..Default::default() },
            CommitMeta { initiating_principal: Some("human:a".into()), ..Default::default() },
            CommitMeta { request_hash: Some("abc".into()), ..Default::default() },
            CommitMeta { wake_token: Some("t".into()), ..Default::default() },
            CommitMeta { wake_verified: true, ..Default::default() },
        ] {
            let err = proxy.commit_with_meta("agent:gemini", &[], &[], &meta).unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "got {err:?}");
        }
        // `Forbidden` from bridge maps to `CommitError::PermissionDenied` on proxy.
        let spoof_err = proxy.commit_as(&Caller::raw("human:alice"), &[], &[]).unwrap_err();
        assert!(matches!(spoof_err, CommitError::PermissionDenied(_)), "got {spoof_err:?}");

        // 3. Built-in tables, bad sibling filenames, unbounded edges, try_read mismatch, `state:*`.
        for bad_tbl in ["nodes", "sqlite_master"] {
            let err = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_READ,
                json!({ "req": StoreRead::TableGet { table: bad_tbl.into(), pk: SqlVal::Text("1".into()) } }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "table={bad_tbl}: {err:?}");
        }
        for bad_file in ["", "../escape.db", "sub/x.db", " telemetry.db"] {
            let err = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_OPEN_SIBLING,
                json!({ "filename": bad_file }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "file={bad_file}: {err:?}");
        }
        let unbounded = exec_store_bridge_rpc(
            &store,
            "gemini",
            None,
            BRIDGE_METHOD_STORE_READ,
            json!({ "req": StoreRead::Edges { src: None, dst: None, kind: None } }),
        )
        .unwrap_err();
        assert_eq!(unbounded.code, RpcErrorCode::InvalidParams.code());

        let spec = bridge_test_table_spec("models");
        let mismatch = exec_store_bridge_rpc(
            &store,
            "gemini",
            None,
            BRIDGE_METHOD_STORE_TRY_READ_TABLE,
            json!({
                "spec": spec,
                "req": StoreRead::TableGet { table: "other".into(), pk: SqlVal::Text("1".into()) }
            }),
        )
        .unwrap_err();
        assert_eq!(mismatch.code, RpcErrorCode::InvalidParams.code());

        // Seed a `state:*` node, regular nodes, and edges directly on the unhooked backend.
        use impromptu_core::state::Handle;
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("state:secret".into()),
                        tags: vec!["vis".into()],
                        owner: "agent:lead".into(),
                        body: json!({ "s": 1 }),
                    },
                    CommitOp::PutNode {
                        id: Some("pub:1".into()),
                        tags: vec!["vis".into()],
                        owner: "agent:lead".into(),
                        body: json!({ "p": 1 }),
                    },
                    CommitOp::PutNode {
                        id: Some("pub:2".into()),
                        tags: vec![],
                        owner: "agent:lead".into(),
                        body: json!({ "p": 2 }),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: "pub:1".into(),
                        dst: Handle::Node("state:secret".into()),
                        kind: Some("ref".into()),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: "state:secret".into(),
                        dst: Handle::Node("pub:1".into()),
                        kind: Some("ref".into()),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: "pub:1".into(),
                        dst: Handle::Node("pub:2".into()),
                        kind: Some("ref".into()),
                    },
                ],
            )
            .unwrap();
        for bad_read in [
            StoreRead::Node { id: "state:secret".into() },
            StoreRead::Edges { src: Some("state:secret".into()), dst: None, kind: None },
            StoreRead::Edges { src: None, dst: Some("state:secret".into()), kind: None },
            StoreRead::Edges { src: None, dst: Some("node:state:secret".into()), kind: None },
        ] {
            let err = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_READ,
                json!({ "req": bad_read }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "read={bad_read:?}: {err:?}");
        }
        for bad_op in [
            CommitOp::PutNode {
                id: Some("state:secret".into()),
                tags: vec![],
                owner: "agent:gemini".into(),
                body: json!({}),
            },
            CommitOp::PutEdge {
                actor: "agent:gemini".into(),
                src: "state:secret".into(),
                dst: Handle::Node("pub:1".into()),
                kind: None,
            },
            CommitOp::PutEdge {
                actor: "agent:gemini".into(),
                src: "pub:1".into(),
                dst: Handle::Node("state:secret".into()),
                kind: None,
            },
            CommitOp::DeleteEdge {
                actor: "agent:gemini".into(),
                src: "state:secret".into(),
                dst: Handle::Node("pub:1".into()),
                kind: None,
            },
            CommitOp::DeleteEdge {
                actor: "agent:gemini".into(),
                src: "pub:1".into(),
                dst: Handle::Node("state:secret".into()),
                kind: None,
            },
        ] {
            let err = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({ "ops": [bad_op] }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "op={bad_op:?}: {err:?}");
        }
        for bad_pre in [
            Precondition::NodeVersion { id: "state:secret".into(), expected: 1 },
            Precondition::EdgeExists {
                src: "state:secret".into(),
                dst: Handle::Node("pub:1".into()),
                kind: None,
                exists: true,
            },
            Precondition::EdgeExists {
                src: "pub:1".into(),
                dst: Handle::Node("state:secret".into()),
                kind: None,
                exists: true,
            },
        ] {
            let err = exec_store_bridge_rpc(
                &store,
                "gemini",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({ "preconditions": [bad_pre], "ops": [] }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "pre={bad_pre:?}: {err:?}");
        }

        let snap = proxy
            .read(StoreRead::Snapshot {
                reads: vec![
                    StoreRead::Nodes {
                        owner: None,
                        tags: vec!["vis".into()],
                        any_tags: vec![],
                        exclude_tags: vec![],
                        order_by: None,
                        limit: None,
                    },
                    StoreRead::NodeTagEntries {
                        id: None,
                        tag: Some("vis".into()),
                        before_ts: None,
                        before_id: None,
                        limit: None,
                    },
                    StoreRead::Edges { src: Some("pub:1".into()), dst: None, kind: None },
                    StoreRead::Edges { src: None, dst: Some("node:pub:1".into()), kind: None },
                    StoreRead::EventsSince { since_seq: 0, limit: None },
                ],
            })
            .unwrap();
        let StoreReadResult::Snapshot(snap) = snap else { panic!("expected snapshot") };
        let StoreReadResult::Nodes(nodes) = &snap.results[0] else { panic!("expected nodes") };
        assert_eq!(nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["pub:1"]);
        let StoreReadResult::NodeTagEntries(entries) = &snap.results[1] else {
            panic!("expected tag entries")
        };
        assert_eq!(entries.iter().map(|e| e.node_id.as_str()).collect::<Vec<_>>(), vec!["pub:1"]);
        let StoreReadResult::Edges(out_edges) = &snap.results[2] else { panic!("expected edges") };
        assert_eq!(
            out_edges.iter().map(|e| e.dst.as_str()).collect::<Vec<_>>(),
            vec!["node:pub:2"]
        );
        let StoreReadResult::Edges(in_edges) = &snap.results[3] else { panic!("expected edges") };
        assert!(in_edges.is_empty(), "expected state:* src edge scrubbed, got {in_edges:?}");
        let StoreReadResult::Events(events) = &snap.results[4] else { panic!("expected events") };
        assert!(events.iter().any(|ev| ev.target == "pub:1"));
        assert!(
            events.iter().all(|ev| !serde_json::to_string(ev).unwrap().contains("state:secret")),
            "expected all state:secret events scrubbed, got {events:?}"
        );

        // 4. `CommitError` variants roundtrip cleanly (incl. live `PreconditionFailed`).
        let cas_err = proxy
            .commit_as(
                &Caller::new("gemini"),
                &[Precondition::NodeVersion { id: "pub:1".into(), expected: 99 }],
                &[],
            )
            .unwrap_err();
        assert!(matches!(cas_err, CommitError::PreconditionFailed(_)), "got {cas_err:?}");
        for variant in [
            CommitError::Validation("v".into()),
            CommitError::PreconditionFailed("p".into()),
            CommitError::IdempotencyConflict("i".into()),
            CommitError::PermissionDenied("d".into()),
            CommitError::Vetoed { func: "f".into(), reason: "r".into() },
            CommitError::DepthExceeded { depth: 5, max: 4 },
            CommitError::Backend("b".into()),
        ] {
            assert_eq!(rpc_error_to_commit(commit_error_to_rpc(variant.clone())), variant);
        }

        // 5. `store` alias routing: fail-closed without resolver; respects `Ro` with `StoreRouter`.
        let empty_alias = exec_store_bridge_rpc(
            &store,
            "gemini",
            None,
            BRIDGE_METHOD_STORE_READ,
            json!({ "store": " ", "req": StoreRead::HeadSeq }),
        )
        .unwrap_err();
        assert_eq!(empty_alias.code, RpcErrorCode::InvalidParams.code());
        let no_res = exec_store_bridge_rpc(
            &store,
            "gemini",
            None,
            BRIDGE_METHOD_STORE_READ,
            json!({ "store": "ro_peer", "req": StoreRead::HeadSeq }),
        )
        .unwrap_err();
        assert_eq!(no_res.code, RpcErrorCode::Forbidden.code());

        let peer_store = in_memory_store();
        let router = StoreRouter::new(store.clone(), Caller::new("lead"))
            .with_store("ro_peer", peer_store.clone(), Caller::new("lead"))
            .unwrap()
            .with_mode("ro_peer", StoreAccessMode::Ro);
        assert!(exec_store_bridge_rpc(
            &store,
            "gemini",
            Some(&router),
            BRIDGE_METHOD_STORE_READ,
            json!({ "store": "ro_peer", "req": StoreRead::HeadSeq }),
        )
        .is_ok());
        let ro_write = exec_store_bridge_rpc(
            &store,
            "gemini",
            Some(&router),
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "store": "ro_peer", "spec": spec }),
        )
        .unwrap_err();
        assert_eq!(ro_write.code, RpcErrorCode::Forbidden.code());

        // 6. Single-namespace sibling fallback (`NoopBackend` returns `None`) + real sibling.
        let noop_store = Store::noop();
        let noop_proxy = BridgeStoreBackend::new(Arc::new(move |m, p| {
            exec_store_bridge_rpc(&noop_store, "gemini", None, m, p)
        }));
        assert!(noop_proxy.open_sibling("telemetry.db").unwrap().is_none());

        let sib_proxy = proxy.open_sibling("telemetry.db").unwrap().expect("memory sibling");
        sib_proxy.ensure_table_spec(&spec).unwrap();
        assert!(sib_proxy.open_sibling("telemetry.db").unwrap().is_some());
        assert!(store.raw_table_get("models", "x").unwrap().is_none());
    }

    #[test]
    fn exec_store_bridge_rpc_scopes_reads_with_principal_policy_and_alias_rbac() {
        use crate::adapter::StoreAccessMode;
        use crate::tools::StoreRouter;
        use crate::{in_memory_store, StoreBackend};
        use impromptu_core::state::{
            resolve_store_members_caller_auth, store_members_is_populated, BridgeStoreBackend,
            CommitMeta, CommitPrivilege, CommitProvenance, EventQuery, PolicyRbacDoc, PolicyRole,
            RbacNodeRule, StoreBackendExt, StoreRead, StoreReadResult, BRIDGE_METHOD_STORE_READ,
            BRIDGE_METHOD_STORE_TRY_READ_TABLE, POLICY_RBAC, STORE_MEMBERS_TABLE,
            STORE_META_NODE_ID,
        };
        use std::sync::Arc;

        let store = in_memory_store();
        let alice = Caller::human("alice").unwrap();
        let st_c = store.clone();
        let proxy = BridgeStoreBackend::new(Arc::new(move |m, p| {
            exec_store_bridge_rpc(&st_c, "computer", None, m, p)
        }));

        // 1. Seed visible, private/self, owner_only, foreign inbox:<ns>:<agent>, and state:* nodes.
        store
            .backend()
            .commit_with_meta(
                "human:alice",
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(STORE_META_NODE_ID.into()),
                        tags: vec!["meta".into()],
                        owner: "human:alice".into(),
                        body: json!({ "profile": "personal" }),
                    },
                    CommitOp::PutNode {
                        id: Some("human:alice".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("inbox_decision_1".into()),
                        tags: vec!["inbox".into(), "status:responded".into()],
                        owner: "agent:worker".into(),
                        body: json!({ "inbox_kind": "decision_request" }),
                    },
                    CommitOp::PutNode {
                        id: Some("priv:foreign".into()),
                        tags: vec!["note".into(), "visibility:private".into()],
                        owner: "human:alice".into(),
                        body: json!({ "secret": "no" }),
                    },
                    CommitOp::PutNode {
                        id: Some("self:foreign".into()),
                        tags: vec!["note".into(), "visibility:self".into()],
                        owner: "agent:worker".into(),
                        body: json!({ "secret": "no" }),
                    },
                    CommitOp::PutNode {
                        id: Some("priv:own".into()),
                        tags: vec!["note".into(), "visibility:private".into()],
                        owner: "agent:plugin.computer".into(),
                        body: json!({ "ok": true }),
                    },
                    CommitOp::PutNode {
                        id: Some("owner:only".into()),
                        tags: vec!["note".into(), "visibility:owner_only".into()],
                        owner: "human:alice".into(),
                        body: json!({ "secret": "no" }),
                    },
                    CommitOp::PutNode {
                        id: Some("inbox:swarm:other".into()),
                        tags: vec!["inbox".into()],
                        owner: "agent:other".into(),
                        body: json!({ "secret": "no" }),
                    },
                    CommitOp::PutNode {
                        id: Some("state:hidden".into()),
                        tags: vec!["state".into()],
                        owner: "agent:worker".into(),
                        body: json!({ "secret": "no" }),
                    },
                    CommitOp::EmitEvent {
                        kind: "decision.requested".into(),
                        actor: "agent:worker".into(),
                        target: "inbox_decision_1".into(),
                        payload: json!({ "node_id": "inbox_decision_1" }),
                    },
                    CommitOp::EmitEvent {
                        kind: "decision.resolved".into(),
                        actor: "human:alice".into(),
                        target: "inbox_decision_1".into(),
                        payload: json!({ "node_id": "inbox_decision_1", "answer": "approve" }),
                    },
                ],
                &CommitMeta::default(),
            )
            .unwrap();

        for visible in [STORE_META_NODE_ID, "human:alice", "inbox_decision_1", "priv:own"] {
            assert!(proxy.node_get(visible).unwrap().is_some(), "expected visible: {visible}");
        }
        for hidden in ["priv:foreign", "self:foreign", "owner:only", "inbox:swarm:other"] {
            let res = exec_store_bridge_rpc(
                &store,
                "computer",
                None,
                BRIDGE_METHOD_STORE_READ,
                json!({ "req": StoreRead::Node { id: hidden.into() } }),
            );
            match res {
                Err(e) => assert_eq!(e.code, RpcErrorCode::Forbidden.code(), "{hidden}: {e:?}"),
                Ok(v) => {
                    let r: StoreReadResult = serde_json::from_value(v).unwrap();
                    assert!(matches!(r, StoreReadResult::Node(None)), "{hidden}: {r:?}");
                }
            }
        }
        let all_ids: Vec<String> = proxy
            .node_query(impromptu_core::state::NodeQuery::default())
            .unwrap()
            .into_iter()
            .map(|n| n.id)
            .collect();
        for hidden in [
            "priv:foreign",
            "self:foreign",
            "owner:only",
            "inbox:swarm:other",
            "state:hidden",
        ] {
            assert!(!all_ids.iter().any(|id| id == hidden), "leaked {hidden} in {all_ids:?}");
        }
        assert!(proxy.node_get("state:hidden").is_err());

        // 2. EventsSince, EventsQuery, and Snapshot filter hidden events and scrub state:*.
        let check_events = |events: &[crate::StoreEvent]| {
            let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
            assert!(kinds.contains(&"decision.requested"), "kinds={kinds:?}");
            assert!(kinds.contains(&"decision.resolved"), "kinds={kinds:?}");
            for ev in events {
                let raw = serde_json::to_string(ev).unwrap();
                for forbidden in [
                    "priv:foreign",
                    "self:foreign",
                    "owner:only",
                    "inbox:swarm:other",
                    "state:hidden",
                ] {
                    assert!(!raw.contains(forbidden), "leaked {forbidden} in event {raw}");
                }
            }
        };
        check_events(&proxy.events_since(0, Some(500)).unwrap());
        check_events(&proxy.events_query(EventQuery::default()).unwrap());
        let StoreReadResult::Snapshot(snap) = proxy
            .read(StoreRead::Snapshot {
                reads: vec![
                    StoreRead::EventsSince { since_seq: 0, limit: None },
                    StoreRead::EventsQuery {
                        query: EventQuery { limit: Some(99_999), ..Default::default() },
                    },
                ],
            })
            .unwrap()
        else {
            panic!("expected snapshot");
        };
        for item in &snap.results {
            let StoreReadResult::Events(evs) = item else { panic!("expected events") };
            check_events(evs);
        }

        // Event scan limits clamp both top-level and inside Snapshot; live >500 caps at 500.
        let mut clamped = StoreRead::Snapshot {
            reads: vec![
                StoreRead::EventsSince { since_seq: 0, limit: None },
                StoreRead::EventsSince { since_seq: 0, limit: Some(0) },
                StoreRead::EventsSince { since_seq: 0, limit: Some(99_999) },
                StoreRead::EventsQuery {
                    query: EventQuery { limit: Some(99_999), ..Default::default() },
                },
            ],
        };
        clamp_bridge_event_limits(&mut clamped);
        let StoreRead::Snapshot { reads } = clamped else { unreachable!() };
        assert!(matches!(reads[0], StoreRead::EventsSince { limit: Some(500), .. }));
        assert!(matches!(reads[1], StoreRead::EventsSince { limit: Some(1), .. }));
        assert!(matches!(reads[2], StoreRead::EventsSince { limit: Some(5000), .. }));
        assert!(matches!(
            reads[3],
            StoreRead::EventsQuery { query: EventQuery { limit: Some(5000), .. } }
        ));
        let mut bulk_ops = vec![CommitOp::PutNode {
            id: Some("pub:0".into()),
            tags: vec!["note".into()],
            owner: "agent:worker".into(),
            body: json!({}),
        }];
        bulk_ops.extend((0..510).map(|i| CommitOp::EmitEvent {
            kind: "note.ping".into(),
            actor: "agent:worker".into(),
            target: "pub:0".into(),
            payload: json!({ "i": i }),
        }));
        let bulk_store = in_memory_store();
        bulk_store
            .backend()
            .commit_with_meta("agent:worker", &[], &bulk_ops, &CommitMeta::default())
            .unwrap();
        let bulk_proxy = BridgeStoreBackend::new(Arc::new(move |m, p| {
            exec_store_bridge_rpc(&bulk_store, "computer", None, m, p)
        }));
        assert_eq!(bulk_proxy.events_since(0, None).unwrap().len(), 500);
        let StoreReadResult::Snapshot(bulk_snap) = bulk_proxy
            .read(StoreRead::Snapshot {
                reads: vec![StoreRead::EventsSince { since_seq: 0, limit: None }],
            })
            .unwrap()
        else {
            panic!("expected snapshot");
        };
        let StoreReadResult::Events(bulk_evs) = &bulk_snap.results[0] else {
            panic!("expected events");
        };
        assert_eq!(bulk_evs.len(), 500);

        // 3. RESTRICTED_AGENT_TABLES rejected on both store/read and store/try_read_table.
        for tbl in ["devices", "access_tokens", "sessions"] {
            let rspec = TableSpec {
                name: tbl.into(),
                primary_key: "id".into(),
                columns: vec![ColSpec::new("id", ColType::Text)],
                indexes: vec![],
                versioned: false,
            };
            let req = StoreRead::TableGet { table: tbl.into(), pk: SqlVal::Text("1".into()) };
            let r_err = exec_store_bridge_rpc(
                &store,
                "computer",
                None,
                BRIDGE_METHOD_STORE_READ,
                json!({ "req": req }),
            )
            .unwrap_err();
            assert_eq!(r_err.code, RpcErrorCode::Forbidden.code(), "read {tbl}: {r_err:?}");
            let tr_err = exec_store_bridge_rpc(
                &store,
                "computer",
                None,
                BRIDGE_METHOD_STORE_TRY_READ_TABLE,
                json!({ "spec": rspec, "req": req }),
            )
            .unwrap_err();
            assert_eq!(tr_err.code, RpcErrorCode::Forbidden.code(), "try_read {tbl}: {tr_err:?}");
        }

        // 4. Unregistered table preserves `is_unregistered_table_err` -> Ok(vec![]).
        assert!(proxy.raw_table_query("tool_grants", TableQuery::new()).unwrap().is_empty());

        // 5. Multi-user populated `store_members` is readable by active `agent:plugin.computer`
        //    and denied once `agent:plugin.computer` is revoked (including sibling reads).
        store
            .ensure_table_spec(&TableSpec {
                name: STORE_MEMBERS_TABLE.into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
                indexes: vec![],
                versioned: true,
            })
            .unwrap();
        store
            .backend()
            .commit_with_meta(
                "human:alice",
                &[],
                &[CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: "human:alice".into(),
                    silent: false,
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        assert!(store_members_is_populated(&proxy).unwrap());
        let auth = resolve_store_members_caller_auth(&proxy, "human:alice").unwrap().unwrap();
        assert_eq!(auth.privilege, CommitPrivilege::Owner);
        assert_eq!(auth.provenance, Some(CommitProvenance::Directive));
        // Positive control before revocation so the sibling check below proves revocation.
        assert!(exec_store_bridge_rpc(
            &store,
            "computer",
            None,
            BRIDGE_METHOD_STORE_READ,
            json!({ "file": "telemetry.db", "req": StoreRead::HeadSeq }),
        )
        .is_ok());

        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("agent:plugin.computer".into()),
                    tags: vec!["actor".into(), "disabled".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        assert!(store_members_is_populated(&proxy).is_err());
        let sib_revoked = exec_store_bridge_rpc(
            &store,
            "computer",
            None,
            BRIDGE_METHOD_STORE_READ,
            json!({ "file": "telemetry.db", "req": StoreRead::HeadSeq }),
        )
        .unwrap_err();
        assert_eq!(sib_revoked.code, RpcErrorCode::Forbidden.code());
        assert!(sib_revoked.message.contains("disabled/revoked"), "{sib_revoked:?}");

        // 6. Alias-store declarative `ReadAuthorizer` parity (primary has no `policy:rbac`).
        let clean_primary = in_memory_store();
        let peer_store = in_memory_store();
        let secret_spec = TableSpec {
            name: "secret_tbl".into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: vec![],
            versioned: false,
        };
        let open_spec = TableSpec { name: "open_tbl".into(), ..secret_spec.clone() };
        peer_store.ensure_table_spec(&secret_spec).unwrap();
        peer_store.ensure_table_spec(&open_spec).unwrap();
        let peer_sib = peer_store.open_sibling("telemetry.db").unwrap().unwrap();
        peer_sib.ensure_table_spec(&secret_spec).unwrap();
        peer_sib.ensure_table_spec(&open_spec).unwrap();
        let mut rbac = PolicyRbacDoc { enabled: true, ..Default::default() };
        rbac.restricted_read_tables.insert("secret_tbl".into());
        rbac.node_id_prefix_rules.insert(
            "classified:".into(),
            RbacNodeRule { min_read_role: Some(PolicyRole::Owner), ..Default::default() },
        );
        peer_store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(POLICY_RBAC.into()),
                        tags: vec!["policy".into()],
                        owner: "human:alice".into(),
                        body: serde_json::to_value(&rbac).unwrap(),
                    },
                    CommitOp::PutNode {
                        id: Some("classified:1".into()),
                        tags: vec!["note".into()],
                        owner: "human:alice".into(),
                        body: json!({ "top": "secret" }),
                    },
                    CommitOp::PutNode {
                        id: Some("open:1".into()),
                        tags: vec!["note".into()],
                        owner: "human:alice".into(),
                        body: json!({ "ok": true }),
                    },
                ],
            )
            .unwrap();
        let router = StoreRouter::new(clean_primary.clone(), Caller::new("lead"))
            .with_store("rbac_peer", peer_store, Caller::new("lead"))
            .unwrap()
            .with_mode("rbac_peer", StoreAccessMode::Ro);
        let read_alias = |file: Option<&str>, req: StoreRead| {
            exec_store_bridge_rpc(
                &clean_primary,
                "computer",
                Some(&router),
                BRIDGE_METHOD_STORE_READ,
                json!({ "store": "rbac_peer", "file": file, "req": req }),
            )
        };
        let open_res: StoreReadResult =
            serde_json::from_value(read_alias(None, StoreRead::Node { id: "open:1".into() }).unwrap())
                .unwrap();
        assert!(matches!(open_res, StoreReadResult::Node(Some(_))));
        let classified = read_alias(None, StoreRead::Node { id: "classified:1".into() });
        match classified {
            Err(e) => assert_eq!(e.code, RpcErrorCode::Forbidden.code(), "{e:?}"),
            Ok(v) => {
                let r: StoreReadResult = serde_json::from_value(v).unwrap();
                assert!(matches!(r, StoreReadResult::Node(None)), "expected hidden, got {r:?}");
            }
        }
        let open_tbl_req =
            StoreRead::TableGet { table: "open_tbl".into(), pk: SqlVal::Text("1".into()) };
        assert!(read_alias(Some("telemetry.db"), open_tbl_req).is_ok());
        let tbl_req =
            StoreRead::TableGet { table: "secret_tbl".into(), pk: SqlVal::Text("1".into()) };
        for file in [None, Some("telemetry.db")] {
            let err = read_alias(file, tbl_req.clone()).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "file={file:?}: {err:?}");
            assert!(err.message.contains("secret_tbl"), "file={file:?}: {err:?}");
            assert!(!err.message.contains("cannot open sibling"), "file={file:?}: {err:?}");
        }
        // Primary's own `secret_tbl` remains unaffected (no cross-store policy cache poisoning).
        clean_primary.ensure_table_spec(&secret_spec).unwrap();
        assert!(exec_store_bridge_rpc(
            &clean_primary,
            "computer",
            Some(&router),
            BRIDGE_METHOD_STORE_READ,
            json!({ "req": tbl_req }),
        )
        .is_ok());
    }

    #[test]
    fn exec_store_bridge_rpc_hardens_commits_against_control_plane_owner_rbac_and_revocation() {
        use crate::adapter::StoreAccessMode;
        use crate::in_memory_store;
        use crate::tools::StoreRouter;
        use impromptu_core::state::{
            rpc_error_to_commit, CommitMeta, Handle, PolicyRbacDoc, PolicyRole, RbacNodeRule,
            BRIDGE_METHOD_STORE_COMMIT, OMITTED_ACTOR, POLICY_RBAC, STORE_META_NODE_ID,
        };

        let store = in_memory_store();
        let alice = Caller::human("alice").unwrap();
        let is_denied = |err: RpcError| {
            err.code == RpcErrorCode::Forbidden.code()
                || matches!(rpc_error_to_commit(err), CommitError::PermissionDenied(_))
        };

        // 1. Allowed PutNode owners: OMITTED_ACTOR and matching caller.principal ("" passes the
        //    bridge anti-spoofing guard and is rejected by Store validation as InvalidParams).
        for (idx, owner, caller) in [
            (1, OMITTED_ACTOR, None),
            (2, OMITTED_ACTOR, Some("agent:plugin.cron")),
            (3, "agent:plugin.cron", Some("agent:plugin.cron")),
            (4, "agent:cron", Some("agent:cron")),
        ] {
            let mut body = json!({
                "ops": [CommitOp::PutNode {
                    id: Some(format!("cron_trigger:default:ok-{idx}")),
                    tags: vec!["cron_trigger".into()],
                    owner: owner.into(),
                    body: json!({ "ok": true }),
                }]
            });
            if let Some(c) = caller {
                body["caller"] = json!(c);
            }
            let res = exec_store_bridge_rpc(&store, "cron", None, BRIDGE_METHOD_STORE_COMMIT, body);
            assert!(res.is_ok(), "idx={idx} owner={owner:?}: {res:?}");
        }
        let empty_owner_err = exec_store_bridge_rpc(
            &store,
            "cron",
            None,
            BRIDGE_METHOD_STORE_COMMIT,
            json!({
                "ops": [CommitOp::PutNode {
                    id: Some("cron_trigger:default:empty-owner".into()),
                    tags: vec!["cron_trigger".into()],
                    owner: String::new(),
                    body: json!({}),
                }]
            }),
        )
        .unwrap_err();
        assert_eq!(empty_owner_err.code, RpcErrorCode::InvalidParams.code(), "{empty_owner_err:?}");
        // Forged PutNode owner (even cross-alias agent:cron vs agent:plugin.cron) is Forbidden.
        for forged in ["human:alice", "store", "agent:lead", "agent:cron", " agent:plugin.cron "] {
            let err = exec_store_bridge_rpc(
                &store,
                "cron",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::PutNode {
                        id: Some("cron_trigger:default:forged".into()),
                        tags: vec!["cron_trigger".into()],
                        owner: forged.into(),
                        body: json!({}),
                    }]
                }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "forged={forged}: {err:?}");
        }

        // 2. Control-plane graph mutations (`policy:*`, `store:meta`, `human:*`, `agent:*`) are
        //    Forbidden even on a single-user store without `policy:protected_writes`.
        for target in [
            POLICY_RBAC,
            "policy:custom",
            "node:policy:rbac",
            STORE_META_NODE_ID,
            "node:store:meta",
            "STORE:META",
            "human:alice",
            "human:alice:sub",
            "agent:lead",
            "agent:plugin.cron",
            "node:agent:plugin.cron",
        ] {
            for op in [
                CommitOp::PutNode {
                    id: Some(target.into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                },
                CommitOp::PatchNode {
                    id: target.into(),
                    patch: json!({ "x": 1 }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::DeleteNode { id: target.into(), actor: OMITTED_ACTOR.into() },
                CommitOp::AddTags {
                    id: target.into(),
                    tags: vec!["disabled".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::RemoveTags {
                    id: target.into(),
                    tags: vec!["disabled".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::PutEdge {
                    src: target.into(),
                    dst: Handle::Node("cron_trigger:default:ok-1".into()),
                    kind: None,
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::DeleteEdge {
                    src: "cron_trigger:default:ok-1".into(),
                    dst: Handle::Node(target.into()),
                    kind: None,
                    actor: OMITTED_ACTOR.into(),
                },
            ] {
                let err = exec_store_bridge_rpc(
                    &store,
                    "cron",
                    None,
                    BRIDGE_METHOD_STORE_COMMIT,
                    json!({ "ops": [op] }),
                )
                .unwrap_err();
                assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "target={target}: {err:?}");
            }
        }
        for dst in [Handle::Human("alice".into()), Handle::Agent("lead".into())] {
            let err = exec_store_bridge_rpc(
                &store,
                "cron",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::PutEdge {
                        src: "cron_trigger:default:ok-1".into(),
                        dst,
                        kind: None,
                        actor: OMITTED_ACTOR.into(),
                    }]
                }),
            )
            .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code());
        }

        // 3. `SessionReadPolicy` commit checks: private node, foreign inbox, restricted table,
        //    and caller-bound policy (`agent:cron` can mutate its own private node, not
        //    `agent:plugin.cron`'s).
        store
            .backend()
            .commit_with_meta(
                "human:alice",
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("priv:alice".into()),
                        tags: vec!["note".into(), "visibility:private".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("inbox:main:agent:lead".into()),
                        tags: vec!["inbox".into()],
                        owner: "agent:lead".into(),
                        body: json!({}),
                    },
                ],
                &CommitMeta::default(),
            )
            .unwrap();
        store
            .backend()
            .commit_with_meta(
                "agent:cron",
                &[],
                &[CommitOp::PutNode {
                    id: Some("priv:cron-self".into()),
                    tags: vec!["note".into(), "visibility:private".into()],
                    owner: "agent:cron".into(),
                    body: json!({}),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        for bad_id in ["priv:alice", "inbox:main:agent:lead", "priv:cron-self"] {
            let err = exec_store_bridge_rpc(
                &store,
                "cron",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::PatchNode {
                        id: bad_id.into(),
                        patch: json!({ "p": 1 }),
                        actor: OMITTED_ACTOR.into(),
                    }]
                }),
            )
            .unwrap_err();
            assert!(is_denied(err), "bad_id={bad_id} must be denied");
        }
        assert!(exec_store_bridge_rpc(
            &store,
            "cron",
            None,
            BRIDGE_METHOD_STORE_COMMIT,
            json!({
                "caller": "agent:cron",
                "ops": [CommitOp::PatchNode {
                    id: "priv:cron-self".into(),
                    patch: json!({ "p": 1 }),
                    actor: OMITTED_ACTOR.into(),
                }]
            }),
        )
        .is_ok());
        for tbl in ["devices", "access_tokens", "sessions"] {
            let err = exec_store_bridge_rpc(
                &store,
                "cron",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [CommitOp::TableDelete {
                        table: tbl.into(),
                        pk: SqlVal::Text("1".into()),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }]
                }),
            )
            .unwrap_err();
            assert!(is_denied(err), "restricted table {tbl} must be denied");
        }

        // 4. Alias + sibling declarative RBAC parity on `store/commit`.
        let peer = in_memory_store();
        let secret_spec = TableSpec {
            name: "secret_tbl".into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: vec![],
            versioned: false,
        };
        let open_spec = TableSpec { name: "open_tbl".into(), ..secret_spec.clone() };
        peer.ensure_table_spec(&secret_spec).unwrap();
        peer.ensure_table_spec(&open_spec).unwrap();
        let peer_sib = peer.open_sibling("telemetry.db").unwrap().unwrap();
        peer_sib.ensure_table_spec(&secret_spec).unwrap();
        peer_sib.ensure_table_spec(&open_spec).unwrap();
        let mut rbac = PolicyRbacDoc { enabled: true, ..Default::default() };
        rbac.restricted_read_tables.insert("secret_tbl".into());
        rbac.node_id_prefix_rules.insert(
            "classified:".into(),
            RbacNodeRule { min_read_role: Some(PolicyRole::Owner), ..Default::default() },
        );
        peer.commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: "human:alice".into(),
                    body: serde_json::to_value(&rbac).unwrap(),
                },
                CommitOp::PutNode {
                    id: Some("classified:1".into()),
                    tags: vec!["note".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
        let router = StoreRouter::new(store.clone(), Caller::new("lead"))
            .with_store("rbac_peer", peer, Caller::new("lead"))
            .unwrap()
            .with_mode("rbac_peer", StoreAccessMode::Rw);
        let cls_err = exec_store_bridge_rpc(
            &store,
            "cron",
            Some(&router),
            BRIDGE_METHOD_STORE_COMMIT,
            json!({
                "store": "rbac_peer",
                "ops": [CommitOp::PatchNode {
                    id: "classified:1".into(),
                    patch: json!({ "x": 1 }),
                    actor: OMITTED_ACTOR.into(),
                }]
            }),
        )
        .unwrap_err();
        assert!(is_denied(cls_err));
        assert!(exec_store_bridge_rpc(
            &store,
            "cron",
            Some(&router),
            BRIDGE_METHOD_STORE_COMMIT,
            json!({
                "store": "rbac_peer",
                "file": "telemetry.db",
                "ops": [CommitOp::TableDelete {
                    table: "open_tbl".into(),
                    pk: SqlVal::Text("1".into()),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }]
            }),
        )
        .is_ok());
        for file in [None, Some("telemetry.db")] {
            let err = exec_store_bridge_rpc(
                &store,
                "cron",
                Some(&router),
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "store": "rbac_peer",
                    "file": file,
                    "ops": [CommitOp::TableDelete {
                        table: "secret_tbl".into(),
                        pk: SqlVal::Text("1".into()),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }]
                }),
            )
            .unwrap_err();
            assert!(err.message.contains("secret_tbl"), "file={file:?}: {err:?}");
            assert!(!err.message.contains("cannot open sibling"), "file={file:?}: {err:?}");
            assert!(is_denied(err), "file={file:?}");
        }

        // 5. Base-store revocation blocks commits on primary and sibling even without
        //    `policy:rbac`, and cannot be bypassed by switching `caller` to `agent:cron`.
        for (idx, caller) in [(1, "agent:plugin.cron"), (2, "agent:cron")] {
            let ok = exec_store_bridge_rpc(
                &store,
                "cron",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "caller": caller,
                    "file": "telemetry.db",
                    "ops": [CommitOp::PutNode {
                        id: Some(format!("cron_trigger:default:before-revoke-{idx}")),
                        tags: vec!["cron_trigger".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({}),
                    }]
                }),
            );
            assert!(ok.is_ok(), "caller={caller}: {ok:?}");
        }
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("agent:plugin.cron".into()),
                    tags: vec!["actor".into(), "disabled".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        for (caller, file) in [
            (None, None),
            (Some("agent:cron"), None),
            (Some("agent:plugin.cron"), Some("telemetry.db")),
            (Some("agent:cron"), Some("telemetry.db")),
        ] {
            let mut body = json!({
                "file": file,
                "ops": [CommitOp::PutNode {
                    id: Some("cron_trigger:default:after-revoke".into()),
                    tags: vec!["cron_trigger".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }]
            });
            if let Some(c) = caller {
                body["caller"] = json!(c);
            }
            let err = exec_store_bridge_rpc(&store, "cron", None, BRIDGE_METHOD_STORE_COMMIT, body)
                .unwrap_err();
            assert_eq!(
                err.code,
                RpcErrorCode::Forbidden.code(),
                "caller={caller:?} file={file:?}: {err:?}"
            );
            assert!(
                err.message.contains("disabled/revoked"),
                "caller={caller:?} file={file:?}: {err:?}"
            );
        }
    }

    fn simple_bridge_spec(name: &str) -> TableSpec {
        TableSpec {
            name: name.into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: vec![],
            versioned: false,
        }
    }

    fn store_members_bridge_spec() -> TableSpec {
        TableSpec {
            name: impromptu_core::state::STORE_MEMBERS_TABLE.into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: vec![],
            versioned: true,
        }
    }

    fn seed_active_owner_member(store: &Store, principal: &str) {
        use impromptu_core::state::{CommitMeta, STORE_MEMBERS_TABLE};
        store.ensure_table_spec(&store_members_bridge_spec()).unwrap();
        store
            .backend()
            .commit_with_meta(
                principal,
                &[],
                &[CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: principal.into(),
                    silent: false,
                }],
                &CommitMeta::default(),
            )
            .unwrap();
    }

    fn seed_restricted_read_tables(store: &Store, tables: &[&str]) {
        use impromptu_core::state::{PolicyRbacDoc, POLICY_RBAC};
        let mut rbac = PolicyRbacDoc { enabled: true, ..Default::default() };
        for t in tables {
            rbac.restricted_read_tables.insert((*t).into());
        }
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: crate::backend::STORE_PRINCIPAL.into(),
                    body: serde_json::to_value(&rbac).unwrap(),
                }],
            )
            .unwrap();
    }

    fn revoke_bridge_principal(store: &Store, principal: &str) {
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(principal.into()),
                    tags: vec!["actor".into(), "disabled".into()],
                    owner: crate::backend::STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
    }

    #[derive(Default)]
    struct SpyStats {
        open_sibling_calls: std::sync::atomic::AtomicUsize,
        commits: std::sync::atomic::AtomicUsize,
        store_caller_commits: std::sync::atomic::AtomicUsize,
        ensures: std::sync::atomic::AtomicUsize,
        fail_snapshot: std::sync::atomic::AtomicBool,
    }

    enum SpySiblingMode {
        Delegate,
        Fixed(std::sync::Arc<dyn crate::StoreBackend>),
        None,
        Err(String),
    }

    struct SpyBackend {
        inner: std::sync::Arc<dyn crate::StoreBackend>,
        remote_rpc: bool,
        sibling_mode: SpySiblingMode,
        stats: std::sync::Arc<SpyStats>,
    }

    impl SpyBackend {
        fn record_commit(&self, caller: &str) {
            use std::sync::atomic::Ordering;
            self.stats.commits.fetch_add(1, Ordering::SeqCst);
            if caller == crate::backend::STORE_PRINCIPAL {
                self.stats.store_caller_commits.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    impl crate::StoreBackend for SpyBackend {
        fn ensure_table(&self, s: &crate::backend::TableSchema) -> Result<(), String> {
            self.stats.ensures.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.stats.ensures.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.ensure_table_spec(s)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<crate::backend::CommitResult, CommitError> {
            self.record_commit("");
            self.inner.commit(pre, ops)
        }
        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<crate::backend::CommitResult, CommitError> {
            self.record_commit(caller);
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &impromptu_core::state::CommitMeta,
        ) -> Result<crate::backend::CommitResult, CommitError> {
            self.record_commit(caller);
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(
            &self,
            req: crate::backend::StoreRead,
        ) -> Result<crate::backend::StoreReadResult, String> {
            if matches!(req, crate::backend::StoreRead::Snapshot { .. })
                && self.stats.fail_snapshot.load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err("snapshot unsupported".into());
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: crate::backend::StoreRead,
        ) -> Result<Option<crate::backend::StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[crate::backend::Handle]) -> crate::backend::StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> crate::backend::StoreSubscription {
            self.inner.subscribe_all()
        }
        fn is_remote_rpc(&self) -> bool {
            self.remote_rpc
        }
        fn open_sibling(
            &self,
            filename: &str,
        ) -> Result<Option<std::sync::Arc<dyn crate::StoreBackend>>, String> {
            self.stats.open_sibling_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match &self.sibling_mode {
                SpySiblingMode::Delegate => self.inner.open_sibling(filename),
                SpySiblingMode::Fixed(sib) => Ok(Some(std::sync::Arc::clone(sib))),
                SpySiblingMode::None => Ok(None),
                SpySiblingMode::Err(msg) => Err(msg.clone()),
            }
        }
    }

    fn all_five_sibling_calls(file: &str, spec: &TableSpec) -> Vec<(&'static str, Value)> {
        use impromptu_core::state::{
            StoreRead, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
            BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
            BRIDGE_METHOD_STORE_TRY_READ_TABLE, OMITTED_ACTOR,
        };
        vec![
            (BRIDGE_METHOD_STORE_READ, json!({ "file": file, "req": StoreRead::HeadSeq })),
            (
                BRIDGE_METHOD_STORE_TRY_READ_TABLE,
                json!({
                    "file": file,
                    "spec": spec,
                    "req": StoreRead::TableGet { table: spec.name.clone(), pk: SqlVal::Text("1".into()) },
                }),
            ),
            (
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "file": file,
                    "ops": [CommitOp::PutNode {
                        id: Some("note:sib-probe".into()),
                        tags: vec!["note".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({}),
                    }],
                }),
            ),
            (BRIDGE_METHOD_STORE_ENSURE_TABLE, json!({ "file": file, "spec": spec })),
            (BRIDGE_METHOD_STORE_OPEN_SIBLING, json!({ "filename": file })),
        ]
    }

    #[test]
    fn exec_store_bridge_rpc_hardens_ensure_table_policy_and_revocation() {
        use crate::adapter::StoreAccessMode;
        use crate::in_memory_store;
        use crate::tools::StoreRouter;
        use impromptu_core::state::BRIDGE_METHOD_STORE_ENSURE_TABLE;

        let ensure = |primary: &Store,
                      plugin: &str,
                      resolver: Option<&StoreRouter>,
                      alias: Option<&str>,
                      file: Option<&str>,
                      spec: &TableSpec| {
            exec_store_bridge_rpc(
                primary,
                plugin,
                resolver.map(|r| r as &dyn impromptu_core::state::TurnStoreResolver),
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                json!({ "store": alias, "file": file, "spec": spec }),
            )
        };

        // Normal plugin tables and `store_members` succeed on SingleUser; restricted agent tables
        // are denied on both primary and `telemetry.db`.
        let su = in_memory_store();
        let ok_spec = simple_bridge_spec("plugin_items");
        let sm_spec = store_members_bridge_spec();
        assert!(ensure(&su, "telemetry", None, None, None, &ok_spec).is_ok());
        assert!(ensure(&su, "telemetry", None, None, Some("telemetry.db"), &ok_spec).is_ok());
        assert!(ensure(&su, "telemetry", None, None, None, &sm_spec).is_ok());
        for tbl in ["devices", "pairings", "device_auth", "sessions", "access_tokens"] {
            let spec = simple_bridge_spec(tbl);
            for file in [None, Some("telemetry.db")] {
                let err = ensure(&su, "telemetry", None, None, file, &spec).unwrap_err();
                assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "tbl={tbl} file={file:?}");
            }
        }
        // `op_dedupe` is also a built-in Store table, so `TableSpec::validate()` rejects it first.
        let op_dedupe_spec = simple_bridge_spec("op_dedupe");
        for file in [None, Some("telemetry.db")] {
            let err = ensure(&su, "telemetry", None, None, file, &op_dedupe_spec).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "file={file:?}: {err:?}");
            assert!(err.message.contains("built-in"), "file={file:?}: {err:?}");
        }

        // `store_members` EnsureTable is denied on MultiUser (store:meta-only and populated
        // store_members without store:meta), while normal plugin tables still succeed.
        for use_members in [false, true] {
            let mu = in_memory_store();
            if use_members {
                seed_active_owner_member(&mu, "human:alice");
            } else {
                mu.set_multi_user(true).unwrap();
            }
            for file in [None, Some("telemetry.db")] {
                let err = ensure(&mu, "telemetry", None, None, file, &sm_spec).unwrap_err();
                assert_eq!(
                    err.code,
                    RpcErrorCode::Forbidden.code(),
                    "use_members={use_members} file={file:?}: {err:?}"
                );
                assert!(err.message.contains("store_members"), "{err:?}");
                assert!(
                    ensure(&mu, "telemetry", None, None, file, &ok_spec).is_ok(),
                    "use_members={use_members} file={file:?}"
                );
            }
        }

        // Alias `policy:rbac` `restricted_read_tables` blocks EnsureTable on alias and its
        // `telemetry.db` without poisoning primary's policy cache.
        let primary = in_memory_store();
        let rbac_peer = in_memory_store();
        seed_restricted_read_tables(&rbac_peer, &["secret_tbl"]);
        let revoked_peer = in_memory_store();
        revoke_bridge_principal(&revoked_peer, "agent:plugin.telemetry");
        let router = StoreRouter::new(primary.clone(), Caller::new("lead"))
            .with_store("rbac_peer", rbac_peer, Caller::new("lead"))
            .unwrap()
            .with_mode("rbac_peer", StoreAccessMode::Rw)
            .with_store("revoked_peer", revoked_peer, Caller::new("lead"))
            .unwrap()
            .with_mode("revoked_peer", StoreAccessMode::Rw);
        let secret_spec = simple_bridge_spec("secret_tbl");
        for file in [None, Some("telemetry.db")] {
            let err =
                ensure(&primary, "telemetry", Some(&router), Some("rbac_peer"), file, &secret_spec)
                    .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "file={file:?}: {err:?}");
            assert!(err.message.contains("secret_tbl"), "file={file:?}: {err:?}");
            assert!(
                ensure(&primary, "telemetry", Some(&router), Some("rbac_peer"), file, &ok_spec)
                    .is_ok()
            );
        }
        assert!(ensure(&primary, "telemetry", Some(&router), None, None, &secret_spec).is_ok());

        // Sibling-only `MultiUser` tenancy and sibling-only RBAC revocation are caught by the
        // post-open `authorize_ensure_table_for_backend` check on the opened sibling.
        let sib_mu_primary = in_memory_store();
        let sib_mu = sib_mu_primary.open_sibling("telemetry.db").unwrap().unwrap();
        sib_mu.set_multi_user(true).unwrap();
        let sib_mu_err =
            ensure(&sib_mu_primary, "telemetry", None, None, Some("telemetry.db"), &sm_spec)
                .unwrap_err();
        assert_eq!(sib_mu_err.code, RpcErrorCode::Forbidden.code(), "{sib_mu_err:?}");
        assert!(sib_mu_err.message.contains("store_members"), "{sib_mu_err:?}");

        let sib_rev_primary = in_memory_store();
        let rev_rbac = impromptu_core::state::PolicyRbacDoc {
            enabled: true,
            revoked_tags: vec!["disabled".into()],
            ..Default::default()
        };
        sib_rev_primary
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(impromptu_core::state::POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: crate::backend::STORE_PRINCIPAL.into(),
                    body: serde_json::to_value(&rev_rbac).unwrap(),
                }],
            )
            .unwrap();
        let sib = sib_rev_primary.open_sibling("telemetry.db").unwrap().unwrap();
        revoke_bridge_principal(&sib, "agent:plugin.telemetry");
        let sib_err =
            ensure(&sib_rev_primary, "telemetry", None, None, Some("telemetry.db"), &ok_spec)
                .unwrap_err();
        assert_eq!(sib_err.code, RpcErrorCode::Forbidden.code(), "{sib_err:?}");

        // Revoked `agent:plugin.<p>` is denied on primary, alias, and `telemetry.db` even on
        // SingleUser without `policy:rbac`.
        for file in [None, Some("telemetry.db")] {
            let err =
                ensure(&primary, "telemetry", Some(&router), Some("revoked_peer"), file, &ok_spec)
                    .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "alias file={file:?}: {err:?}");
            assert!(err.message.contains("disabled/revoked"), "{err:?}");
        }
        revoke_bridge_principal(&primary, "agent:plugin.telemetry");
        for file in [None, Some("telemetry.db")] {
            let err = ensure(&primary, "telemetry", None, None, file, &ok_spec).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "primary file={file:?}: {err:?}");
            assert!(err.message.contains("disabled/revoked"), "{err:?}");
        }
    }

    #[test]
    fn exec_store_bridge_rpc_enforces_sibling_allowlist_before_open() {
        use impromptu_core::state::{
            rpc_error_to_commit, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
            OMITTED_ACTOR,
        };
        use std::sync::atomic::Ordering;
        use std::sync::Arc;

        let stats = Arc::new(SpyStats::default());
        let store = Store::from_backend(Arc::new(SpyBackend {
            inner: Arc::new(crate::MemoryBackend::new()),
            remote_rpc: false,
            sibling_mode: SpySiblingMode::Delegate,
            stats: Arc::clone(&stats),
        }));
        seed_restricted_read_tables(&store, &["secret_tbl"]);
        let ok_spec = simple_bridge_spec("plugin_items");

        for bad in ["evil.db", "devices.db", "push_subscriptions.db", "peer_sib.db"] {
            for (method, params) in all_five_sibling_calls(bad, &ok_spec) {
                let err = exec_store_bridge_rpc(&store, "telemetry", None, method, params)
                    .unwrap_err();
                assert_eq!(
                    err.code,
                    RpcErrorCode::Forbidden.code(),
                    "bad={bad} method={method}: {err:?}"
                );
                assert!(
                    err.message.contains("cannot open sibling store"),
                    "bad={bad} method={method}: {err:?}"
                );
            }
        }
        assert_eq!(stats.open_sibling_calls.load(Ordering::SeqCst), 0);

        // Denied EnsureTable and Commit on allowlisted `telemetry.db` (static and RBAC-restricted)
        // must fail before calling `open_sibling`.
        for tbl in ["devices", "secret_tbl"] {
            let e_err = exec_store_bridge_rpc(
                &store,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                json!({ "file": "telemetry.db", "spec": simple_bridge_spec(tbl) }),
            )
            .unwrap_err();
            assert_eq!(e_err.code, RpcErrorCode::Forbidden.code(), "tbl={tbl}: {e_err:?}");

            let c_err = exec_store_bridge_rpc(
                &store,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "file": "telemetry.db",
                    "ops": [CommitOp::TableDelete {
                        table: tbl.into(),
                        pk: SqlVal::Text("1".into()),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }],
                }),
            )
            .unwrap_err();
            assert!(
                c_err.code == RpcErrorCode::Forbidden.code()
                    || matches!(rpc_error_to_commit(c_err), CommitError::PermissionDenied(_)),
                "tbl={tbl}"
            );
        }
        assert_eq!(stats.open_sibling_calls.load(Ordering::SeqCst), 0);

        // MultiUser `store_members` EnsureTable on `telemetry.db` also stops before `open_sibling`.
        store.set_multi_user(true).unwrap();
        let sm_err = exec_store_bridge_rpc(
            &store,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "file": "telemetry.db", "spec": store_members_bridge_spec() }),
        )
        .unwrap_err();
        assert_eq!(sm_err.code, RpcErrorCode::Forbidden.code(), "{sm_err:?}");
        assert_eq!(stats.open_sibling_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn exec_store_bridge_rpc_enforces_multi_user_telemetry_sibling_access_and_error_mapping() {
        use crate::in_memory_store;
        use crate::policy::{EDGE_KIND_OWNED_BY, PERMISSION_DENIED_PREFIX};
        use impromptu_core::state::{
            CommitMeta, Handle, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_OPEN_SIBLING,
            OMITTED_ACTOR, STORE_MEMBERS_TABLE,
        };
        use std::sync::Arc;

        let ok_spec = simple_bridge_spec("telemetry_items");
        let commit_as_caller = |store: &Store, plugin: &str, caller: Option<&str>, id: &str| {
            let mut body = json!({
                "file": "telemetry.db",
                "ops": [CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            });
            if let Some(c) = caller {
                body["caller"] = json!(c);
            }
            exec_store_bridge_rpc(store, plugin, None, BRIDGE_METHOD_STORE_COMMIT, body)
        };
        let add_owned_by_human = |store: &Store, agent_id: &str| {
            store
                .backend()
                .commit_with_meta(
                    crate::backend::STORE_PRINCIPAL,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(agent_id.into()),
                            tags: vec!["actor".into(), "agent".into()],
                            owner: "human:alice".into(),
                            body: json!({}),
                        },
                        CommitOp::PutEdge {
                            src: agent_id.into(),
                            dst: Handle::Human("alice".into()),
                            kind: Some(EDGE_KIND_OWNED_BY.into()),
                            actor: crate::backend::STORE_PRINCIPAL.into(),
                        },
                    ],
                    &CommitMeta::default(),
                )
                .unwrap();
        };

        let mu = in_memory_store();
        seed_active_owner_member(&mu, "human:alice");

        // Un-owned, non-revoked `agent:plugin.telemetry` (TeamAgent) succeeds across all 5 methods.
        for (method, params) in all_five_sibling_calls("telemetry.db", &ok_spec) {
            let res = exec_store_bridge_rpc(&mu, "telemetry", None, method, params);
            assert!(res.is_ok(), "method={method}: {res:?}");
        }

        // Revoked plugin is denied across all 5 methods (including OpenSibling).
        revoke_bridge_principal(&mu, "agent:plugin.revoked");
        for (method, params) in all_five_sibling_calls("telemetry.db", &ok_spec) {
            let err = exec_store_bridge_rpc(&mu, "revoked", None, method, params).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "method={method}: {err:?}");
            assert!(err.message.contains("disabled/revoked"), "method={method}: {err:?}");
        }

        // `owned_by -> human:*` on `agent:plugin.<p>` is denied across all 5 methods and cannot
        // be bypassed by switching Commit `caller` to `agent:<p>`.
        add_owned_by_human(&mu, "agent:plugin.nsowned");
        for (method, params) in all_five_sibling_calls("telemetry.db", &ok_spec) {
            let err = exec_store_bridge_rpc(&mu, "nsowned", None, method, params).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "method={method}: {err:?}");
            assert!(err.message.contains("multi-user store"), "method={method}: {err:?}");
        }
        let switch_err =
            commit_as_caller(&mu, "nsowned", Some("agent:nsowned"), "note:ns-switch").unwrap_err();
        assert_eq!(switch_err.code, RpcErrorCode::Forbidden.code(), "{switch_err:?}");
        assert!(switch_err.message.contains("agent:plugin.nsowned"), "{switch_err:?}");

        // `owned_by -> human:*` on `agent:<p>` is denied when Commit sets `caller: "agent:<p>"`.
        add_owned_by_human(&mu, "agent:selfowned");
        let self_err =
            commit_as_caller(&mu, "selfowned", Some("agent:selfowned"), "note:self-switch")
                .unwrap_err();
        assert_eq!(self_err.code, RpcErrorCode::Forbidden.code(), "{self_err:?}");
        assert!(self_err.message.contains("agent:selfowned"), "{self_err:?}");

        // User-owned `agent:<owner>--*` caller is denied across all 5 methods and on explicit
        // `caller: "agent:alice--bot"` Commit.
        for (method, params) in all_five_sibling_calls("telemetry.db", &ok_spec) {
            let err = exec_store_bridge_rpc(&mu, "alice--bot", None, method, params).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "method={method}: {err:?}");
            assert!(err.message.contains("multi-user store"), "method={method}: {err:?}");
        }
        let owned_ns_err =
            commit_as_caller(&mu, "alice--bot", Some("agent:alice--bot"), "note:owned-ns")
                .unwrap_err();
        assert_eq!(owned_ns_err.code, RpcErrorCode::Forbidden.code(), "{owned_ns_err:?}");
        assert!(owned_ns_err.message.contains("multi-user store"), "{owned_ns_err:?}");

        // Plugin denied `store_members` by `policy:rbac` is denied `telemetry.db` on MultiUser.
        let rbac_mu = in_memory_store();
        rbac_mu.set_multi_user(true).unwrap();
        seed_restricted_read_tables(&rbac_mu, &[STORE_MEMBERS_TABLE]);
        for (method, params) in all_five_sibling_calls("telemetry.db", &ok_spec) {
            let err =
                exec_store_bridge_rpc(&rbac_mu, "telemetry", None, method, params).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "method={method}: {err:?}");
            assert!(err.message.contains("multi-user store"), "method={method}: {err:?}");
        }

        // Remote `open_sibling` errors carrying `PERMISSION_DENIED_PREFIX` map to `Forbidden`;
        // other errors remain `InvalidParams`.
        for msg in [
            format!("{PERMISSION_DENIED_PREFIX}remote sibling blocked"),
            format!("rpc open_sibling: {PERMISSION_DENIED_PREFIX}remote sibling blocked"),
        ] {
            let remote_denied = Store::from_backend(Arc::new(SpyBackend {
                inner: Arc::new(crate::MemoryBackend::new()),
                remote_rpc: true,
                sibling_mode: SpySiblingMode::Err(msg.clone()),
                stats: Arc::new(SpyStats::default()),
            }));
            for (method, params) in all_five_sibling_calls("telemetry.db", &ok_spec) {
                let err = exec_store_bridge_rpc(&remote_denied, "telemetry", None, method, params)
                    .unwrap_err();
                assert_eq!(
                    err.code,
                    RpcErrorCode::Forbidden.code(),
                    "msg={msg} method={method}: {err:?}"
                );
            }
        }
        let other_err_store = Store::from_backend(Arc::new(SpyBackend {
            inner: Arc::new(crate::MemoryBackend::new()),
            remote_rpc: true,
            sibling_mode: SpySiblingMode::Err("sibling store limit exceeded".into()),
            stats: Arc::new(SpyStats::default()),
        }));
        let other_err = exec_store_bridge_rpc(
            &other_err_store,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_OPEN_SIBLING,
            json!({ "filename": "telemetry.db" }),
        )
        .unwrap_err();
        assert_eq!(other_err.code, RpcErrorCode::InvalidParams.code(), "{other_err:?}");
    }

    #[test]
    fn exec_store_bridge_rpc_propagates_multi_user_only_on_writable_sibling_opens() {
        use crate::adapter::StoreAccessMode;
        use crate::tools::StoreRouter;
        use impromptu_core::state::{
            StoreRead, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
            BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
            BRIDGE_METHOD_STORE_TRY_READ_TABLE, OMITTED_ACTOR, STORE_META_NODE_ID,
        };
        use std::sync::atomic::Ordering;
        use std::sync::Arc;

        let ok_spec = simple_bridge_spec("telemetry_items");
        let make_pair = |remote_sib: bool, sib_mu: bool| {
            let sib_mem = Arc::new(crate::MemoryBackend::new());
            if sib_mu {
                Store::from_backend_unhooked(Arc::clone(&sib_mem) as _).set_multi_user(true).unwrap();
            }
            let sib_stats = Arc::new(SpyStats::default());
            let sib_spy: Arc<dyn crate::StoreBackend> = Arc::new(SpyBackend {
                inner: Arc::clone(&sib_mem) as _,
                remote_rpc: remote_sib,
                sibling_mode: SpySiblingMode::None,
                stats: Arc::clone(&sib_stats),
            });
            let base_stats = Arc::new(SpyStats::default());
            let base = Store::from_backend(Arc::new(SpyBackend {
                inner: Arc::new(crate::MemoryBackend::new()),
                remote_rpc: false,
                sibling_mode: SpySiblingMode::Fixed(sib_spy),
                stats: Arc::clone(&base_stats),
            }));
            (base, base_stats, sib_mem, sib_stats)
        };
        let read_calls = |alias: Option<&str>| {
            vec![
                (
                    BRIDGE_METHOD_STORE_READ,
                    json!({ "store": alias, "file": "telemetry.db", "req": StoreRead::HeadSeq }),
                ),
                (
                    BRIDGE_METHOD_STORE_TRY_READ_TABLE,
                    json!({
                        "store": alias,
                        "file": "telemetry.db",
                        "spec": ok_spec,
                        "req": StoreRead::TableGet {
                            table: ok_spec.name.clone(),
                            pk: SqlVal::Text("1".into()),
                        },
                    }),
                ),
                (
                    BRIDGE_METHOD_STORE_OPEN_SIBLING,
                    json!({ "store": alias, "filename": "telemetry.db" }),
                ),
            ]
        };

        // Local MultiUser (both store:meta-only and populated store_members without store:meta):
        // reads (incl. ro_peer) perform 0 writes; EnsureTable and Commit stamp store:meta once.
        for use_members in [false, true] {
            for first_write_is_commit in [false, true] {
                let (base, _base_stats, sib_mem, sib_stats) = make_pair(false, false);
                if use_members {
                    seed_active_owner_member(&base, "human:alice");
                    assert!(base.node_get(STORE_META_NODE_ID).unwrap().is_none());
                } else {
                    base.set_multi_user(true).unwrap();
                }
                let sib_view = Store::from_backend_unhooked(sib_mem as _);
                let host = crate::in_memory_store();
                let router = StoreRouter::new(host.clone(), Caller::new("lead"))
                    .with_store("ro_peer", base.clone(), Caller::new("lead"))
                    .unwrap()
                    .with_mode("ro_peer", StoreAccessMode::Ro);

                for (method, params) in read_calls(None) {
                    let res = exec_store_bridge_rpc(&base, "telemetry", None, method, params);
                    assert!(res.is_ok(), "method={method}: {res:?}");
                }
                for (method, params) in read_calls(Some("ro_peer")) {
                    let res =
                        exec_store_bridge_rpc(&host, "telemetry", Some(&router), method, params);
                    assert!(res.is_ok(), "ro_peer method={method}: {res:?}");
                }
                assert_eq!(sib_stats.commits.load(Ordering::SeqCst), 0);
                assert_eq!(sib_stats.ensures.load(Ordering::SeqCst), 0);
                assert!(!sib_view.is_multi_user().unwrap());
                assert!(sib_view.node_get(STORE_META_NODE_ID).unwrap().is_none());

                if first_write_is_commit {
                    for idx in [1, 2] {
                        exec_store_bridge_rpc(
                            &base,
                            "telemetry",
                            None,
                            BRIDGE_METHOD_STORE_COMMIT,
                            json!({
                                "file": "telemetry.db",
                                "ops": [CommitOp::PutNode {
                                    id: Some(format!("note:mu-{idx}")),
                                    tags: vec!["note".into()],
                                    owner: OMITTED_ACTOR.into(),
                                    body: json!({}),
                                }],
                            }),
                        )
                        .unwrap();
                    }
                    // 1 `store:meta` propagation commit + 2 caller commits (idempotent on repeat).
                    assert_eq!(sib_stats.commits.load(Ordering::SeqCst), 3);
                } else {
                    for _ in 0..2 {
                        exec_store_bridge_rpc(
                            &base,
                            "telemetry",
                            None,
                            BRIDGE_METHOD_STORE_ENSURE_TABLE,
                            json!({ "file": "telemetry.db", "spec": ok_spec }),
                        )
                        .unwrap();
                    }
                    // 1 `store:meta` propagation commit across repeated EnsureTable calls.
                    assert_eq!(sib_stats.commits.load(Ordering::SeqCst), 1);
                }
                assert!(sib_view.is_multi_user().unwrap());
                assert_eq!(sib_view.node_get(STORE_META_NODE_ID).unwrap().unwrap().version, 1);
                if use_members {
                    assert!(base.node_get(STORE_META_NODE_ID).unwrap().is_none());
                }
            }
        }

        // Remote-RPC sibling: writable opens succeed when `is_multi_user() == true` and fail
        // `Forbidden` when `false`, always with 0 `store`-caller commits.
        for sib_mu in [false, true] {
            let (base, _base_stats, _sib_mem, sib_stats) = make_pair(true, sib_mu);
            base.set_multi_user(true).unwrap();
            let e_res = exec_store_bridge_rpc(
                &base,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                json!({ "file": "telemetry.db", "spec": ok_spec }),
            );
            let c_res = exec_store_bridge_rpc(
                &base,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "file": "telemetry.db",
                    "ops": [CommitOp::PutNode {
                        id: Some("note:remote-1".into()),
                        tags: vec!["note".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({}),
                    }],
                }),
            );
            if sib_mu {
                assert!(e_res.is_ok(), "{e_res:?}");
                assert!(c_res.is_ok(), "{c_res:?}");
                assert_eq!(sib_stats.commits.load(Ordering::SeqCst), 1);
            } else {
                assert_eq!(e_res.unwrap_err().code, RpcErrorCode::Forbidden.code());
                assert_eq!(c_res.unwrap_err().code, RpcErrorCode::Forbidden.code());
                assert_eq!(sib_stats.commits.load(Ordering::SeqCst), 0);
                assert_eq!(sib_stats.ensures.load(Ordering::SeqCst), 0);
            }
            assert_eq!(sib_stats.store_caller_commits.load(Ordering::SeqCst), 0);
        }

        // Also verify remote-RPC base snapshot prefetch (and direct-read fallback when
        // `StoreRead::Snapshot` fails) preserves RBAC, tenancy, and caller-switch revocation.
        for fail_snap in [false, true] {
            let remote_stats = Arc::new(SpyStats::default());
            remote_stats.fail_snapshot.store(fail_snap, Ordering::SeqCst);
            let remote_base = Store::from_backend(Arc::new(SpyBackend {
                inner: Arc::new(crate::MemoryBackend::new()),
                remote_rpc: true,
                sibling_mode: SpySiblingMode::None,
                stats: remote_stats,
            }));
            remote_base.set_multi_user(true).unwrap();
            seed_restricted_read_tables(&remote_base, &["secret_tbl"]);
            let remote_rbac_err = exec_store_bridge_rpc(
                &remote_base,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                json!({ "file": "telemetry.db", "spec": simple_bridge_spec("secret_tbl") }),
            )
            .unwrap_err();
            assert_eq!(remote_rbac_err.code, RpcErrorCode::Forbidden.code(), "fail_snap={fail_snap}");
            assert!(remote_rbac_err.message.contains("secret_tbl"), "{remote_rbac_err:?}");
            let remote_sm_err = exec_store_bridge_rpc(
                &remote_base,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                json!({ "spec": store_members_bridge_spec() }),
            )
            .unwrap_err();
            assert_eq!(remote_sm_err.code, RpcErrorCode::Forbidden.code(), "fail_snap={fail_snap}");
            revoke_bridge_principal(&remote_base, "agent:plugin.telemetry");
            let remote_rev_err = exec_store_bridge_rpc(
                &remote_base,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "caller": "agent:telemetry",
                    "file": "telemetry.db",
                    "ops": [CommitOp::PutNode {
                        id: Some("note:remote-rev".into()),
                        tags: vec!["note".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({}),
                    }],
                }),
            )
            .unwrap_err();
            assert_eq!(remote_rev_err.code, RpcErrorCode::Forbidden.code(), "fail_snap={fail_snap}");
            assert!(remote_rev_err.message.contains("disabled/revoked"), "{remote_rev_err:?}");
        }

        // `Ok(None)` single-namespace backends: populated `store_members` primary without
        // `store:meta` leaves `base`'s `store:meta` untouched; `NoopBackend` also stays untouched.
        let single_ns_stats = Arc::new(SpyStats::default());
        let single_ns = Store::from_backend(Arc::new(SpyBackend {
            inner: Arc::new(crate::MemoryBackend::new()),
            remote_rpc: false,
            sibling_mode: SpySiblingMode::None,
            stats: Arc::clone(&single_ns_stats),
        }));
        seed_active_owner_member(&single_ns, "human:alice");
        let commits_before = single_ns_stats.commits.load(Ordering::SeqCst);
        exec_store_bridge_rpc(
            &single_ns,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "file": "telemetry.db", "spec": ok_spec }),
        )
        .unwrap();
        assert_eq!(single_ns_stats.commits.load(Ordering::SeqCst), commits_before);
        exec_store_bridge_rpc(
            &single_ns,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_COMMIT,
            json!({
                "file": "telemetry.db",
                "ops": [CommitOp::PutNode {
                    id: Some("note:single-ns".into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            }),
        )
        .unwrap();
        assert_eq!(single_ns_stats.commits.load(Ordering::SeqCst), commits_before + 1);
        assert!(single_ns.node_get(STORE_META_NODE_ID).unwrap().is_none());

        let noop = Store::noop();
        let noop_open = exec_store_bridge_rpc(
            &noop,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_OPEN_SIBLING,
            json!({ "filename": "telemetry.db" }),
        )
        .unwrap();
        assert_eq!(noop_open["opened"], json!(false));
        assert!(exec_store_bridge_rpc(
            &noop,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "file": "telemetry.db", "spec": ok_spec }),
        )
        .is_ok());
        assert!(noop.node_get(STORE_META_NODE_ID).unwrap().is_none());

        // SingleUser stays 0 extra writes on sibling EnsureTable and Commit.
        let (su, _su_stats, su_sib_mem, su_sib_stats) = make_pair(false, false);
        exec_store_bridge_rpc(
            &su,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "file": "telemetry.db", "spec": ok_spec }),
        )
        .unwrap();
        assert_eq!(su_sib_stats.commits.load(Ordering::SeqCst), 0);
        exec_store_bridge_rpc(
            &su,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_COMMIT,
            json!({
                "file": "telemetry.db",
                "ops": [CommitOp::PutNode {
                    id: Some("note:su-1".into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            }),
        )
        .unwrap();
        assert_eq!(su_sib_stats.commits.load(Ordering::SeqCst), 1);
        let su_sib_view = Store::from_backend_unhooked(su_sib_mem as _);
        assert!(!su_sib_view.is_multi_user().unwrap());
        assert!(su_sib_view.node_get(STORE_META_NODE_ID).unwrap().is_none());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn exec_store_bridge_rpc_sqlite_no_sibling_file_on_deny_and_writable_propagation() {
        use crate::sqlite::SqliteBackend;
        use impromptu_core::state::{
            StoreRead, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
            BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
            BRIDGE_METHOD_STORE_TRY_READ_TABLE, OMITTED_ACTOR, STORE_META_NODE_ID,
        };
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.db");
        let store = Store::from_backend(Arc::new(SqliteBackend::open(&db_path).unwrap()));
        store.set_multi_user(true).unwrap();
        seed_restricted_read_tables(&store, &["secret_tbl"]);
        let ok_spec = simple_bridge_spec("telemetry_items");

        for bad in ["evil.db", "devices.db", "push_subscriptions.db", "peer_sib.db"] {
            for (method, params) in all_five_sibling_calls(bad, &ok_spec) {
                let err = exec_store_bridge_rpc(&store, "telemetry", None, method, params)
                    .unwrap_err();
                assert_eq!(
                    err.code,
                    RpcErrorCode::Forbidden.code(),
                    "bad={bad} method={method}: {err:?}"
                );
            }
            assert!(!dir.path().join(bad).exists(), "{bad} must not be created on disk");
        }

        // Denied EnsureTable/Commit on `telemetry.db` must not create `telemetry.db` on disk.
        let tel_path = dir.path().join("telemetry.db");
        for tbl in ["devices", "secret_tbl"] {
            assert!(exec_store_bridge_rpc(
                &store,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                json!({ "file": "telemetry.db", "spec": simple_bridge_spec(tbl) }),
            )
            .is_err());
            assert!(exec_store_bridge_rpc(
                &store,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "file": "telemetry.db",
                    "ops": [CommitOp::TableDelete {
                        table: tbl.into(),
                        pk: SqlVal::Text("1".into()),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }],
                }),
            )
            .is_err());
        }
        assert!(exec_store_bridge_rpc(
            &store,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "file": "telemetry.db", "spec": store_members_bridge_spec() }),
        )
        .is_err());
        assert!(!tel_path.exists(), "denied calls must not create telemetry.db");

        // Pre-create `telemetry.db` and confirm read-only bridge calls leave `head_seq == 0` and
        // `store:meta` absent, including through a read-only SQLite peer alias.
        let sib = store.open_sibling("telemetry.db").unwrap().unwrap();
        assert_eq!(sib.head_seq().unwrap(), 0);
        let ro_store =
            Store::from_backend(Arc::new(SqliteBackend::open_read_only(&db_path).unwrap()));
        for (method, params) in [
            (
                BRIDGE_METHOD_STORE_READ,
                json!({ "file": "telemetry.db", "req": StoreRead::HeadSeq }),
            ),
            (
                BRIDGE_METHOD_STORE_TRY_READ_TABLE,
                json!({
                    "file": "telemetry.db",
                    "spec": ok_spec,
                    "req": StoreRead::TableGet {
                        table: ok_spec.name.clone(),
                        pk: SqlVal::Text("1".into()),
                    },
                }),
            ),
            (BRIDGE_METHOD_STORE_OPEN_SIBLING, json!({ "filename": "telemetry.db" })),
        ] {
            assert!(exec_store_bridge_rpc(&store, "telemetry", None, method, params.clone()).is_ok());
            assert!(exec_store_bridge_rpc(&ro_store, "telemetry", None, method, params).is_ok());
        }
        assert_eq!(sib.head_seq().unwrap(), 0);
        assert!(sib.node_get(STORE_META_NODE_ID).unwrap().is_none());

        // Writable EnsureTable stamps `store:meta` once; repeat EnsureTable is idempotent.
        for _ in 0..2 {
            exec_store_bridge_rpc(
                &store,
                "telemetry",
                None,
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                json!({ "file": "telemetry.db", "spec": ok_spec }),
            )
            .unwrap();
        }
        let reopened =
            Store::from_backend_unhooked(Arc::new(SqliteBackend::open_read_only(&tel_path).unwrap()));
        assert!(reopened.is_multi_user().unwrap());
        assert_eq!(reopened.node_get(STORE_META_NODE_ID).unwrap().unwrap().version, 1);
    }

    #[test]
    fn exec_store_bridge_rpc_blocks_system_control_plane_and_scoped_store_members_ensure() {
        use crate::adapter::StoreAccessMode;
        use crate::in_memory_store;
        use crate::tools::StoreRouter;
        use impromptu_core::state::{
            Handle, StoreRead, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_ENSURE_TABLE,
            OMITTED_ACTOR,
        };
        use std::collections::BTreeSet;
        use std::sync::atomic::Ordering;
        use std::sync::Arc;

        let primary = in_memory_store();
        let unhooked_stats = Arc::new(SpyStats::default());
        let unhooked_peer = Store::from_backend_unhooked(Arc::new(SpyBackend {
            inner: Arc::new(crate::MemoryBackend::new()),
            remote_rpc: false,
            sibling_mode: SpySiblingMode::None,
            stats: Arc::clone(&unhooked_stats),
        }));
        assert!(unhooked_peer.hooks().is_none());
        let router = StoreRouter::new(primary.clone(), Caller::new("lead"))
            .with_store("unhooked_peer", unhooked_peer.clone(), Caller::new("lead"))
            .unwrap()
            .with_mode("unhooked_peer", StoreAccessMode::Rw);

        let targets = [
            "system:maintenance",
            " system:maintenance ",
            "node:system:maintenance",
            " node: system:maintenance ",
            "SYSTEM:MAINTENANCE",
            "NODE:SYSTEM:MAINTENANCE",
            "system:host_seal_key",
            " system:host_seal_key ",
            "node:system:host_seal_key",
            " node: system:host_seal_key ",
            "SYSTEM:HOST_SEAL_KEY",
            "NODE:SYSTEM:HOST_SEAL_KEY",
            "store:owner_pin",
            " store:owner_pin ",
            "node:store:owner_pin",
            " node: store:owner_pin ",
            "STORE:OWNER_PIN",
            "NODE:STORE:OWNER_PIN",
            "STORE:META",
            "store:",
            "store:meta2",
        ];

        for (plugin, caller) in [("cron", None), ("lead", Some("agent:lead"))] {
            for alias in [None, Some("unhooked_peer")] {
                for target in targets {
                    let ops = [
                        CommitOp::PutNode {
                            id: Some(target.into()),
                            tags: vec!["kind:system".into(), "visibility:owner_only".into()],
                            owner: OMITTED_ACTOR.into(),
                            body: json!({ "key_id": "k1", "draining": true }),
                        },
                        CommitOp::PatchNode {
                            id: target.into(),
                            patch: json!({ "draining": true }),
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::DeleteNode { id: target.into(), actor: OMITTED_ACTOR.into() },
                        CommitOp::AddTags {
                            id: target.into(),
                            tags: vec!["visibility:owner_only".into()],
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::RemoveTags {
                            id: target.into(),
                            tags: vec!["kind:system".into()],
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::PutEdge {
                            src: target.into(),
                            dst: Handle::Node("note:anchor".into()),
                            kind: Some("relates_to".into()),
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::PutEdge {
                            src: "note:anchor".into(),
                            dst: Handle::Node(target.into()),
                            kind: Some("relates_to".into()),
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::DeleteEdge {
                            src: target.into(),
                            dst: Handle::Node("note:anchor".into()),
                            kind: Some("relates_to".into()),
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::DeleteEdge {
                            src: "note:anchor".into(),
                            dst: Handle::Node(target.into()),
                            kind: Some("relates_to".into()),
                            actor: OMITTED_ACTOR.into(),
                        },
                    ];
                    let resolved_caller =
                        caller.map_or_else(|| format!("agent:plugin.{plugin}"), str::to_string);
                    for op in ops {
                        // Direct check covers in-memory Handle::Node values containing whitespace
                        // (which serialize as "node: <id>" and fail Handle::parse on the wire).
                        let direct_err =
                            validate_bridge_commit_ops(plugin, &resolved_caller, std::slice::from_ref(&op))
                                .expect_err("validate_bridge_commit_ops must reject");
                        assert_eq!(
                            direct_err.code,
                            RpcErrorCode::Forbidden.code(),
                            "direct plugin={plugin} target={target:?}: {direct_err:?}"
                        );
                        let is_dst_with_ws = matches!(
                            &op,
                            CommitOp::PutEdge { dst: Handle::Node(d), .. }
                                | CommitOp::DeleteEdge { dst: Handle::Node(d), .. }
                                if d.chars().any(char::is_whitespace)
                        );
                        let mut body = json!({ "ops": [op] });
                        if let Some(c) = caller {
                            body["caller"] = json!(c);
                        }
                        if let Some(a) = alias {
                            body["store"] = json!(a);
                        }
                        let err = exec_store_bridge_rpc(
                            &primary,
                            plugin,
                            Some(&router),
                            BRIDGE_METHOD_STORE_COMMIT,
                            body,
                        )
                        .expect_err(&format!(
                            "plugin={plugin} alias={alias:?} target={target:?} must fail"
                        ));
                        let want_code = if is_dst_with_ws {
                            RpcErrorCode::InvalidParams.code()
                        } else {
                            RpcErrorCode::Forbidden.code()
                        };
                        assert_eq!(
                            err.code,
                            want_code,
                            "plugin={plugin} alias={alias:?} target={target:?}: {err:?}"
                        );
                    }
                }
            }
        }
        assert_eq!(primary.head_seq().unwrap(), 0);
        assert_eq!(unhooked_stats.commits.load(Ordering::SeqCst), 0);

        // Outer-padded wire Handle::Node dst strings (trimmed by Handle::parse) are Forbidden.
        for padded_dst in [
            " node:system:maintenance ",
            " node:SYSTEM:MAINTENANCE ",
            " node:system:host_seal_key ",
            " node:SYSTEM:HOST_SEAL_KEY ",
            " node:store:owner_pin ",
            " node:STORE:OWNER_PIN ",
            " node:STORE:META ",
            " node:store: ",
        ] {
            for op_kind in ["PutEdge", "DeleteEdge"] {
                let err = exec_store_bridge_rpc(
                    &primary,
                    "lead",
                    Some(&router),
                    BRIDGE_METHOD_STORE_COMMIT,
                    json!({
                        "caller": "agent:lead",
                        "store": "unhooked_peer",
                        "ops": [{
                            op_kind: {
                                "src": "note:anchor",
                                "dst": padded_dst,
                                "kind": "relates_to",
                                "actor": OMITTED_ACTOR,
                            }
                        }]
                    }),
                )
                .expect_err("outer-padded wire dst must fail");
                assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{padded_dst}: {err:?}");
            }
        }
        assert_eq!(unhooked_stats.commits.load(Ordering::SeqCst), 0);

        // system:cloud_health remains writable over the bridge (primary and unhooked alias).
        for alias in [None, Some("unhooked_peer")] {
            let mut body = json!({
                "caller": "agent:lead",
                "ops": [CommitOp::PutNode {
                    id: Some("system:cloud_health".into()),
                    tags: vec!["kind:system".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "ok": true }),
                }]
            });
            if let Some(a) = alias {
                body["store"] = json!(a);
            }
            exec_store_bridge_rpc(
                &primary,
                "lead",
                Some(&router),
                BRIDGE_METHOD_STORE_COMMIT,
                body,
            )
            .expect("system:cloud_health remains unchanged");
        }

        // EnsureTable of store_members on a scope-bound SingleUser primary returns Forbidden
        // (not InternalError), while normal plugin tables still succeed.
        let sec = [0x77; 32];
        let alice = Caller::human("alice").unwrap();
        primary.create_scope(&alice, "proj-a", "human:alice").unwrap();
        let sc = BTreeSet::from(["proj-a".to_string()]);
        let tok = primary
            .mint_scope_token(
                &sec,
                "agent:plugin.telemetry",
                sc.clone(),
                sc,
                primary.backend().now_ms() + 60_000,
            )
            .unwrap();
        let scoped_primary = primary.clone().with_scope_token(&sec, &tok).unwrap();
        let sm_spec = store_members_bridge_spec();
        let err = exec_store_bridge_rpc(
            &scoped_primary,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "spec": sm_spec }),
        )
        .expect_err("scoped primary must reject store_members EnsureTable");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err:?}");
        assert_eq!(
            primary
                .try_read_table_spec(
                    &sm_spec,
                    StoreRead::TableGet {
                        table: sm_spec.name.clone(),
                        pk: SqlVal::Text("human:alice".into()),
                    },
                )
                .unwrap(),
            None
        );
        let ok_spec = simple_bridge_spec("plugin_scoped_ok");
        exec_store_bridge_rpc(
            &scoped_primary,
            "telemetry",
            None,
            BRIDGE_METHOD_STORE_ENSURE_TABLE,
            json!({ "spec": ok_spec }),
        )
        .expect("normal plugin table still succeeds on scoped primary");
    }
}

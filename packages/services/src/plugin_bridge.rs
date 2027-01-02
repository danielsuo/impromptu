//! Host plugin registry ([`PluginRecord`]), OOP descriptor publishing, and [`StorePluginBridge`]
//! backed by `impromptu_core::plugin` descriptors and host-injected [`PluginBridgeRpcHost`] table RPC.

pub use impromptu_core::state::is_store_bridge_method;

use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    has_builtin_plugin, is_reserved_core_table, Capability, LayoutDescriptor, PluginSpec,
    PluginStoreBridge, TableAccessDecl, TableColDecl, TableDecl, TableIndexDecl, WidgetDescriptor,
};

const METHOD_STORE_ENSURE_TABLES: &str = "store/ensure_tables";

pub const MAX_PLUGIN_TABLES: usize = 32;
const MAX_PLUGIN_COLS: usize = 64;
const MAX_PLUGIN_INDEXES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowFormat {
    /// `{ "columns": { ... }, "version": v, "updated_at": u }` for `StoreRowResult` RPC.
    Nested,
    /// `{ "<col>": ..., "_version": v, "_updated_at": u }` for flat table/widget row JSON.
    Flat,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
struct StoreEnsureTablesParams {
    tables: Vec<TableDecl>,
    #[serde(default)]
    file: Option<String>,
}

/// Converts a plugin-declared [`TableDecl`] (rejecting reserved core tables) into a validated
/// [`TableSpec`].
pub fn table_decl_to_spec(decl: &TableDecl) -> Result<TableSpec, String> {
    validate_sql_ident("table", &decl.name)?;
    if is_reserved_core_table(&decl.name) {
        return Err(format!("plugin cannot define reserved core table '{}'", decl.name));
    }
    system_table_decl_to_spec(decl)
}

/// Converts a host/system-owned [`TableDecl`] (never shadowing built-in graph/event tables) into
/// a validated [`TableSpec`].
pub fn system_table_decl_to_spec(decl: &TableDecl) -> Result<TableSpec, String> {
    validate_sql_ident("table", &decl.name)?;
    if is_builtin_store_table(&decl.name) || decl.name.eq_ignore_ascii_case("node_tags") {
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
            Ok(ColSpec {
                name: c.name.clone(),
                ty: parse_plugin_col_type(&c.ty)?,
                nullable: c.nullable,
            })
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

/// Ensures every non-reserved plugin table declared by `specs` on `store` (or its declared sibling).
pub fn ensure_plugin_tables(
    store: &dyn StoreBackend,
    specs: &[PluginSpec],
    require_table_cap: bool,
) -> Result<(), String> {
    for spec in specs {
        if require_table_cap && !spec.allowed.allows(Capability::Tables) {
            continue;
        }
        for decl in &spec.tables {
            if !is_reserved_core_table(&decl.name) {
                let spec_out = table_decl_to_spec(decl)?;
                match decl.file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(f) => match store.open_sibling(f)? {
                        Some(sib) => sib.ensure_table_spec(&spec_out)?,
                        None => store.ensure_table_spec(&spec_out)?,
                    },
                    None => store.ensure_table_spec(&spec_out)?,
                }
            }
        }
    }
    Ok(())
}

/// Projects a [`RowData`] into [`RowFormat::Nested`] or [`RowFormat::Flat`] JSON.
pub fn row_to_json(row: &RowData, format: RowFormat) -> Value {
    let mut cols = serde_json::Map::new();
    for (k, v) in &row.columns {
        let jv = match v {
            SqlVal::Null => Value::Null,
            SqlVal::Text(s) => Value::String(s.clone()),
            SqlVal::Int(i) => Value::Number((*i).into()),
            SqlVal::Real(f) => {
                serde_json::Number::from_f64(*f).map(Value::Number).unwrap_or(Value::Null)
            }
            SqlVal::Bool(b) => Value::Bool(*b),
            SqlVal::Blob(b) => Value::Array(b.iter().map(|x| Value::from(*x)).collect()),
            SqlVal::Json(val) => val.clone(),
        };
        cols.insert(k.clone(), jv);
    }
    match format {
        RowFormat::Nested => {
            let mut obj = serde_json::Map::new();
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

/// Narrow host-injected dispatcher for generic `store/*` reverse-RPC and dynamic `store/table_*`
/// calls on [`StorePluginBridge`], delegating to the host's concrete store RPC implementation
/// without linking `impromptu_store` into `impromptu_services`.
pub trait PluginBridgeRpcHost: Send + Sync {
    fn exec_bridge_rpc(
        &self,
        plugin: &str,
        resolver: Option<&dyn impromptu_core::state::TurnStoreResolver>,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError>;

    fn extract_table_and_write(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<(String, bool), RpcError>;

    /// Dispatches a dynamic `store/table_*` request returning nested `{key, columns, ...}` rows.
    fn exec_table_rpc(
        &self,
        actor: &str,
        decl: Option<&TableDecl>,
        access: Option<&TableAccessDecl>,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError>;
}

fn oop_col_decl(name: &str, ty: &str, nullable: bool) -> TableColDecl {
    TableColDecl { name: name.into(), ty: ty.into(), nullable }
}

/// Canonical `TableDecl` for the `"oop_widgets"` descriptor table published by OOP plugins and
/// consumed by `clients/web/`.
pub fn oop_widgets_table_decl() -> TableDecl {
    TableDecl {
        name: "oop_widgets".into(),
        primary_key: "id".into(),
        versioned: false,
        columns: vec![
            oop_col_decl("id", "text", false),
            oop_col_decl("plugin", "text", false),
            oop_col_decl("kind", "text", false),
            oop_col_decl("title", "text", false),
            oop_col_decl("mode", "text", false),
            oop_col_decl("entry", "text", true),
            oop_col_decl("url", "text", true),
            oop_col_decl("subscribes", "json", false),
        ],
        indexes: vec![TableIndexDecl {
            name: "idx_oop_widgets_plugin".into(),
            columns: vec!["plugin".into()],
            unique: false,
        }],
        file: None,
    }
}

/// Canonical `TableDecl` for the `"oop_layouts"` descriptor table published by OOP plugins and
/// consumed by `clients/web/`.
pub fn oop_layouts_table_decl() -> TableDecl {
    TableDecl {
        name: "oop_layouts".into(),
        primary_key: "id".into(),
        versioned: false,
        columns: vec![
            oop_col_decl("id", "text", false),
            oop_col_decl("plugin", "text", false),
            oop_col_decl("name", "text", false),
            oop_col_decl("path", "text", false),
        ],
        indexes: vec![TableIndexDecl {
            name: "idx_oop_layouts_plugin".into(),
            columns: vec!["plugin".into()],
            unique: false,
        }],
        file: None,
    }
}
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    canonical_caller_principal, is_builtin_store_table, is_human_principal, is_remote_store_target,
    is_store_principal, parse_plugin_col_type, validate_sql_ident, BridgeEnsureTableParams,
    BridgeReadParams, Caller, ColSpec, CommitError, CommitOp, Handle, IndexSpec, OrderBy,
    Precondition, RowData, SqlVal, StoreBackend, StoreBackendExt, StoreEvent, StoreNotification,
    StoreRead, StoreReadResult, StoreRecord, TableQuery, TableSchema, TableSpec, VersionedRow,
    BRIDGE_METHOD_STORE_ENSURE_TABLE, BRIDGE_METHOD_STORE_READ,
};
use impromptu_core::store_table;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

store_table! {
    /// Host plugin-registry record persisted in the `"plugins"` Store table.
    #[derive(serde::Serialize, serde::Deserialize)]
    pub struct PluginRecord {
        table: "plugins",
        pk: name,
        versioned: true,
        columns: {
            name: Text,
            path: Text,
            enabled: Bool,
            removed: Bool,
            source: Text,
            plugin_version: Option<Text>,
            description: Text,
            capabilities: Json,
            widgets_count: Int,
            layouts_count: Int,
            tools_count: Int,
            skills_count: Int,
            manifest_error: Option<Text>,
        },
        indexes: [idx_plugins_enabled(enabled, removed)],
    }
}

pub const PLUGINS_SCHEMA: TableSchema = <PluginRecord as StoreRecord>::SCHEMA;

impl PluginRecord {
    pub fn from_spec(spec: &PluginSpec, enabled: bool, removed: bool, source: &str) -> Self {
        let caps: Vec<String> = spec.allowed.0.iter().map(|c| c.as_str().to_string()).collect();
        Self {
            name: spec.name.clone(),
            path: spec.root_dir.display().to_string(),
            enabled,
            removed,
            source: source.to_string(),
            plugin_version: spec.version.clone(),
            description: String::new(),
            capabilities: json!(caps),
            widgets_count: spec.widgets.len() as i64,
            layouts_count: spec.layouts.len() as i64,
            tools_count: spec.tools.len() as i64,
            skills_count: (spec.skill_paths.len() + spec.skills.len()) as i64,
            manifest_error: None,
        }
    }
}

pub fn ensure_plugin_registry_tables(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_record_table::<PluginRecord>()
}

pub fn list_plugins(store: &dyn StoreBackend) -> Result<Vec<VersionedRow<PluginRecord>>, String> {
    ensure_plugin_registry_tables(store)?;
    store.table_query_versioned::<PluginRecord>(
        TableQuery::where_eq("removed", false).order_by(OrderBy::asc("name")),
    )
}

const MAX_SEED_CAS_ATTEMPTS: usize = 8;

pub fn seed_plugins_into_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    discovered: &[(PluginSpec, bool, String)],
) -> Result<(), String> {
    ensure_plugin_registry_tables(store)?;
    let existing_rows = store.table_query_versioned::<PluginRecord>(TableQuery::new())?;
    let mut by_name: BTreeMap<String, VersionedRow<PluginRecord>> =
        existing_rows.into_iter().map(|r| (r.name.clone(), r)).collect();
    let mut resolved_caller: Option<(String, Caller)> = None;
    for (spec, cfg_enabled, source) in discovered {
        let mut current = by_name.remove(&spec.name);
        for attempt in 0..MAX_SEED_CAS_ATTEMPTS {
            let (next, expected) = match current.as_ref() {
                Some(cur) => {
                    if cur.removed {
                        break;
                    }
                    let next_enabled = if source == "builtin" || cur.source == "builtin" {
                        *cfg_enabled
                    } else {
                        cur.enabled
                    };
                    let next = PluginRecord::from_spec(spec, next_enabled, false, &cur.source);
                    if next == cur.record {
                        break;
                    }
                    (next, cur.version)
                }
                None => (PluginRecord::from_spec(spec, *cfg_enabled, false, source), 0),
            };
            let (actor, commit_caller) = match resolved_caller.as_ref() {
                Some(pair) => pair,
                None => {
                    let actor = canonical_caller_principal(&caller.principal)?;
                    let commit_caller = Caller::raw(actor.clone());
                    resolved_caller.insert((actor, commit_caller))
                }
            };
            let pre = [Precondition::TableVersion {
                table: <PluginRecord as StoreRecord>::SCHEMA.name.into(),
                pk: next.primary_key_val(),
                expected,
            }];
            let op = CommitOp::table_put(actor, &next, false)?;
            match store.commit_as(commit_caller, &pre, &[op]) {
                Ok(res) => {
                    if let Some(row_res) = res.table_rows.first() {
                        current = Some(VersionedRow {
                            record: PluginRecord::from_row(&row_res.row)?,
                            version: row_res.row.version.unwrap_or(expected.saturating_add(1)),
                            updated_at: row_res.row.updated_at.unwrap_or(0),
                        });
                    }
                    break;
                }
                Err(CommitError::PreconditionFailed(msg)) => {
                    if attempt + 1 >= MAX_SEED_CAS_ATTEMPTS {
                        return Err(msg);
                    }
                    current = store.table_get_versioned::<PluginRecord>(spec.name.as_str())?;
                }
                Err(err) => return Err(String::from(err)),
            }
        }
        if let Some(row) = current {
            by_name.insert(spec.name.clone(), row);
        }
    }
    Ok(())
}

fn normalize_plugin_root(path: &Path) -> PathBuf {
    let dir = if path.file_name().is_some_and(|n| n == "plugin.toml") {
        path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(path)
    } else {
        path
    };
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// Returns `true` when a persisted `plugins` row is an active `source = "builtin"` entry no longer
/// shipped by the running host (absent from `discovered_names`, unregistered in the in-process
/// builtin registry, and not referenced by `builtin_roots`).
///
/// Always returns `false` when `builtin_roots` is empty so partial callers (such as hot-reload or
/// config-only seeding) never prune or hide host-managed builtin rows.
pub fn is_retired_builtin_record(
    rec: &PluginRecord,
    discovered_names: &BTreeSet<String>,
    builtin_roots: &[PathBuf],
) -> bool {
    if builtin_roots.is_empty()
        || rec.removed
        || rec.source != "builtin"
        || discovered_names.contains(&rec.name)
        || has_builtin_plugin(&rec.name)
    {
        return false;
    }
    let trimmed = rec.path.trim();
    if trimmed.is_empty() {
        return true;
    }
    let rec_root = normalize_plugin_root(Path::new(trimmed));
    !builtin_roots.iter().any(|root| normalize_plugin_root(root) == rec_root)
}

/// Deletes persisted `source = "builtin"` rows matched by [`is_retired_builtin_record`] via
/// CAS-guarded `table_delete` without writing a `removed = true` tombstone, so a future builtin
/// reusing the name can re-seed cleanly. Returns the number of rows deleted by this call.
pub fn prune_retired_builtin_plugins(
    store: &dyn StoreBackend,
    caller: &Caller,
    discovered: &[(PluginSpec, bool, String)],
    builtin_roots: &[PathBuf],
) -> Result<usize, String> {
    if builtin_roots.is_empty() {
        return Ok(0);
    }
    let discovered_names: BTreeSet<String> =
        discovered.iter().map(|(spec, _, _)| spec.name.clone()).collect();
    let rows = list_plugins(store)?;
    let mut pruned = 0usize;
    for row in rows {
        if !is_retired_builtin_record(&row.record, &discovered_names, builtin_roots) {
            continue;
        }
        match store.table_delete::<PluginRecord>(caller, row.name.as_str(), Some(row.version), false)
        {
            Ok(deleted) => pruned += usize::from(deleted),
            Err(err) => {
                if store.table_get_versioned::<PluginRecord>(row.name.as_str())?.is_some() {
                    return Err(err);
                }
            }
        }
    }
    Ok(pruned)
}

pub fn upsert_plugin_spec(
    store: &dyn StoreBackend,
    caller: &Caller,
    spec: &PluginSpec,
    source: &str,
) -> Result<VersionedRow<PluginRecord>, String> {
    ensure_plugin_registry_tables(store)?;
    let existing = store.table_get_versioned::<PluginRecord>(spec.name.as_str())?;
    let (expected_ver, effective_source) = match existing.as_ref() {
        Some(cur) => (
            cur.version,
            if cur.source == "config" || cur.source == "root" {
                cur.source.as_str()
            } else {
                source
            },
        ),
        None => (0, source),
    };
    let rec = PluginRecord::from_spec(spec, true, false, effective_source);
    store.table_put(caller, &rec, Some(expected_ver), false)
}

pub fn set_plugin_enabled(
    store: &dyn StoreBackend,
    caller: &Caller,
    name: &str,
    enabled: Option<bool>,
) -> Result<Option<VersionedRow<PluginRecord>>, String> {
    ensure_plugin_registry_tables(store)?;
    let Some(cur) = store.table_get_versioned::<PluginRecord>(name)? else {
        return Ok(None);
    };
    if cur.removed {
        return Ok(None);
    }
    let mut next = cur.record.clone();
    next.enabled = enabled.unwrap_or(!cur.enabled);
    let updated = store.table_put(caller, &next, Some(cur.version), false)?;
    Ok(Some(updated))
}

pub fn remove_plugin(store: &dyn StoreBackend, caller: &Caller, name: &str) -> Result<bool, String> {
    ensure_plugin_registry_tables(store)?;
    let Some(cur) = store.table_get_versioned::<PluginRecord>(name)? else {
        return Ok(false);
    };
    if cur.removed {
        return Ok(false);
    }
    if cur.source == "ui" {
        store.table_delete::<PluginRecord>(caller, name, Some(cur.version), false)?;
    } else {
        let mut next = cur.record.clone();
        next.removed = true;
        next.enabled = false;
        store.table_put(caller, &next, Some(cur.version), false)?;
    }
    Ok(true)
}

pub const PLUGIN_STATUS_EVENT_KIND: &str = "plugin.status";

pub fn plugin_host_lock_path(store: &dyn StoreBackend) -> Option<PathBuf> {
    store.path().map(|p| {
        let raw = p.to_string_lossy();
        if is_remote_store_target(&raw) {
            let tag = raw.replace(['/', ':'], "_");
            crate::local_io::config::state_dir().join(format!("remote_{tag}.plugin-host.lock"))
        } else {
            PathBuf::from(format!("{}.plugin-host.lock", p.display()))
        }
    })
}

pub fn emit_plugin_event(
    store: &dyn StoreBackend,
    plugin: &str,
    kind: &str,
    target: &str,
    payload: Value,
) -> Result<StoreEvent, String> {
    let actor = if plugin.trim().is_empty() {
        "plugin-host".to_string()
    } else {
        format!("plugin.{}", plugin.trim())
    };
    store.emit_event(&Caller::new(actor), kind, target, Some(payload))
}

pub fn emit_plugin_status_event(store: &dyn StoreBackend, status: Value) -> Result<StoreEvent, String> {
    store.emit_event(
        &Caller::new("plugin-host"),
        PLUGIN_STATUS_EVENT_KIND,
        "node:plugin_status",
        Some(status),
    )
}

pub fn is_plugins_table_notification(notif: &StoreNotification) -> bool {
    notif.matched_handles.iter().any(|h| match h {
        Handle::Node(id) => id == "plugins" || id.starts_with("plugins:"),
        _ => false,
    })
}

pub fn spawn_plugins_table_watcher(
    store: &dyn StoreBackend,
    wake: Arc<Notify>,
    stop: CancellationToken,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let mut sub = store.subscribe_all();
    Ok(tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                notif = sub.recv() => match notif {
                    Some(n) if is_plugins_table_notification(&n) => wake.notify_one(),
                    Some(_) => {}
                    None => break,
                }
            }
        }
    }))
}

pub fn publish_plugin_descriptors(
    store: &dyn StoreBackend,
    actor: &str,
    widgets: &[WidgetDescriptor],
    layouts: &[LayoutDescriptor],
) -> Result<(), String> {
    let mut ops = Vec::new();
    if !widgets.is_empty() {
        let spec = system_table_decl_to_spec(&oop_widgets_table_decl())?;
        store.ensure_table_spec(&spec)?;
        for w in widgets {
            let pk = format!("{}:{}", w.plugin, w.kind);
            let mode = serde_json::to_value(w.mode)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "spec".into());
            let mut values = BTreeMap::new();
            values.insert("id".into(), SqlVal::Text(pk.clone()));
            values.insert("plugin".into(), SqlVal::Text(w.plugin.clone()));
            values.insert("kind".into(), SqlVal::Text(w.kind.clone()));
            values.insert("title".into(), SqlVal::Text(w.title.clone()));
            values.insert("mode".into(), SqlVal::Text(mode));
            values.insert(
                "entry".into(),
                w.entry.as_deref().map(SqlVal::from).unwrap_or(SqlVal::Null),
            );
            values.insert("url".into(), w.url.as_deref().map(SqlVal::from).unwrap_or(SqlVal::Null));
            values.insert("subscribes".into(), SqlVal::Json(json!(w.subscribes)));
            ops.push(CommitOp::TablePut {
                table: spec.name.clone(),
                pk: SqlVal::Text(pk),
                values,
                actor: actor.to_string(),
                silent: true,
            });
        }
    }
    if !layouts.is_empty() {
        let spec = system_table_decl_to_spec(&oop_layouts_table_decl())?;
        store.ensure_table_spec(&spec)?;
        for l in layouts {
            let pk = format!("{}:{}", l.plugin, l.name);
            let mut values = BTreeMap::new();
            values.insert("id".into(), SqlVal::Text(pk.clone()));
            values.insert("plugin".into(), SqlVal::Text(l.plugin.clone()));
            values.insert("name".into(), SqlVal::Text(l.name.clone()));
            values.insert("path".into(), SqlVal::Text(l.path.clone()));
            ops.push(CommitOp::TablePut {
                table: spec.name.clone(),
                pk: SqlVal::Text(pk),
                values,
                actor: actor.to_string(),
                silent: true,
            });
        }
    }
    if !ops.is_empty() {
        let caller = if is_human_principal(actor) || is_store_principal(actor) {
            Caller::raw(actor.to_string())
        } else if !store.is_remote_rpc() {
            Caller::store()
        } else {
            Caller::human_owner()
        };
        for op in &mut ops {
            if let CommitOp::TablePut { actor: ref mut a, .. } = op {
                *a = caller.principal.clone();
            }
        }
        store.commit_as(&caller, &[], &ops).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn normalized_table_file(file: Option<&str>) -> Option<&str> {
    file.map(str::trim).filter(|s| !s.is_empty())
}

fn check_same_table_file(
    plugin: &str,
    table: &str,
    prev_f: Option<&str>,
    new_f: Option<&str>,
) -> Result<(), RpcError> {
    if prev_f == new_f {
        return Ok(());
    }
    Err(RpcError::new(
        RpcErrorCode::Forbidden,
        format!(
            "plugin '{plugin}' table '{table}' is already bound to file {prev_f:?}, cannot rebind to {new_f:?}"
        ),
    ))
}

/// Merges an ensured [`TableDecl`] into `prev` additively, preserving `prev`'s `name`, `file`,
/// `primary_key`, and existing column/index definitions while appending new columns and indexes
/// by name so a subset re-ensure never narrows cached schema metadata.
fn merge_table_decl_additive(prev: &mut TableDecl, next: &TableDecl) {
    prev.versioned |= next.versioned;
    for col in &next.columns {
        if !prev.columns.iter().any(|c| c.name == col.name) {
            prev.columns.push(col.clone());
        }
    }
    for idx in &next.indexes {
        if !prev.indexes.iter().any(|i| i.name == idx.name) {
            prev.indexes.push(idx.clone());
        }
    }
}

fn upsert_ensured_schema(
    schemas: &mut BTreeMap<(String, String), TableDecl>,
    plugin: &str,
    decl: &TableDecl,
) -> Result<(), RpcError> {
    let key = (plugin.to_string(), decl.name.clone());
    if let Some(prev) = schemas.get_mut(&key) {
        check_same_table_file(
            plugin,
            &decl.name,
            normalized_table_file(prev.file.as_deref()),
            normalized_table_file(decl.file.as_deref()),
        )?;
        merge_table_decl_additive(prev, decl);
    } else {
        schemas.insert(key, decl.clone());
    }
    Ok(())
}

/// Cache key scoping an ensured plugin table to `(plugin, file_key, table_name)` with the exact
/// last-ensured [`TableSpec`] stored as the map value so unchanged declarations stay zero-RPC
/// while any other plugin or modified schema re-authorizes without unbounded growth.
type EnsuredTableKey = (String, Option<String>, String);

#[derive(Default)]
pub struct StorePluginBridge {
    target: OnceLock<(Arc<dyn StoreBackend>, String)>,
    rpc_host: OnceLock<Arc<dyn PluginBridgeRpcHost>>,
    turn_resolver: OnceLock<Arc<dyn impromptu_core::state::TurnStoreResolver>>,
    schemas: Mutex<BTreeMap<(String, String), TableDecl>>,
    access: Mutex<BTreeMap<(String, String), TableAccessDecl>>,
    ensured_tables: Mutex<BTreeMap<EnsuredTableKey, TableSpec>>,
}

impl StorePluginBridge {
    pub fn with_rpc_host(host: Arc<dyn PluginBridgeRpcHost>) -> Self {
        let this = Self::default();
        let _ = this.rpc_host.set(host);
        this
    }

    pub fn attach(
        &self,
        store: impl Into<Arc<dyn StoreBackend>>,
        actor: &str,
        tables: &[(String, Vec<TableDecl>)],
        widgets: &[WidgetDescriptor],
        layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        // Drain pre-attach staged declarations atomically with the first `target.set` so no
        // un-ensured entry is ever visible to concurrent `call_rpc` or retained after `attach`,
        // while repeat attaches keep previously ensured `schemas` file bindings intact.
        let staged = {
            let mut schemas = lock_or_recover(&self.schemas);
            if self.target.set((store.into(), actor.to_string())).is_ok() {
                std::mem::take(&mut *schemas)
            } else {
                BTreeMap::new()
            }
        };
        for (plugin, decls) in tables {
            for t in decls {
                if let Some(prev) = staged.get(&(plugin.clone(), t.name.clone())) {
                    check_same_table_file(
                        plugin,
                        &t.name,
                        normalized_table_file(prev.file.as_deref()),
                        normalized_table_file(t.file.as_deref()),
                    )
                    .map_err(|e| e.message)?;
                }
            }
            self.ensure_tables(plugin, decls)?;
        }
        if !widgets.is_empty() || !layouts.is_empty() {
            self.publish_descriptors("agent", widgets, layouts)?;
        }
        Ok(())
    }

    /// Attaches the host-side [`PluginBridgeRpcHost`] dispatching generic `store/*` reverse-RPC
    /// and dynamic `store/table_*` requests. Fails closed if omitted when those RPCs are invoked.
    pub fn attach_rpc_host(&self, host: Arc<dyn PluginBridgeRpcHost>) {
        let _ = self.rpc_host.set(host);
    }

    pub fn attach_table_access(&self, plugin: &str, access: &[TableAccessDecl]) {
        let mut map = lock_or_recover(&self.access);
        for a in access {
            map.insert((plugin.to_string(), a.name.clone()), a.clone());
        }
    }

    /// Attaches an optional host-side [`impromptu_core::state::TurnStoreResolver`] used when a
    /// reverse-RPC Store bridge request carries an explicit `store` alias.
    pub fn attach_turn_store_resolver(
        &self,
        resolver: Arc<dyn impromptu_core::state::TurnStoreResolver>,
    ) {
        let _ = self.turn_resolver.set(resolver);
    }

    fn require_rpc_host(&self) -> Result<&Arc<dyn PluginBridgeRpcHost>, RpcError> {
        self.rpc_host.get().ok_or_else(|| {
            RpcError::new(
                RpcErrorCode::InternalError,
                "PluginBridgeRpcHost is not configured on StorePluginBridge",
            )
        })
    }

    fn ensure_tables_inner(
        &self,
        plugin: &str,
        tables: &[TableDecl],
        use_cache: bool,
    ) -> Result<(), RpcError> {
        if tables.len() > MAX_PLUGIN_TABLES {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                format!("plugin '{plugin}' declares more than {MAX_PLUGIN_TABLES} tables"),
            ));
        }
        let mut batch_files: BTreeMap<&str, Option<&str>> = BTreeMap::new();
        for t in tables {
            let low = t.name.trim().to_ascii_lowercase();
            if is_reserved_core_table(&low) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("plugin '{plugin}' cannot declare reserved Store table '{}'", t.name),
                ));
            }
            let new_f = normalized_table_file(t.file.as_deref());
            if let Some(&prev_f) = batch_files.get(t.name.as_str()) {
                check_same_table_file(plugin, &t.name, prev_f, new_f)?;
            } else {
                batch_files.insert(t.name.as_str(), new_f);
            }
        }
        {
            let mut map = lock_or_recover(&self.schemas);
            for t in tables {
                if let Some(prev) = map.get(&(plugin.to_string(), t.name.clone())) {
                    check_same_table_file(
                        plugin,
                        &t.name,
                        normalized_table_file(prev.file.as_deref()),
                        normalized_table_file(t.file.as_deref()),
                    )?;
                }
            }
            if self.target.get().is_none() {
                for t in tables {
                    map.entry((plugin.to_string(), t.name.clone())).or_insert_with(|| t.clone());
                }
                return Ok(());
            }
        }
        let scope_bound = self.target.get().is_some_and(|(store, _)| store.is_scope_bound());
        let rpc_host = self.require_rpc_host()?;
        for t in tables {
            let file_key = normalized_table_file(t.file.as_deref()).map(str::to_string);
            // A scope-bound Store never opens a sibling database, whose rows carry no scope. Skip
            // the table instead of failing the session: the Store still refuses every later read
            // or write of it.
            if scope_bound && file_key.is_some() {
                continue;
            }
            let cache_key = (plugin.to_string(), file_key.clone(), t.name.clone());
            let spec = table_decl_to_spec(t)
                .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
            if use_cache {
                // Lock `schemas` before `ensured_tables` consistently to avoid lock-order inversion.
                let mut schemas = lock_or_recover(&self.schemas);
                let ensured = lock_or_recover(&self.ensured_tables);
                if ensured.get(&cache_key) == Some(&spec) {
                    upsert_ensured_schema(&mut schemas, plugin, t)?;
                    continue;
                }
            }
            let params = serde_json::to_value(BridgeEnsureTableParams {
                store: None,
                file: file_key.clone(),
                spec: spec.clone(),
            })
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
            if let Err(err) = rpc_host.exec_bridge_rpc(
                plugin,
                None,
                BRIDGE_METHOD_STORE_ENSURE_TABLE,
                params,
            ) {
                let mut schemas = lock_or_recover(&self.schemas);
                let mut ensured = lock_or_recover(&self.ensured_tables);
                if err.code == RpcErrorCode::Forbidden.code() {
                    ensured.remove(&cache_key);
                    let schema_key = (plugin.to_string(), t.name.clone());
                    if schemas.get(&schema_key).is_some_and(|prev| {
                        normalized_table_file(prev.file.as_deref()) == file_key.as_deref()
                    }) {
                        schemas.remove(&schema_key);
                    }
                } else if ensured.get(&cache_key) == Some(&spec) {
                    // Once attached, `schemas` holds only previously ensured declarations, so
                    // keep its file binding across non-Forbidden errors and clear only the cache.
                    ensured.remove(&cache_key);
                }
                return Err(err);
            }
            let mut schemas = lock_or_recover(&self.schemas);
            let mut ensured = lock_or_recover(&self.ensured_tables);
            upsert_ensured_schema(&mut schemas, plugin, t)?;
            ensured.insert(cache_key, spec);
        }
        Ok(())
    }
}

impl PluginStoreBridge for StorePluginBridge {
    fn ensure_tables(&self, plugin: &str, tables: &[TableDecl]) -> Result<(), String> {
        self.ensure_tables_inner(plugin, tables, true).map_err(|e| e.message)
    }

    fn call_rpc(&self, plugin: &str, method: &str, params: Value) -> Result<Value, RpcError> {
        let Some((_, actor)) = self.target.get() else {
            return Err(RpcError::new(RpcErrorCode::InternalError, "Store is not configured"));
        };
        if method == impromptu_core::plugin::METHOD_STATE_GET {
            let id = params
                .get("key")
                .and_then(Value::as_str)
                .and_then(|k| k.trim().strip_prefix("node:"))
                .map(str::trim)
                .filter(|id| !id.is_empty() && !id.starts_with("state:"))
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::InvalidParams,
                        "expected non-state 'node:<id>' key",
                    )
                })?;
            let rpc_host = self.require_rpc_host()?;
            let req = serde_json::to_value(BridgeReadParams {
                store: None,
                file: None,
                req: StoreRead::Node { id: id.to_string() },
            })
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
            let raw = rpc_host.exec_bridge_rpc(plugin, None, BRIDGE_METHOD_STORE_READ, req)?;
            let res: StoreReadResult = serde_json::from_value(raw)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
            return match res {
                StoreReadResult::Node(Some(n)) if !n.deleted => serde_json::to_value(n)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string())),
                StoreReadResult::Node(_) => Ok(Value::Null),
                _ => Err(RpcError::new(
                    RpcErrorCode::InternalError,
                    "unexpected StoreReadResult variant for state/get",
                )),
            };
        }
        if method == METHOD_STORE_ENSURE_TABLES {
            let mut req: StoreEnsureTablesParams = serde_json::from_value(params)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
            let req_file = normalized_table_file(req.file.as_deref()).map(str::to_string);
            {
                let schemas = lock_or_recover(&self.schemas);
                for t in &mut req.tables {
                    let t_file = normalized_table_file(t.file.as_deref());
                    if let Some(decl) = schemas.get(&(plugin.to_string(), t.name.clone())) {
                        let decl_file = normalized_table_file(decl.file.as_deref());
                        for f in [req_file.as_deref(), t_file].into_iter().flatten() {
                            if Some(f) != decl_file {
                                return Err(RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    format!(
                                        "plugin '{plugin}': table '{}' is bound to file {:?}, not '{f}'",
                                        t.name, decl_file
                                    ),
                                ));
                            }
                        }
                        t.file = decl.file.clone();
                    } else if let Some(bad_f) = req_file.as_deref().or(t_file) {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!(
                                "plugin '{plugin}': undeclared table '{}' cannot target sibling file '{bad_f}'",
                                t.name
                            ),
                        ));
                    }
                }
            }
            self.ensure_tables_inner(plugin, &req.tables, false)?;
            return Ok(json!({ "ok": true }));
        }
        let rpc_host = self.require_rpc_host()?;
        if is_store_bridge_method(method) {
            return rpc_host.exec_bridge_rpc(
                plugin,
                self.turn_resolver.get().map(Arc::as_ref),
                method,
                params,
            );
        }
        let (table, _) = rpc_host.extract_table_and_write(method, &params)?;
        let decl =
            lock_or_recover(&self.schemas).get(&(plugin.to_string(), table.clone())).cloned();
        let access = lock_or_recover(&self.access).get(&(plugin.to_string(), table)).cloned();
        rpc_host.exec_table_rpc(actor, decl.as_ref(), access.as_ref(), method, params)
    }

    fn publish_descriptors(
        &self,
        _plugin: &str,
        widgets: &[WidgetDescriptor],
        layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        let Some((store, actor)) = self.target.get() else {
            return Ok(());
        };
        publish_plugin_descriptors(store.as_ref(), actor, widgets, layouts)
    }
}

/// Zero-SQLite OOP Store bridge alias for [`StorePluginBridge`].
pub type RpcPluginStoreBridge = StorePluginBridge;

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::Store;

    struct TestBridgeRpcHost(impromptu_store::Store);

    impl PluginBridgeRpcHost for TestBridgeRpcHost {
        fn exec_bridge_rpc(
            &self,
            plugin: &str,
            resolver: Option<&dyn impromptu_core::state::TurnStoreResolver>,
            method: &str,
            params: Value,
        ) -> Result<Value, RpcError> {
            impromptu_store::plugin_bridge::exec_store_bridge_rpc(
                &self.0, plugin, resolver, method, params,
            )
        }

        fn extract_table_and_write(
            &self,
            method: &str,
            params: &Value,
        ) -> Result<(String, bool), RpcError> {
            impromptu_store::plugin_bridge::extract_store_table_and_write(method, params)
        }

        fn exec_table_rpc(
            &self,
            actor: &str,
            decl: Option<&TableDecl>,
            access: Option<&TableAccessDecl>,
            method: &str,
            params: Value,
        ) -> Result<Value, RpcError> {
            impromptu_store::plugin_bridge::exec_store_table_rpc(
                &self.0,
                actor,
                decl,
                access,
                method,
                params,
                impromptu_store::plugin_bridge::RowFormat::Nested,
            )
        }
    }

    fn bridge_with_store(store: &impromptu_store::Store) -> StorePluginBridge {
        StorePluginBridge::with_rpc_host(Arc::new(TestBridgeRpcHost(store.clone())))
    }
    use impromptu_core::plugin::{
        LayoutDescriptor,
        PluginSpec,
        PluginStoreBridge,
        TableColDecl,
        TableDecl,
        TableIndexDecl,
        WidgetDescriptor,
        WidgetMode,
    };
    use impromptu_store::rpc::{
        METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PATCH,
        METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY,
    };
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_core::state::{Caller, TableQuery};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    fn sample_decl(name: &str) -> TableDecl {
        TableDecl {
            name: name.into(),
            primary_key: "id".into(),
            versioned: true,
            columns: vec![
                TableColDecl { name: "id".into(), ty: "text".into(), nullable: false },
                TableColDecl { name: "slug".into(), ty: "string".into(), nullable: false },
                TableColDecl { name: "meta".into(), ty: "json".into(), nullable: true },
            ],
            indexes: vec![TableIndexDecl {
                name: format!("idx_{name}_slug"),
                columns: vec!["slug".into()],
                unique: true,
            }],
            file: None,
        }
    }

    #[test]
    fn ensure_tables_uses_table_spec_and_roundtrips_rpc() {
        let store = impromptu_store::in_memory_store();
        let slot = bridge_with_store(&store);
        let decl = sample_decl("dyn_items");
        slot.attach(&store, "agent-1", &[("p1".into(), vec![decl])], &[], &[]).unwrap();

        let put_res = slot
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_PUT,
                json!({
                    "table": "dyn_items",
                    "pk": "1",
                    "row": {"id": "1", "slug": "one", "meta": {"a": 1}},
                }),
            )
            .unwrap();
        assert_eq!(put_res["row"]["version"], json!(1));

        let get_res = slot
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_GET,
                json!({
                    "table": "dyn_items",
                    "pk": "1",
                }),
            )
            .unwrap();
        assert_eq!(get_res["row"]["columns"]["slug"], json!("one"));

        let bad_ver = slot.call_rpc(
            "p1",
            METHOD_STORE_TABLE_PATCH,
            json!({
                "table": "dyn_items",
                "pk": "1",
                "fields": {"slug": "two"},
                "expected_version": 99,
            }),
        );
        assert!(bad_ver.is_err());
        assert_eq!(bad_ver.unwrap_err().code, RpcErrorCode::PreconditionFailed.code());
    }

    fn sample_spec(name: &str, path: &str, version: Option<&str>) -> PluginSpec {
        PluginSpec {
            name: name.into(),
            version: version.map(str::to_string),
            rpc_version: impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
            contracts: BTreeMap::new(),
            root_dir: std::path::PathBuf::from(path),
            cmd: Vec::new(),
            cwd: std::path::PathBuf::from(path),
            env: BTreeMap::new(),
            handshake: None,
            handshake_timeout_ms: None,
            allowed: impromptu_core::plugin::CapabilitySet::default(),
            allow_in_subagent: false,
            emit_allow: Vec::new(),
            tables_allow: Vec::new(),
            read_tables: Vec::new(),
            write_tables: Vec::new(),
            tools: Vec::new(),
            callbacks: Vec::new(),
            skill_paths: Vec::new(),
            skills: Vec::new(),
            widgets: Vec::new(),
            layouts: Vec::new(),
            tables: Vec::new(),
            table_access: Vec::new(),
            ..Default::default()
        }
    }

    #[test]
    fn plugins_table_seed_toggle_remove_is_idempotent() {
        let store = impromptu_store::in_memory_store();
        store.seed_owner("human:owner").unwrap();
        let caller = Caller::new("human:owner");
        let cfg_spec = sample_spec("alpha", "/tmp/alpha", Some("1.0"));
        let ui_spec = sample_spec("beta", "/tmp/beta", None);
        seed_plugins_into_store(&store, &caller, &[(cfg_spec.clone(), true, "config".into())])
            .unwrap();
        upsert_plugin_spec(&store, &caller, &ui_spec, "ui").unwrap();

        let toggled = set_plugin_enabled(&store, &caller, "alpha", Some(false)).unwrap().unwrap();
        assert!(!toggled.enabled);
        assert!(remove_plugin(&store, &caller, "beta").unwrap());

        // Re-seeding config preserves toggled `enabled = false` and does not duplicate.
        seed_plugins_into_store(&store, &caller, &[(cfg_spec.clone(), true, "config".into())])
            .unwrap();
        let list = list_plugins(&store).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "alpha");
        assert!(!list[0].enabled);

        // Removing a config-seeded plugin writes a tombstone so re-seeding won't resurrect it.
        assert!(remove_plugin(&store, &caller, "alpha").unwrap());
        seed_plugins_into_store(&store, &caller, &[(cfg_spec, true, "config".into())]).unwrap();
        assert!(list_plugins(&store).unwrap().is_empty());
    }

    #[test]
    fn seed_plugins_propagates_config_disable_for_builtin_and_user_plugins() {
        let store = impromptu_store::in_memory_store();
        store.seed_owner("human:owner").unwrap();
        let caller = Caller::new("human:owner");
        let builtin_spec = sample_spec("tags", "/tmp/tags", Some("0.1.0"));
        let user_spec = sample_spec("custom", "/tmp/custom", Some("0.1.0"));

        seed_plugins_into_store(
            &store,
            &caller,
            &[
                (builtin_spec.clone(), true, "builtin".into()),
                (user_spec.clone(), true, "config".into()),
            ],
        )
        .unwrap();
        assert!(list_plugins(&store).unwrap().iter().all(|r| r.enabled));

        // Builtin config `enabled = false` propagates into Store, while user plugin Store
        // `cur.enabled` is preserved so removing the config override restores it cleanly.
        seed_plugins_into_store(
            &store,
            &caller,
            &[
                (builtin_spec.clone(), false, "builtin".into()),
                (user_spec.clone(), false, "config".into()),
            ],
        )
        .unwrap();
        let rows = list_plugins(&store).unwrap();
        assert!(!rows.iter().find(|r| r.name == "tags").unwrap().enabled);
        assert!(rows.iter().find(|r| r.name == "custom").unwrap().enabled);

        // Re-enabling builtin in config re-enables it in Store (config is authoritative).
        seed_plugins_into_store(&store, &caller, &[(builtin_spec, true, "builtin".into())])
            .unwrap();
        let rows = list_plugins(&store).unwrap();
        assert!(rows.iter().find(|r| r.name == "tags").unwrap().enabled);
    }

    #[test]
    fn prune_retired_builtin_plugins_removes_only_unshipped_builtins_without_tombstone() {
        const INPROC_NAME: &str = "inproc_prune_keep_test";
        impromptu_core::plugin::register_builtin_plugin(
            impromptu_core::plugin::BuiltinEntry::new(
                INPROC_NAME,
                "impromptu-inproc-prune-keep-test",
                Some("name = \"inproc_prune_keep_test\"\nversion = \"0.1.0\"\nrpc_version = 1\n"),
                |_launch, _r, _w| async { Ok(()) },
            ),
        );

        let tmp = tempfile::tempdir().unwrap();
        let mk_dir = |name: &str| {
            let d = tmp.path().join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("plugin.toml"), format!("name = \"{name}\"\n")).unwrap();
            d
        };
        let active_dir = mk_dir("active_builtin");
        let disabled_dir = mk_dir("disabled_builtin");
        let broken_dir = mk_dir("broken_builtin");
        let retired_dir = mk_dir("retired_tags");
        let inproc_dir = mk_dir(INPROC_NAME);
        let tombstoned_dir = mk_dir("tombstoned_builtin");
        let cfg_dir = mk_dir("cfg_plugin");
        let root_dir = mk_dir("root_plugin");
        let ui_dir = mk_dir("ui_plugin");

        let active = sample_spec("active_builtin", &active_dir.to_string_lossy(), Some("0.1.0"));
        let disabled =
            sample_spec("disabled_builtin", &disabled_dir.to_string_lossy(), Some("0.1.0"));
        let broken = sample_spec("broken_builtin", &broken_dir.to_string_lossy(), Some("0.1.0"));
        let retired = sample_spec("retired_tags", &retired_dir.to_string_lossy(), Some("0.1.0"));
        let retired_empty = sample_spec("retired_empty_builtin", "", Some("0.1.0"));
        let inproc = sample_spec(INPROC_NAME, &inproc_dir.to_string_lossy(), Some("0.1.0"));
        let tombstoned =
            sample_spec("tombstoned_builtin", &tombstoned_dir.to_string_lossy(), Some("0.1.0"));
        let cfg_plug = sample_spec("cfg_plugin", &cfg_dir.to_string_lossy(), Some("0.1.0"));
        let root_plug = sample_spec("root_plugin", &root_dir.to_string_lossy(), Some("0.1.0"));
        let ui_plug = sample_spec("ui_plugin", &ui_dir.to_string_lossy(), Some("0.1.0"));

        let store = impromptu_store::in_memory_store();
        store.seed_owner("human:owner").unwrap();
        let caller = Caller::new("human:owner");
        seed_plugins_into_store(
            &store,
            &caller,
            &[
                (active.clone(), true, "builtin".into()),
                (disabled.clone(), false, "builtin".into()),
                (broken, true, "builtin".into()),
                (retired.clone(), true, "builtin".into()),
                (retired_empty, true, "builtin".into()),
                (inproc, false, "builtin".into()),
                (tombstoned, true, "builtin".into()),
                (cfg_plug, true, "config".into()),
                (root_plug, true, "root".into()),
                (ui_plug, true, "ui".into()),
            ],
        )
        .unwrap();
        assert!(remove_plugin(&store, &caller, "tombstoned_builtin").unwrap());

        let discovered = vec![
            (active, true, "builtin".into()),
            (disabled, false, "builtin".into()),
        ];

        // Empty builtin_roots (partial/hot-reload seeding) must never prune.
        assert_eq!(prune_retired_builtin_plugins(&store, &caller, &discovered, &[]).unwrap(), 0);
        assert_eq!(list_plugins(&store).unwrap().len(), 9);

        // Full builtin_roots prunes only retired builtins (both stale disk path & empty path).
        // `broken_builtin` is passed as `.../plugin.toml` to verify manifest-file normalization.
        let builtin_roots = vec![
            active_dir,
            disabled_dir,
            broken_dir.join("plugin.toml"),
        ];
        assert_eq!(
            prune_retired_builtin_plugins(&store, &caller, &discovered, &builtin_roots).unwrap(),
            2
        );
        // Idempotent second call deletes nothing.
        assert_eq!(
            prune_retired_builtin_plugins(&store, &caller, &discovered, &builtin_roots).unwrap(),
            0
        );

        let remaining: Vec<String> =
            list_plugins(&store).unwrap().into_iter().map(|r| r.name.clone()).collect();
        assert_eq!(
            remaining,
            vec![
                "active_builtin",
                "broken_builtin",
                "cfg_plugin",
                "disabled_builtin",
                INPROC_NAME,
                "root_plugin",
                "ui_plugin",
            ]
        );
        // Explicit `removed = true` tombstone stays intact, while pruned rows leave no tombstone.
        assert!(store
            .table_get_versioned::<PluginRecord>("tombstoned_builtin")
            .unwrap()
            .is_some_and(|r| r.removed));
        assert!(store.table_get_versioned::<PluginRecord>("retired_tags").unwrap().is_none());
        assert!(store
            .table_get_versioned::<PluginRecord>("retired_empty_builtin")
            .unwrap()
            .is_none());

        // Re-introducing a previously pruned builtin name re-seeds cleanly.
        seed_plugins_into_store(&store, &caller, &[(retired, true, "builtin".into())]).unwrap();
        assert!(list_plugins(&store).unwrap().iter().any(|r| r.name == "retired_tags" && r.enabled));
    }

    #[tokio::test]
    async fn plugin_host_helpers_lock_path_emit_and_watcher() {
        let store = impromptu_store::in_memory_store();
        store.seed_owner("human:owner").unwrap();
        assert_eq!(plugin_host_lock_path(&store), None);

        let wake = Arc::new(Notify::new());
        let stop = CancellationToken::new();
        let watcher = spawn_plugins_table_watcher(&store, wake.clone(), stop.clone()).unwrap();

        // Status event should not re-trigger plugins table watcher, while plugin table put should.
        emit_plugin_status_event(&store, json!({"name": "p1", "state": "running"})).unwrap();
        emit_plugin_event(&store, "p1", "plugin.tick", "human", json!({"ok": true})).unwrap();

        let spec = sample_spec("p1", "/tmp/p1", Some("1.0"));
        let notified = wake.notified();
        tokio::pin!(notified);
        upsert_plugin_spec(&store, &Caller::new("human:owner"), &spec, "ui").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), notified).await.unwrap();

        let evs = store.events_since(0, None).unwrap();
        assert!(evs.iter().any(|e| e.kind == PLUGIN_STATUS_EVENT_KIND));
        assert!(evs.iter().any(|e| e.kind == "plugin.tick" && e.actor == "agent:plugin.p1"));

        stop.cancel();
        let _ = watcher.await;
    }

    #[test]
    fn rpc_plugin_store_bridge_filtered_query_flat_delete_and_publish_descriptors() {
        let store = impromptu_store::in_memory_store();
        store.seed_owner("human:owner").unwrap();
        let decl = TableDecl {
            name: "items".into(),
            primary_key: "id".into(),
            columns: vec![
                TableColDecl { name: "id".into(), ty: "text".into(), nullable: false },
                TableColDecl { name: "group".into(), ty: "text".into(), nullable: false },
                TableColDecl { name: "score".into(), ty: "int".into(), nullable: false },
            ],
            indexes: Vec::new(),
            versioned: true,
            file: None,
        };
        let bridge = bridge_with_store(&store);
        bridge
            .attach(&store, "tester", &[("demo".into(), vec![decl])], &[], &[])
            .unwrap();

        for (id, group, score) in [
            ("a", "g1", 10),
            ("b", "g1", 30),
            ("c", "g1", 20),
            ("d", "g2", 99),
        ] {
            bridge
                .call_rpc(
                    "demo",
                    METHOD_STORE_TABLE_PUT,
                    json!({ "table": "items", "row": { "id": id, "group": group, "score": score } }),
                )
                .unwrap();
        }

        // Query with limit + flat format returns bounded flat rows.
        let qres = bridge
            .call_rpc(
                "demo",
                METHOD_STORE_TABLE_QUERY,
                json!({
                    "table": "items",
                    "limit": 2,
                    "format": "flat",
                }),
            )
            .unwrap();
        let rows = qres.as_array().expect("flat query returns JSON array");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.get("id").is_some() && r.get("score").is_some()));

        // Flat delete must return `false` on a missing key and `true` on an existing key.
        let del_missing = bridge
            .call_rpc(
                "demo",
                METHOD_STORE_TABLE_DELETE,
                json!({ "table": "items", "pk": "does-not-exist", "format": "flat" }),
            )
            .unwrap();
        assert_eq!(del_missing, json!(false));
        let del_existing = bridge
            .call_rpc(
                "demo",
                METHOD_STORE_TABLE_DELETE,
                json!({ "table": "items", "pk": "a", "format": "flat" }),
            )
            .unwrap();
        assert_eq!(del_existing, json!(true));

        // `publish_descriptors` must persist `oop_widgets` and `oop_layouts` rows into Store.
        let widgets = vec![WidgetDescriptor {
            plugin: "demo".into(),
            kind: "demo-card".into(),
            title: "Demo Card".into(),
            mode: WidgetMode::Module,
            entry: Some("card.js".into()),
            url: None,
            spec: None,
            subscribes: Vec::new(),
            tables: vec!["items".into()],
        }];
        let layouts = vec![LayoutDescriptor {
            plugin: "demo".into(),
            name: "home".into(),
            path: "layouts/home.json".into(),
        }];
        bridge.publish_descriptors("demo", &widgets, &layouts).unwrap();
        assert_eq!(
            store.raw_table_query("oop_widgets", TableQuery::default()).unwrap().len(),
            1
        );
        assert_eq!(
            store.raw_table_query("oop_layouts", TableQuery::default()).unwrap().len(),
            1
        );

        // Reserved core tables must be blocked in `call_rpc` as well.
        assert!(bridge
            .call_rpc(
                "demo",
                METHOD_STORE_TABLE_PUT,
                json!({ "table": "nodes", "row": { "id": "x" } }),
            )
            .is_err());
    }

    #[test]
    fn strict_manifest_file_binding_rejects_arbitrary_params_file() {
        use impromptu_core::plugin::{TableAccess, TableAccessDecl};

        let store = impromptu_store::in_memory_store();
        let primary_decl = sample_decl("primary_items");
        let sib_decl = TableDecl {
            file: Some("telemetry.db".into()),
            ..sample_decl("sib_items")
        };
        let bridge = bridge_with_store(&store);
        bridge
            .attach(
                &store,
                "tester",
                &[("demo".into(), vec![primary_decl.clone(), sib_decl.clone()])],
                &[],
                &[],
            )
            .unwrap();
        bridge.attach_table_access(
            "demo",
            &[
                TableAccessDecl { name: "shared_primary".into(), access: TableAccess::Read, file: None },
                TableAccessDecl {
                    name: "shared_sib".into(),
                    access: TableAccess::Read,
                    file: Some("telemetry.db".into()),
                },
            ],
        );

        // Primary-bound owned table MUST reject arbitrary `params.file`.
        for (method, params) in [
            (
                METHOD_STORE_TABLE_QUERY,
                json!({ "table": "primary_items", "file": "evil.db" }),
            ),
            (
                METHOD_STORE_TABLE_GET,
                json!({ "table": "primary_items", "pk": "k1", "file": "telemetry.db" }),
            ),
            (
                METHOD_STORE_TABLE_PUT,
                json!({ "table": "primary_items", "row": { "id": "1", "slug": "s1" }, "file": "evil.db" }),
            ),
            (
                METHOD_STORE_ENSURE_TABLES,
                json!({ "file": "evil.db", "tables": [primary_decl.clone()] }),
            ),
            (
                METHOD_STORE_ENSURE_TABLES,
                json!({
                    "tables": [TableDecl { file: Some("evil.db".into()), ..primary_decl.clone() }]
                }),
            ),
            (
                METHOD_STORE_TABLE_QUERY,
                json!({ "table": "shared_primary", "file": "evil.db" }),
            ),
            (
                METHOD_STORE_TABLE_QUERY,
                json!({ "table": "shared_sib", "file": "evil.db" }),
            ),
        ] {
            let err = bridge.call_rpc("demo", method, params).unwrap_err();
            assert_eq!(
                err.code,
                RpcErrorCode::Forbidden.code(),
                "expected Forbidden for {method}, got {err:?}"
            );
        }

        // Matching sibling file works when specified or omitted.
        assert!(bridge
            .call_rpc(
                "demo",
                METHOD_STORE_TABLE_PUT,
                json!({
                    "table": "sib_items",
                    "row": { "id": "1", "slug": "sib" },
                    "file": "telemetry.db"
                }),
            )
            .is_ok());
        assert!(bridge
            .call_rpc("demo", METHOD_STORE_TABLE_QUERY, json!({ "table": "sib_items" }))
            .is_ok());
        let wrong_sib = bridge
            .call_rpc(
                "demo",
                METHOD_STORE_TABLE_QUERY,
                json!({ "table": "sib_items", "file": "other.db" }),
            )
            .unwrap_err();
        assert_eq!(wrong_sib.code, RpcErrorCode::Forbidden.code());
    }

    type CommitHook = Box<
        dyn Fn(
                &dyn impromptu_core::state::StoreBackend,
                &str,
                &[impromptu_core::state::Precondition],
                &[CommitOp],
            ) -> Option<Result<impromptu_core::state::CommitResult, impromptu_core::state::CommitError>>
            + Send
            + Sync,
    >;

    struct SeedCasProbeBackend {
        inner: Arc<dyn impromptu_core::state::StoreBackend>,
        commits: std::sync::atomic::AtomicUsize,
        table_gets: std::sync::atomic::AtomicUsize,
        commit_callers: Mutex<Vec<String>>,
        on_commit: Mutex<Option<CommitHook>>,
    }

    impl SeedCasProbeBackend {
        fn new(base: &Store, on_commit: CommitHook) -> Arc<Self> {
            Arc::new(Self {
                inner: Arc::clone(base.backend()),
                commits: std::sync::atomic::AtomicUsize::new(0),
                table_gets: std::sync::atomic::AtomicUsize::new(0),
                commit_callers: Mutex::new(Vec::new()),
                on_commit: Mutex::new(Some(on_commit)),
            })
        }

        fn commits(&self) -> usize {
            self.commits.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn table_gets(&self) -> usize {
            self.table_gets.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl impromptu_core::state::StoreBackend for SeedCasProbeBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(
            &self,
            spec: &impromptu_core::state::TableSpec,
        ) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            pre: &[impromptu_core::state::Precondition],
            ops: &[CommitOp],
        ) -> Result<impromptu_core::state::CommitResult, impromptu_core::state::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[impromptu_core::state::Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<impromptu_core::state::CommitResult, impromptu_core::state::CommitError> {
            self.commits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.commit_callers.lock().unwrap().push(caller.to_string());
            let hook_res = {
                let guard = self.on_commit.lock().unwrap();
                guard.as_ref().and_then(|f| f(self.inner.as_ref(), caller, pre, ops))
            };
            if let Some(res) = hook_res {
                return res;
            }
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }
        fn read(
            &self,
            req: impromptu_core::state::StoreRead,
        ) -> Result<impromptu_core::state::StoreReadResult, String> {
            if matches!(
                req,
                impromptu_core::state::StoreRead::TableGet { ref table, .. } if table == "plugins"
            ) {
                self.table_gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            self.inner.read(req)
        }
        fn subscribe(&self, handles: &[Handle]) -> impromptu_core::state::StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> impromptu_core::state::StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            self.inner.path()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    #[test]
    fn seed_plugins_retries_concurrent_identical_update_and_insert_without_extra_write() {
        let caller = Caller::new("human:owner");

        // Case 1: Concurrent identical update (v1 -> v2) becomes a 0-write no-op on retry.
        let base_upd = impromptu_store::in_memory_store();
        base_upd.seed_owner("human:owner").unwrap();
        let spec_v1 = sample_spec("aux-oop", "/tmp/aux-oop", Some("1.0"));
        seed_plugins_into_store(&base_upd, &caller, &[(spec_v1, true, "config".into())]).unwrap();

        let mut spec_v2 = sample_spec("aux-oop", "/tmp/aux-oop", Some("2.0"));
        spec_v2.allowed.0.insert(impromptu_core::plugin::Capability::Widgets);
        let concurrent_rec = PluginRecord::from_spec(&spec_v2, true, false, "config");
        let injected = std::sync::atomic::AtomicBool::new(false);
        let probe_upd = SeedCasProbeBackend::new(
            &base_upd,
            Box::new(move |inner, _caller, _pre, _ops| {
                if !injected.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let op = CommitOp::table_put("human:owner", &concurrent_rec, false).unwrap();
                    let pre = [impromptu_core::state::Precondition::TableVersion {
                        table: "plugins".into(),
                        pk: SqlVal::Text("aux-oop".into()),
                        expected: 1,
                    }];
                    inner.commit_as_caller("human:owner", &pre, &[op], &[]).unwrap();
                }
                None
            }),
        );
        let store_upd = Store::from_backend(
            Arc::clone(&probe_upd) as Arc<dyn impromptu_core::state::StoreBackend>
        );
        seed_plugins_into_store(&store_upd, &caller, &[(spec_v2.clone(), true, "config".into())])
            .unwrap();
        assert_eq!(probe_upd.commits(), 1, "single failed CAS attempt, then 0-write no-op");
        assert_eq!(probe_upd.table_gets(), 1, "re-reads only the conflicting row");
        let row = store_upd.table_get_versioned::<PluginRecord>("aux-oop").unwrap().unwrap();
        assert_eq!(row.version, 2, "must not issue a redundant v2 -> v3 commit");
        assert_eq!(row.record, PluginRecord::from_spec(&spec_v2, true, false, "config"));

        // Case 2: Concurrent identical insert (v0 -> v1) becomes a 0-write no-op on retry.
        let base_ins = impromptu_store::in_memory_store();
        base_ins.seed_owner("human:owner").unwrap();
        ensure_plugin_registry_tables(&base_ins).unwrap();
        let spec_ins = sample_spec("aux-plain", "/tmp/aux-plain", Some("1.0"));
        let concurrent_ins = PluginRecord::from_spec(&spec_ins, true, false, "config");
        let injected_ins = std::sync::atomic::AtomicBool::new(false);
        let probe_ins = SeedCasProbeBackend::new(
            &base_ins,
            Box::new(move |inner, _caller, _pre, _ops| {
                if !injected_ins.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let op = CommitOp::table_put("human:owner", &concurrent_ins, false).unwrap();
                    let pre = [impromptu_core::state::Precondition::TableVersion {
                        table: "plugins".into(),
                        pk: SqlVal::Text("aux-plain".into()),
                        expected: 0,
                    }];
                    inner.commit_as_caller("human:owner", &pre, &[op], &[]).unwrap();
                }
                None
            }),
        );
        let store_ins = Store::from_backend(
            Arc::clone(&probe_ins) as Arc<dyn impromptu_core::state::StoreBackend>
        );
        seed_plugins_into_store(&store_ins, &caller, &[(spec_ins.clone(), true, "config".into())])
            .unwrap();
        assert_eq!(probe_ins.commits(), 1);
        assert_eq!(probe_ins.table_gets(), 1);
        let row = store_ins.table_get_versioned::<PluginRecord>("aux-plain").unwrap().unwrap();
        assert_eq!(row.version, 1, "must not bump concurrently inserted v1 to v2");
    }

    #[test]
    fn seed_plugins_retries_concurrent_toggle_source_tombstone_and_delete() {
        let caller = Caller::new("human:owner");

        // Case 1: Concurrent non-builtin `enabled = false` + `source` update preserved on retry,
        // while builtin keeps `*cfg_enabled`.
        let base_toggle = impromptu_store::in_memory_store();
        base_toggle.seed_owner("human:owner").unwrap();
        let user_v1 = sample_spec("user-plug", "/tmp/user", Some("1.0"));
        let builtin_v1 = sample_spec("builtin-plug", "/tmp/builtin", Some("1.0"));
        seed_plugins_into_store(
            &base_toggle,
            &caller,
            &[(user_v1, true, "config".into()), (builtin_v1, true, "builtin".into())],
        )
        .unwrap();

        let mut user_v2 = sample_spec("user-plug", "/tmp/user", Some("2.0"));
        user_v2.allowed.0.insert(impromptu_core::plugin::Capability::Widgets);
        let builtin_v2 = sample_spec("builtin-plug", "/tmp/builtin", Some("2.0"));
        let user_toggled =
            PluginRecord::from_spec(&sample_spec("user-plug", "/tmp/user", Some("1.0")), false, false, "root");
        let builtin_toggled = PluginRecord::from_spec(
            &sample_spec("builtin-plug", "/tmp/builtin", Some("1.0")),
            false,
            false,
            "builtin",
        );
        let injected_user = std::sync::atomic::AtomicBool::new(false);
        let injected_builtin = std::sync::atomic::AtomicBool::new(false);
        let probe_toggle = SeedCasProbeBackend::new(
            &base_toggle,
            Box::new(move |inner, _caller, pre, _ops| {
                if let Some(impromptu_core::state::Precondition::TableVersion {
                    pk: SqlVal::Text(pk),
                    ..
                }) = pre.first()
                {
                    if pk == "user-plug"
                        && !injected_user.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        let op = CommitOp::table_put("human:owner", &user_toggled, false).unwrap();
                        inner.commit_as_caller("human:owner", pre, &[op], &[]).unwrap();
                    } else if pk == "builtin-plug"
                        && !injected_builtin.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        let op =
                            CommitOp::table_put("human:owner", &builtin_toggled, false).unwrap();
                        inner.commit_as_caller("human:owner", pre, &[op], &[]).unwrap();
                    }
                }
                None
            }),
        );
        let store_toggle = Store::from_backend(
            Arc::clone(&probe_toggle) as Arc<dyn impromptu_core::state::StoreBackend>
        );
        seed_plugins_into_store(
            &store_toggle,
            &caller,
            &[(user_v2, true, "config".into()), (builtin_v2, true, "builtin".into())],
        )
        .unwrap();
        let urow = store_toggle.table_get_versioned::<PluginRecord>("user-plug").unwrap().unwrap();
        assert_eq!(urow.version, 3);
        assert!(!urow.enabled, "concurrent non-builtin disable must be preserved");
        assert_eq!(urow.source, "root", "concurrent cur.source must be preserved");
        assert_eq!(urow.plugin_version.as_deref(), Some("2.0"));
        let brow =
            store_toggle.table_get_versioned::<PluginRecord>("builtin-plug").unwrap().unwrap();
        assert_eq!(brow.version, 3);
        assert!(brow.enabled, "builtin cfg_enabled remains authoritative");
        assert_eq!(brow.plugin_version.as_deref(), Some("2.0"));

        // Case 2: Concurrent `removed = true` tombstone skips without resurrecting.
        let base_rm = impromptu_store::in_memory_store();
        base_rm.seed_owner("human:owner").unwrap();
        let rm_v1 = sample_spec("tomb-plug", "/tmp/tomb", Some("1.0"));
        seed_plugins_into_store(&base_rm, &caller, &[(rm_v1.clone(), true, "config".into())])
            .unwrap();
        let rm_v2 = sample_spec("tomb-plug", "/tmp/tomb", Some("2.0"));
        let tomb = PluginRecord::from_spec(&rm_v1, false, true, "config");
        let injected_rm = std::sync::atomic::AtomicBool::new(false);
        let probe_rm = SeedCasProbeBackend::new(
            &base_rm,
            Box::new(move |inner, _caller, pre, _ops| {
                if !injected_rm.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let op = CommitOp::table_put("human:owner", &tomb, false).unwrap();
                    inner.commit_as_caller("human:owner", pre, &[op], &[]).unwrap();
                }
                None
            }),
        );
        let store_rm = Store::from_backend(
            Arc::clone(&probe_rm) as Arc<dyn impromptu_core::state::StoreBackend>
        );
        seed_plugins_into_store(&store_rm, &caller, &[(rm_v2, true, "config".into())]).unwrap();
        let rrow = store_rm.table_get_versioned::<PluginRecord>("tomb-plug").unwrap().unwrap();
        assert!(rrow.removed, "must never resurrect a concurrently removed plugin");
        assert_eq!(rrow.version, 2);
        assert_eq!(probe_rm.commits(), 1);

        // Case 3: Concurrent delete (v1 -> None) re-inserts with expected version 0.
        let base_del = impromptu_store::in_memory_store();
        base_del.seed_owner("human:owner").unwrap();
        let del_v1 = sample_spec("del-plug", "/tmp/del", Some("1.0"));
        seed_plugins_into_store(&base_del, &caller, &[(del_v1, true, "config".into())]).unwrap();
        let del_v2 = sample_spec("del-plug", "/tmp/del", Some("2.0"));
        let injected_del = std::sync::atomic::AtomicBool::new(false);
        let seen_expected = Arc::new(Mutex::new(Vec::new()));
        let seen_expected_hook = Arc::clone(&seen_expected);
        let probe_del = SeedCasProbeBackend::new(
            &base_del,
            Box::new(move |inner, _caller, pre, _ops| {
                if let Some(impromptu_core::state::Precondition::TableVersion { expected, .. }) =
                    pre.first()
                {
                    seen_expected_hook.lock().unwrap().push(*expected);
                }
                if !injected_del.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let op = CommitOp::TableDelete {
                        table: "plugins".into(),
                        pk: SqlVal::Text("del-plug".into()),
                        actor: "human:owner".into(),
                        silent: false,
                    };
                    inner.commit_as_caller("human:owner", pre, &[op], &[]).unwrap();
                }
                None
            }),
        );
        let store_del = Store::from_backend(
            Arc::clone(&probe_del) as Arc<dyn impromptu_core::state::StoreBackend>
        );
        seed_plugins_into_store(&store_del, &caller, &[(del_v2, true, "config".into())]).unwrap();
        let drow = store_del.table_get_versioned::<PluginRecord>("del-plug").unwrap().unwrap();
        assert_eq!(drow.version, 1);
        assert_eq!(drow.plugin_version.as_deref(), Some("2.0"));
        assert_eq!(*seen_expected.lock().unwrap(), vec![1, 0]);
    }

    #[test]
    fn seed_plugins_does_not_retry_non_cas_errors_and_bounds_persistent_cas_conflicts() {
        let caller = Caller::new("human:owner");

        // Case 1: PermissionDenied fails immediately on attempt 1 with 0 retries & 0 extra gets.
        let base_perm = impromptu_store::in_memory_store();
        base_perm.seed_owner("human:owner").unwrap();
        ensure_plugin_registry_tables(&base_perm).unwrap();
        let probe_perm = SeedCasProbeBackend::new(
            &base_perm,
            Box::new(|_inner, _caller, _pre, _ops| {
                Some(Err(impromptu_core::state::CommitError::PermissionDenied(
                    "permission denied: read-only".into(),
                )))
            }),
        );
        let store_perm = Store::from_backend(
            Arc::clone(&probe_perm) as Arc<dyn impromptu_core::state::StoreBackend>
        );
        let spec_p = sample_spec("perm-plug", "/tmp/perm", Some("1.0"));
        let err = seed_plugins_into_store(&store_perm, &caller, &[(spec_p, true, "config".into())])
            .unwrap_err();
        assert!(err.contains("permission denied"), "unexpected err: {err}");
        assert_eq!(probe_perm.commits(), 1, "must not retry PermissionDenied");
        assert_eq!(probe_perm.table_gets(), 0, "must not re-read on non-CAS error");

        // Case 2: Persistent PreconditionFailed stops after bounded MAX_SEED_CAS_ATTEMPTS.
        let base_exh = impromptu_store::in_memory_store();
        base_exh.seed_owner("human:owner").unwrap();
        ensure_plugin_registry_tables(&base_exh).unwrap();
        let probe_exh = SeedCasProbeBackend::new(
            &base_exh,
            Box::new(|_inner, _caller, pre, _ops| {
                let expected = match pre.first() {
                    Some(impromptu_core::state::Precondition::TableVersion {
                        expected, ..
                    }) => *expected,
                    other => panic!("expected TableVersion precondition, got {other:?}"),
                };
                Some(Err(impromptu_core::state::CommitError::PreconditionFailed(format!(
                    "CAS conflict on plugins 'exh-plug': expected version {expected}, got {}",
                    expected + 1
                ))))
            }),
        );
        let store_exh = Store::from_backend(
            Arc::clone(&probe_exh) as Arc<dyn impromptu_core::state::StoreBackend>
        );
        let spec_e = sample_spec("exh-plug", "/tmp/exh", Some("1.0"));
        let err = seed_plugins_into_store(&store_exh, &caller, &[(spec_e, true, "config".into())])
            .unwrap_err();
        assert!(err.contains("CAS conflict"), "unexpected err: {err}");
        assert_eq!(probe_exh.commits(), 8, "must stop at MAX_SEED_CAS_ATTEMPTS");
        assert_eq!(probe_exh.table_gets(), 7, "re-reads between attempts only");
    }

    #[test]
    fn seed_plugins_preserves_caller_parity_and_duplicate_discovered_names() {
        let base = impromptu_store::in_memory_store();
        base.seed_owner("human:owner").unwrap();
        ensure_plugin_registry_tables(&base).unwrap();
        let probe = SeedCasProbeBackend::new(&base, Box::new(|_, _, _, _| None));
        let store = Store::from_backend(
            Arc::clone(&probe) as Arc<dyn impromptu_core::state::StoreBackend>
        )
        .with_caller(Caller::new("human:alice"));

        // Invalid/empty caller must fail validation just like `Store::table_put`.
        let bad_err = seed_plugins_into_store(
            &store,
            &Caller::raw(""),
            &[(sample_spec("bad", "/tmp/bad", Some("1.0")), true, "config".into())],
        )
        .unwrap_err();
        assert!(bad_err.contains("principal"), "unexpected err: {bad_err}");
        assert_eq!(probe.commits(), 0);

        // Bare agent caller canonicalizes to `agent:<id>` just like `Store::table_put`, and
        // `plugins` table RBAC rejects non-human/non-store principals before backend commit with
        // zero retries.
        let agent_err = seed_plugins_into_store(
            &store,
            &Caller::raw("seeder"),
            &[(sample_spec("agent-denied", "/tmp/agent", Some("1.0")), true, "config".into())],
        )
        .unwrap_err();
        assert!(
            agent_err.contains("permission denied") && agent_err.contains("agent:seeder"),
            "unexpected err: {agent_err}"
        );
        assert_eq!(probe.commits(), 0);
        assert_eq!(probe.table_gets(), 0);

        // `Caller::raw("human:owner")` and duplicate `spec.name` entries in a single `discovered`
        // slice converge cleanly with `human:owner` (not overridden by `store.with_caller`).
        let dup_v1 = sample_spec("dup-plug", "/tmp/dup", Some("1.0"));
        let dup_v2 = sample_spec("dup-plug", "/tmp/dup", Some("2.0"));
        seed_plugins_into_store(
            &store,
            &Caller::raw("human:owner"),
            &[(dup_v1, true, "config".into()), (dup_v2, true, "config".into())],
        )
        .unwrap();
        let row = store.table_get_versioned::<PluginRecord>("dup-plug").unwrap().unwrap();
        assert_eq!(row.plugin_version.as_deref(), Some("2.0"));
        assert_eq!(row.version, 2);
        assert_eq!(
            probe.commit_callers.lock().unwrap().as_slice(),
            ["human:owner", "human:owner"]
        );

        // `Caller::store()` works equivalently to `Store::table_put`.
        seed_plugins_into_store(
            &store,
            &Caller::store(),
            &[(sample_spec("store-plug", "/tmp/store", Some("1.0")), true, "builtin".into())],
        )
        .unwrap();
        assert_eq!(
            probe.commit_callers.lock().unwrap().last().map(String::as_str),
            Some("store")
        );
    }

    #[test]
    fn store_plugin_bridge_routes_a2_methods_and_turn_resolver() {
        use impromptu_core::state::{
            BridgeStoreBackend, ColSpec, ColType, StoreBackend, StoreBackendExt, TableSpec,
            BRIDGE_METHOD_STORE_READ,
        };
        use impromptu_store::{in_memory_store, StoreRouter};

        let primary = in_memory_store();
        let secondary = in_memory_store();
        let bridge = Arc::new(bridge_with_store(&primary));
        bridge.attach(&primary, "lead", &[], &[], &[]).unwrap();

        // Explicit alias fails closed before a TurnStoreResolver is attached.
        let err = bridge
            .call_rpc(
                "gemini",
                BRIDGE_METHOD_STORE_READ,
                json!({ "store": "sec", "req": "HeadSeq" }),
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code());

        let router = StoreRouter::new(primary.clone(), Caller::new("lead"))
            .with_store("sec", secondary.clone(), Caller::new("lead"))
            .unwrap();
        bridge.attach_turn_store_resolver(Arc::new(router));

        let b_c = Arc::clone(&bridge);
        let sec_proxy = BridgeStoreBackend::new(Arc::new(move |m, p| b_c.call_rpc("gemini", m, p)))
            .with_store_alias("sec");
        let spec = TableSpec {
            name: "models".into(),
            primary_key: "id".into(),
            versioned: false,
            columns: vec![ColSpec { name: "id".into(), ty: ColType::Text, nullable: false }],
            indexes: Vec::new(),
        };
        sec_proxy.ensure_table_spec(&spec).unwrap();
        sec_proxy
            .commit_as(
                &Caller::new("gemini"),
                &[],
                &[CommitOp::TablePut {
                    table: "models".into(),
                    pk: SqlVal::Text("m1".into()),
                    values: BTreeMap::from([("id".into(), SqlVal::Text("m1".into()))]),
                    actor: "agent:gemini".into(),
                    silent: false,
                }],
            )
            .unwrap();
        assert!(secondary.raw_table_get("models", "m1").unwrap().is_some());
        assert!(primary.raw_table_get("models", "m1").unwrap().is_none());

        // Even when attached with host actor "lead", a plugin cannot commit as "agent:lead";
        // omitted caller defaults strictly to "agent:plugin.gemini".
        let spoof = bridge
            .call_rpc(
                "gemini",
                impromptu_core::state::BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "caller": "agent:lead",
                    "ops": [{
                        "EmitEvent": {
                            "kind": "quota.updated",
                            "actor": "agent:lead",
                            "target": "quota",
                            "payload": {}
                        }
                    }]
                }),
            )
            .unwrap_err();
        assert_eq!(spoof.code, RpcErrorCode::Forbidden.code());
        let defaulted = bridge
            .call_rpc(
                "gemini",
                impromptu_core::state::BRIDGE_METHOD_STORE_COMMIT,
                json!({
                    "ops": [{
                        "EmitEvent": {
                            "kind": "quota.updated",
                            "actor": "agent:plugin.gemini",
                            "target": "quota",
                            "payload": {}
                        }
                    }]
                }),
            )
            .unwrap();
        assert_eq!(defaulted["events"][0]["actor"], json!("agent:plugin.gemini"));
    }

    type EnsureGate = Arc<(Mutex<usize>, std::sync::Condvar)>;

    struct RecordingBridgeRpcHost {
        inner: TestBridgeRpcHost,
        bridge_calls: Mutex<Vec<(String, String, bool, Value)>>,
        table_decls_seen: Mutex<Vec<(String, Option<String>)>>,
        next_override: Mutex<Option<Result<Value, RpcError>>>,
        ensure_gate: Mutex<Option<EnsureGate>>,
        fail_ensure_table: Mutex<Option<(String, RpcError)>>,
    }

    impl RecordingBridgeRpcHost {
        fn new(store: &Store) -> Self {
            Self {
                inner: TestBridgeRpcHost(store.clone()),
                bridge_calls: Mutex::new(Vec::new()),
                table_decls_seen: Mutex::new(Vec::new()),
                next_override: Mutex::new(None),
                ensure_gate: Mutex::new(None),
                fail_ensure_table: Mutex::new(None),
            }
        }

        fn ensure_call_count(&self) -> usize {
            self.bridge_calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, m, _, _)| m == impromptu_core::state::BRIDGE_METHOD_STORE_ENSURE_TABLE)
                .count()
        }
    }

    impl PluginBridgeRpcHost for RecordingBridgeRpcHost {
        fn exec_bridge_rpc(
            &self,
            plugin: &str,
            resolver: Option<&dyn impromptu_core::state::TurnStoreResolver>,
            method: &str,
            params: Value,
        ) -> Result<Value, RpcError> {
            self.bridge_calls.lock().unwrap().push((
                plugin.to_string(),
                method.to_string(),
                resolver.is_some(),
                params.clone(),
            ));
            if let Some(res) = self.next_override.lock().unwrap().take() {
                return res;
            }
            if method == impromptu_core::state::BRIDGE_METHOD_STORE_ENSURE_TABLE {
                let gate = self.ensure_gate.lock().unwrap().clone();
                if let Some(pair) = gate {
                    let (lock, cvar) = &*pair;
                    let mut count = lock.lock().unwrap();
                    *count += 1;
                    cvar.notify_all();
                    if *count < 2 {
                        let _ = cvar
                            .wait_timeout_while(
                                count,
                                std::time::Duration::from_secs(5),
                                |c| *c < 2,
                            )
                            .unwrap();
                    }
                }
                let table_name = params.pointer("/spec/name").and_then(Value::as_str);
                let injected = self
                    .fail_ensure_table
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|(name, _)| Some(name.as_str()) == table_name)
                    .map(|(_, err)| err.clone());
                if let Some(err) = injected {
                    return Err(err);
                }
            }
            self.inner.exec_bridge_rpc(plugin, resolver, method, params)
        }

        fn extract_table_and_write(
            &self,
            method: &str,
            params: &Value,
        ) -> Result<(String, bool), RpcError> {
            self.inner.extract_table_and_write(method, params)
        }

        fn exec_table_rpc(
            &self,
            actor: &str,
            decl: Option<&TableDecl>,
            access: Option<&TableAccessDecl>,
            method: &str,
            params: Value,
        ) -> Result<Value, RpcError> {
            let table = params.get("table").and_then(Value::as_str).unwrap_or_default().to_string();
            self.table_decls_seen.lock().unwrap().push((table, decl.map(|d| d.name.clone())));
            self.inner.exec_table_rpc(actor, decl, access, method, params)
        }
    }

    #[test]
    fn state_get_routes_through_bridge_rpc_and_fails_closed() {
        use impromptu_core::plugin::METHOD_STATE_GET;
        use impromptu_core::state::{
            BridgeReadParams, Node, StoreRead, StoreReadResult, BRIDGE_METHOD_STORE_READ,
        };

        let store = impromptu_store::in_memory_store();
        let host = Arc::new(RecordingBridgeRpcHost::new(&store));
        let bridge = StorePluginBridge::with_rpc_host(host.clone());
        let router = impromptu_store::StoreRouter::new(store.clone(), Caller::new("lead"));
        bridge.attach_turn_store_resolver(Arc::new(router));
        bridge.attach(&store, "lead", &[], &[], &[]).unwrap();

        // Missing/empty/non-node/state:* keys fail with InvalidParams before calling rpc_host.
        let bad_keys = [
            "", "   ", "agent:lead", "node:", "node:   ", "node:state:x", "node: state:x",
            "  node:  state:secret  ",
        ];
        let bad_params =
            std::iter::once(json!({})).chain(bad_keys.into_iter().map(|k| json!({ "key": k })));
        for params in bad_params {
            let err = bridge.call_rpc("telemetry", METHOD_STATE_GET, params.clone()).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "params={params}: {err:?}");
        }
        assert!(host.bridge_calls.lock().unwrap().is_empty());

        // `Node(None)` and `Node(Some(deleted))` map to `Value::Null`; `exec_bridge_rpc`
        // receives `resolver = None` and exact `BridgeReadParams`.
        let set_next = |res: StoreReadResult| {
            *host.next_override.lock().unwrap() = Some(Ok(serde_json::to_value(res).unwrap()));
        };
        set_next(StoreReadResult::Node(None));
        let get = |k: &str| bridge.call_rpc("telemetry", METHOD_STATE_GET, json!({ "key": k }));
        assert_eq!(get("node:hidden:1").unwrap(), Value::Null);
        {
            let calls = host.bridge_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(
                (calls[0].0.as_str(), calls[0].1.as_str(), calls[0].2),
                ("telemetry", BRIDGE_METHOD_STORE_READ, false)
            );
            let parsed: BridgeReadParams = serde_json::from_value(calls[0].3.clone()).unwrap();
            assert_eq!(
                parsed,
                BridgeReadParams {
                    store: None,
                    file: None,
                    req: StoreRead::Node { id: "hidden:1".into() },
                }
            );
        }

        set_next(StoreReadResult::Node(Some(Node {
            id: "gone:1".into(),
            tags: vec![],
            owner: "agent:lead".into(),
            body: json!({ "old": true }),
            version: 2,
            updated_at: 10,
            deleted: true,
        })));
        assert_eq!(get("node:gone:1").unwrap(), Value::Null);

        // Unexpected StoreReadResult variant fails closed with InternalError.
        set_next(StoreReadResult::HeadSeq(7));
        assert_eq!(get("node:agent:lead").unwrap_err().code, RpcErrorCode::InternalError.code());

        // Missing rpc_host fails closed with InternalError for state/get and ensure_tables.
        let unhosted = StorePluginBridge::default();
        unhosted.ensure_tables("p1", &[sample_decl("staged_items")]).unwrap();
        assert!(unhosted
            .attach(&store, "lead", &[("p1".into(), vec![sample_decl("staged_items")])], &[], &[])
            .is_err());
        assert!(unhosted.schemas.lock().unwrap().is_empty());
        assert!(unhosted.ensured_tables.lock().unwrap().is_empty());
        for (method, params) in [
            (METHOD_STATE_GET, json!({ "key": "node:agent:lead" })),
            (METHOD_STORE_ENSURE_TABLES, json!({ "tables": [sample_decl("t1")] })),
            (METHOD_STORE_ENSURE_TABLES, json!({ "tables": [] })),
        ] {
            let err = unhosted.call_rpc("p1", method, params).unwrap_err();
            assert_eq!(err.code, RpcErrorCode::InternalError.code(), "method={method}: {err:?}");
        }
    }

    #[test]
    fn ensure_tables_staging_rollback_cache_isolation_and_concurrency() {
        let store = impromptu_store::in_memory_store();
        let host = Arc::new(RecordingBridgeRpcHost::new(&store));
        let bridge = Arc::new(StorePluginBridge::default());

        // Pre-attach staging enforces MAX_PLUGIN_TABLES, reserved tables, and file rebinding.
        let too_many: Vec<TableDecl> =
            (0..=MAX_PLUGIN_TABLES).map(|i| sample_decl(&format!("t_{i}"))).collect();
        assert!(bridge.ensure_tables("p1", &too_many).is_err());
        assert!(bridge.ensure_tables("p1", &[sample_decl("nodes")]).is_err());
        assert!(bridge.ensure_tables("p1", &[sample_decl("op_dedupe")]).is_err());

        let evil_decl = TableDecl { file: Some("evil.db".into()), ..sample_decl("evil_items") };
        let ok_decl = sample_decl("ok_items");
        let rebind_decl = TableDecl { file: Some("telemetry.db".into()), ..ok_decl.clone() };
        assert!(bridge.ensure_tables("p1", &[ok_decl.clone(), rebind_decl.clone()]).is_err());
        assert!(bridge.schemas.lock().unwrap().is_empty());
        bridge
            .ensure_tables("p1", &[ok_decl.clone(), evil_decl.clone(), sample_decl("devices")])
            .unwrap();
        assert!(bridge.ensure_tables("p1", &[rebind_decl]).is_err());
        assert_eq!(host.ensure_call_count(), 0);

        // Partial-batch attach: ok_items succeeds, evil_items is denied, and both evil_items
        // and the un-ensured trailing staged `devices` (plus another plugin's staged table)
        // are dropped from schemas & cache.
        bridge.ensure_tables("p2", &[sample_decl("sessions")]).unwrap();
        bridge.attach_rpc_host(host.clone());
        let router = impromptu_store::StoreRouter::new(store.clone(), Caller::new("lead"));
        bridge.attach_turn_store_resolver(Arc::new(router));
        let batch = vec![ok_decl.clone(), evil_decl.clone(), sample_decl("devices")];
        let attach_err = bridge
            .attach(&store, "lead", &[("p1".into(), batch)], &[], &[])
            .unwrap_err();
        assert!(!attach_err.is_empty());
        {
            let schemas = bridge.schemas.lock().unwrap();
            assert!(schemas.contains_key(&("p1".into(), "ok_items".into())));
            assert!(!schemas.contains_key(&("p1".into(), "evil_items".into())));
            assert!(!schemas.contains_key(&("p1".into(), "devices".into())));
            assert!(!schemas.contains_key(&("p2".into(), "sessions".into())));
        }
        assert_eq!(bridge.ensured_tables.lock().unwrap().len(), 1);
        let evil_q = bridge
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_QUERY,
                json!({ "table": "evil_items", "file": "evil.db" }),
            )
            .unwrap_err();
        assert_eq!(evil_q.code, RpcErrorCode::Forbidden.code());
        assert_eq!(
            host.table_decls_seen.lock().unwrap().last(),
            Some(&("evil_items".into(), None))
        );

        // Unchanged repeat by same plugin makes 0 extra RPCs; different plugin, added column,
        // added index, and call_rpc(METHOD_STORE_ENSURE_TABLES) each re-invoke exec_bridge_rpc.
        let before = host.ensure_call_count();
        bridge.ensure_tables("p1", std::slice::from_ref(&ok_decl)).unwrap();
        assert_eq!(host.ensure_call_count(), before);

        bridge.ensure_tables("p2", std::slice::from_ref(&ok_decl)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 1);

        let mut with_col = ok_decl.clone();
        with_col.columns.push(TableColDecl {
            name: "note".into(),
            ty: "text".into(),
            nullable: true,
        });
        bridge.ensure_tables("p1", std::slice::from_ref(&with_col)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 2);

        let mut with_idx = with_col.clone();
        with_idx.indexes.push(TableIndexDecl {
            name: "idx_ok_items_note".into(),
            columns: vec!["note".into()],
            unique: false,
        });
        bridge.ensure_tables("p1", std::slice::from_ref(&with_idx)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 3);
        bridge.ensure_tables("p1", std::slice::from_ref(&with_idx)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 3);

        let ok_res = bridge
            .call_rpc("p1", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [with_idx] }))
            .unwrap();
        assert_eq!(ok_res, json!({ "ok": true }));
        assert_eq!(host.ensure_call_count(), before + 4);
        assert!(host.bridge_calls.lock().unwrap().iter().all(|(_, _, has_res, _)| !has_res));

        // Transient failure is not cached; retry succeeds. Also verify concurrent callers on a
        // denied table both fail closed rather than observing an optimistic in-flight cache hit.
        let flaky = sample_decl("flaky_items");
        let gate = Arc::new((Mutex::new(0usize), std::sync::Condvar::new()));
        *host.ensure_gate.lock().unwrap() = Some(Arc::clone(&gate));
        *host.fail_ensure_table.lock().unwrap() = Some((
            "flaky_items".into(),
            RpcError::new(RpcErrorCode::Forbidden, "transient denial"),
        ));
        let (b1, b2) = (Arc::clone(&bridge), Arc::clone(&bridge));
        let (f1, f2) = (flaky.clone(), flaky.clone());
        let t1 = std::thread::spawn(move || b1.ensure_tables("p1", &[f1]));
        let t2 = std::thread::spawn(move || b2.ensure_tables("p1", &[f2]));
        assert!(t1.join().unwrap().is_err());
        assert!(t2.join().unwrap().is_err());
        assert_eq!(*gate.0.lock().unwrap(), 2);
        assert!(!bridge.schemas.lock().unwrap().contains_key(&("p1".into(), "flaky_items".into())));

        *host.ensure_gate.lock().unwrap() = None;
        *host.fail_ensure_table.lock().unwrap() = None;
        let pre_retry = host.ensure_call_count();
        bridge.ensure_tables("p1", std::slice::from_ref(&flaky)).unwrap();
        assert_eq!(host.ensure_call_count(), pre_retry + 1);
        assert!(bridge.schemas.lock().unwrap().contains_key(&("p1".into(), "flaky_items".into())));

        // A transient error on an already-ensured table keeps its file binding in schemas, while
        // a Forbidden denial on call_rpc evicts both cache and schema so it cannot leak later.
        for (code, msg, keep_schema) in [
            (RpcErrorCode::InternalError, "temporary outage", true),
            (RpcErrorCode::Forbidden, "revoked", false),
        ] {
            *host.fail_ensure_table.lock().unwrap() =
                Some(("flaky_items".into(), RpcError::new(code, msg)));
            let err = bridge
                .call_rpc("p1", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [flaky.clone()] }))
                .unwrap_err();
            assert_eq!(err.code, code.code());
            assert_eq!(
                bridge.schemas.lock().unwrap().contains_key(&("p1".into(), "flaky_items".into())),
                keep_schema
            );
        }
        assert!(bridge.ensure_tables("p1", &[flaky]).is_err());
    }

    fn assert_omitted_staged_absent(
        bridge: &StorePluginBridge,
        host: Option<&RecordingBridgeRpcHost>,
        evil_decl: &TableDecl,
    ) {
        {
            let schemas = bridge.schemas.lock().unwrap();
            assert!(!schemas.contains_key(&("p1".into(), "evil_items".into())));
            assert!(!schemas.contains_key(&("p2".into(), "sessions".into())));
        }
        let ensure_err = bridge
            .call_rpc(
                "p1",
                METHOD_STORE_ENSURE_TABLES,
                json!({ "file": "evil.db", "tables": [evil_decl] }),
            )
            .unwrap_err();
        assert_eq!(ensure_err.code, RpcErrorCode::Forbidden.code(), "{ensure_err:?}");
        assert!(ensure_err.message.contains("undeclared table 'evil_items'"), "{ensure_err:?}");
        if let Some(host) = host {
            let query_err = bridge
                .call_rpc(
                    "p1",
                    METHOD_STORE_TABLE_QUERY,
                    json!({ "table": "evil_items", "file": "evil.db" }),
                )
                .unwrap_err();
            assert_eq!(query_err.code, RpcErrorCode::Forbidden.code(), "{query_err:?}");
            assert_eq!(
                host.table_decls_seen.lock().unwrap().last(),
                Some(&("evil_items".into(), None))
            );
        }
    }

    #[test]
    fn attach_drains_omitted_staged_schemas_atomically() {
        let evil_decl = TableDecl { file: Some("evil.db".into()), ..sample_decl("evil_items") };
        let sessions_decl = sample_decl("sessions");

        // Empty `tables` on first attach drains staged entries both with and without `rpc_host`.
        for with_host in [false, true] {
            let store = impromptu_store::in_memory_store();
            let host = Arc::new(RecordingBridgeRpcHost::new(&store));
            let bridge = StorePluginBridge::default();
            if with_host {
                bridge.attach_rpc_host(host.clone());
            }
            bridge.ensure_tables("p1", std::slice::from_ref(&evil_decl)).unwrap();
            bridge.ensure_tables("p2", std::slice::from_ref(&sessions_decl)).unwrap();
            bridge.attach(&store, "lead", &[], &[], &[]).unwrap();
            assert!(bridge.schemas.lock().unwrap().is_empty(), "with_host={with_host}");
            assert_omitted_staged_absent(&bridge, with_host.then_some(host.as_ref()), &evil_decl);
            if !with_host {
                // Even if an rpc_host is attached later, the drained staged entry stays absent.
                bridge.attach_rpc_host(host.clone());
                assert_omitted_staged_absent(&bridge, Some(host.as_ref()), &evil_decl);
            }
        }

        // Mid-attach visibility: omitted staged entries (and in-flight `ok_items`) are invisible
        // while `ok_items` is paused in `exec_bridge_rpc`, and a staged extra column absent from
        // `attach`'s `tables` does not leak into the ensured `TableDecl`.
        let store = impromptu_store::in_memory_store();
        let host = Arc::new(RecordingBridgeRpcHost::new(&store));
        let bridge = Arc::new(StorePluginBridge::with_rpc_host(host.clone()));
        let ok_decl = sample_decl("ok_items");
        let mut staged_ok = ok_decl.clone();
        staged_ok.columns.push(TableColDecl {
            name: "staged_only".into(),
            ty: "text".into(),
            nullable: true,
        });
        bridge.ensure_tables("p1", &[staged_ok, evil_decl.clone()]).unwrap();
        bridge.ensure_tables("p2", std::slice::from_ref(&sessions_decl)).unwrap();

        let gate = Arc::new((Mutex::new(0usize), std::sync::Condvar::new()));
        *host.ensure_gate.lock().unwrap() = Some(Arc::clone(&gate));
        let (b_attach, s_attach, ok_attach) =
            (Arc::clone(&bridge), store.clone(), ok_decl.clone());
        let handle = std::thread::spawn(move || {
            b_attach.attach(&s_attach, "lead", &[("p1".into(), vec![ok_attach])], &[], &[])
        });
        {
            let (lock, cvar) = &*gate;
            let (count, timeout) = cvar
                .wait_timeout_while(
                    lock.lock().unwrap(),
                    std::time::Duration::from_secs(5),
                    |c| *c < 1,
                )
                .unwrap();
            assert!(!timeout.timed_out() && *count == 1, "attach did not enter ensure_gate");
        }
        let mid_check = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(!bridge.schemas.lock().unwrap().contains_key(&("p1".into(), "ok_items".into())));
            assert_omitted_staged_absent(&bridge, Some(host.as_ref()), &evil_decl);
            assert_eq!(*gate.0.lock().unwrap(), 1);
        }));
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = 2;
            cvar.notify_all();
        }
        let attach_res = handle.join().unwrap();
        if let Err(payload) = mid_check {
            std::panic::resume_unwind(payload);
        }
        attach_res.unwrap();
        *host.ensure_gate.lock().unwrap() = None;
        assert_omitted_staged_absent(&bridge, Some(host.as_ref()), &evil_decl);
        assert_eq!(
            bridge.schemas.lock().unwrap().get(&("p1".into(), "ok_items".into())),
            Some(&ok_decl)
        );
        let patch_err = bridge
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_PATCH,
                json!({ "table": "ok_items", "pk": "1", "fields": { "staged_only": "x" } }),
            )
            .unwrap_err();
        assert_eq!(patch_err.code, RpcErrorCode::InvalidParams.code());
        assert!(patch_err.message.contains("unknown column 'staged_only'"), "{patch_err:?}");

        // `publish_descriptors` failure on a multi-user store (rejecting default `human:owner`)
        // still leaves omitted staged entries drained.
        let mu_store = impromptu_store::in_memory_store();
        let mu_host = Arc::new(RecordingBridgeRpcHost::new(&mu_store));
        let mu_bridge = StorePluginBridge::with_rpc_host(mu_host.clone());
        mu_bridge.ensure_tables("p1", std::slice::from_ref(&evil_decl)).unwrap();
        mu_bridge.ensure_tables("p2", std::slice::from_ref(&sessions_decl)).unwrap();
        let layouts = [LayoutDescriptor {
            plugin: "p1".into(),
            name: "home".into(),
            path: "layouts/home.json".into(),
        }];
        let pub_err = mu_bridge.attach(&mu_store, "human:owner", &[], &[], &layouts).unwrap_err();
        assert!(pub_err.contains("human:owner"), "unexpected error: {pub_err}");
        assert!(mu_bridge.schemas.lock().unwrap().is_empty());
        assert_omitted_staged_absent(&mu_bridge, Some(mu_host.as_ref()), &evil_decl);
    }

    #[test]
    fn attach_checks_staged_file_rebind_and_repeat_attach_preserves_schemas() {
        // Pre-attach `file: None` followed by `attach` with `file: Some("telemetry.db")` fails
        // with `check_same_table_file`, leaves `t` absent, and issues 0 RPCs for `t`.
        let store = impromptu_store::in_memory_store();
        let host = Arc::new(RecordingBridgeRpcHost::new(&store));
        let bridge = StorePluginBridge::with_rpc_host(host.clone());
        let primary_t = sample_decl("t");
        let rebound_t = TableDecl { file: Some("telemetry.db".into()), ..primary_t.clone() };
        bridge.ensure_tables("p1", &[primary_t]).unwrap();
        let err = bridge
            .attach(&store, "lead", &[("p1".into(), vec![rebound_t])], &[], &[])
            .unwrap_err();
        let expected =
            check_same_table_file("p1", "t", None, Some("telemetry.db")).unwrap_err().message;
        assert_eq!(err, expected);
        assert!(bridge.schemas.lock().unwrap().is_empty());
        assert!(bridge.ensured_tables.lock().unwrap().is_empty());
        assert_eq!(host.ensure_call_count(), 0);

        // Repeat `attach` after a transient `InternalError` cleared `ensured_tables` keeps the
        // retained `schemas` file binding across both succeeding and failing repeat attaches.
        let store2 = impromptu_store::in_memory_store();
        let host2 = Arc::new(RecordingBridgeRpcHost::new(&store2));
        let bridge2 = StorePluginBridge::with_rpc_host(host2.clone());
        let flaky =
            TableDecl { file: Some("telemetry.db".into()), ..sample_decl("flaky_items") };
        let flaky_key = ("p1".to_string(), "flaky_items".to_string());
        let flaky_cache_key =
            ("p1".to_string(), Some("telemetry.db".to_string()), "flaky_items".to_string());
        bridge2.attach(&store2, "lead", &[("p1".into(), vec![flaky.clone()])], &[], &[]).unwrap();

        *host2.fail_ensure_table.lock().unwrap() = Some((
            "flaky_items".into(),
            RpcError::new(RpcErrorCode::InternalError, "temporary outage"),
        ));
        let transient = bridge2
            .call_rpc("p1", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [flaky.clone()] }))
            .unwrap_err();
        assert_eq!(transient.code, RpcErrorCode::InternalError.code());
        assert_eq!(bridge2.schemas.lock().unwrap().get(&flaky_key), Some(&flaky));
        assert!(!bridge2.ensured_tables.lock().unwrap().contains_key(&flaky_cache_key));
        *host2.fail_ensure_table.lock().unwrap() = None;

        // Succeeding repeat attach (empty and with a new table) preserves `flaky_items` and
        // registers the newly ensured table.
        bridge2.attach(&store2, "lead", &[], &[], &[]).unwrap();
        let fresh = sample_decl("fresh_items");
        bridge2.attach(&store2, "lead", &[("p2".into(), vec![fresh.clone()])], &[], &[]).unwrap();
        {
            let schemas = bridge2.schemas.lock().unwrap();
            assert_eq!(schemas.get(&flaky_key), Some(&flaky));
            assert_eq!(schemas.get(&("p2".into(), "fresh_items".into())), Some(&fresh));
        }
        assert!(bridge2.ensured_tables.lock().unwrap().contains_key(&(
            "p2".into(),
            None,
            "fresh_items".into(),
        )));

        // Failing repeat attach (both on another plugin and on `p1` with `flaky_items` trailing)
        // still preserves `flaky_items`'s file binding in `schemas`.
        let bad = TableDecl { file: Some("evil.db".into()), ..sample_decl("bad_items") };
        assert!(bridge2
            .attach(&store2, "lead", &[("p2".into(), vec![bad.clone()])], &[], &[])
            .is_err());
        assert_eq!(bridge2.schemas.lock().unwrap().get(&flaky_key), Some(&flaky));
        assert!(!bridge2.schemas.lock().unwrap().contains_key(&("p2".into(), "bad_items".into())));
        assert!(bridge2
            .attach(&store2, "lead", &[("p1".into(), vec![bad, flaky.clone()])], &[], &[])
            .is_err());
        assert_eq!(bridge2.schemas.lock().unwrap().get(&flaky_key), Some(&flaky));

        // A second transient failure on `flaky_items` also keeps its file binding, and rebinding
        // to primary store remains rejected.
        *host2.fail_ensure_table.lock().unwrap() = Some((
            "flaky_items".into(),
            RpcError::new(RpcErrorCode::InternalError, "still down"),
        ));
        assert!(bridge2
            .attach(&store2, "lead", &[("p1".into(), vec![flaky.clone()])], &[], &[])
            .is_err());
        assert_eq!(bridge2.schemas.lock().unwrap().get(&flaky_key), Some(&flaky));
        let rebind_primary = TableDecl { file: None, ..flaky };
        assert!(bridge2.ensure_tables("p1", &[rebind_primary]).is_err());
    }

    #[test]
    fn ensure_tables_merges_evolved_schemas_additively_without_narrowing() {
        let store = impromptu_store::in_memory_store();
        let host = Arc::new(RecordingBridgeRpcHost::new(&store));
        let bridge = StorePluginBridge::with_rpc_host(host.clone());

        let v1 = TableDecl {
            versioned: false,
            file: Some("telemetry.db".into()),
            ..sample_decl("evo_items")
        };
        bridge.attach(&store, "lead", &[("p1".into(), vec![v1.clone()])], &[], &[]).unwrap();
        let key = ("p1".to_string(), "evo_items".to_string());
        let cache_key =
            ("p1".to_string(), Some("telemetry.db".to_string()), "evo_items".to_string());
        assert_eq!(bridge.schemas.lock().unwrap().get(&key), Some(&v1));

        let mut v2 = v1.clone();
        v2.versioned = true;
        v2.columns.push(TableColDecl { name: "note".into(), ty: "text".into(), nullable: true });
        v2.indexes.push(TableIndexDecl {
            name: "idx_evo_items_note".into(),
            columns: vec!["note".into()],
            unique: false,
        });
        let before = host.ensure_call_count();
        bridge.ensure_tables("p1", std::slice::from_ref(&v2)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 1);
        assert_eq!(bridge.schemas.lock().unwrap().get(&key), Some(&v2));
        assert_eq!(
            bridge.ensured_tables.lock().unwrap().get(&cache_key),
            Some(&table_decl_to_spec(&v2).unwrap())
        );

        // `store/table_put` persists `note` and `store/table_patch` updates `note`.
        let put = bridge
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_PUT,
                json!({
                    "table": "evo_items",
                    "pk": "1",
                    "row": { "id": "1", "slug": "one", "meta": { "a": 1 }, "note": "initial" },
                }),
            )
            .unwrap();
        assert_eq!(put["row"]["columns"]["note"], json!("initial"));
        let patched = bridge
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_PATCH,
                json!({ "table": "evo_items", "pk": "1", "fields": { "note": "updated" } }),
            )
            .unwrap();
        assert_eq!(patched["row"]["columns"]["note"], json!("updated"));
        let got = bridge
            .call_rpc("p1", METHOD_STORE_TABLE_GET, json!({ "table": "evo_items", "pk": "1" }))
            .unwrap();
        assert_eq!(got["row"]["columns"]["note"], json!("updated"));

        // Re-ensuring a narrower subset (`id, slug` only, `versioned: true`, padded `file`) and
        // original `v1` (`versioned: false`) preserves `note`, `meta`, indexes, `primary_key`,
        // `file`, and `versioned: true`, while `ensured_tables` caches the exact last spec.
        let subset = TableDecl {
            name: "evo_items".into(),
            primary_key: "id".into(),
            versioned: true,
            columns: vec![
                TableColDecl { name: "id".into(), ty: "text".into(), nullable: false },
                TableColDecl { name: "slug".into(), ty: "text".into(), nullable: false },
            ],
            indexes: Vec::new(),
            file: Some(" telemetry.db ".into()),
        };
        bridge.ensure_tables("p1", std::slice::from_ref(&subset)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 2);
        assert_eq!(bridge.schemas.lock().unwrap().get(&key), Some(&v2));
        assert_eq!(
            bridge.ensured_tables.lock().unwrap().get(&cache_key),
            Some(&table_decl_to_spec(&subset).unwrap())
        );

        // Unchanged repeat = 0 RPCs; changed spec (v1, then v2) or another plugin = +1 RPC each.
        bridge.ensure_tables("p1", std::slice::from_ref(&subset)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 2);
        bridge.ensure_tables("p1", std::slice::from_ref(&v1)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 3);
        assert_eq!(bridge.schemas.lock().unwrap().get(&key), Some(&v2));
        bridge.ensure_tables("p1", std::slice::from_ref(&v2)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 4);
        bridge.ensure_tables("p1", std::slice::from_ref(&v2)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 4);
        bridge.ensure_tables("p2", std::slice::from_ref(&subset)).unwrap();
        assert_eq!(host.ensure_call_count(), before + 5);

        // After subset re-ensure, `store/table_put` and `store/table_patch` still handle `note`.
        bridge.ensure_tables("p1", std::slice::from_ref(&subset)).unwrap();
        let put2 = bridge
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_PUT,
                json!({
                    "table": "evo_items",
                    "pk": "2",
                    "row": { "id": "2", "slug": "two", "meta": { "b": 2 }, "note": "kept" },
                }),
            )
            .unwrap();
        assert_eq!(put2["row"]["columns"]["note"], json!("kept"));
        assert_eq!(put2["row"]["columns"]["meta"], json!({ "b": 2 }));
        let patched2 = bridge
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_PATCH,
                json!({ "table": "evo_items", "pk": "2", "fields": { "note": "kept-2" } }),
            )
            .unwrap();
        assert_eq!(patched2["row"]["columns"]["note"], json!("kept-2"));
    }

    #[test]
    fn ensure_tables_failed_evolution_and_cache_hit_merge_safety() {
        let store = impromptu_store::in_memory_store();
        let host = Arc::new(RecordingBridgeRpcHost::new(&store));
        let bridge = StorePluginBridge::with_rpc_host(host.clone());

        let v1 = TableDecl { versioned: false, ..sample_decl("guard_items") };
        let key = ("p1".to_string(), "guard_items".to_string());
        let cache_key = ("p1".to_string(), None, "guard_items".to_string());
        bridge.attach(&store, "lead", &[("p1".into(), vec![v1.clone()])], &[], &[]).unwrap();
        bridge
            .call_rpc(
                "p1",
                METHOD_STORE_TABLE_PUT,
                json!({
                    "table": "guard_items",
                    "pk": "1",
                    "row": { "id": "1", "slug": "one", "meta": null },
                }),
            )
            .unwrap();

        let mut v2 = v1.clone();
        v2.versioned = true;
        v2.columns.push(TableColDecl { name: "note".into(), ty: "text".into(), nullable: true });
        v2.indexes.push(TableIndexDecl {
            name: "idx_guard_items_note".into(),
            columns: vec!["note".into()],
            unique: false,
        });

        let assert_still_v1 = || {
            assert_eq!(bridge.schemas.lock().unwrap().get(&key), Some(&v1));
            assert_eq!(
                bridge.ensured_tables.lock().unwrap().get(&cache_key),
                Some(&table_decl_to_spec(&v1).unwrap())
            );
            let err = bridge
                .call_rpc(
                    "p1",
                    METHOD_STORE_TABLE_PATCH,
                    json!({ "table": "guard_items", "pk": "1", "fields": { "note": "nope" } }),
                )
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "{err:?}");
            assert!(err.message.contains("unknown column 'note'"), "{err:?}");
        };

        // Backend column-type mismatch (schema drift -> InternalError) leaves `v1` intact.
        let mut drift = v2.clone();
        drift.columns[1].ty = "int".into();
        let drift_err = bridge
            .call_rpc("p1", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [drift] }))
            .unwrap_err();
        assert_eq!(drift_err.code, RpcErrorCode::InternalError.code(), "{drift_err:?}");
        assert_still_v1();

        // Invalid column type rejected by `table_decl_to_spec` (InvalidParams) leaves `v1` intact.
        let mut bad_ty = v2.clone();
        bad_ty.columns.last_mut().unwrap().ty = "bogus".into();
        let bad_ty_err = bridge
            .call_rpc("p1", METHOD_STORE_ENSURE_TABLES, json!({ "tables": [bad_ty] }))
            .unwrap_err();
        assert_eq!(bad_ty_err.code, RpcErrorCode::InvalidParams.code(), "{bad_ty_err:?}");
        assert_still_v1();

        // RPC-returned InternalError and InvalidParams on `ensure_tables` leave `v1` intact.
        for code in [RpcErrorCode::InternalError, RpcErrorCode::InvalidParams] {
            *host.fail_ensure_table.lock().unwrap() =
                Some(("guard_items".into(), RpcError::new(code, "evolution rejected")));
            assert!(bridge.ensure_tables("p1", std::slice::from_ref(&v2)).is_err());
            assert_still_v1();
        }

        // File rebind on `v2` is rejected without calling `exec_bridge_rpc` or mutating `v1`.
        *host.fail_ensure_table.lock().unwrap() = None;
        let pre_rebind = host.ensure_call_count();
        let rebound_v2 = TableDecl { file: Some("telemetry.db".into()), ..v2.clone() };
        assert!(bridge.ensure_tables("p1", &[rebound_v2]).is_err());
        assert_eq!(host.ensure_call_count(), pre_rebind);
        assert_still_v1();

        // Cache-hit path also merges additively when `ensured_tables` already holds `v2`'s spec.
        bridge
            .ensured_tables
            .lock()
            .unwrap()
            .insert(cache_key.clone(), table_decl_to_spec(&v2).unwrap());
        let pre_hit = host.ensure_call_count();
        bridge.ensure_tables("p1", std::slice::from_ref(&v2)).unwrap();
        assert_eq!(host.ensure_call_count(), pre_hit);
        assert_eq!(bridge.schemas.lock().unwrap().get(&key), Some(&v2));

        // `Forbidden` on evolution evicts both `ensured_tables` and `schemas`.
        let mut v3 = v2;
        v3.columns.push(TableColDecl { name: "extra".into(), ty: "text".into(), nullable: true });
        *host.fail_ensure_table.lock().unwrap() =
            Some(("guard_items".into(), RpcError::new(RpcErrorCode::Forbidden, "revoked")));
        assert!(bridge.ensure_tables("p1", &[v3]).is_err());
        assert!(!bridge.schemas.lock().unwrap().contains_key(&key));
        assert!(!bridge.ensured_tables.lock().unwrap().contains_key(&cache_key));
    }
}

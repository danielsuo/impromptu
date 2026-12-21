//! Host plugin registry ([`PluginRecord`]), OOP descriptor publishing, and [`StorePluginBridge`]
//! backed by `impromptu_turn::plugin` descriptors and `impromptu_store`'s generic table RPC.

pub use impromptu_store::plugin_bridge::{
    ensure_plugin_tables, exec_store_table_rpc, extract_store_table_and_write, row_to_json,
    system_table_decl_to_spec, table_decl_to_spec, RowFormat, MAX_PLUGIN_TABLES,
};

use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    has_builtin_plugin,
    is_reserved_core_table,
    LayoutDescriptor,
    PluginSpec,
    PluginStoreBridge,
    TableAccessDecl,
    TableColDecl,
    TableDecl,
    TableIndexDecl,
    WidgetDescriptor,
};
use impromptu_store::rpc::{
    StoreEnsureTablesParams, StoreOkResult, METHOD_STORE_ENSURE_TABLES,
};

fn oop_col_decl(name: &str, ty: &str, nullable: bool) -> TableColDecl {
    TableColDecl { name: name.into(), ty: ty.into(), nullable }
}

/// Canonical `TableDecl` for the `"oop_widgets"` descriptor table published by OOP plugins and
/// consumed by `ui/`.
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
/// consumed by `ui/`.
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
use impromptu_store::{
    is_human_principal, is_store_principal, store_table, Caller, CommitOp, Handle, OrderBy, SqlVal,
    Store, StoreEvent, StoreNotification, StoreRecord, TableQuery, TableSchema, VersionedRow,
};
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

pub fn ensure_plugin_registry_tables(store: &Store) -> Result<(), String> {
    store.ensure_record_table::<PluginRecord>()
}

pub fn list_plugins(store: &Store) -> Result<Vec<VersionedRow<PluginRecord>>, String> {
    ensure_plugin_registry_tables(store)?;
    store.table_query_versioned::<PluginRecord>(
        TableQuery::where_eq("removed", false).order_by(OrderBy::asc("name")),
    )
}

pub fn seed_plugins_into_store(
    store: &Store,
    caller: &Caller,
    discovered: &[(PluginSpec, bool, String)],
) -> Result<(), String> {
    ensure_plugin_registry_tables(store)?;
    let existing_rows = store.table_query_versioned::<PluginRecord>(TableQuery::new())?;
    let by_name: BTreeMap<String, VersionedRow<PluginRecord>> =
        existing_rows.into_iter().map(|r| (r.name.clone(), r)).collect();
    for (spec, cfg_enabled, source) in discovered {
        if let Some(cur) = by_name.get(&spec.name) {
            if cur.removed {
                continue;
            }
            let next_enabled = if source == "builtin" || cur.source == "builtin" {
                *cfg_enabled
            } else {
                cur.enabled
            };
            let next = PluginRecord::from_spec(spec, next_enabled, false, &cur.source);
            if next != cur.record {
                store.table_put(caller, &next, Some(cur.version), false)?;
            }
        } else {
            let rec = PluginRecord::from_spec(spec, *cfg_enabled, false, source);
            store.table_put(caller, &rec, Some(0), false)?;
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
    store: &Store,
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
    store: &Store,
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
    store: &Store,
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

pub fn remove_plugin(store: &Store, caller: &Caller, name: &str) -> Result<bool, String> {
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

pub fn plugin_host_lock_path(store: &Store) -> Option<PathBuf> {
    store.path().map(|p| {
        let raw = p.to_string_lossy();
        if impromptu_store::is_remote_store_target(&raw) {
            let tag = raw.replace(['/', ':'], "_");
            impromptu_core::config::state_dir().join(format!("remote_{tag}.plugin-host.lock"))
        } else {
            PathBuf::from(format!("{}.plugin-host.lock", p.display()))
        }
    })
}

pub fn emit_plugin_event(
    store: &Store,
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

pub fn emit_plugin_status_event(store: &Store, status: Value) -> Result<StoreEvent, String> {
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
    store: &Store,
    wake: Arc<Notify>,
    stop: CancellationToken,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let mut sub = store.subscribe_all()?;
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
    store: &Store,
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

#[derive(Default)]
pub struct StorePluginBridge {
    target: OnceLock<(Store, String)>,
    schemas: Mutex<BTreeMap<(String, String), TableDecl>>,
    access: Mutex<BTreeMap<(String, String), TableAccessDecl>>,
    ensured_tables: Mutex<BTreeSet<(Option<String>, String)>>,
}

impl StorePluginBridge {
    pub fn attach(
        &self,
        store: &Store,
        actor: &str,
        tables: &[(String, Vec<TableDecl>)],
        widgets: &[WidgetDescriptor],
        layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        let _ = self.target.set((store.clone(), actor.to_string()));
        for (plugin, decls) in tables {
            self.ensure_tables(plugin, decls)?;
        }
        if !widgets.is_empty() || !layouts.is_empty() {
            self.publish_descriptors("agent", widgets, layouts)?;
        }
        Ok(())
    }

    pub fn attach_table_access(&self, plugin: &str, access: &[TableAccessDecl]) {
        let mut map = lock_or_recover(&self.access);
        for a in access {
            map.insert((plugin.to_string(), a.name.clone()), a.clone());
        }
    }
}

impl PluginStoreBridge for StorePluginBridge {
    fn ensure_tables(&self, plugin: &str, tables: &[TableDecl]) -> Result<(), String> {
        if tables.len() > MAX_PLUGIN_TABLES {
            return Err(format!("plugin '{plugin}' declares more than {MAX_PLUGIN_TABLES} tables"));
        }
        for t in tables {
            let low = t.name.trim().to_ascii_lowercase();
            if is_reserved_core_table(&low) {
                return Err(format!(
                    "plugin '{plugin}' cannot declare reserved Store table '{}'",
                    t.name
                ));
            }
        }
        {
            let mut map = lock_or_recover(&self.schemas);
            for t in tables {
                let key = (plugin.to_string(), t.name.clone());
                if let Some(prev) = map.get(&key) {
                    let prev_f = prev.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let new_f = t.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if prev_f != new_f {
                        return Err(format!(
                            "plugin '{plugin}' table '{}' is already bound to file {:?}, cannot rebind to {:?}",
                            t.name, prev_f, new_f
                        ));
                    }
                }
            }
            for t in tables {
                map.entry((plugin.to_string(), t.name.clone())).or_insert_with(|| t.clone());
            }
        }
        let Some((store, _)) = self.target.get() else {
            return Ok(());
        };
        for t in tables {
            let file_key = t.file.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let cache_key = (file_key.clone(), t.name.clone());
            if lock_or_recover(&self.ensured_tables).contains(&cache_key) {
                continue;
            }
            let spec = table_decl_to_spec(t)?;
            let already = {
                let mut ensured = lock_or_recover(&self.ensured_tables);
                !ensured.insert(cache_key.clone())
            };
            if already {
                continue;
            }
            let target_sib = match file_key.as_deref() {
                Some(f) => match store.open_sibling(f) {
                    Ok(sib) => sib,
                    Err(e) => {
                        lock_or_recover(&self.ensured_tables).remove(&cache_key);
                        return Err(e);
                    }
                },
                None => None,
            };
            let target_store = target_sib.as_ref().unwrap_or(store);
            if let Err(e) = target_store.ensure_table_spec(&spec) {
                lock_or_recover(&self.ensured_tables).remove(&cache_key);
                return Err(e);
            }
        }
        Ok(())
    }

    fn call_rpc(&self, plugin: &str, method: &str, params: Value) -> Result<Value, RpcError> {
        let Some((store, actor)) = self.target.get() else {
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
            return match store.node_get(id) {
                Ok(Some(n)) if !n.deleted => serde_json::to_value(n)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string())),
                Ok(_) => Ok(Value::Null),
                Err(e) => Err(RpcError::new(RpcErrorCode::InternalError, e)),
            };
        }
        if method == METHOD_STORE_ENSURE_TABLES {
            let mut req: StoreEnsureTablesParams = serde_json::from_value(params)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
            let req_file = req
                .file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            {
                let schemas = lock_or_recover(&self.schemas);
                for t in &mut req.tables {
                    let t_file = t.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if let Some(decl) = schemas.get(&(plugin.to_string(), t.name.clone())) {
                        let decl_file =
                            decl.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        if let Some(rf) = req_file.as_deref() {
                            if Some(rf) != decl_file {
                                return Err(RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    format!(
                                        "plugin '{plugin}': table '{}' is bound to file {:?}, not '{rf}'",
                                        t.name, decl_file
                                    ),
                                ));
                            }
                        }
                        if let Some(tf) = t_file {
                            if Some(tf) != decl_file {
                                return Err(RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    format!(
                                        "plugin '{plugin}': table '{}' is bound to file {:?}, not '{tf}'",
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
            self.ensure_tables(plugin, &req.tables)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            return Ok(json!(StoreOkResult { ok: true }));
        }
        let (table, _) = extract_store_table_and_write(method, &params)?;
        let decl = lock_or_recover(&self.schemas).get(&(plugin.to_string(), table.clone())).cloned();
        let access = lock_or_recover(&self.access).get(&(plugin.to_string(), table)).cloned();
        exec_store_table_rpc(
            store,
            actor,
            decl.as_ref(),
            access.as_ref(),
            method,
            params,
            RowFormat::Nested,
        )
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
        publish_plugin_descriptors(store, actor, widgets, layouts)
    }
}

/// Zero-SQLite OOP Store bridge alias for [`StorePluginBridge`].
pub type RpcPluginStoreBridge = StorePluginBridge;

#[cfg(test)]
mod tests {
    use super::*;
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
    use impromptu_store::{Caller, TableQuery};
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
        let slot = StorePluginBridge::default();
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
        let bridge = RpcPluginStoreBridge::default();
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
        let bridge = StorePluginBridge::default();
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
}

use super::*;

pub(crate) fn write_fixture_file(path: &Path, body: &str) {
    let parent_dir = path.parent().expect("fixture path has parent");
    fs::create_dir_all(parent_dir).expect("create fixture dir");
    fs::write(path, body.as_bytes()).expect("write fixture file");
}

pub(crate) fn write_exec_script(path: &Path, body: &str) {
    write_fixture_file(path, body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

pub(crate) fn write_plugin_cfg(cfg: &Path, pdir: &Path, oop: Option<(&str, &str)>) {
    let mut body = format!("[plugins]\npaths = [\"{}\"]\n", pdir.display());
    if let Some((name, extra)) = oop {
        body.push_str(&format!("\n[plugins.{name}]\n{extra}\n"));
    }
    write_fixture_file(cfg, &body);
}

#[allow(dead_code)]
#[derive(Default)]
pub(crate) struct MockStoreBridge {
    pub(crate) ensured: Mutex<Vec<(String, Vec<String>)>>,
    pub(crate) rows: Mutex<BTreeMap<String, BTreeMap<String, Value>>>,
    pub(crate) published_widgets: Mutex<Vec<WidgetDescriptor>>,
    pub(crate) published_layouts: Mutex<Vec<LayoutDescriptor>>,
}

impl PluginStoreBridge for MockStoreBridge {
    fn ensure_tables(&self, plugin: &str, tables: &[TableDecl]) -> Result<(), String> {
        let names = tables.iter().map(|t| t.name.clone()).collect();
        self.ensured.lock().unwrap().push((plugin.to_string(), names));
        for t in tables {
            self.rows.lock().unwrap().entry(t.name.clone()).or_default();
        }
        Ok(())
    }

    fn call_rpc(
        &self,
        _plugin: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, impromptu_host::rpc::RpcError> {
        use impromptu_host::rpc::{RpcError, RpcErrorCode};
        let table = params["table"]
            .as_str()
            .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "missing table"))?
            .to_string();
        let mut map = self.rows.lock().unwrap();
        let tbl = map.entry(table).or_default();
        let pk = params.get("pk").and_then(Value::as_str);
        match method {
            METHOD_STORE_TABLE_PUT => {
                let row = params.get("row").cloned().unwrap_or_else(|| json!({}));
                tbl.insert(pk.unwrap_or("k1").to_string(), row.clone());
                Ok(json!({ "row": row }))
            }
            METHOD_STORE_TABLE_GET => {
                Ok(json!({ "row": tbl.get(pk.unwrap_or("")).cloned() }))
            }
            METHOD_STORE_TABLE_QUERY => {
                let rows: Vec<Value> = tbl.values().cloned().collect();
                Ok(json!({ "rows": rows }))
            }
            METHOD_STORE_TABLE_PATCH => {
                let key = pk.unwrap_or("");
                let mut cur = tbl.get(key).cloned().unwrap_or_else(|| json!({}));
                if let (Some(obj), Some(fields)) =
                    (cur.as_object_mut(), params.get("fields").and_then(Value::as_object))
                {
                    for (k, v) in fields {
                        obj.insert(k.clone(), v.clone());
                    }
                }
                tbl.insert(key.to_string(), cur.clone());
                Ok(json!({ "row": cur }))
            }
            METHOD_STORE_TABLE_DELETE => {
                let existed = tbl.remove(pk.unwrap_or("")).is_some();
                Ok(json!({ "deleted": existed }))
            }
            other => Err(RpcError::new(
                RpcErrorCode::MethodNotFound,
                format!("unsupported store method {other}"),
            )),
        }
    }

    fn publish_descriptors(
        &self,
        _plugin: &str,
        widgets: &[WidgetDescriptor],
        layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        self.published_widgets.lock().unwrap().extend(widgets.iter().cloned());
        self.published_layouts.lock().unwrap().extend(layouts.iter().cloned());
        Ok(())
    }
}

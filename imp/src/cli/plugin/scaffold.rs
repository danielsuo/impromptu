//! One-shot plugin tool testing against an ephemeral Store (`imp pkg test`).

use super::resolve_test_plugin_spec;
use impromptu_core::plugin::Capability;
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::OutputTurnExt;
use impromptu_services::plugin_bridge::StorePluginBridge;
use impromptu_store::open_store_path;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

pub(super) async fn cmd_test(
    target: &str,
    tool: &str,
    args_raw: &str,
    cfg: Option<&Path>,
) -> Result<(), String> {
    let mut spec = resolve_test_plugin_spec(target, cfg)?;
    let args: Value = serde_json::from_str(args_raw)
        .map_err(|e| format!("invalid JSON tool arguments: {e}"))?;
    if !args.is_object() {
        return Err("tool arguments must be a JSON object".into());
    }
    if !spec.tools.iter().any(|t| t.name == tool) {
        let avail: Vec<&str> = spec.tools.iter().map(|t| t.name.as_str()).collect();
        return Err(format!(
            "plugin '{}' has no tool '{tool}' (available: {})",
            spec.name,
            if avail.is_empty() { "none".into() } else { avail.join(", ") }
        ));
    }
    spec.allowed.0.insert(Capability::Tools);
    spec.allowed.0.insert(Capability::Tables);
    for t in &spec.tables {
        if !spec.tables_allow.contains(&t.name) {
            spec.tables_allow.push(t.name.clone());
        }
    }

    let tmp = tempfile::tempdir().map_err(|e| format!("failed to create temp Store dir: {e}"))?;
    let db_path = tmp.path().join("plugin-test-store.db");
    let store = open_store_path(&db_path)
        .map_err(|e| format!("failed to open temp Store '{}': {e}", db_path.display()))?;
    let bridge = Arc::new(StorePluginBridge::with_rpc_host(
        crate::default_plugin_bridge_rpc_host(store.clone()),
    ));
    bridge.attach(&store, "imp-plugin-test", &[], &[], &[])?;

    let mut probe = spec.clone();
    if probe.groups.is_empty() && probe.default_enabled == Some(false) {
        probe.default_enabled = Some(true);
    }
    let mut oop = ExecPlugins::from_specs(vec![probe])
        .with_agent_id("imp-plugin-test")
        .with_store_bridge(bridge.clone());
    oop.prepare().await?;
    bridge.attach(
        &store,
        "imp-plugin-test",
        &oop.declared_tables_by_plugin(),
        &oop.widget_descriptors(),
        &oop.layout_descriptors(),
    )?;

    let call_res = match oop.plugin_proxy(&spec.name) {
        Some(proxy) => proxy.call_tool(tool, args, 0, false, None).await,
        None => Err(format!("plugin '{}' failed to start subprocess", spec.name)),
    };
    oop.shutdown().await;

    let out = call_res?;
    if let Some(txt) = out.as_text().map(str::to_owned).as_deref().filter(|s| !s.is_empty()) {
        println!("{txt}");
    } else if !out.parts().is_empty() {
        println!("{}", serde_json::to_string_pretty(&out.parts()).map_err(|e| e.to_string())?);
    } else {
        println!("{}", json!({ "ok": true }));
    }
    Ok(())
}

//! Starter plugin scaffolding (`imp plugin init`) and one-shot tool testing (`imp plugin test`).

use super::resolve_test_plugin_spec;
use impromptu_core::plugin::{validate_plugin_name, Capability};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::OutputTurnExt;
use impromptu_services::plugin_bridge::StorePluginBridge;
use impromptu_store::open_store_path;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) fn cmd_init(raw_name: &str, dir: Option<&Path>) -> Result<(), String> {
    let name = validate_plugin_name(raw_name)?;
    let root = dir.map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(&name));
    let manifest_path = root.join("plugin.toml");
    if manifest_path.exists() {
        return Err(format!("plugin manifest already exists: {}", manifest_path.display()));
    }
    std::fs::create_dir_all(root.join("skills").join(&name))
        .map_err(|e| format!("failed to create plugin directories in {}: {e}", root.display()))?;

    let manifest = format!(
        "name = \"{name}\"\n\
         version = \"0.1.0\"\n\
         rpc_version = 1\n\
         description = \"Starter Impromptu plugin.\"\n\
         cmd = [\"sh\", \"run.sh\"]\n\
         handshake = true\n\
         handshake_timeout_ms = 5000\n\
         \n\
         [[tools]]\n\
         name = \"hello\"\n\
         description = \"Return a greeting for the given name.\"\n\
         \n\
         [tools.parameters]\n\
         type = \"object\"\n\
         additionalProperties = false\n\
         \n\
         [tools.parameters.properties.name]\n\
         type = \"string\"\n\
         description = \"Name to greet\"\n"
    );
    let script = concat!(
        "#!/bin/sh\n",
        "set -eu\n",
        "while IFS= read -r line || [ -n \"$line\" ]; do\n",
        "    [ -z \"$line\" ] && continue\n",
        "    req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n",
        "    case \"$line\" in\n",
        "        *'\"method\":\"plugin/hello\"'*)\n",
        "            [ -n \"$req_id\" ] && printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"rpc_version\":1}}\\n' \"$req_id\"\n",
        "            ;;\n",
        "        *'\"method\":\"tools/call\"'*)\n",
        "            case \"$line\" in\n",
        "                *'\"name\":\"hello\"'*)\n",
        "                    who=$(printf '%s' \"$line\" | sed -n 's/.*\"args\":{[^}]*\"name\":\"\\([^\"]*\\)\".*/\\1/p')\n",
        "                    [ -z \"$who\" ] && who='world'\n",
        "                    who_esc=$(printf '%s' \"$who\" | sed 's/\\\\/\\\\\\\\/g; s/\"/\\\\\"/g')\n",
        "                    [ -n \"$req_id\" ] && printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"text\":\"Hello, %s!\"}}\\n' \"$req_id\" \"$who_esc\"\n",
        "                    ;;\n",
        "                *)\n",
        "                    [ -n \"$req_id\" ] && printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32601,\"message\":\"unknown tool\"}}\\n' \"$req_id\"\n",
        "                    ;;\n",
        "            esac\n",
        "            ;;\n",
        "        *'\"method\":\"plugin/shutdown\"'*)\n",
        "            break\n",
        "            ;;\n",
        "        *)\n",
        "            [ -n \"$req_id\" ] && printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{}}\\n' \"$req_id\"\n",
        "            ;;\n",
        "    esac\n",
        "done\n",
    );
    let skill_md = format!(
        "---\n\
         name: {name}\n\
         description: Starter skill bundled with the {name} plugin.\n\
         ---\n\n\
         # {name}\n\n\
         Use the `hello` tool when asked to greet someone from `{name}`.\n"
    );
    std::fs::write(&manifest_path, manifest)
        .map_err(|e| format!("failed to write {}: {e}", manifest_path.display()))?;
    let script_path = root.join("run.sh");
    std::fs::write(&script_path, script)
        .map_err(|e| format!("failed to write {}: {e}", script_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("failed to chmod {}: {e}", script_path.display()))?;
    }
    let skill_path = root.join("skills").join(&name).join("SKILL.md");
    std::fs::write(&skill_path, skill_md)
        .map_err(|e| format!("failed to write {}: {e}", skill_path.display()))?;

    println!("Initialized starter plugin '{name}' in {}", root.display());
    println!("Next: imp plugin test {} hello '{{\"name\":\"world\"}}'", root.display());
    Ok(())
}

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
    let bridge = Arc::new(StorePluginBridge::default());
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

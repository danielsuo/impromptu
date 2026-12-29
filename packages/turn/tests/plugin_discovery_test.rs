use impromptu_turn::ContextTurnExt;
use super::*;

#[tokio::test]
async fn default_deny_and_manifest_validation() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/guard");
    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"
name = "guard"
[[tools]]
name = "secret_tool"
description = "should be denied"

[[callbacks]]
pattern = "turn.start"
mode = "blocking"

[[widgets]]
kind = "g_panel"
title = "Guard"
entry = "widget.js"

[[layouts]]
name = "ops"
path = "layouts/ops.tmux"

[[tables]]
name = "guard_logs"
primary_key = "id"
[[tables.columns]]
name = "id"
type = "text"
"#,
    );
    write_fixture_file(&pdir.join("widget.js"), "export default {};\n");
    write_fixture_file(&pdir.join("layouts/ops.tmux"), "new-session\n");
    write_fixture_file(
        &pdir.join("skills/sec/SKILL.md"),
        "---\nname: sec\ndescription: secret skill\n---\nsecret body\n",
    );

    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, None);

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    assert!(oop.declared_tables_by_plugin().is_empty());
    assert!(oop.widget_descriptors().is_empty());
    assert!(oop.layout_descriptors().is_empty());

    let (mut ctx, _) = s_ctx(vec![reply_text("ok")]);
    oop.register(&mut ctx);
    assert!(ctx.funcs.iter().all(|f| f.name != "secret_tool" && f.name != "oop.guard"));
    assert!(ctx.plugin_state_get("oop.widgets").is_none());
    assert!(ctx.plugin_state_get("oop.layouts").is_none());
    assert!(ctx.plugin_state_get("skills.bundled").is_none());

    // One-shot command on high-frequency model.chunk must fail manifest validation.
    let bad_dir = dir.path().join("plugs/bad");
    write_fixture_file(
        &bad_dir.join("plugin.toml"),
        r#"
name = "bad"
[[callbacks]]
pattern = "model.chunk"
mode = "observe"
command = ["echo", "hi"]
"#,
    );
    write_plugin_cfg(&cfg, &bad_dir, None);
    let err = ExecPlugins::load_from_config(Some(&cfg)).err().expect("expected error");
    assert!(err.contains("disallowed"), "unexpected err: {err}");
}

#[test]
fn protocol_schema_exports_manifest_wire_and_capability_schemas() {
    let schema = protocol_schema();
    assert_eq!(schema["rpc_version"], CORE_PLUGIN_RPC_VERSION);

    let manifest_props = schema["manifest"]["properties"].as_object().expect("manifest properties");
    for key in [
        "name",
        "rpc_version",
        "cmd",
        "handshake",
        "skills",
        "tools",
        "callbacks",
        "widgets",
        "layouts",
        "tables",
    ] {
        assert!(manifest_props.contains_key(key), "missing manifest property '{key}'");
    }

    let cap_enum = schema["capability"]["enum"].as_array().expect("capability enum");
    for cap in ["tools", "events.blocking", "widgets", "layouts", "tables"] {
        assert!(cap_enum.iter().any(|v| v == cap), "missing capability '{cap}'");
    }

    let methods = all_contract_methods();
    for m in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_MODEL_COMPLETE,
        METHOD_EVENT_HANDLE,
        METHOD_EVENT_OBSERVE,
        METHOD_EVENT_EMIT,
    ] {
        assert!(methods.iter().any(|spec| spec.method == m), "missing core::rpc MethodSpec '{m}'");
    }
    for domain_m in [
        "store/table_put",
        "store/open",
        "tape/load",
        "context/compact",
        "skill/read",
        "widget/action",
    ] {
        assert!(
            !methods.iter().any(|spec| spec.method == domain_m),
            "domain method '{domain_m}' must live in its owning plugin crate, not host"
        );
    }
}

#[test]
fn rpc_version_mismatch_is_rejected_and_unmatched_consumes_warns_at_startup() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/badver");
    write_fixture_file(
        &pdir.join("plugin.toml"),
        "name = \"badver\"\nrpc_version = 99\n",
    );
    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, None);
    let err = ExecPlugins::load_from_config(Some(&cfg)).err().expect("expected rpc_version mismatch");
    assert!(err.contains("rpc_version=99"), "unexpected err: {err}");
}

#[test]
fn autodiscovers_and_dedups_skills_and_layouts_plus_shared_roots() {
    let dir = TempDir::new().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let pdir = cfg_dir.join("plugs/auto");
    let outside = dir.path().join("outside");
    write_fixture_file(&outside.join("secret.md"), "secret\n");
    write_fixture_file(&outside.join("secret.tmux"), "new-session -n leak\n");

    write_fixture_file(
        &pdir.join("skills/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: a\n---\nalpha body\n",
    );
    write_fixture_file(
        &pdir.join("skills/beta/SKILL.md"),
        "---\nname: beta\ndescription: b\n---\nbeta body\n",
    );
    write_fixture_file(&pdir.join("layouts/main.tmux"), "new-session -n main\n");
    write_fixture_file(&pdir.join("layouts/custom_file.tmux"), "new-session -n custom\n");
    write_fixture_file(&pdir.join("panel.html"), "<div>hi</div>\n");
    #[cfg(unix)]
    {
        fs::create_dir_all(pdir.join("skills/escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), pdir.join("skills/escape/SKILL.md"))
            .unwrap();
        std::os::unix::fs::symlink(outside.join("secret.tmux"), pdir.join("layouts/escape.tmux"))
            .unwrap();
    }

    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"
name = "auto"
skills = [
  "skills/alpha/SKILL.md",
  { name = "beta", description = "override", path = "skills/beta/SKILL.md", tags = ["t"] },
]
[[widgets]]
kind = "panel"
title = "Panel"
entry = "panel.html"
[[layouts]]
name = "custom-alias"
path = "layouts/custom_file.tmux"
"#,
    );

    let cfg = cfg_dir.join("config.toml");
    write_fixture_file(&cfg, "[plugins]\npaths = [\"plugs/auto/plugin.toml\"]\n");

    let roots = impromptu_core::plugin::plugin_roots_from_config(Some(&cfg)).unwrap();
    assert_eq!(roots, vec![pdir.clone()]);

    let oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    let specs = oop.specs();
    assert_eq!(specs.len(), 1);
    assert_eq!(
        specs[0].skill_paths.len(),
        1,
        "only alpha path, beta via Decl: {:?}",
        specs[0].skill_paths
    );
    assert!(specs[0].skill_paths[0].ends_with("skills/alpha/SKILL.md"));
    assert_eq!(specs[0].skills.len(), 1);
    assert_eq!(specs[0].skills[0].name, "beta");

    let layout_names: Vec<&str> = specs[0].layouts.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(layout_names, vec!["custom-alias", "main"]);

    // static_ui_descriptors respects enforce_allow=true (default-deny) vs enforce_allow=false (UI
    // discovery).
    let (w_denied, l_denied) = oop.static_ui_descriptors(true).unwrap();
    assert!(w_denied.is_empty() && l_denied.is_empty());
    let (w_all, l_all) = oop.static_ui_descriptors(false).unwrap();
    assert_eq!(w_all.len(), 1);
    assert_eq!(w_all[0].mode, WidgetMode::Iframe);
    assert_eq!(l_all.len(), 2);
}

#[tokio::test]
async fn bundle_auto_discovers_panes_and_windows_beating_layouts_deterministically() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/bundle");

    // Co-located panes/ (module js, iframe html, json descriptor) + explicit [[widgets]] dedupe.
    write_fixture_file(&pdir.join("panes/alpha.js"), "window.TMUX_WIDGETS['alpha'] = () => {};\n");
    write_fixture_file(&pdir.join("panes/beta.html"), "<p>beta</p>\n");
    write_fixture_file(
        &pdir.join("panes/gamma/pane.json"),
        r#"{"title":"Gamma Pane","entry":"entry.js","subscribes":["g.tick"]}"#,
    );
    write_fixture_file(
        &pdir.join("panes/gamma/entry.js"),
        "window.TMUX_WIDGETS['gamma'] = () => {};\n",
    );

    // Both windows/shared.tmux and layouts/shared.tmux exist -> windows/ must win deterministically.
    write_fixture_file(&pdir.join("windows/shared.tmux"), "new-session -n from-windows\n");
    write_fixture_file(&pdir.join("layouts/shared.tmux"), "new-session -n from-layouts\n");
    write_fixture_file(
        &pdir.join("windows/json_win.json"),
        r#"{"title":"JSON Win","panes":[{"kind":"alpha"}]}"#,
    );
    write_fixture_file(&pdir.join("layouts/legacy_only.tmux"), "new-session -n legacy\n");

    write_fixture_file(
        &pdir.join("plugin.toml"),
        "name = \"bundle\"\n[[widgets]]\nkind = \"explicit_w\"\ntitle = \"Explicit\"\nentry = \"panes/alpha.js\"\n",
    );

    let cfg = dir.path().join("config.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("bundle", r#"allow = ["widgets", "layouts"]"#)));

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();

    let widgets = oop.widget_descriptors();
    let kinds: Vec<&str> = widgets.iter().map(|w| w.kind.as_str()).collect();
    // explicit_w uses panes/alpha.js, so alpha is deduped by entry path; beta & gamma auto-discovered.
    assert_eq!(kinds, vec!["explicit_w", "beta", "gamma"], "widgets={widgets:?}");
    assert_eq!(widgets[1].mode, WidgetMode::Iframe);
    assert_eq!(widgets[2].title, "Gamma Pane");
    assert_eq!(widgets[2].subscribes, vec!["g.tick"]);

    let layouts = oop.layout_descriptors();
    let by_name: BTreeMap<&str, &str> =
        layouts.iter().map(|l| (l.name.as_str(), l.path.as_str())).collect();
    assert_eq!(by_name.len(), 3, "layouts={layouts:?}");
    assert!(
        by_name["shared"].ends_with("windows/shared.tmux"),
        "windows/ must beat layouts/: {by_name:?}"
    );
    assert!(by_name["json_win"].ends_with("windows/json_win.json"), "{by_name:?}");
    assert!(by_name["legacy_only"].ends_with("layouts/legacy_only.tmux"), "{by_name:?}");

    // Bundle named "local" is reserved and rejected.
    let local_dir = dir.path().join("plugs/local");
    write_fixture_file(&local_dir.join("plugin.toml"), "name = \"local\"\n");
    let err = ExecPlugins::load_with_roots(None, &[local_dir]).err().expect("must reject 'local'");
    assert!(err.contains("reserved"), "err={err}");
}

#[test]
fn strict_and_tolerant_discovery_share_missing_manifest_and_invalid_path_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let valid = dir.path().join("valid_p");
    let missing_manifest = dir.path().join("missing_p");
    fs::create_dir_all(&valid).unwrap();
    fs::create_dir_all(&missing_manifest).unwrap();
    write_fixture_file(&valid.join("plugin.toml"), "name = \"valid_p\"\n");

    let (specs, issues) = impromptu_core::plugin::load_specs_from_paths_tolerant(
        &[valid.clone(), missing_manifest.clone()],
        None,
    );
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "valid_p");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].code, "plugin_manifest_missing");

    let strict_err =
        impromptu_core::plugin::load_specs_from_paths(&[valid.clone(), missing_manifest], None)
            .unwrap_err();
    assert!(strict_err.contains("missing plugin manifest"), "err={strict_err}");

    let cfg = dir.path().join("cfg.toml");
    write_fixture_file(&cfg, "[plugins]\npaths = [\"\"]\n");
    let report = impromptu_core::plugin::discover_config_and_root_plugins_tolerant(
        Some(&cfg),
        std::slice::from_ref(&valid),
    );
    assert_eq!(report.plugins.len(), 1);
    assert_eq!(report.plugins[0].0.name, "valid_p");
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.issues[0].code, "plugin_path_invalid");

    let cfg_err =
        impromptu_core::plugin::discover_config_and_root_plugins(Some(&cfg), std::slice::from_ref(&valid))
            .unwrap_err();
    assert!(cfg_err.contains("invalid plugin path"), "err={cfg_err}");
}

#[tokio::test]
async fn consumes_emits_contract_validation() {
    let dir = TempDir::new().unwrap();
    let consumer = dir.path().join("consumer");
    let producer = dir.path().join("producer");
    write_fixture_file(
        &consumer.join("plugin.toml"),
        r#"
name = "consumer"
consumes = ["turn.start", "model.error", "trace.*", "trace.model", "steer", "external", "custom.tick"]
[[callbacks]]
pattern = "custom.tick"
mode = "observe"
"#,
    );
    write_fixture_file(
        &producer.join("plugin.toml"),
        r#"
name = "producer"
emits = ["custom.tick"]
"#,
    );

    // Enabled producer satisfies consumes at both discovery and ExecPlugins::prepare.
    let mut oop_ok =
        ExecPlugins::load_with_roots(None, &[consumer.clone(), producer.clone()]).unwrap();
    oop_ok.prepare().await.unwrap();
    assert!(impromptu_core::plugin::discover_config_and_root_plugins(None, &[consumer, producer]).is_ok());

    // Empty consumes entry is rejected.
    let empty_topic = dir.path().join("empty_topic");
    write_fixture_file(
        &empty_topic.join("plugin.toml"),
        "name = \"empty_topic\"\nconsumes = [\"   \"]\n",
    );
    let mut oop_empty = ExecPlugins::load_with_roots(None, &[empty_topic]).unwrap();
    assert!(oop_empty.prepare().await.err().unwrap().contains("empty consumes"));
}

#[test]
fn discovers_builtin_plugins_with_explicit_config_override_precedence() {
    let dir = TempDir::new().unwrap();
    let cfg_plug = dir.path().join("fs_override");
    let builtin_fs = dir.path().join("builtin_fs");
    let builtin_shell = dir.path().join("builtin_shell");
    write_fixture_file(&cfg_plug.join("plugin.toml"), "name = \"fs\"\nversion = \"9.9.9\"\n");
    write_fixture_file(&builtin_fs.join("plugin.toml"), "name = \"fs\"\nversion = \"0.1.0\"\n");
    write_fixture_file(
        &builtin_shell.join("plugin.toml"),
        "name = \"shell\"\nemits = [\"shell.exec\"]\n",
    );
    let cfg = dir.path().join("config.toml");
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [{}]\n",
            serde_json::to_string(&cfg_plug.to_string_lossy()).unwrap()
        ),
    );
    let rep = impromptu_core::plugin::discover_config_root_and_builtin_plugins_tolerant(
        Some(&cfg),
        &[],
        &[builtin_fs, builtin_shell],
    );
    assert!(rep.issues.is_empty(), "issues={:?}", rep.issues);
    assert_eq!(rep.plugins.len(), 2);
    let fs_entry = rep.plugins.iter().find(|(s, _, _)| s.name == "fs").unwrap();
    assert_eq!(fs_entry.2, "config");
    assert_eq!(fs_entry.0.version.as_deref(), Some("9.9.9"));
    let shell_entry = rep.plugins.iter().find(|(s, _, _)| s.name == "shell").unwrap();
    assert_eq!(shell_entry.2, "builtin");
    assert!(shell_entry.1);
}

#[test]
fn builtin_plugins_inherit_manifest_capabilities_when_policy_omitted() {
    let dir = TempDir::new().unwrap();
    let builtin_fs = dir.path().join("fs");
    let builtin_shell = dir.path().join("shell");
    write_fixture_file(
        &builtin_fs.join("plugin.toml"),
        "name = \"fs\"\n[capabilities]\nallow = [\"tools\", \"events.emit\"]\nemit_allow = [\"fs.changed\"]\nallow_in_subagent = true\n",
    );
    write_fixture_file(
        &builtin_shell.join("plugin.toml"),
        "name = \"shell\"\n[capabilities]\nallow = [\"tools\"]\nallow_in_subagent = true\n",
    );
    let cfg = dir.path().join("config.toml");
    write_fixture_file(&cfg, "[plugins]\npaths = []\n");
    let rep = impromptu_core::plugin::discover_config_root_and_builtin_plugins_tolerant(
        Some(&cfg),
        &[],
        &[builtin_fs, builtin_shell],
    );
    assert!(rep.issues.is_empty(), "issues={:?}", rep.issues);
    assert_eq!(rep.plugins.len(), 2);
    for name in ["fs", "shell"] {
        let (spec, enabled, src) = rep.plugins.iter().find(|(s, _, _)| s.name == name).unwrap();
        assert_eq!(src, "builtin");
        assert!(*enabled);
        assert!(spec.allowed.0.contains(&impromptu_core::plugin::Capability::Tools), "{name}: {:?}", spec.allowed);
        assert!(spec.allow_in_subagent, "{name} should allow_in_subagent");
    }
}

#[tokio::test]
async fn widget_decl_spec_and_commands_manifest_discovery_gating_and_rpc_hello() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/ui_ext");
    write_fixture_file(
        &pdir.join("panes/inline_coloc.json"),
        r#"{"kind":"coloc_card","title":"Colocated Card","spec":{"kind":"kpi","value":"42"}}"#,
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        r#"name = "ui_ext"
version = "0.1.0"

[capabilities]
allow = ["widgets"]

[[widgets]]
kind = "live_metrics"
title = "Live Metrics"
spec = { kind = "table", title = "Metrics", columns = ["key", "val"] }

[[commands]]
id = "open-metrics"
title = "Open Metrics"
subtitle = "Plugin"
kind = "open_window"
target = "ui_ext:live_metrics"
shortcut = "Mod+Shift+M"
aliases = ["metrics", "stats"]
payload = { refresh = true }
"#,
    );

    // 1. Default-deny: without [plugins.ui_ext], commands & widgets are gated out.
    let cfg_denied = dir.path().join("denied.toml");
    write_plugin_cfg(&cfg_denied, &pdir, None);
    let mut exec_denied = ExecPlugins::load_from_config(Some(&cfg_denied)).unwrap();
    assert!(exec_denied.static_command_descriptors(true).unwrap().is_empty());
    exec_denied.prepare().await.unwrap();
    assert!(exec_denied.command_descriptors().is_empty());
    assert!(exec_denied.widget_descriptors().is_empty());
    let (mut ctx, _) = s_ctx(vec![reply_text("ok")]);
    exec_denied.register(&mut ctx);
    let summary = &ctx.plugin_state_get("oop.plugins").unwrap();
    assert!(summary[0]["denied"].as_array().unwrap().iter().any(|x| x == "commands"));

    // 2. Granted [plugins.ui_ext] with allow=["widgets"] exposes WidgetDescriptor.spec + CommandDescriptor.
    let cfg_ok = dir.path().join("ok.toml");
    write_plugin_cfg(&cfg_ok, &pdir, Some(("ui_ext", "allow = [\"widgets\"]")));
    let mut exec_ok = ExecPlugins::load_from_config(Some(&cfg_ok)).unwrap();
    let static_cmds = exec_ok.static_command_descriptors(true).unwrap();
    assert_eq!(static_cmds.len(), 1);
    assert_eq!(static_cmds[0].plugin, "ui_ext");
    assert_eq!(static_cmds[0].id, "open-metrics");
    assert_eq!(static_cmds[0].shortcut.as_deref(), Some("Mod+Shift+M"));
    assert_eq!(static_cmds[0].aliases, vec!["metrics", "stats"]);
    assert_eq!(static_cmds[0].payload, Some(json!({ "refresh": true })));

    exec_ok.prepare().await.unwrap();
    let widgets = exec_ok.widget_descriptors();
    assert_eq!(widgets.len(), 2);
    let live = widgets.iter().find(|w| w.kind == "live_metrics").unwrap();
    assert_eq!(live.mode, WidgetMode::Spec);
    assert_eq!(live.spec.as_ref().unwrap()["kind"], "table");
    let coloc = widgets.iter().find(|w| w.kind == "coloc_card").unwrap();
    assert_eq!(coloc.mode, WidgetMode::Spec);
    assert_eq!(coloc.spec.as_ref().unwrap()["value"], "42");
    assert_eq!(exec_ok.command_descriptors(), static_cmds);
    exec_ok.shutdown().await;

    // 3. Invalid [[commands]] manifests fail cleanly.
    for (label, cmds_toml) in [
        ("bad id", "[[commands]]\nid = \"bad id\"\ntitle = \"X\"\n"),
        ("empty title", "[[commands]]\nid = \"ok-id\"\ntitle = \"  \"\n"),
        ("empty alias", "[[commands]]\nid = \"ok-id\"\ntitle = \"Ok\"\naliases = [\"\"]\n"),
        (
            "duplicate id",
            "[[commands]]\nid = \"dup\"\ntitle = \"One\"\n[[commands]]\nid = \"dup\"\ntitle = \"Two\"\n",
        ),
    ] {
        let bad_dir = dir.path().join(format!("bad_{}", label.replace(' ', "_")));
        write_fixture_file(
            &bad_dir.join("plugin.toml"),
            &format!("name = \"bad\"\ncmd = [\"sh\", \"-c\", \"true\"]\n{cmds_toml}"),
        );
        let bad_cfg = dir.path().join(format!("bad_{}.toml", label.replace(' ', "_")));
        write_plugin_cfg(&bad_cfg, &bad_dir, None);
        assert!(ExecPlugins::load_from_config(Some(&bad_cfg)).is_err(), "{label} should fail");
    }
}

#[tokio::test]
async fn oop_plugin_hello_projects_widget_spec_and_commands() {
    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/rpc_ui");
    let script = pdir.join("run.sh");
    write_exec_script(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"name":"rpc_ui","rpc_version":1,"widgets":[{"kind":"rpc_table","title":"RPC Table","spec":{"kind":"table","rows":[[1,2]]}}],"commands":[{"id":"open-rpc","title":"Open RPC","kind":"open_window","target":"rpc_ui:rpc_table","shortcut":"Mod+R","aliases":["rpc"]}]}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
    );
    write_fixture_file(
        &pdir.join("plugin.toml"),
        "name = \"rpc_ui\"\nrpc_version = 1\ncmd = [\"./run.sh\"]\n\n[[commands]]\nid = \"open-rpc\"\ntitle = \"Manifest Placeholder\"\n",
    );
    let cfg = dir.path().join("cfg.toml");
    write_plugin_cfg(&cfg, &pdir, Some(("rpc_ui", "allow = [\"widgets\"]")));

    let mut exec = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    exec.prepare().await.unwrap();

    let widgets = exec.widget_descriptors();
    assert_eq!(widgets.len(), 1);
    assert_eq!(widgets[0].kind, "rpc_table");
    assert_eq!(widgets[0].mode, WidgetMode::Spec);
    assert_eq!(widgets[0].spec.as_ref().unwrap()["rows"], json!([[1, 2]]));

    let cmds = exec.command_descriptors();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].id, "open-rpc");
    assert_eq!(cmds[0].title, "Open RPC");
    assert_eq!(cmds[0].shortcut.as_deref(), Some("Mod+R"));
    assert_eq!(cmds[0].aliases, vec!["rpc"]);

    exec.shutdown().await;
}

#[tokio::test]
async fn cross_plugin_tables_ownership_and_access_contracts() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("cfg.toml");
    let p_owner1 = dir.path().join("plugs/owner1");
    let p_owner2 = dir.path().join("plugs/owner2");
    let p_reader = dir.path().join("plugs/reader");

    let table_decl = r#"
name = "owner1"
rpc_version = 1
cmd = ["/bin/true"]

[capabilities]
allow = ["tables"]

[[tables]]
name = "shared_notes"
primary_key = "id"

[[tables.columns]]
name = "id"
type = "text"
"#;
    write_fixture_file(&p_owner1.join("plugin.toml"), table_decl);
    write_fixture_file(
        &p_owner2.join("plugin.toml"),
        &table_decl.replace("name = \"owner1\"", "name = \"owner2\""),
    );
    write_fixture_file(
        &p_reader.join("plugin.toml"),
        r#"
name = "reader"
rpc_version = 1
cmd = ["/bin/true"]

[capabilities]
allow = ["tables"]

[[tables]]
name = "shared_notes"
access = "read"
"#,
    );

    // 1. Duplicate [[tables]] ownership across two enabled plugins fails closed at prepare().
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.owner1]\nenabled = true\ngrant_manifest = true\n\n[plugins.owner2]\nenabled = true\ngrant_manifest = true\n",
            p_owner1.display(),
            p_owner2.display()
        ),
    );
    let mut oop_dup = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    let err_dup = oop_dup.prepare().await.unwrap_err();
    assert!(
        err_dup.contains("duplicate [[tables]] owner for 'shared_notes'"),
        "expected duplicate table owner error, got {err_dup}"
    );

    // 2. [[tables]] access targeting an unowned/unknown table fails closed at prepare().
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.reader]\nenabled = true\ngrant_manifest = true\n",
            p_reader.display()
        ),
    );
    let mut oop_unknown = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    let err_unknown = oop_unknown.prepare().await.unwrap_err();
    assert!(
        err_unknown.contains("unknown/unowned table 'shared_notes'"),
        "expected unknown/unowned table error, got {err_unknown}"
    );
}

#[tokio::test]
async fn startup_hello_methods_rejects_schema_drift_and_missing_surface() {
    let dir = TempDir::new().unwrap();

    // 1. Schema drift on tools/call in HelloReply.methods must fail ExecPlugins::prepare().
    let p_drift = dir.path().join("plugs/drift");
    let s_drift = p_drift.join("run.sh");
    write_exec_script(
        &s_drift,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"name":"drift","rpc_version":1,"methods":[{"method":"plugin/hello","input_schema":{},"output_schema":{}},{"method":"plugin/shutdown","input_schema":{},"output_schema":{}},{"method":"tools/call","input_schema":{"type":"string"},"output_schema":{}}]}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
    );
    write_fixture_file(&p_drift.join("plugin.toml"), "name = \"drift\"\nrpc_version = 1\ncmd = [\"./run.sh\"]\n");
    let cfg_drift = dir.path().join("drift.toml");
    write_plugin_cfg(&cfg_drift, &p_drift, Some(("drift", "allow = [\"tools\"]")));
    let mut exec_drift = ExecPlugins::load_from_config(Some(&cfg_drift)).unwrap();
    let err_drift = exec_drift.prepare().await.expect_err("schema drift should fail prepare");
    assert!(err_drift.contains("schema drift"), "unexpected err: {err_drift}");

    // 2. Exposing [[tools]] while HelloReply.methods omits tools/call must fail prepare().
    let p_surf = dir.path().join("plugs/surf");
    let s_surf = p_surf.join("run.sh");
    let hello_spec = impromptu_turn::plugin::contract_method_spec("plugin/hello").unwrap();
    let shut_spec = impromptu_turn::plugin::contract_method_spec("plugin/shutdown").unwrap();
    let hello_line = serde_json::to_string(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "name": "surf",
            "rpc_version": 1,
            "methods": [hello_spec, shut_spec]
        }
    }))
    .unwrap();
    let hello_path = p_surf.join("hello_reply.json");
    write_fixture_file(&hello_path, &format!("{hello_line}\n"));
    write_exec_script(
        &s_surf,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      cat '{}'
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"ok":true}}}}\n'
      exit 0
      ;;
  esac
done
"#,
            hello_path.display()
        ),
    );
    write_fixture_file(
        &p_surf.join("plugin.toml"),
        "name = \"surf\"\nrpc_version = 1\nhandshake = true\ncmd = [\"./run.sh\"]\n\n[[tools]]\nname = \"t1\"\ndescription = \"t1\"\n[tools.parameters]\ntype = \"object\"\n",
    );
    let cfg_surf = dir.path().join("surf.toml");
    write_plugin_cfg(&cfg_surf, &p_surf, Some(("surf", "allow = [\"tools\"]")));
    let mut exec_surf = ExecPlugins::load_from_config(Some(&cfg_surf)).unwrap();
    let err_surf = exec_surf.prepare().await.expect_err("missing tools/call should fail prepare");
    assert!(err_surf.contains("tools/list or tools/call"), "unexpected err: {err_surf}");
}

#[test]
fn dual_scope_plugin_discovery_checks_agent_scope_without_failing_on_store_requires() {
    let dir = TempDir::new().unwrap();
    let dual = dir.path().join("dual");
    write_fixture_file(
        &dual.join("plugin.toml"),
        r#"
name = "dual"
rpc_version = 1

[[groups]]
name = "dual"
scope = "agent"
kind = "capability"
on = ["turn.start"]

[[groups]]
name = "dual_store"
scope = "store"
kind = "policy"
requires = ["store"]
on = ["store.commit.after"]
"#,
    );
    let cfg = dir.path().join("cfg.toml");
    write_fixture_file(
        &cfg,
        &format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.dual]\ngrant_manifest = true\n",
            dual.join("plugin.toml").display()
        ),
    );
    let rep = impromptu_core::plugin::discover_config_root_and_builtin_plugins_tolerant(
        Some(&cfg),
        &[],
        &[],
    );
    assert!(
        rep.issues.is_empty(),
        "Agent-side discovery must scope contract check to Agent and not fail on Store group requires=[\"store\"]: {:?}",
        rep.issues
    );
    assert_eq!(rep.plugins.len(), 1);
    assert!(rep.plugins[0].1);
}

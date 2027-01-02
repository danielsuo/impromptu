//! Contract, schema-parity, live `config/reload`, and `default.layout.json` tests for `Workbench`.

use impromptu_core::{Context, Plugin};
use impromptu_core::rpc::validate_json_schema;
use impromptu_core::plugin::{
    ConfigReloadParams,
    GroupConfigEntry,
    HelloParams,
    LayoutItem,
    PluginManifest,
    CORE_PLUGIN_RPC_VERSION,
};
use impromptu_core::rpc::Request;
use impromptu_workbench::{
    is_valid_page_id, run_plugin_io, Workbench, WorkbenchConfig, WorkbenchRuntime,
    BUILTIN_GLOBAL_CHORDS, DEFAULT_DRAFT_LIMIT, DEFAULT_LAYOUT_PATH, PLUGIN_NAME,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MANIFEST_TOML: &str = include_str!("../plugin.toml");

fn locate_workbench_pkg_root() -> PathBuf {
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from) {
        if dir.join("plugin.toml").is_file() && dir.join(DEFAULT_LAYOUT_PATH).is_file() {
            return dir;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.join("plugin.toml").is_file() && parent.join(DEFAULT_LAYOUT_PATH).is_file() {
                return parent.to_path_buf();
            }
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
        let mut stack = vec![Path::new(&srcdir).join(ws)];
        while let Some(dir) = stack.pop() {
            let cand = dir.join("packages/workbench");
            if cand.join("plugin.toml").is_file() && cand.join(DEFAULT_LAYOUT_PATH).is_file() {
                return cand;
            }
            if let Ok(rd) = fs::read_dir(&dir) {
                for entry in rd.flatten() {
                    if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                        stack.push(entry.path());
                    }
                }
            }
        }
    }
    panic!("could not locate packages/workbench package root");
}

#[test]
fn manifest_schema_and_default_config_match_1_to_1() {
    let manifest: PluginManifest =
        toml::from_str(MANIFEST_TOML).expect("parse workbench plugin.toml");
    assert_eq!(manifest.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(manifest.rpc_version, Some(CORE_PLUGIN_RPC_VERSION));
    assert_eq!(manifest.groups.len(), 1);
    let group = &manifest.groups[0];
    assert_eq!(group.name, PLUGIN_NAME);
    assert_eq!(group.scope.as_deref(), Some("agent"));
    assert_eq!(group.default_enabled, Some(true));

    let schema = group.config_schema.as_ref().expect("workbench group config_schema");
    let defaults = serde_json::to_value(WorkbenchConfig::default()).expect("serialize defaults");
    validate_json_schema(schema, &defaults).expect("defaults satisfy schema");

    let props = schema["properties"].as_object().expect("schema properties");
    let def_obj = defaults.as_object().expect("default object");
    assert_eq!(props.len(), def_obj.len());
    for (k, prop) in props {
        assert_eq!(&prop["default"], &def_obj[k], "default drift for key '{k}'");
    }

    assert!(props["default_view"].get("enum").is_none(), "default_view must not hardcode a closed enum");
    assert_eq!(props["default_view"]["default"], json!(""));
    assert_eq!(props["default_view"]["maxLength"], json!(32));
    assert_eq!(props["default_view"]["pattern"], json!("^(|[a-z][a-z0-9_-]{0,31})$"));

    // Valid open page IDs (empty automatic, first-party, and third-party/OOP slugs, up to 32 bytes).
    let max_slug = format!("p{}", "a".repeat(31));
    for valid in ["", "chat", "tasks", "flywheel", "quota", "agents", "settings", "notes", "my_page-2", max_slug.as_str()] {
        let cfg = WorkbenchConfig::from_json_value(&json!({ "default_view": valid }))
            .unwrap_or_else(|e| panic!("expected valid default_view {valid:?}: {e}"));
        assert_eq!(cfg.default_view, valid);
        assert_eq!(is_valid_page_id(valid), !valid.is_empty());
        let val = serde_json::to_value(&cfg).expect("serialize config");
        validate_json_schema(schema, &val).expect("valid config satisfies schema");
        let round_trip: WorkbenchConfig = serde_json::from_value(val).expect("deserialize config");
        assert_eq!(round_trip, cfg);
    }

    // Fail-closed invalid default_view slugs.
    let too_long = format!("p{}", "a".repeat(32));
    for bad in ["Chat", "1chat", "-chat", "_chat", "chat/thread", "chat?x=1", "my.page", " ", "chat ", too_long.as_str()] {
        assert!(!is_valid_page_id(bad), "expected is_valid_page_id({bad:?}) == false");
        assert!(
            WorkbenchConfig::from_json_value(&json!({ "default_view": bad })).is_err(),
            "expected default_view {bad:?} to fail closed"
        );
    }
    assert!(WorkbenchConfig::from_json_value(&json!({ "draft_limit": 0 })).is_err());
    assert!(WorkbenchConfig::from_json_value(&json!({ "draft_limit": 65 })).is_err());
    assert!(WorkbenchConfig::from_json_value(&json!({ "unknown": true })).is_err());

    let wb = Workbench::default();
    assert_eq!(wb.name(), "workbench");
    let mut ctx = Context::default();
    wb.register(&mut ctx).expect("register Workbench");
    let stored = ctx.extensions.get::<WorkbenchConfig>().expect("WorkbenchConfig extension");
    assert_eq!(stored.default_view, "");
    assert_eq!(stored.draft_limit, DEFAULT_DRAFT_LIMIT);
    let pkg_root = locate_workbench_pkg_root();
    for rel in [
        "plugin.toml",
        "ui/dist/approvals.js",
        "ui/dist/boot.js",
        "ui/dist/drafts.js",
        "ui/dist/index.js",
        "ui/dist/ios_shell_warm.js",
        "ui/dist/native_intake.js",
        "ui/dist/servers_host.js",
        DEFAULT_LAYOUT_PATH,
    ] {
        let bytes = fs::read(pkg_root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert!(!bytes.is_empty(), "empty workbench bundle file {rel}");
    }
    assert_eq!(manifest.layouts.len(), 1, "expected exactly 1 file-backed [[layouts]] entry");
    assert!(matches!(&manifest.layouts[0], LayoutItem::Decl(decl) if decl.name == "default"));
}

#[test]
fn default_layout_and_builtin_chords_satisfy_mvp_invariants() {
    assert_eq!(
        BUILTIN_GLOBAL_CHORDS,
        &[
            ("Mod+Comma", "workbench.view.settings"),
            ("Mod+Shift+f", "workbench.feedback.open"),
            ("Mod+Shift+p", "workbench.omnibox.focus"),
            ("Mod+p", "workbench.omnibox.input"),
        ]
    );
    let layout_raw = fs::read_to_string(locate_workbench_pkg_root().join(DEFAULT_LAYOUT_PATH))
        .expect("read on-disk default.layout.json");
    let layout: Value = serde_json::from_str(&layout_raw).expect("valid layout JSON");
    assert_eq!(layout["schemaVersion"], json!(1));
    assert_eq!(layout["id"], json!("default"));
    let doc = &layout["document"];
    assert_eq!(doc["id"], json!("workbench.default"));
    let doc_params = doc["params"].as_object().expect("layout document.params");
    assert_eq!(
        doc_params.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["view"],
        "default.layout.json must only declare domain-free param.view"
    );
    assert_eq!(doc["params"]["view"]["url"], json!(true));
    assert_eq!(doc["params"]["view"]["default"], json!(""));
    let root = &doc["root"];
    assert_eq!(root["tag"], json!("imp-shell"));
    let children = root["children"].as_array().expect("shell children");
    assert_eq!(children.len(), 4);
    assert_eq!(children[0]["id"], json!("pane-topbar"));
    assert_eq!(children[0]["props"]["widget"], json!("workbench.topbar"));
    assert_eq!(children[0]["props"]["chrome"], json!("none"));
    assert_eq!(children[1]["id"], json!("pane-rail"));
    assert_eq!(children[1]["props"]["widget"], json!("workbench.rail"));
    assert_eq!(children[1]["props"]["chrome"], json!("none"));
    assert_eq!(children[3]["id"], json!("pane-bottombar"));
    assert_eq!(children[3]["props"]["widget"], json!("workbench.bottombar"));
    assert_eq!(children[3]["props"]["chrome"], json!("none"));

    let views = children[2]["children"].as_array().expect("views children");
    let view_ids: Vec<&str> = views.iter().filter_map(|v| v["id"].as_str()).collect();
    assert_eq!(
        view_ids,
        vec!["settings"],
        "default.layout.json must contain only shell chrome + built-in settings page"
    );
    assert_eq!(views[0]["props"]["widget"], json!("workbench.settings"));
    assert_eq!(views[0]["props"]["chrome"], json!("quiet"));

    let raw_toml: toml::Value = toml::from_str(MANIFEST_TOML).expect("valid TOML");
    assert_eq!(raw_toml["ui"]["omnibox"]["enabled"].as_bool(), Some(true));
    let ui_pages = raw_toml["ui"]["pages"].as_array().expect("ui.pages entries");
    let page_ids: Vec<&str> = ui_pages.iter().filter_map(|p| p["id"].as_str()).collect();
    assert_eq!(
        page_ids,
        vec!["settings", "drafts"],
        "workbench must declare only settings and drafts in [[ui.pages]]"
    );
    assert_eq!(ui_pages[0]["nav"].as_str(), Some("actions"));
    assert_eq!(ui_pages[0]["nav_order"].as_integer(), Some(100));
    assert_eq!(ui_pages[0]["default_priority"].as_integer(), Some(1000));
    assert_eq!(ui_pages[0]["widget"].as_str(), Some("workbench.settings"));
    assert_eq!(ui_pages[1]["nav"].as_str(), Some("none"));
    assert_eq!(ui_pages[1]["nav_order"].as_integer(), Some(22));
    assert_eq!(ui_pages[1]["default_priority"].as_integer(), Some(999));
    assert_eq!(ui_pages[1]["slash"].as_str(), Some("drafts"));
    assert_eq!(ui_pages[1]["widget"].as_str(), Some("workbench.drafts"));

    assert!(
        raw_toml["ui"].get("layouts").is_none(),
        "workbench [[ui.layouts]] replaced by [[ui.pages]]"
    );
    let layouts = raw_toml["layouts"].as_array().expect("[[layouts]] entries");
    let layout_ids: Vec<&str> = layouts.iter().filter_map(|l| l["name"].as_str()).collect();
    assert_eq!(layout_ids, vec!["default"]);
    let chrome = raw_toml["ui"]["chrome"].as_array().expect("ui.chrome entries");
    let ids: Vec<&str> = chrome.iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(ids, vec!["back", "feedback"]);
}

#[tokio::test]
async fn inproc_rpc_handshake_and_live_config_reload_succeed() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        "[plugins.workbench]\ndefault_view = \"settings\"\ndraft_limit = 32\n",
    )
    .expect("write config");

    let rt = WorkbenchRuntime::from_config_path(Some(&cfg_path));
    assert_eq!(rt.effective_config().default_view, "settings");
    assert_eq!(rt.effective_config().draft_limit, 32);

    let (host_side, plugin_side) = tokio::io::duplex(16 * 1024);
    let (pr, pw) = tokio::io::split(plugin_side);
    let (hr, mut hw) = tokio::io::split(host_side);
    let rt_check = rt.clone();
    let task = tokio::spawn(async move { run_plugin_io(pr, pw, rt).await });
    let mut lines = BufReader::new(hr).lines();

    let hello = Request::call(
        1_u64,
        "plugin/hello",
        serde_json::to_value(HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                ..HelloParams::default()
            })
        .unwrap(),
    );
    hw.write_all(format!("{}\n", serde_json::to_string(&hello).unwrap()).as_bytes())
        .await
        .unwrap();
    let reply: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).expect("hello reply");
    assert_eq!(reply["result"]["name"], json!(PLUGIN_NAME));
    assert_eq!(reply["result"]["layouts"][0]["name"], json!("default"));
    assert!(reply["error"].is_null(), "unexpected hello error: {reply}");

    let mut group_configs = BTreeMap::new();
    group_configs.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: true,
            config: json!({
                "default_view": "custom-notes",
                "feedback_include_screenshot": false,
                "draft_limit": 16
            }),
        },
    );
    let reload = Request::call(
        2_u64,
        "config/reload",
        serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs,
            })
        .unwrap(),
    );
    hw.write_all(format!("{}\n", serde_json::to_string(&reload).unwrap()).as_bytes())
        .await
        .unwrap();
    let reload_reply: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).expect("reload reply");
    assert_eq!(reload_reply["result"]["ok"], json!(true));
    assert_eq!(reload_reply["result"]["active_groups"], json!(["workbench"]));
    assert_eq!(
        rt_check.effective_config(),
        WorkbenchConfig {
            default_view: "custom-notes".into(),
            feedback_include_screenshot: false,
            draft_limit: 16,
        }
    );

    // Invalid default_view reload rejects fail-closed and retains last known good configuration.
    let mut bad_view_groups = BTreeMap::new();
    bad_view_groups.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: true,
            config: json!({ "default_view": "Bad/Slug" }),
        },
    );
    let bad_view_reload = Request::call(
        25_u64,
        "config/reload",
        serde_json::to_value(ConfigReloadParams {
            config: Value::Null,
            group_configs: bad_view_groups,
        })
        .unwrap(),
    );
    hw.write_all(format!("{}\n", serde_json::to_string(&bad_view_reload).unwrap()).as_bytes())
        .await
        .unwrap();
    let bad_view_reply: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap())
        .expect("bad default_view reload reply");
    assert!(bad_view_reply["error"].is_object());
    assert_eq!(rt_check.effective_config().default_view, "custom-notes");

    // Invalid reload rejects cleanly and retains last known good configuration.
    let mut bad_groups = BTreeMap::new();
    bad_groups.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: true,
            config: json!({ "draft_limit": 0 }),
        },
    );
    let bad_reload = Request::call(
        3_u64,
        "config/reload",
        serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: bad_groups,
            })
        .unwrap(),
    );
    hw.write_all(format!("{}\n", serde_json::to_string(&bad_reload).unwrap()).as_bytes())
        .await
        .unwrap();
    let bad_reply: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).expect("bad reload reply");
    assert!(bad_reply["error"].is_object());
    assert_eq!(rt_check.effective_config().draft_limit, 16);

    // Disabling `[plugins.workbench] enabled = false` succeeds cleanly and clears active_groups.
    let mut off_groups = BTreeMap::new();
    off_groups.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry { enabled: false, config: Value::Null },
    );
    let off_reload = Request::call(
        4_u64,
        "config/reload",
        serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: off_groups,
            })
        .unwrap(),
    );
    hw.write_all(format!("{}\n", serde_json::to_string(&off_reload).unwrap()).as_bytes())
        .await
        .unwrap();
    let off_reply: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).expect("off reload reply");
    assert_eq!(off_reply["result"]["ok"], json!(true));
    assert!(
        off_reply["result"].get("active_groups").is_none_or(|v| v == &json!([])),
        "disabled active_groups must be empty: {off_reply}"
    );
    assert!(!rt_check.is_enabled());

    drop(hw);
    drop(lines);
    task.await.unwrap().expect("clean EOF exit");
}
